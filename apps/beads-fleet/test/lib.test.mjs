// node --test apps/beads-fleet/test/*.test.mjs: lib.mjs against a fake queue (leases with a
// clock the test moves), a fake app (request / agents / signal), fake agent sessions (events the
// test feeds) and a fake `bd` on a temp PATH.
import { test } from "node:test";
import assert from "node:assert/strict";
import { chmodSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { adapt, agentArgv, bdItems, beadJob, beadPrompt, beadRow, columns, importBd, JOB_DEFAULTS, legacyCmd, makeServer, NUDGE, sessionRows, summaryText, sweepOrphans, TIMER_DEFAULTS, workerNode } from "../lib.mjs"; // f43: sweepOrphans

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
    async nack(lease, { retryIn = 0 } = {}) {
      const i = q.find(lease);
      Object.assign(i, { state: "ready", lease: null, worker: null, expires_ms: null, attempt: i.attempt + 1, retryIn });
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
  const live = [
    { bead: "b1", harness: "claude", state: "working", mode: "auto" },
    { bead: "b2", harness: "codex", state: "done", mode: "human" },
    { bead: "b0", harness: "claude", state: "done", mode: "auto", exited: true },
  ];
  assert.equal(summaryText({ ready: 1, leased: 2, done: 0 }, live), "1 ready · 2 claimed · 0 done · agents 1 working, 1 taken over"); // f43: counts
  const rec = (id, bead, ms, extra = {}) => ({ id, node: "n", harness: "claude", state: "working", mode: "auto", created_ms: ms, tags: bead ? { "beads-fleet/bead": bead } : {}, ...extra });
  assert.deepEqual(sessionRows([rec("as-2", "b1", 2, { exited: { code: 0 } }), rec("as-1", "b1", 1), rec("as-x", null, 0)]), [
    { id: "as-1", bead: "b1", node: "n", harness: "claude", state: "working", mode: "auto" },
    { id: "as-2", bead: "b1", node: "n", harness: "claude", state: "working", mode: "auto", exited: true },
  ]);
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

test("agent command runs with sh -c; only a changed agent_cmd is a scripted (generic) agent", () => {
  assert.deepEqual(agentArgv('sh /x/agent.sh "$BEAD"'), ["sh", "-c", 'sh /x/agent.sh "$BEAD"']);
  assert.deepEqual(agentArgv(undefined), ["sh", "-c", 'claude -p "$BEAD"']);
  assert.deepEqual(agentArgv("  "), ["sh", "-c", 'claude -p "$BEAD"']);
  assert.equal(legacyCmd('claude -p "$BEAD"'), null, "the default is not run: workers start agent sessions");
  assert.equal(legacyCmd(undefined), null);
  assert.equal(legacyCmd(" "), null);
  assert.equal(legacyCmd('sh /x/agent.sh "$BEAD"'), 'sh /x/agent.sh "$BEAD"');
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
    // the first exec of a fresh script can take tens of seconds on a busy Mac (the system scans it)
    assert.deepEqual(await importBd(q, { env, timeout: 120_000 }), { n: 2 });
    assert.deepEqual(await importBd(q, { env, timeout: 120_000 }), { n: 2 });
    assert.equal((await q.stats()).ready, 2, "importing twice adds nothing");
    const missing = await importBd(q, { env: { PATH: dir }, bin: "bd-missing" });
    assert.equal(missing.n, 0);
    assert.match(missing.error, /not on PATH/);
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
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
  assert.match(worker, /"beads\.renew", \{ id: bead\.id, lease: bead\.lease \}, "60s", job\.lost\)/);
  assert.match(worker, /harness: app\.config\.harness \?\? "claude"/);
  assert.match(worker, /yield: "pause"/);
  assert.match(toml, /^harness\s*=\s*\{[^}]*default = "claude"/m);
  assert.match(toml, /^bead_timeout\s*=\s*\{[^}]*default = "2h"/m);
  assert.match(toml, /^nudges\s*=\s*\{[^}]*default = 2,/m);
  assert.deepEqual(JOB_DEFAULTS, { bead_timeout: "2h", nudges: 2, nudge_after: "3m" });
  assert.match(toml, /^nudge_after\s*=\s*\{[^}]*default = "3m",/m);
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

test("the lease check: renew / done / release / note need the claim's own lease, not just the node", async () => {
  const q = fakeQueue();
  const recs = [];
  const h = makeServer({ queue: q, lease: "3s", sessions: async () => recs });
  const { id } = await h["beads.add"](msg("mac", { prompt: "p", harness: "codex" }));
  await assert.rejects(h["beads.add"](msg("mac", { prompt: "p", harness: "rm -rf" })), (e) => e.kind === "invalid_params");
  const first = await h["beads.claim"](msg("atlas", {}));
  assert.equal(first.harness, "codex", "the bead's own harness reaches the worker");
  assert.ok(first.lease);
  // atlas gives it back (its agent exited): ready again at once, attempt 2
  await assert.rejects(h["beads.release"](msg("atlas", { id, lease: "L-other" })), (e) => e.reason === "lease_lost");
  assert.deepEqual(await h["beads.release"](msg("atlas", { id, lease: first.lease })), { id });
  const again = await h["beads.claim"](msg("atlas", {}));
  assert.equal(again.attempt, 2);
  assert.notEqual(again.lease, first.lease);
  // the first claim's lease is gone even though the same node holds the bead again
  await assert.rejects(h["beads.renew"](msg("atlas", { id, lease: first.lease })), (e) => e.reason === "lease_lost");
  await assert.rejects(h["beads.done"](msg("atlas", { id, lease: first.lease })), (e) => e.reason === "lease_lost");
  await assert.rejects(h["beads.note"](msg("atlas", { id, lease: first.lease, text: "x" })), (e) => e.reason === "lease_lost");
  assert.deepEqual(await h["beads.note"](msg("atlas", { id, lease: again.lease, text: "half way" })), { id, notes: 1 });
  recs.push({ id: "as-1", node: "atlas", harness: "codex", state: "working", mode: "human", created_ms: 1, tags: { "beads-fleet/bead": id } });
  assert.equal(await h["beads.summary"](msg("mac", {})), "0 ready · 1 claimed · 0 done · agents 1 taken over"); // f43: counts
  let row = (await h["beads.list"](msg("mac", {}))).beads[0];
  assert.deepEqual([row.notes, row.sessions.map((s) => s.id)], [["half way"], ["as-1"]]);
  assert.deepEqual(await h["beads.done"](msg("atlas", { id, lease: again.lease, session: "as-1", summary: "ok" })), { id });
  assert.deepEqual(await h["beads.done"](msg("atlas", { id, lease: again.lease, session: "as-1" })), { id, already: true }, "a retry of the same done");
  await assert.rejects(h["beads.done"](msg("atlas", { id, lease: first.lease })), (e) => e.reason === "lease_lost", "an older claim's done is not a retry");
  row = (await h["beads.list"](msg("mac", {}))).beads[0];
  assert.deepEqual([row.state, row.session, row.notes, row.summary], ["done", "as-1", ["half way"], "ok"]);
  // a fan-out that fails leaves the board without sessions, not broken
  const h2 = makeServer({ queue: q, sessions: async () => { throw new Error("down"); } });
  assert.deepEqual((await h2["beads.list"](msg("mac", {}))).beads[0].sessions, []);
});

/** A fake agent session: the test pushes events; `send` / `stop` are recorded. */
function fakeSession(id, { harness = "claude", humanUntil = () => false } = {}) {
  const queue = [];
  let wake = null;
  let seq = 0;
  const s = {
    id,
    pane: `P-${id}`,
    record: { id, harness, mode: "auto", state: "working", seq: 0 },
    sent: [],
    stopped: 0,
    push(kind, extra = {}) {
      const ev = { session: id, seq: ++seq, at: 0, source: "daemon", kind, ...extra };
      if (kind === "mode") s.record.mode = extra.mode;
      if (kind === "state") s.record.state = extra.state;
      if (kind === "exited") s.record.exited = { code: extra.code };
      queue.push(ev);
      wake?.();
    },
    events() {
      let closed = false;
      return {
        close() {
          closed = true;
          wake?.();
        },
        async *[Symbol.asyncIterator]() {
          while (!closed) {
            if (queue.length) {
              yield queue.shift();
              continue;
            }
            await new Promise((r) => (wake = r));
          }
        },
      };
    },
    async send(text) {
      if (humanUntil()) throw Object.assign(new Error("a human has control"), { reason: "human_has_control" });
      s.sent.push(text);
    },
    async stop() {
      s.stopped += 1;
    },
    async waitFor(pred, { timeout } = {}) {
      const end = Date.now() + (timeout === "5s" ? 5000 : 10_000);
      while (Date.now() < end) {
        if (pred(s.record)) return s.record;
        await new Promise((r) => setTimeout(r, 5));
      }
      throw Object.assign(new Error("timeout"), { kind: "timeout" });
    },
  };
  return s;
}

/** A fake worker app for beadJob: records requests; `others` = sessions stopped by id. */
function jobApp(config = {}) {
  const calls = [];
  const others = [];
  const app = {
    node: "atlas",
    config,
    async request(_t, topic, data) {
      calls.push([topic, data]);
      return { id: data.id };
    },
    agents: { session: (id) => ({ stop: async () => others.push(id) }) },
  };
  return { app, calls, others };
}

const tick = (ms = 20) => new Promise((r) => setTimeout(r, ms));

test("beadJob: bead_done from the claim's own session reports done once; any other session is refused and stopped", async () => {
  const { app, calls, others } = jobApp();
  const bead = { id: "b1", prompt: "fix it", lease: "L1" };
  const job = beadJob(app, { role: "server" }, bead, { log: () => {}, sessionWait: 200, turnEndWait: 50 });
  assert.match(job.prompt, /^fix it\n\n\(mmux bead b1: .*bead_done/);
  assert.equal(job.prompt, beadPrompt(bead));
  assert.deepEqual(job.tools.map((t) => t.name), ["bead_done", "bead_note"]);
  const [done, note] = job.tools;
  const s = fakeSession("as-1");
  // the agent can call before agents.start returned: the handler waits for the session
  const early = done.handler({ summary: "fixed" }, { session: "as-1", tool: "bead_done" });
  const running = job.run(s);
  assert.equal(await early, "bead b1 is recorded as done");
  assert.equal(await done.handler({ summary: "again" }, { session: "as-1" }), "bead b1 is recorded as done", "a repeat gets the same answer");
  // an orphan (a restarted worker's old session) calling the tool: refused, then stopped
  await assert.rejects(done.handler({ summary: "stale" }, { session: "as-old" }), (e) => e.reason === "lease_lost");
  await assert.rejects(note.handler({ text: "stale" }, { session: "as-old" }), (e) => e.reason === "lease_lost");
  s.push("state", { state: "done" });
  const out = await running;
  assert.deepEqual(out, { done: true, summary: "fixed" });
  assert.deepEqual(calls.filter((c) => c[0] === "beads.done").map((c) => [c[1].id, c[1].lease, c[1].session, c[1].summary]), [["b1", "L1", "as-1", "fixed"]], "beads.done exactly once, with the claim's lease");
  assert.equal(s.stopped, 1, "the session is stopped after its turn");
  await tick(600);
  assert.deepEqual(others, ["as-old", "as-old"]);
});

test("beadJob: a lost lease ends the job (no release) and later calls are refused", async () => {
  const { app, calls } = jobApp();
  const job = beadJob(app, { role: "server" }, { id: "b2", prompt: "p", lease: "L2" }, { log: () => {} });
  const s = fakeSession("as-2");
  const running = job.run(s);
  job.lost();
  assert.deepEqual(await running, { done: false, lost: true, reason: "lease_lost" });
  await assert.rejects(job.tools[0].handler({}, { session: "as-2" }), (e) => e.reason === "lease_lost");
  assert.equal(calls.filter((c) => c[0] === "beads.done").length, 0);
  assert.equal(s.stopped, 1);
});

test("beadJob: a renew's lease_lost that lands while beads.done is in flight does not override it (the ack ended the lease)", async () => {
  // under load the server acks beads.done, the next renew finds no lease (lease_lost) and its reply
  // overtakes the done reply: the job must still end done, and let the tool's turn finish (no early stop)
  const { app, calls } = jobApp();
  let ack;
  app.request = (_t, topic, data) => {
    calls.push([topic, data]);
    return topic === "beads.done" ? new Promise((r) => (ack = () => r({ id: data.id }))) : Promise.resolve({ id: data.id });
  };
  const job = beadJob(app, { role: "server" }, { id: "b9", prompt: "p", lease: "L9" }, { log: () => {}, turnEndWait: 2000 });
  const s = fakeSession("as-9");
  const running = job.run(s);
  const answer = job.tools[0].handler({ summary: "fixed" }, { session: "as-9" });
  await tick();
  job.lost(); // the renew after the server's ack
  await tick();
  ack();
  assert.equal(await answer, "bead b9 is recorded as done");
  await tick();
  assert.equal(s.stopped, 0, "not stopped before the tool's turn ends");
  s.push("state", { state: "idle" });
  assert.deepEqual(await running, { done: true, summary: "fixed" });
  assert.equal(s.stopped, 1);
});

test("beadJob: a lease lost while beads.done is in flight, and the done then refused, ends the job lost", async () => {
  const { app } = jobApp();
  let refuse;
  app.request = (_t, topic, data) =>
    topic === "beads.done" ? new Promise((_r, j) => (refuse = () => j(Object.assign(new Error("lease lost"), { reason: "lease_lost" })))) : Promise.resolve({ id: data.id });
  const job = beadJob(app, { role: "server" }, { id: "b8", prompt: "p", lease: "L8" }, { log: () => {} });
  const s = fakeSession("as-8");
  const running = job.run(s);
  const answer = job.tools[0].handler({ summary: "x" }, { session: "as-8" });
  await tick();
  job.lost();
  refuse();
  await assert.rejects(answer, (e) => e.reason === "lease_lost");
  assert.deepEqual(await running, { done: false, lost: true, reason: "lease_lost" });
});

test("beadJob: a turn without bead_done is nudged; while a human has the session the nudge waits and the timeout clock stops", async () => {
  let human = true;
  const { app } = jobApp({ bead_timeout: "300ms", nudges: 2, nudge_after: "20ms" });
  const logs = [];
  const job = beadJob(app, { role: "server" }, { id: "b3", prompt: "p", lease: "L3" }, { log: (l) => logs.push(l), tick: 10, turnEndWait: 50 });
  const s = fakeSession("as-3", { humanUntil: () => human });
  const running = job.run(s);
  s.push("prompt", { text_len: 1 });
  s.push("human_input");
  s.push("mode", { mode: "human" });
  s.push("state", { state: "done" }); // turn 1 ended, no bead_done
  await tick(600); // twice the bead_timeout, all of it human time
  assert.deepEqual(s.sent, [], "no nudge while a human has control");
  assert.ok(logs.some((l) => l.includes("a human has session as-3")), logs.join("\n"));
  human = false;
  s.push("mode", { mode: "auto" }); // the user released control
  await tick(100);
  assert.deepEqual(s.sent, [NUDGE], "nudged once released");
  s.push("prompt", { text_len: NUDGE.length });
  const r = await job.tools[0].handler({ summary: "after release" }, { session: "as-3" });
  assert.equal(r, "bead b3 is recorded as done");
  assert.deepEqual(await running, { done: true, summary: "after release" });
});

test("beadJob: gives the bead back after `nudges` reminders, on bead_timeout, or when the agent exits", async () => {
  {
    const { app } = jobApp({ nudges: 1, nudge_after: "20ms" });
    const job = beadJob(app, { role: "server" }, { id: "b4", prompt: "p", lease: "L" }, { log: () => {} });
    const s = fakeSession("as-4");
    const running = job.run(s);
    s.push("prompt", { text_len: 1 });
    s.push("state", { state: "done" });
    await tick(80);
    s.push("prompt", { text_len: 1 });
    s.push("state", { state: "idle" });
    const out = await running;
    assert.deepEqual([out.done, out.reason, s.sent.length], [false, "no bead_done after 2 quiet turns", 1]);
  }
  {
    const { app } = jobApp({ bead_timeout: "100ms" });
    const job = beadJob(app, { role: "server" }, { id: "b5", prompt: "p", lease: "L" }, { log: () => {}, tick: 10 });
    const out = await job.run(fakeSession("as-5"));
    assert.deepEqual([out.done, out.reason], [false, "worked past bead_timeout (100 ms)"]);
  }
  {
    const { app, calls } = jobApp();
    const job = beadJob(app, { role: "server" }, { id: "b6", prompt: "p", lease: "L" }, { log: () => {} });
    const s = fakeSession("as-6");
    const running = job.run(s);
    s.push("exited", { code: null });
    const out = await running;
    assert.deepEqual([out.done, out.reason, calls.length], [false, "the agent exited (code signal)", 0]);
  }
  assert.deepEqual(beadJob(jobApp().app, {}, { id: "b7", prompt: "p" }, { log: () => {} }).failed(new Error("no claude")), { done: false, reason: "agents.start: no claude" });
});

test("beadJob: a generic (scripted) session is done when it says done; the worker reports it", async () => {
  const { app, calls } = jobApp();
  const job = beadJob(app, { role: "server" }, { id: "b8", prompt: "p", lease: "L8" }, { log: () => {} });
  const s = fakeSession("as-8", { harness: "generic" });
  const running = job.run(s);
  s.push("state", { state: "working" });
  s.push("state", { state: "done", detail: "all good" });
  assert.deepEqual(await running, { done: true, summary: "all good" });
  assert.deepEqual(calls.map((c) => [c[0], c[1].session, c[1].lease]), [["beads.done", "as-8", "L8"]]);
  // exit 0 without a done state counts too; a failing exit does not
  for (const [code, want] of [[0, true], [2, false]]) {
    const j = jobApp();
    const job2 = beadJob(j.app, { role: "server" }, { id: "b9", prompt: "p", lease: "L9" }, { log: () => {} });
    const s2 = fakeSession("as-9", { harness: "generic" });
    const r = job2.run(s2);
    s2.push("exited", { code });
    assert.equal((await r).done, want, `exit ${code}`);
  }
});

test("adapt: agents.start runs the bead's harness, or a scripted agent_cmd as a generic session; badge on and off", async () => {
  const calls = [];
  const app = {
    node: "devbox-7",
    config: { agent_cmd: 'claude -p "$BEAD"' },
    async request(target, topic, data) {
      calls.push(["request", topic, data]);
      return topic === "beads.claim" ? claims.shift() : { id: data.id };
    },
    async signal(to, topic, data) {
      calls.push(["signal", to, topic, data]);
    },
    agents: {
      async start(o) {
        calls.push(["start", o]);
        return { id: "as-1", pane: "P1", record: { harness: o.harness } };
      },
    },
  };
  let claims = [{ id: "bd-1", prompt: "one", attempt: 1 }, { id: "bd-2", prompt: "two", attempt: 1, harness: "codex" }, { id: "bd-3", prompt: "three", attempt: 1 }];
  adapt(app, { log: () => {} });
  const start = (bead) => app.agents.start({ harness: "claude", prompt: beadPrompt(bead), cwd: bead.repo, tags: { bead: bead.id }, tools: [], yield: "pause" });
  // 1. default config: claude, as the loop asks
  let b = await app.request({}, "beads.claim", {});
  await start(b);
  await app.request({}, "beads.done", { id: b.id });
  // 2. the bead names codex
  b = await app.request({}, "beads.claim", {});
  await start(b);
  await app.request({}, "beads.release", { id: b.id });
  // 3. a scripted agent_cmd: generic, $BEAD in env, no prompt typed, no tools
  app.config.agent_cmd = 'sh /t/agent.sh "$BEAD"';
  b = await app.request({}, "beads.claim", {});
  await start(b);
  const starts = calls.filter((c) => c[0] === "start").map((c) => c[1]);
  assert.deepEqual(starts.map((o) => o.harness), ["claude", "codex", "generic"]);
  assert.ok(!("cwd" in starts[0]), "no cwd when the bead has no repo");
  assert.deepEqual(starts[0].tags, { bead: "bd-1" });
  assert.deepEqual(starts[2], { harness: "generic", args: ["sh", "-c", 'sh /t/agent.sh "$BEAD"'], env: { BEAD: "three", BEAD_ID: "bd-3" }, tags: { bead: "bd-3" }, yield: "pause" });
  const badges = calls.filter((c) => c[0] === "signal").map((c) => [c[2], c[3].pane, c[3].text]);
  assert.deepEqual(badges, [["beads.badge", "P1", "bd-1"], ["beads.badge", "P1", ""], ["beads.badge", "P1", "bd-2"], ["beads.badge", "P1", ""], ["beads.badge", "P1", "bd-3"]]);
});

// f43: orphan sessions that never call a tool are stopped when the worker no longer holds their bead
test("sweepOrphans: stops this worker's bead sessions it no longer holds; keeps the current, starting, human-held and others'", async () => { // f43
  const me = { app: "beads-fleet", role: "worker", node: "atlas" }; // f43
  const row = (id, extra = {}) => ({ id, controller: me, mode: "auto", tags: { "beads-fleet/bead": `bd-${id}` }, ...extra }); // f43
  const rows = [ // f43
    row("orphan"), // a restarted worker's session: never called a tool // f43
    row("current"), // f43
    row("gone", { exited: { code: 0 } }), // f43
    row("human", { mode: "human" }), // f43
    row("paused", { mode: "paused" }), // f43
    row("kept"), // f43
    row("refuses"), // a human took it between the list and the stop // f43
    row("other-node", { controller: { ...me, node: "devbox-7" } }), // f43
    row("other-role", { controller: { ...me, role: "server" } }), // f43
    row("detached", { controller: null }), // f43
  ]; // f43
  const stopped = []; // f43
  let filter = null; // f43
  const app = { // f43
    ...me, // f43
    agents: { // f43
      sessions: { list: async (f) => ((filter = f), rows) }, // f43
      session: (id) => ({ stop: async () => { if (id === "refuses") throw Object.assign(new Error("human"), { reason: "human_has_control" }); stopped.push(id); } }), // f43
    }, // f43
  }; // f43
  const kept = new Set(["kept"]); // f43
  const lines = []; // f43
  const out = await sweepOrphans(app, { current: () => "current", kept, log: (s) => lines.push(s) }); // f43
  assert.deepEqual(out, ["orphan"]); // f43
  assert.deepEqual(stopped, ["orphan"]); // f43
  assert.deepEqual(filter, { tags: { bead: "*" }, node: "atlas", controller_app: "beads-fleet" }); // f43
  assert.ok(kept.has("refuses"), "a session a human holds is kept from then on"); // f43
  assert.match(lines[0], /orphan.*bd-orphan/); // f43
  assert.deepEqual(await sweepOrphans(app, { starting: () => true }), [], "no sweep while a start is in flight"); // f43
}); // f43

test("adapt: a restarted worker's orphan session is stopped at start, before any tool call (f43)", async () => { // f43
  const me = { app: "beads-fleet", role: "worker", node: "atlas" }; // f43
  const stopped = []; // f43
  const app = { // f43
    ...me, // f43
    config: { renew: "50ms" }, // f43
    async ready() {}, // f43
    async request() { return null; }, // f43
    async signal() {}, // f43
    agents: { // f43
      sessions: { list: async () => [{ id: "as-old", controller: me, mode: "auto", tags: { "beads-fleet/bead": "bd-1" } }].filter((r) => !stopped.includes(r.id)) }, // f43
      session: (id) => ({ stop: async () => stopped.push(id) }), // f43
      async start() { return { id: "as-new", pane: "P", record: { harness: "claude" } }; }, // f43
    }, // f43
  }; // f43
  adapt(app, { log: () => {} }); // f43
  for (let i = 0; i < 100 && !stopped.length; i++) await tick(10); // f43
  assert.deepEqual(stopped, ["as-old"]); // f43
}); // f43

test("beadJob: nudges only after a quiet period; a turn the agent starts itself cancels it and resets the count (GH #24)", async () => {
  const { app } = jobApp({ nudges: 1, nudge_after: "60ms" });
  const job = beadJob(app, { role: "server" }, { id: "b24", prompt: "p", lease: "L" }, { log: () => {} });
  const s = fakeSession("as-24");
  const running = job.run(s);
  s.push("prompt", { text_len: 1 });
  // the agent ends its turn to wait on a background task, then wakes by itself within nudge_after
  s.push("state", { state: "idle" });
  await tick(20);
  s.push("state", { state: "working" }); // a self-wake: no prompt event
  await tick(120);
  assert.deepEqual(s.sent, [], "no nudge: the agent woke up by itself in the quiet period");
  // a quiet turn end: one nudge after nudge_after
  s.push("state", { state: "idle" });
  await tick(20);
  assert.deepEqual(s.sent, [], "not before nudge_after");
  await tick(100);
  assert.deepEqual(s.sent, [NUDGE], "nudged after the quiet period");
  s.push("prompt", { text_len: NUDGE.length });
  s.push("state", { state: "idle" }); // quiet again (1 of 1 nudges used)
  await tick(20);
  s.push("state", { state: "working" }); // the agent starts a turn itself: the count resets
  s.push("state", { state: "idle" });
  await tick(120);
  assert.deepEqual(s.sent, [NUDGE, NUDGE], "the count was reset: nudged again instead of giving up");
  // two quiet turns in a row (the nudged turn ends quiet too): give up
  s.push("prompt", { text_len: NUDGE.length });
  s.push("state", { state: "idle" });
  const out = await running;
  assert.deepEqual([out.done, out.reason, s.sent.length], [false, "no bead_done after 2 quiet turns", 2]);
});
