// Local dev stack only. The worker and its player go through controllable TCP
// gates; the observer uses the normal web origin and the actual journal client.
import assert from "node:assert/strict";
import { mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { createConnection, createServer, type Socket } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { LiveClient } from "../web/chlive-client/src/index.ts";
import { LOG_QUERY, timeline, type EventRow } from "../web/src/events.ts";
import { startupStatus, type SessionInfo } from "../web/src/api.ts";

function local(name: string) {
  const url = new URL(process.env[name]!);
  assert.equal(url.hostname, "127.0.0.1");
  assert.equal(url.protocol, "http:");
  return url;
}
const web = local("DIRIGENT_WEB_URL");
const grpc = local("DIRIGENT_CONTROL_URL");
const cli = join(process.cwd(), "target/debug/dirigent");
const user = `user:worker-faults-${crypto.randomUUID()}`;
const api = `${web.origin}/api`;
async function request(path: string, method = "GET", body?: unknown) {
  const response = await fetch(api + path, {
    method, redirect: "error", signal: AbortSignal.timeout(8000),
    headers: { "dirigent-user": user, ...(body ? { "content-type": "application/json" } : {}) },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  if (!response.ok) throw new Error(`${method} ${path}: HTTP ${response.status} ${await response.text()}`);
  return response.status === 204 ? undefined : response.text().then(text => text ? JSON.parse(text) : undefined);
}
assert.equal((await request("/auth")).mode, "declared");
const events = new LiveClient({
  user, url: `ws://${web.host}/live`, cache: false, optimistic: false,
  token: async () => (await request("/token", "POST")).token,
});

async function until(description: string, condition: () => boolean | Promise<boolean>, seconds = 12) {
  const end = performance.now() + seconds * 1000;
  do {
    if (await condition()) return;
    await Bun.sleep(100);
  } while (performance.now() < end);
  throw new Error(`Timed out: ${description}`);
}

// Neither gate parses authentication or protocol frames. On the control route
// the worker connects first, then its player. Events use their own listener.
async function gate(target: URL) {
  const sockets = new Set<Socket>();
  const blocked = new Set<Socket>();
  let pause = false;
  function forward(socket: Socket) {
    if (socket.destroyed) return;
    const upstream = createConnection(Number(target.port), target.hostname);
    upstream.on("error", () => socket.destroy());
    upstream.on("close", () => socket.destroy());
    socket.on("close", () => upstream.destroy());
    socket.pipe(upstream).pipe(socket);
  }
  const server = createServer(socket => {
    sockets.add(socket);
    socket.on("error", () => socket.destroy());
    socket.on("close", () => { sockets.delete(socket); blocked.delete(socket); });
    // Ignore the worker's TCP-only reachability probe.
    socket.once("readable", () => {
      if (!socket.readableLength) return;
      if (pause) blocked.add(socket);
      else forward(socket);
    });
  });
  await new Promise<void>((resolve, reject) => {
    server.once("error", reject);
    server.listen(0, "127.0.0.1", resolve);
  });
  const addr = server.address();
  assert(addr && typeof addr !== "string");
  return {
    host: `127.0.0.1:${addr.port}`,
    hold() { pause = true; },
    get waiting() { return blocked.size; },
    heal() {
      pause = false;
      for (const socket of blocked) forward(socket);
      blocked.clear();
    },
    cut() { for (const socket of sockets) socket.destroy(); },
    close() { server.close(); this.cut(); },
  };
}

// Compare only shared observables: the virtual clock doesn't predict wall time,
// and an intermediate progress report may be coalesced by the live stream.
async function model(dir: string, fault: "events" | "lease") {
  const path = join(dir, "trace.json");
  const result = Bun.spawnSync([join(process.cwd(), "target/debug/dirigent-simulation"),
    "--scenario", fault, "--trace", path]);
  assert.equal(result.exitCode, 0, result.stderr.toString());
  type Step = { action: string | { report: string }; epoch: number; startup: string | null };
  const { steps }: { steps: Step[] } = await Bun.file(path).json();
  const first = steps.filter(s => s.epoch === 1);
  const deadline = first.find(s => s.action === "open_timeout" || s.action === "acquire_timeout");
  const idle = first.find(s => s.action === "heal");
  assert(deadline && idle, "model never reached a retryable failure");
  return {
    phase: deadline.startup,
    attached: first.some(s => s.action === "acquire"),
    failure: idle.startup,
    queued: first.some(s => s.action === "input") && !first.some(s => s.action === "turn_started"),
    epochDelta: steps.at(-1)!.epoch - idle.epoch,
    inputs: steps.filter(s => s.action === "input").length,
    starts: steps.filter(s => s.action === "turn_started").length,
    ends: steps.filter(s => s.action === "turn_ended").length,
  };
}

type Fault = "events" | "stop" | "lease" | "cancel" | "reconnect";
async function scenario(direct: boolean, fault: Fault) {
  const name = `${direct ? "grpc" : "ws"}-${fault}`;
  const dir = await mkdtemp(join(tmpdir(), "dirigent-fault-"));
  const control = await gate(direct ? grpc : web);
  const live = await gate(web);
  const id = crypto.randomUUID();
  const path = `/sessions/${id}`;
  const info = (): Promise<SessionInfo> => request(path);
  const credentials = join(dir, "credentials.json");
  const config = join(dir, "worker.toml");
  await writeFile(credentials, JSON.stringify({ api, mode: "declared", subject: user }), {mode: 0o600});
  await writeFile(config, [
    `name = "${name}"`, `api = "${api}"`, `chlive = "ws://${live.host}/live"`,
    direct ? `control_grpc = "http://${control.host}"` : `url = "http://${control.host}"`,
    `roots = [${JSON.stringify(dir)}]`, "native = true", "no_container = true", "slots = 1", 'player_args = ["--mock"]',
  ].join("\n"));
  const worker = Bun.spawn([cli,"worker","run"], {
    env: { PATH: process.env.PATH, HOME: dir, DIRIGENT_CREDENTIALS: credentials, DIRIGENT_WORKER_CONFIG: config },
    stdout: "ignore", stderr: "pipe",
  });
  const log = new Response(worker.stderr).text();
  let passed = false;
  let workerId: string | undefined;
  let rows: EventRow[] = [];
  let sub: { unsubscribe(): void } | undefined;
  const count = (kind: string) => rows.filter(r => r.kind === kind).length;
  async function stop() {
    await request(`${path}/stop`, "POST", { now: fault !== "stop" });
    await until(`${name} releases its lease`, async () => !(await info()).player, 6);
  }
  try {
    await until(`${name} registered`, async () => {
      workerId = (await request("/workers")).workers.find((w: { name: string; online: boolean }) => w.name === name && w.online)?.id;
      return !!workerId;
    });
    const leasing = fault === "lease" || fault === "cancel";
    if (leasing) control.hold();
    if (fault === "events" || fault === "stop") live.hold();
    await request(path, "PUT", { environment: workerId, execution: {runtime: "native"}, start: true });
    const phase = leasing ? "acquiring" : fault === "reconnect" ? "ready" : "events";
    await until(`${name} reached ${phase}`, async () => (await info()).startup === phase);
    if (fault !== "reconnect") await until(`${name} hit gate`, () => !!(leasing ? control : live).waiting);
    const first = await info();
    assert.equal(first.player?.attached, !leasing);
    sub = events.subscribe<EventRow & Record<string, unknown>>(LOG_QUERY, state => {
      if (state.status === "live") rows = state.rows;
    }, { params: { session: id, from: 0 } });
    const msg = crypto.randomUUID();
    if (fault === "reconnect") {
      control.hold(); control.cut();
      await until(`${name} lease in grace`, async () => (await info()).player?.attached === false);
      control.heal();
      await until(`${name} recovered`, async () => (await info()).player?.attached === true);
      assert.equal((await info()).player?.subject, first.player?.subject);
    }
    // A brand new owner's grant crosses CDC. Retry only a definitive refusal,
    // never an ambiguous acknowledgement. Keep the original message ID.
    const input = { session_id: id, id: msg, kind: "user_message", data: JSON.stringify({ text: "!echo once >> proof.txt" }) };
    await until(`${name} owner grant`, async () => {
      try {
        await events.insert("session_events", input);
        return true;
      } catch (e) {
        if (e instanceof Error && "code" in e && e.code === "INVALID_INSERT") return false;
        throw e;
      }
    });
    let beforeRetry: { failure: SessionInfo["startup"]; queued: boolean } | undefined;
    const queued = () => timeline(rows).items.some(item => item.t === "user" && item.key === msg && item.queued);
    if (fault !== "reconnect") {
      await until(`${name} input committed`, queued);
      if (fault === "stop" || fault === "cancel") {
        await stop();
        assert.equal((await info()).startup, undefined);
      } else {
        const failure = fault === "lease" ? "lease_failed" : "events_failed";
        await until(`${name} actionable timeout`, async () => {
          const s = await info();
          return !s.player && s.startup === failure && !!startupStatus(s.startup).failure;
        }, 42);
      }
      const idle = await info();
      assert.equal(idle.recovering, false);
      assert.equal(idle.epoch, first.epoch);
      assert(queued()); assert.equal(count("turn_started"), 0);
      beforeRetry = { failure: idle.startup, queued: queued() };
      live.heal(); control.heal();
      // Retry the same session without inserting a second message.
      await request(`${path}/start`, "POST");
      assert.equal((await info()).epoch, first.epoch + 1);
    }
    await until(`${name} turn completed`, () => count("turn_ended") > 0, 25);
    assert.equal(count("user_message"), 1);
    assert.equal(count("turn_started"), 1);
    assert.equal(count("tool_result"), 1);
    assert.equal(queued(), false);
    if (fault === "events" || fault === "lease") {
      assert.deepEqual({
        phase: first.startup, attached: first.player?.attached, ...beforeRetry,
        epochDelta: (await info()).epoch - first.epoch,
        inputs: count("user_message"), starts: count("turn_started"), ends: count("turn_ended"),
      }, await model(dir, fault), `${name}: live/model disagreement`);
      console.log(`ok  ${name}: live startup and retry match simulation`);
    }
    assert.equal(await readFile(join(dir,id,"workspace/proof.txt"),"utf8"), "once\n");
    await stop();
    passed = true;
    console.log(`ok  ${name}: one committed input, one completed turn`);
  } finally {
    sub?.unsubscribe();
    if (workerId) await request(`/workers/${workerId}`, "DELETE").catch(() => {});
    control.close(); live.close(); worker.kill(); await worker.exited;
    if (!passed) console.error(`${name} worker log:\n${await log}`);
    await rm(dir, { recursive: true, force: true });
  }
}

try {
  // Run independent machines in parallel, including both real 30-second deadlines.
  const results = await Promise.allSettled([
    scenario(false, "events"), scenario(true, "events"),
    scenario(false, "stop"), scenario(false, "cancel"),
    scenario(true, "lease"), scenario(false, "reconnect"),
  ]);
  const failures = results.filter(r => r.status === "rejected");
  if (failures.length) throw new AggregateError(failures.map(f => f.reason),"worker fault scenarios failed");
} finally { events.close(); }
