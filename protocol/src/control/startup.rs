//! Startup decisions shared by the worker, player and control. No clocks or I/O.
use super::{pb::Startup, Runtime};
use std::time::Duration;

pub const WORKER_ACQUIRE: Duration = Duration::from_secs(30);
pub const OPEN_EVENTS: Duration = Duration::from_secs(30);
pub const SWEEP: Duration = Duration::from_secs(1);
pub const RECONCILE: Duration = Duration::from_secs(5);

pub fn reservation(runtime: Runtime, configured: Duration) -> Duration {
    match runtime {
        // A native process has no VM boot or image pull to wait for.
        Runtime::Native => configured.min(WORKER_ACQUIRE),
        Runtime::Container => configured,
    }
}

/// The player's last phase determines what it can report before releasing its lease.
pub fn player_failure(phase: Startup) -> Option<Startup> {
    match phase {
        Startup::Ready => None,
        Startup::Events => Some(Startup::EventsFailed),
        _ => Some(Startup::WorkspaceFailed),
    }
}

/// One session's ephemeral control state. Only an unclaimed reservation can be canceled.
#[derive(Default)]
pub struct Progress<R> {
    latest: Option<(i64, Startup)>,
    reservation: Option<R>,
}

impl<R> Progress<R> {
    pub fn launch(epoch: i64, reservation: R) -> Self {
        Self {
            latest: Some((epoch, Startup::Launching)),
            reservation: Some(reservation),
        }
    }

    pub fn record(&mut self, epoch: i64, phase: Startup) -> bool {
        if self.latest.is_some_and(|(current, _)| current > epoch) {
            return false;
        }
        self.latest = Some((epoch, phase));
        self.reservation = None;
        true
    }

    pub fn phase(&self, epoch: i64) -> Option<Startup> {
        self.latest.filter(|(e, _)| *e == epoch).map(|(_, p)| p)
    }

    pub fn into_reservation(self) -> Option<R> {
        self.reservation
    }

    pub fn pending(&self, epoch: i64) -> bool {
        self.phase(epoch).is_some() && self.reservation.is_some()
    }

    /// An expired reservation that was never acquired needs explicit Retry,
    /// unlike a lost running player which can be resumed automatically.
    pub fn expired(&self, epoch: i64) -> Option<Startup> {
        self.pending(epoch).then_some(Startup::LeaseFailed)
    }

    // The player can acquire the lease before its parent acknowledges spawn.
    pub fn acknowledge(&mut self, epoch: i64) {
        if self.phase(epoch) == Some(Startup::Launching) {
            self.latest = Some((epoch, Startup::Acquiring));
        }
    }
}

/// What a non-archived session shows, even when a progress report is missing.
pub fn visible(
    phase: Option<Startup>,
    attached: Option<bool>,
    worker: bool,
    recovering: bool,
) -> Option<Startup> {
    match attached {
        None if recovering => Some(Startup::Waiting),
        None => phase.filter(|p| p.failed()),
        Some(false) if worker && phase != Some(Startup::Launching) => Some(Startup::Acquiring),
        Some(_) => phase,
    }
}
