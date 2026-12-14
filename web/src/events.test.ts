import { expect, test } from "bun:test";

import { pendingInputs, attached, attachedBefore, callStart, logStart, PAGE, startup, streamed, timeline, titles, type EventRow } from "./events.ts";

let offset = 0;

test("queued messages join the transcript only when taken; only acknowledged edits and cancels count", () => {
  const rows = [row("a", "queued_message", { text: "later" }), row("b", "queued_message", { text: "second" }),
    row("edit", "queue_change", { input: "b", action: "edit", text: "first" }),
    row("cancel", "queue_change", { input: "a", action: "cancel" })];
  expect(timeline(rows).queue.map(m => m.text)).toEqual(["later", "second"]);
  rows.push(row("ack", "queue_applied", { change: "edit" }));
  expect(timeline(rows).items).toEqual([]);
  expect(timeline([...rows, row("race", "turn_started", { input: "a" })]).items[0]).toMatchObject({ text: "later" });
  rows.push(row("ack2", "queue_applied", { change: "cancel" }), row("s", "steered", { input: "b" }));
  expect(timeline(rows).queue).toEqual([]);
  expect(timeline(rows).items).toMatchObject([{ text: "first", queued: false }]);
  expect(timeline(rows.slice(-2), "activity", undefined, rows.slice(0, -2)).items).toEqual(timeline(rows).items);
  expect(timeline([], "activity", undefined, rows).items).toEqual([]);
});

test("questions and secrets stay pending independently across turns and player replacements", () => {
  const ask = (id: string, name: string, input: unknown) => [
    row(`m${id}`, "assistant_message", { content: [{ type: "tool_call", id: "mock-1", name, input }], usage: usage(1, 1) }),
    row(`r${id}`, "tool_result", { call_id: "mock-1", name, content: "Asked", is_error: false }),
    row(id, "input_requested", { call: "mock-1" }),
  ];
  const q = ask("q", "ask_user", { questions: [{ question: "Branch?" }] });
  const s = ask("s", "request_secret", { name: "TOKEN", why: "to publish" });
  const answer = row("reply", "question_answered", { call: "q", text: "Branch?\\nmain" }, "user:dev");
  const decline = row("decline", "secret_answered", { call: "s", name: "TOKEN", provided: false, session: s[0]!.session_id });
  const markers = [q[2]!, s[2]!];
  const session = s[0]!.session_id;
  expect(pendingInputs(markers).get(session)).toBe(Number(q[2]!.offset));
  expect(pendingInputs([...markers, { ...answer, session_id: "other" }]).get(session)).toBe(Number(q[2]!.offset));
  expect(pendingInputs([...markers, answer]).get(session)).toBe(Number(s[2]!.offset));
  expect(pendingInputs([...markers, answer, decline]).size).toBe(0);
  const { items } = timeline([...q, ...s, row("end", "turn_ended", { reason:"completed" }), answer, row("start", "turn_started", {input:"reply"}), decline]);
  expect(items[0]).toMatchObject({t:"question", requestId:"q", answered:true});
  expect(items[1]).toMatchObject({t:"request", session, answer:"declined"});
  expect(items.find(i=>i.t === "user")).toMatchObject({text:"Branch?\\nmain", queued:false});
});

test("inspections stay in tools, only successful shares surface in chat", () => {
  const attachments = [{ sha256: "a".repeat(64), name: "example.png", media_type: "image/png", size: 12 }];
  const result = (name: string, call_id: string, is_error = false) =>
    row(call_id, "tool_result", { name, call_id, content: "ok", is_error, meta: { attachments } });
  const { items } = timeline([
    row("u", "user_message", { text: "", attachments }), result("Read", "r"),
    result("ShareFile", "x", true), result("ShareFile", "s"),
  ], "conversation");
  expect(items[0]).toMatchObject({ t: "user", attachments });
  expect(items[1]).toMatchObject({ t: "tool", result: { attachments } });
  expect(items.filter(i => i.t === "shared")).toEqual([{ t: "shared", key: "shared:s", attachments }]);
});
function row(id: string, kind: string, data?: unknown, author = "player:p"): EventRow {
  return {
    session_id: "s",
    offset: offset++,
    partition: 0,
    ts: "2026-11-03 12:00:00.000",
    id,
    author,
    kind,
    data: data === undefined ? "" : JSON.stringify(data),
  };
}

const usage = (input: number, output: number) => ({ input, output, cache_read: 0, cache_write: 0 });

test("compaction is live across retries, not a permanent activity entry", () => {
  const rows = [
    row("t", "turn_started", { input: "m" }),
    row("c", "compaction_started"),
    row("retry", "error", { message: "busy", retry_in_ms: 1000 }),
  ];
  rows[1]!.ts = new Date(12345);
  expect(timeline(rows).compactingSince).toBe(12345);
  expect(timeline(rows, "conversation").compactingSince).toBe(12345);
  expect(timeline(rows).items.some(item => item.key === "c")).toBe(false);
  const done = row("done", "compacted", { summary: "shorter", first_kept: "m", usage: usage(5, 1) });
  expect(timeline([...rows, done]).items.at(-1)).toMatchObject({ text: "context compacted", detail: "shorter", markdown: true });
  expect(timeline([...rows, done], "all").items.at(-1)).not.toHaveProperty("markdown");
  for (const end of [done, row("f", "compaction_failed", { message: "failed" }), row("cancel", "model_cancelled"),
    row("end", "turn_ended", { reason: "aborted" }), row("stop", "player_detached", { epoch: 1 }),
    row("fail", "player_failed", { epoch: 1, error: "lost" }), row("next", "turn_started", { input: "m2" })]) {
    expect(timeline([...rows, end]).compactingSince).toBeUndefined();
  }
});

test("file comparisons respect workspace boundaries and distinct calls with reused IDs", () => {
  const write = (id: string, created: boolean) => [
    row(id, "assistant_message", {
      content: [{ type: "tool_call", id: "c", name: "Write", input: { file_path: "file", content: id } }], usage: usage(1, 1),
    }),
    row(`r${id}`, "tool_result", { call_id: "c", name: "Write", content: "ok", is_error: false, meta: { created } }),
  ];
  const { items } = timeline([...write("one", true), ...write("two", false), row("p", "player_attached", { epoch: 2 }), ...write("three", false)]);
  const tools = items.filter(i => i.t === "tool");
  expect(tools.map(t => t.before)).toEqual(["", "one", undefined]);
  expect(new Set(tools.map(t => t.key)).size).toBe(3);
});

test("a tool call is shown with its result, and the turn ends with its usage", () => {
  const t = timeline([
    row("m", "user_message", { text: "list" }, "user:dev"),
    row("t", "turn_started", { input: "m" }),
    row("a1", "assistant_message", {
      content: [
        { type: "thinking", text: "hm" },
        { type: "tool_call", id: "c", name: "bash", input: { command: "ls" } },
      ],
      stop_reason: { reason: "tool_use" },
      usage: usage(10, 2),
    }),
    row("r", "tool_result", { call_id: "c", name: "bash", content: "a\nb", is_error: false }),
    row("a2", "assistant_message", {
      content: [{ type: "text", text: "two files" }],
      stop_reason: { reason: "end_turn" },
      usage: usage(20, 3),
    }),
    row("e", "turn_ended", { reason: "completed" }),
  ]);
  expect(t.openTurn).toBeUndefined();
  expect(t.items.map((i) => i.t)).toEqual(["user", "thinking", "tool", "text", "turn"]);
  expect(t.items[0]).toMatchObject({ author: "user:dev", text: "list", queued: false });
  expect(t.items[2]).toMatchObject({ name: "bash", input: { command: "ls" }, result: { content: "a\nb", isError: false } });
  expect(t.items[4]).toMatchObject({ reason: "completed", interrupted: false, usage: usage(30, 5) });
});

test("a turn without its end is open, and its tool call waits; a message no turn took is queued", () => {
  const t = timeline([
    row("m", "user_message", { text: "go" }, "user:dev"),
    row("t", "turn_started", { input: "m" }),
    row("a", "assistant_message", {
      content: [{ type: "tool_call", id: "c", name: "bash", input: { command: "sleep 9" } }],
      stop_reason: { reason: "tool_use" },
      usage: usage(1, 1),
    }),
    row("m2", "user_message", { text: "and then" }, "user:dev"),
  ]);
  expect(t.openTurn).toBe("t");
  expect(t.items[1]).toMatchObject({ t: "tool", name: "bash" });
  expect(t.items[1]).not.toHaveProperty("result");
  expect(t.items[2]).toMatchObject({ t: "user", queued: true });
});

test("an interrupted turn says so; a detached player's turn isn't open", () => {
  const t = timeline([
    row("m", "user_message", { text: "go" }, "user:dev"),
    row("t", "turn_started", { input: "m" }),
    row("i", "user_interrupt", { turn: "t" }, "user:dev"),
    row("c", "model_cancelled"),
    row("e", "turn_ended", { reason: "aborted", interrupt: "i" }),
    row("m2", "user_message", { text: "again" }, "user:dev"),
    row("t2", "turn_started", { input: "m2" }),
    row("d", "player_detached", { epoch: 2 }),
  ]);
  expect(t.items.find((i) => i.t === "turn")).toMatchObject({ reason: "aborted", interrupted: true });
  expect(t.items.find((i) => i.key === "c")).toMatchObject({ t: "note", tone: "dim" });
  expect(t.openTurn).toBeUndefined();
});

test("failures are errors, and an unreadable row doesn't stop the rest", () => {
  const bad = { ...row("x", "user_message"), data: "{" };
  const t = timeline([bad, row("f", "player_failed", { epoch: 1, error: "no clone" })]);
  expect(t.items).toEqual([
    { t: "note", key: "x", kind: "user_message", tone: "error", text: "unreadable user_message event", detail: "{" },
    { t: "note", key: "f", kind: "player_failed", tone: "error", text: "player failed: no clone", detail: undefined },
  ]);
});

test("a dirigent's message says via whom, and a session update is an input a turn takes", () => {
  const t = timeline([
    row("m", "user_message", { text: "go", via: "d1" }, "user:dev"),
    row("u", "session_update", {
      session: "s2",
      offset: 9,
      update: { what: "turn_ended", reason: "completed" },
      reply: "done",
    }),
    row("u2", "session_update", { session: "s2", offset: 12, update: { what: "player_detached" } }),
    row("t", "turn_started", { input: "u" }),
  ]);
  expect(t.items[0]).toMatchObject({ t: "user", via: "d1", queued: true });
  expect(t.items[1]).toMatchObject({ t: "update", session: "s2", what: "turn completed", reply: "done", queued: false });
  expect(t.items[2]).toMatchObject({ t: "update", what: "stopped", queued: true });
});

test("deltas make the reply being written; its call starts after the last boundary", () => {
  const d = (delta: unknown, offset: number) => ({ offset, id: `d${offset}`, data: JSON.stringify({ delta }) });
  const blocks = streamed([
    d({ type: "block_start", index: 0, block: { type: "thinking", text: "" } }, 10),
    d({ type: "thinking", index: 0, text: "hm, " }, 11),
    d({ type: "thinking", index: 0, text: "ok" }, 12),
    d({ type: "block_start", index: 1, block: { type: "text", text: "" } }, 13),
    d({ type: "text", index: 1, text: "Hello " }, 14),
    d({ type: "text", index: 1, text: "there" }, 15),
    d({ type: "block_start", index: 2, block: { type: "tool_call", id: "c", name: "Bash", input: {} } }, 16),
    d({ type: "tool_call_args", index: 2, json: '{"command": "l' }, 17),
    d({ type: "tool_call_args", index: 2, json: '{"command": "ls"}' }, 18),
    d({ type: "usage", input: 1, output: 1, cache_read: 0, cache_write: 0 }, 19),
  ]);
  expect(blocks).toEqual([
    { t: "thinking", key: "stream:0", text: "hm, ok" },
    { t: "text", key: "stream:1", text: "Hello there" },
    { t: "tool", key: "stream:2", name: "Bash", input: { command: "ls" } },
  ]);

  offset = 0;
  const rows = [
    row("m", "user_message", { text: "hi" }, "user:dev"),
    row("t", "turn_started", { input: "m" }),
    row("u", "user_message", { text: "and" }, "user:dev"),
  ];
  expect(callStart(rows)).toBe(1);
});

test("the context is the last model call's input and output", () => {
  offset = 0;
  const call = (id: string, input: number, cached: number, output: number) =>
    row(id, "assistant_message", {
      content: [{ type: "text", text: "ok" }],
      stop_reason: { reason: "end_turn" },
      usage: { input, output, cache_read: cached, cache_write: 0 },
    });
  expect(timeline([]).meter.context).toBeUndefined();
  const rows = [call("a", 100, 0, 10), call("b", 20, 110, 5), row("e", "turn_ended", { reason: "completed" })];
  expect(timeline(rows).meter.context?.used).toBe(135);
  const { meter } = timeline([...rows, row("c", "compacted", { summary: "short", usage: usage(150, 5) })]);
  expect(meter.context).toBeUndefined();
  expect(meter.session).toMatchObject({ calls: 3, input: 270, output: 20, cache_read: 110, compactions: 1 });
});

test("a title is a note, a held one a rename, and the latest per session names it", () => {
  const t = timeline([
    row("n1", "titled", { title: "Fix login", description: "Makes it pass." }),
    row("n2", "titled", { title: "Mine", description: "As I named it.", hold: true }, "user:dev"),
  ]);
  expect(t.items.map((i) => (i.t === "note" ? [i.text, i.detail] : i.t))).toEqual([
    ["titled: Fix login", "Makes it pass."],
    ["renamed: Mine", "As I named it."],
  ]);
  const named = titles([
    { session_id: "a", offset: 7, data: JSON.stringify({ title: "Mine", description: "As I named it.", hold: true }) },
    { session_id: "a", offset: 3, data: JSON.stringify({ title: "Fix login", description: "Makes it pass." }) },
    { session_id: "b", offset: 1, data: "not json" },
    { session_id: "c", offset: 2, data: JSON.stringify({ title: "", description: "untitled" }) },
  ]);
  expect([...named.keys()]).toEqual(["a"]);
  expect(named.get("a")?.hold).toBe(true);
});

test("a dirigent's request for a secret is a card its answer settles; a refused one says why", () => {
  const ask = (id: string, session: string) => ({
    type: "tool_call",
    id,
    name: "request_secret",
    input: { session, name: "GITHUB_TOKEN", why: "to push" },
  });
  const t = timeline([
    row("a", "assistant_message", {
      content: [ask("c1", "s1"), ask("c2", "s2")],
      stop_reason: { reason: "tool_use" },
      usage: usage(1, 1),
    }),
    row("r1", "tool_result", { call_id: "c1", name: "request_secret", content: "Asked", is_error: false }),
    row("r2", "tool_result", { call_id: "c2", name: "request_secret", content: "you only view it", is_error: true }),
    row("ans", "secret_answered", { session: "s1", name: "GITHUB_TOKEN", provided: true, call: "c1" }, "user:dev"),
    row("ch", "secrets_changed", { names: ["GITHUB_TOKEN", "NPM_TOKEN"] }),
  ]);
  const requests = t.items.filter((i) => i.t === "request");
  expect(requests).toEqual([
    {
      t: "request",
      key: "c1",
      session: "s1",
      name: "GITHUB_TOKEN",
      why: "to push",
      result: { content: "Asked", isError: false },
      answer: "provided",
    },
    {
      t: "request",
      key: "c2",
      session: "s2",
      name: "GITHUB_TOKEN",
      why: "to push",
      result: { content: "you only view it", isError: true },
    },
  ]);
  const notes = t.items.flatMap((i) => (i.t === "note" ? [i.text] : []));
  expect(notes).toEqual(["provided: GITHUB_TOKEN", "secrets: GITHUB_TOKEN, NPM_TOKEN"]);
  // not a tool step
  expect(t.items.some((i) => i.t === "tool")).toBe(false);
});

test("a switch of model is a note, live or between players", () => {
  const claude = { model: "claude-sonnet-5", effort: "high", provider: "anthropic" };
  const gpt = { model: "gpt-5.5", effort: null, provider: "chatgpt" };
  const t = timeline([
    row("a1", "player_attached", { epoch: 1, settings: claude }),
    row("s", "model_changed", { settings: gpt }),
    row("d", "player_detached", { epoch: 1 }),
    row("a2", "player_attached", { epoch: 2, settings: gpt }),
    row("a3", "player_attached", { epoch: 3, settings: claude }),
  ]);
  const marks = t.items.flatMap((i) => (i.t === "note" && i.tone === "mark" ? [i.text] : []));
  expect(marks).toEqual([
    "switched to gpt-5.5 · no thinking, on a ChatGPT plan",
    "now claude-sonnet-5 · high",
  ]);
  const keys = t.items.map((i) => i.key);
  expect(new Set(keys).size).toBe(keys.length);
});

test("a starting session waits on its machine, its workspace, then the turn", () => {
  const asked = [row("m", "user_message", { text: "go" }, "user:dev")];
  // control holds the lease for epoch 2's player, which hasn't attached
  expect(startup(asked, 2)?.phase).toBe("machine");
  const attached = [...asked, row("a", "player_attached", { epoch: 2 })];
  expect(startup(attached, 2)?.phase).toBe("workspace");
  expect(startup(attached, 2, "o/r")?.label).toBe("Cloning o/r…");
  expect(startup(attached, 2)?.label).toBe("Preparing the workspace…");
  const ready = [...attached, row("w", "workspace_ready", {})];
  expect(startup(ready, 2)?.phase).toBe("turn");
  // the turn takes it: the timeline's own "Working…" from there
  expect(startup([...ready, row("t", "turn_started", { input: "m" })], 2)).toBeNull();
  // idle, it waits on nothing
  expect(startup(ready, null)).toBeNull();
});

test("a session with a checkpoint restores its workspace, and an earlier player's is no one's", () => {
  const log = [
    row("a1", "player_attached", { epoch: 1 }),
    row("w1", "workspace_ready", {}),
    row("m", "user_message", { text: "go" }, "user:dev"),
    row("t", "turn_started", { input: "m" }),
    row("e", "turn_ended", { reason: "completed" }),
    row("c", "checkpoint", { turn: "t", snapshot: "k" }),
    row("d", "player_detached", { epoch: 1 }),
  ];
  expect(startup(log, 2)?.phase).toBe("machine");
  const back = [...log, row("a2", "player_attached", { epoch: 2 })];
  expect(startup(back, 2)?.label).toBe("Restoring the workspace from its checkpoint…");
  // nothing queued once it's restored: waiting for a message, not starting
  expect(startup([...back, row("r", "workspace_restored", { snapshot: "k" })], 2)).toBeNull();
});

test("the chat shows the conversation alone, its activity too, or all its events", () => {
  const rows = [
    row("p", "player_attached", { epoch: 1 }),
    row("m", "user_message", { text: "hi" }, "user:dev"),
    row("t", "turn_started", { input: "m" }),
    row("a", "assistant_message", { content: [{ type: "text", text: "hello" }], stop_reason: { reason: "end_turn" }, usage: usage(1, 1) }),
    row("e", "turn_ended", { reason: "completed" }),
    row("k", "checkpoint", { turn: "t", snapshot: "abcdef0123456789" }),
    row("f", "checkpoint_failed", { error: "no S3" }),
  ];
  const kinds = (shown: Parameters<typeof timeline>[1]) => timeline(rows, shown).items.map((i) => (i.t === "note" ? `note:${i.kind}` : i.t));
  // errors stay in the conversation; the player's doings don't
  expect(kinds("conversation")).toEqual(["user", "text", "turn", "note:checkpoint_failed"]);
  expect(kinds("activity")).toEqual(["note:player_attached", "user", "text", "turn", "note:checkpoint", "note:checkpoint_failed"]);
  expect(kinds(undefined)).toEqual(kinds("activity"));
  // every event, each with its JSON
  const all = timeline(rows, "all").items;
  expect(all.map((i) => (i.t === "note" ? `note:${i.kind}` : i.t))).toEqual([
    "note:player_attached",
    "note:user_message",
    "user",
    "note:turn_started",
    "note:assistant_message",
    "text",
    "note:turn_ended",
    "turn",
    "note:checkpoint",
    "note:checkpoint_failed",
  ]);
  const started = all.find((i) => i.t === "note" && i.kind === "turn_started");
  expect(started).toMatchObject({ text: "turn_started · player:p" });
  expect(started?.t === "note" && started.detail).toContain('"input": "m"');
  const cp = all.find((i) => i.t === "note" && i.kind === "checkpoint");
  expect(cp?.t === "note" && cp.detail).toContain("checkpoint at 2026-11-03 12:00:00.000 by player:p");
});

test("an imported conversation is marked where it ends, shown even with the conversation alone", () => {
  const t = timeline(
    [
      row("m", "user_message", { text: "look" }, "import:s"),
      row("t", "turn_started", { input: "m" }, "import:s"),
      row("e", "turn_ended", { reason: "completed" }, "import:s"),
      row(
        "i",
        "imported",
        { from: "claude-code", session: "cc", cwd: "/p", first: "2026-11-01T10:00:00Z", last: "2026-11-02T09:00:00Z" },
        "import:s",
      ),
    ],
    "conversation",
  );
  expect(t.items.at(-1)).toEqual({
    t: "note",
    key: "i",
    kind: "imported",
    tone: "mark",
    text: "imported from Claude Code · 2026-11-01 to 2026-11-02",
    detail: "Its session cc, in /p. The times above are the import's.",
  });
  expect(t.items[0]).toMatchObject({ t: "user", author: "import:s", queued: false });
});

test("the holder's player tells its version and where it runs", () => {
  const rows = [
    row("a1", "player_attached", { epoch: 1, version: "0.1.11+abc", environment: "the cluster" }),
    row("a2", "player_attached", { epoch: 2, version: "0.1.12+def", environment: "adam's MacBook" }),
    row("t", "turn_started", { input: "m" }),
  ];
  expect(attached(rows, 2)).toEqual({ version: "0.1.12+def", environment: "adam's MacBook" });
  expect(attached(rows, 1)).toEqual({ version: "0.1.11+abc", environment: "the cluster" });
  // a holder that hasn't attached yet, or none
  expect(attached(rows, 3)).toBeUndefined();
  expect(attached(rows, null)).toBeUndefined();
});

test("the chat's pages start just after a turn ended, a page of turns apart", () => {
  const ends = Array.from({ length: 2 * PAGE + 5 }, (_, i) => 10 * (i + 1));
  // the latest page: its last PAGE turns, from after the one before them ended
  expect(logStart(ends, 0)).toBe(ends[ends.length - 1 - PAGE]! + 1);
  expect(logStart(ends, 1)).toBe(ends[ends.length - 1 - 2 * PAGE]! + 1);
  // past the first turn, the log's start
  expect(logStart(ends, 2)).toBe(0);
  expect(logStart(ends.slice(0, PAGE), 0)).toBe(0);
  expect(logStart([], 0)).toBe(0);
});

test("a player that attached before the turns shown has its workspace: it waits only on a turn", () => {
  const attaches = [row("a1", "player_attached", { epoch: 1 }), row("a2", "player_attached", { epoch: 2 })];
  const start = Number(attaches[1]!.offset) + 1;
  expect(attachedBefore(attaches, 2, start)).toBe(true);
  expect(attachedBefore(attaches, 2, start - 1)).toBe(false);
  expect(attachedBefore(attaches, 3, start)).toBe(false);
  expect(attachedBefore(attaches, null, start)).toBe(false);
  const shown = [row("e", "turn_ended", { reason: "completed" })];
  expect(startup(shown, 2, undefined, true)).toBeNull();
  const queued = [...shown, row("m", "user_message", { text: "go" }, "user:dev")];
  expect(startup(queued, 2, undefined, true)?.phase).toBe("turn");
});
