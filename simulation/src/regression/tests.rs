use super::*;
use crate::recovery::{Fault, Op, Worker};

#[test]
fn checked_in_cases_pass() {
    assert!(corpus().unwrap() >= 3);
}

#[test]
fn reduction_keeps_only_essential_faults_and_ordering() {
    let sleep = (10, Fault::Sleep(Worker::Laptop));
    let wake = (15_010, Fault::Wake(Worker::Laptop));
    let tie = (15_000, Action::Cluster(Op::Reconcile));
    let mut case = Case {
        case_version: 1,
        scenario: Scenario::Generated,
        faults: vec![
            (0, Fault::LoseAck),
            sleep,
            (100, Fault::LoseDirectory),
            wake,
            (32_000, Fault::Heal),
        ],
        choices: vec![(0, Action::Start), tie, (7, Action::Input)],
    };
    case.reduce(|c| {
        c.faults.contains(&sleep) && c.faults.contains(&wake) && c.choices.contains(&tie)
    });
    assert_eq!(case.faults, [sleep, wake]);
    assert_eq!(case.choices, [tie]);
}

#[test]
fn seedless_schedule_preserves_recorded_order_even_with_simultaneous_faults() {
    for seed in 0..64 {
        let mut original = Trace::new(Scenario::Generated, seed);
        original.run(None).unwrap();
        let mut ties = original.steps.iter().map(|s| (s.at_ms, s.action)).collect();
        let mut replay = Trace::new(Scenario::Generated, seed + 100);
        replay.faults = original.faults;
        replay.drive(None, Some(&mut ties)).unwrap();
        assert_eq!(original.steps, replay.steps);
    }
}

#[test]
fn a_passing_or_divergent_trace_is_not_a_counterexample() {
    let mut trace = Trace::new(Scenario::LostAck, 3);
    trace.run(None).unwrap();
    assert!(shrink(&trace).is_err());
    trace.steps[0].at_ms += 1;
    assert!(shrink(&trace).is_err());
}

#[test]
fn planned_order_is_seedless_and_cannot_inject_an_event() {
    let mut case = Case {
        case_version: 1,
        scenario: Scenario::Lease,
        faults: vec![],
        choices: vec![],
    };
    case.run().unwrap();
    case.choices.push((0, Action::TurnEnded));
    assert!(case
        .run()
        .unwrap_err()
        .to_string()
        .contains("unused tie breaks"));
}
