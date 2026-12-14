// A session's log as the UI reads it: rows of `session_events` (protocol/src/rows.rs), their
// events (protocol/src/lib.rs, `Event`), and the timeline they make.

import { settingsLine, type ModelSettings } from "./api.ts";
import { trackFile } from "./changes.ts";
import { Meter, type CallInfo, type Totals } from "./usage.ts";

/** One row of the log, as `LOG_QUERY` selects it. */
export interface EventRow {
  session_id: string;
  offset: string | number;
  partition: string | number;
  ts: string | Date;
  id: string;
  author: string;
  kind: string;
  /** The event's fields as JSON; empty for none. */
  data: string;
}

/** The log without its streaming deltas or its workspace's files (`files_changed`, which `dirigent
 * sync` reads), in order: `protocol/src/rows.rs`'s `LOG_QUERY`, from offset `from` on (the chat
 * shows the latest turns, `logStart`). */
export const LOG_QUERY =
  "select session_id, offset, partition, ts, id, author, kind, data " +
  "from session_events where session_id = {session:UUID} " +
  "and kind not in ('model_delta', 'files_changed', 'memory_changed') and offset >= {from:UInt64} order by offset";

/** The log's rows from `from` to before `to`: earlier turns, which never change. */
export const EARLIER_QUERY =
  "select session_id, offset, partition, ts, id, author, kind, data " +
  "from session_events where session_id = {session:UUID} " +
  "and kind not in ('model_delta', 'files_changed', 'memory_changed') and offset >= {from:UInt64} and offset < {to:UInt64} order by offset";

/** Where the session's turns ended: the chat's pages of the log start after them. */
export const TURN_ENDS_QUERY =
  "select offset from session_events where session_id = {session:UUID} and kind = 'turn_ended' order by offset";

/** The session's players as they attached, the whole log's: the one holding it may have come
 * before the turns the chat shows. */
export const ATTACHED_QUERY =
  "select session_id, offset, partition, ts, id, author, kind, data " +
  "from session_events where session_id = {session:UUID} and kind in ('player_attached','model_changed') order by offset";

/** How many turns the chat shows at first, and adds each time it's scrolled to the top. */
export const PAGE = 20;

/** Where the chat's rows start with `pages` pages of turns before the latest page, as offsets:
 * just after a turn ended, so a page has its turns whole; 0 for the log's start. `ends` are
 * where the session's turns ended, in order. */
export function logStart(ends: readonly number[], pages: number): number {
  const i = ends.length - 1 - PAGE * (pages + 1);
  return i < 0 ? 0 : ends[i]! + 1;
}

export type ContentBlock =
  | { type: "text"; text: string }
  | { type: "thinking"; text: string }
  | { type: "tool_call"; id: string; name: string; input: unknown }
  | { type: "tool_result"; call_id: string; content: string; is_error?: boolean };

export interface Attachment {
  sha256: string;
  name: string;
  media_type: string;
  size: number;
  width?: number;
  height?: number;
  caption?: string;
}

export interface Usage {
  input: number;
  output: number;
  cache_read: number;
  cache_write: number;
}

export type Source = { git: { url: string; ref?: string } };

export type Event =
  | { kind: "player_attached"; data: { epoch: number; version?: string; environment?: string; settings?: ModelSettings } }
  /** The player took the session's new model, effort or provider, from its next call on. */
  | { kind: "model_changed"; data: { settings: ModelSettings } }
  | { kind: "player_detached"; data: { epoch: number } }
  | { kind: "player_failed"; data: { epoch: number; error: string } }
  | { kind: "workspace_ready"; data: { source?: Source; head?: string; recreated?: boolean; files?: string } }
  | { kind: "workspace_restored"; data: { snapshot: string } }
  | { kind: "checkpoint"; data: { turn: string; snapshot: string } }
  | { kind: "checkpoint_failed"; data: { turn: string; error: string } }
  | { kind: "user_message"; data: { text: string; via?: string; attachments?: Attachment[] } }
  | { kind: "queued_message"; data: { text: string; attachments?: Attachment[] } }
  | { kind: "queue_change"; data: QueueChange }
  | { kind: "queue_applied"; data: { change: string } }
  | {
      kind: "session_update";
      data: {
        session: string;
        offset: number;
        update:
          | { what: "turn_ended"; reason: "completed" | "aborted" | "failed" }
          | { what: "player_failed"; error: string }
          | { what: "player_detached" };
        reply?: string;
      };
    }
  | { kind: "user_interrupt"; data: { turn: string } }
  | { kind: "turn_started"; data: { input: string } }
  | { kind: "steered"; data: { input: string } }
  | {
      kind: "assistant_message";
      data: { content: ContentBlock[]; stop_reason: { reason: string; raw?: string }; usage: Usage; call?: CallInfo };
    }
  | { kind: "model_cancelled"; data?: undefined }
  | { kind: "error"; data: { message: string; retry_in_ms?: number; compact?: boolean } }
  | { kind: "compaction_started"; data?: undefined }
  | { kind: "compacted"; data: { summary: string; first_kept: string; usage: Usage; call?: CallInfo } }
  | { kind: "compaction_failed"; data: { message: string } }
  | {
      kind: "tool_result";
      data: { call_id: string; name: string; content: string; is_error: boolean; meta?: unknown };
    }
  | { kind: "turn_ended"; data: { reason: "completed" | "aborted" | "failed"; interrupt?: string } }
  | { kind: "titled"; data: Named }
  | { kind: "input_requested"; data: { call: string } }
  | { kind: "question_answered"; data: { call: string; text: string } }
  /** The owner's answer to a secret request: never the value. */
  | { kind: "secret_answered"; data: { session: string; name: string; provided: boolean; call: string } }
  | { kind: "secrets_changed"; data: { names: string[] } }
  /** The conversation before it was another agent's session (`from`), which worked in `cwd` from
   * `first` to `last`: its rows have the time it was imported. */
  | { kind: "imported"; data: { from: string; session: string; cwd: string; first: string; last: string } };

/** What a session is called and is about, by its player or (`hold`ing it) its owner. */
export interface Named {
  title: string;
  description: string;
  hold?: boolean;
}

export interface Question {
  question: string;
  multiple?: boolean;
  options?: { label: string; description?: string; recommended?: boolean }[];
}

/** One thing the timeline shows. `key` is stable across updates (row ids, call ids). */
export type Item =
  /** `queued` until a turn takes it; `via`, the dirigent session that wrote it as its author. */
  | { t: "user"; key: string; author: string; ts: string | Date; text: string; queued: boolean; via?: string; attachments?: Attachment[] }
  | { t: "shared"; key: string; attachments: Attachment[] }
  /** What happened in a session a dirigent directs: an input of its, as a message is. */
  | { t: "update"; key: string; session: string; what: string; reply?: string; queued: boolean }
  | { t: "text"; key: string; text: string }
  | { t: "thinking"; key: string; text: string }
  /** A tool call with its result, once there is one. */
  | { t: "tool"; key: string; name: string; input: unknown; before?: string; result?: { content: string; isError: boolean; attachments?: Attachment[] } }
  | { t: "question"; key: string; questions: Question[]; requestId?: string; answered?: boolean; result?: { content: string; isError: boolean } }
  /** A secret for this session or one the dirigent directs. */
  | {
      t: "request";
      key: string;
      session: string;
      name: string;
      why: string;
      requestId?: string;
      result?: { content: string; isError: boolean; awaitRequest?: boolean };
      answer?: "provided" | "declined";
    }
  | { t: "turn"; key: string; reason: string; interrupted: boolean; usage: Totals }
  /** Anything else: `dim` for the player's own doings, `mark` for what the conversation should show
   * too, `error` for failures. */
  | { t: "note"; key: string; kind: string; tone: Tone; text: string; detail?: string; markdown?: boolean };

export type Tone = "dim" | "mark" | "error";

export type QueueChange = { input: string } & ({ action: "edit"; text: string } | { action: "cancel" | "steer" });
export type Queued = Extract<Item, { t: "user" }>;

export interface Timeline {
  queue: Queued[];
  items: Item[];
  /** The turn running (its `turn_started`'s id), if one is. */
  openTurn?: string;
  compactingSince?: number;
  meter: Meter;
}

export function parse(row: EventRow): Event {
  return { kind: row.kind, data: row.data ? JSON.parse(row.data) : undefined } as Event;
}

/** How much of the log the chat shows (the user's setting): the `conversation` alone (messages,
 * replies, tools, turns, errors); its `activity` too, the player's own doings; or `all` its events,
 * each with its JSON. */
export type Shown = "conversation" | "activity" | "all";

/** Events shown as their own items, not notes: under `all`, each gets a note of its own too. */
/** The agents sessions are imported from, by their names in `imported`. */
const AGENTS: Record<string, string> = { "claude-code": "Claude Code", codex: "Codex" };

const ITEMS = new Set(["queued_message", "queue_change", "queue_applied", "user_message", "question_answered", "session_update", "turn_started", "steered", "user_interrupt", "assistant_message", "tool_result", "turn_ended"]);

/** The log's rows, in order, as a timeline, `shown` as much of it as the user wants. */
export function timeline(rows: readonly EventRow[], shown: Shown = "activity", prior?: Meter, earlierQueue: readonly EventRow[] = []): Timeline {
  const meter = new Meter(prior);
  const items: Item[] = [];
  const users = new Map<string, { queued: boolean }>();
  const queue = new Map<string, Queued>();
  const changes = new Map<string, QueueChange>();
  function take(input: string) {
    const queued = queue.get(input);
    if (queued) {
      queue.delete(input);
      items.push({ ...queued, queued: false });
    } else taken(users, input);
  }
  const tools = new Map<string, Extract<Item, { t: "tool" }>>();
  const filesSeen = new Map<string, () => string | undefined>();
  type Input = Extract<Item, { t: "request" | "question" }>;
  const requests = new Map<string, Input>();
  const byRequest = new Map<string, Input>();
  let openTurn: string | undefined;
  let compactingSince: number | undefined;

  // the model, effort and provider the log last said, as a line
  let settings: string | undefined;
  const note = (row: EventRow, tone: Tone, text: string, detail?: string) => {
    if (tone === "dim" && shown === "conversation") return;
    if (shown === "all") detail = [detail, raw(row)].filter(Boolean).join("\n\n");
    const markdown = shown !== "all" && tone === "dim" && (row.kind === "compacted" || row.kind === "titled");
    items.push({ t: "note", key: row.id, kind: row.kind, tone, text, detail, ...(markdown && { markdown }) });
  };

  for (const row of earlierQueue.length ? [...earlierQueue, ...rows] : rows) {
    const earlier = earlierQueue.length > 0 && (!rows.length || Number(row.offset) < Number(rows[0]!.offset));
    if (!earlier && shown === "all" && ITEMS.has(row.kind))
      items.push({ t: "note", key: `${row.id}:event`, kind: row.kind, tone: "dim", text: `${row.kind} · ${subject(row.author)}`, detail: raw(row) });
    let e: Event;
    try {
      e = parse(row);
    } catch {
      note(row, "error", `unreadable ${row.kind} event`, row.data);
      continue;
    }
    if (earlier && (e.kind === "turn_started" || e.kind === "steered")) {
      queue.delete(e.data.input);
      continue;
    }
    meter.observe(e);
    if (e.kind === "player_attached" || e.kind === "workspace_ready" || e.kind === "workspace_restored") filesSeen.clear();
    switch (e.kind) {
      case "input_requested": {
        const request = requests.get(e.data.call);
        if (request?.result && !request.result.isError) {
          request.requestId = row.id;
          request.key = row.id;
          byRequest.set(row.id, request);
        }
        if (shown === "all") note(row, "dim", "Input requested");
        break;
      }
      case "queued_message":
        queue.set(row.id, { t: "user", key: row.id, author: row.author, ts: row.ts, text: e.data.text,
          attachments: e.data.attachments, queued: true });
        break;
      case "queue_change":
        changes.set(row.id, e.data);
        break;
      case "queue_applied": {
        const change = changes.get(e.data.change);
        if (!change) break;
        const message = queue.get(change.input);
        if (message && change.action === "edit") message.text = change.text;
        if (change.action === "cancel") queue.delete(change.input);
        break;
      }
      case "question_answered":
      case "user_message": {
        if (e.kind === "question_answered") {
          const q = byRequest.get(e.data.call);
          if (q?.t === "question") q.answered = true;
        }
        const user: Extract<Item, { t: "user" }> = {
          t: "user",
          key: row.id,
          author: row.author,
          ts: row.ts,
          text: e.data.text,
          queued: true,
          ...(e.kind === "user_message" && e.data.via ? { via: e.data.via } : {}),
          ...(e.kind === "user_message" && e.data.attachments ? { attachments: e.data.attachments } : {}),
        };
        users.set(row.id, user);
        items.push(user);
        break;
      }
      case "session_update": {
        const u = e.data.update;
        const what =
          u.what === "turn_ended"
            ? `turn ${u.reason}`
            : u.what === "player_failed"
              ? `player failed: ${u.error}`
              : "stopped";
        const update: Extract<Item, { t: "update" }> = {
          t: "update",
          key: row.id,
          session: e.data.session,
          what,
          queued: true,
          ...(e.data.reply ? { reply: e.data.reply } : {}),
        };
        users.set(row.id, update);
        items.push(update);
        break;
      }
      case "turn_started":
        openTurn = row.id;
        compactingSince = undefined;
        take(e.data.input);
        break;
      case "steered":
        take(e.data.input);
        break;
      case "user_interrupt":
        break;
      case "assistant_message":
        e.data.content.forEach((b, i) => {
          const key = `${row.id}:${i}`;
          if (b.type === "text" && b.text) items.push({ t: "text", key, text: b.text });
          else if (b.type === "thinking" && b.text) items.push({ t: "thinking", key, text: b.text });
          else if (b.type === "tool_call" && (b.name === "request_secret" || b.name === "ask_user")) {
            const input = (b.input ?? {}) as Record<string, unknown>;
            const field = (k: string) => typeof input[k] === "string" ? input[k] : "";
            const request: Input = b.name === "ask_user"
              ? { t: "question", key, questions: Array.isArray(input.questions) ? input.questions : [] }
              : { t: "request", key: b.id, session: field("session") || row.session_id, name: field("name"), why: field("why") };
            requests.set(b.id, request);
            items.push(request);
          } else if (b.type === "tool_call") {
            requests.delete(b.id);
            const tool = { t: "tool", key, name: b.name, input: b.input } as Extract<Item, { t: "tool" }>;
            tools.set(b.id, tool);
            items.push(tool);
          }
        });
        break;
      case "tool_result": {
        const files = (e.data.meta as { attachments?: Attachment[] } | null)?.attachments;
        const attachments = e.data.is_error || !Array.isArray(files) ? [] : files;
        const result = {
          content: e.data.content, isError: e.data.is_error,
          ...((e.data.meta as { await_request?: boolean } | null)?.await_request ? { awaitRequest: true } : {}),
          ...(attachments.length && e.data.name !== "ShareFile" ? { attachments } : {}),
        };
        const request = requests.get(e.data.call_id);
        const tool = tools.get(e.data.call_id);
        if (request) request.result = result;
        else if (tool) {
          tool.result = result;
          trackFile(filesSeen, tool, e.data.meta);
        } else items.push({ t: "tool", key: e.data.call_id, name: e.data.name, input: undefined, result });
        if (e.data.name === "ShareFile" && attachments.length) items.push({ t: "shared", key: `shared:${row.id}`, attachments });
        break;
      }
      case "turn_ended":
        items.push({
          t: "turn",
          key: row.id,
          reason: e.data.reason,
          interrupted: e.data.interrupt !== undefined,
          usage: meter.turn,
        });
        openTurn = undefined;
        break;
      case "model_cancelled":
        compactingSince = undefined;
        note(row, "dim", "model call cancelled");
        break;
      case "error":
        if (e.data.retry_in_ms !== undefined)
          note(row, "dim", `model error, retrying in ${(e.data.retry_in_ms / 1000).toFixed(1)}s`, e.data.message);
        else if (e.data.compact) note(row, "dim", "context too long, compacting", e.data.message);
        else note(row, "error", `model error: ${e.data.message}`);
        break;
      case "compaction_started":
        compactingSince = millis(row.ts);
        if (shown === "all") note(row, "dim", "compaction started");
        break;
      case "compacted":
        compactingSince = undefined;
        note(row, "dim", "context compacted", e.data.summary);
        break;
      case "compaction_failed":
        compactingSince = undefined;
        note(row, "error", `compaction failed: ${e.data.message}`);
        break;
      case "player_attached":
        compactingSince = undefined;
        note(
          row,
          "dim",
          `${subject(row.author)} attached${e.data.environment ? ` on ${e.data.environment}` : ""} (epoch ${e.data.epoch}${e.data.version ? `, ${e.data.version}` : ""})`,
        );
        if (e.data.settings) {
          // switched while it was idle: its new player runs what it was switched to
          const now = settingsLine(e.data.settings);
          if (settings !== undefined && now !== settings) note({ ...row, id: `${row.id}:settings` }, "mark", `now ${now}`);
          settings = now;
        }
        break;
      case "model_changed":
        settings = settingsLine(e.data.settings);
        note(row, "mark", `switched to ${settings}`);
        break;
      case "player_detached":
        note(row, "dim", `${subject(row.author)} detached (epoch ${e.data.epoch})`);
        // a stopped player's open turn won't end
        openTurn = undefined;
        break;
      case "player_failed":
        note(row, "error", `player failed: ${e.data.error}`);
        openTurn = undefined;
        break;
      case "workspace_ready": {
        const from = e.data.source ? `${e.data.source.git.url}${e.data.source.git.ref ? `@${e.data.source.git.ref}` : ""}` : "empty";
        const head = e.data.head ? ` at ${e.data.head.slice(0, 12)}` : "";
        if (e.data.recreated && e.data.files) note(row, "dim", `workspace made again, with the session's files: ${from}${head}`);
        else note(row, e.data.recreated ? "error" : "dim", `workspace ${e.data.recreated ? "recreated (changes lost)" : "ready"}: ${from}${head}`);
        break;
      }
      case "workspace_restored":
        note(row, "dim", `workspace restored from ${e.data.snapshot.slice(0, 12)}`);
        break;
      case "checkpoint":
        note(row, "dim", `checkpoint ${e.data.snapshot.slice(0, 12)}`);
        break;
      case "checkpoint_failed":
        note(row, "error", `checkpoint failed: ${e.data.error}`);
        break;
      case "titled":
        note(row, "dim", `${e.data.hold ? "renamed" : "titled"}: ${e.data.title}`, e.data.description);
        break;
      case "secret_answered": {
        const request = byRequest.get(e.data.call) ?? requests.get(e.data.call);
        if (request?.t === "request" && request.name === e.data.name && request.session === e.data.session)
          request.answer = e.data.provided ? "provided" : "declined";
        note(row, "dim", `${e.data.provided ? "provided" : "declined"}: ${e.data.name}`);
        break;
      }
      case "secrets_changed":
        note(row, "dim", `secrets: ${e.data.names.join(", ") || "none"}`);
        break;
      case "imported": {
        const from = AGENTS[e.data.from] ?? e.data.from;
        const day = (t: string) => t.slice(0, 10);
        const when = day(e.data.first) === day(e.data.last) ? day(e.data.first) : `${day(e.data.first)} to ${day(e.data.last)}`;
        note(row, "mark", `imported from ${from} · ${when}`, `Its session ${e.data.session}, in ${e.data.cwd}. The times above are the import's.`);
        break;
      }
      default:
        note(row, "dim", (e as { kind: string }).kind);
    }
  }
  return { items, queue: [...queue.values()], openTurn, meter, compactingSince: openTurn === undefined ? undefined : compactingSince };
}

/** What a starting session waits on before its turn: its machine (the player's VM, until it
 * attaches), its workspace (made, cloned or restored), or the turn to start for what's queued. */
export type Phase = "machine" | "workspace" | "turn";

export interface Startup {
  phase: Phase;
  label: string;
  /** Since when, as the log says, in milliseconds since the Unix epoch; for `machine`, it doesn't. */
  since?: number;
}

/** What the session waits on, as its log `rows` say, for the player of `epoch` that holds it
 * (none, the session's idle: it waits on nothing); `repo`, what its workspace is cloned from.
 * `before`: the player attached before `rows` start, a page of turns (`PAGE`) earlier, so it has
 * its workspace. */
export function startup(rows: readonly EventRow[], epoch: number | null, repo?: string, before = false): Startup | null {
  if (epoch === null) return null;
  let attached: number | undefined = before ? 0 : undefined;
  let workspace: number | undefined = before ? 0 : undefined;
  let checkpoint = false;
  let open = false;
  const queued = new Map<string, number>();
  for (const row of rows) {
    const e = parse(row);
    const at = millis(row.ts);
    switch (e.kind) {
      case "player_attached":
        // only the holder's: an earlier player's workspace isn't this one's
        attached = e.data.epoch === epoch ? at : undefined;
        workspace = undefined;
        break;
      case "workspace_ready":
      case "workspace_restored":
        workspace = at;
        break;
      case "checkpoint":
        checkpoint = true;
        break;
      case "user_message":
      case "question_answered":
      case "secret_answered":
      case "session_update":
        queued.set(row.id, at);
        break;
      case "turn_started":
        open = true;
        queued.delete(e.data.input);
        break;
      case "steered":
        queued.delete(e.data.input);
        break;
      case "turn_ended":
        open = false;
        break;
    }
  }
  if (attached === undefined) return { phase: "machine", label: "Starting a machine…" };
  if (workspace === undefined) {
    const label = checkpoint
      ? "Restoring the workspace from its checkpoint…"
      : repo
        ? `Cloning ${repo}…`
        : "Preparing the workspace…";
    return { phase: "workspace", label, since: attached };
  }
  if (open || queued.size === 0) return null;
  return { phase: "turn", label: "Starting the turn…", since: Math.max(workspace, Math.min(...queued.values())) };
}

function taken(users: Map<string, { queued: boolean }>, input: string) {
  const u = users.get(input);
  if (u) u.queued = false;
}

/** A subject, short: a player's id cut to its first part (`player:7f6bc753`). */
function subject(s: string): string {
  const m = /^(player:[0-9a-f]{8})-[0-9a-f-]+$/.exec(s);
  return m ? m[1]! : s;
}

/** The model call running's streaming pieces (`model_delta`, which `LOG_QUERY` leaves out): the
 * session's deltas after `after`, the offset of the log's last row before that call began
 * (`callStart`). */
export const DELTAS_QUERY =
  "select offset, id, data from session_events " +
  "where session_id = {session:UUID} and kind = 'model_delta' and offset > {after:UInt64} " +
  "order by offset";

export interface DeltaRow {
  offset: string | number;
  id: string;
  /** `{"delta": …}`: protocol/src/lib.rs, `Delta`. */
  data: string;
}

/** What ends a model call, or starts one: the deltas after the last of these are the running
 * call's (a retried call's start over after its error). */
const CALL_BOUNDARIES = new Set([
  "turn_started",
  "assistant_message",
  "model_cancelled",
  "error",
  "turn_ended",
  "player_attached",
]);

/** The offset the running model call's deltas come after. */
export function callStart(rows: readonly EventRow[]): number {
  for (let i = rows.length - 1; i >= 0; i--) {
    const row = rows[i]!;
    if (CALL_BOUNDARIES.has(row.kind)) return Number(row.offset);
  }
  return 0;
}

/** A block of the reply being written, as its deltas have it so far. */
export type Streamed =
  | { t: "text"; key: string; text: string }
  | { t: "thinking"; key: string; text: string }
  /** `input` as far as its arguments parse yet. */
  | { t: "tool"; key: string; name: string; input: unknown };

type Delta =
  | { type: "block_start"; index: number; block: { type: string; text?: string; name?: string; input?: unknown } }
  | { type: "text" | "thinking"; index: number; text: string }
  | { type: "tool_call_args"; index: number; json: string }
  | { type: string; index?: number };

/** The deltas, in order, as the blocks they make. */
export function streamed(rows: readonly DeltaRow[]): Streamed[] {
  const blocks: (Streamed | undefined)[] = [];
  for (const row of rows) {
    let d: Delta;
    try {
      d = JSON.parse(row.data).delta;
    } catch {
      continue;
    }
    const key = `stream:${d.index}`;
    if (d.type === "block_start" && "block" in d) {
      const b = d.block;
      blocks[d.index] =
        b.type === "text"
          ? { t: "text", key, text: b.text ?? "" }
          : b.type === "thinking"
            ? { t: "thinking", key, text: b.text ?? "" }
            : b.type === "tool_call"
              ? { t: "tool", key, name: b.name ?? "", input: b.input }
              : undefined;
    } else if ((d.type === "text" || d.type === "thinking") && "text" in d) {
      const b = blocks[d.index];
      if (b && b.t === d.type) b.text += d.text;
    } else if (d.type === "tool_call_args" && "json" in d) {
      const b = blocks[d.index];
      if (b?.t === "tool") {
        try {
          b.input = JSON.parse(d.json);
        } catch {
          // not whole yet: the last that parsed stays
        }
      }
    }
  }
  return blocks.filter((b): b is Streamed => b !== undefined);
}

/** Only handoffs and replies, not every session's messages and tool output. */
export const INPUT_QUERY = "select session_id, offset, id, kind, data from session_events where kind in ('input_requested', 'question_answered', 'secret_answered') order by offset";
export type InputRow = Pick<EventRow, "session_id" | "offset" | "id" | "kind" | "data">;

/** Oldest unanswered handoff per session, including sessions with no live player. */
export function pendingInputs(rows: readonly InputRow[]) {
  const pending = new Map<string, InputRow>();
  for (const row of rows) {
    if (row.kind === "input_requested") pending.set(`${row.session_id}:${row.id}`, row);
    else {
      try {
        pending.delete(`${row.session_id}:${JSON.parse(row.data).call}`);
      } catch { /* an unreadable answer can't settle a request */ }
    }
  }
  const oldest = new Map<string, number>();
  for (const row of pending.values()) if (!oldest.has(row.session_id)) oldest.set(row.session_id, Number(row.offset));
  return oldest;
}

/** Each session's latest event (its streaming deltas aside), of those the user may read: how
 * recently it was active. */
// a rename isn't activity: it doesn't move the session up the list
export const ACTIVITY_QUERY =
  "select session_id, max(ts) as last from session_events where kind not in ('model_delta', 'titled') group by session_id";

/** Every title the sessions had: a few each (chlive has no `argMax` to keep only the latest). */
export const TITLES_QUERY = "select session_id, offset, data from session_events where kind = 'titled'";

export interface TitleRow {
  session_id: string;
  offset: number;
  data: string;
}

/** Each session's latest title (a session's rows share a partition: the last has the highest
 * offset), leaving out any that doesn't read. */
export function titles(rows: TitleRow[]): Map<string, Named> {
  const latest = new Map<string, { offset: number; named: Named }>();
  for (const r of rows) {
    try {
      const named = JSON.parse(r.data) as Named;
      const seen = latest.get(r.session_id);
      if (named.title && (!seen || Number(r.offset) > seen.offset)) latest.set(r.session_id, { offset: Number(r.offset), named });
    } catch {
      // not a title
    }
  }
  return new Map([...latest].map(([id, { named }]) => [id, named]));
}

export interface ActivityRow {
  session_id: string;
  last: string | Date;
}

/** A row's timestamp (the client's parsed one, or ClickHouse's DateTime64 text, UTC) in
 * milliseconds since the Unix epoch; NaN if it isn't one. */
export function millis(ts: string | Date): number {
  return ts instanceof Date ? ts.getTime() : Date.parse(ts.includes("T") ? ts : `${ts.replace(" ", "T")}Z`);
}

/** A row as `all` shows it: when, by whom, and its data as indented JSON. */
function raw(row: EventRow): string {
  let data = row.data;
  try {
    data = row.data ? JSON.stringify(JSON.parse(row.data), null, 2) : "";
  } catch {
    // shown as it came
  }
  return [`${row.kind} at ${String(row.ts)} by ${row.author}`, data].filter(Boolean).join("\n");
}

/** What the session's `epoch`th player (its holder's) said of itself as it attached: its version
 * and where it runs; nothing before it has. */
export function attached(rows: readonly EventRow[], epoch: number | null): { version?: string; environment?: string } | undefined {
  if (epoch === null) return undefined;
  for (let i = rows.length - 1; i >= 0; i--) {
    const row = rows[i]!;
    if (row.kind !== "player_attached") continue;
    const e = parse(row);
    if (e.kind === "player_attached" && e.data.epoch === epoch) return { version: e.data.version, environment: e.data.environment };
  }
  return undefined;
}

/** Whether the session's `epoch`th player (its holder's) attached before offset `start`, by the
 * `rows` of its attaching (`ATTACHED_QUERY`). */
export function attachedBefore(rows: readonly EventRow[], epoch: number | null, start: number): boolean {
  if (epoch === null) return false;
  return rows.some((row) => {
    const e = parse(row);
    return e.kind === "player_attached" && e.data.epoch === epoch && Number(row.offset) < start;
  });
}
