// App behaviour against a fake app socket (test/fake-daemon.mjs). Run: npm run build && npm test
import { test } from "node:test";
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import * as path from "node:path";
import { fileURLToPath } from "node:url";
import { App, RpcError, ErrorCodes, topicMatches } from "../dist/index.js";
import { fakeDaemon, rpcErr, until, NO_REPLY } from "./fake-daemon.mjs";

const here = path.dirname(fileURLToPath(import.meta.url));

test("request: retries relay_down / timeout / busy with the same key, across a reconnect", async () => {
  let n = 0;
  const d = await fakeDaemon((method, params, conn) => {
    if (method !== "bus.request") return undefined;
    n += 1;
    if (n === 1) throw rpcErr(ErrorCodes.Busy, "busy", "slow down", "rate");
    if (n === 2) throw rpcErr(ErrorCodes.Timeout, "timeout", "hub timed out");
    if (n === 3) {
      conn.destroy(); // the daemon restarts mid-request: RelayDown, then a new socket
      return NO_REPLY;
    }
    if (n === 4) throw rpcErr(ErrorCodes.RelayDown, "relay_down", "hub down", "no_route");
    return { reply: { id: "b-1", prompt: "fix it" } };
  });
  const app = new App(d.env());
  try {
    const t0 = Date.now();
    const bead = await app.request({ role: "server" }, "beads.claim", { worker: "forge" }, { timeout: "20s" });
    assert.deepEqual(bead, { id: "b-1", prompt: "fix it" });
    const reqs = d.calls("bus.request");
    assert.equal(reqs.length, 5);
    const keys = new Set(reqs.map((r) => r.params.key));
    assert.equal(keys.size, 1, `one key across retries, got ${[...keys]}`);
    assert.match([...keys][0], /^[0-9A-HJKMNP-TV-Z]{26}$/, "a ULID was minted");
    for (const r of reqs) {
      assert.equal(r.params.to, "role:beads-fleet/server");
      assert.equal(r.params.topic, "beads.claim");
      assert.ok(r.params.timeout_ms > 0 && r.params.timeout_ms <= 20_000);
    }
    assert.ok(new Set(reqs.map((r) => r.conn)).size >= 2, "retried on a new connection");
    assert.equal(d.calls("app.hello").length, 2, "said hello again after the reconnect");
    // backoff 200 + 400 + 800 + 1600 ms (+ reconnect) ≈ 3 s
    assert.ok(Date.now() - t0 >= 2_900, `backoff applied (${Date.now() - t0} ms)`);

    // a given key is used as is
    n = 10;
    await app.request("mac", "x.y", null, { key: "k-given" });
    assert.equal(d.calls("bus.request").at(-1).params.key, "k-given");
    assert.equal(d.calls("bus.request").at(-1).params.to, "mac");
  } finally {
    app.close();
    d.close();
  }
});

test("request: non-retryable errors surface at once; retryable ones until the deadline", async () => {
  let mode = "denied";
  const d = await fakeDaemon((method) => {
    if (method !== "bus.request") return undefined;
    if (mode === "denied") throw rpcErr(ErrorCodes.PermissionDenied, "permission_denied", "no rule", "denied");
    // data.code wins over the number (f16: read data.code first)
    if (mode === "named") throw { code: -32603, message: "odd", data: { code: "not_found", reason: "no_instance" } };
    throw rpcErr(ErrorCodes.Busy, "busy", "busy");
  });
  const app = new App(d.env());
  try {
    await assert.rejects(app.request({ node: "atlas" }, "a.b", {}), (e) => e instanceof RpcError && e.kind === "permission_denied" && e.reason === "denied" && !e.retryable);
    assert.equal(d.calls("bus.request").length, 1);
    assert.equal(d.calls("bus.request")[0].params.to, "atlas");

    mode = "named";
    await assert.rejects(app.request({ role: "server" }, "a.b", {}), (e) => e.kind === "not_found" && e.reason === "no_instance");
    assert.equal(d.calls("bus.request").length, 2);

    mode = "busy";
    const t0 = Date.now();
    await assert.rejects(app.request({ role: "server" }, "a.b", {}, { timeout: 700 }), (e) => e.kind === "busy");
    const took = Date.now() - t0;
    assert.ok(took >= 600 && took < 2_000, `gave up at the deadline (${took} ms)`);
    const busy = d.calls("bus.request").slice(2);
    assert.ok(busy.length >= 3, `retried (${busy.length})`);
    assert.equal(new Set(busy.map((r) => r.params.key)).size, 1);
  } finally {
    app.close();
    d.close();
  }
});

test("backoff: 200 ms → 5 s by default; AppOpts.backoff shortens retries and keeps one key (f47)", async () => {
  let n = 0;
  const d = await fakeDaemon((method) => {
    if (method !== "bus.request") return undefined;
    n += 1;
    if (n <= 5) throw rpcErr(ErrorCodes.Busy, "busy", "busy");
    return { reply: "ok" };
  });
  assert.deepEqual(new App(d.env()).backoffMs, [200, 5_000], "production default unchanged");
  const app = new App(d.env(), { backoff: [20, "40ms"] });
  try {
    assert.deepEqual(app.backoffMs, [20, 40]);
    const t0 = Date.now();
    assert.equal(await app.request({ role: "server" }, "a.b", {}, { timeout: "10s" }), "ok");
    const took = Date.now() - t0;
    // 20 + 40 + 40 + 40 + 40 ms (the default would be 200 + 400 + 800 + 1600 + 3200)
    assert.ok(took >= 170 && took < 1_500, `short backoff applied (${took} ms)`);
    const reqs = d.calls("bus.request");
    assert.equal(reqs.length, 6);
    assert.equal(new Set(reqs.map((r) => r.params.key)).size, 1, "one key across retries");
  } finally {
    app.close();
    d.close();
  }
});

test("serve: replies with ok, handler throws become error replies, patterns accumulate", async () => {
  const d = await fakeDaemon();
  const app = new App(d.env());
  try {
    await app.serve("beads.claim", (msg) => ({ id: "b-7", worker: msg.data.worker }));
    await app.serve("beads.*", (msg) => {
      if (msg.topic === "beads.gone") throw RpcError.of("not_found", "no such bead", "no_instance");
      if (msg.topic === "beads.void") return undefined;
      throw new Error("disk on fire");
    });
    assert.deepEqual(d.calls("bus.serve").map((c) => c.params.patterns), [["beads.claim"], ["beads.claim", "beads.*"]]);

    const ask = (id, topic) => d.push("bus.request", { id, msg: { id, topic, kind: "request", from: "atlas", app: "beads-fleet", key: "k", data: { worker: "forge" } } });
    ask("r1", "beads.claim");
    ask("r2", "beads.gone");
    ask("r3", "beads.boom");
    ask("r4", "other.topic");
    ask("r5", "beads.void");
    await until(() => d.calls("bus.respond").length === 5, 5000, "5 responds");
    const by = Object.fromEntries(d.calls("bus.respond").map((c) => [c.params.id, c.params]));
    assert.deepEqual(by.r1, { id: "r1", ok: { id: "b-7", worker: "forge" } });
    assert.deepEqual(by.r2, { id: "r2", err: { code: "not_found", message: "no such bead", reason: "no_instance" } });
    assert.deepEqual(by.r3, { id: "r3", err: { code: "internal", message: "disk on fire" } });
    assert.equal(by.r4.err.code, "not_found");
    assert.deepEqual(by.r5, { id: "r5", ok: null });

    // a serve pattern outside the role's `serve`: the daemon's InvalidParams surfaces, not kept
    d.handle = (m) => (m === "bus.serve" ? Promise.reject(rpcErr(ErrorCodes.InvalidParams, "invalid_params", "not in serve")) : undefined);
    await assert.rejects(app.serve("mmux.kv.get", () => 1), (e) => e.kind === "invalid_params");
  } finally {
    app.close();
    d.close();
  }
});

test("on: signals reach matching handlers only", async () => {
  const d = await fakeDaemon();
  const app = new App(d.env());
  try {
    const got = [];
    await app.on("health.*", (m) => got.push(["a", m.topic, m.from]));
    await app.on("health.report.**", (m) => got.push(["b", m.topic]));
    assert.deepEqual(d.calls("bus.on").at(-1).params.patterns, ["health.*", "health.report.**"]);
    d.push("bus.signal", { msg: { id: "s1", topic: "health.ping", kind: "signal", from: "atlas", app: "x", key: "", data: {} } });
    d.push("bus.signal", { msg: { id: "s2", topic: "health.report.cpu", kind: "signal", from: "forge", app: "x", key: "", data: {} } });
    await until(() => got.length === 2);
    assert.deepEqual(got, [["a", "health.ping", "atlas"], ["b", "health.report.cpu"]]);
  } finally {
    app.close();
    d.close();
  }
});

test("keepAlive: one request per interval, nothing after stop", async () => {
  const d = await fakeDaemon((m) => (m === "bus.request" ? { reply: { ok: true } } : undefined));
  const app = new App(d.env());
  try {
    await app.ready();
    const t0 = Date.now();
    const ka = app.keepAlive({ role: "server" }, "beads.renew", { id: "b-1" }, "100ms");
    await until(() => d.calls("bus.request").length >= 4, 3000, "4 renewals");
    const elapsed = Date.now() - t0;
    assert.ok(elapsed >= 380, `paced by the interval (${elapsed} ms for 4)`);
    ka.stop();
    const n = d.calls("bus.request").length;
    await new Promise((r) => setTimeout(r, 350));
    assert.equal(d.calls("bus.request").length, n, "stopped");
    for (const c of d.calls("bus.request")) assert.deepEqual([c.params.topic, c.params.to, c.params.data], ["beads.renew", "role:beads-fleet/server", { id: "b-1" }]);
    assert.equal(ka.beats, n);
    assert.throws(() => app.keepAlive("mac", "x", {}, "soon"), (e) => e.kind === "invalid_params");

    // lease_lost stops it and calls onLost once
    d.handle = (m) => (m === "bus.request" ? Promise.reject(rpcErr(ErrorCodes.NotFound, "not_found", "lease gone", "lease_lost")) : undefined);
    const lostCalls = [];
    const ka2 = app.keepAlive({ role: "server" }, "beads.renew", {}, 50, (e) => lostCalls.push(e.reason));
    await until(() => lostCalls.length === 1, 3000, "onLost");
    await new Promise((r) => setTimeout(r, 200));
    assert.deepEqual(lostCalls, ["lease_lost"]);
    assert.equal(ka2.beats, 1);
    assert.equal(ka2.lost.reason, "lease_lost");
  } finally {
    app.close();
    d.close();
  }
});

test("reconnect: a dropped socket comes back by itself and re-serves, re-listens, re-watches", async () => {
  const d = await fakeDaemon((m) => (m === "kv.watch" ? {} : undefined));
  const app = new App(d.env());
  try {
    await app.serve("beads.*", (m) => ({ echo: m.data }));
    await app.on("tick", () => {});
    const changes = [];
    await app.kv.watch("cfg/", (c) => changes.push(c));
    assert.equal(d.calls("app.hello").length, 1);

    d.kick(); // daemon restart
    await until(() => d.calls("app.hello").length === 2, 5000, "hello again");
    await until(() => d.calls("bus.serve").length === 2 && d.calls("bus.on").length === 2 && d.calls("kv.watch").length === 2, 5000, "re-registered");
    const last = (m) => d.calls(m).at(-1);
    assert.deepEqual(last("bus.serve").params, { patterns: ["beads.*"] });
    assert.deepEqual(last("bus.on").params, { patterns: ["tick"] });
    assert.deepEqual(last("kv.watch").params, { prefix: "cfg/", scope: "local" });
    assert.notEqual(last("bus.serve").conn, d.calls("bus.serve")[0].conn);

    // a request on the new connection is answered there
    d.push("bus.request", { id: "q1", msg: { id: "q1", topic: "beads.list", kind: "request", from: "mac", app: "beads-fleet", key: "", data: 42 } });
    await until(() => d.calls("bus.respond").length === 1, 5000, "respond");
    assert.deepEqual(d.calls("bus.respond")[0].params, { id: "q1", ok: { echo: 42 } });
    d.push("kv.changed", { key: "cfg/a", rev: 3, value: 1, scope: "local" });
    d.push("kv.changed", { key: "other", rev: 1, value: 1, scope: "local" });
    d.push("kv.changed", { key: "cfg/a", rev: 4, value: null, scope: "fleet" });
    await until(() => changes.length >= 1);
    await new Promise((r) => setTimeout(r, 50));
    assert.deepEqual(changes, [{ key: "cfg/a", rev: 3, value: 1, scope: "local" }]);
  } finally {
    app.close();
    d.close();
  }
});

test("kv, queue, panes, agents, secrets, streams map onto the app socket methods", async () => {
  const d = await fakeDaemon((m, p) => {
    switch (m) {
      case "kv.get": return p.key === "none" ? null : { key: p.key, value: 1, rev: 2, updated_ms: 5 };
      case "kv.put": return { rev: 3 };
      case "kv.del": return { deleted: true };
      case "kv.list": return [];
      case "queue.put": return { id: "q-1" };
      case "queue.claim": return [{ id: "q-1", data: { n: 1 }, lease: "L1", expires_ms: 99, attempt: 1 }];
      case "queue.heartbeat": return { expires_ms: 123 };
      case "queue.stats": return { ready: 0, leased: 1, done: 0, dead: 0 };
      case "bus.request": return { reply: { id: "q-2" } };
      case "pane.spawn": return { pane: "01JEX0000000000000000PANE7", address: "t7", session: "s1" };
      case "agents.wait": return { agent: { pane: p.pane, state: "done", detail: "fixed the bug", address: "t7", app: "claude", label: "Claude Code" } };
      case "secret.get": return { value: "s3cret" };
      default: return undefined;
    }
  });
  const app = new App(d.env());
  try {
    assert.deepEqual(await app.kv.get("a"), { key: "a", value: 1, rev: 2, updated_ms: 5 });
    assert.equal(await app.kv.get("none"), null);
    assert.equal(await app.fleetKv.put("a", { x: 1 }, { ifRev: 2 }), 3);
    assert.equal(await app.kv.del("a"), true);
    await app.kv.list("p/", { limit: 10 });
    const last = (m) => d.calls(m).at(-1).params;
    assert.deepEqual(last("kv.put"), { key: "a", value: { x: 1 }, if_rev: 2, scope: "fleet" });
    assert.deepEqual(last("kv.list"), { prefix: "p/", limit: 10, scope: "local" });

    const q = app.queue("work");
    assert.equal(await q.put({ n: 1 }, { key: "k1", priority: 2 }), "q-1");
    assert.deepEqual(last("queue.put"), { data: { n: 1 }, key: "k1", priority: 2, queue: "work" });
    const [l] = await q.claim({ max: 4, lease: "2s" });
    assert.deepEqual(last("queue.claim"), { max: 4, lease_ms: 2000, queue: "work" });
    assert.equal(await q.heartbeat(l.lease, "1m"), 123);
    assert.deepEqual(last("queue.heartbeat"), { lease: "L1", lease_ms: 60_000, queue: "work" });
    await q.ack(l.lease, { ok: 1 });
    await q.nack("L2", { retryIn: "5s" });
    assert.deepEqual(last("queue.nack"), { lease: "L2", retry_in_ms: 5000, queue: "work" });
    // another role's queue goes over the bus to the hosting role
    assert.equal(await app.queueAt("work", "server").put({ n: 2 }), "q-2");
    assert.deepEqual([last("bus.request").to, last("bus.request").topic, last("bus.request").data], ["role:beads-fleet/server", "mmux.queue.work.put", { data: { n: 2 } }]);
    await app.fleetKvAt("server").get("cfg");
    assert.deepEqual([last("bus.request").topic, last("bus.request").data], ["mmux.kv.get", { key: "cfg" }]);

    const pane = await app.panes.spawn(["claude", "fix it"], { cwd: "/src" });
    assert.deepEqual(last("pane.spawn"), { argv: ["claude", "fix it"], cwd: "/src" });
    const out = await app.agents.waitDone(pane, { timeout: "1m" });
    assert.equal(out.summary, "fixed the bug");
    assert.deepEqual([last("agents.wait").pane, last("agents.wait").states, last("agents.wait").timeout_ms], ["01JEX0000000000000000PANE7", ["done"], 60_000]);
    assert.equal(await app.secrets.get("DB_TOKEN"), "s3cret");
    await app.exposes.open("board");
    assert.deepEqual([last("bus.request").to, last("bus.request").topic, last("bus.request").data], ["mac", "mmux.expose.open", { name: "board" }]);
    await assert.rejects(app.sleep("soon"), (e) => e.kind === "invalid_params");
  } finally {
    app.close();
    d.close();
  }
});

test("streams: open connects to the one-shot socket; incoming streams are accepted by name", async () => {
  const fs = await import("node:fs");
  const net = await import("node:net");
  const dir = fs.mkdtempSync(path.join("/tmp", "mmf"));
  const oneShot = (file, onConn) => {
    const srv = net.createServer((c) => {
      srv.close(); // one connection only, as the daemon's
      onConn(c);
    });
    return new Promise((r) => srv.listen(path.join(dir, file), () => r(path.join(dir, file))));
  };
  let openPath, acceptPath;
  const d = await fakeDaemon((m, p) => {
    if (m === "stream.open") return { stream: "st1", path: openPath };
    if (m === "stream.accept") return { stream: p.stream, path: acceptPath };
    return undefined;
  });
  const app = new App(d.env());
  try {
    openPath = await oneShot("o.sock", (c) => c.on("data", (b) => c.write(Buffer.concat([Buffer.from("echo:"), b]))));
    const s = await app.streams.open({ role: "server" }, "logs");
    assert.deepEqual(d.calls("stream.open")[0].params, { to: "role:beads-fleet/server", name: "logs" });
    assert.equal(s.id, "st1");
    s.socket.write("hi");
    const got = await new Promise((r) => s.socket.once("data", (b) => r(String(b))));
    assert.equal(got, "echo:hi");
    s.socket.destroy();

    let peer;
    acceptPath = await oneShot("a.sock", (c) => (peer = c));
    const accepted = new Promise((r) => app.streams.accept("logs", (st) => r(st)));
    await app.ready();
    d.push("stream.incoming", { stream: "st2", name: "logs", from: "atlas", role: "server", path: acceptPath });
    const st = await accepted;
    assert.deepEqual([st.id, st.name, st.from, st.role], ["st2", "logs", "atlas", "server"]);
    assert.deepEqual(d.calls("stream.accept")[0].params, { stream: "st2" });
    st.socket.write("up");
    await until(() => peer);
    const b = await new Promise((r) => peer.once("data", (x) => r(String(x))));
    assert.equal(b, "up");
    st.socket.destroy();
  } finally {
    app.close();
    d.close();
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

test("agents.waitDone without a timeout asks again after the daemon's timeout", async () => {
  let n = 0;
  const d = await fakeDaemon((m, p) => {
    if (m !== "agents.wait") return undefined;
    n += 1;
    if (n < 3) throw rpcErr(ErrorCodes.Timeout, "timeout", "not yet");
    return { agent: { pane: p.pane, state: "done", detail: null } };
  });
  const app = new App(d.env());
  try {
    const out = await app.agents.waitDone(3);
    assert.equal(n, 3);
    assert.equal(out.summary, "");
    assert.equal(d.calls("agents.wait")[0].params.timeout_ms, 3_600_000);
  } finally {
    app.close();
    d.close();
  }
});

test("topicMatches follows the daemon's pattern rules", () => {
  for (const [p, t] of [["a.*", "a.b"], ["a.**", "a.b.c"], ["a.b", "a.b"], ["*", "x"]]) assert.ok(topicMatches(p, t), `${p} ~ ${t}`);
  for (const [p, t] of [["a.*", "a.b.c"], ["a.**", "a"], ["a.b", "a.c"], ["*", "x.y"]]) assert.ok(!topicMatches(p, t), `${p} !~ ${t}`);
});

/** Spawn a service child on the fake daemon; resolves {code, signal, out, ms} on exit. */
function child(script, env) {
  const p = spawn(process.execPath, [script], { env: { ...process.env, ...env }, stdio: ["ignore", "pipe", "pipe"] });
  let out = "";
  p.stdout.on("data", (b) => (out += b));
  p.stderr.on("data", (b) => (out += b));
  const exited = new Promise((resolve) => p.on("exit", (code, signal) => resolve({ code, signal, out })));
  return { p, exited, out: () => out };
}

test("loop + SIGTERM: the current run finishes, then exit 0 well within 5 s", async () => {
  const d = await fakeDaemon((m) => (m === "bus.request" ? new Promise((r) => setTimeout(() => r({ reply: "ok" }), 800)) : undefined));
  try {
    const c = child(path.join(here, "fixtures/loop-child.mjs"), d.env({ MODE: "finish" }));
    await until(() => d.calls("bus.request").length === 1, 10_000, "first request");
    const t0 = Date.now();
    c.p.kill("SIGTERM"); // mid-request
    const r = await c.exited;
    const took = Date.now() - t0;
    assert.equal(r.code, 0, r.out);
    assert.match(r.out, /done 1/, "the run in flight finished");
    assert.doesNotMatch(r.out, /start 2/, "no new run");
    assert.ok(took < 2_500, `the 10 s sleep woke early (${took} ms)`);
  } finally {
    d.close();
  }
});

test("loop + SIGTERM: a run that never ends is cut at 4 s (before mmuxd's 5 s SIGKILL), exit 0", async () => {
  const d = await fakeDaemon();
  try {
    const c = child(path.join(here, "fixtures/loop-child.mjs"), d.env({ MODE: "hang" }));
    await until(() => /start 1/.test(c.out()), 10_000, "first run");
    const t0 = Date.now();
    c.p.kill("SIGTERM");
    const r = await c.exited;
    const took = Date.now() - t0;
    assert.equal(r.code, 0, r.out);
    assert.ok(took >= 3_800 && took < 4_900, `grace ${took} ms`);
  } finally {
    d.close();
  }
});

test("loop: a throwing run is logged, then the next one starts after 1 s", async () => {
  const d = await fakeDaemon();
  let exited = null;
  const app = new App(d.env(), { exit: (code) => (exited = code) });
  try {
    const starts = [];
    void app.loop(async () => {
      starts.push(Date.now());
      if (starts.length === 1) throw new Error("claim failed");
      if (starts.length === 2) app.stop();
    });
    await until(() => exited !== null, 5000, "exit");
    assert.equal(exited, 0);
    assert.equal(starts.length, 2);
    assert.ok(starts[1] - starts[0] >= 950, `paused ${starts[1] - starts[0]} ms`);
    assert.deepEqual(d.calls("log").map((c) => [c.params.level, c.params.msg]), [["error", "loop: claim failed"]]);
  } finally {
    app.close();
    d.close();
  }
});

test("the design's worker runs as written: claim, renew, spawn, wait, done, then SIGTERM → 0", { skip: !process.features?.typescript && "node cannot strip types" }, async () => {
  let claims = 0;
  const d = await fakeDaemon((m, p) => {
    switch (m) {
      case "app.hello": return { app: "beads-fleet", role: "worker", node: "devbox-7", version: "5f2c9a1e", config: { max_agents: 2 }, grants: ["pane.spawn", "agents.read"] };
      case "bus.request":
        if (p.topic === "beads.claim") return { reply: ++claims === 1 ? { id: "mr-1", prompt: "fix the bug", repo: "/src/app" } : null };
        return { reply: { ok: true } };
      case "pane.spawn": return { pane: "01JEX000000000000000PANE11", address: "t11", session: "s" };
      case "agents.wait": return new Promise((r) => setTimeout(() => r({ agent: { pane: p.pane, state: "done", detail: "fixed it" } }), 300));
      default: return undefined;
    }
  });
  try {
    const c = child(path.join(here, "design-worker.ts"), d.env({ MMUX_NODE: "devbox-7" }));
    await until(() => d.calls("bus.request").filter((r) => r.params.topic === "beads.claim").length >= 2, 10_000, c.out() || "second claim");
    const reqs = d.calls("bus.request").map((r) => r.params);
    const claim = reqs.find((r) => r.topic === "beads.claim");
    assert.deepEqual(claim.data, { worker: "devbox-7", max: 2 });
    assert.equal(claim.timeout_ms <= 30_000, true);
    assert.deepEqual(d.calls("pane.spawn")[0].params, { argv: ["claude", "fix the bug"], cwd: "/src/app" });
    const done = reqs.find((r) => r.topic === "beads.done");
    assert.deepEqual(done.data, { id: "mr-1", summary: "fixed it" });
    assert.equal(done.durable, true);
    c.p.kill("SIGTERM"); // asleep for 10 s after an empty claim
    const r = await c.exited;
    assert.equal(r.code, 0, r.out);
  } finally {
    d.close();
  }
});

test("targets (GH #9): a string is a role, {role}, {node}, \"mac\"; anything else is invalid_params on every method", async () => {
  const d = await fakeDaemon((m) => {
    if (m === "bus.request") return { reply: "ok" };
    if (m === "bus.signal") return { id: "s1", queued: false };
    if (m === "stream.open") throw rpcErr(ErrorCodes.NotFound, "not_found", "no stream here");
    return undefined;
  });
  const app = new App(d.env());
  try {
    const ok = [
      ["hub", "role:beads-fleet/hub"],
      [{ role: "hub" }, "role:beads-fleet/hub"],
      [{ node: "atlas" }, "atlas"],
      ["mac", "mac"],
      [{ role: "mac" }, "role:beads-fleet/mac"],
    ];
    for (const [target, to] of ok) {
      assert.equal(app.wire(target), to);
      assert.equal(await app.request(target, "t.req", { n: 1 }), "ok");
      assert.equal(d.calls("bus.request").at(-1).params.to, to, `request ${JSON.stringify(target)}`);
      await app.signal(target, "t.sig");
      assert.equal(d.calls("bus.signal").at(-1).params.to, to, `signal ${JSON.stringify(target)}`);
      await assert.rejects(app.streams.open(target, "logs"), (e) => e.kind === "not_found");
      assert.equal(d.calls("stream.open").at(-1).params.to, to, `stream.open ${JSON.stringify(target)}`);
      app.keepAlive(target, "t.beat", null, "1h").stop();
    }
    await app.signal(null, "t.all");
    assert.equal("to" in d.calls("bus.signal").at(-1).params, false, "null signal = broadcast");

    const sent = () => d.calls("bus.request").length + d.calls("bus.signal").length + d.calls("stream.open").length;
    const before = sent();
    const bad = (e) => e instanceof RpcError && e.code === ErrorCodes.InvalidParams && e.kind === "invalid_params" && /target must be \{role\}, \{node\} or "mac"/.test(e.message);
    for (const target of [42, null, {}, undefined, "", { role: "" }, { node: 7 }, { role: "a", node: "b" }, [], true]) {
      const what = `target ${String(JSON.stringify(target))}`;
      assert.throws(() => app.wire(target), bad, what);
      await assert.rejects(app.request(target, "t.req"), bad, `request ${what}`);
      if (target !== null) await assert.rejects(app.signal(target, "t.sig"), bad, `signal ${what}`);
      await assert.rejects(app.streams.open(target, "logs"), bad, `stream.open ${what}`);
      assert.throws(() => app.keepAlive(target, "t.beat", null, "1h"), bad, `keepAlive ${what}`);
    }
    assert.equal(sent(), before, "an invalid target never reaches the daemon");
  } finally {
    app.close();
    d.close();
  }
});
