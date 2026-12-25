//! The player's lease on its session, from the control plane: a WebSocket or gRPC call (`Players.Lease`, see
//! `protocol/proto`), held for as long as the call is open. A broken call is made again and the
//! lease resumed; if control says it's gone, the lease is lost and the player must stop. Once the
//! session is stopped, control tells the player to detach ([`Lease::detach`]). The lease comes
//! with the player's credentials, which control sends afresh while it's held ([`Lease::tokens`]),
//! and at once when asked ([`PlanTokens`]: a ChatGPT plan's access token OpenAI refused).

use std::time::Duration;

use super::socket::{self, Inbound};
use anyhow::Context;
use dirigent_protocol::control::pb::players_client::PlayersClient;
use dirigent_protocol::control::{pb, SessionSpec, Settings};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio_stream::wrappers::ReceiverStream;
use tokio_util::sync::CancellationToken;
use tonic::transport::{Channel, ClientTlsConfig, Endpoint};
use tonic::Code;
use tracing::{info, warn};

/// The connection to control is pinged this often, and counts as broken when a ping goes
/// unanswered for `KEEPALIVE_TIMEOUT` (as does control, the other way).
const KEEPALIVE: Duration = Duration::from_secs(5);
const KEEPALIVE_TIMEOUT: Duration = Duration::from_secs(10);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
/// How long control may take to answer an `Acquire`.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_BACKOFF: Duration = Duration::from_secs(5);

pub struct Lease {
    /// The holder's place in the session's line of players.
    pub epoch: i64,
    /// What the session runs.
    pub spec: SessionSpec,
    tokens: watch::Receiver<pb::Tokens>,
    /// The session's model, effort and provider: the spec's, then as control switches them.
    settings: watch::Receiver<Settings>,
    /// Asks control for credentials afresh; `true`: the access token was refused.
    refresh: mpsc::Sender<bool>,
    startup: watch::Sender<pb::Startup>,
    lost: CancellationToken,
    /// Ends the call; `true`: handing the session over first.
    release: Option<oneshot::Sender<bool>>,
    detach: watch::Receiver<Option<bool>>,
    task: JoinHandle<()>,
}

/// A held lease's call: the player's stream to control, and control's to it.
struct Call {
    tx: mpsc::Sender<pb::FromPlayer>,
    rx: Inbound<pb::ToPlayer>,
}

impl Lease {
    /// Hold `session` as `player`, through control's gRPC service at `url`: the lease `epoch`
    /// control reserved for it (taken with its `token`), or the session if it's free. Retries
    /// while control can't be reached; another player holding the session, or the reserved lease
    /// gone, is an error.
    pub async fn acquire(
        url: &str,
        session: &str,
        player: &str,
        epoch: Option<i64>,
        token: Option<String>,
    ) -> anyhow::Result<Lease> {
        let ask = |epoch| pb::Acquire {
            session: session.to_string(),
            player: player.to_string(),
            epoch,
            token: token.clone(),
        };
        let mut backoff = Backoff::default();
        let (
            call,
            Acquired {
                epoch,
                spec,
                tokens,
            },
        ) = loop {
            match hold(url, ask(epoch)).await {
                Ok(held) => break held,
                Err(e) if e.is::<Refused>() => return Err(e),
                Err(e) => {
                    warn!("acquiring the session from control at {url}: {e:#}");
                    backoff.wait().await;
                }
            }
        };
        let lost = CancellationToken::new();
        let (release, released) = oneshot::channel();
        let (detach, detached) = watch::channel(None);
        let (tokens_tx, tokens) = watch::channel(tokens);
        let (settings_tx, settings) = watch::channel(spec.settings());
        let (refresh, refreshes) = mpsc::channel(4);
        let (startup, stages) = watch::channel(pb::Startup::Unspecified);
        let task = tokio::spawn(keep(
            url.to_string(),
            ask(Some(epoch)),
            call,
            lost.clone(),
            released,
            detach,
            tokens_tx,
            settings_tx,
            refreshes,
            stages,
        ));
        Ok(Lease {
            epoch,
            spec,
            tokens,
            settings,
            refresh,
            startup,
            lost,
            release: Some(release),
            detach: detached,
            task,
        })
    }

    pub fn progress(&self, phase: pb::Startup) {
        info!(?phase, "player startup");
        self.startup.send_replace(phase);
    }

    pub fn phase(&self) -> pb::Startup {
        *self.startup.borrow()
    }

    /// The session's model, effort and provider, as they change.
    pub fn settings(&self) -> watch::Receiver<Settings> {
        self.settings.clone()
    }

    /// The player's latest credentials.
    pub fn tokens(&self) -> watch::Receiver<pb::Tokens> {
        self.tokens.clone()
    }

    /// The ChatGPT plan's access tokens, a ChatGPT-plan session's.
    pub fn plan_tokens(&self) -> PlanTokens {
        PlanTokens {
            tokens: self.tokens.clone(),
            refresh: self.refresh.clone(),
        }
    }

    /// The Anthropic API key, an Anthropic session's: its owner's or the install's.
    pub fn anthropic_key(&self) -> AnthropicKey {
        AnthropicKey {
            tokens: self.tokens.clone(),
        }
    }

    /// Whether to stop now, once control says the session is stopped; `None` until then. A
    /// graceful stop may turn into one that's now.
    pub fn detach(&self) -> watch::Receiver<Option<bool>> {
        self.detach.clone()
    }

    /// Resolves once the lease is lost.
    pub async fn lost(&self) {
        self.lost.cancelled().await
    }

    /// Give the lease back (ending the call's stream), so the next player needn't wait.
    pub async fn release(self) {
        self.end(false).await
    }

    /// Give it back for control to start the next player: this one is stopped from outside.
    pub async fn handoff(self) {
        self.end(true).await
    }

    async fn end(mut self, handoff: bool) {
        if let Some(release) = self.release.take() {
            let _ = release.send(handoff);
        }
        let _ = tokio::time::timeout(Duration::from_secs(2), &mut self.task).await;
    }
}

impl Drop for Lease {
    /// Dropped without [`Lease::release`]: the call breaks, so control keeps the lease for its
    /// grace period.
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// A chlive credentials provider (`ClientOptions::credentials`): the player's latest.
pub fn player_token(
    tokens: watch::Receiver<pb::Tokens>,
) -> impl Fn() -> std::future::Ready<Result<String, &'static str>> + Send + Sync + 'static {
    move || std::future::ready(Ok(tokens.borrow().player.clone()))
}

/// The same, a dirigent's as its owner.
pub fn owner_token(
    tokens: watch::Receiver<pb::Tokens>,
) -> impl Fn() -> std::future::Ready<Result<String, &'static str>> + Send + Sync + 'static {
    move || {
        let owner = tokens.borrow().owner.clone();
        std::future::ready(owner.ok_or("the lease has no credentials for its owner"))
    }
}

/// A ChatGPT plan's access tokens for OpenAI, from the lease's credentials: control renews
/// them, and sends one afresh when the one it sent last is refused.
#[derive(Clone)]
pub struct PlanTokens {
    tokens: watch::Receiver<pb::Tokens>,
    refresh: mpsc::Sender<bool>,
}

/// How long control may take to send an access token in place of one refused.
const RENEW_TIMEOUT: Duration = Duration::from_secs(30);

impl PlanTokens {
    #[cfg(test)]
    pub fn new(tokens: watch::Receiver<pb::Tokens>, refresh: mpsc::Sender<bool>) -> Self {
        PlanTokens { tokens, refresh }
    }

    /// A provider switch can arrive just before the matching credentials.
    pub async fn ready(&self) -> Option<String> {
        self.tokens
            .clone()
            .wait_for(|t| t.openai.is_some() || t.openai_unavailable.is_some())
            .await
            .ok()?
            .openai
            .clone()
    }

    /// The latest, or why there's none (control's word).
    pub fn current(&self) -> Result<String, String> {
        let t = self.tokens.borrow();
        match (&t.openai, &t.openai_unavailable) {
            (Some(token), _) => Ok(token.clone()),
            (None, Some(why)) => Err(why.clone()),
            (None, None) => Err("control sent no access token for the ChatGPT plan".into()),
        }
    }

    /// Another than `refused`, once control sends one (or says why it can't).
    pub async fn renewed(&self, refused: &str) -> Result<String, String> {
        self.refresh
            .send(true)
            .await
            .map_err(|_| "the lease is gone".to_string())?;
        let mut tokens = self.tokens.clone();
        let wait = tokens
            .wait_for(|t| t.openai.as_deref() != Some(refused) || t.openai_unavailable.is_some());
        let waited = match tokio::time::timeout(RENEW_TIMEOUT, wait).await {
            Ok(Ok(_)) => Ok(()),
            Ok(Err(_)) => Err("the lease is gone".to_string()),
            Err(_) => Err("control sent no new access token for the ChatGPT plan".to_string()),
        };
        waited.and_then(|()| self.current())
    }
}

/// The Anthropic API key in the lease's credentials, as control sent it last (again at once when
/// the owner gives or removes theirs).
#[derive(Clone)]
pub struct AnthropicKey {
    tokens: watch::Receiver<pb::Tokens>,
}

impl AnthropicKey {
    /// As `tokens` have it, always.
    #[cfg(test)]
    pub fn of(tokens: pb::Tokens) -> Self {
        AnthropicKey {
            tokens: watch::channel(tokens).1,
        }
    }

    pub async fn ready(&self) -> Option<String> {
        self.tokens
            .clone()
            .wait_for(|t| t.anthropic.is_some() || t.anthropic_unavailable.is_some())
            .await
            .ok()?
            .anthropic
            .clone()
    }

    /// The key, or why there's none (control's word).
    pub fn current(&self) -> Result<String, String> {
        let t = self.tokens.borrow();
        match (&t.anthropic, &t.anthropic_unavailable) {
            (Some(key), _) => Ok(key.clone()),
            (None, Some(why)) => Err(why.clone()),
            (None, None) => Err("control sent no Anthropic API key".into()),
        }
    }
}

/// What control leases a player.
struct Acquired {
    epoch: i64,
    spec: SessionSpec,
    tokens: pb::Tokens,
}

/// A call to control at `url` asking for the session with `ask`: the call, with what's leased;
/// or why not ([`Refused`], or not reaching control).
/// As a warm player (`player`, on a machine running `system`), wait at control's gRPC service
/// at `url` to be given a session: the session, and the epoch of the lease reserved for this
/// player on it, with its token. Waits again while control can't be reached; control not
/// knowing this player (its VM gone, or no longer one it keeps) is an error.
pub async fn wait(
    url: &str,
    player: &str,
    system: Option<&str>,
) -> anyhow::Result<(String, i64, String)> {
    let ask = pb::WaitRequest {
        player: player.to_string(),
        system: system.map(Into::into),
    };
    let mut backoff = Backoff::default();
    loop {
        let assigned = async {
            let mut rx = PlayersClient::new(channel(url).await?)
                .wait(ask.clone())
                .await?
                .into_inner();
            info!("warm: waiting for a session");
            match rx.message().await? {
                Some(a) => Ok((a.session, a.epoch, a.token)),
                None => anyhow::bail!("control ended the call"),
            }
        };
        match assigned.await {
            Ok(assigned) => return Ok(assigned),
            Err(e) => match e.downcast_ref::<tonic::Status>() {
                Some(s) if s.code() == Code::NotFound => {
                    anyhow::bail!("control has no warm player {player}: {}", s.message())
                }
                _ => {
                    warn!("waiting for a session at control at {url}: {e:#}");
                    backoff.wait().await;
                }
            },
        }
    }
}

/// A connection to control's gRPC service at `url`: `http://` within a cluster or a tailnet,
/// `https://` through a gateway.
pub async fn channel(url: &str) -> anyhow::Result<Channel> {
    let mut endpoint = Endpoint::from_shared(url.to_string())?
        .connect_timeout(CONNECT_TIMEOUT)
        .http2_keep_alive_interval(KEEPALIVE)
        .keep_alive_timeout(KEEPALIVE_TIMEOUT)
        .keep_alive_while_idle(true);
    if url.starts_with("https://") {
        endpoint = endpoint.tls_config(ClientTlsConfig::new().with_webpki_roots())?;
    }
    Ok(endpoint.connect().await?)
}

async fn hold(url: &str, ask: pb::Acquire) -> anyhow::Result<(Call, Acquired)> {
    let (tx, rx) = mpsc::channel(4);
    let ask = pb::FromPlayer {
        msg: Some(pb::from_player::Msg::Acquire(ask)),
    };
    tx.send(ask).await.expect("the receiver is here");
    let answer = async {
        let mut rx = if socket::is_web(url) {
            socket::open(url, None, rx)
                .await
                .map_err(|e| match e.downcast::<tonic::Status>() {
                    Ok(status) => refused(status),
                    Err(e) => e,
                })?
        } else {
            Inbound::Grpc(Box::new(
                PlayersClient::new(channel(url).await?)
                    .lease(ReceiverStream::new(rx))
                    .await
                    .map_err(refused)?
                    .into_inner(),
            ))
        };
        match rx.message().await.map_err(refused)? {
            Some(pb::ToPlayer {
                msg: Some(pb::to_player::Msg::Acquired(a)),
            }) => {
                let spec = a.spec.unwrap_or_default().try_into();
                let spec = spec.map_err(|e| anyhow::anyhow!("control sent {e}"))?;
                let acquired = Acquired {
                    epoch: a.epoch,
                    spec,
                    tokens: a.tokens.context("control sent no credentials")?,
                };
                Ok((rx, acquired))
            }
            Some(_) => anyhow::bail!("control did not answer with Acquired"),
            None => anyhow::bail!("control ended the call"),
        }
    };
    let (rx, acquired) = tokio::time::timeout(ANSWER_TIMEOUT, answer)
        .await
        .map_err(|_| anyhow::anyhow!("control didn't answer"))??;
    Ok((Call { tx, rx }, acquired))
}

/// A status ending the call: control's refusal, or another error.
fn refused(status: tonic::Status) -> anyhow::Error {
    match status.code() {
        Code::FailedPrecondition => Refused::Held.into(),
        Code::NotFound => Refused::Unknown.into(),
        Code::Aborted => Refused::Lost.into(),
        Code::PermissionDenied => Refused::Unreserved.into(),
        _ => status.into(),
    }
}

/// Why control won't lease the session: final, unlike not reaching it.
#[derive(Debug, thiserror::Error)]
pub enum Refused {
    #[error("another player holds the session")]
    Held,
    #[error("there's no such session")]
    Unknown,
    #[error("the lease is lost")]
    Lost,
    #[error("control leases sessions only to the players it started")]
    Unreserved,
}

/// Holds the call open, calling again and resuming (`resume`) when it breaks, until the lease
/// is released or lost; passes control's word to detach on to `detach`, and its fresh
/// credentials to `tokens`; asks for them afresh when `refreshes` says so.
#[allow(clippy::too_many_arguments)]
async fn keep(
    url: String,
    resume: pb::Acquire,
    mut call: Call,
    lost: CancellationToken,
    mut released: oneshot::Receiver<bool>,
    detach: watch::Sender<Option<bool>>,
    tokens: watch::Sender<pb::Tokens>,
    settings: watch::Sender<Settings>,
    mut refreshes: mpsc::Receiver<bool>,
    mut stages: watch::Receiver<pb::Startup>,
) {
    let progress = |stage: pb::Startup| pb::FromPlayer {
        msg: Some(pb::from_player::Msg::Startup(stage as i32)),
    };
    loop {
        // the call, until it breaks
        loop {
            tokio::select! {
                handoff = &mut released => {
                    // the stream ends: control gives the lease back and ends the call
                    let Call { tx, mut rx } = call;
                    // Flush a failure before half-closing, even when both branches are ready.
                    if stages.has_changed().unwrap_or(false) {
                        let stage = *stages.borrow_and_update();
                        let _ = tx.send(progress(stage)).await;
                    }
                    if handoff == Ok(true) {
                        let msg = pb::from_player::Msg::Handoff(pb::Handoff {});
                        let _ = tx.send(pb::FromPlayer { msg: Some(msg) }).await;
                    }
                    rx.finish();
                    drop(tx);
                    while let Ok(Some(_)) = rx.message().await {}
                    return;
                }
                Ok(()) = stages.changed() => {
                    let stage = *stages.borrow_and_update();
                    if call.tx.send(progress(stage)).await.is_err() { break; }
                }
                Some(rejected) = refreshes.recv() => {
                    let msg = pb::from_player::Msg::RefreshTokens(pb::RefreshTokens { rejected });
                    let _ = call.tx.send(pb::FromPlayer { msg: Some(msg) }).await;
                }
                msg = call.rx.message() => match msg {
                    Ok(Some(pb::ToPlayer { msg: Some(pb::to_player::Msg::Detach(d)) })) => {
                        info!(now = d.now, "control says detach");
                        // a stop that's now stays so
                        detach.send_modify(|v| *v = Some(d.now || v.unwrap_or(false)));
                    }
                    Ok(Some(pb::ToPlayer { msg: Some(pb::to_player::Msg::Tokens(t)) })) => {
                        tokens.send_replace(t);
                    }
                    Ok(Some(pb::ToPlayer { msg: Some(pb::to_player::Msg::Settings(s)) })) => {
                        match Settings::try_from(s) {
                            Ok(s) => {
                                info!(?s, "control says the model switched");
                                settings.send_replace(s);
                            }
                            Err(e) => warn!("control sent {e}"),
                        }
                    }
                    Ok(Some(_)) => warn!("unexpected control message on an active lease"),
                    Ok(None) | Err(_) => break,
                },
            }
        }
        warn!("lost the call to control; resuming the lease");
        let mut backoff = Backoff::default();
        call = loop {
            let held = tokio::select! {
                _ = &mut released => return,
                held = hold(&url, resume.clone()) => held,
            };
            match held {
                Ok((call, acquired)) => {
                    tokens.send_replace(acquired.tokens);
                    // a switch while the call was broken
                    settings.send_if_modified(|s| {
                        let now = acquired.spec.settings();
                        let changed = *s != now;
                        *s = now;
                        changed
                    });
                    stages.mark_changed();
                    break call;
                }
                Err(e) if e.is::<Refused>() => {
                    warn!("control says the lease is gone: {e}");
                    lost.cancel();
                    return;
                }
                Err(e) => {
                    warn!("resuming the lease: {e:#}");
                    backoff.wait().await;
                }
            }
        };
        info!("lease resumed");
    }
}

/// Doubling waits, from 100 ms up to [`MAX_BACKOFF`].
struct Backoff(Duration);

impl Default for Backoff {
    fn default() -> Self {
        Backoff(Duration::from_millis(100))
    }
}

impl Backoff {
    async fn wait(&mut self) {
        tokio::time::sleep(self.0).await;
        self.0 = (self.0 * 2).min(MAX_BACKOFF);
    }
}
