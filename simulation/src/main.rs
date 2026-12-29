//! Offline simulations. A trace records the scheduling choices, not just the RNG seed.
mod scheduler;
mod startup;

use std::fs;
use std::path::PathBuf;

use anyhow::{ensure, Context};
use clap::{Parser, ValueEnum};
use dirigent_protocol::control::pb::Startup;
use scheduler::Scheduler;
use serde::{Deserialize, Serialize};
use startup::{Action, Scenario, Session};

#[derive(Parser)]
#[command(
    about = "Simulate worker startup without running services. Defaults to all scenarios, seed 0."
)]
struct Args {
    /// Limit the run to one scenario.
    #[arg(long, value_enum)]
    scenario: Option<Scenario>,
    /// Choose an ordering for simultaneous events.
    #[arg(long)]
    seed: Option<u64>,
    /// Write one run's JSON trace, including on invariant failure.
    #[arg(long, requires = "scenario")]
    trace: Option<PathBuf>,
    /// Follow the recorded choices, checking each transition against the trace.
    #[arg(long, conflicts_with_all = ["scenario", "seed", "trace"])]
    replay: Option<PathBuf>,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Step {
    at_ms: u64,
    action: Action,
    epoch: i64,
    startup: Option<Startup>,
}

const VERSION: u32 = 1;

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Trace {
    version: u32,
    scenario: Scenario,
    seed: u64,
    steps: Vec<Step>,
}

impl Trace {
    fn new(scenario: Scenario, seed: u64) -> Self {
        Self {
            version: VERSION,
            scenario,
            seed,
            steps: Vec::new(),
        }
    }

    fn run(&mut self, replay: Option<&[Step]>) -> anyhow::Result<()> {
        let mut clock = Scheduler::new(self.seed);
        let mut session = Session::new(self.scenario, &mut clock);
        for i in 0..128 {
            let expected = replay
                .map(|steps| steps.get(i).context("trace ended before completion"))
                .transpose()?;
            let action = clock
                .next(expected.map(|s| (s.at_ms, &s.action)))
                .with_context(|| format!("scheduling step {}", i + 1))?;
            let result = session.step(action, &mut clock);
            let step = Step {
                at_ms: clock.now(),
                action,
                epoch: session.epoch(),
                startup: session.visible(),
            };
            self.steps.push(step);
            result
                .and_then(|_| session.check(self.scenario))
                .with_context(|| {
                    format!(
                        "step {} at {} ms, epoch {}: {action:?}",
                        i + 1,
                        clock.now(),
                        session.epoch()
                    )
                })?;
            if let Some(expected) = expected {
                ensure!(
                    self.steps[i] == *expected,
                    "state diverged at step {}: expected {expected:?}, got {:?}",
                    i + 1,
                    self.steps[i]
                );
            }
            if session.complete() {
                ensure!(
                    replay.is_none_or(|steps| steps.len() == i + 1),
                    "extra steps after completion"
                );
                return Ok(());
            }
        }
        anyhow::bail!("progress: exceeded step budget")
    }
}

fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    let replay: Option<Trace> = args
        .replay
        .map(|path| -> anyhow::Result<_> {
            let trace: Trace = serde_json::from_slice(&fs::read(&path)?)?;
            ensure!(
                trace.version == VERSION,
                "unsupported trace version {}",
                trace.version
            );
            Ok(trace)
        })
        .transpose()?;
    let scenario = replay.as_ref().map(|t| t.scenario).or(args.scenario);
    let seed = replay
        .as_ref()
        .map(|t| t.seed)
        .or(args.seed)
        .unwrap_or_default();
    for &case in scenario
        .as_ref()
        .map_or_else(Scenario::value_variants, std::slice::from_ref)
    {
        let mut trace = Trace::new(case, seed);
        let result = trace.run(replay.as_ref().map(|t| t.steps.as_slice()));
        if let Some(path) = &args.trace {
            fs::write(path, serde_json::to_string_pretty(&trace)?)?;
        }
        let name = case.to_possible_value().unwrap();
        let name = name.get_name();
        if result.is_err() && args.trace.is_none() && replay.is_none() {
            // stdout remains a replayable artifact; diagnostics go to stderr.
            println!("{}", serde_json::to_string_pretty(&trace)?);
        }
        result.with_context(|| format!("{name} seed {seed}"))?;
        eprintln!(
            "ok  {name}  seed {seed}  {} steps  {} ms virtual",
            trace.steps.len(),
            trace.steps.last().unwrap().at_ms
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests;
