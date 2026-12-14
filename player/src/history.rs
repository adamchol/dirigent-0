//! The only state the loop keeps across turns: what the next model call
//! needs. Built from handled events with their ids (see `dirigent_protocol::fold`), live
//! (`push`) or on resume (`from_events`). A `Compacted` event replaces what came before the
//! event it keeps from with its summary.

use std::collections::VecDeque;

use crate::provider::{ContentBlock, Message, Role, Usage};
use dirigent_protocol::{Event, TurnEndReason};

pub const ABORT_MARKER: &str =
    "The user interrupted the previous turn. Tools that were running may have partially executed.";

/// The result of a tool call whose turn ended without running it.
pub const NOT_RUN: &str = "Not run: the turn ended before this tool call ran";

const SUMMARY_PREAMBLE: &str = "This session was compacted: the summary below replaces the conversation before it. What follows the summary is kept as it was.";

/// For estimating tokens from text.
pub const CHARS_PER_TOKEN: u64 = 4;

/// The files a dropped part of the conversation touched, by absolute path.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Files {
    read: VecDeque<String>,
    modified: VecDeque<String>,
}

// A rolling index, not an ever-growing transcript of paths from earlier compactions.
fn remember(paths: &mut VecDeque<String>, path: &str) {
    paths.retain(|p| p != path);
    paths.push_back(path.to_owned());
    while paths.len() > 24 || paths.iter().map(String::len).sum::<usize>() > 2048 {
        paths.pop_front();
    }
}

impl Files {
    fn add(&mut self, entry: &Entry) {
        match entry {
            Entry::Assistant { content, .. } => {
                for b in content {
                    let ContentBlock::ToolCall { name, input, .. } = b else {
                        continue;
                    };
                    let Some(path) = input.get("file_path").and_then(|p| p.as_str()) else {
                        continue;
                    };
                    match name.as_str() {
                        "Read" => remember(&mut self.read, path),
                        "Write" | "Edit" => remember(&mut self.modified, path),
                        _ => (),
                    };
                }
            }
            Entry::Summary { files, .. } => {
                self.read.extend(files.read.iter().cloned());
                self.modified.extend(files.modified.iter().cloned());
            }
            Entry::User { .. }
            | Entry::Note { .. }
            | Entry::ToolResult { .. }
            | Entry::TurnEnded { .. } => {}
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum Entry {
    User {
        text: String,
        images: Vec<dirigent_protocol::attachment::Attachment>,
    },
    /// From the player, for the model to know: joins the next user message, without starting a
    /// turn.
    Note { text: String },
    Assistant {
        content: Vec<ContentBlock>,
        usage: Usage,
    },
    ToolResult {
        images: Vec<dirigent_protocol::attachment::Attachment>,
        call_id: String,
        content: String,
        is_error: bool,
    },
    /// Turn boundary: decides whether a later user message starts a turn or
    /// steers one, and carries the interrupt marker.
    TurnEnded { aborted: bool },
    /// What a compaction left of the conversation before the entry it kept from.
    Summary { text: String, files: Files },
}

impl Entry {
    /// The single conversion from events, used live and on resume.
    pub fn from_event(ev: &Event) -> Option<Entry> {
        match ev {
            Event::UserMessage {
                text, attachments, ..
            } => Some(Entry::User {
                text: text.clone(),
                images: attachments.iter().take(8).cloned().collect(),
            }),
            Event::AssistantMessage { content, usage, .. } => Some(Entry::Assistant {
                content: content.clone(),
                usage: *usage,
            }),
            Event::ToolResult {
                call_id,
                content,
                is_error,
                name,
                meta,
            } => Some(Entry::ToolResult {
                images: if !is_error && matches!(name.as_str(), "Read" | "ViewImage") {
                    serde_json::from_value(meta["attachments"].clone()).unwrap_or_default()
                } else {
                    vec![]
                },
                call_id: call_id.clone(),
                content: content.clone(),
                is_error: *is_error,
            }),
            Event::TurnEnded { reason, .. } => Some(Entry::TurnEnded {
                aborted: *reason == TurnEndReason::Aborted,
            }),
            // Applied by `History::push`.
            Event::Compacted { .. } => None,
            Event::WorkspaceReady {
                recreated: true,
                files: Some(_),
                ..
            } => Some(Entry::Note {
                text: "[The workspace was made again, on another machine, with the files the \
                       session had: files that .gitignore leaves out, and files over 50 MB, \
                       are gone (build outputs and dependencies, which can be made again).]"
                    .into(),
            }),
            Event::WorkspaceReady {
                recreated: true,
                head,
                ..
            } => Some(Entry::Note {
                text: format!(
                    "[The workspace was recreated from its source{}: changes to files from before \
                     this point are gone.]",
                    head.as_ref().map_or(String::new(), |h| format!(" at {h}"))
                ),
            }),
            Event::Imported { from, cwd, .. } => Some(Entry::Note {
                text: format!(
                    "[The conversation so far happened in {}, working in {cwd}. It goes on here: \
                     the project is this workspace now, so paths under {cwd} are under the \
                     working directory instead, and only the tools you have now can be called.]",
                    agent_name(from)
                ),
            }),
            Event::PlayerAttached { .. }
            | Event::PlayerDetached { .. }
            | Event::WorkspaceReady { .. }
            | Event::PlayerFailed { .. }
            | Event::WorkspaceRestored { .. }
            | Event::Checkpoint { .. }
            | Event::CheckpointFailed { .. }
            | Event::QueuedMessage { .. }
            | Event::QueueChange { .. }
            | Event::QueueApplied { .. }
            | Event::UserInterrupt { .. }
            | Event::SessionUpdate { .. }
            | Event::TurnStarted { .. }
            | Event::Steered { .. }
            | Event::ModelDelta { .. }
            | Event::ModelCancelled
            | Event::Error { .. }
            | Event::CompactionStarted
            | Event::CompactionFailed { .. }
            | Event::Titled { .. }
            | Event::FilesChanged { .. }
            | Event::MemoryChanged { .. }
            | Event::InputRequested { .. }
            | Event::QuestionAnswered { .. }
            | Event::SecretAnswered { .. }
            | Event::SecretsChanged { .. }
            | Event::ModelChanged { .. } => None,
        }
    }

    fn images(&self) -> usize {
        match self {
            Entry::User { images, .. } | Entry::ToolResult { images, .. } => images.len(),
            _ => 0,
        }
    }

    fn chars(&self) -> u64 {
        self.text_chars() + image_chars(self.images())
    }

    fn text_chars(&self) -> u64 {
        let n = match self {
            Entry::User { text, .. } | Entry::Note { text } => text.len(),
            Entry::Assistant { content, .. } => content
                .iter()
                .map(|b| match b {
                    ContentBlock::Text { text } | ContentBlock::Thinking { text, .. } => text.len(),
                    ContentBlock::ToolCall { name, input, .. } => {
                        name.len() + input.to_string().len()
                    }
                    ContentBlock::ToolResult { content, .. } => content.len(),
                    ContentBlock::Image { .. } => 0,
                })
                .sum(),
            Entry::ToolResult { content, .. } => content.len(),
            Entry::TurnEnded { aborted } => {
                if *aborted {
                    ABORT_MARKER.len()
                } else {
                    0
                }
            }
            Entry::Summary { text, files } => render_summary(text, files).len(),
        };
        n as u64
    }
}

#[derive(Debug, Default, PartialEq)]
pub struct History {
    /// With the ids of the events they came from.
    entries: Vec<(String, Entry)>,
    /// Entries from here on came after the last compaction or import, so their usage measures the
    /// context as it is now.
    measured_from: usize,
    /// A failed summary must not trigger more speculative calls on the same history.
    cold_disabled: bool,
    /// Where the last player ran (`None` within: the cluster's VM), once one attached.
    environment: Option<Option<String>>,
}

impl History {
    pub fn from_events(events: &[(String, Event)]) -> Self {
        let mut h = History::default();
        for (id, ev) in events {
            h.push(id, ev);
        }
        h
    }

    pub fn push(&mut self, id: &str, ev: &Event) {
        if matches!(ev, Event::CompactionFailed { .. }) {
            self.cold_disabled = true;
        } else if matches!(ev, Event::Compacted { .. } | Event::Imported { .. }) {
            self.cold_disabled = false;
        }
        if let Event::PlayerAttached { environment, .. } = ev {
            let was = self.environment.replace(environment.clone());
            if was.is_some_and(|was| was != *environment) {
                let now = environment.as_deref().unwrap_or("a VM of the cluster's");
                let text = format!(
                    "[The session moved: it runs on {now} now, as the system prompt describes. \
                     Its workspace came along; paths outside it, and the tools installed, may \
                     differ.]"
                );
                self.entries.push((id.to_string(), Entry::Note { text }));
            }
        } else if let Event::Compacted {
            summary,
            first_kept,
            ..
        } = ev
        {
            self.compact(id, summary, first_kept);
        } else if let Some(entry) = Entry::from_event(ev) {
            self.entries.push((id.to_string(), entry));
            // The source agent measured a different prompt and tool set.
            if matches!(ev, Event::Imported { .. }) {
                self.measured_from = self.entries.len();
            }
        }
    }

    /// Replace the entries before `first_kept` with the summary. The files they touched are
    /// derived here, the same way live and on resume, and stay as they are until the next
    /// compaction so the summary message keeps its bytes. The kept replies lose their thinking:
    /// it was thought after what the summary replaces, so it's no longer this conversation's,
    /// and Anthropic's newer models refuse it (on accounts from 2026-08-31 on).
    fn compact(&mut self, id: &str, summary: &str, first_kept: &str) {
        // its own id: nothing before it is kept
        let keep = match first_kept == id {
            true => self.entries.len(),
            false => self
                .entries
                .iter()
                .position(|(id, _)| id == first_kept)
                .unwrap_or(0),
        };
        let mut files = Files::default();
        for (_, entry) in self.entries.drain(..keep) {
            files.add(&entry);
        }
        for (_, entry) in &mut self.entries {
            if let Entry::Assistant { content, .. } = entry {
                content.retain(|b| !matches!(b, ContentBlock::Thinking { .. }));
            }
        }
        self.entries
            .retain(|(_, e)| !matches!(e, Entry::Assistant { content, .. } if content.is_empty()));
        let summary = Entry::Summary {
            text: summary.to_string(),
            files,
        };
        self.entries.insert(0, (id.to_string(), summary));
        self.measured_from = self.entries.len();
    }

    /// Estimated tokens of the next call's context: the last reply's usage plus the
    /// characters since it, or, with no reply since the last compaction, the characters of
    /// everything with `fixed` for the system prompt and tools.
    pub fn tokens(&self, fixed: u64) -> u64 {
        let measured = self.entries[self.measured_from.min(self.entries.len())..]
            .iter()
            .rposition(|(_, e)| matches!(e, Entry::Assistant { usage, .. } if total(usage) > 0))
            .map(|i| self.measured_from + i);
        match measured {
            Some(i) => {
                let Entry::Assistant { usage, .. } = &self.entries[i].1 else {
                    unreachable!("found as an assistant entry")
                };
                total(usage) + chars(&self.entries[i + 1..]) / CHARS_PER_TOKEN
            }
            None => fixed + chars(&self.entries) / CHARS_PER_TOKEN,
        }
    }

    /// A single cold start (or a provider switch) is normal. Don't keep resending
    /// large prompts at nearly full price when the next two calls are cold too.
    pub fn cold_prefix(&self) -> bool {
        if self.cold_disabled {
            return false;
        }
        let mut cold = 0;
        for (_, entry) in self.entries[self.measured_from..].iter().rev() {
            if let Entry::Assistant { usage: u, .. } = entry {
                let prompt = u.input + u.cache_read + u.cache_write;
                if prompt < 64_000 || u.cache_read >= prompt / 4 {
                    return false;
                }
                cold += 1;
                if cold == 3 {
                    return true;
                }
            }
        }
        false
    }

    /// Where a compaction would keep from, so that at most about `keep` tokens stay as they
    /// are: the id of that entry, and the estimated tokens of what comes before it. Only a user
    /// message or a reply starts what is kept, so a tool call is never parted from its results;
    /// a last call whose results alone are more is kept with them. `None` when nothing would be
    /// dropped.
    pub fn cut(&self, keep: u64) -> Option<(String, u64)> {
        // the longest tail within `keep`
        let mut i = self.entries.len();
        let mut tail = 0;
        while i > 0 && tail + self.entries[i - 1].1.chars() <= keep * CHARS_PER_TOKEN {
            i -= 1;
            tail += self.entries[i].1.chars();
        }
        if i == 0 {
            return None;
        }
        let starts = |j: &usize| {
            matches!(
                self.entries[*j].1,
                Entry::User { .. } | Entry::Assistant { .. }
            )
        };
        let j = (i.max(1)..self.entries.len())
            .find(starts)
            .or_else(|| (1..i.min(self.entries.len())).rev().find(starts))?;
        Some((
            self.entries[j].0.clone(),
            chars(&self.entries[..j]) / CHARS_PER_TOKEN,
        ))
    }

    /// The model's conversation. A user message sent while a model call was
    /// in flight lands after that call's reply; tool results open the next
    /// user message, in call order. A summary opens it; when what it kept starts
    /// with a reply, it was cut mid-turn and the summary stands for the turn's start.
    pub fn messages(&self) -> Vec<Message> {
        let mut out: Vec<Message> = Vec::new();
        let mut results: Vec<ContentBlock> = Vec::new();
        let mut texts: Vec<ContentBlock> = Vec::new();
        let mut held: Vec<ContentBlock> = Vec::new();
        let image = |file| ContentBlock::Image { file, data: None };
        let mut calls: Vec<String> = Vec::new();
        let mut in_turn = false;
        let mut calling = false;

        for (i, (_, entry)) in self.entries.iter().enumerate() {
            match entry {
                Entry::Summary { text, files } => {
                    texts.push(ContentBlock::Text {
                        text: render_summary(text, files),
                    });
                    in_turn = matches!(self.entries.get(i + 1), Some((_, Entry::Assistant { .. })));
                    calling = in_turn;
                }
                Entry::User { text, images } => {
                    let target = if in_turn && calling {
                        &mut held
                    } else {
                        &mut texts
                    };
                    if !in_turn {
                        in_turn = true;
                        calling = true;
                    }
                    target.extend(images.iter().cloned().map(image));
                    if !text.is_empty() || images.is_empty() {
                        target.push(ContentBlock::Text { text: text.clone() })
                    }
                }
                Entry::Note { text } => texts.push(ContentBlock::Text { text: text.clone() }),
                Entry::Assistant { content, .. } => {
                    flush(&mut out, &mut results, &mut texts, &calls);
                    calls = content
                        .iter()
                        .filter_map(|b| match b {
                            ContentBlock::ToolCall { id, .. } => Some(id.clone()),
                            _ => None,
                        })
                        .collect();
                    out.push(Message::assistant(content.clone()));
                    texts.append(&mut held);
                    // A steer during a text-only reply triggers another call.
                    calling = calls.is_empty() && !texts.is_empty();
                }
                Entry::ToolResult {
                    call_id,
                    content,
                    is_error,
                    images,
                } => {
                    texts.extend(images.iter().cloned().map(image));
                    results.push(ContentBlock::ToolResult {
                        call_id: call_id.clone(),
                        content: content.clone(),
                        is_error: *is_error,
                    });
                    calling = results.len() >= calls.len();
                }
                Entry::TurnEnded { aborted } => {
                    in_turn = false;
                    calling = false;
                    // a call the turn ended without running (a provider said it was done), which
                    // the next call can't send without a result
                    for id in &calls {
                        if !results.iter().any(
                            |b| matches!(b, ContentBlock::ToolResult { call_id, .. } if call_id == id),
                        ) {
                            results.push(ContentBlock::ToolResult {
                                call_id: id.clone(),
                                content: NOT_RUN.into(),
                                is_error: true,
                            });
                        }
                    }
                    texts.append(&mut held);
                    if *aborted {
                        texts.push(ContentBlock::Text {
                            text: ABORT_MARKER.into(),
                        });
                    }
                }
            }
        }
        flush(&mut out, &mut results, &mut texts, &calls);
        merge_adjacent(out)
    }
}

/// An agent a conversation was imported from, by its name in [`Event::Imported`].
fn agent_name(from: &str) -> &str {
    match from {
        "claude-code" => "Claude Code",
        "codex" => "Codex",
        other => other,
    }
}

fn total(u: &Usage) -> u64 {
    u.input + u.cache_read + u.cache_write + u.output
}

fn image_chars(count: usize) -> u64 {
    // Older images are sent as short references, not visual input.
    let omitted = crate::tools::attachments::omitted_images(count);
    ((count - omitted) * 3200 + omitted * 64) as u64 * CHARS_PER_TOKEN
}

fn chars(entries: &[(String, Entry)]) -> u64 {
    let mut images = 0;
    let mut text = 0;
    for (_, e) in entries {
        images += e.images();
        text += e.text_chars();
    }
    text + image_chars(images)
}

fn render_summary(text: &str, files: &Files) -> String {
    let mut out = format!(
        "{SUMMARY_PREAMBLE}\n\n<summary>\n{}\n</summary>",
        text.trim()
    );
    let read: Vec<&str> = files
        .read
        .iter()
        .filter(|path| !files.modified.contains(path))
        .map(String::as_str)
        .collect();
    if !read.is_empty() {
        out.push_str(&format!("\n\nFiles read: {}", read.join(", ")));
    }
    if !files.modified.is_empty() {
        let modified: Vec<&str> = files.modified.iter().map(String::as_str).collect();
        out.push_str(&format!("\n\nFiles modified: {}", modified.join(", ")));
    }
    out
}

/// Emit pending tool results (in call order) and texts as one user message.
fn flush(
    out: &mut Vec<Message>,
    results: &mut Vec<ContentBlock>,
    texts: &mut Vec<ContentBlock>,
    calls: &[String],
) {
    let mut content: Vec<ContentBlock> = Vec::new();
    for id in calls {
        if let Some(pos) = results
            .iter()
            .position(|b| matches!(b, ContentBlock::ToolResult { call_id, .. } if call_id == id))
        {
            content.push(results.remove(pos));
        }
    }
    content.append(results);
    content.append(texts);
    if !content.is_empty() {
        out.push(Message {
            role: Role::User,
            content,
        });
    }
}

fn merge_adjacent(messages: Vec<Message>) -> Vec<Message> {
    let mut out: Vec<Message> = Vec::new();
    for m in messages {
        match out.last_mut() {
            Some(last) if last.role == m.role => {
                last.content.extend(m.content);
                if m.role == Role::User {
                    let (results, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut last.content)
                        .into_iter()
                        .partition(|b| matches!(b, ContentBlock::ToolResult { .. }));
                    last.content = results;
                    last.content.extend(rest);
                }
            }
            _ => out.push(m),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::StopReason;
    use serde_json::{json, Value};

    fn user(text: &str) -> Event {
        Event::UserMessage {
            text: text.into(),
            attachments: vec![],
            via: None,
        }
    }

    #[test]
    fn visual_history_keeps_versions_and_does_not_repeat_shares() {
        let file = |bytes: &[u8]| dirigent_protocol::attachment::describe("same.png".into(), bytes);
        let (a, b) = (file(b"before"), file(b"after"));
        let result =
            |name: &str, f: &dirigent_protocol::attachment::Attachment| Event::ToolResult {
                call_id: name.into(),
                name: name.into(),
                content: name.into(),
                is_error: false,
                meta: json!({"attachments":[f]}),
            };
        let mut h = History::default();
        h.push(
            "m",
            &Event::UserMessage {
                text: String::new(),
                attachments: vec![a.clone()],
                via: None,
            },
        );
        h.push("r", &result("Read", &b));
        h.push("s", &result("ShareFile", &a));
        let images = h
            .messages()
            .into_iter()
            .flat_map(|m| m.content)
            .filter_map(|block| match block {
                ContentBlock::Image { file, .. } => Some(file),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(images, [a, b]);
    }

    fn interrupt() -> Event {
        Event::UserInterrupt { turn: "t1".into() }
    }

    fn assistant(content: Vec<ContentBlock>, stop: StopReason) -> Event {
        Event::AssistantMessage {
            content,
            stop_reason: stop,
            usage: Usage::default(),
            call: None,
        }
    }

    fn call(id: &str) -> ContentBlock {
        read_call(id, "/a")
    }

    fn read_call(id: &str, path: &str) -> ContentBlock {
        tool_call(id, "Read", path)
    }

    fn tool_call(id: &str, name: &str, path: &str) -> ContentBlock {
        ContentBlock::ToolCall {
            id: id.into(),
            name: name.into(),
            input: json!({ "file_path": path }),
        }
    }

    fn result(id: &str) -> Event {
        Event::ToolResult {
            call_id: id.into(),
            name: "Read".into(),
            content: format!("out {id}"),
            is_error: false,
            meta: Value::Null,
        }
    }

    fn ended(reason: TurnEndReason) -> Event {
        Event::TurnEnded {
            reason,
            interrupt: None,
        }
    }

    fn compacted(summary: &str, first_kept: &str) -> Event {
        Event::Compacted {
            summary: summary.into(),
            first_kept: first_kept.into(),
            usage: Usage::default(),
            call: None,
        }
    }

    fn text(t: &str) -> ContentBlock {
        ContentBlock::Text { text: t.into() }
    }

    /// The events with ids `e0`, `e1`, … by position.
    fn logged(events: &[Event]) -> Vec<(String, Event)> {
        events
            .iter()
            .enumerate()
            .map(|(i, e)| (format!("e{i}"), e.clone()))
            .collect()
    }

    fn history(events: &[Event]) -> History {
        History::from_events(&logged(events))
    }

    #[test]
    fn cold_prefix_requires_three_large_low_reuse_prompts_since_compaction() {
        let reply = |input, cache_read| Event::AssistantMessage {
            content: vec![text("reply")],
            stop_reason: StopReason::EndTurn,
            usage: Usage {
                input,
                cache_read,
                ..Default::default()
            },
            call: None,
        };
        let cold = reply(64_000, 0);
        let mut h = history(&[user("task"), cold.clone(), cold.clone()]);
        assert!(!h.cold_prefix());
        h.push("e3", &reply(48_000, 16_000));
        assert!(!h.cold_prefix());
        h.push("e4", &cold);
        h.push("e5", &cold);
        assert!(!h.cold_prefix());
        h.push("e6", &cold);
        assert!(h.cold_prefix());
        h.push(
            "failed",
            &Event::CompactionFailed {
                message: "error".into(),
            },
        );
        assert!(!h.cold_prefix());
        h.push("e7", &compacted("summary", "e4"));
        assert!(!h.cold_prefix());
        for i in 8..11 {
            h.push(&format!("e{i}"), &reply(63_999, 0));
        }
        assert!(!h.cold_prefix());
    }

    fn messages(events: &[Event]) -> Vec<Message> {
        history(events).messages()
    }

    #[test]
    fn a_recreated_workspace_is_a_note_in_the_next_user_message() {
        let ready = |recreated| Event::WorkspaceReady {
            source: None,
            head: Some("abc".into()),
            recreated,
            files: None,
        };
        let msgs = messages(&[
            ready(false),
            user("a"),
            assistant(vec![text("ok")], StopReason::EndTurn),
            ended(TurnEndReason::Completed),
            ready(true),
            user("b"),
        ]);
        assert_eq!(msgs.len(), 3);
        assert_eq!(msgs[0], Message::user("a"));
        let text = msgs[2].text();
        assert!(text.starts_with("[The workspace"), "{text}");
        assert!(text.contains("recreated from its source at abc"), "{text}");
        assert!(text.ends_with('b'), "{text}");
    }

    #[test]
    fn a_session_moving_to_another_environment_is_a_note() {
        let attached = |environment: Option<&str>| Event::PlayerAttached {
            epoch: 1,
            version: None,
            environment: environment.map(Into::into),
            settings: None,
        };
        let msgs = messages(&[
            attached(None),
            user("a"),
            assistant(vec![text("ok")], StopReason::EndTurn),
            ended(TurnEndReason::Completed),
            // the same again: nothing to say
            attached(None),
            user("b"),
            assistant(vec![text("ok")], StopReason::EndTurn),
            ended(TurnEndReason::Completed),
            attached(Some("adam's MacBook")),
            user("c"),
            assistant(vec![text("ok")], StopReason::EndTurn),
            ended(TurnEndReason::Completed),
            attached(None),
            user("d"),
        ]);
        let texts: Vec<String> = msgs
            .iter()
            .filter(|m| m.role == Role::User)
            .map(|m| m.text())
            .collect();
        assert_eq!(texts[..2], ["a".to_string(), "b".to_string()]);
        assert!(texts[2].starts_with("[The session moved: it runs on adam's MacBook now"));
        assert!(texts[2].ends_with('c'));
        assert!(texts[3].starts_with("[The session moved: it runs on a VM of the cluster's now"));
    }

    #[test]
    fn an_imported_conversation_goes_on_with_a_note_and_a_compaction_may_keep_nothing() {
        let msgs = messages(&[
            user("a"),
            assistant(vec![text("ok")], StopReason::EndTurn),
            ended(TurnEndReason::Completed),
            // its own id: what's before is all summarized
            compacted("S", "e3"),
            user("b"),
            assistant(vec![text("ok")], StopReason::EndTurn),
            ended(TurnEndReason::Completed),
            Event::Imported {
                from: "claude-code".into(),
                session: "x".into(),
                cwd: "/home/me/p".into(),
                first: String::new(),
                last: String::new(),
            },
            user("c"),
        ]);
        // "a" and its reply are gone
        assert_eq!(msgs.len(), 3, "{msgs:?}");
        let first = msgs[0].text();
        assert!(
            first.contains("<summary>\nS\n</summary>") && first.ends_with('b'),
            "{first}"
        );
        let last = msgs[2].text();
        assert!(
            last.starts_with(
                "[The conversation so far happened in Claude Code, working in /home/me/p."
            ),
            "{last}"
        );
        assert!(last.ends_with('c'), "{last}");
    }

    #[test]
    fn keeps_only_model_relevant_events() {
        let events = vec![
            user("a"),
            interrupt(),
            Event::ModelDelta {
                delta: crate::provider::Delta::BlockStop { index: 0 },
            },
            Event::ModelCancelled,
            Event::Error {
                message: "x".into(),
                retry_in_ms: None,
                compact: false,
            },
            Event::CompactionFailed {
                message: "x".into(),
            },
            ended(TurnEndReason::Failed),
        ];
        assert_eq!(
            history(&events).entries,
            vec![
                (
                    "e0".into(),
                    Entry::User {
                        text: "a".into(),
                        images: vec![]
                    }
                ),
                ("e6".into(), Entry::TurnEnded { aborted: false })
            ]
        );
    }

    #[test]
    fn live_push_equals_resume() {
        let events = vec![
            user("go"),
            assistant(vec![call("c1")], StopReason::ToolUse),
            interrupt(),
            result("c1"),
            ended(TurnEndReason::Aborted),
            user("again"),
            compacted("S", "e5"),
            assistant(vec![text("r")], StopReason::EndTurn),
        ];
        let mut live = History::default();
        for (id, ev) in &logged(&events) {
            live.push(id, ev);
        }
        assert_eq!(live, history(&events));
    }

    #[test]
    fn failed_turn_text_merges_with_next_message() {
        let msgs = messages(&[
            user("a"),
            Event::Error {
                message: "x".into(),
                retry_in_ms: None,
                compact: false,
            },
            ended(TurnEndReason::Failed),
            user("b"),
            assistant(vec![text("r")], StopReason::EndTurn),
            ended(TurnEndReason::Completed),
        ]);
        assert_eq!(
            msgs,
            vec![
                Message {
                    role: Role::User,
                    content: vec![text("a"), text("b")]
                },
                Message::assistant(vec![text("r")])
            ]
        );
    }

    #[test]
    fn results_in_call_order_then_steer_text() {
        let msgs = messages(&[
            user("go"),
            assistant(vec![call("c1"), call("c2")], StopReason::ToolUse),
            user("steer!"),
            result("c2"), // arrived first
            result("c1"),
            assistant(vec![text("done")], StopReason::EndTurn),
            ended(TurnEndReason::Completed),
            user("next"),
        ]);
        let roles: Vec<_> = msgs.iter().map(|m| m.role).collect();
        assert_eq!(
            roles,
            vec![
                Role::User,
                Role::Assistant,
                Role::User,
                Role::Assistant,
                Role::User
            ]
        );
        assert_eq!(
            msgs[2].content,
            vec![
                ContentBlock::ToolResult {
                    call_id: "c1".into(),
                    content: "out c1".into(),
                    is_error: false
                },
                ContentBlock::ToolResult {
                    call_id: "c2".into(),
                    content: "out c2".into(),
                    is_error: false
                },
                text("steer!"),
            ]
        );
        assert_eq!(msgs[4], Message::user("next"));
    }

    #[test]
    fn a_call_its_turn_ended_without_gets_a_result() {
        // a provider said the reply was done; the call never ran
        let msgs = messages(&[
            user("look around"),
            assistant(vec![call("c1")], StopReason::EndTurn),
            ended(TurnEndReason::Completed),
            user("go ahead"),
        ]);
        assert_eq!(msgs.len(), 3);
        assert_eq!(
            msgs[2].content,
            vec![
                ContentBlock::ToolResult {
                    call_id: "c1".into(),
                    content: NOT_RUN.into(),
                    is_error: true
                },
                text("go ahead"),
            ]
        );
    }

    #[test]
    fn aborted_turn_marker_lands_in_next_user_message() {
        let msgs = messages(&[
            user("go"),
            assistant(vec![call("c1")], StopReason::ToolUse),
            interrupt(),
            Event::ToolResult {
                call_id: "c1".into(),
                name: "Bash".into(),
                content: "aborted".into(),
                is_error: true,
                meta: Value::Null,
            },
            ended(TurnEndReason::Aborted),
            user("try again"),
        ]);
        assert_eq!(msgs.len(), 3);
        assert_eq!(
            msgs[2].content,
            vec![
                ContentBlock::ToolResult {
                    call_id: "c1".into(),
                    content: "aborted".into(),
                    is_error: true
                },
                text(ABORT_MARKER),
                text("try again"),
            ]
        );
    }

    #[test]
    fn steer_during_text_reply_lands_between_replies() {
        let msgs = messages(&[
            user("a"),
            user("b"),
            assistant(vec![text("r1")], StopReason::EndTurn),
            assistant(vec![text("r2")], StopReason::EndTurn),
        ]);
        assert_eq!(
            msgs,
            vec![
                Message::user("a"),
                Message::assistant(vec![text("r1")]),
                Message::user("b"),
                Message::assistant(vec![text("r2")]),
            ]
        );
    }

    #[test]
    fn a_compaction_replaces_what_came_before_the_kept_message_with_its_summary() {
        let msgs = messages(&[
            user("a"),
            assistant(vec![read_call("c1", "/x")], StopReason::ToolUse),
            result("c1"),
            assistant(vec![text("r1")], StopReason::EndTurn),
            ended(TurnEndReason::Completed),
            user("b"),
            compacted("S", "e5"),
            assistant(vec![text("r2")], StopReason::EndTurn),
        ]);
        assert_eq!(
            msgs,
            vec![
                Message {
                    role: Role::User,
                    content: vec![
                        text(&format!(
                            "{SUMMARY_PREAMBLE}\n\n<summary>\nS\n</summary>\n\nFiles read: /x"
                        )),
                        text("b"),
                    ]
                },
                Message::assistant(vec![text("r2")]),
            ]
        );
    }

    #[test]
    fn the_replies_a_compaction_keeps_lose_their_thinking_and_later_ones_keep_it() {
        let thought = |t: &str| ContentBlock::Thinking {
            text: t.into(),
            provider_data: json!({ "signature": t }),
        };
        let msgs = messages(&[
            user("a"),
            assistant(vec![call("c1")], StopReason::ToolUse),
            result("c1"),
            assistant(vec![thought("t1"), call("c2")], StopReason::ToolUse),
            result("c2"),
            assistant(vec![thought("t2")], StopReason::EndTurn),
            compacted("S", "e3"),
            assistant(vec![thought("t3"), text("done")], StopReason::EndTurn),
        ]);
        let assistant: Vec<_> = msgs
            .iter()
            .filter(|m| m.role == Role::Assistant)
            .map(|m| m.content.clone())
            .collect();
        // the thinking-only reply is gone with its thinking
        assert_eq!(
            assistant,
            vec![vec![call("c2")], vec![thought("t3"), text("done")]]
        );
    }

    #[test]
    fn a_cut_mid_turn_keeps_from_a_reply_and_the_summary_opens_the_turn() {
        let msgs = messages(&[
            user("a"),
            assistant(vec![call("c1")], StopReason::ToolUse),
            result("c1"),
            assistant(vec![call("c2")], StopReason::ToolUse),
            user("steer"),
            result("c2"),
            compacted("S", "e3"),
            assistant(vec![text("done")], StopReason::EndTurn),
        ]);
        let roles: Vec<_> = msgs.iter().map(|m| m.role).collect();
        assert_eq!(
            roles,
            vec![Role::User, Role::Assistant, Role::User, Role::Assistant]
        );
        assert!(msgs[0].text().contains("<summary>\nS\n</summary>"));
        assert_eq!(msgs[1], Message::assistant(vec![call("c2")]));
        assert_eq!(
            msgs[2].content,
            vec![
                ContentBlock::ToolResult {
                    call_id: "c2".into(),
                    content: "out c2".into(),
                    is_error: false
                },
                text("steer"),
            ]
        );
    }

    #[test]
    fn the_files_of_every_compaction_add_up_and_a_modified_file_is_not_listed_as_read() {
        let msgs = messages(&[
            user("a"),
            assistant(
                vec![read_call("c1", "/r"), read_call("c2", "/w")],
                StopReason::ToolUse,
            ),
            result("c1"),
            result("c2"),
            user("b"),
            compacted("S1", "e4"),
            assistant(vec![tool_call("c3", "Edit", "/w")], StopReason::ToolUse),
            result("c3"),
            user("c"),
            compacted("S2", "e8"),
        ]);
        let ContentBlock::Text { text: first } = &msgs[0].content[0] else {
            panic!("the summary opens the first message")
        };
        assert!(first.contains("<summary>\nS2\n</summary>"));
        assert!(!first.contains("S1"));
        assert!(first.ends_with("\n\nFiles read: /r\n\nFiles modified: /w"));
    }

    #[test]
    fn the_file_index_keeps_recent_paths_within_a_fixed_budget() {
        let mut files = Files::default();
        for n in 0..500 {
            remember(&mut files.read, &format!("/{n}/{}", "x".repeat(128)));
            remember(&mut files.modified, &format!("/{n}"));
        }
        let text = render_summary("summary", &files);
        assert!(text.contains("/499/"));
        assert!(!text.contains("/0/"));
        assert_eq!(files.modified.len(), 24);
        assert!(text.len() < 4500);
    }

    #[test]
    fn tokens_are_the_last_usage_plus_what_came_since_and_stale_usage_is_ignored() {
        let mut h = history(&[user("a")]);
        assert_eq!(h.tokens(100), 100); // 1 char rounds down
        let reply = Event::AssistantMessage {
            content: vec![text("r")],
            stop_reason: StopReason::EndTurn,
            call: None,
            usage: Usage {
                input: 1000,
                output: 10,
                cache_read: 500,
                cache_write: 0,
            },
        };
        h.push("e1", &reply);
        h.push("e2", &user(&"x".repeat(400)));
        assert_eq!(h.tokens(100), 1510 + 100);
        // The kept reply's usage measured the context before the compaction.
        h.push("e3", &compacted(&"s".repeat(40), "e1"));
        let expected = 100 + (chars(&h.entries) / CHARS_PER_TOKEN);
        assert_eq!(h.tokens(100), expected);
        assert!(expected < 1510);
        h.push("e4", &reply);
        h.push(
            "e5",
            &Event::Imported {
                from: "claude-code".into(),
                session: "x".into(),
                cwd: "/old".into(),
                first: String::new(),
                last: String::new(),
            },
        );
        assert_eq!(h.tokens(100), 100 + chars(&h.entries) / CHARS_PER_TOKEN);
    }

    #[test]
    fn estimated_context_only_counts_recent_images_at_visual_size() {
        let file = dirigent_protocol::attachment::describe("screen.png".into(), b"image");
        let msg = Event::UserMessage {
            text: String::new(),
            attachments: vec![file],
            via: None,
        };
        let h = history(&vec![msg; 13]);
        assert_eq!(h.tokens(0), 9 * 3200 + 4 * 64);
    }

    #[test]
    fn the_cut_keeps_about_the_asked_tokens_from_a_message_or_reply() {
        let big = "y".repeat(4000);
        let h = history(&[
            user(&"a".repeat(400)),
            assistant(vec![call("c1")], StopReason::ToolUse),
            Event::ToolResult {
                call_id: "c1".into(),
                name: "Read".into(),
                content: big,
                is_error: false,
                meta: Value::Null,
            },
        ]);
        // The result alone covers 1000 tokens; it is kept with its call.
        assert_eq!(h.cut(1000), Some(("e1".into(), 100)));
        // Keeping more than there is drops nothing.
        assert_eq!(h.cut(10_000), None);
        assert_eq!(history(&[user("only")]).cut(0), None);
    }

    #[test]
    fn the_cut_keeps_no_more_than_the_asked_tokens_past_a_big_result() {
        let h = history(&[
            user("a"),
            assistant(vec![call("c1")], StopReason::ToolUse),
            Event::ToolResult {
                call_id: "c1".into(),
                name: "Read".into(),
                content: "y".repeat(4000),
                is_error: false,
                meta: Value::Null,
            },
            assistant(vec![text("r1")], StopReason::EndTurn),
            ended(TurnEndReason::Completed),
            user("b"),
        ]);
        // Not kept from the call before the result, which would drop only the first message.
        let (first_kept, dropped) = h.cut(100).unwrap();
        assert_eq!(first_kept, "e3");
        assert!(dropped >= 1000, "{dropped}");
    }
}
