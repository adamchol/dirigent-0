// dnvr native-cutover: exercise the pinned server and client on a disposable copy
// of the dev table's schema, never the active journal or a production database.
import assert from "node:assert/strict";
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { $ } from "bun";
import { LiveClient } from "../web/chlive-client/src/index.ts";

const ch = (await $`dnvr-state get clickhouse.httpUrl`.text()).trim();
assert.match(ch, /^http:\/\/127\.0\.0\.1:\d+$/);
const db = `cutover_${crypto.randomUUID().replaceAll("-", "")}`;
const dir = await mkdtemp(join(tmpdir(), "dirigent-journal-"));
const session = crypto.randomUUID();
const table = `${db}.session_events`;
const sql = async (body: string) => {
  const res = await fetch(ch, { method: "POST", body });
  const text = await res.text();
  assert(res.ok, text);
  return text.trim();
};
async function until(check: () => Promise<boolean>) {
  for (let n = 0; n < 150; n++) {
    if (await check()) return;
    await Bun.sleep(100);
  }
  throw Error("native ingestion did not converge");
}
const row = { session_id: session, author: "user:test", id: crypto.randomUUID(), kind: "user_message", data: '{"text":"new"}' };
const token = crypto.randomUUID();
let lease: string;
async function run(restart: boolean) {
  const port = (await $`dnvr-state pick-port`.text()).trim();
  const addr = `127.0.0.1:${port}`;
  const conf = join(dir, "server.toml");
  await Bun.write(conf, `[clickhouse]
url = "${ch}"
user = "default"
snapshot_user = "default"
snapshot_database = "${db}"
[cache]
dir = ${JSON.stringify(join(dir, `cache-${port}`))}
[ingestion]
dir = ${JSON.stringify(join(dir, "journal"))}
namespace = "dirigent"
partitions = 3
initial_offset = ${restart ? 0 : 85000}
flush_ms = 100
[tables]
database = "${db}"
[tables.session_events.columns]
offset = { journal = "offset" }
partition = { journal = "partition" }
ts = { journal = "timestamp" }
[tables.session_events.insert]
public = true
key = "session_id"
`);
  const server = Bun.spawn(["chlive", "--config", conf, "--listen", addr], {
    env: { PATH: process.env.PATH, CHLIVE_ADMIN_TOKEN: token }, stdout: "inherit", stderr: "inherit",
  });
  const client = new LiveClient({ url: `ws://${addr}/live`, cache: false });
  const admin = async (action: string, body: object) => {
    const r = await fetch(`http://${addr}/admin/ingestion/${action}`, {method:"POST", headers:{authorization:`Bearer ${token}`,"content-type":"application/json"},body:JSON.stringify(body)});
    assert(r.ok, `${action}: ${r.status}`);
    return r.json();
  };
  try {
    await until(async () => {
      assert(server.exitCode === null, "test server exited");
      return fetch(`http://${addr}/readyz`).then(r => r.ok, () => false);
    });
    const positions = await admin("status", { table: "session_events" });
    assert.equal(Object.keys(positions.partitions).length, 3);
    if (!restart) for (const p of Object.values<any>(positions.partitions)) {
      assert.equal(p.committed, 84999);
      assert.equal(p.flushed, 84999);
    }
    let offsets: number[] = [];
    let failure: string | undefined;
    const sub = client.subscribe("select offset, id, ts from session_events where session_id = {session:UUID} order by offset", s => {
      failure = s.error?.message;
      offsets = s.rows.map(r => Number(r.offset));
    }, { params: { session } });
    const expect = async (expected: number[]) => {
      await until(async () => { assert(!failure, failure); return offsets.length >= expected.length; });
      assert.deepEqual(offsets, expected);
    };
    await expect(restart ? [84999, 85000] : [84999]);
    if (!restart) lease = (await admin("pause", { table: "session_events" })).token;
    const ack = await client.insert("session_events", row, {idempotencyKey: row.id});
    assert.equal(Number(ack.offsets[0]![1]), 85000);
    assert.deepEqual(await client.insert("session_events", row, {idempotencyKey:row.id}), ack);
    await expect([84999, 85000]);
    assert.equal(await sql(`SELECT count() FROM ${table}`), "2");
    if (!restart) {
      // Restart with the acknowledged row still only in the WAL.
      sub.unsubscribe();
      return;
    }
    const second = await client.insert("session_events", { ...row, id: crypto.randomUUID() });
    assert.equal(second.offsets[0]![0], ack.offsets[0]![0]);
    assert.equal(Number(second.offsets[0]![1]), 85001);
    await expect([84999, 85000, 85001]);
    await admin("resume", { token: lease });
    await until(async () => Number(await sql(`SELECT count() FROM ${table}`)) >= 4);
    assert.equal(await sql(`SELECT count() = uniqExact(id) AND min(ts) > now() - INTERVAL 1 HOUR FROM ${table}`), "1");
    sub.unsubscribe();
  } finally {
    client.close();
    server.kill(restart ? "SIGTERM" : "SIGKILL");
    await server.exited;
  }
}
await sql(`CREATE DATABASE ${db}`);
try {
  await sql(`CREATE TABLE ${table} AS dirigent.session_events`);
  await sql(`INSERT INTO ${table} VALUES ('${session}',84999,1,now64(3),generateUUIDv4(),'user:test','user_message','{}'),(generateUUIDv4(),7,0,now64(3),generateUUIDv4(),'user:test','user_message','{}')`);
  await run(false);
  await run(true);
  assert.equal(await sql(`SELECT count(), uniqExact(id), max(offset) FROM ${table}`), "4\t4\t85001");
  console.log("Native cutover, keyed retry, flush and restart passed");
} finally {
  await sql(`DROP DATABASE ${db} SYNC`);
  await rm(dir, {recursive:true});
}
