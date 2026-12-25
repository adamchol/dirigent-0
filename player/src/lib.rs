//! The player: a headless coding agent holding one session of dirigent's, from control's lease,
//! its log in chlive, and its workspace here. [`run`] runs one, in a process of its own.

mod agent;
mod checkpoints;
mod compact;
mod context;
mod dirigent;
mod history;
mod hook;
#[cfg(test)]
mod logs;
mod memory;
mod mirror;
mod nixstore;
mod process;
mod provider;
mod secrets;
mod session;
mod stop;
mod title;
mod tools;
mod workspace;

use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};
use std::time::Duration;

use tokio::sync::Mutex;

use anyhow::Context;
use clap::builder::styling::{AnsiColor, Styles};
use clap::Parser;
use tracing::{info, warn};

use crate::agent::{Agent, Detach, Model, Models};
use crate::checkpoints::Checkpoints;
use crate::dirigent::Director;
use crate::mirror::Mirror;
use crate::provider::{Effort, Provider};
use crate::secrets::Secrets;
use crate::session::chlive::ChliveSession;
use crate::session::control::Lease;
use crate::session::Session;
use crate::tools::Registry;
use dirigent_protocol::control::{pb::Startup, Part, Provider as ModelProvider, SessionSpec};
use dirigent_protocol::Event;

pub use crate::session::control::channel as control_channel;
pub use crate::session::socket as control_socket;

/// This player's version, `<the chart's appVersion>+<commit>`: the CLI's build's (nix), else
/// `DIRIGENT_VERSION`'s (a players' VM's, from the player's disk: nix/images.nix); `dev` from
/// cargo.
pub fn version() -> &'static str {
    static VERSION: LazyLock<&'static str> =
        LazyLock::new(|| match option_env!("DIRIGENT_VERSION") {
            Some(v) => v,
            None => std::env::var("DIRIGENT_VERSION").map_or("dev", |v| v.leak()),
        });
    &VERSION
}

const SYSTEM_PROMPT: &str = include_str!("../prompts/system.md");
/// Where the cluster's players run, as the system prompt says.
const ENVIRONMENT: &str = include_str!("../prompts/environment.md");
/// The dirigent's, whole: its workspace isn't its work.
const DIRIGENT_PROMPT: &str = include_str!("../prompts/dirigent.md");

const HELP_STYLES: Styles = Styles::styled()
    .header(AnsiColor::BrightMagenta.on_default().bold())
    .usage(AnsiColor::BrightMagenta.on_default().bold())
    .literal(AnsiColor::BrightCyan.on_default())
    .placeholder(AnsiColor::BrightYellow.on_default())
    .valid(AnsiColor::BrightGreen.on_default())
    .invalid(AnsiColor::BrightRed.on_default())
    .error(AnsiColor::BrightRed.on_default().bold());

#[derive(Parser, Debug)]
#[command(
    name = "player",
    about = "headless coding agent, a worker of dirigent",
    styles = HELP_STYLES
)]
pub struct Args {
    /// The session to run (a UUID), made through control; if another player holds it, this one
    /// stops.
    #[arg(long, env = "DIRIGENT_SESSION", required_unless_present = "warm")]
    session: Option<String>,

    /// Warm: started before any session asked for one (its machine one that control keeps
    /// ready), it gets ready for one, and waits for control to give it one.
    #[arg(long, env = "DIRIGENT_WARM", conflicts_with_all = ["session", "epoch"], requires = "player_id")]
    warm: bool,

    /// Who this player is (a UUID; a new one when absent): to control, which leases it the
    /// session, and to chlive, as `player:<id>`.
    #[arg(long, env = "DIRIGENT_PLAYER_ID")]
    player_id: Option<String>,

    /// The lease control reserved for this player (it started it): resumed, not taken anew.
    #[arg(long, env = "DIRIGENT_EPOCH", hide = true)]
    epoch: Option<i64>,

    /// That lease's token, for this player alone to take it.
    #[arg(
        long,
        env = "DIRIGENT_LEASE_TOKEN",
        hide_env_values = true,
        hide = true
    )]
    lease_token: Option<String>,

    /// Control's gRPC service for players, where the session is leased.
    #[arg(
        long,
        env = "DIRIGENT_CONTROL_URL",
        default_value = "http://127.0.0.1:8091"
    )]
    control_url: String,

    /// Control's HTTP API, which a dirigent directs sessions through.
    #[arg(
        long,
        env = "DIRIGENT_CONTROL_HTTP",
        default_value = "http://127.0.0.1:8090"
    )]
    control_http: String,

    /// chlive's WebSocket, where the session's log is read and appended to.
    #[arg(long, env = "CHLIVE_URL", default_value = "ws://127.0.0.1:8080/live")]
    chlive_url: String,

    /// Alternate event route if the preferred endpoint is unreachable at startup.
    #[arg(long)]
    chlive_fallback: Option<String>,

    #[arg(long, env = "MOCK")]
    mock: bool,

    /// The session's workspace, made if it's missing; the spec's source is cloned into it when
    /// it's empty. The model and effort come from the spec too.
    #[arg(long, env = "WORKDIR", default_value = ".")]
    workdir: PathBuf,

    /// Operate in place: the user owns this existing directory, never initialize or sync it.
    #[arg(long, conflicts_with = "kopia_token")]
    external_directory: bool,

    /// The kopia repository the workspace is checkpointed to after every turn, and restored
    /// from when it's found gone (`kopia repository status -t`). Without it, no checkpoints.
    #[arg(long, env = "DIRIGENT_KOPIA_TOKEN", hide_env_values = true)]
    kopia_token: Option<String>,

    /// The player's own state, outside the workspace: kopia's config and cache, and the
    /// repository the workspace is mirrored in. A new directory in the system's temporary one
    /// when absent.
    #[arg(long, env = "DIRIGENT_STATE_DIR")]
    state_dir: Option<PathBuf>,

    /// Override context window discovery in tokens. Sessions may cap it further.
    #[arg(long, env = "DIRIGENT_CONTEXT_WINDOW", value_parser = clap::value_parser!(u64).range(1..=4_294_967_295))]
    context_window: Option<u64>,

    /// The model that names the session (after its first message and each compaction).
    /// Without it, the provider's: Claude's Haiku, or, on a ChatGPT plan (whose models may
    /// have no small one), the session's model thinking little.
    #[arg(long, env = "DIRIGENT_TITLE_MODEL")]
    title_model: Option<String>,

    /// Stopped from outside (SIGTERM: its machine is going), how long the turn running may
    /// take to finish before it's cut, in seconds; then the workspace is checkpointed and the
    /// session handed over to the next player. Less than the machine's own grace period.
    #[arg(long, env = "DIRIGENT_STOP_GRACE", default_value_t = 300)]
    stop_grace: u64,

    /// What the system prompt says of where the player runs (a file, Markdown bullets): by
    /// default, the cluster's VMs (NixOS, as root).
    #[arg(long, env = "DIRIGENT_ENVIRONMENT")]
    environment: Option<PathBuf>,

    /// Where the player runs, by name, when it's not the cluster's VM (a host's): in its
    /// session's log, so the conversation notes the session moving.
    #[arg(long, env = "DIRIGENT_ENVIRONMENT_NAME")]
    environment_name: Option<String>,

    /// Anthropic's API (its key comes on the lease: the owner's, or the install's).
    #[arg(long, env = "ANTHROPIC_BASE_URL")]
    base_url: Option<String>,

    /// OpenAI's API, which a ChatGPT-plan session's model calls go to (keep the `/v1/`).
    #[arg(
        long,
        env = "OPENAI_BASE_URL",
        default_value = "https://api.openai.com/v1/"
    )]
    openai_base_url: String,

    /// Hand the session to the system while it runs, in this directory: its `env`, its secrets, the
    /// VM's hostname and `dirigent-session.target` (see `hook.rs`). The players' VM sets it.
    #[arg(long, env = "DIRIGENT_SESSION_HOOK")]
    session_hook: Option<PathBuf>,
}

/// Run the player `args` describe, until its session is done with it: in a process of its own,
/// whose logging, signals and memory it takes for itself (the `player` binary's, or `dirigent
/// host`'s for each session).
pub async fn run(args: Args) -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "dirigent_player=info,genai=warn,chlive_client=warn".into()),
        )
        // colored only on a terminal: control writes it to a file
        .with_ansi(std::io::IsTerminal::is_terminal(&std::io::stdout()))
        .init();
    let mut args = args;
    if let Some(fallback) = args.chlive_fallback.take() {
        let url = reqwest::Url::parse(&args.chlive_url)?;
        let endpoint = (
            url.host_str().context("missing chlive host")?,
            url.port_or_known_default().context("missing chlive port")?,
        );
        if !matches!(
            tokio::time::timeout(
                Duration::from_millis(750),
                tokio::net::TcpStream::connect(endpoint)
            )
            .await,
            Ok(Ok(_))
        ) {
            warn!("direct chlive route unavailable; trying the web proxy");
            args.chlive_url = fallback;
        }
    }
    let cli: &'static Args = Box::leak(Box::new(args));
    let mut signals = stop::signals();

    if !cli.external_directory {
        std::fs::create_dir_all(&cli.workdir)
            .with_context(|| format!("--workdir {}", cli.workdir.display()))?;
    } else {
        anyhow::ensure!(cli.workdir.is_dir(), "existing workspace is missing");
    }
    let workdir: &'static Path = Box::leak(
        cli.workdir
            .canonicalize()
            .with_context(|| format!("--workdir {}", cli.workdir.display()))?
            .into_boxed_path(),
    );
    let _directory_lock = if cli.external_directory {
        anyhow::ensure!(
            workdir == cli.workdir,
            "existing directory changed since worker authorization"
        );
        let lock = std::fs::File::open(workdir)?;
        lock.try_lock()
            .context("existing directory already in use")?;
        Some(lock)
    } else {
        None
    };
    let environment: &'static str = match &cli.environment {
        Some(path) => Box::leak(
            std::fs::read_to_string(path)
                .with_context(|| format!("--environment {}", path.display()))?
                .into_boxed_str(),
        ),
        None => ENVIRONMENT,
    };

    let player = match &cli.player_id {
        Some(p) => uuid(p, "--player-id")?,
        None => uuid::Uuid::new_v4().to_string(),
    };
    let state = match &cli.state_dir {
        Some(dir) => dir.clone(),
        None => std::env::temp_dir().join(format!("dirigent-player-{player}")),
    };
    std::fs::create_dir_all(&state)?;
    anyhow::ensure!(
        !state.canonicalize()?.starts_with(workdir),
        "--state-dir {} is inside the workspace",
        state.display()
    );
    let session = match &cli.session {
        Some(s) => Some(uuid(s, "--session")?),
        None => None,
    };
    let connected = match &cli.kopia_token {
        Some(token) => Some(Checkpoints::connect(token, &state, session.as_deref()).await?),
        None => {
            warn!("no --kopia-token: the workspace isn't checkpointed");
            None
        }
    };
    // warm, ready as it can be without a session, then given one
    let (id, epoch, lease_token) = match session {
        Some(id) => (id, cli.epoch, cli.lease_token.clone()),
        None => {
            let system = std::fs::read_link("/run/current-system")
                .ok()
                .map(|p| p.display().to_string());
            info!(player, system, "warm: ready for a session");
            let wait = session::control::wait(&cli.control_url, &player, system.as_deref());
            let (s, epoch, token) = tokio::select! {
                given = wait => given?,
                _ = signals.recv() => {
                    info!("stopped while waiting for a session");
                    return Ok(());
                }
            };
            (
                uuid(&s, "the session control gave")?,
                Some(epoch),
                Some(token),
            )
        }
    };
    let checkpoints: Option<&'static Checkpoints> = match connected {
        Some(c) if cli.warm => Some(Box::leak(Box::new(c.for_session(&id).await?))),
        Some(c) => Some(Box::leak(Box::new(c))),
        None => None,
    };
    info!(
        session = id,
        player,
        control = cli.control_url,
        "acquiring the session"
    );
    // Stopped meanwhile, the lease control may be granting is still taken (for a while), to be
    // handed over at once: left, the session would wait out its grace period.
    let acquire = async {
        let acquire = Lease::acquire(&cli.control_url, &id, &player, epoch, lease_token);
        if cli.environment_name.is_some() {
            tokio::time::timeout(Duration::from_secs(30), acquire)
                .await
                .context(
                    "worker lease acquisition timed out after 30s; check the control connection",
                )?
        } else {
            acquire.await
        }
    };
    tokio::pin!(acquire);
    let (lease, stopped) = tokio::select! {
        lease = &mut acquire => (lease?, false),
        _ = signals.recv() => {
            info!("stopped while acquiring the session");
            match tokio::time::timeout(Duration::from_secs(30), &mut acquire).await {
                Ok(lease) => (lease?, true),
                Err(_) => return Ok(()),
            }
        }
    };
    let stop = stop::watch(
        lease.detach(),
        signals,
        Duration::from_secs(cli.stop_grace),
        stopped,
    );
    let spec: &'static SessionSpec = Box::leak(Box::new(lease.spec.clone()));
    let mut session = ChliveSession::new(&id, lease.epoch, &cli.chlive_url, lease.tokens())
        .in_environment(cli.environment_name.clone())
        .with_settings(lease.settings().borrow().clone());
    let mut hook = None;
    // on the shared Nix store, what this VM adds to it is told to control, now and then and at the end
    let tokens = lease.tokens();
    let reporter =
        nixstore::Reporter::new(&cli.control_http, move || tokens.borrow().player.clone())
            .map(|r| &*Box::leak(Box::new(Mutex::new(r))));
    if let Some(reporter) = reporter {
        tokio::spawn(async move {
            let mut every = tokio::time::interval(Duration::from_secs(120));
            loop {
                every.tick().await;
                reporter.lock().await.report().await;
            }
        });
    }
    // Keep scratch (including the browser socket) through cleanup even on lease loss.
    let mut scratch_dir = None;
    let writer_closed = session.writer_closed();
    let run = async {
        let setup = async {
            lease.progress(Startup::Events);
            let log = session.load().await?;
            lease.progress(Startup::Workspace);
            if let Some(dir) = &cli.session_hook {
                hook = Some(
                    hook::Hook::start(dir, &id, &lease.spec, Secrets::new(lease.tokens())).await,
                );
            }
            // the spec's, which the lease came with, then as control switches them
            let models = Models {
                settings: lease.settings(),
                make: model_maker(cli, &lease, id.to_string()),
            };
            let (log, mirror) = if cli.external_directory {
                (log, None)
            } else {
                workspace::open_loaded(
                    &mut session,
                    log,
                    workdir,
                    spec.source.as_ref(),
                    checkpoints,
                    &state.join("sync"),
                    Secrets::new(lease.tokens()),
                )
                .await?
            };
            let mirror: Option<&'static Mutex<Mirror>> =
                mirror.map(|m| &*Box::leak(Box::new(Mutex::new(m))));
            let dir = tempfile::Builder::new()
                .prefix("scratch-")
                .tempdir_in(state.canonicalize()?)?;
            let scratch: &'static Path = Box::leak(dir.path().to_path_buf().into_boxed_path());
            scratch_dir = Some(dir);
            let memory = if matches!(spec.part, Part::Coder) {
                let events = session.memory().await?;
                match memory::Memory::open(&state, events).await {
                    Ok(m) => Some(Arc::new(m)),
                    Err(e) => {
                        warn!("session memory unavailable: {e:#}");
                        None
                    }
                }
            } else {
                None
            };
            let (system, tools): (&'static str, Registry) = match spec.part {
                // after the workspace is made: its AGENTS.md is part of the prompt
                Part::Coder => (
                    Box::leak(
                        format!(
                            "{}\nScratch ($DIRIGENT_SCRATCH): {}\n{}",
                            build_system_prompt(workdir, environment),
                            scratch.display(),
                            memory
                                .as_ref()
                                .map(|m| format!(
                                    "Session memory ($DIRIGENT_MEMORY): {}\n",
                                    m.path.display()
                                ))
                                .unwrap_or_default()
                        )
                        .into_boxed_str(),
                    ),
                    Registry::coder(&cli.control_http, lease.tokens())?,
                ),
                Part::Dirigent => {
                    let director = Arc::new(Director::new(
                        &id,
                        lease.tokens(),
                        &cli.chlive_url,
                        &cli.control_http,
                    )?);
                    tokio::spawn(dirigent::follow(director.clone(), cli.chlive_url.clone()));
                    (DIRIGENT_PROMPT, Registry::new(director.tools()))
                }
            };
            let agent = Agent {
                system,
                models,
                tools: Arc::new(tools.with_attachments(
                    &cli.control_http,
                    lease.tokens(),
                    matches!(spec.part, Part::Coder),
                )?),
                workdir,
                checkpoints,
                mirror,
                scratch: Some(scratch),
                memory,
                secrets: Secrets::new(lease.tokens()),
            };
            anyhow::Ok((agent, log))
        };
        // A stop while the event service is down cannot depend on a journal ack.
        // Once ready, the agent owns graceful turn completion and checkpointing.
        let mut cancel = stop.when.clone();
        let (agent, log) = tokio::select! {
            biased;
            _ = cancel.wait_for(Option::is_some) => return Ok(()),
            result = tokio::time::timeout(Duration::from_secs(600), setup) => {
                result.context("workspace startup timed out after 10 minutes")??
            }
        };
        lease.progress(Startup::Ready);
        info!(
            session = id,
            player,
            epoch = lease.epoch,
            chlive = cli.chlive_url,
            provider = ?spec.provider,
            model = spec.model,
            effort = ?spec.effort,
            part = ?spec.part,
            workdir = %workdir.display(),
            "running the session"
        );
        let detach = Detach {
            epoch: lease.epoch,
            when: stop.when.clone(),
        };
        agent.run(&mut session, log, detach).await
    };
    let mut failed_write = false;
    let result = tokio::select! {
        r = run => Some(r),
        _ = writer_closed => {
            failed_write = true;
            Some(Err(anyhow::anyhow!("session journal writer stopped")))
        }
        _ = lease.lost() => None,
    };
    if let Some(dir) = scratch_dir {
        tools::bash::close_browser(dir.path()).await;
    }
    if let Some(hook) = hook {
        hook.end().await;
    }
    let Some(result) = result else {
        anyhow::bail!("the session's lease is lost to another player");
    };
    // Do not wait on the same failed dependency to report that startup failed.
    let phase = lease.phase();
    if result.is_err() && phase != Startup::Ready {
        lease.progress(if phase == Startup::Events {
            Startup::EventsFailed
        } else {
            Startup::WorkspaceFailed
        });
    }
    if let (Err(e), false) = (&result, failed_write || phase == Startup::Events) {
        let failed = Event::PlayerFailed {
            epoch: lease.epoch,
            error: format!("{e:#}"),
        };
        let _ = tokio::time::timeout(Duration::from_secs(5), session.publish(&failed)).await;
    }
    if let Some(reporter) = reporter {
        let _ = tokio::time::timeout(Duration::from_secs(60), async {
            reporter.lock().await.report().await
        })
        .await;
    }
    if result.is_ok() && *stop.outside.borrow() {
        info!("handing the session over");
        lease.handoff().await;
    } else {
        lease.release().await;
    }
    result
}

/// What makes the session's [`Model`] of its settings, with the lease's credentials for either
/// provider (control sends the one the settings pay with). With `--mock`, the same mock always.
fn model_maker(cli: &'static Args, lease: &Lease, session: String) -> agent::MakeModel {
    let (key, plan) = (lease.anthropic_key(), lease.plan_tokens());
    let mock: Option<Arc<dyn Provider>> = cli
        .mock
        .then(|| Arc::new(provider::mock::MockProvider::long()) as Arc<dyn Provider>);
    Box::new(move |settings| {
        let (key, plan, session, mock) = (key.clone(), plan.clone(), session.clone(), mock.clone());
        Box::pin(async move {
            let (context_window, window_source) =
                context::window(cli, &settings, &key, &plan).await;
            let provider: Arc<dyn Provider> = match (mock, settings.provider) {
                (Some(mock), _) => mock,
                (None, ModelProvider::Anthropic) => Arc::new(
                    provider::genai::GenaiProvider::anthropic(key, cli.base_url.clone())?,
                ),
                (None, ModelProvider::Chatgpt) => {
                    Arc::new(provider::genai::GenaiProvider::chatgpt(
                        plan,
                        cli.openai_base_url.clone(),
                        session,
                    )?)
                }
            };
            let (title_model, title_effort) = match settings.provider {
                ModelProvider::Anthropic => ("claude-haiku-5-5".to_string(), None),
                ModelProvider::Chatgpt => (settings.model.clone(), Some(Effort::Low)),
            };
            Ok(Model {
                settings,
                provider,
                context_window,
                window_source,
                title_model: cli.title_model.clone().unwrap_or(title_model),
                title_effort,
            })
        })
    })
}

fn uuid(s: &str, what: &str) -> anyhow::Result<String> {
    Ok(uuid::Uuid::parse_str(s)
        .with_context(|| format!("{what} {s}: not a UUID"))?
        .to_string())
}

fn build_system_prompt(workdir: &Path, environment: &str) -> String {
    let mut prompt = SYSTEM_PROMPT
        .replace("{environment}", environment.trim())
        .trim_end()
        .to_string();
    let mut ctx = String::new();
    let mut previous = String::new();
    for name in ["AGENTS.md", "CLAUDE.md"] {
        let path = workdir.join(name);
        if let Ok(text) = std::fs::read_to_string(&path) {
            if text.trim_end().is_empty() || text.trim_end() == previous.trim_end() {
                continue;
            }
            ctx.push_str(&format!(
                "\n<project_instructions path=\"{}\">\n{}\n</project_instructions>",
                path.display(),
                text.trim_end()
            ));
            previous = text;
        }
    }
    if !ctx.is_empty() {
        prompt.push_str("\n\n<project_context>");
        prompt.push_str(&ctx);
        prompt.push_str("\n</project_context>");
    }
    prompt.push_str(&format!("\n\nWorking directory: {}\n", workdir.display()));
    prompt
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identical_project_instructions_are_included_once() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("AGENTS.md"), "project rule\n").unwrap();
        let other = dir.path().join("CLAUDE.md");
        std::fs::write(&other, "project rule").unwrap();
        let prompt = build_system_prompt(dir.path(), ENVIRONMENT);
        assert_eq!(prompt.matches("project rule").count(), 1);
        std::fs::write(other, "different rule").unwrap();
        let prompt = build_system_prompt(dir.path(), ENVIRONMENT);
        assert!(prompt.contains("project rule") && prompt.contains("different rule"));
    }

    #[test]
    fn the_system_prompt_says_where_the_player_runs() {
        let dir = tempfile::tempdir().unwrap();
        let vm = build_system_prompt(dir.path(), ENVIRONMENT);
        assert!(vm.contains("# Environment\n\n- You run as root on NixOS"));
        let mac = build_system_prompt(dir.path(), "- You run as adam on macOS 15.\n");
        assert!(mac.contains("# Environment\n\n- You run as adam on macOS 15.\n\n# Reporting"));
        assert!(!mac.contains("NixOS") && !mac.contains("{environment}"));
    }
}
