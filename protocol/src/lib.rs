//! What every component of dirigent shares: a session's events, how they're kept in the event
//! system (one Kafka topic ingested into a ClickHouse table, read back through chlive), how a
//! log of them reads, and how a player holds a session (`control`).

pub mod control;
pub mod fold;
pub mod rows;

use serde::{Deserialize, Serialize};
use serde_json::Value;
pub mod attachment;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ContentBlock {
    /// Request only. Events carry the reference on the input or tool result instead.
    #[serde(skip)]
    Image {
        file: attachment::Attachment,
        data: Option<(&'static str, std::sync::Arc<str>)>,
    },
    Text {
        text: String,
    },
    Thinking {
        text: String,
        #[serde(default, skip_serializing_if = "Value::is_null")]
        provider_data: Value,
    },
    ToolCall {
        id: String,
        name: String,
        input: Value,
    },
    ToolResult {
        call_id: String,
        content: String,
        #[serde(default)]
        is_error: bool,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "reason", rename_all = "snake_case")]
pub enum StopReason {
    EndTurn,
    MaxTokens,
    ToolUse,
    Refusal,
    ContextOverflow,
    Other { raw: String },
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Usage {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_write: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WindowSource {
    Provider,
    Fallback,
    Override,
    Mock,
}

/// What actually served a call: the session can switch models while it's in flight.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CallInfo {
    pub model: String,
    pub context_window: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_source: Option<WindowSource>,
    /// Only present when a session cap lowered the resolved window.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uncapped_window: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compact_at: Option<u64>,
}

/// One streaming piece of a model reply.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Delta {
    BlockStart {
        index: usize,
        block: ContentBlock,
    },
    Text {
        index: usize,
        text: String,
    },
    Thinking {
        index: usize,
        text: String,
    },
    /// The tool call's arguments so far (replaces earlier ones for the index).
    ToolCallArgs {
        index: usize,
        json: String,
    },
    BlockData {
        index: usize,
        provider_data: Value,
    },
    BlockStop {
        index: usize,
    },
    Usage(Usage),
    Stop(StopReason),
}

/// What a [`Event::SessionUpdate`] tells of the session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "what", rename_all = "snake_case")]
pub enum Update {
    TurnEnded { reason: TurnEndReason },
    PlayerFailed { error: String },
    PlayerDetached,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TurnEndReason {
    Completed,
    Aborted,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum QueueAction {
    Edit { text: String },
    Cancel,
    Steer,
}

/// One event of a session's log. Users write messages and interrupts; the player writes the
/// rest, recording which messages it took and how each turn ended. Ids are other rows' `id`s
/// (see [`rows::EventRow`]); a turn's id is its `TurnStarted`'s.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum Event {
    /// From the player, before it reads the log: it holds the session's lease, as the `epoch`th
    /// player to (see `control`); `version`, the player's (none from those before it was told);
    /// `environment`, where it runs, by name, when it's not the cluster's VM (a host's).
    PlayerAttached {
        epoch: i64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        version: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        environment: Option<String>,
        /// The model, effort and provider it runs (none from those before it was told).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        settings: Option<control::Settings>,
    },
    /// From the player, last: the session was stopped and it gives the lease back, as the
    /// `epoch`th player.
    PlayerDetached { epoch: i64 },
    /// From the player, last: it failed, `error` says why, and gives the lease back (the session
    /// is idle until it's started again).
    PlayerFailed { epoch: i64, error: String },
    /// From the player, after reading the log: the workspace is in place, from `source` (as in
    /// the spec) at the commit `head`; `recreated` when the log had it ready before but the
    /// player found it gone and made it again. `files`: the log's commit ([`Event::FilesChanged`])
    /// whose files it has over that, the session's (an import's, or what it had changed before it
    /// was found gone); without, a recreated workspace lost what the session had changed.
    WorkspaceReady {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        source: Option<control::Source>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        head: Option<String>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        recreated: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        files: Option<String>,
    },
    /// From the player, after reading the log: it found the workspace gone, and restored it from
    /// the log's last [`Event::Checkpoint`], `snapshot`.
    WorkspaceRestored { snapshot: String },
    /// From the player, after the turn `turn` ended: the workspace as it left it is the snapshot
    /// `snapshot` (kopia's id), which a player that finds the workspace gone restores.
    Checkpoint { turn: String, snapshot: String },
    /// From the player: the turn `turn` got no checkpoint; the session goes on.
    CheckpointFailed { turn: String, error: String },
    /// From a user; `via`, the dirigent session that wrote it as them, if one did.
    UserMessage {
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        via: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        attachments: Vec<attachment::Attachment>,
    },
    /// Always start a separate turn, even when received mid-call.
    QueuedMessage {
        text: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        attachments: Vec<attachment::Attachment>,
    },
    QueueChange {
        input: String,
        #[serde(flatten)]
        action: QueueAction,
    },
    /// A player accepted an edit/cancellation before taking the input.
    QueueApplied { change: String },
    /// From a user: stop the turn `turn`, the one they saw running.
    UserInterrupt { turn: String },
    /// From the player: a turn on the message `input`.
    TurnStarted { input: String },
    /// From the player: the message `input` joins the running turn.
    Steered { input: String },
    /// From the model task: one streaming delta of the call in flight, for live display only.
    ModelDelta { delta: Delta },
    /// From the model task: the finished reply.
    AssistantMessage {
        content: Vec<ContentBlock>,
        stop_reason: StopReason,
        usage: Usage,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        call: Option<CallInfo>,
    },
    /// From the model task: the call was cancelled before it finished.
    ModelCancelled,
    /// From the model task: the call failed. With `retry_in_ms`, the task calls again after that
    /// long and the turn goes on; with `compact`, the context was too long and the player
    /// compacts it before calling again; with neither, the turn fails.
    Error {
        message: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        retry_in_ms: Option<u64>,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        compact: bool,
    },
    /// From the player: summarizing the context until Compacted, CompactionFailed or ModelCancelled.
    CompactionStarted,
    /// From the player (or an importer): `summary` replaces the conversation before the handled
    /// event `first_kept`, which is kept as it was along with everything after it; when
    /// `first_kept` is this event's own id, all of it. `usage` is the summary call's.
    Compacted {
        summary: String,
        first_kept: String,
        usage: Usage,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        call: Option<CallInfo>,
    },
    /// From the player: no summary came of the context; the turn goes on without one.
    CompactionFailed { message: String },
    /// From the tools task.
    ToolResult {
        call_id: String,
        name: String,
        content: String,
        is_error: bool,
        #[serde(default, skip_serializing_if = "Value::is_null")]
        meta: Value,
    },
    /// From a dirigent's player, into its own log: what happened in the session `session` it
    /// directs, at its log's `offset`; `reply` is the session's last assistant text then, if any.
    /// An input, as a user's message is.
    SessionUpdate {
        session: String,
        offset: u64,
        update: Update,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reply: Option<String>,
    },
    /// From the player; `interrupt` is the user interrupt that ended it, if one did.
    TurnEnded {
        reason: TurnEndReason,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        interrupt: Option<String>,
    },
    /// What the session is called and is about, until the next one. From the player (made of
    /// its first message, and again of each compaction's summary), or from its owner, renaming
    /// it; `hold`, which only an owner sets, keeps the player from naming it again.
    Titled {
        title: String,
        description: String,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        hold: bool,
    },
    /// From the player, as it starts and after each tool call that changed the workspace: the
    /// workspace as a commit of the player's own git repository (never the workspace's), with
    /// `bundle` holding the objects new since `parent` (a git bundle, base64), so the commits
    /// add up to the workspace from the log alone (see `dirigent_sync`). A bundle too big for one
    /// row is split over `parts` rows, `part` counting from 0. The log the loop reads leaves
    /// these out (`rows::LOG_QUERY`); they're read on their own (`rows::FILES_QUERY`).
    FilesChanged {
        commit: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent: Option<String>,
        part: u32,
        parts: u32,
        bundle: String,
    },
    /// Session notes, in the same bundle format as FilesChanged but an independent history.
    MemoryChanged {
        commit: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent: Option<String>,
        part: u32,
        parts: u32,
        bundle: String,
    },
    /// A successful tool batch handed control to the user. The row id identifies this
    /// request even if a provider reuses `call` after a restart.
    InputRequested { call: String },
    /// A non-secret reply to an ask_user request, including the questions for replay.
    QuestionAnswered { call: String, text: String },
    /// From a session's owner: their answer to its `request_secret` request
    /// `call`, for the secret `name` of the session `session`, which they `provided` (to control,
    /// never into the log) or declined. An input, as a session update is.
    SecretAnswered {
        session: String,
        name: String,
        provided: bool,
        call: String,
    },
    /// From the player: the names of the secrets the session now has (its tools' environment),
    /// as they changed while it held the session. Never their values.
    SecretsChanged { names: Vec<String> },
    /// From the player: it takes the session's new model, effort or provider (`PUT
    /// /sessions/{id}/model`) from its next model call on. Not part of the conversation: the model
    /// isn't told.
    ModelChanged { settings: control::Settings },
    /// From an importer, after the conversation it wrote before any player held the session:
    /// it was `from` another agent's session `session` (`claude-code`, `codex`), which worked in
    /// `cwd` from `first` to `last` (RFC 3339), the times the rows before don't have.
    Imported {
        from: String,
        session: String,
        cwd: String,
        first: String,
        last: String,
    },
}

impl Event {
    /// Every event's `kind`, as the log stores it (and Postgres' `insert_kinds` lists them).
    pub const KINDS: &[&str] = &[
        "player_attached",
        "player_detached",
        "player_failed",
        "workspace_ready",
        "workspace_restored",
        "checkpoint",
        "checkpoint_failed",
        "user_message",
        "queued_message",
        "queue_change",
        "queue_applied",
        "user_interrupt",
        "turn_started",
        "steered",
        "model_delta",
        "assistant_message",
        "model_cancelled",
        "error",
        "compaction_started",
        "compacted",
        "compaction_failed",
        "session_update",
        "tool_result",
        "turn_ended",
        "titled",
        "files_changed",
        "memory_changed",
        "input_requested",
        "question_answered",
        "secret_answered",
        "secrets_changed",
        "imported",
        "model_changed",
    ];

    pub fn as_message(&self) -> Self {
        let attachments = match self {
            Self::UserMessage { attachments, .. } | Self::QueuedMessage { attachments, .. } => {
                attachments.clone()
            }
            _ => vec![],
        };
        Self::UserMessage {
            text: self.input().expect("an input"),
            via: None,
            attachments,
        }
    }

    /// An input's text, as the model reads it: a user's message, a session update, or an answer
    /// to a secret's request; `None` for anything else.
    pub fn input(&self) -> Option<String> {
        match self {
            Event::UserMessage { text, .. } | Event::QueuedMessage { text, .. } => {
                Some(text.clone())
            }
            Event::SessionUpdate {
                session,
                offset,
                update,
                reply,
            } => {
                let what = match update {
                    Update::TurnEnded { reason } => match reason {
                        TurnEndReason::Completed => "its turn completed".to_string(),
                        TurnEndReason::Aborted => "its turn was interrupted".to_string(),
                        TurnEndReason::Failed => "its turn failed".to_string(),
                    },
                    Update::PlayerFailed { error } => format!("its player failed: {error}"),
                    Update::PlayerDetached => "it was stopped".to_string(),
                };
                let reply = match reply {
                    Some(r) => format!("\n\nIts last reply:\n{r}"),
                    None => String::new(),
                };
                Some(format!(
                    "<session_update session=\"{session}\" offset=\"{offset}\">{what}.{reply}</session_update>"
                ))
            }
            Event::QuestionAnswered { text, .. } => Some(text.clone()),
            Event::SecretAnswered {
                session,
                name,
                provided,
                ..
            } => Some(format!(
                "<secret_answer session=\"{session}\" name=\"{name}\">{}</secret_answer>",
                if *provided { "provided" } else { "declined" }
            )),
            _ => None,
        }
    }

    /// Its `kind`, as the log stores it.
    pub fn kind(&self) -> String {
        match serde_json::to_value(self) {
            Ok(Value::Object(v)) => match v.get("kind") {
                Some(Value::String(k)) => k.clone(),
                _ => unreachable!("events are tagged"),
            },
            _ => unreachable!("events serialize to objects"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_are_every_events_and_postgres_grants_them() {
        // one of each, by a match that breaks when a variant comes
        let one = |e: &Event| match e {
            Event::PlayerAttached { .. }
            | Event::PlayerDetached { .. }
            | Event::PlayerFailed { .. }
            | Event::WorkspaceReady { .. }
            | Event::WorkspaceRestored { .. }
            | Event::Checkpoint { .. }
            | Event::CheckpointFailed { .. }
            | Event::UserMessage { .. }
            | Event::QueuedMessage { .. }
            | Event::QueueChange { .. }
            | Event::QueueApplied { .. }
            | Event::UserInterrupt { .. }
            | Event::TurnStarted { .. }
            | Event::Steered { .. }
            | Event::ModelDelta { .. }
            | Event::AssistantMessage { .. }
            | Event::ModelCancelled
            | Event::Error { .. }
            | Event::CompactionStarted
            | Event::Compacted { .. }
            | Event::CompactionFailed { .. }
            | Event::SessionUpdate { .. }
            | Event::ToolResult { .. }
            | Event::TurnEnded { .. }
            | Event::Titled { .. }
            | Event::FilesChanged { .. }
            | Event::MemoryChanged { .. }
            | Event::InputRequested { .. }
            | Event::QuestionAnswered { .. }
            | Event::SecretAnswered { .. }
            | Event::SecretsChanged { .. }
            | Event::Imported { .. }
            | Event::ModelChanged { .. } => e.kind(),
        };
        let s = String::new;
        let usage = Usage::default();
        let events = [
            Event::PlayerAttached {
                epoch: 1,
                version: None,
                environment: None,
                settings: None,
            },
            Event::PlayerDetached { epoch: 1 },
            Event::PlayerFailed {
                epoch: 1,
                error: s(),
            },
            Event::WorkspaceReady {
                source: None,
                head: None,
                recreated: false,
                files: None,
            },
            Event::WorkspaceRestored { snapshot: s() },
            Event::Checkpoint {
                turn: s(),
                snapshot: s(),
            },
            Event::CheckpointFailed {
                turn: s(),
                error: s(),
            },
            Event::UserMessage {
                text: s(),
                attachments: vec![],
                via: None,
            },
            Event::QueuedMessage {
                text: s(),
                attachments: vec![],
            },
            Event::QueueChange {
                input: s(),
                action: QueueAction::Cancel,
            },
            Event::QueueApplied { change: s() },
            Event::UserInterrupt { turn: s() },
            Event::TurnStarted { input: s() },
            Event::Steered { input: s() },
            Event::ModelDelta {
                delta: Delta::Usage(usage),
            },
            Event::AssistantMessage {
                content: vec![],
                stop_reason: StopReason::EndTurn,
                usage,
                call: None,
            },
            Event::ModelCancelled,
            Event::Error {
                message: s(),
                retry_in_ms: None,
                compact: false,
            },
            Event::CompactionStarted,
            Event::Compacted {
                summary: s(),
                first_kept: s(),
                usage,
                call: None,
            },
            Event::CompactionFailed { message: s() },
            Event::SessionUpdate {
                session: s(),
                offset: 0,
                update: Update::PlayerDetached,
                reply: None,
            },
            Event::ToolResult {
                call_id: s(),
                name: s(),
                content: s(),
                is_error: false,
                meta: Value::Null,
            },
            Event::TurnEnded {
                reason: TurnEndReason::Completed,
                interrupt: None,
            },
            Event::Titled {
                title: s(),
                description: s(),
                hold: false,
            },
            Event::FilesChanged {
                commit: s(),
                parent: None,
                part: 0,
                parts: 1,
                bundle: s(),
            },
            Event::MemoryChanged {
                commit: s(),
                parent: None,
                part: 0,
                parts: 1,
                bundle: s(),
            },
            Event::InputRequested { call: s() },
            Event::QuestionAnswered {
                call: s(),
                text: s(),
            },
            Event::SecretAnswered {
                session: s(),
                name: s(),
                provided: true,
                call: s(),
            },
            Event::SecretsChanged { names: vec![] },
            Event::Imported {
                from: s(),
                session: s(),
                cwd: s(),
                first: s(),
                last: s(),
            },
            Event::ModelChanged {
                settings: control::SessionSpec::default().settings(),
            },
        ];
        let kinds: Vec<String> = events.iter().map(one).collect();
        assert_eq!(kinds, Event::KINDS);
        let schema = include_str!("../../db/postgres/schema/dirigent.hcl");
        for k in Event::KINDS {
            assert!(
                schema.contains(&format!("'{k}'")),
                "db/postgres/schema/dirigent.hcl's grant_insert_kinds misses {k}"
            );
        }
    }

    #[test]
    fn a_session_update_reads_as_an_input() {
        let ev = Event::SessionUpdate {
            session: "s1".into(),
            offset: 7,
            update: Update::TurnEnded {
                reason: TurnEndReason::Completed,
            },
            reply: Some("done".into()),
        };
        assert_eq!(
            ev.input().unwrap(),
            "<session_update session=\"s1\" offset=\"7\">its turn completed.\n\nIts last reply:\ndone</session_update>"
        );
        let wire = serde_json::to_value(&ev).unwrap();
        assert_eq!(
            wire["data"]["update"],
            serde_json::json!({"what": "turn_ended", "reason": "completed"})
        );
        assert_eq!(serde_json::from_value::<Event>(wire).unwrap(), ev);
    }

    #[test]
    fn a_title_holds_only_when_it_says_so() {
        let named = |hold| Event::Titled {
            title: "Fix login".into(),
            description: "Makes the test pass.".into(),
            hold,
        };
        let wire = serde_json::to_value(named(false)).unwrap();
        assert_eq!(
            wire,
            serde_json::json!({"kind": "titled", "data": {"title": "Fix login", "description": "Makes the test pass."}})
        );
        assert_eq!(serde_json::from_value::<Event>(wire).unwrap(), named(false));
        let held = serde_json::json!({"kind": "titled", "data": {"title": "Fix login", "description": "Makes the test pass.", "hold": true}});
        assert_eq!(serde_json::from_value::<Event>(held).unwrap(), named(true));
    }

    #[test]
    fn an_answer_to_a_request_for_a_secret_is_an_input_without_its_value() {
        let answer = |provided| Event::SecretAnswered {
            session: "s1".into(),
            name: "GITHUB_TOKEN".into(),
            provided,
            call: "c1".into(),
        };
        assert_eq!(
            answer(true).input().unwrap(),
            "<secret_answer session=\"s1\" name=\"GITHUB_TOKEN\">provided</secret_answer>"
        );
        assert_eq!(
            answer(false).input().unwrap(),
            "<secret_answer session=\"s1\" name=\"GITHUB_TOKEN\">declined</secret_answer>"
        );
        let wire = serde_json::to_value(answer(true)).unwrap();
        assert_eq!(serde_json::from_value::<Event>(wire).unwrap(), answer(true));
        assert_eq!(Event::SecretsChanged { names: vec![] }.input(), None);
    }
}
