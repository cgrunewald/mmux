// node --test apps/beads-fleet/test/*.test.mjs: lib.mjs against a fake queue (leases with a
// clock the test moves), a fake app (request / panes / signal) and a fake `bd` on a temp PATH.
import { test } from "node:test";
import assert from "node:assert/strict";
import { chmodSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { adapt, agentArgv, bdItems, beadRow, columns, importBd, makeServer, summaryText, TIMER_DEFAULTS, workerNode } from "../lib.mjs";

/** The queue store's semantics (crates/mmux-appstate/src/queue.rs) in memory, clock = `q.now`. */
function fakeQueue() {
  const items = new Map();
  let seq = 0;
  const q = {
    now: 1_000,
    puts: 0,
    expire() {
      for (const i of items.values()) {
        if (i.state === "leased" && i.expires_ms <= q.now) Object.assign(i, { state: "ready", lease: null, worker: null, expires_ms: null, attempt: i.attempt + 1 });
      }
    },
    async put(data, opts = {}) {
      q.puts += 1;
      const id = opts.id ?? `q${++seq}`;
      if (!items.has(id)) items.set(id, { id, state: "ready", data, attempt: 1, seq: ++seq, lease: null, worker: null, expires_ms: null, result: null });
      return id;
    },
    async claim({ max = 1, lease = 300_000, worker }) {
      q.expire();
      const ms = typeof lease === "number" ? lease : Number(/^(\d+)s$/.exec(lease)?.[1] ?? 300) * 1000;
      const out = [];
      for (const i of [...items.values()].sort((a, b) => a.seq - b.seq)) {
        if (out.length >= max || i.state !== "ready") continue;
        Object.assign(i, { state: "leased", lease: `L${++seq}`, worker, expires_ms: q.now + ms });
        out.push({ id: i.id, data: i.data, lease: i.lease, expires_ms: i.expires_ms, attempt: i.attempt });
      }
      return out;
    },
    find(lease) {
      q.expire();
      const i = [...items.values()].find((x) => x.state === "leased" && x.lease === lease);
      if (!i) throw Object.assign(new Error("lease lost"), { data: { reason: "lease_lost" } });
      return i;
    },
    async heartbeat(lease) {
      const i = q.find(lease);
      i.expires_ms = q.now + 3_000;
      return i.expires_ms;
    },
    async ack(lease, result) {
      Object.assign(q.find(lease), { state: "done", lease: null, expires_ms: null, result: result ?? null });
    },
    async list({ state } = {}) {
      q.expire();
      return [...items.values()].filter((i) => !state || i.state === state).map((i) => ({ ...i }));
    },
    async stats() {
      q.expire();
      const s = { ready: 0, leased: 0, done: 0, dead: 0 };
      for (const i of items.values()) s[i.state] += 1;
      return s;
    },
  };
  return q;
}

const msg = (from, data, key = "") => ({ from, data, key, topic: "", id: "m", kind: "request", app: "beads-fleet" });

test("summary text, rows and columns", () => {
  assert.equal(summaryText({ ready: 5, leased: 2, done: 14, dead: 0 }), "5 ready · 2 claimed · 14 done");
  assert.equal(summaryText({ ready: 0, leased: 0, done: 3, dead: 1 }), "0 ready · 0 claimed · 3 done · 1 dead");
  assert.equal(summaryText(undefined), "0 ready · 0 claimed · 0 done");
  assert.equal(workerNode("beads-fleet/server@beads-hub"), "beads-hub");
  assert.equal(workerNode("devbox-7"), "devbox-7");
  const rows = [
    beadRow({ id: "a", state: "ready", data: { prompt: "p a" }, attempt: 1 }),
    beadRow({ id: "b", state: "leased", data: { prompt: "p b", title: "B" }, worker: "omarchy", attempt: 2 }),
    beadRow({ id: "c", state: "done", data: { prompt: "p c" }, result: { node: "atlas", summary: "ok" } }),
    beadRow({ id: "d", state: "dead", data: { prompt: "p d" } }),
  ];
  assert.deepEqual(rows[1], { id: "b", state: "claimed", title: "B", prompt: "p b", node: "omarchy", attempt: 2, summary: null });
  assert.equal(rows[2].node, "atlas");
  const c = columns(rows);
  assert.deepEqual([c.ready.length, c.claimed.length, c.done.length], [1, 1, 2]);
});

test("agent command runs with sh -c, default claude -p", () => {
  assert.deepEqual(agentArgv('sh /x/agent.sh "$BEAD"'), ["sh", "-c", 'sh /x/agent.sh "$BEAD"']);
  assert.deepEqual(agentArgv(undefined), ["sh", "-c", 'claude -p "$BEAD"']);
  assert.deepEqual(agentArgv("  "), ["sh", "-c", 'claude -p "$BEAD"']);
});

test("claim leases to the asking node; renew and done only by the holder; exactly once", async () => {
  const q = fakeQueue();
  let changes = 0;
  const h = makeServer({ queue: q, lease: "3s", changed: () => (changes += 1) });
  const { id } = await h["beads.add"](msg("mac", { prompt: "fix the watcher test" }));
  await assert.rejects(h["beads.add"](msg("mac", { prompt: "  " })), (e) => e.kind === "invalid_params");
  assert.equal(await h["beads.claim"](msg("atlas", {})).then((b) => b.id), id);
  assert.equal(await h["beads.claim"](msg("omarchy", {})), null, "one bead, one lease");
  // the worker field in data is advisory: the lease is msg.from's
  const items = await q.list({ state: "leased" });
  assert.equal(items[0].worker, "atlas");
  await assert.rejects(h["beads.renew"](msg("omarchy", { id })), (e) => e.reason === "lease_lost");
  assert.ok((await h["beads.renew"](msg("atlas", { id }))).expires_ms > q.now);
  await assert.rejects(h["beads.done"](msg("omarchy", { id, summary: "x" })), (e) => e.reason === "lease_lost");
  assert.deepEqual(await h["beads.done"](msg("atlas", { id, summary: "fixed" })), { id });
  assert.deepEqual(await h["beads.done"](msg("atlas", { id, summary: "fixed" })), { id, already: true }, "a retried done is answered");
  await assert.rejects(h["beads.done"](msg("omarchy", { id })), (e) => e.reason === "lease_lost");
  const l = await h["beads.list"](msg("mac", {}));
  assert.deepEqual(l.stats, { ready: 0, leased: 0, done: 1, dead: 0 });
  assert.equal(l.beads[0].node, "atlas");
  assert.equal(l.beads[0].summary, "fixed");
  assert.equal(await h["beads.summary"](msg("mac", {})), "0 ready · 0 claimed · 1 done");
  assert.ok(changes >= 3);
});

test("an expired lease goes back to ready; the old holder's done is refused", async () => {
  const q = fakeQueue();
  const h = makeServer({ queue: q, lease: "3s" });
  const { id } = await h["beads.add"](msg("mac", { prompt: "slow" }));
  await h["beads.claim"](msg("devbox-7", {}));
  q.now += 3_001; // devbox-7 went quiet past its lease
  const again = await h["beads.claim"](msg("omarchy", {}));
  assert.equal(again.id, id);
  assert.equal(again.attempt, 2);
  await assert.rejects(h["beads.done"](msg("devbox-7", { id, summary: "late" })), (e) => e.reason === "lease_lost");
  await h["beads.done"](msg("omarchy", { id, summary: "on time" }));
  const l = await h["beads.list"](msg("mac", {}));
  assert.equal(l.stats.done, 1);
  assert.equal(l.beads.find((b) => b.id === id).node, "omarchy");
});

test("bd ready --json import is idempotent by bead id (fake bd on a temp PATH)", async () => {
  assert.deepEqual(bdItems("not json"), []);
  assert.deepEqual(bdItems('[{"id":"mr-1","title":"T","description":"D"},{"title":"no id"}]'), [{ id: "mr-1", data: { title: "T", prompt: "T\n\nD" } }]);
  const dir = mkdtempSync(join(tmpdir(), "bfbd"));
  try {
    const bd = join(dir, "bd");
    // a fake bd: never the real one, never a real beads db
    writeFileSync(bd, '#!/bin/sh\n[ "$1 $2" = "ready --json" ] || exit 3\necho \'[{"id":"bd-1","title":"one"},{"id":"bd-2","title":"two","description":"more"}]\'\n');
    chmodSync(bd, 0o755);
    const env = { PATH: `${dir}:/usr/bin:/bin`, HOME: dir, BEADS_DIR: join(dir, ".beads") };
    const q = fakeQueue();
    assert.deepEqual(await importBd(q, { env }), { n: 2 });
    assert.deepEqual(await importBd(q, { env }), { n: 2 });
    assert.equal((await q.stats()).ready, 2, "importing twice adds nothing");
    const missing = await importBd(q, { env: { PATH: dir }, bin: "bd-missing" });
    assert.equal(missing.n, 0);
    assert.match(missing.error, /not on PATH/);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("adapt: the design's [claude, prompt] runs config.agent_cmd with $BEAD, badge on and off", async () => {
  const calls = [];
  const app = {
    node: "devbox-7",
    config: { agent_cmd: 'sh /t/agent.sh "$BEAD"' },
    async log(level, msg) {
      calls.push(["log", level, msg]);
    },
    async request(target, topic, data) {
      calls.push(["request", topic, data]);
      return topic === "beads.claim" ? { id: "bd-12", prompt: "fix it", attempt: 1 } : { id: data.id };
    },
    async signal(to, topic, data) {
      calls.push(["signal", to, topic, data]);
      return { id: "s", queued: false };
    },
    get panes() {
      return {
        spawn: async (argv, o) => {
          calls.push(["spawn", argv, o]);
          return { pane: "P1", address: "devbox-7/P1" };
        },
      };
    },
  };
  adapt(app, { log: () => {} });
  const bead = await app.request({ role: "server" }, "beads.claim", {}, {});
  const pane = await app.panes.spawn(["claude", bead.prompt], { cwd: bead.repo });
  assert.equal(pane.pane, "P1");
  await app.request({ role: "server" }, "beads.done", { id: bead.id, summary: "" }, { durable: true });
  const spawn = calls.find((c) => c[0] === "spawn");
  assert.deepEqual(spawn[1], ["sh", "-c", 'sh /t/agent.sh "$BEAD"']);
  assert.deepEqual(spawn[2], { env: { BEAD: "fix it", BEAD_ID: "bd-12" } }, "no cwd when the bead has no repo");
  const badges = calls.filter((c) => c[0] === "signal").map((c) => [c[1], c[2], c[3].pane, c[3].text]);
  assert.deepEqual(badges, [["mac", "beads.badge", "P1", "bd-12"], ["mac", "beads.badge", "P1", ""]]);
  // anything that is not the design's `claude` argv passes through untouched
  await app.panes.spawn(["vim"], {});
  assert.deepEqual(calls.at(-1)[1], ["vim"]);
});

/** A fake app for adapt's timers: records sleep / keepAlive arguments. */
function timerApp(config) {
  const got = { sleeps: [], keepAlives: [] };
  let claims = [null, { id: "b1", prompt: "p" }];
  const app = {
    node: "n",
    config,
    backoffMs: [200, 5_000],
    async log() {},
    async signal() {},
    async request(_t, topic) {
      return topic === "beads.claim" ? claims.shift() ?? null : {};
    },
    sleep(d) {
      got.sleeps.push(d);
      return Promise.resolve();
    },
    keepAlive(_t, topic, _d, every) {
      got.keepAlives.push([topic, every]);
      return { stop() {} };
    },
    panes: { spawn: async () => ({ pane: "P" }) },
  };
  adapt(app, { log: () => {} });
  return { app, got };
}

test("app.toml timer defaults are the design's literals (f47: production unchanged)", () => {
  const toml = readFileSync(new URL("../app.toml", import.meta.url), "utf8");
  const def = (k) => new RegExp(`^${k}\\s*=\\s*\\{[^}]*default = "([^"]+)"`, "m").exec(toml)?.[1];
  assert.deepEqual({ idle: def("idle"), renew: def("renew"), retry_max: def("retry_max"), lease: def("lease") }, { ...TIMER_DEFAULTS, lease: "5m" });
  assert.deepEqual(TIMER_DEFAULTS, { idle: "10s", renew: "60s", retry_max: "5s" });
  // the design loop's own literals (worker.mjs is checked against the design by design-diff.sh)
  const worker = readFileSync(new URL("../worker.mjs", import.meta.url), "utf8");
  assert.match(worker, /app\.sleep\("10s"\)/);
  assert.match(worker, /"beads\.renew", \{ id: bead\.id \}, "60s"\)/);
});

test("adapt: with the default config the loop's timers pass through unchanged", async () => {
  const { app, got } = timerApp({ ...TIMER_DEFAULTS });
  assert.equal(await app.request({ role: "server" }, "beads.claim", {}), null);
  await app.sleep("10s");
  app.keepAlive({ role: "server" }, "beads.renew", {}, "60s");
  assert.deepEqual(got.sleeps, [10_000]);
  assert.deepEqual(got.keepAlives, [["beads.renew", 60_000]]);
  assert.deepEqual(app.backoffMs, [200, 5_000]);
  // no timer config at all (an older app.toml): the literals as written
  const bare = timerApp({});
  await bare.app.request({ role: "server" }, "beads.claim", {});
  await bare.app.sleep("10s");
  bare.app.keepAlive({ role: "server" }, "beads.renew", {}, "60s");
  assert.deepEqual([bare.got.sleeps, bare.got.keepAlives, bare.app.backoffMs], [["10s"], [["beads.renew", "60s"]], [200, 5_000]]);
});

test("adapt: config idle / renew / retry_max drive the idle sleep, the lease renew and the retry cap", async () => {
  const { app, got } = timerApp({ idle: "100ms", renew: "250ms", retry_max: "300ms" });
  assert.deepEqual(app.backoffMs, [200, 300]);
  assert.equal(await app.request({ role: "server" }, "beads.claim", {}), null);
  await app.sleep("10s"); // the idle sleep after an empty claim
  await app.sleep("2s"); // any other sleep is untouched
  const bead = await app.request({ role: "server" }, "beads.claim", {});
  assert.equal(bead.id, "b1");
  await app.sleep("10s"); // not after an empty claim: as written
  app.keepAlive({ role: "server" }, "beads.renew", {}, "60s");
  app.keepAlive({ role: "server" }, "other.topic", {}, "60s");
  assert.deepEqual(got.sleeps, [100, "2s", "10s"]);
  assert.deepEqual(got.keepAlives, [["beads.renew", 250], ["other.topic", "60s"]]);
  // a bad value keeps the literal
  const bad = timerApp({ idle: "soon", renew: 0, retry_max: "x" });
  await bad.app.request({ role: "server" }, "beads.claim", {});
  await bad.app.sleep("10s");
  bad.app.keepAlive({ role: "server" }, "beads.renew", {}, "60s");
  assert.deepEqual([bad.got.sleeps, bad.got.keepAlives, bad.app.backoffMs], [["10s"], [["beads.renew", "60s"]], [200, 5_000]]);
});
