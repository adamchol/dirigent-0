//! Offline simulations. A trace records the scheduling choices, not just the RNG seed.
mod recovery;
mod regression;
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
    about = "Simulate worker startup and recovery without running services. Defaults to all scenarios, seed 0."
)]
struct Args {
    /// Limit the run to one scenario.
    #[arg(long, value_enum)]
    scenario: Option<Scenario>,
    /// Choose the fault plan and the ordering of simultaneous events.
    #[arg(long)]
    seed: Option<u64>,
    /// Explore consecutive seeds (defaults to the generated fault scenario).
    #[arg(long, value_parser = clap::value_parser!(u64).range(1..), conflicts_with_all = ["replay", "trace"])]
    runs: Option<u64>,
    /// Write one run's JSON trace, including on invariant failure.
    #[arg(long, requires = "scenario")]
    trace: Option<PathBuf>,
    /// Replay a strict trace or a seed-independent regression case.
    #[arg(long, conflicts_with_all = ["scenario", "seed", "trace"])]
    replay: Option<PathBuf>,
    /// Minimize a failing trace and print the reproducing case as JSON.
    #[arg(long, conflicts_with_all = ["scenario", "seed", "trace", "replay", "runs"])]
    shrink: Option<PathBuf>,
}

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Step {
    at_ms: u64,
    action: Action,
    epoch: i64,
    startup: Option<Startup>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cluster: Option<recovery::Snapshot>,
}

const VERSION: u32 = 1;

#[derive(Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Trace {
    version: u32,
    scenario: Scenario,
    seed: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    faults: recovery::Plan,
    steps: Vec<Step>,
}

enum World {
    Startup(Session),
    Recovery(recovery::Cluster),
}

impl Trace {
    fn new(scenario: Scenario, seed: u64) -> Self {
        Self {
            version: VERSION,
            scenario,
            seed,
            faults: recovery::plan(scenario, seed),
            steps: Vec::new(),
        }
    }

    fn run(&mut self, replay: Option<&[Step]>) -> anyhow::Result<()> {
        self.drive(replay, None)
    }

    fn drive(
        &mut self,
        replay: Option<&[Step]>,
        mut choices: Option<&mut Vec<(u64, Action)>>,
    ) -> anyhow::Result<()> {
        let mut clock = Scheduler::new(self.seed);
        let mut world = match self.scenario {
            Scenario::Healthy | Scenario::Lease | Scenario::Events => {
                ensure!(self.faults.is_empty(), "unexpected startup fault plan");
                World::Startup(Session::new(self.scenario, &mut clock))
            }
            _ => World::Recovery(recovery::Cluster::new(&mut clock, &self.faults)?),
        };
        for i in 0..512 {
            let expected = replay
                .map(|steps| steps.get(i).context("trace ended before completion"))
                .transpose()?;
            let action = match &mut choices {
                Some(ties) => clock.planned(ties),
                None => clock.next(expected.map(|s| (s.at_ms, &s.action))),
            }
            .with_context(|| format!("scheduling step {}", i + 1))?;
            let (result, (epoch, startup), complete) = match &mut world {
                World::Startup(s) => {
                    let result = s
                        .step(action, &mut clock)
                        .and_then(|_| s.check(self.scenario));
                    (result, (s.epoch(), s.visible()), s.complete())
                }
                World::Recovery(c) => {
                    let Action::Cluster(op) = action else {
                        anyhow::bail!("expected a cluster operation")
                    };
                    let result = c.step(op, &mut clock);
                    (result, c.snapshot(), op == recovery::Op::Verify)
                }
            };
            self.steps.push(Step {
                at_ms: clock.now(),
                action,
                epoch,
                startup,
                cluster: match &world {
                    World::Startup(_) => None,
                    World::Recovery(c) => Some(c.observe()),
                },
            });
            if let Some(expected) = expected {
                ensure!(
                    self.steps[i] == *expected,
                    "state diverged at step {}: expected {expected:?}, got {:?}",
                    i + 1,
                    self.steps[i]
                );
            }
            if complete || result.is_err() {
                ensure!(
                    replay.is_none_or(|steps| steps.len() == i + 1),
                    "extra steps after completion"
                );
                return result.with_context(|| {
                    regression::FailedStep(format!(
                        "step {} at {} ms, epoch {epoch}: {action:?}",
                        i + 1,
                        clock.now()
                    ))
                });
            }
        }
        anyhow::bail!("progress: exceeded step budget")
    }
}

fn main() -> anyhow::Result<()> {
    let args = Args::parse();
    if let Some(path) = args.shrink {
        let trace: Trace = serde_json::from_slice(&fs::read(path)?)?;
        println!(
            "{}",
            serde_json::to_string_pretty(&regression::shrink(&trace)?)?
        );
        return Ok(());
    }
    if let Some(path) = args.replay {
        regression::replay(&path)?;
        eprintln!("ok  replay {}", path.display());
        return Ok(());
    }
    let scenario = args.scenario.or(args.runs.map(|_| Scenario::Generated));
    if scenario.is_none() {
        eprintln!("ok  {} regression cases", regression::corpus()?);
    }
    let seed = args.seed.unwrap_or_default();
    for &case in scenario
        .as_ref()
        .map_or_else(Scenario::value_variants, std::slice::from_ref)
    {
        let name = case.to_possible_value().unwrap();
        let name = name.get_name();
        let runs = args.runs.unwrap_or(1);
        for offset in 0..runs {
            let seed = seed.wrapping_add(offset);
            let mut trace = Trace::new(case, seed);
            let result = trace.run(None);
            if let Some(path) = &args.trace {
                fs::write(path, serde_json::to_string_pretty(&trace)?)?;
            }
            if result.is_err() && args.trace.is_none() {
                // stdout remains a replayable artifact; diagnostics go to stderr.
                println!("{}", serde_json::to_string_pretty(&trace)?);
            }
            result.with_context(|| format!("{name} seed {seed}"))?;
            if runs == 1 {
                eprintln!(
                    "ok  {name}  seed {seed}  {} steps  {} ms virtual",
                    trace.steps.len(),
                    trace.steps.last().unwrap().at_ms
                );
            }
        }
        if runs > 1 {
            eprintln!("ok  {name}  {runs} runs from seed {seed}");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
