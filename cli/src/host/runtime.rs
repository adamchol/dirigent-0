//! The local trust boundary. Control can ask for a runtime and a directory, not an
//! arbitrary command, image or mount. No failure ever falls back to native.
use super::*;
use tokio::process::Command;

impl Config {
    pub fn check(&self) -> anyhow::Result<()> {
        anyhow::ensure!(self.native || !self.no_container, "no runtime enabled");
        anyhow::ensure!(
            self.native || (!self.allow_all && self.allow.is_empty()),
            "directory access requires native = true"
        );
        anyhow::ensure!(
            !self.allow_all || self.allow.is_empty(),
            "choose either allow_all or allow"
        );
        anyhow::ensure!(
            self.engine
                .as_deref()
                .is_none_or(|s| matches!(s, "podman" | "docker")),
            "engine must be podman or docker"
        );
        anyhow::ensure!(
            self.roots().iter().all(|r| r.is_absolute()),
            "worker roots must be absolute"
        );
        for path in &self.allow {
            let path = expand(path);
            anyhow::ensure!(
                path.is_absolute() && path.is_dir(),
                "not an absolute directory: {}",
                path.display()
            );
        }
        Ok(())
    }

    async fn probe(engine: &str, args: &[&str]) -> bool {
        let mut cmd = Command::new(engine);
        cmd.args(args)
            .kill_on_drop(true)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
        matches!(tokio::time::timeout(Duration::from_secs(8),cmd.status()).await,Ok(Ok(s)) if s.success())
    }

    pub async fn prepare(&mut self) -> anyhow::Result<()> {
        if self.no_container {
            return Ok(());
        }
        let engines = self.engine.clone().map_or_else(
            || vec!["podman".to_owned(), "docker".to_owned()],
            |s| vec![s],
        );
        for engine in engines {
            if Self::probe(&engine, &["info"]).await {
                self.engine = Some(engine);
                self.image.get_or_insert_with(|| {
                    let release = dirigent_player::version()
                        .split('+')
                        .next()
                        .unwrap_or("dev");
                    let tag = if release == "dev" { "master" } else { release };
                    format!("ghcr.io/adamchol/dirigent-runtime:{tag}")
                });
                return Ok(());
            }
        }
        if self.native {
            info!("Native only · no running Podman or Docker engine found");
            self.no_container = true;
            return Ok(());
        }
        anyhow::bail!(
            "start rootless Podman or Docker to run containers; native execution is disabled"
        )
    }

    pub async fn cached(&self) -> bool {
        match (&self.engine, &self.image) {
            (Some(engine), Some(image)) if !self.no_container => {
                Self::probe(engine, &["image", "inspect", image]).await
            }
            _ => false,
        }
    }
}

pub fn managed(dir: &Path) -> bool {
    !dir.is_symlink()
        && dir
            .join(".dirigent")
            .symlink_metadata()
            .is_ok_and(|m| m.is_file())
}

pub fn in_scope(dir: &Path, scope: &str) -> bool {
    managed(dir)
        && !scope.is_empty()
        && std::fs::read(dir.join(".dirigent")).is_ok_and(|s| s == scope.as_bytes())
}

fn external(path: &Path, config: &Config, roots: &[PathBuf]) -> anyhow::Result<PathBuf> {
    anyhow::ensure!(
        config.native && path.is_absolute(),
        "an absolute native directory is required"
    );
    let path = path
        .canonicalize()
        .with_context(|| format!("opening {}", path.display()))?;
    anyhow::ensure!(path.is_dir(), "not a directory");
    for root in roots {
        let root = root.canonicalize()?;
        anyhow::ensure!(
            !root.starts_with(&path) && !path.starts_with(&root),
            "directory overlaps managed storage"
        );
    }
    anyhow::ensure!(
        dirigent_protocol::control::lease::directory_allowed(
            &path,
            config.allow_all,
            config
                .allow
                .iter()
                .filter_map(|a| expand(a).canonicalize().ok()),
        ),
        "directory is not allowed by this worker"
    );
    std::fs::File::open(&path)?
        .try_lock()
        .context("existing directory already in use")?;
    Ok(path)
}

pub fn workspace(
    s: &pb::Start,
    c: &Config,
    roots: &[PathBuf],
) -> anyhow::Result<(PathBuf, PathBuf)> {
    anyhow::ensure!(
        is_uuid(&s.session) && is_uuid(&s.player),
        "invalid session or player"
    );
    match s.runtime.as_str() {
        "native" => anyhow::ensure!(
            c.native && (s.cpu, s.memory, s.disk) == (0, 0, 0),
            "native execution not enabled or unexpected resource limits"
        ),
        "container" => anyhow::ensure!(
            !c.no_container && s.directory.is_none() && s.cpu > 0 && s.memory > 0 && s.disk > 0,
            "invalid container request"
        ),
        _ => anyhow::bail!("unsupported runtime"),
    }
    let existing = s
        .directory
        .as_deref()
        .map(|p| external(Path::new(p), c, roots))
        .transpose()?;
    let dir = directory(&s.session, roots);
    if !dir.try_exists()? {
        std::fs::create_dir(&dir)?;
        std::fs::write(dir.join(".dirigent"), &c.scope)?;
    }
    anyhow::ensure!(
        in_scope(&dir, &c.scope),
        "directory is not managed by this account and server"
    );
    let dir = dir.canonicalize()?;
    for sub in ["workspace", "state"] {
        let p = dir.join(sub);
        anyhow::ensure!(!p.is_symlink(), "refusing symlinked storage");
        std::fs::create_dir_all(p)?;
    }
    let workdir = existing.unwrap_or_else(|| dir.join("workspace"));
    Ok((dir, workdir))
}

pub fn command(
    s: &pb::Start,
    c: &Config,
    m: &Machine,
    dir: &Path,
    workdir: &Path,
) -> anyhow::Result<Command> {
    let kopia = c
        .kopia_token_file
        .as_ref()
        .filter(|_| s.directory.is_none())
        .map(std::fs::read_to_string)
        .transpose()?;
    let mut cmd = match s.runtime.as_str() {
        "native" if c.native => {
            let env = dir.join("environment.md");
            std::fs::write(&env, m.environment(c))?;
            let mut cmd = Command::new(std::env::current_exe()?);
            cmd.arg(crate::PLAYER)
                .arg("--workdir")
                .arg(workdir)
                .arg("--state-dir")
                .arg(dir.join("state"))
                .arg("--environment")
                .arg(env)
                .env_clear()
                .envs(
                    PASSED_ON
                        .iter()
                        .filter_map(|k| Some((k, std::env::var_os(k)?))),
                );
            if s.directory.is_some() {
                cmd.arg("--external-directory");
            }
            cmd
        }
        "container" if !c.no_container => {
            let engine = c.engine.as_deref().context("no container engine")?;
            let mut cmd = Command::new(engine);
            let mount = workdir.to_str().context("non-UTF8 worker root")?;
            anyhow::ensure!(!mount.contains(':'), "invalid volume path");
            cmd.args([
                "run",
                "--rm",
                "--name",
                &format!("dirigent-{}", s.player),
                "--cap-drop=ALL",
                "--security-opt=no-new-privileges",
                "--cpus",
                &s.cpu.to_string(),
                "--memory",
                &format!("{}g", s.memory),
                "--volume",
                &format!("{mount}:/workspace:Z"),
                "--env",
                "DIRIGENT_LEASE_TOKEN",
            ]);
            if kopia.is_some() {
                cmd.args(["--env", "DIRIGENT_KOPIA_TOKEN"]);
            }
            cmd.arg(c.image.as_ref().context("no runtime image")?)
                .args([
                    "--workdir",
                    "/workspace",
                    "--state-dir",
                    "/var/lib/dirigent",
                ]);
            cmd
        }
        _ => anyhow::bail!("runtime not enabled"),
    };
    if let Some(token) = kopia {
        cmd.env("DIRIGENT_KOPIA_TOKEN", token.trim());
    }
    Ok(cmd)
}

/// Bind mounts don't inherit overlay quotas. Enforce the workspace budget separately;
/// CPU and memory are enforced by the engine's cgroups.
pub async fn wait(
    child: &mut tokio::process::Child,
    player: &str,
    engine: Option<String>,
    workspace: &Path,
    disk: u32,
) -> std::io::Result<std::process::ExitStatus> {
    if disk == 0 {
        return child.wait().await;
    }
    let Some(engine) = engine else {
        return child.wait().await;
    };
    loop {
        tokio::select! { result=child.wait()=>return result,_=tokio::time::sleep(Duration::from_secs(30))=>{} }
        let usage = Command::new("du").arg("-sk").arg(workspace).output().await;
        let kib = usage.ok().and_then(|o| {
            String::from_utf8_lossy(&o.stdout)
                .split_whitespace()
                .next()?
                .parse::<u64>()
                .ok()
        });
        if kib.is_some_and(|k| k > u64::from(disk) * 1024 * 1024) {
            warn!(player, disk, "container workspace exceeded disk budget");
            let _ = Command::new(&engine)
                .args(["stop", &format!("dirigent-{player}")])
                .status()
                .await;
            return child.wait().await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn runtime_requests_fail_closed_before_creating_storage() {
        let tmp = tempfile::tempdir().unwrap();
        let roots = vec![tmp.path().to_owned()];
        let mut request = pb::Start {
            session: "13cf73da-80e7-48aa-b783-ff15bede8da1".into(),
            player: "13cf73da-80e7-48aa-b783-ff15bede8da2".into(),
            runtime: "native".into(),
            ..Default::default()
        };
        let mut config = Config {
            scope: "test".into(),
            ..Config::default()
        };
        assert!(workspace(&request, &config, &roots).is_err());
        config.native = true;
        request.cpu = 1;
        assert!(workspace(&request, &config, &roots).is_err());
        request.runtime = "container".into();
        request.memory = 2;
        request.disk = 5;
        request.directory = Some("/tmp".into());
        assert!(workspace(&request, &config, &roots).is_err());
        assert_eq!(tmp.path().read_dir().unwrap().count(), 0);
        request.directory = None;
        let (_, dir) = workspace(&request, &config, &roots).unwrap();
        assert!(dir.ends_with("workspace"));
    }

    #[test]
    fn explicit_native_and_canonical_allow_list() {
        let tmp = tempfile::tempdir().unwrap();
        let roots = vec![tmp.path().join("managed")];
        let allowed = tmp.path().join("allowed");
        let other = tmp.path().join("other");
        for d in [&roots[0], &allowed, &other] {
            std::fs::create_dir(d).unwrap();
        }
        let mut c = Config {
            allow: vec![allowed.clone()],
            ..Default::default()
        };
        assert!(external(&allowed, &c, &roots).is_err());
        c.native = true;
        assert!(external(&allowed, &c, &roots).is_ok());
        std::os::unix::fs::symlink(&other, allowed.join("link")).unwrap();
        assert!(external(&allowed.join("link"), &c, &roots).is_err());
        c.allow_all = true;
        assert_eq!(
            external(&allowed.join("link"), &c, &roots).unwrap(),
            other.canonicalize().unwrap()
        );
        assert!(external(tmp.path(), &c, &roots).is_err());
        assert!(external(&roots[0], &c, &roots).is_err());
        assert!(external(&other.join("missing"), &c, &roots).is_err());
        let lock = std::fs::File::open(&other).unwrap();
        lock.try_lock().unwrap();
        assert!(external(&other, &c, &roots).is_err());
    }
}
