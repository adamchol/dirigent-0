//! Exogenous actions only. The scheduler must derive all internal events itself.
use super::{Job, Worker};
use crate::Scenario;
use serde::{Deserialize, Serialize};

#[derive(Debug, Copy, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Fault {
    Sleep(Worker),
    Wake(Worker),
    CrashControl,
    Restart,
    Kill(Job),
    LoseAck,
    Stop(Job),
    Drain(Worker),
    Resume(Worker),
    Revoke(Worker),
    LoseDirectory,
    RedirectDirectory,
    RestoreDirectory,
    Heal,
}

pub type Plan = Vec<(u64, Fault)>;

pub fn plan(case: Scenario, seed: u64) -> Plan {
    use Fault::*;
    use Job::{Main, Pinned};
    use Worker::{Laptop, Server};
    match case {
        Scenario::WorkerSleep => vec![(10, Sleep(Laptop)), (15_010, Wake(Laptop))],
        // Reserve at 2ms, delivery at 4ms, spawn ACK and Acquire at 6ms.
        Scenario::ControlCrash => vec![(1 + 2 * (seed % 4), CrashControl), (50, Restart)],
        // First append at 26ms; ACK at 28ms.
        Scenario::PlayerCrash => vec![(27, Kill(Main))],
        Scenario::LostAck => vec![(20, LoseAck)],
        Scenario::StopRace => vec![
            (10, Sleep(Laptop)),
            (15_000, Stop(Main)),
            (16_000, Wake(Laptop)),
        ],
        Scenario::Drain => vec![(2, Drain(Laptop)), (120, Resume(Laptop))],
        Scenario::Revoke => vec![(10, Revoke(Laptop))],
        Scenario::Placement => vec![
            (0, LoseDirectory),
            (300, RedirectDirectory),
            (6000, RestoreDirectory),
        ],
        Scenario::Generated => {
            let mut rng = fastrand::Rng::with_seed(seed);
            let mut actions = vec![];
            for _ in 0..rng.usize(4..=12) {
                let worker = if rng.bool() { Laptop } else { Server };
                let job = if rng.bool() { Main } else { Pinned };
                // Bias towards dispatch, commit/ACK and recovery boundaries, not just idle time.
                let t = match rng.u8(0..5) {
                    0 => rng.u64(14_990..=15_010),
                    1 => rng.u64(95..=140),
                    _ => rng.u64(0..=30),
                };
                let fault = match rng.u8(0..13) {
                    0 | 1 => {
                        actions.push((t + if rng.bool() { 16_000 } else { 100 }, Wake(worker)));
                        Sleep(worker)
                    }
                    2 | 3 => {
                        actions.push((t + rng.u64(10..100), Restart));
                        CrashControl
                    }
                    4 | 5 => Kill(job),
                    6 | 7 => LoseAck,
                    8 => Stop(job),
                    9 => Revoke(worker),
                    10 => Drain(worker),
                    11 => RedirectDirectory,
                    _ => LoseDirectory,
                };
                actions.push((t, fault));
            }
            // Preserve a compatible machine for the unpinned session.
            if let Some((_, Revoke(first))) = actions
                .iter()
                .copied()
                .find(|(_, f)| matches!(f, Revoke(_)))
            {
                actions.retain(|(_, f)| !matches!(f,Revoke(w) if *w != first));
            }
            actions.push((32_000, Heal));
            actions.sort_by_key(|(t, _)| *t);
            actions
        }
        _ => vec![],
    }
}
