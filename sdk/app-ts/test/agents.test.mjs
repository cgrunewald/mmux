// f51: app.agents — agent sessions (CONTRACTS §17) on this node and any other (§18).
// Part 1 runs against the fake app socket (npm test). Part 2 ("live:") runs only when
// MMUX_AGENTS_LIVE={"host": <omarchy agt/host socket>, "caller": <atlas agt/caller socket>, "log": <fake log>}
// is set: crates/mmux-app-sdk/tests/agents.rs (live_ts_suite) sets it, on in-process daemons with fake-claude.
import { test } from "node:test";
import assert from "node:assert/strict";
import * as net from "node:net";
import * as fs from "node:fs";
import * as path from "node:path";
import * as os from "node:os";
import { App, RpcError, ErrorCodes, AgentsApi, AgentSession, HumanHasControl, wireFilter, Machine } from "../dist/index.js";
import { fakeDaemon, rpcErr, until } from "./fake-daemon.mjs";

const SID = "as-01J0000000000000000000000S";

function record(extra = {}) {
  return { id: SID, node: "forge", pane: "01J00000000000000000000000", address: "t1", harness: "claude", cwd: "/w", argv_hint: "claude", started_by: { kind: "app", app: "beads-fleet", role: "worker" }, controller: { app: "beads-fleet", role: "worker", node: "forge" }, mode: "auto", state: "idle", tags: {}, created_ms: 1, updated_ms: 1, seq: 0, ...extra };
}

const ev = (seq, kind) => JSON.stringify({ session: SID, seq, at: seq, source: "daemon", ...kind }) + "\n";

/** A stream socket: connection n gets `script(n, since)` lines, then EOF unless `hold`. */
async function streamServer(script) {
  const dir = fs.mkdtempSync(path.join("/tmp", "mas"));
  const p = path.join(dir, "ev.sock");
  const since = [];
  const held = [];
  let n = 0;
  const server = net.createServer((c) => {
    c.on("error", () => {});
    const { lines, hold } = script(n++, since.at(-1) ?? 0);
    for (const l of lines) c.write(l);
    if (hold) held.push(c);
    else c.end();
  });
  await new Promise((r) => server.listen(p, r));
  return {
    path: p,
    since,
    close() {
      for (const c of held) c.destroy();
      server.close();
      fs.rmSync(dir, { recursive: true, force: true });
    },
  };
}

async function withApp(handle, fn) {
  const d = await fakeDaemon(handle);
  const app = new App(d.env(), { exit: () => {} });
  try {
    await app.ready();
    await fn(app, d);
  } finally {
    app.close();
    d.close();
  }
}

// ============================================================ part 1: the fake app socket

test("start with tools: served first, decls sent, calls dispatched by session; errors and timeouts", async () => {
  await withApp(
    (m) => (m === "agents.start" ? record() : undefined),
    async (app, d) => {
      assert.ok(app.agents instanceof AgentsApi);
      const seen = [];
      const s = await app.agents.start({
        harness: "claude",
        prompt: "fix it",
        tags: { bead: "7" },
        tools: [
          { name: "note", description: "write a note", input: { type: "object" }, timeout: "5s", handler: (a, call) => (seen.push([call.session, call.tool, a]), { saved: a.text }) },
          { name: "boom", handler: () => { throw RpcError.of("not_found", "no such bead"); } },
          { name: "slow", timeout: 200, handler: () => new Promise((r) => setTimeout(() => r(1), 3000)) },
        ],
      });
      assert.ok(s instanceof AgentSession);
      assert.equal(s.id, SID);
      const order = d.seen.map((x) => x.method);
      assert.ok(order.indexOf("bus.serve") < order.indexOf("agents.start"), order.join(","));
      assert.deepEqual(d.calls("bus.serve")[0].params.patterns, ["agent.tool.*"]);
      const p = d.calls("agents.start")[0].params;
      assert.deepEqual([p.harness, p.prompt, p.tags], ["claude", "fix it", { bead: "7" }]);
      assert.deepEqual(p.tools[0], { name: "note", description: "write a note", input_schema: { type: "object" }, timeout_ms: 5000 });

      const respond = async (id, topic, args) => {
        d.push("bus.request", { id, msg: { id, topic, kind: "request", from: "omarchy", app: "beads-fleet", key: "", data: { session: SID, args } } });
        return (await until(() => d.calls("bus.respond").find((c) => c.params.id === id), 5000, `respond ${id}`)).params;
      };
      assert.deepEqual((await respond("r1", "agent.tool.note", { text: "hi" })).ok, { saved: "hi" });
      assert.deepEqual(seen, [[SID, "note", { text: "hi" }]]);
      assert.equal((await respond("r2", "agent.tool.boom", {})).err.code, "not_found");
      const t0 = Date.now();
      assert.equal((await respond("r3", "agent.tool.slow", {})).err.code, "timeout");
      assert.ok(Date.now() - t0 < 2000, "the per-tool timeout answers");
      assert.equal((await respond("r4", "agent.tool.nope", {})).err.code, "not_found");
    },
  );
});

test("a role without serve = [\"agent.tool.*\"]: start with tools fails clearly, nothing starts", async () => {
  await withApp(
    (m) => {
      if (m === "bus.serve") throw rpcErr(ErrorCodes.InvalidParams, "invalid_params", "agent.tool.* is not in this role's serve list");
      if (m === "agents.start") return record();
    },
    async (app, d) => {
      const e = await app.agents.start({ harness: "claude", tools: [{ name: "x", handler: () => null }] }).catch((e) => e);
      assert.ok(e instanceof RpcError, String(e));
      assert.equal(e.kind, "invalid_params");
      assert.equal(e.reason, "serve_missing");
      assert.match(e.message, /serve = \["agent\.tool\.\*"\]/);
      assert.equal(d.calls("agents.start").length, 0);
      await app.agents.start({ harness: "claude" }); // without tools: fine
    },
  );
});

test("daemon restart: bus.serve and agents.tools.add again on the new connection, no app code", async () => {
  let gone = false;
  await withApp(
    (m) => {
      if (m === "agents.start") return record();
      if (m === "agents.tools.add" && gone) throw rpcErr(ErrorCodes.NotFound, "not_found", "exited", "exited");
    },
    async (app, d) => {
      const s = await app.agents.start({ harness: "claude", tools: [{ name: "note", handler: (a) => a }] });
      await s.tools.add([{ name: "more", handler: () => "more" }]);
      const first = d.calls("app.hello")[0].conn;
      d.kick();
      const add = await until(() => d.seen.find((c) => c.method === "agents.tools.add" && c.conn !== first), 10000, "tools re-added");
      assert.equal(add.params.session, SID);
      assert.deepEqual(add.params.tools.map((t) => t.name).sort(), ["more", "note"]);
      assert.ok(d.seen.some((c) => c.method === "bus.serve" && c.conn === add.conn), "served again");
      d.push("bus.request", { id: "r1", msg: { id: "r1", topic: "agent.tool.more", kind: "request", from: "forge", app: "beads-fleet", key: "", data: { session: SID, args: {} } } });
      assert.equal((await until(() => d.calls("bus.respond").find((c) => c.params.id === "r1"))).params.ok, "more");
      // an exited session is forgotten after one refused re-add
      gone = true;
      d.kick();
      await until(() => d.calls("agents.tools.add").length >= 3, 10000, "re-add tried");
      gone = false;
      const n = d.calls("agents.tools.add").length;
      const hellos = d.calls("app.hello").length;
      d.kick();
      await until(() => d.calls("app.hello").length > hellos, 10000, "reconnected");
      await new Promise((r) => setTimeout(r, 200));
      assert.equal(d.calls("agents.tools.add").length, n, "not re-added");
    },
  );
});

test("events(): EOF and lagged reopen from the last seq — no gap, no dup", async () => {
  const all = [1, 2, 3, 4, 5, 6].map((s) => ev(s, { kind: "state", state: "working" })).concat([ev(7, { kind: "exited", code: 0 })]);
  const srv = await streamServer((n, since) => {
    const rest = all.slice(since);
    if (n === 0) return { lines: rest.slice(0, 3), hold: false };
    if (n === 1) return { lines: [...rest.slice(0, 2), JSON.stringify({ error: "lagged" }) + "\n"], hold: true };
    return { lines: rest, hold: true };
  });
  try {
    await withApp(
      (m, p) => {
        if (m === "agents.events") {
          srv.since.push(p.since_seq);
          return { stream: "s", path: srv.path, node: "forge" };
        }
        if (m === "agents.sessions.get") return record({ seq: 7 });
      },
      async (app) => {
        const st = app.agents.session(SID).events();
        const got = [];
        for await (const e of st) got.push(e.seq);
        assert.deepEqual(got, [1, 2, 3, 4, 5, 6, 7]);
        assert.deepEqual(srv.since, [0, 3, 5]);
        assert.deepEqual([st.reconnects, st.gaps, st.lastSeq], [2, 0, 7]);
      },
    );
  } finally {
    srv.close();
  }
});

test("human_has_control → HumanHasControl; retryAfterRelease waits for mode auto then sends again", async () => {
  const srv = await streamServer(() => ({ lines: [ev(5, { kind: "human_input" }), ev(6, { kind: "mode", mode: "auto" })], hold: true }));
  let sends = 0;
  try {
    await withApp(
      (m) => {
        if (m === "agents.send" && sends++ === 0) throw rpcErr(ErrorCodes.Busy, "busy", "a human has control", "human_has_control");
        if (m === "agents.sessions.get") return record({ mode: "human", seq: 4 });
        if (m === "agents.events") return { path: srv.path };
      },
      async (app, d) => {
        const s = app.agents.session(SID);
        const e = await s.send("go on").catch((e) => e);
        assert.ok(e instanceof HumanHasControl, String(e));
        assert.ok(e instanceof RpcError);
        assert.deepEqual([e.kind, e.reason], ["busy", "human_has_control"]);
        await e.retryAfterRelease({ timeout: "5s" });
        assert.equal(sends, 2);
        assert.equal(d.calls("agents.events")[0].params.since_seq, 4);
        assert.deepEqual(d.calls("agents.send")[1].params, { session: SID, text: "go on" });
      },
    );
  } finally {
    srv.close();
  }
});

test("filters: own keys get <app>/, keys with / and rawTags pass as given; watch reads changes", async () => {
  assert.deepEqual(wireFilter("beads-fleet", { tags: { bead: "7", "other/k": "*" }, rawTags: { team: "blue" }, state: "idle" }), { tags: { "beads-fleet/bead": "7", "other/k": "*", team: "blue" }, state: "idle" });
  assert.deepEqual(wireFilter("a"), {});
  const srv = await streamServer(() => ({ lines: [JSON.stringify({ session: record({ tags: { "beads-fleet/bead": "7" } }) }) + "\n", JSON.stringify({ session: record(), removed: true }) + "\n"], hold: true }));
  try {
    await withApp(
      (m) => {
        if (m === "agents.sessions.list") return [record()];
        if (m === "agents.watch") return { path: srv.path };
      },
      async (app, d) => {
        assert.equal((await app.agents.sessions.list({ tags: { bead: "7" } }))[0].id, SID);
        assert.deepEqual(d.calls("agents.sessions.list")[0].params, { tags: { "beads-fleet/bead": "7" } });
        const w = app.agents.sessions.watch({ tags: { bead: "*" } });
        const got = [];
        for await (const c of w) {
          got.push([c.session.id, Boolean(c.removed)]);
          if (got.length === 2) w.close();
        }
        assert.deepEqual(got, [[SID, false], [SID, true]]);
        assert.deepEqual(d.calls("agents.watch")[0].params, { tags: { "beads-fleet/bead": "*" } });
      },
    );
  } finally {
    srv.close();
  }
});

test("machine(node).agents / machines(sel).agents.sessions.list go through remote.call", async () => {
  await withApp(
    (m, p) => {
      if (m === "remote.nodes") return { nodes: ["forge", "omarchy"] };
      if (m === "agents.sessions.list") return [];
      if (m === "remote.call" && p.node === "omarchy") {
        if (p.method === "agents.start") return record({ node: "omarchy" });
        if (p.method === "agents.sessions.list") return [record({ node: "omarchy" })];
        if (p.method === "agents.approve") return {};
      }
    },
    async (app, d) => {
      const om = app.machine("omarchy");
      assert.ok(om instanceof Machine);
      const s = await om.agents.start({ harness: "claude", tags: { bead: "1" }, tools: [{ name: "note", handler: () => "ok" }] });
      assert.equal(s.node, "omarchy");
      const rc = d.calls("remote.call")[0].params;
      assert.deepEqual([rc.node, rc.method, rc.params.tags], ["omarchy", "agents.start", { bead: "1" }]);
      assert.ok(d.calls("bus.serve").length === 1, "tools served here, on the caller's node");
      await s.approve("p1");
      assert.deepEqual(d.calls("remote.call").at(-1).params.params, { session: SID, id: "p1" });
      const per = await app.machines("*").agents.sessions.list({ tags: { bead: "1" } });
      assert.deepEqual(per.map((r) => [r.node, r.ok, r.value.length]), [["forge", true, 0], ["omarchy", true, 1]]);
      assert.deepEqual(d.calls("agents.sessions.list")[0].params, { tags: { "beads-fleet/bead": "1" } });
      // a tool call from omarchy's session is handled here
      d.push("bus.request", { id: "r1", msg: { id: "r1", topic: "agent.tool.note", kind: "request", from: "omarchy", app: "beads-fleet", key: "", data: { session: SID, args: {} } } });
      assert.equal((await until(() => d.calls("bus.respond").find((c) => c.params.id === "r1"))).params.ok, "ok");
    },
  );
});

test("legacy app.agents.list / wait / waitDone still work", async () => {
  await withApp(
    (m) => {
      if (m === "agents.list") return { agents: [{ pane: "7", state: "idle" }] };
      if (m === "agents.wait") return { agent: { pane: "7", state: "done", detail: "finished" } };
    },
    async (app) => {
      assert.deepEqual(await app.agents.list(), [{ pane: "7", state: "idle" }]);
      const done = await app.agents.waitDone("7");
      assert.equal(done.agent.pane, "7");
      assert.equal(done.summary, "finished");
    },
  );
});

test("a scaffolded app (dist/index.js alone as vendor/mmux-app-sdk.mjs) has machine() and agents", async () => {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), "mscaf"));
  try {
    fs.mkdirSync(path.join(dir, "vendor"));
    fs.copyFileSync(new URL("../dist/index.js", import.meta.url), path.join(dir, "vendor", "mmux-app-sdk.mjs"));
    const src = fs.readFileSync(path.join(dir, "vendor", "mmux-app-sdk.mjs"), "utf8");
    assert.ok(!/from\s+["']\.\.?\//.test(src), "no relative imports: one file");
    const sdk = await import(path.join(dir, "vendor", "mmux-app-sdk.mjs"));
    for (const k of ["App", "Machine", "Machines", "AgentsApi", "AgentSession", "HumanHasControl", "RemoteError"]) assert.equal(typeof sdk[k], "function", k);
    const d = await fakeDaemon((m, p) => (m === "remote.call" && p.node === "b" ? { agents: [{ pane: "9" }] } : undefined));
    const app = new sdk.App(d.env(), { exit: () => {} });
    try {
      await app.ready();
      assert.deepEqual(await app.machine("b").agents.list(), [{ pane: "9" }]);
      assert.equal(d.calls("remote.call")[0].params.node, "b");
    } finally {
      app.close();
      d.close();
    }
  } finally {
    fs.rmSync(dir, { recursive: true, force: true });
  }
});

// ============================================================ part 2: live (in-process daemons, fake-claude)

const LIVE = process.env.MMUX_AGENTS_LIVE ? JSON.parse(process.env.MMUX_AGENTS_LIVE) : null;

function liveApp(sock, node, role) {
  return new App({ MMUX_APP: "agt", MMUX_ROLE: role, MMUX_NODE: node, MMUX_APP_VERSION: "0", MMUX_APP_SOCKET: sock }, { exit: () => {} });
}

test("live: start → events → approve → in-app tool → waitDone; list by tag; dropped stream replays", { skip: !LIVE }, async () => {
  const app = liveApp(LIVE.host, "omarchy", "host");
  try {
    await app.ready();
    const calls = [];
    const s = await app.agents.start({
      harness: "claude",
      prompt: "ts session",
      cwd: "/tmp",
      tags: { bead: "ts-1" },
      tools: [{ name: "note", description: "note", input: { type: "object", properties: { text: { type: "string" } } }, handler: (a, c) => (calls.push([c.session, a]), `noted ${a.text}`) }],
    });
    assert.equal(s.record.controller.role, "host");
    const st = s.events();
    const seen = [];
    let approved = false;
    for await (const e of st) {
      seen.push(e);
      if (e.kind === "permission") {
        await s.approve(e.id);
        approved = true;
      }
      if (approved && seen.some((x) => x.kind === "tool" && x.phase === "post" && x.name === "mmux__agt__note") && seen.some((x) => x.kind === "state" && x.state === "done")) break;
    }
    st.close();
    assert.deepEqual(seen.map((e) => e.seq), seen.map((_, i) => i + 1), "in order, no gaps");
    assert.ok(seen.some((e) => e.kind === "permission_resolved" && e.decision === "allow"));
    assert.deepEqual(calls, [[s.id, { text: "ts" }]]);
    const done = await s.waitDone({ timeout: "20s" });
    assert.equal(done.session.state, "done");
    assert.ok(done.agent.pane);
    assert.deepEqual((await app.agents.sessions.list({ tags: { bead: "ts-1" } })).map((r) => r.id), [s.id]);
    // a dropped stream replays from the last seq
    const top = (await s.refresh()).seq;
    const re = s.events();
    const got = [];
    for await (const e of re) {
      got.push(e.seq);
      if (e.seq === top) {
        re.dropConnection();
        await s.tag({ set: { k1: "1" } });
      }
      if (e.seq === top + 1) break;
    }
    re.close();
    assert.deepEqual(got, Array.from({ length: top + 1 }, (_, i) => i + 1));
    assert.equal(re.reconnects, 1);
    await s.stop();
    await s.waitFor((r) => r.exited !== undefined, { timeout: "20s" });
  } finally {
    app.close();
  }
});

test("live: machine('omarchy') from atlas — remote start, events, the tool call comes back here", { skip: !LIVE }, async () => {
  const app = liveApp(LIVE.caller, "atlas", "caller");
  try {
    await app.ready();
    const calls = [];
    const s = await app.machine("omarchy").agents.start({ harness: "claude", prompt: "remote", tags: { bead: "ts-r" }, tools: [{ name: "note", handler: (a, c) => (calls.push(c.from), "ok") }] });
    assert.equal(s.node, "omarchy");
    assert.equal(s.record.controller.node, "atlas");
    const st = s.events();
    for await (const e of st) {
      if (e.kind === "permission") await s.approve(e.id);
      if (e.kind === "tool" && e.phase === "post" && e.name === "mmux__agt__note") {
        assert.equal(e.ok, true);
        break;
      }
    }
    st.close();
    assert.deepEqual(calls, ["omarchy"]);
    const per = await app.machines("*").agents.sessions.list({ tags: { bead: "ts-r" } });
    assert.deepEqual(per.filter((r) => r.ok && r.value.length).map((r) => r.node), ["omarchy"]);
    await s.stop();
  } finally {
    app.close();
  }
});
