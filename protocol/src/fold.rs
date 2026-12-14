//! How a log reads: folding its events in order gives what was *handled*, in the order it was
//! handled. An input (a user's message, a dirigent's session update, or an answer to its request
//! for a secret) counts where the player took it (`TurnStarted` or `Steered`), as a
//! [`Event::UserMessage`] of its text; until then it is queued. An interrupt counts only for the
//! turn it names while that turn is running; the player records the result as `TurnEnded`.

use crate::Event;

/// The running turn, as the log tells it.
#[derive(Debug, Clone, PartialEq)]
pub struct OpenTurn {
    /// Its `TurnStarted`'s id.
    pub id: String,
    /// The first user interrupt for it, if any came.
    pub interrupt: Option<String>,
}

#[derive(Debug, Default)]
pub struct Fold {
    queued: Vec<(String, Event)>,
    open: Option<OpenTurn>,
    explicit: std::collections::HashSet<String>,
    changes: Vec<(String, String, crate::QueueAction)>,
}

impl Fold {
    /// The next event of the log, with its row's `id`. Returns the handled event it amounts to:
    /// a taken message as `UserMessage`, the player's other events as they are; `None` for
    /// what isn't handled (yet).
    pub fn apply(&mut self, id: &str, ev: &Event) -> Option<Event> {
        match ev {
            Event::UserMessage { .. }
            | Event::SessionUpdate { .. }
            | Event::QuestionAnswered { .. }
            | Event::SecretAnswered { .. } => {
                let text = ev.as_message();
                self.queued.push((id.to_string(), text));
                None
            }
            Event::QueuedMessage { .. } => {
                self.explicit.insert(id.into());
                self.queued.push((id.into(), ev.as_message()));
                None
            }
            Event::QueueChange { input, action } => {
                if self.explicit.contains(input) {
                    self.changes
                        .push((id.into(), input.clone(), action.clone()));
                }
                None
            }
            Event::QueueApplied { change } => {
                let pos = self.changes.iter().position(|(id, _, _)| id == change)?;
                let (_, input, action) = self.changes.remove(pos);
                match action {
                    crate::QueueAction::Edit { text } => {
                        if let Some((_, Event::UserMessage { text: old, .. })) =
                            self.queued.iter_mut().find(|(k, _)| k == &input)
                        {
                            *old = text;
                        }
                    }
                    crate::QueueAction::Cancel => {
                        self.take(&input);
                    }
                    crate::QueueAction::Steer => {}
                }
                None
            }
            Event::UserInterrupt { turn } => {
                if let Some(t) = &mut self.open {
                    if t.id == *turn && t.interrupt.is_none() {
                        t.interrupt = Some(id.to_string());
                    }
                }
                None
            }
            Event::TurnStarted { input } => {
                self.open = Some(OpenTurn {
                    id: id.to_string(),
                    interrupt: None,
                });
                self.take(input)
            }
            Event::Steered { input } => self.take(input),
            Event::TurnEnded { .. } => {
                self.open = None;
                Some(ev.clone())
            }
            Event::PlayerAttached { .. }
            | Event::PlayerDetached { .. }
            | Event::WorkspaceReady { .. }
            | Event::PlayerFailed { .. }
            | Event::WorkspaceRestored { .. }
            | Event::Checkpoint { .. }
            | Event::CheckpointFailed { .. }
            | Event::ModelDelta { .. }
            | Event::AssistantMessage { .. }
            | Event::ModelCancelled
            | Event::Error { .. }
            | Event::CompactionStarted
            | Event::Compacted { .. }
            | Event::CompactionFailed { .. }
            | Event::ToolResult { .. }
            | Event::Titled { .. }
            | Event::FilesChanged { .. }
            | Event::MemoryChanged { .. }
            | Event::InputRequested { .. }
            | Event::SecretsChanged { .. }
            | Event::Imported { .. }
            | Event::ModelChanged { .. } => Some(ev.clone()),
        }
    }

    /// Inputs no turn has taken, oldest first: `(id, user_message)`.
    pub fn queued(&self) -> &[(String, Event)] {
        &self.queued
    }

    pub fn open(&self) -> Option<&OpenTurn> {
        self.open.as_ref()
    }

    /// A request is not a mutation: a racing TurnStarted may already be in flight.
    pub fn changes(&self) -> &[(String, String, crate::QueueAction)] {
        &self.changes
    }

    fn take(&mut self, input: &str) -> Option<Event> {
        self.explicit.remove(input);
        self.changes.retain(|(_, target, _)| target != input);
        let pos = self.queued.iter().position(|(id, _)| id == input)?;
        Some(self.queued.remove(pos).1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TurnEndReason;

    fn fold(log: &[(&str, Event)]) -> (Fold, Vec<Event>) {
        let mut f = Fold::default();
        let handled = log.iter().filter_map(|(id, ev)| f.apply(id, ev)).collect();
        (f, handled)
    }

    #[test]
    fn edits_need_ack_and_cannot_rewrite_taken_messages() {
        let mut f = Fold::default();
        let enqueue = Event::QueuedMessage {
            text: "original".into(),
            attachments: vec![],
        };
        let edit = Event::QueueChange {
            input: "q".into(),
            action: crate::QueueAction::Edit {
                text: "edited".into(),
            },
        };
        f.apply("q", &enqueue);
        f.apply("edit", &edit);
        assert_eq!(f.changes().len(), 1);
        let taken = f.apply("t", &Event::TurnStarted { input: "q".into() });
        assert_eq!(taken, Some(msg("original")));
        assert!(f.changes().is_empty());
        f.apply("late", &edit);
        assert!(f.changes().is_empty());
        let mut f = Fold::default();
        f.apply("q", &enqueue);
        f.apply("edit", &edit);
        f.apply(
            "ack",
            &Event::QueueApplied {
                change: "edit".into(),
            },
        );
        assert_eq!(
            f.apply("s", &Event::Steered { input: "q".into() }),
            Some(msg("edited"))
        );
        assert!(f.queued().is_empty());
    }

    fn msg(text: &str) -> Event {
        Event::UserMessage {
            text: text.into(),
            attachments: vec![],
            via: None,
        }
    }

    fn start(input: &str) -> Event {
        Event::TurnStarted {
            input: input.into(),
        }
    }

    fn ended(interrupt: Option<&str>) -> Event {
        Event::TurnEnded {
            reason: TurnEndReason::Completed,
            interrupt: interrupt.map(Into::into),
        }
    }

    #[test]
    fn images_survive_queueing_and_steering() {
        let image = Event::UserMessage {
            text: String::new(),
            via: None,
            attachments: vec![crate::attachment::describe(
                "screen.png".into(),
                b"original",
            )],
        };
        let (_, handled) = fold(&[
            ("a", image.clone()),
            ("b", image.clone()),
            ("t", start("a")),
            ("s", Event::Steered { input: "b".into() }),
        ]);
        assert_eq!(handled, [image.clone(), image]);
    }

    #[test]
    fn a_message_counts_where_a_turn_takes_it() {
        let (f, handled) = fold(&[("m1", msg("a")), ("m2", msg("b")), ("t1", start("m2"))]);
        assert_eq!(handled, vec![msg("b")]);
        assert_eq!(f.queued(), [("m1".to_string(), msg("a"))]);
        assert_eq!(f.open().map(|t| t.id.as_str()), Some("t1"));
    }

    #[test]
    fn a_steer_joins_the_running_turn() {
        let (f, handled) = fold(&[
            ("m1", msg("a")),
            ("t1", start("m1")),
            ("m2", msg("b")),
            ("s1", Event::Steered { input: "m2".into() }),
            ("e1", ended(None)),
        ]);
        assert_eq!(handled, vec![msg("a"), msg("b"), ended(None)]);
        assert!(f.queued().is_empty() && f.open().is_none());
    }

    #[test]
    fn only_an_interrupt_for_the_running_turn_counts() {
        let stale = Event::UserInterrupt { turn: "t0".into() };
        let current = Event::UserInterrupt { turn: "t1".into() };
        let (f, handled) = fold(&[
            ("m1", msg("a")),
            ("t1", start("m1")),
            ("i0", stale),
            ("i1", current.clone()),
            ("i2", current),
        ]);
        assert_eq!(handled, vec![msg("a")]);
        assert_eq!(
            f.open(),
            Some(&OpenTurn {
                id: "t1".into(),
                interrupt: Some("i1".into())
            })
        );
        let (f, _) = fold(&[("i1", Event::UserInterrupt { turn: "t1".into() })]);
        assert!(f.open().is_none());
    }

    #[test]
    fn the_players_events_pass_through_and_a_turn_end_closes_the_turn() {
        let (f, handled) = fold(&[
            ("m1", msg("a")),
            ("t1", start("m1")),
            ("c1", Event::ModelCancelled),
            ("e1", ended(Some("i1"))),
            ("m2", msg("b")),
        ]);
        assert_eq!(
            handled,
            vec![msg("a"), Event::ModelCancelled, ended(Some("i1"))]
        );
        assert!(f.open().is_none());
        assert_eq!(f.queued().len(), 1);
    }
}
