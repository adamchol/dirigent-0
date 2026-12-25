//! Ephemeral startup state. Track the exact reservation until the lease is taken,
//! then only the latest phase. Never send raw player errors to viewers.
use super::*;
use pb::Startup;
use std::time::Instant;

struct Attempt {
    epoch: i64,
    phase: Startup,
    pending: Option<(Uuid, String)>,
    updated: Instant,
}

#[derive(Default)]
pub(super) struct Progress(std::sync::Mutex<HashMap<Uuid, Attempt>>);

impl Progress {
    pub fn launch(&self, id: Uuid, epoch: i64, worker: Uuid, player: &str) {
        self.0.lock().unwrap().insert(
            id,
            Attempt {
                epoch,
                phase: Startup::Launching,
                pending: Some((worker, player.into())),
                updated: Instant::now(),
            },
        );
    }

    pub fn record(&self, id: Uuid, epoch: i64, phase: Startup) {
        let mut entries = self.0.lock().unwrap();
        if entries.get(&id).is_none_or(|a| a.epoch <= epoch) {
            entries.insert(
                id,
                Attempt {
                    epoch,
                    phase,
                    pending: None,
                    updated: Instant::now(),
                },
            );
        }
    }

    pub fn clear(&self, id: Uuid) {
        self.0.lock().unwrap().remove(&id);
    }

    pub fn cancel(&self, id: Uuid, hosts: &Hosts) {
        let reservation = self.0.lock().unwrap().remove(&id).and_then(|a| a.pending);
        if let Some((worker, player)) = reservation {
            if let Some(host) = hosts.get(worker) {
                host.cancel_start(id, player);
            }
        }
    }

    pub fn prune(&self) {
        self.0
            .lock()
            .unwrap()
            .retain(|_, a| a.updated.elapsed() < Duration::from_secs(3600));
    }

    pub fn pending(&self, id: Uuid, epoch: i64) -> bool {
        self.0
            .lock()
            .unwrap()
            .get(&id)
            .is_some_and(|a| a.epoch == epoch && a.pending.is_some())
    }

    // The player can acquire the lease before its parent acknowledges spawn.
    pub fn acknowledge(&self, id: Uuid, epoch: i64) {
        if let Some(a) = self.0.lock().unwrap().get_mut(&id) {
            if a.epoch == epoch && a.phase == Startup::Launching {
                a.phase = Startup::Acquiring;
            }
        }
    }

    pub fn acquired(&self, id: Uuid, epoch: i64) {
        let mut entries = self.0.lock().unwrap();
        if entries
            .get(&id)
            .is_some_and(|a| a.epoch == epoch && a.pending.is_some())
        {
            entries.remove(&id);
        }
    }

    pub fn report(&self, id: Uuid, epoch: i64, phase: Startup) {
        if matches!(
            phase,
            Startup::Events
                | Startup::Workspace
                | Startup::Ready
                | Startup::EventsFailed
                | Startup::WorkspaceFailed
        ) {
            if phase.failed() {
                warn!(%id,epoch,?phase,"player startup failed");
            }
            self.record(id, epoch, phase);
        }
    }

    pub fn annotate(&self, sessions: &mut [SessionInfo]) {
        let entries = self.0.lock().unwrap();
        for s in sessions {
            if s.archived.is_some() {
                continue;
            }
            let phase = Uuid::parse_str(&s.id)
                .ok()
                .and_then(|id| entries.get(&id))
                .filter(|a| a.epoch == s.epoch)
                .map(|a| a.phase);
            s.startup = match &s.player {
                None if s.recovering => Some(Startup::Waiting),
                None => phase.filter(|p| p.failed()),
                Some(p) if !p.attached && s.worker.is_some() => {
                    Some(if phase == Some(Startup::Launching) {
                        Startup::Launching
                    } else {
                        Startup::Acquiring
                    })
                }
                Some(_) => phase,
            };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn late_ack_and_stale_failures_cannot_overwrite_progress() {
        let p = Progress::default();
        let id = Uuid::new_v4();
        p.launch(id, 2, Uuid::new_v4(), "player");
        assert!(p.pending(id, 2));
        p.acquired(id, 2);
        p.report(id, 2, Startup::Events);
        p.acknowledge(id, 2);
        p.report(id, 1, Startup::WorkspaceFailed);
        assert!(!p.pending(id, 2));
        assert_eq!(p.0.lock().unwrap()[&id].phase, Startup::Events);
    }
}
