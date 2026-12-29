//! Two concurrent sessions compete for two one-slot workers. Dispatch commits
//! a reservation before delivery. Only the access row survives a control crash;
//! local processes can outlive that row and reconnect after reassignment.
mod faults;
mod journal;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::time::Duration;

use anyhow::{ensure, Context};
use dirigent_protocol::control::{
    lease::{self, Candidate, Decision},
    pb::{Hello, Startup},
    startup, Execution, Resources, Runtime,
};
use dirigent_protocol::{rows, TurnEndReason};
use serde::{Deserialize, Serialize};

use crate::{Action, Scheduler};
pub use faults::{plan, Fault, Plan};
use journal::Journal;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Worker {
    Laptop,
    Server,
}
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Job {
    Main,
    Pinned,
}

const WORKERS: [Worker; 2] = [Worker::Laptop, Worker::Server];
const JOBS: [Job; 2] = [Job::Main, Job::Pinned];
const GRACE: Duration = Duration::from_secs(10);
const SIZE: Resources = Resources {
    cpu: 1,
    memory: 2,
    disk: 10,
};

/// A new dispatch always gets a unique player subject, even on the same host.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug, Serialize, Deserialize)]
pub struct Actor {
    job: Job,
    worker: Worker,
    epoch: i64,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Op {
    Fault(Fault),
    Dispatch(Job),
    Deliver(Actor),
    SpawnAck(Actor),
    Acquire(Actor),
    Write(Actor),
    Ack(Actor),
    Sweep(Job),
    Reconcile,
    Verify,
}
use Op::*;
type Clock = Scheduler<Action>;

fn send(clock: &mut Clock, ms: u64, op: Op) {
    clock.after(Duration::from_millis(ms), Action::Cluster(op));
}

#[derive(Default)]
struct Node {
    asleep: bool,
    draining: bool,
    revoked: bool,
}

#[derive(Clone, Copy)]
struct Grant {
    player: Actor,
    expires: Option<u64>,
}

struct Session {
    epoch: i64,
    grant: Option<Grant>,
    resume: bool,
    log: Journal,
    // Ephemeral control state and outstanding user start request, respectively.
    progress: startup::Progress<()>,
    requested: bool,
}

impl Default for Session {
    fn default() -> Self {
        Self {
            epoch: 0,
            grant: None,
            resume: false,
            log: Journal::default(),
            progress: Default::default(),
            requested: true,
        }
    }
}

impl Session {
    fn detach(&mut self, clock: &mut Clock) {
        if let Some(g) = &mut self.grant {
            if g.expires.is_none() {
                g.expires = Some(clock.now() + GRACE.as_millis() as u64);
                clock.tick_after(GRACE, startup::SWEEP, Action::Cluster(Sweep(g.player.job)));
            }
        }
    }

    fn visible(&self) -> Option<Startup> {
        startup::visible(
            self.progress.phase(self.epoch),
            self.grant.map(|g| g.expires.is_none()),
            true,
            self.resume,
        )
    }
}

#[derive(Default)]
struct Process {
    unconfirmed: bool,
}

#[derive(Default, PartialEq, Eq)]
enum Directory {
    #[default]
    Present,
    Missing,
    Redirected,
}

impl Directory {
    fn allowed(&self) -> bool {
        let canonical = match self {
            Self::Missing => return false,
            Self::Present => "/work/repo",
            Self::Redirected => "/work-other/repo",
        };
        lease::directory_allowed(canonical.as_ref(), false, std::iter::once("/work".into()))
    }
}

#[derive(Default)]
pub struct Cluster {
    sessions: [Session; 2],
    nodes: [Node; 2],
    processes: BTreeMap<Actor, Process>,
    down: bool,
    lose_ack: bool,
    directory: Directory,
    // Observer only: never used to decide whether to dispatch or accept a write.
    stopped: [bool; 2],
    fenced: usize,
    duplicate_inserts: usize,
}

/// Keep the original trace's epoch and phase for Main, and check both sessions'
/// placement and outcomes during replay, including decisions with no new messages.
#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    pinned_epoch: i64,
    pinned_startup: Option<Startup>,
    holders: [Option<Worker>; 2],
    turns: [Option<TurnEndReason>; 2],
    fenced: usize,
    retries: usize,
}

impl Cluster {
    pub fn observe(&self) -> Snapshot {
        let pinned = &self.sessions[Job::Pinned as usize];
        Snapshot {
            pinned_epoch: pinned.epoch,
            pinned_startup: pinned.visible(),
            holders: self
                .sessions
                .each_ref()
                .map(|s| s.grant.map(|g| g.player.worker)),
            turns: self.sessions.each_ref().map(|s| s.log.ended()),
            fenced: self.fenced,
            retries: self.duplicate_inserts,
        }
    }

    pub fn new(clock: &mut Clock, plan: &[(u64, Fault)]) -> anyhow::Result<Self> {
        ensure!(plan.len() <= 32, "too many scheduled faults");
        for &(at, fault) in plan {
            ensure!(at <= 32_000, "fault outside injection window");
            send(clock, at, Fault(fault));
        }
        send(clock, 2, Dispatch(Job::Main));
        send(clock, 100, Dispatch(Job::Pinned));
        clock.after(startup::RECONCILE, Action::Cluster(Reconcile));
        // Independent liveness bound after healing, including orphaned reservations.
        send(clock, 110_000, Verify);
        Ok(Self::default())
    }

    pub fn snapshot(&self) -> (i64, Option<Startup>) {
        let main = &self.sessions[Job::Main as usize];
        (main.epoch, main.visible())
    }

    fn online(&self, worker: Worker) -> bool {
        let node = &self.nodes[worker as usize];
        !node.asleep && !node.revoked
    }

    fn busy(&self, worker: Worker) -> u32 {
        self.sessions
            .iter()
            .filter(|s| s.grant.is_some_and(|g| g.player.worker == worker))
            .count() as u32
    }

    fn select(&self, job: Job) -> Option<Worker> {
        let pinned = job == Job::Pinned;
        let execution = if pinned {
            Execution {
                runtime: Runtime::Native,
                directory: Some("/work/repo".into()),
                ..Default::default()
            }
        } else {
            Execution::default()
        };
        WORKERS
            .into_iter()
            .filter(|&w| self.online(w))
            .filter_map(|w| {
                let laptop = w == Worker::Laptop;
                let busy = self.busy(w);
                let hello = Hello {
                    container: true,
                    native: true,
                    directories: true,
                    slots: 1,
                    ..Default::default()
                };
                let candidate = Candidate {
                    hello: &hello,
                    busy,
                    free: if busy == 0 {
                        SIZE
                    } else {
                        SIZE.remaining(SIZE)
                    },
                    mine: laptop,
                    shared: !laptop,
                    draining: self.nodes[w as usize].draining,
                };
                candidate
                    .rank(pinned.then_some(laptop), &execution, SIZE, false)
                    .map(|score| (score, w))
            })
            .max_by_key(|(score, _)| *score)
            .map(|(_, w)| w)
    }

    fn dispatch(&mut self, job: Job, clock: &mut Clock) -> anyhow::Result<()> {
        // Re-read under admission. Stop may have won since the recovery tick.
        let s = &self.sessions[job as usize];
        if self.down || !(s.requested || s.resume) || s.grant.is_some() {
            return Ok(());
        }
        let Some(worker) = self.select(job) else {
            return Ok(());
        };
        ensure!(
            self.online(worker) && !self.nodes[worker as usize].draining,
            "S9/S10: dispatched to unavailable worker"
        );
        ensure!(
            job != Job::Pinned || worker == Worker::Laptop,
            "S6/S7: native work escaped its personal pin"
        );
        let s = &mut self.sessions[job as usize];
        s.epoch += 1;
        s.requested = false;
        s.resume = true;
        let player = Actor {
            job,
            worker,
            epoch: s.epoch,
        };
        let runtime = if job == Job::Pinned {
            Runtime::Native
        } else {
            Runtime::Container
        };
        let ttl = startup::reservation(runtime, Duration::from_secs(60));
        s.grant = Some(Grant {
            player,
            expires: Some(clock.now() + ttl.as_millis() as u64),
        });
        s.progress = startup::Progress::launch(s.epoch, ());
        clock.tick_after(ttl, startup::SWEEP, Action::Cluster(Sweep(job)));
        send(clock, 2, Deliver(player));
        Ok(())
    }

    fn reconnect(&self, clock: &mut Clock) {
        for &player in self.processes.keys() {
            if self.online(player.worker)
                && self.sessions[player.job as usize]
                    .grant
                    .is_none_or(|g| g.player != player || g.expires.is_some())
            {
                send(clock, 1, Acquire(player));
            }
        }
    }

    fn fault(&mut self, fault: Fault, clock: &mut Clock) {
        // Administrative requests need a live control plane. The caller retries
        // after a failed connection instead of changing durable state directly.
        if self.down
            && matches!(
                fault,
                Fault::Stop(_) | Fault::Drain(_) | Fault::Resume(_) | Fault::Revoke(_)
            )
        {
            send(clock, 100, Fault(fault));
            return;
        }
        match fault {
            Fault::Sleep(w) => {
                self.nodes[w as usize].asleep = true;
                for s in &mut self.sessions {
                    if !self.down && s.grant.is_some_and(|g| g.player.worker == w) {
                        s.detach(clock);
                    }
                }
            }
            Fault::Wake(w) => {
                self.nodes[w as usize].asleep = false;
                self.reconnect(clock);
            }
            Fault::CrashControl => {
                self.down = true;
                for s in &mut self.sessions {
                    s.progress = Default::default();
                }
            }
            Fault::Restart if self.down => {
                self.down = false;
                for s in &mut self.sessions {
                    s.detach(clock);
                }
                self.reconnect(clock);
            }
            Fault::Restart => {}
            Fault::Kill(job) => {
                let s = &mut self.sessions[job as usize];
                if let Some(g) = s.grant {
                    self.processes.remove(&g.player);
                    if !self.down {
                        s.detach(clock);
                    }
                }
            }
            Fault::LoseAck => self.lose_ack = true,
            Fault::Stop(job) => {
                // Completed Stop: clear recovery intent, then detach or cancel the reservation.
                let s = &mut self.sessions[job as usize];
                self.stopped[job as usize] = true;
                s.requested = false;
                s.resume = false;
                s.progress = Default::default();
                if let Some(g) = s.grant.take() {
                    self.processes.remove(&g.player);
                }
            }
            Fault::Drain(w) => self.nodes[w as usize].draining = true,
            Fault::Resume(w) => self.nodes[w as usize].draining = false,
            Fault::Revoke(w) => {
                self.nodes[w as usize].revoked = true;
                self.processes.retain(|p, _| p.worker != w);
                for s in &mut self.sessions {
                    if s.grant.is_some_and(|g| g.player.worker == w) {
                        s.grant = None;
                    }
                }
                if w == Worker::Laptop {
                    self.fault(Fault::Stop(Job::Pinned), clock);
                }
            }
            Fault::LoseDirectory => self.directory = Directory::Missing,
            Fault::RedirectDirectory => self.directory = Directory::Redirected,
            Fault::RestoreDirectory => self.directory = Directory::Present,
            Fault::Heal => {
                self.directory = Directory::Present;
                for node in &mut self.nodes {
                    node.asleep = false;
                    node.draining = false;
                }
                if self.down {
                    self.fault(Fault::Restart, clock);
                } else {
                    self.reconnect(clock);
                }
            }
        }
    }

    fn acquire(&mut self, player: Actor, clock: &mut Clock) -> anyhow::Result<()> {
        if self.down || !self.online(player.worker) || !self.processes.contains_key(&player) {
            return Ok(());
        }
        let s = &mut self.sessions[player.job as usize];
        let current = s
            .grant
            .map(|g| (g.player, g.expires.is_none_or(|e| e > clock.now())));
        match lease::acquire(current, player, true) {
            Decision::Resume => {
                ensure!(
                    s.epoch == player.epoch && s.grant.is_some_and(|g| g.player == player),
                    "S2: stale player acquired authority"
                );
                s.grant.as_mut().unwrap().expires = None;
                s.progress.record(s.epoch, Startup::Ready);
                clock.cancel(Action::Cluster(Write(player)));
                send(clock, 20, Write(player));
            }
            Decision::Lost => {
                self.fenced += 1;
                self.processes.remove(&player);
            }
            _ => anyhow::bail!("S2: reconnect bypassed reservation"),
        }
        Ok(())
    }

    fn writer(&self, actor: Actor) -> bool {
        !self.down
            && self.online(actor.worker)
            && self.processes.contains_key(&actor)
            && self.sessions[actor.job as usize]
                .grant
                .is_some_and(|g| g.player == actor && g.expires.is_none())
    }

    fn release(&mut self, actor: Actor) {
        self.processes.remove(&actor);
        let s = &mut self.sessions[actor.job as usize];
        s.grant = None;
        s.resume = false;
    }

    pub fn step(&mut self, op: Op, clock: &mut Clock) -> anyhow::Result<()> {
        match op {
            Fault(f) => self.fault(f, clock),
            Dispatch(job) => self.dispatch(job, clock)?,
            Deliver(p) => {
                let s = &mut self.sessions[p.job as usize];
                if !self.down
                    && s.grant.is_some_and(|g| g.player == p)
                    && !self.nodes[p.worker as usize].asleep
                {
                    if p.job == Job::Pinned && !self.directory.allowed() {
                        // No managed replacement for an unavailable external directory.
                        s.grant = None;
                        s.progress.record(s.epoch, Startup::LaunchFailed);
                        s.resume = false;
                        s.requested = true;
                    } else {
                        ensure!(
                            p.job != Job::Pinned || self.directory == Directory::Present,
                            "S8: launched outside the permitted directory"
                        );
                        self.processes.insert(p, Process::default());
                        send(clock, 2, SpawnAck(p));
                        send(clock, 2, Acquire(p));
                    }
                }
            }
            SpawnAck(p) => {
                if !self.down && self.online(p.worker) {
                    self.sessions[p.job as usize].progress.acknowledge(p.epoch);
                }
            }
            Acquire(p) => self.acquire(p, clock)?,
            Write(p) if self.writer(p) => {
                let process = self.processes.get_mut(&p).unwrap();
                let log = &mut self.sessions[p.job as usize].log;
                if log.open() && !process.unconfirmed {
                    // Like agent::close_unfinished, never re-run an ambiguous tool.
                    log.end(TurnEndReason::Aborted);
                    self.release(p);
                } else {
                    if process.unconfirmed {
                        self.duplicate_inserts += 1;
                    }
                    log.start(p)?;
                    process.unconfirmed = true;
                    send(clock, 2, Ack(p));
                }
            }
            Ack(p) if self.writer(p) => {
                if std::mem::take(&mut self.lose_ack) {
                    let delay = rows::retry_insert("DISCONNECTED")
                        .context("P4: no retry after lost acknowledgement")?;
                    clock.after(delay, Action::Cluster(Write(p)));
                } else {
                    self.sessions[p.job as usize]
                        .log
                        .end(TurnEndReason::Completed);
                    self.release(p);
                }
            }
            Write(_) | Ack(_) => {} // Stale or suspended process; no journal authority.
            Sweep(job) => {
                let s = &mut self.sessions[job as usize];
                if s.grant
                    .and_then(|g| g.expires)
                    .is_some_and(|t| t < clock.now())
                {
                    if self.down {
                        clock.after(startup::SWEEP, Action::Cluster(Sweep(job)));
                    } else {
                        s.grant = None;
                    }
                }
            }
            Reconcile => {
                if !self.down {
                    for job in JOBS {
                        let s = &mut self.sessions[job as usize];
                        if s.grant.is_none() && (s.resume || s.requested) {
                            if let Some(failure) = s.progress.expired(s.epoch) {
                                s.progress.record(s.epoch, failure);
                                s.resume = false;
                                s.requested = true; // explicit Retry by the simulated user
                            }
                            send(clock, 0, Dispatch(job));
                        }
                    }
                }
                clock.after(startup::RECONCILE, Action::Cluster(Reconcile));
            }
            Verify => {}
        }
        self.check(op == Verify)
    }

    fn check(&self, final_check: bool) -> anyhow::Result<()> {
        if final_check {
            // A reducer must not reproduce a progress violation by removing healing.
            ensure!(
                !self.down
                    && self.directory == Directory::Present
                    && self
                        .nodes
                        .iter()
                        .all(|n| n.revoked || (!n.asleep && !n.draining))
                    && self.nodes.iter().any(|n| !n.revoked),
                "invalid plan: environment never healed"
            );
        }
        for w in WORKERS {
            ensure!(self.busy(w) <= 1, "S5: capacity exceeded on {w:?}");
            ensure!(
                !self.nodes[w as usize].revoked || self.busy(w) == 0,
                "S9: lease on revoked worker"
            );
        }
        for job in JOBS {
            let s = &self.sessions[job as usize];
            s.log.check()?;
            if let Some(g) = s.grant {
                ensure!(
                    g.player.job == job && g.player.epoch == s.epoch,
                    "S2: stale grant"
                );
                if g.expires.is_none() && !self.down {
                    ensure!(
                        self.writer(g.player),
                        "S1: attached lease without its player"
                    );
                }
            }
            if self.stopped[job as usize] {
                ensure!(
                    !s.resume && !s.requested && s.grant.is_none(),
                    "P2: {job:?} resurrected after Stop"
                );
            } else if final_check {
                ensure!(
                    s.log.ended().is_some() && s.grant.is_none() && !s.resume,
                    "P4: {job:?} did not settle after healing"
                );
            }
        }
        if final_check {
            ensure!(self.processes.is_empty(), "P4: abandoned player");
        }
        Ok(())
    }
}
