//! dirigent's command line. It signs you in to a dirigent (with Google, as the web does),
//! links the accounts your sessions' model calls are paid with (a ChatGPT plan, whose sign-in
//! comes back to a listener only a process on your machine can have; an Anthropic API key),
//! keeps the secrets their tools get, and mirrors a session's workspace into a folder here.

mod api;
mod credentials;
mod google;
mod host;
mod import;
mod loopback;
mod oauth;
mod output;
mod sync;
mod version;

use std::path::PathBuf;
use std::time::Duration;

use anyhow::Context;
use clap::builder::styling::{AnsiColor, Styles};
use clap::{Parser, Subcommand, ValueEnum};
use serde::Deserialize;
use serde_json::json;

use crate::api::Api;
use crate::credentials::{Auth, Credentials};
use crate::loopback::Loopback;

/// The hidden first argument that makes this binary a player (`dirigent worker` runs its players so).
pub const PLAYER: &str = "__player";

const HELP_STYLES: Styles = Styles::styled()
    .header(AnsiColor::BrightMagenta.on_default().bold())
    .usage(AnsiColor::BrightMagenta.on_default().bold())
    .literal(AnsiColor::BrightCyan.on_default())
    .placeholder(AnsiColor::BrightYellow.on_default())
    .valid(AnsiColor::BrightGreen.on_default())
    .invalid(AnsiColor::BrightRed.on_default())
    .error(AnsiColor::BrightRed.on_default().bold());

#[derive(Parser)]
#[command(
    name = "dirigent",
    about = "dirigent's command line",
    version = dirigent_player::version(),
    styles = HELP_STYLES
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// Sign in to a dirigent: with Google, in your browser (or, in its dev auth, as `--as`).
    Login {
        /// The dirigent's address, the web's (its API is its `/api`).
        url: String,
        /// The address is control's own API, not the web's.
        #[arg(long)]
        control: bool,
        /// In a dirigent's `declared` auth (dev): who to be.
        #[arg(long = "as", default_value = "user:dev")]
        subject: String,
        /// Print the sign-in's address rather than opening a browser.
        #[arg(long)]
        no_browser: bool,
    },
    /// Sign out: the Google sign-in is revoked and forgotten.
    Logout,
    /// Check API, worker control and event connectivity from this machine.
    Doctor {
        /// Probe a web origin without using saved credentials or worker overrides.
        #[arg(long)]
        url: Option<String>,
        /// Print a machine-readable report.
        #[arg(long)]
        json: bool,
    },
    /// Who you are to the dirigent, and the accounts you've linked.
    Whoami,
    /// This CLI's version, and what the dirigent you're signed in to runs: control, the
    /// players' VM image and system, Postgres, ClickHouse, the install's pods (in Kubernetes)
    /// and your connected hosts. For bug reports.
    Version {
        /// As JSON: `{"cli", "about" (control's `GET /about`), "hosts"}`.
        #[arg(long)]
        json: bool,
    },
    /// Link an account your sessions run on, held by dirigent: a ChatGPT plan, signed in in your
    /// browser; an Anthropic API key, typed (hidden) or on stdin.
    Link {
        account: Account,
        #[arg(long)]
        no_browser: bool,
    },
    /// Unlink an account: dirigent revokes its grant (or forgets the key).
    Unlink { account: Account },
    /// The secrets your sessions' tools get, by name: for all your sessions, or one's
    /// (`--session`), which wins. Values are never shown again. `GITHUB_TOKEN` is git's for
    /// GitHub too: a session on a private repository clones it with it.
    Secret {
        #[command(subcommand)]
        command: SecretCommand,
    },
    /// The models your ChatGPT plan has.
    Models,
    /// Mirror a session's workspace into a folder here, kept as the session changes it (to
    /// read: a file you change that the session changes too is moved aside to `<file>.local`).
    /// Needs git.
    Sync {
        /// The session's id.
        session: String,
        /// The folder; by default `./<the session's title>`.
        dir: Option<PathBuf>,
        /// chlive's WebSocket, when signed in to control's own API (`login --control`).
        #[arg(long, env = "DIRIGENT_CHLIVE")]
        chlive: Option<String>,
        /// Sync once, then exit, rather than keep following the session.
        #[arg(long)]
        once: bool,
    },
    /// Connect and manage outbound workers (~/.config/dirigent/worker.toml).
    #[command(alias = "host")]
    Worker {
        #[command(subcommand)]
        command: HostCommand,
    },
    /// Make another agent's session here a dirigent session that goes on from where it was:
    /// its conversation (thinking kept to read, tool output redacted), on the project's git remote
    /// with the files as they are here. Not started: your next message starts it.
    Import {
        agent: ImportAgent,
        /// Its id (or its transcript's path); by default the last one of this directory.
        session: Option<String>,
        /// The project, when it isn't where the session worked.
        #[arg(long)]
        dir: Option<PathBuf>,
        /// The model it goes on with; by default the one it had.
        #[arg(long)]
        model: Option<String>,
        #[arg(long)]
        effort: Option<ImportEffort>,
        /// Who its model calls are paid to; by default the agent's (Claude Code: Anthropic;
        /// Codex: your ChatGPT plan).
        #[arg(long)]
        provider: Option<ImportProvider>,
        /// Show what would be imported, and import nothing.
        #[arg(long)]
        dry_run: bool,
        /// Import it into a new session, though it was imported before.
        #[arg(long)]
        again: bool,
        /// Keep what looks like secrets as it is.
        #[arg(long)]
        no_redact: bool,
        /// chlive's WebSocket, when signed in to control's own API (`login --control`).
        #[arg(long, env = "DIRIGENT_CHLIVE")]
        chlive: Option<String>,
    },
}

#[derive(Clone, Copy, ValueEnum)]
enum Account {
    /// A ChatGPT plan (Plus or Pro).
    Chatgpt,
    /// An Anthropic API key, which your Anthropic sessions run on rather than the install's.
    Anthropic,
}

#[derive(Clone, Copy, ValueEnum)]
enum ImportAgent {
    /// Claude Code (~/.claude/projects).
    ClaudeCode,
    /// Codex (~/.codex/sessions).
    Codex,
}

#[derive(Clone, Copy, ValueEnum)]
enum ImportEffort {
    Low,
    Medium,
    High,
    Max,
}

#[derive(Clone, Copy, ValueEnum)]
enum ImportProvider {
    Anthropic,
    Chatgpt,
}

#[derive(Subcommand)]
enum HostCommand {
    /// Authenticate this machine and start its service. Temporary and one-shot workers stay in the foreground.
    Up(host::enroll::Up),
    /// Run the configured worker in the foreground (service entry point).
    Run,
    /// Stop the local service. Players already running keep their leases.
    Down,
    /// Create a private one-use enrollment file, valid for ten minutes.
    Grant {
        file: std::path::PathBuf,
        #[arg(long)]
        shared: bool,
    },
    /// List workers, availability and capacity.
    List {
        /// Print the worker records as JSON.
        #[arg(long)]
        json: bool,
    },
    /// Finish existing sessions but take no more.
    Drain { id: String },
    /// Accept work again.
    Resume { id: String },
    /// Remove a worker and invalidate its leases.
    Revoke { id: String },
    /// Forget the local machine credential. Revoke it separately on control.
    Logout,
    /// Show this worker's connection, service and sessions.
    Status {
        /// Include service paths, retained workspaces and recent log entries.
        #[arg(short, long)]
        verbose: bool,
        /// Print the full report as JSON.
        #[arg(long)]
        json: bool,
    },
}

#[derive(Subcommand)]
enum SecretCommand {
    /// Set a secret: its value typed (hidden) or on stdin.
    Set {
        /// Its name, the variable the tools get (e.g. GITHUB_TOKEN).
        name: String,
        /// Only this session's (its id); without, all your sessions'.
        #[arg(long)]
        session: Option<String>,
    },
    /// The names of the secrets.
    List {
        #[arg(long)]
        session: Option<String>,
    },
    /// Remove a secret.
    Rm {
        name: String,
        #[arg(long)]
        session: Option<String>,
    },
}

#[derive(Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
enum AuthMode {
    Declared,
    Oidc { cli: Option<CliClient> },
}

#[derive(Deserialize)]
struct CliClient {
    client_id: String,
    client_secret: String,
}

#[derive(Deserialize)]
struct Me {
    subject: String,
    chatgpt: Option<Link>,
    anthropic: Option<Hint>,
}

#[derive(Deserialize)]
struct Hint {
    hint: String,
}

#[derive(Deserialize)]
struct Link {
    email: String,
    broken: Option<String>,
}

#[derive(Deserialize)]
struct Started {
    url: String,
    state: String,
}

#[derive(Deserialize)]
struct Linked {
    email: String,
}

#[derive(Deserialize)]
struct Model {
    slug: String,
    display_name: String,
}

#[tokio::main]
async fn main() {
    // a player `dirigent worker` runs, in a process of its own: its arguments are the player's
    let mut args = std::env::args_os();
    if args.nth(1).is_some_and(|a| a == PLAYER) {
        let player =
            dirigent_player::Args::parse_from(std::iter::once("player".into()).chain(args));
        if let Err(e) = dirigent_player::run(player).await {
            eprintln!("player: {e:#}");
            std::process::exit(1);
        }
        return;
    }
    if let Err(e) = run(Cli::parse()).await {
        eprintln!("dirigent: {e:#}");
        std::process::exit(1);
    }
}

async fn run(cli: Cli) -> anyhow::Result<()> {
    let http = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        .timeout(Duration::from_secs(60))
        .build()?;
    match cli.command {
        Command::Login {
            url,
            control,
            subject,
            no_browser,
        } => {
            let url = url.trim_end_matches('/');
            let api = if control {
                url.to_string()
            } else {
                format!("{url}/api")
            };
            let mode: AuthMode = http
                .get(format!("{api}/auth"))
                .send()
                .await
                .with_context(|| format!("reaching {api}"))?
                .error_for_status()?
                .json()
                .await
                .with_context(|| format!("{api}/auth isn't a dirigent's"))?;
            let auth = match mode {
                AuthMode::Declared => Auth::Declared { subject },
                AuthMode::Oidc { cli: None } => anyhow::bail!(
                    "this dirigent has no sign-in for its CLI (control's --oidc-cli-client-id)"
                ),
                AuthMode::Oidc {
                    cli:
                        Some(CliClient {
                            client_id,
                            client_secret,
                        }),
                } => {
                    let (id_token, refresh_token) =
                        google::sign_in(&http, &client_id, &client_secret, !no_browser).await?;
                    Auth::Oidc {
                        client_id,
                        client_secret,
                        id_token,
                        refresh_token,
                    }
                }
            };
            let path = credentials::path()?;
            credentials::save(&path, &Credentials { api, auth })?;
            let mut api = Api::signed_in(http)?;
            let me: Me = api.get("/me").await?;
            println!("Signed in as {}", me.subject);
        }
        Command::Logout => {
            let path = credentials::path()?;
            if let Some(Credentials {
                auth:
                    Auth::Oidc {
                        refresh_token: Some(refresh),
                        ..
                    },
                ..
            }) = credentials::load(&path)?
            {
                google::revoke(&http, &refresh).await?;
            }
            credentials::remove(&path)?;
            println!("Signed out");
        }
        Command::Doctor { url, json } => {
            if !host::doctor::run(url, json).await? {
                std::process::exit(1);
            }
        }
        Command::Whoami => {
            let mut api = Api::signed_in(http)?;
            let me: Me = api.get("/me").await?;
            let about: version::About = api.get("/about").await?;
            let chatgpt = match me.chatgpt {
                None => "Not linked · dirigent link chatgpt".into(),
                Some(Link {
                    email,
                    broken: None,
                }) => email,
                Some(Link {
                    email,
                    broken: Some(why),
                }) => format!("{email} · {why} · dirigent link chatgpt"),
            };
            let anthropic = me.anthropic.map_or_else(
                || "no key · dirigent link anthropic".to_string(),
                |h| format!("your key …{}", h.hint),
            );
            if output::interactive() {
                let mut out = format!("{}\n", output::title(&me.subject));
                output::field(&mut out, "Server", &api.creds.api);
                output::field(
                    &mut out,
                    "Version",
                    &format!(
                        "{} server · {} CLI",
                        about.control.version,
                        dirigent_player::version()
                    ),
                );
                output::field(&mut out, "ChatGPT", &chatgpt);
                output::field(&mut out, "Anthropic", &anthropic);
                print!("{out}");
            } else {
                println!("{} at {}", me.subject, api.creds.api);
                println!(
                    "dirigent {}, this CLI {}",
                    about.control.version,
                    dirigent_player::version()
                );
                println!("ChatGPT: {chatgpt}\nAnthropic: {anthropic}");
            }
        }
        Command::Link {
            account: Account::Chatgpt,
            no_browser,
        } => {
            let mut api = Api::signed_in(http)?;
            let lb = Loopback::bind().await?;
            let started: Started = api
                .post("/links/chatgpt/start", &json!({ "port": lb.port }))
                .await?;
            loopback::open(&started.url, !no_browser);
            let query = lb
                .wait(
                    &started.state,
                    Duration::from_secs(300),
                    "ChatGPT is linked to dirigent. You can close this tab.",
                )
                .await?;
            if let Some(error) = query.get("error") {
                anyhow::bail!("ChatGPT wasn't linked: {error}");
            }
            let linked: Linked = api.post("/links/chatgpt/finish", &query).await?;
            println!("Linked ChatGPT: {}", linked.email);
        }
        Command::Unlink {
            account: Account::Chatgpt,
        } => {
            let mut api = Api::signed_in(http)?;
            api.delete("/links/chatgpt").await?;
            println!("Unlinked ChatGPT");
        }
        Command::Link {
            account: Account::Anthropic,
            ..
        } => {
            let mut api = Api::signed_in(http)?;
            let key = hidden("Anthropic API key: ")?;
            let saved: Hint = api.put("/links/anthropic", &json!({ "key": key })).await?;
            println!(
                "Anthropic: your key …{} (your sessions run on it)",
                saved.hint
            );
        }
        Command::Unlink {
            account: Account::Anthropic,
        } => {
            let mut api = Api::signed_in(http)?;
            api.delete("/links/anthropic").await?;
            println!("Removed your Anthropic key");
        }
        Command::Secret { command } => {
            let mut api = Api::signed_in(http)?;
            let base = |session: &Option<String>| match session {
                Some(s) => format!("/sessions/{s}/secrets"),
                None => "/secrets".into(),
            };
            match command {
                SecretCommand::Set { name, session } => {
                    let value = hidden(&format!("{name}: "))?;
                    let path = format!("{}/{name}", base(&session));
                    api.put_empty(&path, &json!({ "value": value })).await?;
                    println!("Set {name}");
                }
                SecretCommand::List { session } => {
                    let names: Vec<String> = api.get(&base(&session)).await?;
                    if names.is_empty() && output::interactive() {
                        println!("No secrets set. Use dirigent secret set NAME.");
                    }
                    for name in names {
                        println!("{name}");
                    }
                }
                SecretCommand::Rm { name, session } => {
                    api.delete(&format!("{}/{name}", base(&session))).await?;
                    println!("Removed {name}");
                }
            }
        }
        Command::Version { json } => {
            let cli = dirigent_player::version();
            let fetched = async {
                let mut api = Api::signed_in(http)?;
                let (about, hosts) = version::fetch(&mut api).await?;
                anyhow::Ok((api.creds.api, about, hosts))
            };
            match (fetched.await, json) {
                (Ok((_, about, hosts)), true) => {
                    let all = json!({ "cli": cli, "about": about, "hosts": hosts });
                    println!("{}", serde_json::to_string_pretty(&all)?);
                }
                (Ok((url, about, hosts)), false) => {
                    print!("{}", version::render(cli, &url, &about, &hosts))
                }
                // the CLI's own, whatever the dirigent's
                (Err(e), _) => {
                    if json {
                        println!("{}", json!({"cli": cli}));
                    } else {
                        println!("CLI  {cli}");
                    }
                    return Err(e);
                }
            }
        }
        Command::Models => {
            let mut api = Api::signed_in(http)?;
            let models: Vec<Model> = api.get("/links/chatgpt/models").await?;
            let width = models
                .iter()
                .map(|m| m.slug.chars().count())
                .max()
                .unwrap_or(0);
            if models.is_empty() && output::interactive() {
                println!("No ChatGPT models available.");
            }
            for m in models {
                if output::interactive() {
                    println!(
                        "{}  {}",
                        output::title(&format!("{:<width$}", m.slug)),
                        output::clean(&m.display_name)
                    );
                } else {
                    println!("{}\t{}", m.slug, m.display_name);
                }
            }
        }
        Command::Sync {
            session,
            dir,
            chlive,
            once,
        } => sync::sync(Api::signed_in(http)?, &session, dir, chlive, once).await?,
        Command::Worker { command } => {
            use host::{enroll, service};
            match command {
                HostCommand::Run | HostCommand::Up(_) => {
                    tracing_subscriber::fmt()
                        .with_env_filter(
                            tracing_subscriber::EnvFilter::try_from_default_env()
                                .unwrap_or_else(|_| "dirigent=info".into()),
                        )
                        .with_writer(std::io::stderr)
                        .with_target(false)
                        .with_ansi(
                            std::io::IsTerminal::is_terminal(&std::io::stderr())
                                && std::env::var_os("NO_COLOR").is_none(),
                        )
                        .init();
                    let up = match command {
                        HostCommand::Up(args) => Some(args),
                        _ => None,
                    };
                    enroll::up(http, up).await?;
                }
                HostCommand::Grant { file, shared } => {
                    enroll::grant(Api::signed_in(http)?, &file, shared).await?
                }
                HostCommand::List { json } => enroll::list(Api::signed_in(http)?, json).await?,
                HostCommand::Drain { id } => {
                    enroll::policy(Api::signed_in(http)?, &id, Some(true)).await?
                }
                HostCommand::Resume { id } => {
                    enroll::policy(Api::signed_in(http)?, &id, Some(false)).await?
                }
                HostCommand::Revoke { id } => {
                    enroll::policy(Api::signed_in(http)?, &id, None).await?
                }
                HostCommand::Logout => {
                    credentials::remove(&enroll::path()?)?;
                    eprintln!(
                        "Local worker credential removed. This does not revoke a remote registration."
                    );
                }
                HostCommand::Down => service::uninstall().await?,
                HostCommand::Status { json, verbose } => {
                    let status = host::status::status(http).await?;
                    match json {
                        true => println!("{}", serde_json::to_string_pretty(&status)?),
                        false => print!("{}", host::status::render(&status, verbose)),
                    }
                }
            }
        }
        Command::Import {
            agent,
            session,
            dir,
            model,
            effort,
            provider,
            dry_run,
            again,
            no_redact,
            chlive,
        } => {
            use dirigent_protocol::control::{Effort, Provider};
            let ask = import::Import {
                agent: match agent {
                    ImportAgent::ClaudeCode => import::Agent::ClaudeCode,
                    ImportAgent::Codex => import::Agent::Codex,
                },
                session,
                dir,
                model,
                effort: effort.map(|e| match e {
                    ImportEffort::Low => Effort::Low,
                    ImportEffort::Medium => Effort::Medium,
                    ImportEffort::High => Effort::High,
                    ImportEffort::Max => Effort::Max,
                }),
                provider: provider.map(|p| match p {
                    ImportProvider::Anthropic => Provider::Anthropic,
                    ImportProvider::Chatgpt => Provider::Chatgpt,
                }),
                dry_run,
                again,
                redact: !no_redact,
                chlive,
            };
            import::import(Api::signed_in(http)?, ask).await?
        }
    }
    Ok(())
}

/// A secret: typed without echo on a terminal, else stdin's (without its last line ending).
fn hidden(prompt: &str) -> anyhow::Result<String> {
    use std::io::{IsTerminal, Read};
    let value = if std::io::stdin().is_terminal() {
        rpassword::prompt_password(prompt)?
    } else {
        let mut value = String::new();
        std::io::stdin().read_to_string(&mut value)?;
        value.trim_end_matches(['\n', '\r']).to_string()
    };
    anyhow::ensure!(!value.is_empty(), "nothing was given");
    Ok(value)
}
