//! Full traces check the exact execution. Regression cases retain only inputs
//! and tie breaks, so the same case can pass after the underlying bug is fixed.
use std::{fmt, fs, path::Path};

use anyhow::{ensure, Context};
use serde::{Deserialize, Serialize};

use crate::{recovery::Plan, Action, Scenario, Trace, VERSION};

/// Distinguish model violations from a malformed or diverging replay.
#[derive(Debug)]
pub struct FailedStep(pub String);

impl fmt::Display for FailedStep {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Case {
    case_version: u32,
    scenario: Scenario,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    faults: Plan,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    choices: Vec<(u64, Action)>,
}

impl Case {
    fn run(&self) -> anyhow::Result<()> {
        ensure!(
            self.case_version == 1,
            "unsupported case version {}",
            self.case_version
        );
        ensure!(self.choices.len() <= 512, "too many tie breaks");
        let mut choices = self.choices.clone();
        let mut trace = Trace {
            version: VERSION,
            seed: 0,
            scenario: self.scenario,
            faults: self.faults.clone(),
            steps: vec![],
        };
        trace.drive(None, Some(&mut choices))?;
        ensure!(choices.is_empty(), "unused tie breaks: {choices:?}");
        Ok(())
    }

    fn trim<T>(
        &mut self,
        items: fn(&mut Self) -> &mut Vec<T>,
        reproduces: &impl Fn(&Self) -> bool,
    ) {
        let mut width = items(self).len();
        while width > 0 {
            let mut i = 0;
            while i < items(self).len() {
                let mut trial = self.clone();
                let list = items(&mut trial);
                list.drain(i..(i + width).min(list.len()));
                if reproduces(&trial) {
                    *self = trial;
                } else {
                    i += width;
                }
            }
            width /= 2;
        }
    }

    /// First discard chunks, then individual items. Removing a tie break can
    /// make a fault removable (or vice versa), so iterate to a fixed point.
    fn reduce(&mut self, reproduces: impl Fn(&Self) -> bool) {
        loop {
            let before = self.choices.len() + self.faults.len();
            self.trim(|case| &mut case.choices, &reproduces);
            self.trim(|case| &mut case.faults, &reproduces);
            if self.choices.len() + self.faults.len() == before {
                break;
            }
        }
    }
}

fn strict(trace: &Trace) -> anyhow::Result<()> {
    ensure!(
        trace.version == VERSION,
        "unsupported trace version {}",
        trace.version
    );
    let mut actual = Trace::new(trace.scenario, trace.seed);
    actual.faults.clone_from(&trace.faults);
    actual.run(Some(&trace.steps))
}

fn violation(result: anyhow::Result<()>) -> Option<String> {
    let error = result.err()?;
    error.downcast_ref::<FailedStep>()?;
    Some(error.root_cause().to_string())
}

pub fn shrink(trace: &Trace) -> anyhow::Result<Case> {
    let reason = violation(strict(trace))
        .context("trace must replay exactly and still fail a model check")?;
    let mut case = Case {
        case_version: 1,
        scenario: trace.scenario,
        faults: trace.faults.clone(),
        choices: trace.steps.iter().map(|s| (s.at_ms, s.action)).collect(),
    };
    let reproduces = |c: &Case| violation(c.run()).as_ref() == Some(&reason);
    ensure!(
        reproduces(&case),
        "could not reproduce the original failure without the seed"
    );
    case.reduce(reproduces);
    eprintln!(
        "{reason}: {} faults, {} steps -> {} faults, {} tie breaks",
        trace.faults.len(),
        trace.steps.len(),
        case.faults.len(),
        case.choices.len()
    );
    Ok(case)
}

pub fn replay(path: &Path) -> anyhow::Result<()> {
    let value: serde_json::Value = serde_json::from_slice(&fs::read(path)?)?;
    if value.get("case_version").is_some() {
        serde_json::from_value::<Case>(value)?.run()
    } else {
        strict(&serde_json::from_value(value)?)
    }
}

pub fn corpus() -> anyhow::Result<usize> {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("regressions");
    let mut paths = Vec::new();
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.extension().is_some_and(|ext| ext == "json") {
            paths.push(path);
        }
    }
    ensure!(!paths.is_empty(), "no regression cases found");
    paths.sort();
    for path in &paths {
        replay(path).with_context(|| format!("regression {}", path.display()))?;
    }
    Ok(paths.len())
}

#[cfg(test)]
mod tests;
