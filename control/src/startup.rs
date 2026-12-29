//! Ephemeral startup state. Track the exact reservation until the lease is taken,
//! then only the latest phase. Never send raw player errors to viewers.
use super::*;
use dirigent_protocol::control::startup::{visible, Progress as SessionProgress};
use pb::Startup;
use std::time::Instant;

struct Attempt {
    progress: SessionProgress<(Uuid, String)>,
    updated: Instant,
}

#[derive(Default)]
pub(super) struct Progress(std::sync::Mutex<HashMap<Uuid, Attempt>>);

impl Progress {
    pub fn launch(&self, id: Uuid, epoch: i64, worker: Uuid, player: &str) {
        self.0.lock().unwrap().insert(
            id,
            Attempt {
                progress: SessionProgress::launch(epoch, (worker, player.into())),
                updated: Instant::now(),
            },
        );
    }

    pub fn record(&self, id: Uuid, epoch: i64, phase: Startup) {
        let mut entries = self.0.lock().unwrap();
        let now = Instant::now();
        let entry = entries.entry(id).or_insert_with(|| Attempt {
            progress: SessionProgress::default(),
            updated: now,
        });
        if entry.progress.record(epoch, phase) {
            entry.updated = now;
        }
    }

    pub fn clear(&self, id: Uuid) {
        self.0.lock().unwrap().remove(&id);
    }

    pub fn cancel(&self, id: Uuid, hosts: &Hosts) {
        let reservation = self
            .0
            .lock()
            .unwrap()
            .remove(&id)
            .and_then(|a| a.progress.into_reservation());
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

    pub fn expired(&self, id: Uuid, epoch: i64) -> Option<Startup> {
        self.0
            .lock()
            .unwrap()
            .get(&id)
            .and_then(|a| a.progress.expired(epoch))
    }

    pub fn acknowledge(&self, id: Uuid, epoch: i64) {
        if let Some(a) = self.0.lock().unwrap().get_mut(&id) {
            a.progress.acknowledge(epoch);
        }
    }

    pub fn acquired(&self, id: Uuid, epoch: i64) {
        let mut entries = self.0.lock().unwrap();
        if entries.get(&id).is_some_and(|a| a.progress.pending(epoch)) {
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
                .and_then(|a| a.progress.phase(s.epoch));
            s.startup = visible(
                phase,
                s.player.as_ref().map(|p| p.attached),
                s.worker.is_some(),
                s.recovering,
            );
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
        assert_eq!(p.expired(id, 2), Some(Startup::LeaseFailed));
        p.acquired(id, 2);
        p.report(id, 2, Startup::Events);
        p.acknowledge(id, 2);
        p.report(id, 1, Startup::WorkspaceFailed);
        assert_eq!(p.expired(id, 2), None);
        assert_eq!(
            p.0.lock().unwrap()[&id].progress.phase(2),
            Some(Startup::Events)
        );
    }
}
