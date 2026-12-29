use super::*;
use startup::Action::*;

fn run(case: Scenario, seed: u64) -> Trace {
    let mut trace = Trace::new(case, seed);
    trace.run(None).unwrap();
    trace
}

#[test]
fn same_seed_same_trace_and_replay_uses_actions_not_rng() {
    for &case in Scenario::value_variants() {
        let first = serde_json::to_vec(&run(case, 42)).unwrap();
        assert_eq!(first, serde_json::to_vec(&run(case, 42)).unwrap());
        let trace: Trace = serde_json::from_slice(&first).unwrap();
        let mut replay = Trace::new(case, 999);
        replay.faults.clone_from(&trace.faults);
        replay.run(Some(&trace.steps)).unwrap();
        assert_eq!(replay.steps, trace.steps);
    }
}

#[test]
fn both_spawn_ack_orderings_reach_ready() {
    let mut ack_first = false;
    let mut acquired_first = false;
    for seed in 0..32 {
        let trace = run(Scenario::Healthy, seed);
        let first = trace
            .steps
            .iter()
            .find(|step| matches!(step.action, Acknowledge | Acquire))
            .unwrap();
        ack_first |= first.action == Acknowledge;
        acquired_first |= first.action == Acquire;
        assert_eq!(trace.steps.last().unwrap().startup, Some(Startup::Ready));
        assert!(trace.steps.iter().all(|s| s.epoch == 1 && s.at_ms < 30_000));
    }
    assert!(ack_first && acquired_first);
}

#[test]
fn isolated_stalls_fail_visibly_then_retry_the_original_input() {
    for (scenario, waiting, failure, start, timeout) in [
        (
            Scenario::Lease,
            Startup::Acquiring,
            Startup::LeaseFailed,
            Spawn,
            AcquireTimeout,
        ),
        (
            Scenario::Events,
            Startup::Events,
            Startup::EventsFailed,
            Acquire,
            OpenTimeout,
        ),
    ] {
        let trace = run(scenario, 7);
        let first = || trace.steps.iter().filter(|s| s.epoch == 1);
        assert_eq!(
            first().any(|s| s.action == Acquire),
            scenario == Scenario::Events
        );
        assert!(!first().any(|s| matches!(s.action, Attach | TurnStarted)));
        let deadline = first().find(|s| s.action == timeout).unwrap();
        let begin = first().find(|s| s.action == start).unwrap();
        assert_eq!(deadline.at_ms - begin.at_ms, 30_000);
        assert_eq!(deadline.startup, Some(waiting));
        assert!(first().any(|s| s.startup == Some(failure) && s.at_ms < 42_000));
        let count = |action| trace.steps.iter().filter(|s| s.action == action).count();
        assert_eq!(
            (count(Input), count(TurnStarted), count(TurnEnded)),
            (1, 1, 1)
        );
        assert_eq!(trace.steps.last().unwrap().epoch, 2);
    }
}

#[test]
fn journal_deadline_still_applies_after_the_first_write() {
    let mut clock = Scheduler::new(1);
    let mut session = Session::new(Scenario::Healthy, &mut clock);
    // Let attach commit, then lose the first history response only.
    while !session.complete() {
        let action = clock.next(None).unwrap();
        session.step(action, &mut clock).unwrap();
        if action == Attach && session.epoch() == 1 {
            clock.cancel(History);
        }
        session.check(Scenario::Events).unwrap();
    }
    assert_eq!(session.epoch(), 2);
}

#[test]
fn watchdog_catches_the_old_unbounded_event_open() {
    let mut clock = Scheduler::new(1);
    let mut session = Session::new(Scenario::Events, &mut clock);
    loop {
        let action = clock.next(None).unwrap();
        let result = session.step(action, &mut clock);
        if action == Watchdog {
            assert!(result.unwrap_err().to_string().contains("P1"));
            assert_eq!(clock.now(), 42_000);
            break;
        }
        result.unwrap();
        session.check(Scenario::Events).unwrap();
        // Recreate the regression: an unsent insert has no outer deadline.
        clock.cancel(OpenTimeout);
    }
}

#[test]
fn replay_rejects_disabled_actions_wrong_times_and_incomplete_traces() {
    let mut steps = run(Scenario::Healthy, 1).steps;
    let reject =
        |steps: &[Step]| assert!(Trace::new(Scenario::Healthy, 1).run(Some(steps)).is_err());
    reject(&steps[..steps.len() - 1]);
    steps[0].at_ms += 1;
    reject(&steps);
    steps[0].at_ms -= 1;
    steps[0].action = TurnEnded;
    reject(&steps);
    steps[0].action = Start;
    steps[0].startup = Some(Startup::Ready);
    reject(&steps);
    steps[0].startup = Some(Startup::Launching);
    steps.push(Step {
        at_ms: 99,
        epoch: 1,
        action: Start,
        startup: None,
        cluster: None,
    });
    reject(&steps);
}
