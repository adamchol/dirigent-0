//! Worker placement: no implicit native execution or fallback from a pin. Only
//! disconnected leases are recovered; release, stop and archive cancel that intent.
use super::*;
use crate::workers::Worker;

pub struct Placement {
    pub owner: String,
    pub pin: Option<String>,
    pub execution: Option<Execution>,
    pub active: bool,
    pub resume: bool,
    pub epoch: i64,
}

pub async fn validate(
    c: &Control,
    user: &str,
    pin: Option<&str>,
    execution: Option<&Execution>,
) -> Result<(), Failed> {
    let bad = |msg: &str| (StatusCode::UNPROCESSABLE_ENTITY, msg.to_owned());
    let Some(e) = execution else {
        return if pin.is_none() {
            Ok(())
        } else {
            Err(bad("Choose an execution runtime"))
        };
    };
    if e.runtime == Runtime::Native && pin.is_none() {
        return Err(bad("Choose a personal worker for native execution"));
    }
    if let Some(dir) = &e.directory {
        if e.runtime != Runtime::Native
            || !std::path::Path::new(dir).is_absolute()
            || dir.contains('\0')
        {
            return Err(bad("Use an absolute directory on a native worker"));
        }
    }
    if let Some(id) = pin {
        let worker = workers::visible(c, user)
            .await
            .map_err(|e| failed("checking worker", e))?
            .into_iter()
            .find(|w| w.id.to_string() == id)
            .ok_or_else(|| bad("No such worker"))?;
        if e.runtime == Runtime::Native && (worker.shared || !worker.mine) {
            return Err(bad("Native execution is personal only"));
        }
        if let Some(h) = worker.host {
            if !compatible(&h.hello, e) {
                return Err(bad(
                    "This worker does not support that execution environment",
                ));
            }
        }
    }
    Ok(())
}

fn compatible(h: &pb::Hello, e: &Execution) -> bool {
    (match e.runtime {
        Runtime::Native => h.native && (e.directory.is_none() || h.directories),
        Runtime::Container => h.container && e.directory.is_none(),
    }) && e.arch.as_ref().is_none_or(|a| a == &h.arch)
        && e.labels.iter().all(|l| h.labels.contains(l))
}

fn rank(
    w: &Worker,
    session: Uuid,
    pin: Option<&str>,
    e: &Execution,
    r: Resources,
) -> Option<(bool, bool, bool, u32)> {
    let host = w.host.as_ref()?;
    let h = &host.hello;
    if w.draining
        || w.busy >= h.slots
        || pin.is_some_and(|id| id != w.id.to_string())
        || !compatible(h, e)
    {
        return None;
    }
    match e.runtime {
        Runtime::Native if pin.is_none() || !w.mine || w.shared => return None,
        Runtime::Container if !r.fits(w.free) => return None,
        _ => {}
    }
    Some((
        host.has_workspace(session),
        h.image_cached,
        !w.shared,
        h.slots - w.busy,
    ))
}

pub async fn start(
    c: &Control,
    id: Uuid,
    p: Placement,
    guard: tokio::sync::MutexGuard<'_, ()>,
    recovery: bool,
) -> anyhow::Result<Started> {
    if p.active {
        return Ok(Started::Active);
    }
    let Some(e) = p.execution else {
        return Ok(Started::Away("Select a worker and runtime".into()));
    };
    let r = c.store.machine(id).await?.unwrap_or(c.machines.defaults);
    let workers = workers::visible(c, &p.owner).await?;
    let Some((_, w)) = workers
        .iter()
        .filter_map(|w| rank(w, id, p.pin.as_deref(), &e, r).map(|key| (key, w)))
        .max_by_key(|(key, _)| *key)
    else {
        return Ok(Started::Away(
            if p.pin.is_some() {
                "The selected worker is offline, draining, full or incompatible"
            } else {
                "No compatible worker has capacity"
            }
            .into(),
        ));
    };
    let host = w.host.as_ref().unwrap();
    let player = Uuid::new_v4().to_string();
    let subject = player_subject(&player);
    // A native process has no VM boot or image pull to wait for.
    let startup = if e.runtime == Runtime::Native {
        c.startup.min(Duration::from_secs(30))
    } else {
        c.startup
    };
    let epoch = match c
        .store
        .reserve(id, &subject, &format!("worker:{}", w.id), startup)
        .await?
    {
        Reserve::Reserved(epoch) => epoch,
        other => return Ok(other.into()),
    };
    c.progress.launch(id, epoch, w.id, &player);
    let mut request = pb::Start {
        session: id.to_string(),
        player,
        epoch,
        token: c.auth.signer.lease(&id.to_string(), &subject),
        directory: e.directory,
        ..Default::default()
    };
    match e.runtime {
        Runtime::Native => request.runtime = "native".into(),
        Runtime::Container => {
            request.runtime = "container".into();
            request.cpu = r.cpu;
            request.memory = r.memory;
            request.disk = r.disk;
        }
    }
    drop(guard);
    if let Err(err) = host.start(request).await {
        // Never drop a successor's lease or one already taken despite a lost ACK.
        let canceled = c
            .store
            .db()
            .await?
            .execute(
                "WITH canceled AS (DELETE FROM dirigent.session_access \
             WHERE session_id=$1 AND subject=$2 AND role='player' AND expires_at IS NOT NULL \
             RETURNING session_id) UPDATE dirigent.sessions SET resume_worker=resume_worker AND $3 \
             WHERE id IN (SELECT session_id FROM canceled)",
                &[&id, &subject, &recovery],
            )
            .await?;
        if canceled > 0 {
            c.progress.record(id, epoch, pb::Startup::LaunchFailed);
        }
        return Err(err);
    }
    c.progress.acknowledge(id, epoch);
    Ok(Started::Player(epoch))
}

pub async fn stop(c: &Control, id: Uuid) -> anyhow::Result<()> {
    c.store
        .db()
        .await?
        .execute(
            "UPDATE dirigent.sessions SET resume_worker=false WHERE id=$1 AND resume_worker",
            &[&id],
        )
        .await?;
    Ok(())
}

async fn retry(c: &Control) -> anyhow::Result<()> {
    let pending = c
        .store
        .db()
        .await?
        .query(
            "SELECT id FROM dirigent.sessions s WHERE resume_worker AND archived IS NULL \
         AND NOT EXISTS (SELECT FROM dirigent.session_access a \
                         WHERE a.session_id=s.id AND a.role='player') ORDER BY created",
            &[],
        )
        .await?;
    for row in pending {
        let id = row.get(0);
        let guard = c.hosts.admission.lock().await;
        if let Some(p) = c.store.placement(id).await? {
            if p.resume && !p.active {
                // A never-acquired reservation is a startup failure, not a lost running player.
                if c.progress.pending(id, p.epoch) {
                    stop(c, id).await?;
                    c.progress.cancel(id, &c.hosts);
                    c.progress.record(id, p.epoch, pb::Startup::LeaseFailed);
                    warn!(%id, epoch=p.epoch, "worker player never acquired its lease");
                    continue;
                }
                match start(c, id, p, guard, true).await {
                    Ok(Started::Player(_)) => info!(%id,"resuming worker session"),
                    Err(e) => warn!(%id,"resuming worker session: {e:#}"),
                    _ => {}
                }
            }
        }
    }
    Ok(())
}

pub async fn recover(c: &Control) {
    let mut interval = tokio::time::interval(Duration::from_secs(5));
    let mut renew = tokio::time::interval(Duration::from_secs(60));
    loop {
        let result = tokio::select! {
            _ = interval.tick() => retry(c).await,
            _ = renew.tick() => { c.progress.prune(); workers::renew(c).await },
        };
        if let Err(e) = result {
            warn!("reconciling workers: {e:#}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn capacity_locality_drain_and_strict_pins() {
        let hosts = Hosts::default();
        let session = Uuid::new_v4();
        let (tx, _rx) = mpsc::channel(1);
        let size = Resources {
            cpu: 2,
            memory: 4,
            disk: 10,
        };
        let make = |local: bool| {
            let id = Uuid::new_v4();
            let hello = pb::Hello {
                container: true,
                slots: 2,
                image_cached: !local,
                sessions: if local {
                    vec![session.to_string()]
                } else {
                    vec![]
                },
                ..Default::default()
            };
            Worker {
                id,
                name: "builder".into(),
                mine: true,
                shared: false,
                draining: false,
                temporary: false,
                host: Some(hosts.connect(id, hello, tx.clone())),
                busy: 1,
                free: size,
            }
        };
        let mut local = make(true);
        let cached = make(false);
        let score = |w: &Worker| rank(w, session, None, &Execution::default(), size);
        assert!(score(&local) > score(&cached));
        assert!(rank(
            &cached,
            session,
            Some(&local.id.to_string()),
            &Execution::default(),
            size
        )
        .is_none());
        local.draining = true;
        assert_eq!(score(&local), None);
        local.draining = false;
        local.busy = 2;
        assert_eq!(score(&local), None);
        local.busy = 1;
        local.free.memory = 3;
        assert_eq!(score(&local), None);
    }

    #[test]
    fn matching_never_converts_a_container_to_native() {
        let mut h = pb::Hello {
            native: true,
            arch: "aarch64".into(),
            ..Default::default()
        };
        let mut e = Execution::default();
        assert!(!compatible(&h, &e));
        e.runtime = Runtime::Native;
        assert!(compatible(&h, &e));
        e.directory = Some("/work".into());
        assert!(!compatible(&h, &e));
        h.directories = true;
        e.labels.push("xcode".into());
        assert!(!compatible(&h, &e));
        h.labels = e.labels.clone();
        assert!(compatible(&h, &e));
        e.arch = Some("x86_64".into());
        assert!(!compatible(&h, &e));
    }
}
