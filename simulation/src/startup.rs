//! One native worker, one committed input. A fault gates only the player's
//! connection; the worker's own control stream and the user's journal stay up.
use std::time::Duration;

use anyhow::{ensure, Context};
use clap::ValueEnum;
use dirigent_protocol::control::{pb::Startup, startup, Runtime};
use dirigent_protocol::{fold::Fold, Event, TurnEndReason};
use serde::{Deserialize, Serialize};

use crate::scheduler::Scheduler;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ValueEnum)]
#[serde(rename_all = "snake_case")]
pub enum Scenario {
    Healthy,
    Lease,
    Events,
    WorkerSleep,
    ControlCrash,
    PlayerCrash,
    LostAck,
    StopRace,
    Drain,
    Revoke,
    Placement,
    Generated,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Start,
    Spawn,
    Acknowledge,
    Input,
    Acquire,
    Attach,
    History,
    Workspace,
    Report(Startup),
    TurnStarted,
    TurnEnded,
    AcquireTimeout,
    Sweep,
    Reconcile,
    OpenTimeout,
    Release,
    Heal,
    Watchdog,
    Cluster(crate::recovery::Op),
}

use Action::*;
type Clock = Scheduler<Action>;
const HOP: Duration = Duration::from_millis(1);

/// One ordered stream. Ties are possible across streams, never within one.
#[derive(Default)]
struct Link {
    blocked: bool,
    last_delivery: u64,
}

impl Link {
    fn send(&mut self, clock: &mut Clock, action: Action) {
        if !self.blocked {
            let delay = self.last_delivery.saturating_sub(clock.now()) + 1;
            self.last_delivery = clock.now() + delay;
            clock.after(Duration::from_millis(delay), action);
        }
    }
}

#[derive(Default)]
struct Network {
    worker: Link,
    control: Link,
    journal: Link,
}

/// The session row, player access row and committed event log survive player exit.
#[derive(Default)]
struct Store {
    epoch: i64,
    resume: bool,
    attached: Option<bool>,
    log: Vec<(String, Event)>,
}

impl Store {
    fn history(&self) -> Fold {
        let mut fold = Fold::default();
        for (id, event) in &self.log {
            fold.apply(id, event);
        }
        fold
    }
}

struct Player {
    epoch: i64,
    phase: Startup,
    input: Option<String>,
}

#[derive(Default)]
pub struct Session {
    store: Store,
    network: Network,
    progress: startup::Progress<()>,
    player: Option<Player>,
    // Observer state, never consulted by the player or the journal.
    accepted: bool,
    failure: Option<Startup>,
}

impl Session {
    pub fn new(scenario: Scenario, clock: &mut Clock) -> Self {
        clock.after(Duration::ZERO, Start);
        // Independent of the player. There is no second submission on Retry.
        clock.after(Duration::from_millis(3), Input);
        let mut session = Self::default();
        session.network.control.blocked = scenario == Scenario::Lease;
        session.network.journal.blocked = scenario == Scenario::Events;
        session
    }

    pub fn epoch(&self) -> i64 {
        self.store.epoch
    }

    pub fn visible(&self) -> Option<Startup> {
        startup::visible(
            self.progress.phase(self.epoch()),
            self.store.attached,
            true,
            self.store.resume,
        )
    }

    fn stage(&mut self, phase: Startup, clock: &mut Clock) -> anyhow::Result<()> {
        self.player.as_mut().context("missing player")?.phase = phase;
        self.network.control.send(clock, Report(phase));
        Ok(())
    }

    pub fn step(&mut self, action: Action, clock: &mut Clock) -> anyhow::Result<()> {
        let db = &mut self.store;
        match action {
            Start => {
                ensure!(
                    db.attached.is_none() && self.player.is_none(),
                    "overlapping attempts"
                );
                db.epoch += 1;
                db.attached = Some(false);
                db.resume = true;
                self.progress = startup::Progress::launch(db.epoch, ());
                let ttl = startup::reservation(Runtime::Native, Duration::from_secs(60));
                clock.tick_after(ttl, startup::SWEEP, Sweep);
                self.network.worker.send(clock, Spawn);
                // Independent test bound, not a production timer (see worker-faults.ts).
                clock.after(Duration::from_secs(42), Watchdog);
            }
            Spawn => {
                self.player = Some(Player {
                    epoch: db.epoch,
                    phase: Startup::Acquiring,
                    input: None,
                });
                self.network.worker.send(clock, Acknowledge);
                self.network.control.send(clock, Acquire);
                clock.after(startup::WORKER_ACQUIRE, AcquireTimeout);
            }
            Acknowledge => self.progress.acknowledge(db.epoch),
            Input => {
                db.log.push((
                    "message".into(),
                    Event::UserMessage {
                        text: "hello".into(),
                        via: None,
                        attachments: vec![],
                    },
                ));
                self.accepted = true;
            }
            Acquire => {
                ensure!(db.attached == Some(false), "no reservation");
                db.attached = Some(true);
                clock.cancel(AcquireTimeout);
                clock.cancel(Sweep);
                if self.progress.pending(db.epoch) {
                    self.progress = startup::Progress::default();
                }
                self.stage(Startup::Events, clock)?;
                self.network.journal.send(clock, Attach);
                clock.after(startup::OPEN_EVENTS, OpenTimeout);
            }
            Attach => {
                db.log.push((
                    format!("attach-{}", db.epoch),
                    Event::PlayerAttached {
                        epoch: db.epoch,
                        version: None,
                        environment: None,
                        settings: None,
                    },
                ));
                self.network.journal.send(clock, History);
            }
            History => {
                clock.cancel(OpenTimeout);
                let player = self.player.as_mut().context("history without player")?;
                player.input = db.history().queued().first().map(|(id, _)| id.clone());
                self.stage(Startup::Workspace, clock)?;
                clock.after(Duration::from_millis(2), Workspace);
            }
            Workspace => {
                self.stage(Startup::Ready, clock)?;
                self.network.journal.send(clock, TurnStarted);
            }
            Report(phase) => {
                ensure!(db.attached == Some(true), "report without a held lease");
                self.progress.record(db.epoch, phase);
            }
            TurnStarted => {
                let input = self
                    .player
                    .as_mut()
                    .context("turn without player")?
                    .input
                    .take()
                    .context("no queued input after replay")?;
                db.log.push(("turn".into(), Event::TurnStarted { input }));
                self.network.journal.send(clock, TurnEnded);
            }
            TurnEnded => {
                db.log.push((
                    "end".into(),
                    Event::TurnEnded {
                        reason: TurnEndReason::Completed,
                        interrupt: None,
                    },
                ));
                clock.cancel(Watchdog);
            }
            // No lease: the player exits, but only control's sweep and reconciliation
            // can retire the reservation and expose a failure to the user.
            AcquireTimeout => self.player = None,
            Sweep => {
                ensure!(db.attached == Some(false), "swept a held lease");
                db.attached = None;
                clock.tick_after(Duration::ZERO, startup::RECONCILE, Reconcile);
            }
            Reconcile => {
                if db.resume && db.attached.is_none() {
                    let failure = self
                        .progress
                        .expired(db.epoch)
                        .context("unexpected automatic recovery of a never-acquired lease")?;
                    db.resume = false;
                    self.progress.record(db.epoch, failure);
                }
            }
            OpenTimeout => {
                let phase = self
                    .player
                    .as_ref()
                    .context("timeout without player")?
                    .phase;
                if let Some(failure) = startup::player_failure(phase) {
                    self.stage(failure, clock)?;
                }
                // The ordered control stream flushes progress before half-close.
                self.network.control.send(clock, Release);
            }
            Release => {
                self.player = None;
                db.attached = None;
                db.resume = false;
            }
            Heal => {
                self.network.control.blocked = false;
                self.network.journal.blocked = false;
                clock.after(HOP, Start);
            }
            Watchdog => anyhow::bail!("P1: no completion or visible startup failure within 42s"),
            Cluster(_) => anyhow::bail!("unexpected cluster operation"),
        }
        // Retry only after the user can see the failure and the session is idle.
        if self.failure.is_none() && self.store.attached.is_none() {
            if let Some(reason) = self.visible().filter(|s| s.failed()) {
                self.failure = Some(reason);
                clock.cancel(Watchdog);
                clock.after(HOP, Heal);
            }
        }
        Ok(())
    }

    pub fn complete(&self) -> bool {
        matches!(self.store.log.last(), Some((_, Event::TurnEnded { .. })))
    }

    /// Check the observable contract after every transition, independent of the
    /// timers and of the code that chose which failure to report.
    pub fn check(&self, scenario: Scenario) -> anyhow::Result<()> {
        let db = &self.store;
        let expected = match scenario {
            Scenario::Healthy => None,
            Scenario::Lease => Some(Startup::LeaseFailed),
            Scenario::Events => Some(Startup::EventsFailed),
            _ => anyhow::bail!("not a startup scenario"),
        };
        if db.attached == Some(true) {
            ensure!(
                self.player.as_ref().is_some_and(|p| p.epoch == db.epoch),
                "S1: lease without its player"
            );
        }
        if self.failure.is_some() {
            ensure!(
                self.failure == expected,
                "P1: expected {expected:?}, saw {:?}",
                self.failure
            );
        }
        let mut turns = 0;
        let mut messages = 0;
        for (id, event) in &db.log {
            match event {
                Event::UserMessage { .. } if id == "message" => messages += 1,
                Event::TurnStarted { input } => {
                    ensure!(input == "message", "S3: wrong input");
                    turns += 1;
                }
                _ => {}
            }
        }
        let history = db.history();
        ensure!(
            messages == usize::from(self.accepted) && history.queued().len() + turns == messages,
            "S3: committed input lost or duplicated"
        );
        if turns > 0 {
            ensure!(
                turns == 1
                    && db.attached == Some(true)
                    && self
                        .player
                        .as_ref()
                        .is_some_and(|p| p.phase == Startup::Ready),
                "S1: turn without one ready holder"
            );
            ensure!(
                self.failure == expected && db.epoch == 1 + i64::from(expected.is_some()),
                "P5: wrong retry history"
            );
        }
        if self.complete() {
            ensure!(
                turns == 1 && history.open().is_none() && self.visible() == Some(Startup::Ready),
                "P4: incomplete turn or not visibly ready"
            );
        }
        Ok(())
    }
}
