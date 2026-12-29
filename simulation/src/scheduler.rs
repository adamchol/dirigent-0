//! Virtual milliseconds. Only events due at the earliest timestamp are eligible.
use std::collections::BTreeMap;
use std::time::Duration;

use anyhow::{ensure, Context};

pub struct Scheduler<A> {
    rng: fastrand::Rng,
    now: u64,
    queue: BTreeMap<u64, Vec<A>>,
}

impl<A: PartialEq> Scheduler<A> {
    pub fn new(seed: u64) -> Self {
        Self {
            rng: fastrand::Rng::with_seed(seed),
            now: 0,
            queue: BTreeMap::new(),
        }
    }

    pub fn now(&self) -> u64 {
        self.now
    }

    pub fn after(&mut self, delay: Duration, action: A) {
        let at = self.now + delay.as_millis() as u64;
        self.queue.entry(at).or_default().push(action);
    }

    /// Skip idle periodic ticks. The database sweeps rows with expires_at < now().
    pub fn tick_after(&mut self, delay: Duration, period: Duration, action: A) {
        let period = period.as_millis() as u64;
        let after = self.now + delay.as_millis() as u64;
        let at = (after / period + 1) * period;
        self.queue.entry(at).or_default().push(action);
    }

    pub fn cancel(&mut self, action: A) {
        self.queue.retain(|_, actions| {
            actions.retain(|a| a != &action);
            !actions.is_empty()
        });
    }

    /// A compact regression only specifies essential tie breaks. Other events
    /// run in queue order. Never inject an action from a (possibly edited) file.
    pub fn planned(&mut self, choices: &mut Vec<(u64, A)>) -> anyhow::Result<A>
    where
        A: Copy,
    {
        let (&time, enabled) = self
            .queue
            .first_key_value()
            .context("no events left before completion")?;
        let index = if enabled.len() > 1 {
            choices
                .iter()
                .position(|(t, a)| *t == time && enabled.contains(a))
        } else {
            None
        };
        let action = index.map_or(enabled[0], |i| choices.remove(i).1);
        self.next(Some((time, &action)))
    }

    /// Replay selects from enabled actions, never injecting events from the trace.
    pub fn next(&mut self, choice: Option<(u64, &A)>) -> anyhow::Result<A> {
        let mut first = self
            .queue
            .first_entry()
            .context("no events left before completion")?;
        self.now = *first.key();
        let actions = first.get_mut();
        let index = match choice {
            Some((time, action)) => {
                ensure!(
                    time == self.now,
                    "expected virtual time {} ms, got {time} ms",
                    self.now
                );
                actions
                    .iter()
                    .position(|a| a == action)
                    .context("action not enabled")?
            }
            None => self.rng.usize(..actions.len()),
        };
        let action = actions.swap_remove(index);
        if actions.is_empty() {
            first.remove();
        }
        Ok(action)
    }
}
