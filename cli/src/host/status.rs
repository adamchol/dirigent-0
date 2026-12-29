//! `dirigent worker status`: what of the host runs here, and where. The service (whichever
//! installed it: `host install`, Homebrew, home-manager; NixOS's system unit), as launchd or
//! systemd tells it; whether control has the host connected; the players running (from the
//! process list: each is `dirigent __player --session …`), and the sessions' directories kept
//! under the host's roots; the last warnings and errors of its log. Nothing of it is kept: it's
//! all read from what's there.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use serde::Serialize;

use super::service::{self, Os, LABEL, UNIT};
use super::Config;
use crate::api::Api;
use crate::output::{clean, dim, field, runtimes, state, title};

/// The labels the host's launchd agent has, by what installed it.
const AGENTS: [(&str, &str); 3] = [
    (LABEL, "dirigent worker up"),
    ("org.nix-community.home.dirigent-worker", "home-manager"),
    ("homebrew.mxcl.dirigent", "Homebrew"),
];
/// The system daemons earlier versions installed (`host install --system`, nix-darwin), which
/// can't reach your login session: to remove.
const OLD_DAEMONS: [&str; 2] = ["org.nixos.dirigent-host", LABEL];
/// How many of the log's last warnings and errors it shows.
const LOG_LINES: usize = 5;

#[derive(Debug, Serialize, PartialEq)]
pub struct Status {
    pub services: Vec<Service>,
    pub connection: Connection,
    pub id: Option<String>,
    pub control: Option<String>,
    pub slots: u32,
    pub running: Vec<Running>,
    /// Sessions' directories with no player running in them.
    pub kept: Vec<Kept>,
    /// The log's last warnings and errors.
    pub log: Vec<String>,
}

/// One of the host's services, as launchd or systemd tells it.
#[derive(Debug, Default, Serialize, PartialEq)]
pub struct Service {
    /// `launchd agent`, `launchd daemon`, `systemd user unit`, `systemd system unit`.
    pub kind: String,
    /// Its label or unit.
    pub name: String,
    /// What installed it, where that's known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub by: Option<String>,
    pub file: Option<String>,
    /// `running`, `not running`, launchd's or systemd's own word.
    pub state: String,
    pub pid: Option<u32>,
    pub last_exit: Option<String>,
    /// Who it runs as, where it isn't you.
    pub user: Option<String>,
    pub log: Option<String>,
    /// A system daemon of an earlier version's, to remove.
    pub old: bool,
    #[serde(skip)]
    env: HashMap<String, String>,
}

#[derive(Debug, Serialize, PartialEq)]
pub struct Connection {
    /// The host's name, how sessions are placed on it.
    pub name: String,
    /// Whether control has it connected (none: unknown, `error` says why).
    pub connected: Option<bool>,
    pub draining: bool,
    pub busy: Option<u32>,
    pub runtimes: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub startup: Vec<(String, String)>,
    pub version: Option<String>,
    pub error: Option<String>,
}

#[derive(Debug, Serialize, PartialEq)]
pub struct Running {
    pub session: String,
    pub pid: u32,
    pub user: String,
    /// How long it's been running, as `ps` says (`[[dd-]hh:]mm:ss`).
    pub elapsed: String,
    pub workdir: Option<String>,
    pub repo: Option<String>,
}

#[derive(Debug, Serialize, PartialEq)]
pub struct Kept {
    pub session: String,
    pub dir: String,
    pub repo: Option<String>,
}

/// Find it all out.
pub async fn status(http: reqwest::Client) -> anyhow::Result<Status> {
    let os = service::os()?;
    let services = services(os).await;
    let config_path = service_config(&services)?;
    let config = Config::load(&config_path)?;
    let local = super::enroll::local()?;
    let name = match &local {
        Some(w) => w.name.clone(),
        None => super::name(&config).await,
    };
    let control = config
        .endpoints(local.as_ref().map_or("", |w| &w.api))
        .ok()
        .map(|e| e.control);
    let mut slots = config.slots();
    let (connection, repos) = from_control(http, local.as_ref(), &name, &mut slots).await;
    let directories: std::collections::BTreeMap<_, _> = super::workspaces(&config.roots())
        .into_iter()
        .filter(|(_, path)| {
            local
                .as_ref()
                .is_some_and(|w| super::runtime::in_scope(path, &w.scope))
        })
        .collect();
    let id = local.map(|w| w.id);
    let ps = service::output("ps", &["-ax", "-o", "pid=,user=,etime=,args="])
        .await
        .unwrap_or_default();
    let mut running = players(&ps);
    if id.is_some() {
        running.retain(|r| directories.contains_key(&r.session));
    }
    for r in &mut running {
        r.repo = repos.get(&r.session).cloned();
    }
    let kept = directories
        .into_iter()
        .filter(|(id, _)| !running.iter().any(|r| &r.session == id))
        .map(|(id, dir)| Kept {
            repo: repos.get(&id).cloned(),
            session: id,
            dir: dir.to_string_lossy().into_owned(),
        })
        .collect();
    let log = match services.iter().find(|s| !s.old) {
        Some(s) => log_of(s).await,
        None => vec![],
    };
    Ok(Status {
        services,
        id,
        control,
        connection,
        slots,
        running,
        kept,
        log,
    })
}

/// The running service's config (NixOS's is in /etc), else the CLI's.
pub(super) fn service_config(services: &[Service]) -> anyhow::Result<PathBuf> {
    services
        .iter()
        .find_map(|s| s.env.get("DIRIGENT_WORKER_CONFIG").map(PathBuf::from))
        .map_or_else(super::config_path, Ok)
}

/// The host's services here: launchd's agents in your session (and old daemons), or systemd's
/// user and system units.
pub(super) async fn services(os: Os) -> Vec<Service> {
    let mut found = vec![];
    match os {
        Os::Macos => {
            let uid = service::uid().await.unwrap_or_default();
            for (label, by) in AGENTS {
                let target = format!("gui/{uid}/{label}");
                if let Ok(text) = service::output("launchctl", &["print", &target]).await {
                    let mut s = launchd(&text, "launchd agent", label);
                    s.by = Some(by.into());
                    found.push(s);
                }
            }
            for label in OLD_DAEMONS {
                let target = format!("system/{label}");
                if let Ok(text) = service::output("launchctl", &["print", &target]).await {
                    let mut s = launchd(&text, "launchd daemon", label);
                    s.old = true;
                    found.push(s);
                }
            }
        }
        Os::Linux => {
            const PROPERTIES: &str = "--property=LoadState,ActiveState,SubState,MainPID,\
                ExecMainStatus,FragmentPath,User,Environment";
            for (user, kind) in [(true, "systemd user unit"), (false, "systemd system unit")] {
                let mut args = vec!["show", UNIT, PROPERTIES];
                if user {
                    args.insert(0, "--user");
                }
                if let Ok(text) = service::output("systemctl", &args).await {
                    if let Some(s) = systemd(&text, kind) {
                        found.push(s);
                    }
                }
            }
        }
    }
    found
}

/// A launchd job, from `launchctl print`.
fn launchd(text: &str, kind: &str, label: &str) -> Service {
    let mut s = Service {
        kind: kind.into(),
        name: label.into(),
        ..Default::default()
    };
    let mut depth = 0usize;
    let mut block = String::new();
    for line in text.lines() {
        let line = line.trim();
        if line == "}" {
            depth = depth.saturating_sub(1);
            continue;
        }
        if let Some(key) = line.strip_suffix(" = {") {
            depth += 1;
            if depth == 2 {
                block = key.to_string();
            }
            continue;
        }
        if depth == 2 && block == "environment" {
            if let Some((k, v)) = line.split_once(" => ") {
                s.env.insert(k.into(), v.into());
            }
            continue;
        }
        if depth != 1 {
            continue;
        }
        let Some((key, value)) = line.split_once(" = ") else {
            continue;
        };
        match key {
            "path" => s.file = Some(value.into()),
            "state" => s.state = value.into(),
            "pid" => s.pid = value.parse().ok(),
            "last exit code" => s.last_exit = Some(value.into()),
            "username" => s.user = Some(value.into()),
            "stdout path" => s.log = Some(value.into()),
            _ => {}
        }
    }
    s
}

/// A systemd unit, from `systemctl show`; none when it isn't there.
fn systemd(text: &str, kind: &str) -> Option<Service> {
    let props: HashMap<&str, &str> = text.lines().filter_map(|l| l.split_once('=')).collect();
    if props.get("LoadState").is_none_or(|s| *s != "loaded") {
        return None;
    }
    let state = match (props.get("ActiveState"), props.get("SubState")) {
        (Some(a), Some(s)) => format!("{a} ({s})"),
        (Some(a), None) => a.to_string(),
        _ => "unknown".into(),
    };
    let env = props
        .get("Environment")
        .map(|e| {
            e.split_whitespace()
                .filter_map(|kv| kv.split_once('='))
                .map(|(k, v)| (k.to_string(), v.to_string()))
                .collect()
        })
        .unwrap_or_default();
    Some(Service {
        kind: kind.into(),
        name: UNIT.into(),
        by: None,
        file: props.get("FragmentPath").map(|p| p.to_string()),
        state,
        pid: props
            .get("MainPID")
            .and_then(|p| p.parse().ok())
            .filter(|p| *p != 0),
        last_exit: props.get("ExecMainStatus").map(|s| s.to_string()),
        user: props
            .get("User")
            .filter(|u| !u.is_empty())
            .map(|u| u.to_string()),
        log: None,
        old: false,
        env,
    })
}

/// The players in `ps`'s list (`pid user etime args`).
fn players(ps: &str) -> Vec<Running> {
    let mut found = vec![];
    for line in ps.lines() {
        let mut words = line.split_whitespace();
        let (Some(pid), Some(user), Some(elapsed)) = (words.next(), words.next(), words.next())
        else {
            continue;
        };
        let args: Vec<&str> = words.collect();
        let dirigent = args
            .first()
            .and_then(|a| Path::new(a).file_name())
            .is_some_and(|n| n.to_string_lossy().starts_with("dirigent"));
        if !dirigent || args.get(1) != Some(&crate::PLAYER) {
            continue;
        }
        let after = |flag: &str| {
            args.iter()
                .position(|a| *a == flag)
                .and_then(|i| args.get(i + 1))
                .map(|v| v.to_string())
        };
        let (Ok(pid), Some(session)) = (pid.parse(), after("--session")) else {
            continue;
        };
        found.push(Running {
            session,
            pid,
            user: user.into(),
            elapsed: elapsed.into(),
            workdir: line
                .split_once("--workdir ")
                .and_then(|(_, rest)| rest.split_once(" --state-dir "))
                .map(|(path, _)| path.to_string())
                .or_else(|| after("--workdir")),
            repo: None,
        });
    }
    found
}

/// Whether control has the host `name` connected (as you see it), and your sessions'
/// repositories.
async fn from_control(
    http: reqwest::Client,
    worker: Option<&super::enroll::Local>,
    name: &str,
    slots: &mut u32,
) -> (Connection, HashMap<String, String>) {
    let mut connection = Connection {
        name: name.into(),
        connected: None,
        draining: false,
        busy: None,
        runtimes: None,
        startup: vec![],
        version: None,
        error: None,
    };
    let mut api = match Api::signed_in(http) {
        Ok(api) => api,
        Err(e) => {
            connection.error = Some(format!("{e:#}"));
            return (connection, HashMap::new());
        }
    };
    if worker.is_some_and(|w| w.api != api.creds.api) {
        connection.error = Some(
            "Signed in to a different server. Sign in to the worker's server to check its status."
                .into(),
        );
        return (connection, HashMap::new());
    }
    match api.get::<serde_json::Value>("/workers").await {
        Ok(env) => {
            let host = env["workers"].as_array().and_then(|hs| {
                hs.iter().find(|h| {
                    worker.map_or_else(
                        || h["name"] == name && h["online"] == true,
                        |w| h["id"] == w.id,
                    ) && h["mine"] == true
                })
            });
            if let Some(h) = host {
                connection.connected = Some(h["online"] == true);
                connection.draining = h["draining"] == true;
                connection.busy = h["busy"].as_u64().map(|n| n as u32);
                if h["online"] == true {
                    if let Some(capacity) = h["slots"].as_u64() {
                        *slots = capacity as u32;
                    }
                    connection.runtimes =
                        Some(runtimes(h["native"] == true, h["container"] == true).into());
                }
                connection.version = h["version"].as_str().map(str::to_string);
            } else if worker.is_some() {
                connection.error=Some("Registration not visible. Check the signed-in account or whether this worker was revoked.".into());
            } else {
                connection.connected = Some(false);
            }
        }
        Err(e) => connection.error = Some(format!("{e:#}")),
    }
    let repos = match api.get::<Vec<serde_json::Value>>("/sessions").await {
        Ok(sessions) => sessions
            .iter()
            .filter_map(|s| {
                let id = s["id"].as_str()?;
                if worker.is_some_and(|w| s["worker"] == w.id || s["environment"] == w.id) {
                    use dirigent_protocol::control::pb::Startup;
                    if let Ok(phase) = serde_json::from_value::<Startup>(s["startup"].clone()) {
                        if phase != Startup::Ready {
                            connection
                                .startup
                                .push((id.into(), phase.description().into()));
                        }
                    }
                }
                let url = s["spec"]["source"]["git"]["url"].as_str()?;
                Some((id.to_string(), repo(url)))
            })
            .collect(),
        Err(_) => HashMap::new(),
    };
    (connection, repos)
}

/// A repository's URL as `host/owner/name`.
fn repo(url: &str) -> String {
    let url = url.trim_end_matches(".git");
    let url = url.split_once("://").map_or(url, |(_, rest)| rest);
    let url = url.rsplit_once('@').map_or(url, |(_, rest)| rest);
    url.replacen(':', "/", 1)
}

/// The last warnings and errors of `service`'s log: its file (launchd), or the journal.
async fn log_of(service: &Service) -> Vec<String> {
    let text = match &service.log {
        Some(path) => tail(Path::new(path)),
        None if service.kind.starts_with("systemd") => {
            let mut args = vec!["-u", UNIT, "-n", "500", "-o", "cat", "--no-pager"];
            if service.kind == "systemd user unit" {
                args.insert(0, "--user");
            }
            service::output("journalctl", &args)
                .await
                .unwrap_or_default()
        }
        None => String::new(),
    };
    problems(&text)
}

/// The end of the file at `path` (its last 64 KB).
fn tail(path: &Path) -> String {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut file) = std::fs::File::open(path) else {
        return String::new();
    };
    let len = file.metadata().map_or(0, |m| m.len());
    let _ = file.seek(SeekFrom::Start(len.saturating_sub(64 * 1024)));
    let mut bytes = vec![];
    let _ = file.read_to_end(&mut bytes);
    String::from_utf8_lossy(&bytes).into_owned()
}

/// A log's last warnings and errors, without its colours.
fn problems(log: &str) -> Vec<String> {
    let lines: Vec<String> = log
        .lines()
        .map(plain)
        .filter(|l| l.contains(" WARN ") || l.contains(" ERROR ") || l.contains("panicked"))
        .collect();
    lines[lines.len().saturating_sub(LOG_LINES)..].to_vec()
}

/// `line` without ANSI escapes.
fn plain(line: &str) -> String {
    let mut out = String::new();
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            for c in chars.by_ref() {
                if c.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// Keep the current state separate from historical service logs.
pub fn render(s: &Status, verbose: bool) -> String {
    use std::fmt::Write;
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let short = |p: &str| {
        home.as_ref()
            .and_then(|h| Path::new(p).strip_prefix(h).ok())
            .map_or_else(|| p.to_owned(), |rest| format!("~/{}", rest.display()))
    };
    let c = &s.connection;
    let mut out = format!("{}  {}", state(c.connected, c.draining), title(&c.name));
    if let Some(version) = &c.version {
        let _ = write!(out, "  {}", dim(version));
    }
    out.push_str("\n\n");
    if let Some(id) = &s.id {
        field(&mut out, "Worker ID", id);
    }
    if let Some(url) = &s.control {
        let kind = if dirigent_player::control_socket::is_web(url) {
            "WebSocket"
        } else {
            "Direct gRPC"
        };
        field(&mut out, "Control", &format!("{kind} · {url}"));
    }
    if let Some(runtime) = &c.runtimes {
        field(&mut out, "Runtimes", runtime);
    }
    let busy = c.busy.map_or(s.running.len(), |n| n as usize);
    field(&mut out, "Sessions", &format!("{busy} / {} busy", s.slots));
    if c.draining {
        field(&mut out, "Scheduling", "Paused until resumed");
    }
    for x in &s.services {
        let kind = match x.by.as_deref() {
            Some("home-manager") => "Home Manager",
            Some("dirigent worker up") => "CLI",
            Some(by) => by,
            None => &x.kind,
        };
        let mut line = format!(
            "{} · {}",
            kind,
            if x.state.is_empty() {
                "unknown"
            } else {
                &x.state
            }
        );
        if let Some(pid) = x.pid {
            let _ = write!(line, " · PID {pid}");
        } else if let Some(exit) = x.last_exit.as_deref().filter(|e| *e != "0") {
            let _ = write!(line, " · exit {exit}");
        }
        if let Some(user) = &x.user {
            let _ = write!(line, " · as {user}");
        }
        field(
            &mut out,
            if x.old { "Old daemon" } else { "Service" },
            &line,
        );
        if x.old {
            field(
                &mut out,
                "Action",
                &format!("Remove {} outside your login session", x.name),
            );
        }
        if verbose {
            field(&mut out, "Unit", &format!("{} · {}", x.kind, x.name));
            if let Some(file) = &x.file {
                field(&mut out, "File", &short(file));
            }
            if let Some(log) = &x.log {
                field(&mut out, "Log", &short(log));
            }
        }
    }
    for (id, detail) in &c.startup {
        field(
            &mut out,
            "Startup",
            &format!("{} · {detail}", id.get(..8).unwrap_or(id)),
        );
        if verbose {
            field(&mut out, "Session", id);
        }
    }
    if let Some(e) = &c.error {
        field(&mut out, "Status", e);
    }
    if c.connected != Some(true) {
        if let Some(last) = s.log.last() {
            let message = last
                .split_once(" WARN ")
                .or_else(|| last.split_once(" ERROR "))
                .map_or(last.as_str(), |(_, m)| m);
            let message = message
                .split_once(" · retry in ")
                .map_or(message, |(m, _)| m);
            field(&mut out, "Last issue", &super::diagnose(message));
        } else if s.services.iter().all(|x| x.old) && s.id.is_none() {
            field(&mut out, "Start", "dirigent worker up");
        }
    }
    if !s.running.is_empty() {
        let _ = writeln!(out, "\n{}", title("Local processes"));
        for r in &s.running {
            let _ = writeln!(
                out,
                "  {}  {} · PID {} · {}",
                clean(&r.session),
                clean(&r.elapsed),
                r.pid,
                clean(&r.user)
            );
            if let Some(repo) = &r.repo {
                field(&mut out, "Repository", repo);
            }
            if let Some(path) = &r.workdir {
                let managed = Path::new(path).ends_with(Path::new(&r.session).join("workspace"));
                if verbose || !managed {
                    field(&mut out, "Directory", &short(path));
                }
            }
        }
    }
    if !s.kept.is_empty() {
        if verbose {
            let _ = writeln!(out, "\n{}", title("Retained directories"));
            for k in &s.kept {
                let _ = writeln!(
                    out,
                    "  {}  {}",
                    clean(&k.session),
                    clean(k.repo.as_deref().unwrap_or(""))
                );
                field(&mut out, "Directory", &short(&k.dir));
            }
        } else {
            let noun = if s.kept.len() == 1 {
                "workspace"
            } else {
                "workspaces"
            };
            let _ = writeln!(
                out,
                "\n{}",
                dim(&format!(
                    "{} retained {noun} · --verbose for paths and logs",
                    s.kept.len()
                ))
            );
        }
    }
    if verbose && !s.log.is_empty() {
        let _ = writeln!(out, "\n{}", title("Recent warnings and errors"));
        for line in &s.log {
            let _ = writeln!(out, "  {}", clean(line));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn launchd_tells_the_agents_state_pid_exit_and_environment() {
        let text = "gui/501/dev.dirigent.host = {\n\
            \tactive count = 1\n\
            \tpath = /Users/adam/Library/LaunchAgents/dev.dirigent.host.plist\n\
            \tstate = running\n\
            \targuments = {\n\t\t/opt/homebrew/bin/dirigent\n\t\thost\n\t}\n\
            \tstdout path = /Users/adam/Library/Logs/dirigent-worker.log\n\
            \tdefault environment = {\n\t\tPATH => /usr/bin:/bin\n\t}\n\
            \tenvironment = {\n\t\tDIRIGENT_WORKER_CONFIG => /etc/dirigent/worker.toml\n\t}\n\
            \tusername = adam\n\
            \tpid = 4312\n\
            \tlast exit code = 78: EX_CONFIG\n\
            \tresource coalition = {\n\t\tstate = active\n\t}\n\
            }\n";
        let s = launchd(text, "launchd agent", LABEL);
        assert_eq!(s.state, "running");
        assert_eq!(s.pid, Some(4312));
        assert_eq!(s.last_exit.as_deref(), Some("78: EX_CONFIG"));
        assert_eq!(s.user.as_deref(), Some("adam"));
        assert_eq!(
            s.file.as_deref(),
            Some("/Users/adam/Library/LaunchAgents/dev.dirigent.host.plist")
        );
        assert_eq!(
            s.log.as_deref(),
            Some("/Users/adam/Library/Logs/dirigent-worker.log")
        );
        assert_eq!(
            s.env.get("DIRIGENT_WORKER_CONFIG").map(String::as_str),
            Some("/etc/dirigent/worker.toml")
        );
        // the default environment's isn't its own
        assert!(!s.env.contains_key("PATH"));
    }

    #[test]
    fn systemd_tells_a_units_state_or_that_it_isnt_there() {
        let text = "LoadState=loaded\nActiveState=active\nSubState=running\nMainPID=812\n\
            ExecMainStatus=0\nFragmentPath=/etc/systemd/system/dirigent-worker.service\n\
            User=adam\nEnvironment=PATH=/run/current-system/sw/bin \
            DIRIGENT_WORKER_CONFIG=/etc/dirigent/worker.toml\n";
        let s = systemd(text, "systemd system unit").unwrap();
        assert_eq!(
            (s.state.as_str(), s.pid, s.user.as_deref()),
            ("active (running)", Some(812), Some("adam"))
        );
        assert_eq!(s.env["DIRIGENT_WORKER_CONFIG"], "/etc/dirigent/worker.toml");
        let stopped = systemd(
            "LoadState=loaded\nActiveState=failed\nSubState=failed\nMainPID=0\nUser=\n",
            "systemd user unit",
        )
        .unwrap();
        assert_eq!((stopped.pid, stopped.user), (None, None));
        assert_eq!(
            systemd(
                "LoadState=not-found\nActiveState=inactive\n",
                "systemd user unit"
            ),
            None
        );
    }

    #[test]
    fn the_players_are_found_in_the_process_list() {
        let ps = "  4312 adam     01:02:03 /opt/homebrew/bin/dirigent worker run\n\
            \x20 5120 adam  1-02:00:01 /opt/homebrew/bin/dirigent __player --session 3f2a \
            --player-id p1 --workdir /Users/adam/Development Projects/3f2a/workspace --state-dir x\n\
            \x20 5200 adam     00:05 vim __player --session nope\n";
        assert_eq!(
            players(ps),
            vec![Running {
                session: "3f2a".into(),
                pid: 5120,
                user: "adam".into(),
                elapsed: "1-02:00:01".into(),
                workdir: Some("/Users/adam/Development Projects/3f2a/workspace".into()),
                repo: None,
            }]
        );
    }

    #[test]
    fn a_log_shows_its_last_warnings_and_errors_plain() {
        let log = "2026 INFO host starting\n\
            \x1b[33m2026  WARN\x1b[0m connecting to control: refused\n\
            2026 INFO connected\n\
            2026 ERROR a player failed\n";
        assert_eq!(
            problems(log),
            vec![
                "2026  WARN connecting to control: refused",
                "2026 ERROR a player failed"
            ]
        );
        assert_eq!(
            repo("https://github.com/adamchol/adamchol.git"),
            "github.com/adamchol/adamchol"
        );
        assert_eq!(repo("git@github.com:a/b.git"), "github.com/a/b");
    }

    #[test]
    fn status_reads_as_what_runs_where() {
        let s = Status {
            id: Some("worker-id".into()),
            control: Some("wss://example.test/connect".into()),
            services: vec![
                Service {
                    kind: "launchd agent".into(),
                    name: LABEL.into(),
                    by: Some("dirigent worker up".into()),
                    file: Some("/x/dev.dirigent.host.plist".into()),
                    state: "running".into(),
                    pid: Some(4312),
                    last_exit: Some("0".into()),
                    log: Some("/x/dirigent-worker.log".into()),
                    ..Default::default()
                },
                Service {
                    kind: "launchd daemon".into(),
                    name: "org.nixos.dirigent-worker".into(),
                    state: "spawn scheduled".into(),
                    last_exit: Some("78: EX_CONFIG".into()),
                    user: Some("adam".into()),
                    old: true,
                    ..Default::default()
                },
            ],
            connection: Connection {
                name: "macbook".into(),
                startup: vec![],
                connected: Some(true),
                draining: false,
                busy: Some(1),
                runtimes: Some("Native".into()),
                version: Some("0.1.12+abc".into()),
                error: None,
            },
            slots: 2,
            running: vec![Running {
                session: "3f2a".into(),
                pid: 5120,
                user: "adam".into(),
                elapsed: "01:12:03".into(),
                workdir: Some("/w/3f2a/workspace".into()),
                repo: Some("github.com/a/b".into()),
            }],
            kept: vec![Kept {
                session: "77de".into(),
                dir: "/w/77de".into(),
                repo: None,
            }],
            log: vec!["2026  WARN connecting to control: refused".into()],
        };
        let summary = render(&s, false);
        assert!(!summary.contains("WARN") && !summary.contains("/w/77de"));
        assert!(summary.contains("WebSocket · wss://example.test/connect"));
        let text = render(&s, true);
        for want in [
            "CLI · running · PID 4312",
            "launchd agent · dev.dirigent.host",
            "/x/dev.dirigent.host.plist",
            "/x/dirigent-worker.log",
            "launchd daemon · spawn scheduled · exit 78: EX_CONFIG · as adam",
            "Remove org.nixos.dirigent-worker outside your login session",
            "Online",
            "macbook",
            "0.1.12+abc",
            "Native",
            "worker-id",
            "1 / 2 busy",
            "3f2a  01:12:03 · PID 5120 · adam",
            "github.com/a/b",
            "/w/3f2a/workspace",
            "77de",
            "/w/77de",
            "  2026  WARN connecting to control: refused\n",
        ] {
            assert!(text.contains(want), "{want:?} in:\n{text}");
        }
    }
}
