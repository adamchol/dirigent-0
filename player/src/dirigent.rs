//! The dirigent's part: tools that direct other sessions, and the follower that tells it what
//! happens in them. It acts as the session's owner (delegation): through control's HTTP API
//! with the owner as the caller, and through chlive as the owner, so it reaches what they do
//! (their sessions, and those they view) and writes what they may (inputs, into their own).
//! Its messages say `via` this session.
//!
//! The sessions it follows, and from where, are its own log's: each tool result that touched a
//! session holds `{"directs": {"session", "offset"}}` in its meta (the offset of what it wrote
//! there), and each [`Event::SessionUpdate`] it was sent moves the session's mark on. A turn
//! ending past the mark, or the session's player failing or detaching, comes as a new update,
//! written into this session by the follower (as its player): an input, as a user's message is.
//! A new player picks up where the last left off, since both come from the log.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::Context;
use async_trait::async_trait;
use chlive_client::{ClientOptions, LiveClient};
use dirigent_protocol::control::{pb, Effort, Provider, Role, SessionInfo, Settings};
use dirigent_protocol::fold::Fold;
use dirigent_protocol::rows::{EventRow, EVENTS, LOG_QUERY};
use dirigent_protocol::{ContentBlock, Event, Update};
use futures::StreamExt;
use serde_json::{json, Value};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use crate::provider::ToolSpec;
use crate::session::control::{owner_token, player_token};
use crate::tools::{
    opt_bool, opt_str, opt_u64, req_str, truncate_middle, Tool, ToolCtx, ToolOutput,
};

/// How long chlive may take to let the owner into a session just made (its grant, over CDC).
const GRANT_WAIT: Duration = Duration::from_secs(30);
const HTTP_TIMEOUT: Duration = Duration::from_secs(30);
/// A session's last reply, as an update or a read gives it.
const MAX_REPLY: usize = 4000;
const MAX_READ: usize = 30_000;
/// A session's events the follower reads.
const FOLLOW_QUERY: &str = "select session_id, offset, partition, ts, id, author, kind, data \
     from session_events where session_id = {session:UUID} \
     and kind in ('assistant_message', 'turn_ended', 'player_failed', 'player_detached') \
     order by offset";

/// What the dirigent acts with: as its owner, on behalf of its session `me`, with the
/// credentials its lease gives it for that.
pub struct Director {
    me: String,
    tokens: watch::Receiver<pb::Tokens>,
    /// chlive, as the owner.
    chlive: LiveClient,
    /// Control's HTTP API.
    control: String,
    http: reqwest::Client,
}

impl Director {
    pub fn new(
        me: &str,
        tokens: watch::Receiver<pb::Tokens>,
        chlive_url: &str,
        control: &str,
    ) -> anyhow::Result<Self> {
        anyhow::ensure!(
            tokens.borrow().owner.is_some(),
            "the lease has no credentials to act as the session's owner"
        );
        let opts = ClientOptions::new(chlive_url).credentials(owner_token(tokens.clone()));
        Ok(Director {
            me: me.to_string(),
            tokens,
            chlive: LiveClient::new(opts),
            control: control.trim_end_matches('/').to_string(),
            http: reqwest::Client::builder().timeout(HTTP_TIMEOUT).build()?,
        })
    }

    /// The tools, for the agent's registry.
    pub fn tools(self: &Arc<Self>) -> Vec<Arc<dyn Tool>> {
        vec![
            Arc::new(ListSessions(self.clone())),
            Arc::new(CreateSession(self.clone())),
            Arc::new(SendMessage(self.clone())),
            Arc::new(ReadSession(self.clone())),
            Arc::new(InterruptSession(self.clone())),
            Arc::new(StartSession(self.clone())),
            Arc::new(StopSession(self.clone())),
            Arc::new(UpdateSession(self.clone())),
            Arc::new(RequestSecret(Some(self.clone()))),
            Arc::new(crate::tools::input::AskUser),
        ]
    }

    /// A call to control's API, as the owner; an error says what control answered.
    async fn api(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<reqwest::Response, String> {
        let token = self.tokens.borrow().owner.clone().unwrap_or_default();
        let mut req = self
            .http
            .request(method, format!("{}{path}", self.control))
            .bearer_auth(token);
        if let Some(b) = body {
            req = req.json(&b);
        }
        let res = req.send().await.map_err(|e| format!("control: {e}"))?;
        if res.status().is_success() {
            return Ok(res);
        }
        let status = res.status();
        let text = res.text().await.unwrap_or_default();
        Err(format!("control answered {status}: {text}"))
    }

    async fn sessions(&self) -> Result<Vec<SessionInfo>, String> {
        let res = self.api(reqwest::Method::GET, "/sessions", None).await?;
        res.json()
            .await
            .map_err(|e| format!("control's sessions: {e}"))
    }

    /// Write `event` into `session`, as the owner, waiting up to `wait` for chlive to let them
    /// in; the row's offset there.
    async fn write(&self, session: &str, event: &Event, wait: Duration) -> Result<i64, String> {
        let row = EventRow::new(session, uuid::Uuid::new_v4().to_string(), event);
        let started = Instant::now();
        loop {
            match self.chlive.insert(EVENTS, [&row]).await {
                Ok(ack) => return Ok(ack.offsets.first().map_or(0, |(_, o)| *o)),
                Err(_) if started.elapsed() < wait => {
                    tokio::time::sleep(Duration::from_millis(200)).await
                }
                Err(e) => return Err(format!("writing into the session: {}", e.message)),
            }
        }
    }

    /// The log of `session` as it is now.
    async fn log(&self, session: &str) -> Result<Vec<EventRow>, String> {
        let rows = self
            .chlive
            .query(LOG_QUERY)
            .param("session", session)
            .complete()
            .fetch::<EventRow>()
            .await
            .map_err(|e| format!("reading the session: {}", e.message))?;
        Ok(rows.iter().map(|r| r.as_ref().clone()).collect())
    }

    fn message(&self, text: &str) -> Event {
        Event::UserMessage {
            text: text.to_string(),
            attachments: vec![],
            via: Some(self.me.clone()),
        }
    }
}

/// A tool result's meta, saying the dirigent touched `session`, writing at `offset`.
fn directs(session: &str, offset: i64) -> Value {
    json!({ "directs": { "session": session, "offset": offset } })
}

fn session_id(input: &Value) -> Result<String, String> {
    let s = req_str(input, "session")?;
    uuid::Uuid::parse_str(s)
        .map(|u| u.to_string())
        .map_err(|_| format!("{s:?} isn't a session id"))
}

fn state(s: &SessionInfo) -> &'static str {
    match &s.player {
        None => "idle",
        Some(h) if h.attached => "active",
        Some(_) => "away",
    }
}

fn spec(name: &str, description: &str, properties: Value, required: &[&str]) -> ToolSpec {
    ToolSpec {
        name: name.into(),
        description: description.into(),
        input_schema: json!({
            "type": "object",
            "properties": properties,
            "required": required,
            "additionalProperties": false
        }),
    }
}

const SESSION: &str = "The session's id (a UUID).";

const EFFORT: &str = "How hard it thinks; none: no extended thinking.";
const PROVIDER: &str = "Who its model calls are paid to: Anthropic, or its owner's ChatGPT plan.";

/// `input`'s `effort`, if it has one: `Some(None)` for none (no extended thinking).
fn effort_of(input: &Value) -> Result<Option<Option<Effort>>, String> {
    match opt_str(input, "effort") {
        None => Ok(None),
        Some("none") => Ok(Some(None)),
        Some(e) => serde_json::from_value::<Effort>(json!(e))
            .map(|e| Some(Some(e)))
            .map_err(|_| format!("{e:?} isn't an effort")),
    }
}

/// The machine's parts `input` gives (`cpu`, `memory`, `disk`), as control takes them; `None`
/// with none.
fn machine_of(input: &Value) -> Result<Option<Value>, String> {
    let mut machine = serde_json::Map::new();
    for part in ["cpu", "memory", "disk"] {
        match input.get(part) {
            None | Some(Value::Null) => {}
            Some(n) if n.as_u64().is_some_and(|n| n > 0) => {
                machine.insert(part.into(), n.clone());
            }
            Some(n) => return Err(format!("{part}: {n} isn't a positive integer")),
        }
    }
    Ok((!machine.is_empty()).then_some(Value::Object(machine)))
}

/// The settings `current` changes to as `input` asks (`model`, `effort`, `provider`), if it asks
/// for any.
fn settings_of(input: &Value, current: Settings) -> Result<Option<Settings>, String> {
    let mut settings = current;
    let mut asked = false;
    if let Some(m) = opt_str(input, "model") {
        settings.model = m.to_string();
        asked = true;
    }
    if let Some(e) = effort_of(input)? {
        settings.effort = e;
        asked = true;
    }
    if let Some(p) = opt_str(input, "provider") {
        settings.provider =
            serde_json::from_value(json!(p)).map_err(|_| format!("{p:?} isn't a provider"))?;
        asked = true;
    }
    Ok(asked.then_some(settings))
}

fn settings_line(s: &Settings) -> String {
    format!(
        "{}, effort {}, on {}",
        s.model,
        s.effort
            .map_or("none".into(), |e| format!("{e:?}").to_lowercase()),
        match s.provider {
            Provider::Anthropic => "Anthropic",
            Provider::Chatgpt => "a ChatGPT plan",
        }
    )
}

struct ListSessions(Arc<Director>);

#[async_trait]
impl Tool for ListSessions {
    fn spec(&self) -> ToolSpec {
        spec(
            "list_sessions",
            "List the sessions you can reach: each one's id, part (coder or dirigent), state (active: a player runs it; away: its player dropped and may come back; idle: none), model, machine (cores/memory GiB/disk GiB, or default), source repository and ref, your role in it (owner: you may write to it, start and stop it, and ask for secrets for it; viewer: you may only read it), and the names of the secrets its tools have. Optionally only those whose repository URL contains `repo`.",
            json!({ "repo": { "type": "string", "description": "A part of the repository URL to match." } }),
            &[],
        )
    }

    fn read_only(&self) -> bool {
        true
    }

    async fn call(&self, input: Value, _: &ToolCtx, _: CancellationToken) -> ToolOutput {
        let d = &self.0;
        let all = match d.sessions().await {
            Ok(all) => all,
            Err(e) => return ToolOutput::error(e),
        };
        let repo = opt_str(&input, "repo");
        let lines: Vec<String> = all
            .iter()
            .filter(|s| s.id != d.me)
            .filter_map(|s| {
                let source = match &s.spec.source {
                    Some(dirigent_protocol::control::Source::Git { url, reference }) => {
                        match reference {
                            Some(r) => format!("{url}@{r}"),
                            None => url.clone(),
                        }
                    }
                    None => "-".into(),
                };
                if repo.is_some_and(|r| !source.contains(r)) {
                    return None;
                }
                let part = format!("{:?}", s.spec.part).to_lowercase();
                let role = format!("{:?}", s.role).to_lowercase();
                let machine = match s.spec.resources {
                    Some(r) => format!("{}/{}/{}", r.cpu, r.memory, r.disk),
                    None => "default".into(),
                };
                let secrets = match s.secrets.is_empty() {
                    true => "-".to_string(),
                    false => s.secrets.join(","),
                };
                Some(format!(
                    "{}\t{part}\t{}\t{}\t{machine}\t{source}\t{role}\t{secrets}",
                    s.id,
                    state(s),
                    s.spec.model
                ))
            })
            .collect();
        if lines.is_empty() {
            return ToolOutput::ok("No sessions.");
        }
        ToolOutput::ok(format!(
            "id\tpart\tstate\tmodel\tmachine\tsource\trole\tsecrets\n{}",
            lines.join("\n")
        ))
    }
}

struct CreateSession(Arc<Director>);

#[async_trait]
impl Tool for CreateSession {
    fn spec(&self) -> ToolSpec {
        spec(
            "create_session",
            "Create a coding session, start a player for it, and send it its first message (its task). Its workspace is a clone of the git repository `git` at `ref` (by default its default branch), or empty without one. You're told when its turns end. Returns its id.",
            json!({
                "git": { "type": "string", "description": "The repository's URL (public)." },
                "ref": { "type": "string", "description": "A branch or tag." },
                "model": { "type": "string", "description": "The model; by default the default one." },
                "effort": { "type": "string", "enum": ["low", "medium", "high", "max", "none"], "description": EFFORT },
                "cpu": { "type": "integer", "minimum": 1, "description": "Its machine's cores; by default the default machine's (your user's, or the cluster's)." },
                "memory": { "type": "integer", "minimum": 1, "description": "Its machine's memory, in GiB; by default the default machine's." },
                "disk": { "type": "integer", "minimum": 1, "description": "Its workspace's disk, in GiB; by default the default machine's." },
                "message": { "type": "string", "description": "Its task, as its first message." }
            }),
            &["message"],
        )
    }

    fn read_only(&self) -> bool {
        false
    }

    async fn call(&self, input: Value, _: &ToolCtx, _: CancellationToken) -> ToolOutput {
        let d = &self.0;
        let message = match req_str(&input, "message") {
            Ok(m) => m,
            Err(e) => return ToolOutput::error(e),
        };
        let mut body = json!({ "start": true });
        if let Some(git) = opt_str(&input, "git") {
            body["source"] = json!({ "git": { "url": git } });
            if let Some(r) = opt_str(&input, "ref") {
                body["source"]["git"]["ref"] = json!(r);
            }
        }
        if let Some(m) = opt_str(&input, "model") {
            body["model"] = json!(m);
        }
        match effort_of(&input) {
            Ok(Some(e)) => body["effort"] = json!(e),
            Ok(None) => {}
            Err(e) => return ToolOutput::error(e),
        }
        match machine_of(&input) {
            Ok(Some(m)) => body["resources"] = m,
            Ok(None) => {}
            Err(e) => return ToolOutput::error(e),
        }
        let id = uuid::Uuid::new_v4().to_string();
        let path = format!("/sessions/{id}");
        if let Err(e) = d.api(reqwest::Method::PUT, &path, Some(body)).await {
            return ToolOutput::error(e);
        }
        info!(session = id, "session created");
        match d.write(&id, &d.message(message), GRANT_WAIT).await {
            Ok(offset) => ToolOutput::ok(format!("Created and started the session {id}."))
                .with_meta(directs(&id, offset)),
            Err(e) => ToolOutput::error(format!("Created the session {id}, but {e}")),
        }
    }
}

struct SendMessage(Arc<Director>);

#[async_trait]
impl Tool for SendMessage {
    fn spec(&self) -> ToolSpec {
        spec(
            "send_message",
            "Send a message to a session you own, starting it if it's idle. A session that's working takes it into its running turn; otherwise it starts a turn on it. You're told when its turns end.",
            json!({
                "session": { "type": "string", "description": SESSION },
                "text": { "type": "string", "description": "The message." }
            }),
            &["session", "text"],
        )
    }

    fn read_only(&self) -> bool {
        false
    }

    async fn call(&self, input: Value, _: &ToolCtx, _: CancellationToken) -> ToolOutput {
        let d = &self.0;
        let (session, text) = match (session_id(&input), req_str(&input, "text")) {
            (Ok(s), Ok(t)) => (s, t),
            (Err(e), _) | (_, Err(e)) => return ToolOutput::error(e),
        };
        let start = format!("/sessions/{session}/start");
        if let Err(e) = d.api(reqwest::Method::POST, &start, None).await {
            return ToolOutput::error(e);
        }
        match d.write(&session, &d.message(text), Duration::ZERO).await {
            Ok(offset) => ToolOutput::ok("Sent.").with_meta(directs(&session, offset)),
            Err(e) => ToolOutput::error(e),
        }
    }
}

struct InterruptSession(Arc<Director>);

#[async_trait]
impl Tool for InterruptSession {
    fn spec(&self) -> ToolSpec {
        spec(
            "interrupt_session",
            "Interrupt the turn a session you own is running: its model call and tools are cancelled, and the turn ends.",
            json!({ "session": { "type": "string", "description": SESSION } }),
            &["session"],
        )
    }

    fn read_only(&self) -> bool {
        false
    }

    async fn call(&self, input: Value, _: &ToolCtx, _: CancellationToken) -> ToolOutput {
        let d = &self.0;
        let session = match session_id(&input) {
            Ok(s) => s,
            Err(e) => return ToolOutput::error(e),
        };
        let log = match d.log(&session).await {
            Ok(log) => log,
            Err(e) => return ToolOutput::error(e),
        };
        let mut fold = Fold::default();
        for row in &log {
            if let Ok(ev) = row.event() {
                fold.apply(&row.id, &ev);
            }
        }
        let Some(turn) = fold.open().map(|t| t.id.clone()) else {
            return ToolOutput::error("The session isn't running a turn.");
        };
        match d
            .write(&session, &Event::UserInterrupt { turn }, Duration::ZERO)
            .await
        {
            Ok(offset) => ToolOutput::ok("Interrupted.").with_meta(directs(&session, offset)),
            Err(e) => ToolOutput::error(e),
        }
    }
}

struct StartSession(Arc<Director>);

#[async_trait]
impl Tool for StartSession {
    fn spec(&self) -> ToolSpec {
        spec(
            "start_session",
            "Start a session you own that's idle: a player for it picks up its log where it was.",
            json!({ "session": { "type": "string", "description": SESSION } }),
            &["session"],
        )
    }

    fn read_only(&self) -> bool {
        false
    }

    async fn call(&self, input: Value, _: &ToolCtx, _: CancellationToken) -> ToolOutput {
        let session = match session_id(&input) {
            Ok(s) => s,
            Err(e) => return ToolOutput::error(e),
        };
        let path = format!("/sessions/{session}/start");
        match self.0.api(reqwest::Method::POST, &path, None).await {
            Ok(_) => ToolOutput::ok("Started."),
            Err(e) => ToolOutput::error(e),
        }
    }
}

struct StopSession(Arc<Director>);

#[async_trait]
impl Tool for StopSession {
    fn spec(&self) -> ToolSpec {
        spec(
            "stop_session",
            "Stop a session you own: its player finishes the running turn (with `now`, cancels it) and lets the session go idle. Its log and workspace stay; starting it again picks up from there.",
            json!({
                "session": { "type": "string", "description": SESSION },
                "now": { "type": "boolean", "description": "Cancel the running turn instead of letting it finish." }
            }),
            &["session"],
        )
    }

    fn read_only(&self) -> bool {
        false
    }

    async fn call(&self, input: Value, _: &ToolCtx, _: CancellationToken) -> ToolOutput {
        let session = match session_id(&input) {
            Ok(s) => s,
            Err(e) => return ToolOutput::error(e),
        };
        let now = opt_bool(&input, "now").unwrap_or(false);
        let path = format!("/sessions/{session}/stop");
        let body = Some(json!({ "now": now }));
        match self.0.api(reqwest::Method::POST, &path, body).await {
            Ok(_) => ToolOutput::ok("Stopping."),
            Err(e) => ToolOutput::error(e),
        }
    }
}

struct UpdateSession(Arc<Director>);

#[async_trait]
impl Tool for UpdateSession {
    fn spec(&self) -> ToolSpec {
        spec(
            "update_session",
            "Change a session you own: its model, effort or provider, and its machine; what you leave out stays as it is. A running session takes a new model from its next model call on, which reads its whole conversation afresh (uncached) once. A new machine: an idle session starts on it next; a running one moves, its player stopping once the turn running is done and the next starting on the new machine at once, its workspace as it was after its last turn. The disk only grows.",
            json!({
                "session": { "type": "string", "description": SESSION },
                "model": { "type": "string", "description": "The model." },
                "effort": { "type": "string", "enum": ["low", "medium", "high", "max", "none"], "description": EFFORT },
                "provider": { "type": "string", "enum": ["anthropic", "chatgpt"], "description": PROVIDER },
                "cpu": { "type": "integer", "minimum": 1, "description": "Its machine's cores." },
                "memory": { "type": "integer", "minimum": 1, "description": "Its machine's memory, in GiB." },
                "disk": { "type": "integer", "minimum": 1, "description": "Its workspace's disk, in GiB: no less than now." }
            }),
            &["session"],
        )
    }

    fn read_only(&self) -> bool {
        false
    }

    async fn call(&self, input: Value, _: &ToolCtx, _: CancellationToken) -> ToolOutput {
        let session = match session_id(&input) {
            Ok(s) => s,
            Err(e) => return ToolOutput::error(e),
        };
        let machine = match machine_of(&input) {
            Ok(m) => m,
            Err(e) => return ToolOutput::error(e),
        };
        let path = format!("/sessions/{session}");
        let info: SessionInfo = match self.0.api(reqwest::Method::GET, &path, None).await {
            Ok(r) => match r.json().await {
                Ok(info) => info,
                Err(e) => return ToolOutput::error(format!("reading the session: {e}")),
            },
            Err(e) => return ToolOutput::error(e),
        };
        let settings = match settings_of(&input, info.spec.settings()) {
            Ok(s) => s,
            Err(e) => return ToolOutput::error(e),
        };
        if settings.is_none() && machine.is_none() {
            return ToolOutput::error(
                "nothing to change: give a model, effort, provider or machine",
            );
        }
        // each part as control answered it; one refused doesn't undo the other
        let mut done = Vec::new();
        let mut refused = Vec::new();
        if let Some(settings) = settings {
            let path = format!("/sessions/{session}/model");
            match self
                .0
                .api(reqwest::Method::PUT, &path, Some(json!(settings)))
                .await
            {
                Ok(_) => done.push(format!("Model: now {}.", settings_line(&settings))),
                Err(e) => refused.push(format!("Model: not switched, {e}.")),
            }
        }
        if let Some(machine) = machine {
            let path = format!("/sessions/{session}/machine");
            match self.0.api(reqwest::Method::PUT, &path, Some(machine)).await {
                Ok(r) if r.status() == reqwest::StatusCode::ACCEPTED => {
                    done.push("Machine: changed; it moves to it once its turn is done.".into())
                }
                Ok(_) => done.push("Machine: changed; it starts on it next.".into()),
                Err(e) => refused.push(format!("Machine: not changed, {e}.")),
            }
        }
        let text = done
            .iter()
            .chain(&refused)
            .cloned()
            .collect::<Vec<_>>()
            .join("\n");
        if done.is_empty() {
            ToolOutput::error(text)
        } else {
            ToolOutput::ok(text)
        }
    }
}

struct ReadSession(Arc<Director>);

#[async_trait]
impl Tool for ReadSession {
    fn spec(&self) -> ToolSpec {
        spec(
            "read_session",
            "Read what happened in a session, condensed: the secrets its tools have, its workspace, and for each of its last turns the input, the tools it ran, its last reply and how the turn ended (or that it's still running).",
            json!({
                "session": { "type": "string", "description": SESSION },
                "turns": { "type": "integer", "description": "How many of its last turns (default 5)." }
            }),
            &["session"],
        )
    }

    fn read_only(&self) -> bool {
        true
    }

    async fn call(&self, input: Value, _: &ToolCtx, _: CancellationToken) -> ToolOutput {
        let session = match session_id(&input) {
            Ok(s) => s,
            Err(e) => return ToolOutput::error(e),
        };
        let turns = opt_u64(&input, "turns").unwrap_or(5).max(1) as usize;
        match self.0.log(&session).await {
            Ok(log) => {
                let (text, _) = truncate_middle(&condense(&log, turns), MAX_READ, MAX_READ / 2);
                // the secrets its tools have, as control says (best effort)
                let path = format!("/sessions/{session}");
                let info = match self.0.api(reqwest::Method::GET, &path, None).await {
                    Ok(res) => res.json::<SessionInfo>().await.ok(),
                    Err(_) => None,
                };
                match info {
                    Some(i) if !i.secrets.is_empty() => {
                        ToolOutput::ok(format!("Secrets: {}\n\n{text}", i.secrets.join(", ")))
                    }
                    _ => ToolOutput::ok(text),
                }
            }
            Err(e) => ToolOutput::error(e),
        }
    }
}

pub(crate) struct RequestSecret(pub Option<Arc<Director>>);

#[async_trait]
impl Tool for RequestSecret {
    fn spec(&self) -> ToolSpec {
        if self.0.is_none() {
            return spec("request_secret", "Ask the owner to supply a missing secret to this session's tools. Never ask for the value in chat. Ends this turn; the answer only says provided or declined.", json!({
                "name": {"type":"string", "description":"Environment variable name, e.g. NPM_TOKEN"},
                "why": {"type":"string", "description":"Why this session needs it. Never include a value."}
            }), &["name", "why"]);
        }
        spec(
            "request_secret",
            "Ask the user for a secret a session you own needs, when it reported one missing (e.g. GITHUB_TOKEN, so it can push): they see your request in this chat, with `why`, and either give it to that session (in its tools' environment, from its next command on; never in the log) or decline. Returns at once: their answer comes later as a <secret_answer> message, which says only whether it was provided. Then tell the session, e.g. with send_message. Never ask for a secret's value in your messages. list_sessions shows the secrets each session has already.",
            json!({
                "session": { "type": "string", "description": SESSION },
                "name": { "type": "string", "description": "The secret's name, the environment variable the session's tools get: capital letters, digits and _ (e.g. GITHUB_TOKEN)." },
                "why": { "type": "string", "description": "What the session needs it for, in a sentence, as the user sees it." }
            }),
            &["session", "name", "why"],
        )
    }

    fn read_only(&self) -> bool {
        false
    }

    async fn call(&self, input: Value, _: &ToolCtx, _: CancellationToken) -> ToolOutput {
        let (name, why) = match (req_str(&input, "name"), req_str(&input, "why")) {
            (Ok(n), Ok(w)) => (n, w),
            (Err(e), _) | (_, Err(e)) => return ToolOutput::error(e),
        };
        if let Err(e) = secret_name(name) {
            return ToolOutput::error(e);
        }
        if why.trim().is_empty() {
            return ToolOutput::error("Say why the session needs it.");
        }
        let Some(director) = &self.0 else {
            if input.as_object().is_none_or(|fields| fields.len() != 2) {
                return ToolOutput::error(
                    "A coder may request only name and why for its own session.",
                );
            }
            return ToolOutput::ok(format!("Asked the user for {name} for this session."))
                .with_meta(json!({"await_request":true}));
        };
        let session = match session_id(&input) {
            Ok(s) => s,
            Err(e) => return ToolOutput::error(e),
        };
        let path = format!("/sessions/{session}");
        let info: SessionInfo = match director.api(reqwest::Method::GET, &path, None).await {
            Ok(res) => match res.json().await {
                Ok(info) => info,
                Err(e) => return ToolOutput::error(format!("control's session: {e}")),
            },
            Err(e) => return ToolOutput::error(e),
        };
        if info.role != Role::Owner {
            return ToolOutput::error(
                "Only the session's owner can give it secrets, and you only view it.",
            );
        }
        let replaces = match info.secrets.iter().any(|s| s == name) {
            true => " It has one by that name already: theirs would replace it.",
            false => "",
        };
        ToolOutput::ok(format!(
            "Asked the user for {name} for session {session}.{replaces} Their answer comes as a \
             <secret_answer> message."
        ))
        .with_meta(json!({"await_request":true}))
    }
}

/// Whether `name` may name a secret: an environment variable's name (control's rule).
fn secret_name(name: &str) -> Result<(), String> {
    let mut chars = name.chars();
    let first = chars
        .next()
        .is_some_and(|c| c.is_ascii_uppercase() || c == '_');
    let rest = chars.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_');
    match first && rest && name.len() <= 64 {
        true => Ok(()),
        false => Err(format!(
            "{name:?} isn't a secret's name: capital letters, digits and _, not starting with a \
             digit, up to 64"
        )),
    }
}

/// One turn of a session, as `read_session` tells it.
#[derive(Default)]
struct TurnSummary {
    inputs: Vec<String>,
    /// Each tool it ran, how often, and how often it failed.
    tools: Vec<(String, usize, usize)>,
    reply: String,
    ended: Option<String>,
}

/// A session's log, condensed: its workspace, its player's comings and goings, and its last
/// `turns` turns.
fn condense(log: &[EventRow], turns: usize) -> String {
    let mut fold = Fold::default();
    let mut notes: Vec<String> = Vec::new();
    let mut all: Vec<TurnSummary> = Vec::new();
    let mut queued: HashMap<String, String> = HashMap::new();
    for row in log {
        let Ok(ev) = row.event() else { continue };
        if let Some(text) = ev.input() {
            queued.insert(row.id.clone(), text);
        }
        fold.apply(&row.id, &ev);
        match ev {
            Event::TurnStarted { input } => all.push(TurnSummary {
                inputs: queued.remove(&input).into_iter().collect(),
                ..Default::default()
            }),
            Event::Steered { input } => {
                if let (Some(t), Some(text)) = (all.last_mut(), queued.remove(&input)) {
                    t.inputs.push(text);
                }
            }
            Event::AssistantMessage { content, .. } => {
                if let Some(t) = all.last_mut() {
                    let text: String = content
                        .iter()
                        .filter_map(|b| match b {
                            ContentBlock::Text { text } => Some(text.as_str()),
                            _ => None,
                        })
                        .collect();
                    if !text.trim().is_empty() {
                        t.reply = text;
                    }
                }
            }
            Event::ToolResult { name, is_error, .. } => {
                if let Some(t) = all.last_mut() {
                    match t.tools.iter_mut().find(|(n, ..)| *n == name) {
                        Some((_, n, failed)) => {
                            *n += 1;
                            *failed += is_error as usize;
                        }
                        None => t.tools.push((name, 1, is_error as usize)),
                    }
                }
            }
            Event::TurnEnded { reason, interrupt } => {
                if let Some(t) = all.last_mut() {
                    let why = match interrupt {
                        Some(_) => "interrupted".to_string(),
                        None => format!("{reason:?}").to_lowercase(),
                    };
                    t.ended = Some(why);
                }
            }
            Event::WorkspaceReady { source, head, .. } => notes.push(format!(
                "workspace: {}{}",
                match source {
                    Some(dirigent_protocol::control::Source::Git { url, reference }) => format!(
                        "{url}{}",
                        reference.map(|r| format!("@{r}")).unwrap_or_default()
                    ),
                    None => "empty".into(),
                },
                head.map(|h| format!(" at {h}")).unwrap_or_default()
            )),
            Event::PlayerFailed { error, .. } => notes.push(format!("player failed: {error}")),
            Event::CheckpointFailed { error, .. } => {
                notes.push(format!("checkpoint failed: {error}"))
            }
            _ => {}
        }
    }
    let mut out = String::new();
    notes.dedup();
    for n in notes.iter().rev().take(3).rev() {
        out.push_str(&format!("{n}\n"));
    }
    let skipped = all.len().saturating_sub(turns);
    if skipped > 0 {
        out.push_str(&format!("({skipped} earlier turns)\n"));
    }
    for (i, t) in all.iter().enumerate().skip(skipped) {
        out.push_str(&format!("\n## Turn {}\n", i + 1));
        for input in &t.inputs {
            out.push_str(&format!("Input: {input}\n"));
        }
        if !t.tools.is_empty() {
            let tools: Vec<String> = t
                .tools
                .iter()
                .map(|(n, k, f)| match f {
                    0 => format!("{n}×{k}"),
                    f => format!("{n}×{k} ({f} failed)"),
                })
                .collect();
            out.push_str(&format!("Tools: {}\n", tools.join(", ")));
        }
        if !t.reply.is_empty() {
            let (reply, _) = truncate_middle(&t.reply, MAX_REPLY, MAX_REPLY / 2);
            out.push_str(&format!("Reply: {reply}\n"));
        }
        match &t.ended {
            Some(why) => out.push_str(&format!("Ended: {why}\n")),
            None => out.push_str("Still running.\n"),
        }
    }
    let waiting = fold.queued().len();
    if waiting > 0 {
        out.push_str(&format!("\n{waiting} message(s) waiting for a turn.\n"));
    }
    if out.is_empty() {
        out.push_str("Nothing has happened in it yet.");
    }
    out
}

/// Follows the sessions this one directs (see the module's doc), writing their updates into
/// it as its player, until its log ends.
pub async fn follow(director: Arc<Director>, chlive_url: String) {
    let opts = ClientOptions::new(&chlive_url).credentials(player_token(director.tokens.clone()));
    let me = LiveClient::new(opts);
    let (rows, mut live) = match me
        .query(LOG_QUERY)
        .param("session", &director.me)
        .history::<EventRow>()
        .await
    {
        Ok(log) => log,
        Err(e) => {
            warn!("the follower can't read the session's log: {}", e.message);
            return;
        }
    };
    let mut marks: HashMap<String, watch::Sender<i64>> = HashMap::new();
    let note = |row: &EventRow, marks: &mut HashMap<String, watch::Sender<i64>>| {
        let Some((session, offset)) = mark(row) else {
            return;
        };
        match marks.get(&session) {
            Some(m) => {
                m.send_if_modified(|v| {
                    let raised = offset > *v;
                    *v = (*v).max(offset);
                    raised
                });
            }
            None => {
                let (tx, rx) = watch::channel(offset);
                marks.insert(session.clone(), tx);
                tokio::spawn(follow_one(director.clone(), me.clone(), session, rx));
            }
        }
    };
    for row in rows.iter() {
        note(row, &mut marks);
    }
    while let Some(row) = live.next().await {
        match row {
            Ok(row) => note(&row, &mut marks),
            Err(e) => {
                warn!("the follower's log subscription failed: {}", e.message);
                return;
            }
        }
    }
}

/// The session a row of this one's log marks, and its offset there.
fn mark(row: &EventRow) -> Option<(String, i64)> {
    match row.event().ok()? {
        Event::ToolResult { meta, .. } => {
            let d = meta.get("directs")?;
            Some((
                d.get("session")?.as_str()?.to_string(),
                d.get("offset")?.as_i64()?,
            ))
        }
        Event::SessionUpdate {
            session, offset, ..
        } => Some((session, offset as i64)),
        _ => None,
    }
}

/// Follows `session`, writing an update into this one for each of its turn ends, and its
/// player failing or detaching, past the mark.
async fn follow_one(
    d: Arc<Director>,
    me: LiveClient,
    session: String,
    mut mark: watch::Receiver<i64>,
) {
    info!(session, "following");
    let sub = d
        .chlive
        .query(FOLLOW_QUERY)
        .param("session", &session)
        .history::<EventRow>()
        .await;
    let (rows, mut live) = match sub {
        Ok(s) => s,
        Err(e) => {
            warn!(session, "can't follow: {}", e.message);
            return;
        }
    };
    let mut reply: Option<String> = None;
    let mut seen = |row: &EventRow| -> Option<Event> {
        let ev = row.event().ok()?;
        let update = match ev {
            Event::AssistantMessage { content, .. } => {
                let text: String = content
                    .iter()
                    .filter_map(|b| match b {
                        ContentBlock::Text { text } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect();
                if !text.trim().is_empty() {
                    reply = Some(truncate_middle(&text, MAX_REPLY, MAX_REPLY / 2).0);
                }
                return None;
            }
            Event::TurnEnded { reason, .. } => Update::TurnEnded { reason },
            Event::PlayerFailed { error, .. } => Update::PlayerFailed { error },
            Event::PlayerDetached { .. } => Update::PlayerDetached,
            _ => return None,
        };
        if row.offset as i64 <= *mark.borrow_and_update() {
            return None;
        }
        Some(Event::SessionUpdate {
            session: session.clone(),
            offset: row.offset,
            update,
            reply: reply.take(),
        })
    };
    let mut pending: Vec<Event> = rows.iter().filter_map(|r| seen(r)).collect();
    loop {
        for update in pending.drain(..) {
            let row = EventRow::new(&d.me, uuid::Uuid::new_v4().to_string(), &update);
            if let Err(e) = me.insert(EVENTS, [&row]).await.context("writing an update") {
                warn!("{e:#}");
            }
        }
        match live.next().await {
            Some(Ok(row)) => pending.extend(seen(&row)),
            Some(Err(e)) => {
                warn!(session, "following failed: {}", e.message);
                return;
            }
            None => return,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dirigent_protocol::{StopReason, TurnEndReason, Usage};

    fn row(offset: u64, id: &str, ev: &Event) -> EventRow {
        let mut r = EventRow::new("s", id.into(), ev);
        r.offset = offset;
        r
    }

    #[test]
    fn an_update_changes_what_it_gives_and_keeps_the_rest() {
        let now = Settings {
            model: "claude-sonnet-5".into(),
            effort: Some(Effort::High),
            context_limit: Some(200_000),
            provider: Default::default(),
        };
        // nothing asked of either
        let none = json!({ "session": "s" });
        assert_eq!(settings_of(&none, now.clone()), Ok(None));
        assert_eq!(machine_of(&none), Ok(None));
        // the model only, its effort kept; none, no thinking
        let to = settings_of(&json!({ "model": "claude-opus-5-5" }), now.clone()).unwrap();
        assert_eq!(to.as_ref().map(|s| s.effort), Some(Some(Effort::High)));
        assert_eq!(to.unwrap().model, "claude-opus-5-5");
        let to = settings_of(&json!({ "effort": "none" }), now.clone()).unwrap();
        assert_eq!(to.unwrap().effort, None);
        assert!(settings_of(&json!({ "effort": "huge" }), now.clone()).is_err());
        assert!(settings_of(&json!({ "provider": "x" }), now).is_err());
        // the parts of the machine given, as control takes them
        assert_eq!(
            machine_of(&json!({ "cpu": 8, "disk": 40, "memory": null })),
            Ok(Some(json!({ "cpu": 8, "disk": 40 })))
        );
        assert!(machine_of(&json!({ "cpu": 0 })).is_err());
        assert!(machine_of(&json!({ "memory": "16" })).is_err());
    }

    #[test]
    fn a_log_condenses_to_its_turns() {
        let msg = |t: &str| Event::UserMessage {
            text: t.into(),
            attachments: vec![],
            via: None,
        };
        let reply = |t: &str, stop| Event::AssistantMessage {
            content: vec![ContentBlock::Text { text: t.into() }],
            stop_reason: stop,
            usage: Usage::default(),
            call: None,
        };
        let tool = |ok: bool| Event::ToolResult {
            call_id: "c".into(),
            name: "Bash".into(),
            content: "x".into(),
            is_error: !ok,
            meta: Value::Null,
        };
        let log = [
            row(
                1,
                "w",
                &Event::WorkspaceReady {
                    source: None,
                    head: None,
                    recreated: false,
                    files: None,
                },
            ),
            row(2, "m1", &msg("fix it")),
            row(3, "t1", &Event::TurnStarted { input: "m1".into() }),
            row(4, "a1", &reply("looking", StopReason::ToolUse)),
            row(5, "r1", &tool(true)),
            row(6, "r2", &tool(false)),
            row(7, "a2", &reply("fixed", StopReason::EndTurn)),
            row(
                8,
                "e1",
                &Event::TurnEnded {
                    reason: TurnEndReason::Completed,
                    interrupt: None,
                },
            ),
            row(9, "m2", &msg("more")),
            row(10, "t2", &Event::TurnStarted { input: "m2".into() }),
            row(11, "m3", &msg("later")),
        ];
        let text = condense(&log, 5);
        assert_eq!(
            text,
            "workspace: empty\n\n## Turn 1\nInput: fix it\nTools: Bash×2 (1 failed)\nReply: fixed\nEnded: completed\n\n## Turn 2\nInput: more\nStill running.\n\n1 message(s) waiting for a turn.\n"
        );
        assert!(condense(&log, 1).contains("(1 earlier turns)\n\n## Turn 2"));
    }

    #[test]
    fn tool_results_and_updates_mark_the_sessions_followed() {
        let result = Event::ToolResult {
            call_id: "c".into(),
            name: "send_message".into(),
            content: "Sent.".into(),
            is_error: false,
            meta: directs("s1", 7),
        };
        assert_eq!(mark(&row(1, "a", &result)), Some(("s1".into(), 7)));
        let update = Event::SessionUpdate {
            session: "s1".into(),
            offset: 9,
            update: Update::PlayerDetached,
            reply: None,
        };
        assert_eq!(mark(&row(2, "b", &update)), Some(("s1".into(), 9)));
        let plain = Event::ToolResult {
            call_id: "c".into(),
            name: "list_sessions".into(),
            content: "".into(),
            is_error: false,
            meta: Value::Null,
        };
        assert_eq!(mark(&row(3, "c", &plain)), None);
    }
}
