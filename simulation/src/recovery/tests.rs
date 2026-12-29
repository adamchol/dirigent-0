use super::*;
use crate::Scenario;

fn run(case: Scenario, seed: u64) -> Cluster {
    with_faults(&plan(case, seed), seed)
}

fn with_faults(faults: &[(u64, Fault)], seed: u64) -> Cluster {
    let mut clock = Scheduler::new(seed);
    let mut cluster = Cluster::new(&mut clock, faults).unwrap();
    for _ in 0..512 {
        let Action::Cluster(op) = clock.next(None).unwrap() else {
            panic!()
        };
        cluster.step(op, &mut clock).unwrap_or_else(|e| {
            panic!(
                "{faults:?} seed {seed} at {} ms: {op:?}: {e:#}",
                clock.now()
            )
        });
        if op == Verify {
            return cluster;
        }
    }
    panic!("step budget exceeded")
}

#[test]
fn wake_during_grace_resumes_the_original_lease() {
    let c = with_faults(
        &[
            (10, Fault::Sleep(Worker::Laptop)),
            (9000, Fault::Wake(Worker::Laptop)),
        ],
        0,
    );
    assert_eq!(c.fenced, 0);
    assert_eq!(c.sessions[0].epoch, 1);
    assert_eq!(c.sessions[0].log.ended(), Some(TurnEndReason::Completed));
}

#[test]
fn stale_laptop_meets_a_new_holder() {
    let c = run(Scenario::WorkerSleep, 0);
    assert_eq!(c.fenced, 1);
    assert_eq!(c.sessions[0].epoch, 2);
    assert_eq!(c.sessions[0].log.ended(), Some(TurnEndReason::Completed));
}

#[test]
fn dispatch_boundaries_survive_control_restart() {
    for (seed, epoch) in [(0, 1), (1, 2), (2, 1), (3, 1)] {
        let c = run(Scenario::ControlCrash, seed);
        assert_eq!(c.sessions[0].epoch, epoch);
        assert_eq!(c.sessions[0].log.ended(), Some(TurnEndReason::Completed));
    }
}

#[test]
fn lost_ack_retries_but_crashed_writer_leaves_an_unfinished_turn() {
    let c = run(Scenario::LostAck, 0);
    assert_eq!(c.duplicate_inserts, 1);
    assert_eq!(c.sessions[0].log.ended(), Some(TurnEndReason::Completed));
    let c = run(Scenario::PlayerCrash, 0);
    assert_eq!(c.sessions[0].epoch, 2);
    assert_eq!(c.sessions[0].log.ended(), Some(TurnEndReason::Aborted));
}

#[test]
fn cancellation_drain_revoke_and_missing_workspace() {
    for seed in 0..16 {
        let c = run(Scenario::StopRace, seed);
        assert_eq!(c.sessions[0].log.ended(), None);
        assert!(c.stopped[0]);
        run(Scenario::Drain, seed);
    }
    let c = run(Scenario::Revoke, 0);
    assert!(c.stopped[1]);
    assert_eq!(c.sessions[0].epoch, 2);
    let c = run(Scenario::Placement, 0);
    assert_eq!(c.sessions[1].epoch, 3);
}

#[test]
fn stop_while_control_is_restarting_cancels_the_orphan() {
    let c = with_faults(
        &[
            (3, Fault::CrashControl),
            (10, Fault::Stop(Job::Main)),
            (40, Fault::Restart),
        ],
        0,
    );
    assert!(c.stopped[0]);
    assert_eq!(c.sessions[0].epoch, 1);
    assert_eq!(c.sessions[0].log.ended(), None);
}

#[test]
fn generated_schedules_settle_after_healing() {
    for seed in 0..128 {
        run(Scenario::Generated, seed);
    }
}
