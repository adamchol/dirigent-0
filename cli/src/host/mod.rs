//! Outbound worker. Every player takes its own lease and connects directly to chlive.
//! Only managed directories under the worker's roots may be removed by Forget.
pub mod doctor;
pub mod enroll;
mod runtime;

pub mod service;
pub mod status;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Context;
use dirigent_player::control_socket::{self, Inbound};
use dirigent_protocol::control::pb;
use dirigent_protocol::control::pb::players_client::PlayersClient;
use serde::Deserialize;
use tokio_stream::wrappers::ReceiverStream;
use tracing::{info, warn};

use crate::api::Api;

/// The longest wait before connecting again.
const MAX_BACKOFF: Duration = Duration::from_secs(30);

/// What the host is and where it runs players, from `worker.toml`.
#[derive(Debug, Default, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Config {
    /// dirigent's address, the web's (`https://dirigent.example.com`): its API is at `/api`,
    /// chlive at `/live`, and control at `/connect`. By default, the
    /// signed-in API's.
    pub url: Option<String>,
    /// Optional API and event endpoint overrides. Independent of worker transport.
    pub api: Option<String>,
    pub chlive: Option<String>,
    /// Only set for a direct gRPC route. Never silently change transport.
    #[serde(alias = "players")]
    pub control_grpc: Option<String>,
    /// The host's name, how sessions are placed on it: by default, this machine's.
    pub name: Option<String>,
    /// Where sessions' directories go; by default `~/dirigent`.
    pub roots: Vec<PathBuf>,
    /// How many players it runs at once (2 by default).
    pub slots: Option<u32>,
    /// Words for what it has (e.g. `xcode`), shown with it.
    pub labels: Vec<String>,
    /// What the players' system prompt says of it, besides what's found (its system, user).
    pub environment: Option<String>,
    /// More of the players' arguments (see `dirigent __player --help`).
    pub player_args: Vec<String>,
    pub enrollment_file: Option<PathBuf>,
    pub native: bool,
    pub no_container: bool,
    pub allow_all: bool,
    pub allow: Vec<PathBuf>,
    pub engine: Option<String>,
    pub image: Option<String>,
    pub disk: Option<u32>,
    pub cpu: Option<u32>,
    pub memory: Option<u32>,
    pub kopia_token_file: Option<PathBuf>,
    #[serde(skip)]
    pub once: bool,
    #[serde(skip)]
    pub temporary: bool,
    #[serde(skip)]
    pub scope: String,
}

/// Where the host reaches dirigent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoints {
    pub api: String,
    pub chlive: String,
    pub control: String,
}

fn check_origin(url: &str, key: &str) -> anyhow::Result<()> {
    let parsed = reqwest::Url::parse(url).with_context(|| format!("invalid {key} address"))?;
    anyhow::ensure!(
        (url.starts_with("https://") || url.starts_with("http://"))
            && parsed.path() == "/"
            && parsed.username().is_empty()
            && parsed.password().is_none()
            && parsed.query().is_none()
            && parsed.fragment().is_none(),
        "{key} must be an http(s) origin without credentials or a path"
    );
    Ok(())
}

impl Endpoints {
    fn transport(&self) -> &'static str {
        if control_socket::is_web(&self.control) {
            "WebSocket"
        } else {
            "direct gRPC"
        }
    }
}

impl Config {
    /// The config at `path`; none there, the defaults.
    pub fn load(path: &Path) -> anyhow::Result<Config> {
        match std::fs::read_to_string(path) {
            Ok(text) => {
                toml::from_str(&text).with_context(|| format!("reading {}", path.display()))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
            Err(e) => Err(e).with_context(|| format!("reading {}", path.display())),
        }
    }

    /// Its endpoints, `signed_in` the API the CLI is signed in to.
    pub fn endpoints(&self, signed_in: &str) -> anyhow::Result<Endpoints> {
        let origin = match &self.url {
            Some(url) => Some(url.trim_end_matches('/').to_string()),
            None => self
                .api
                .as_deref()
                .unwrap_or(signed_in)
                .trim_end_matches('/')
                .strip_suffix("/api")
                .map(str::to_string),
        };
        if let Some(base) = &origin {
            check_origin(base, "url")?;
        }
        let from = |what: &str, given: &Option<String>, derived: Option<String>| {
            given.clone().or(derived).with_context(|| {
                format!("Missing {what} endpoint. Set url or {what} in worker.toml.")
            })
        };
        let api = from(
            "api",
            &self.api,
            origin.as_ref().map(|o| format!("{o}/api")),
        )
        .or_else(|_| Ok::<_, anyhow::Error>(signed_in.to_string()))?;
        let socket = |path: &str| {
            origin
                .as_ref()
                .map(|o| format!("{}/{path}", o.replacen("http", "ws", 1)))
        };
        let control = match &self.control_grpc {
            Some(url) => {
                check_origin(url, "control_grpc")?;
                url.clone()
            }
            None => {
                let base = origin.as_deref().unwrap_or(&api);
                check_origin(base, "url")?;
                format!(
                    "{}/connect",
                    base.trim_end_matches('/').replacen("http", "ws", 1)
                )
            }
        };
        Ok(Endpoints {
            api,
            chlive: from("chlive", &self.chlive, socket("live"))?,
            control,
        })
    }

    pub fn slots(&self) -> u32 {
        if self.once {
            1
        } else {
            self.slots.unwrap_or(2).max(1)
        }
    }

    /// The roots, `~` expanded; by default `~/dirigent`.
    pub fn roots(&self) -> Vec<PathBuf> {
        if self.roots.is_empty() {
            return vec![expand(Path::new("~/dirigent"))];
        }
        self.roots.iter().map(|r| expand(r)).collect()
    }
}

/// `path` with a leading `~` as the home directory.
fn expand(path: &Path) -> PathBuf {
    match (path.strip_prefix("~"), std::env::var_os("HOME")) {
        (Ok(rest), Some(home)) => PathBuf::from(home).join(rest),
        _ => path.to_path_buf(),
    }
}

/// The config's path: `$DIRIGENT_HOST_CONFIG`, or `dirigent/worker.toml` beside the credentials.
pub fn config_path() -> anyhow::Result<PathBuf> {
    if let Some(path) = std::env::var_os("DIRIGENT_WORKER_CONFIG")
        .or_else(|| std::env::var_os("DIRIGENT_HOST_CONFIG"))
    {
        return Ok(PathBuf::from(path));
    }
    let creds = crate::credentials::path()?;
    Ok(creds.with_file_name("worker.toml"))
}

/// The host's name, how sessions are placed on it: the config's, or this machine's.
pub async fn name(config: &Config) -> String {
    if let Some(name) = &config.name {
        return name.clone();
    }
    match service::output("hostname", &["-s"]).await {
        Ok(name) if !name.trim().is_empty() => name.trim().to_string(),
        _ => "host".into(),
    }
}

/// The machine, as the host says it is.
struct Machine {
    name: String,
    os: &'static str,
    arch: &'static str,
    /// Its system's name and version (`macOS 15.2`, `Ubuntu 24.04.1 LTS`).
    system: String,
    cpus: u32,
    memory: u32,
    user: String,
}

impl Machine {
    async fn here(config: &Config) -> Machine {
        // `macos`, `linux`: as the protocol says it
        let os = std::env::consts::OS;
        let output = |cmd: &str, args: &[&str]| {
            let mut c = tokio::process::Command::new(cmd);
            c.args(args).stdin(Stdio::null()).stderr(Stdio::null());
            async move {
                let out = c.output().await.ok()?;
                let text = String::from_utf8(out.stdout).ok()?.trim().to_string();
                (out.status.success() && !text.is_empty()).then_some(text)
            }
        };
        let (system, memory) = match os {
            "macos" => (
                output("sw_vers", &["-productVersion"])
                    .await
                    .map_or("macOS".into(), |v| format!("macOS {v}")),
                output("sysctl", &["-n", "hw.memsize"])
                    .await
                    .and_then(|b| b.parse::<u64>().ok())
                    .unwrap_or(0),
            ),
            _ => (
                std::fs::read_to_string("/etc/os-release")
                    .ok()
                    .and_then(|r| {
                        r.lines()
                            .find_map(|l| l.strip_prefix("PRETTY_NAME="))
                            .map(|n| n.trim_matches('"').to_string())
                    })
                    .unwrap_or_else(|| "Linux".into()),
                std::fs::read_to_string("/proc/meminfo")
                    .ok()
                    .and_then(|m| {
                        let kib = m.lines().find_map(|l| l.strip_prefix("MemTotal:"))?;
                        kib.trim().trim_end_matches("kB").trim().parse::<u64>().ok()
                    })
                    .map_or(0, |kib| kib * 1024),
            ),
        };
        let name = name(config).await;
        Machine {
            name,
            os,
            arch: std::env::consts::ARCH,
            system,
            cpus: std::thread::available_parallelism().map_or(1, |n| n.get() as u32),
            memory: (memory >> 30) as u32,
            user: std::env::var("USER").unwrap_or_else(|_| "root".into()),
        }
    }

    /// Its one-line name in the sessions' logs.
    fn label(&self) -> String {
        format!("{} ({}, {})", self.name, self.system, self.arch)
    }

    /// What the players' system prompt says of it.
    fn environment(&self, config: &Config) -> String {
        let mut text = format!(
            "- You run as `{}` on {}, a {} machine of the user's ({}), with network access.\n\
             - Tools are what this machine has installed: check with `command -v` before relying \
             on one. Don't install software system-wide unless the task asks for it; use the \
             project's own tooling, or a virtual environment in the project.\n",
            self.user, self.name, self.system, self.arch
        );
        if let Some(more) = config.environment.as_deref().map(str::trim) {
            if !more.is_empty() {
                text.push_str(&format!("- {more}\n"));
            }
        }
        text
    }
}

struct Active {
    dir: PathBuf,
    player: String,
    cancel: Option<tokio::sync::oneshot::Sender<()>>,
}

/// The host's players: running, by session.
#[derive(Default)]
struct Players {
    active: Mutex<HashMap<String, Active>>,
    accepted: std::sync::atomic::AtomicBool,
    exited: tokio::sync::Notify,
}

impl Players {
    fn accepted(&self) -> bool {
        self.accepted.load(std::sync::atomic::Ordering::Relaxed)
    }
    fn running(&self) -> usize {
        self.active.lock().unwrap().len()
    }

    // Control sees the lease release before the OS reaps the process. A retry
    // must not overlap it, but should not fail just because it is exiting.
    async fn available(&self, session: &str, slots: u32) -> bool {
        tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                {
                    let active = self.active.lock().unwrap();
                    if active.len() < slots as usize && !active.contains_key(session) {
                        return;
                    }
                }
                self.exited.notified().await;
            }
        })
        .await
        .is_ok()
    }
}

/// Run the host until it's stopped: connected to control, and again when the connection breaks.
pub async fn run(token: String, mut config: Config, endpoints: Endpoints) -> anyhow::Result<()> {
    config.prepare().await?;
    let roots = config.roots();
    for root in &roots {
        std::fs::create_dir_all(root).with_context(|| format!("making {}", root.display()))?;
    }
    let machine = Machine::here(&config).await;
    let capacity = match config.slots() {
        1 => "1 slot".into(),
        n => format!("{n} slots"),
    };
    info!(
        "{} · {} · {capacity}",
        machine.system,
        crate::output::runtimes(config.native, !config.no_container)
    );
    let players: Arc<Players> = Default::default();
    let mut backoff = Duration::from_millis(500);
    loop {
        let since = tokio::time::Instant::now();
        let connected = connect(&token, &config, &endpoints, &roots, &machine, &players).await;
        if since.elapsed() >= MAX_BACKOFF {
            backoff = Duration::from_millis(500);
        }
        if config.once && players.accepted() {
            while players.running() > 0 {
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
            return Ok(());
        }
        if let Err(e) = &connected {
            if let Some(status) = e.downcast_ref::<tonic::Status>() {
                match status.code() {
                    tonic::Code::Unauthenticated => anyhow::bail!("Worker credential rejected. Run dirigent worker logout, then dirigent worker up."),
                    tonic::Code::PermissionDenied => anyhow::bail!("Worker denied. Check the registered name and runtime permissions. Shared workers cannot run native sessions."),
                    _ => {}
                }
            }
        }
        match connected {
            Ok(()) => {
                warn!("control ended the call: connecting again");
                backoff = Duration::from_millis(500);
            }
            Err(e) => {
                let reason = match e.downcast_ref::<tonic::Status>() {
                    Some(s) => diagnose(s.message()),
                    None => diagnose(&format!("{e:#}")),
                };
                warn!(
                    "{} · {} · {} · retry in {backoff:?}",
                    endpoints.transport(),
                    endpoints.control,
                    reason
                );
            }
        }
        tokio::time::sleep(backoff).await;
        backoff = (backoff * 2).min(MAX_BACKOFF);
    }
}

fn diagnose(error: &str) -> String {
    if error.contains("invalid compression flag: 60") {
        "Expected gRPC but received HTML. Remove control_grpc to use WebSocket or check the gRPC route.".into()
    } else if error.contains("HTTP/2 was not negotiated") {
        "The gRPC endpoint did not negotiate HTTP/2. Remove control_grpc to use WebSocket.".into()
    } else if error.contains("control WebSocket disconnected") {
        "WebSocket disconnected. Check /connect if this repeats.".into()
    } else if error.contains("Connection refused") {
        "Connection refused. Check the address and whether control is running.".into()
    } else {
        error.to_string()
    }
}

/// One connection, until it ends.
async fn connect(
    token: &str,
    config: &Config,
    endpoints: &Endpoints,
    roots: &[PathBuf],
    machine: &Machine,
    players: &Arc<Players>,
) -> anyhow::Result<()> {
    let hello = pb::Hello {
        name: machine.name.clone(),
        os: machine.os.into(),
        arch: machine.arch.into(),
        cpus: config.cpu.unwrap_or(machine.cpus),
        memory: config.memory.unwrap_or(machine.memory),
        disk: config.disk.unwrap_or(100),
        native: config.native,
        directories: config.native && (config.allow_all || !config.allow.is_empty()),
        container: !config.no_container,
        image_cached: config.cached().await,
        once: config.once,
        temporary: config.temporary,
        checkpoints: config.kopia_token_file.is_some(),
        labels: config.labels.clone(),
        slots: config.slots(),
        version: dirigent_player::version().into(),
        sessions: sessions(roots, &config.scope),
    };
    let (tx, rx) = tokio::sync::mpsc::channel(16);
    tx.send(pb::FromHost {
        msg: Some(pb::from_host::Msg::Hello(hello)),
    })
    .await
    .expect("the receiver is here");
    let mut inbound = if control_socket::is_web(&endpoints.control) {
        control_socket::open(&endpoints.control, Some(token.to_owned()), rx).await?
    } else {
        let channel = dirigent_player::control_channel(&endpoints.control).await?;
        let mut call = tonic::Request::new(ReceiverStream::new(rx));
        let mut credential = tonic::metadata::MetadataValue::try_from(format!("Bearer {token}"))?;
        credential.set_sensitive(true);
        call.metadata_mut().insert("authorization", credential);
        Inbound::Grpc(Box::new(
            PlayersClient::new(channel).host(call).await?.into_inner(),
        ))
    };
    info!(
        "Connected via {} · {}",
        endpoints.transport(),
        endpoints.control
    );
    while let Some(msg) = inbound.message().await? {
        match msg.msg {
            Some(pb::to_host::Msg::Start(start)) => {
                let answer = match players.available(&start.session, config.slots()).await {
                    true => spawn(&start, config, endpoints, roots, machine, players)
                        .map_err(|e| format!("{e:#}")),
                    false => Err(format!("the host is full ({} players)", config.slots())),
                };
                let done = config.once && answer.is_ok();
                let msg = match answer {
                    Ok(()) => pb::from_host::Msg::Started(pb::Started {
                        session: start.session,
                        player: start.player,
                    }),
                    Err(error) => {
                        warn!(session = start.session, error, "couldn't start a player");
                        pb::from_host::Msg::StartFailed(pb::StartFailed {
                            session: start.session,
                            player: start.player,
                            error,
                        })
                    }
                };
                let _ = tx.send(pb::FromHost { msg: Some(msg) }).await;
                if done {
                    // Finish the outbound half so the final Started reaches control
                    // before we drop the RPC; do not accept another Start.
                    inbound.finish();
                    drop(tx);
                    let _ = tokio::time::timeout(Duration::from_secs(3), inbound.message()).await;
                    return Ok(());
                }
            }
            Some(pb::to_host::Msg::CancelStart(cancel)) => {
                if let Some(p) = players.active.lock().unwrap().get_mut(&cancel.session) {
                    if p.player == cancel.player {
                        if let Some(stop) = p.cancel.take() {
                            let _ = stop.send(());
                        }
                    }
                }
            }
            Some(pb::to_host::Msg::Forget(forget)) => {
                forget_session(&forget.session, roots, players, &config.scope)
            }
            None => {}
        }
    }
    Ok(())
}

/// The sessions whose directories the roots have.
fn sessions(roots: &[PathBuf], scope: &str) -> Vec<String> {
    workspaces(roots)
        .into_iter()
        .filter(|(_, path)| runtime::in_scope(path, scope))
        .map(|(id, _)| id)
        .collect()
}

/// The sessions' directories under `roots`: by session.
pub fn workspaces(roots: &[PathBuf]) -> Vec<(String, PathBuf)> {
    let mut found = Vec::new();
    for root in roots {
        let Ok(entries) = std::fs::read_dir(root) else {
            continue;
        };
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            if is_uuid(&name) && runtime::managed(&entry.path()) {
                found.push((name, entry.path()));
            }
        }
    }
    found.sort();
    found
}

fn is_uuid(s: &str) -> bool {
    s.len() == 36
        && s.chars().enumerate().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => c == '-',
            _ => c.is_ascii_hexdigit(),
        })
}

/// The session's directory: where it is already, or in the first root.
fn directory(session: &str, roots: &[PathBuf]) -> PathBuf {
    roots
        .iter()
        .map(|r| r.join(session))
        .find(|d| d.is_dir())
        .unwrap_or_else(|| roots[0].join(session))
}

/// What a player's environment keeps of the host's.
const PASSED_ON: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "SHELL",
    "TMPDIR",
    "LANG",
    "LC_ALL",
    "TZ",
    "RUST_LOG",
    "ANTHROPIC_BASE_URL",
    "OPENAI_BASE_URL",
];

/// Start the player `start` asks for, in its session's directory.
fn spawn(
    start: &pb::Start,
    config: &Config,
    endpoints: &Endpoints,
    roots: &[PathBuf],
    machine: &Machine,
    players: &Arc<Players>,
) -> anyhow::Result<()> {
    anyhow::ensure!(
        is_uuid(&start.session),
        "{:?} isn't a session",
        start.session
    );
    let (dir, workdir) = runtime::workspace(start, config, roots)?;
    {
        let active = players.active.lock().unwrap();
        anyhow::ensure!(
            !active.contains_key(&start.session)
                && !active
                    .values()
                    .any(|p| p.dir.starts_with(&workdir) || workdir.starts_with(&p.dir)),
            "workspace already in use"
        );
    }
    let log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("player.log"))
        .with_context(|| format!("opening {}/player.log", dir.display()))?;
    let mut cmd = runtime::command(start, config, machine, &dir, &workdir)?;
    if config.chlive.is_some() {
        if let Some(origin) = endpoints.api.strip_suffix("/api") {
            let proxy = format!("{}/live", origin.replacen("http", "ws", 1));
            if proxy != endpoints.chlive {
                cmd.args(["--chlive-fallback", &proxy]);
            }
        }
    }
    cmd.args(["--session", &start.session])
        .args(["--player-id", &start.player])
        .args(["--epoch", &start.epoch.to_string()])
        .args(["--control-url", &endpoints.control])
        .args(["--control-http", &endpoints.api])
        .args(["--chlive-url", &endpoints.chlive])
        .args([
            "--environment-name",
            &format!("{} · {}", machine.label(), start.runtime),
        ])
        .args(&config.player_args)
        // in its environment, not its command line, which others may see
        .env("DIRIGENT_LEASE_TOKEN", &start.token)
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log)
        // its own process group: stopping the daemon leaves it running, holding its lease
        .process_group(0);
    let mut child = cmd.spawn().context("starting player")?;
    let pid = child.id().unwrap_or_default();
    info!(
        session = start.session,
        player = start.player,
        pid,
        "player started"
    );
    let session = start.session.clone();
    let (cancel, canceled) = tokio::sync::oneshot::channel();
    players.active.lock().unwrap().insert(
        session.clone(),
        Active {
            dir: workdir.clone(),
            player: start.player.clone(),
            cancel: Some(cancel),
        },
    );
    players
        .accepted
        .store(true, std::sync::atomic::Ordering::Relaxed);
    let disk = start.disk;
    let player = start.player.clone();
    let engine = config.engine.clone();
    let players = players.clone();
    tokio::spawn(async move {
        let mut stopped = false;
        let status = tokio::select! {
            result = runtime::wait(&mut child, &player, engine.clone(), &workdir, disk) => result,
            Ok(()) = canceled => {
                // Control already fenced this exact unclaimed player. A later
                // attempt must not inherit a blocked child or its slot.
                stopped = true;
                let _ = child.start_kill();
                if let Some(engine) = engine.filter(|_| disk > 0) {
                    let mut stop = tokio::process::Command::new(engine);
                    stop.kill_on_drop(true).args(["kill", &format!("dirigent-{player}")])
                        .stdout(Stdio::null()).stderr(Stdio::null());
                    let _ = tokio::time::timeout(Duration::from_secs(2), stop.status()).await;
                }
                child.wait().await
            }
        };
        players.active.lock().unwrap().remove(&session);
        players.exited.notify_one();
        match status {
            Ok(_) if stopped => info!(session, "startup canceled"),
            Ok(s) if s.success() => info!(session, "player exited"),
            Ok(s) => {
                warn!(session, status = %s, log = %dir.join("player.log").display(), "player failed")
            }
            Err(e) => warn!(session, "waiting for the player: {e}"),
        }
    });
    Ok(())
}

/// Remove what the host has of `session`, unless its player runs here still.
fn forget_session(session: &str, roots: &[PathBuf], players: &Players, scope: &str) {
    if !is_uuid(session) || players.active.lock().unwrap().contains_key(session) {
        return;
    }
    for root in roots {
        let dir = root.join(session);
        if !runtime::in_scope(&dir, scope) {
            continue;
        }
        match std::fs::remove_dir_all(&dir) {
            Ok(()) => info!(session, "forgot the session"),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => warn!(session, "removing {}: {e}", dir.display()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_config_reads_with_defaults_and_refuses_what_it_doesnt_know() {
        let c: Config = toml::from_str(
            r#"
            url = "https://dirigent.example.com/"
            name = "mac"
            roots = ["~/d", "/srv/d"]
            labels = ["xcode"]
            environment = "Xcode 16 is installed."
            "#,
        )
        .unwrap();
        assert_eq!(c.name.as_deref(), Some("mac"));
        assert_eq!(c.slots(), 2);
        let home = std::env::var("HOME").unwrap();
        assert_eq!(
            c.roots(),
            [PathBuf::from(format!("{home}/d")), PathBuf::from("/srv/d")]
        );
        assert_eq!(
            Config::default().roots(),
            [PathBuf::from(format!("{home}/dirigent"))]
        );
        assert!(toml::from_str::<Config>("rooots = []").is_err());
    }

    #[test]
    fn the_endpoints_come_from_the_url_or_the_signed_in_api() {
        let c: Config = toml::from_str(r#"url = "https://d.example.com""#).unwrap();
        assert_eq!(
            c.endpoints("https://other/api").unwrap(),
            Endpoints {
                api: "https://d.example.com/api".into(),
                chlive: "wss://d.example.com/live".into(),
                control: "wss://d.example.com/connect".into(),
            }
        );
        let signed_in = Config::default()
            .endpoints("http://localhost:3000/api")
            .unwrap();
        assert_eq!(signed_in.chlive, "ws://localhost:3000/live");
        assert_eq!(signed_in.control, "ws://localhost:3000/connect");
        // control's own API: the rest must be given
        assert!(Config::default()
            .endpoints("http://127.0.0.1:8090")
            .is_err());
        let c: Config = toml::from_str(
            r#"
            chlive = "ws://127.0.0.1:8080/live"
            players = "http://127.0.0.1:8091"
            "#,
        )
        .unwrap();
        let direct = c.endpoints("http://127.0.0.1:8090").unwrap();
        assert_eq!(direct.api, "http://127.0.0.1:8090");
        assert_eq!(direct.control, "http://127.0.0.1:8091");
        let c: Config = toml::from_str("control_grpc = 'http://control:8091'").unwrap();
        let direct = c.endpoints("https://web/api").unwrap();
        assert_eq!(direct.control, "http://control:8091");
        assert_eq!(direct.chlive, "wss://web/live");
        let c: Config = toml::from_str("chlive = 'wss://events/live'").unwrap();
        assert_eq!(
            c.endpoints("http://control:8090").unwrap().control,
            "ws://control:8090/connect"
        );
        for bad in [
            "https://name:secret@web",
            "https://web?token=redacted",
            "ftp://web",
        ] {
            assert!(Config {
                url: Some(bad.into()),
                ..Default::default()
            }
            .endpoints("")
            .is_err());
        }
    }

    #[test]
    fn a_hosts_directories_are_its_sessions() {
        let tmp = tempfile::tempdir().unwrap();
        let s = "6f1c1a52-4a32-4c47-9b0f-0f1e3c7d9a10";
        std::fs::create_dir_all(tmp.path().join(s)).unwrap();
        std::fs::write(tmp.path().join(s).join(".dirigent"), b"server-a").unwrap();
        std::fs::create_dir_all(tmp.path().join("other")).unwrap();
        let roots = vec![tmp.path().to_path_buf()];
        assert!(sessions(&roots, "server-b").is_empty());
        forget_session(s, &roots, &Players::default(), "server-b");
        assert_eq!(sessions(&roots, "server-a"), [s]);
        forget_session(s, &roots, &Players::default(), "server-a");
        assert!(sessions(&roots, "server-a").is_empty() && tmp.path().join("other").exists());
        forget_session("../other", &roots, &Players::default(), "server-a");
        assert!(tmp.path().join("other").exists());
    }

    #[test]
    fn the_environment_says_what_the_machine_is() {
        let m = Machine {
            name: "mac".into(),
            os: "macos",
            arch: "aarch64",
            system: "macOS 15.2".into(),
            cpus: 10,
            memory: 32,
            user: "adam".into(),
        };
        let config = Config {
            environment: Some("Xcode 16 is installed.".into()),
            ..Config::default()
        };
        let text = m.environment(&config);
        assert!(text.starts_with("- You run as `adam` on mac, a macOS 15.2 machine"));
        assert!(text.ends_with("- Xcode 16 is installed.\n"));
        assert_eq!(m.label(), "mac (macOS 15.2, aarch64)");
    }
}
