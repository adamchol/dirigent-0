//! Model the insert_once contract, not the database implementation. The player
//! keeps the insert identity only until ACK; a new player folds committed rows.
use super::Actor;
use anyhow::{ensure, Context};
use dirigent_protocol::{fold::Fold, Event, TurnEndReason};

pub(super) struct Journal(Vec<(String, Event)>);

impl Default for Journal {
    fn default() -> Self {
        // A single user input, acknowledged before any scheduling or faults.
        Self(vec![(
            "input".into(),
            Event::UserMessage {
                text: "hello".into(),
                via: None,
                attachments: vec![],
            },
        )])
    }
}

impl Journal {
    fn fold(&self) -> Fold {
        let mut fold = Fold::default();
        for (id, event) in &self.0 {
            fold.apply(id, event);
        }
        fold
    }

    pub fn open(&self) -> bool {
        self.fold().open().is_some()
    }

    pub fn ended(&self) -> Option<TurnEndReason> {
        self.0.iter().find_map(|(_, e)| match e {
            Event::TurnEnded { reason, .. } => Some(*reason),
            _ => None,
        })
    }

    pub fn start(&mut self, player: Actor) -> anyhow::Result<()> {
        let key = format!("turn-{}", player.epoch);
        if !self.0.iter().any(|(id, _)| id == &key) {
            let fold = self.fold();
            let (input, _) = fold.queued().first().context("missing queued input")?;
            self.0.push((
                key,
                Event::TurnStarted {
                    input: input.clone(),
                },
            ));
        }
        Ok(())
    }

    pub fn end(&mut self, reason: TurnEndReason) {
        self.0.push((
            "end".into(),
            Event::TurnEnded {
                reason,
                interrupt: None,
            },
        ));
    }

    pub fn check(&self) -> anyhow::Result<()> {
        let (mut inputs, mut starts, mut ends) = (0, 0, 0);
        for (id, event) in &self.0 {
            match event {
                Event::UserMessage { .. } if id == "input" => inputs += 1,
                Event::TurnStarted { input } if input == "input" => starts += 1,
                Event::TurnEnded { .. } => ends += 1,
                _ => anyhow::bail!("S3: wrong input or unexpected row"),
            }
        }
        ensure!(
            inputs == 1 && self.fold().queued().len() + starts == 1,
            "S3: input lost or taken twice"
        );
        ensure!(
            starts <= 1 && ends <= starts,
            "S4: duplicate turn or acknowledgement"
        );
        Ok(())
    }
}
