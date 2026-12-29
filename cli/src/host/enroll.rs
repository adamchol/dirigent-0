//! Bootstrap once with user approval, then authenticate only as this worker.
use super::*;
use crate::{credentials, output};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::io::{IsTerminal, Write};

#[derive(clap::Args, Default)]
pub struct Up {
    /// Web origin. Defaults to the enrolled or signed-in server.
    #[arg(long)]
    pub url: Option<String>,
    /// Stay in this terminal instead of installing a user service.
    #[arg(long)]
    pub foreground: bool,
    /// Accept one session, wait for it to finish and exit.
    #[arg(long)]
    pub once: bool,
    /// Use a fresh, expiring credential held only in memory.
    #[arg(long)]
    pub temporary: bool,
    /// One-use file made by `dirigent worker grant`.
    #[arg(long)]
    pub enrollment_file: Option<PathBuf>,
    #[command(flatten)]
    pub policy: Overrides,
}

#[derive(clap::Args, Default, Serialize, Deserialize, Clone)]
pub struct Overrides {
    /// Explicitly allow unsandboxed execution as your OS user.
    #[arg(long)]
    native: bool,
    /// Permit existing directories anywhere outside managed storage.
    #[arg(long, requires = "native", conflicts_with = "allow")]
    allow_all: bool,
    /// Permit an existing directory or its descendants (repeatable).
    #[arg(long, requires = "native")]
    allow: Vec<PathBuf>,
    /// Do not advertise or probe a container engine.
    #[arg(long, requires = "native")]
    no_container: bool,
    /// Display name for a new worker (defaults to the hostname).
    #[arg(long)]
    name: Option<String>,
}
impl Overrides {
    pub(super) fn apply(&self, c: &mut Config) {
        c.native |= self.native;
        c.no_container |= self.no_container;
        c.allow_all |= self.allow_all;
        if !self.allow.is_empty() {
            c.allow_all = false;
            c.allow.clone_from(&self.allow);
        }
        if self.name.is_some() {
            c.name.clone_from(&self.name);
        }
    }
}

#[derive(Deserialize, Serialize)]
struct Identity {
    api: String,
    id: String,
    name: String,
    token: String,
    owner: String,
    shared: bool,
    policy: Overrides,
}
impl Identity {
    fn scope(&self) -> anyhow::Result<String> {
        let identity = serde_json::to_vec(&(&self.api, &self.owner, self.shared))?;
        Ok(format!("{:x}", Sha256::digest(identity)))
    }
}

#[derive(Deserialize, Serialize)]
struct Ticket {
    api: String,
    ticket: String,
}
#[derive(Deserialize)]
struct Approved {
    token: String,
    id: String,
    owner: String,
    shared: bool,
}

pub fn path() -> anyhow::Result<PathBuf> {
    Ok(credentials::path()?.with_file_name("worker.json"))
}

/// Status identifies the registration, not another machine with the same hostname.
pub struct Local {
    pub id: String,
    pub name: String,
    pub api: String,
    pub scope: String,
    pub(super) policy: Overrides,
}

pub fn local() -> anyhow::Result<Option<Local>> {
    let file = path()?;
    if !file.try_exists()? {
        return Ok(None);
    }
    let worker: Identity = serde_json::from_slice(&std::fs::read(file)?)?;
    Ok(Some(Local {
        scope: worker.scope()?,
        policy: worker.policy,
        id: worker.id,
        name: worker.name,
        api: worker.api,
    }))
}

fn private(file: &Path, v: &impl Serialize) -> anyhow::Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let mut f = std::fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(file)
        .with_context(|| format!("creating {}", file.display()))?;
    f.write_all(&serde_json::to_vec_pretty(v)?)?;
    f.sync_all()?;
    Ok(())
}

pub async fn grant(mut api: Api, file: &Path, shared: bool) -> anyhow::Result<()> {
    let value: Value = api
        .post("/workers/grants", &json!({"shared":shared}))
        .await?;
    private(
        file,
        &Ticket {
            api: api.creds.api,
            ticket: value["ticket"].as_str().context("missing ticket")?.into(),
        },
    )?;
    eprintln!(
        "Enrollment file written to {} · one use · expires in 10 minutes",
        file.display()
    );
    Ok(())
}

pub async fn list(mut api: Api, json: bool) -> anyhow::Result<()> {
    let v: Value = api.get("/workers").await?;
    let workers = v["workers"].as_array().context("invalid workers")?;
    if json {
        println!("{}", serde_json::to_string_pretty(workers)?);
        return Ok(());
    }
    if workers.is_empty() && output::interactive() {
        println!("No workers yet. Run dirigent worker up on the machine you want to connect.");
    }
    for w in workers {
        let id = w["id"].as_str().context("missing worker ID")?;
        let name = output::clean(w["name"].as_str().context("missing worker name")?);
        let shared = if w["shared"] == true {
            "shared"
        } else {
            "personal"
        };
        let online = w["online"] == true;
        let draining = w["draining"] == true;
        if !output::interactive() {
            let state = if !online {
                "offline"
            } else if draining {
                "draining"
            } else {
                "online"
            };
            println!("{id}  {name}  {shared}  {state}");
            continue;
        }
        let mut detail = shared.to_owned();
        if w["temporary"] == true {
            detail.push_str(" · temporary");
        }
        if online {
            detail.push_str(&format!(
                " · {} · {}/{} busy",
                output::runtimes(w["native"] == true, w["container"] == true),
                w["busy"],
                w["slots"]
            ));
        }
        println!(
            "{}  {}  {}\n  {}",
            output::state(Some(online), draining),
            output::title(&name),
            detail,
            output::dim(id)
        );
    }
    Ok(())
}

pub async fn policy(mut api: Api, id: &str, draining: Option<bool>) -> anyhow::Result<()> {
    anyhow::ensure!(is_uuid(id), "expected a worker ID (dirigent worker list)");
    let path = format!("/workers/{id}");
    match draining {
        Some(d) => api.put_empty(&path, &json!({"draining":d})).await,
        None => api.delete(&path).await,
    }?;
    let state = match draining {
        Some(true) => "Draining · existing sessions will continue",
        Some(false) => "Scheduling enabled",
        None => "Registration revoked",
    };
    eprintln!("{state} · {id}");
    Ok(())
}

fn prompt(message: &str) -> anyhow::Result<String> {
    anyhow::ensure!(
        std::io::stdin().is_terminal(),
        "{message} (use --url, an enrollment file or dirigent login)"
    );
    eprint!("{message}: ");
    let mut s = String::new();
    std::io::stdin().read_line(&mut s)?;
    Ok(s.trim().to_owned())
}

async fn claim(
    http: &reqwest::Client,
    api: &str,
    name: &str,
    ticket: Option<Ticket>,
    temporary: bool,
) -> anyhow::Result<Approved> {
    let mut pair = false;
    let secret = if let Some(t) = ticket {
        t.ticket
    } else if let Some(mut account) = Api::signed_in(http.clone())
        .ok()
        .filter(|a| a.creds.api == api)
    {
        let v: Value = account.post("/workers/grants", &json!({})).await?;
        v["ticket"].as_str().context("no ticket")?.to_owned()
    } else {
        pair = true;
        let secret = format!(
            "{:032x}{:032x}",
            rand::random::<u128>(),
            rand::random::<u128>()
        );
        let code = format!("{:x}", Sha256::digest(secret.as_bytes()));
        eprintln!(
            "Approve {name} at {} → Settings → Workers. Pairing code:\n{code}",
            api.strip_suffix("/api").unwrap_or(api)
        );
        secret
    };
    let until = tokio::time::Instant::now() + Duration::from_secs(600);
    loop {
        let res = http
            .post(format!("{api}/workers/enroll"))
            .json(&json!({"name":name,"ticket":secret,"temporary":temporary}))
            .send()
            .await?;
        if pair
            && res.status() == reqwest::StatusCode::NOT_FOUND
            && tokio::time::Instant::now() < until
        {
            tokio::time::sleep(Duration::from_secs(2)).await;
            continue;
        }
        let approved: Approved = res.error_for_status()?.json().await?;
        if pair {
            anyhow::ensure!(
                prompt(&format!(
                    "Allow {} to run sessions here? Type yes",
                    approved.owner
                ))? == "yes",
                "not confirmed"
            );
        }
        return Ok(approved);
    }
}

/// Only the service entry point reuses its installed flags. Manual launches never
/// inherit native access, and foreground flags never change the service's policy.
fn launch_policy(request: Option<&Up>, installed: &Overrides) -> (Overrides, Overrides) {
    match request {
        None => (installed.clone(), installed.clone()),
        Some(up) if up.foreground || up.once || up.temporary => {
            (up.policy.clone(), installed.clone())
        }
        Some(up) => (up.policy.clone(), up.policy.clone()),
    }
}

pub async fn up(http: reqwest::Client, request: Option<Up>) -> anyhow::Result<()> {
    let mut config = Config::load(&config_path()?)?;
    let service = request.is_none();
    let args = request.unwrap_or_default();
    let foreground = service || args.foreground || args.once || args.temporary;
    if !foreground {
        service::not_root("install the worker").await?;
    }
    let file = path()?;
    let saved: Option<Identity> = if !args.temporary && file.try_exists()? {
        Some(serde_json::from_slice(&std::fs::read(&file)?)?)
    } else {
        None
    };
    let (active, policy) = launch_policy(
        (!service).then_some(&args),
        &saved.as_ref().map(|s| s.policy.clone()).unwrap_or_default(),
    );
    let ticket: Option<Ticket> = match args
        .enrollment_file
        .or(config.enrollment_file.clone().filter(|_| saved.is_none()))
    {
        Some(p) => Some(serde_json::from_slice(
            &std::fs::read(&p).with_context(|| format!("reading {}", p.display()))?,
        )?),
        None => None,
    };
    anyhow::ensure!(
        ticket.is_none() || saved.is_none(),
        "already enrolled; revoke and run worker logout first"
    );
    if let Some(url) = args.url {
        config.url = Some(url);
    }
    // A worker with its own credential does not need (or read) user credentials.
    let mut api = match (&saved, &ticket) {
        (Some(s), _) => s.api.clone(),
        (_, Some(t)) => t.api.clone(),
        _ => credentials::load(&credentials::path()?)?
            .map(|a| a.api)
            .unwrap_or_default(),
    };
    if api.is_empty() && config.url.is_none() && config.api.is_none() {
        config.url = Some(prompt("Dirigent URL")?);
    }
    let endpoints = config.endpoints(&api)?;
    if saved.is_some() || ticket.is_some() {
        anyhow::ensure!(
            endpoints.api == api,
            "the credential belongs to a different server"
        );
    }
    api.clone_from(&endpoints.api);
    if let Some(s) = &saved {
        config.name.get_or_insert(s.name.clone());
    }
    active.apply(&mut config);
    let name = name(&config).await;
    let temporary = args.temporary;
    config.once = args.once;
    config.temporary = temporary;
    config.check()?;
    let save = !temporary && (!foreground || saved.is_none());
    let identity = match saved {
        Some(s) => {
            anyhow::ensure!(s.name == name, "re-enroll to change the worker name");
            Identity { policy, ..s }
        }
        None => {
            let a = claim(&http, &api, &name, ticket, temporary).await?;
            Identity {
                api,
                id: a.id,
                name,
                token: a.token,
                owner: a.owner,
                shared: a.shared,
                policy,
            }
        }
    };
    anyhow::ensure!(
        !identity.shared || !config.native,
        "shared workers cannot enable native execution"
    );
    // A different installation or account must never adopt or delete a workspace
    // merely because it also has a session with this UUID.
    config.scope = identity.scope()?;
    if save {
        std::fs::create_dir_all(file.parent().context("worker credential directory")?)?;
        let tmp = file.with_extension(format!("{}.new", rand::random::<u64>()));
        private(&tmp, &identity)?;
        std::fs::rename(tmp, file)?;
    }
    eprintln!("Worker {} ({})", identity.name, identity.id);
    if foreground {
        super::run(identity.token, config, endpoints).await
    } else {
        service::install().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_permissions_do_not_leak_between_service_and_foreground_runs() {
        let mut up = Up::default();
        up.policy.native = true;
        up.policy.allow_all = true;
        let (_, installed) = launch_policy(Some(&up), &Overrides::default());
        assert!(launch_policy(None, &installed).0.allow_all);
        assert!(!launch_policy(Some(&Up::default()), &installed).0.native);
        up.once = true;
        let (active, saved) = launch_policy(Some(&up), &Overrides::default());
        assert!(active.allow_all);
        assert!(!saved.native && !saved.allow_all);
    }
}
