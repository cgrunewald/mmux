// f55: app.machine(node) / app.machines(selector) and the typed remote errors (CONTRACTS §18),
// against the fake app socket. Run: npm test
import { test } from "node:test";
import assert from "node:assert/strict";
import * as net from "node:net";
import * as fs from "node:fs";
import * as path from "node:path";
import { App, RpcError, ErrorCodes } from "../dist/index.js";
import { GrantMissingOnTarget, Unreachable, OldDaemon, RemoteError, Machine, Machines } from "../dist/remote.js";
import { fakeDaemon, rpcErr, NO_REPLY } from "./fake-daemon.mjs";

const NODES = ["atlas", "devbox-7", "forge", "omarchy"];

/** remote.call answers per node: omarchy ok, devbox-7 unreachable, atlas grant missing, old → old_daemon. */
function remote(method, p) {
  if (method === "remote.nodes") return { nodes: NODES };
  if (method === "agents.list") return { agents: [{ pane: "local", state: "idle" }] };
  if (method !== "remote.call") return undefined;
  switch (p.node) {
    case "omarchy":
      if (p.method === "pane.spawn") return { pane: "7", session: "app-rc", node: "omarchy" };
      if (p.method === "agents.list") return { agents: [{ pane: "7", state: "working" }] };
      if (p.method === "app.logs" && p.params.follow) return { stream: "s1", path: followPath, node: "omarchy" };
      throw rpcErr(ErrorCodes.NotFound, "not_found", "no such method", "unknown_method");
    case "atlas":
      throw rpcErr(ErrorCodes.PermissionDenied, "permission_denied", "agents.read is not granted on atlas", "grant_missing_on_target");
    case "devbox-7":
      throw rpcErr(ErrorCodes.RelayDown, "relay_down", "devbox-7 is unreachable", "unreachable");
    case "old":
      throw rpcErr(ErrorCodes.MethodNotFound, "unknown_method", "old has no remote calls", "old_daemon");
    case "slow":
      return NO_REPLY;
    default:
      throw rpcErr(ErrorCodes.Internal, "internal", "?");
  }
}

let followPath = "";

async function withApp(fn) {
  const d = await fakeDaemon(remote);
  const app = new App(d.env(), { exit: () => {} });
  try {
    await app.ready();
    await fn(app, d);
  } finally {
    app.close();
    d.close();
  }
}

test("machine(): this node calls the method itself; another node goes through remote.call", async () => {
  await withApp(async (app, d) => {
    assert.equal(app.node, "forge");
    const here = app.machine("forge");
    assert.ok(here instanceof Machine && here.isLocal);
    assert.deepEqual(await here.agents.list(), [{ pane: "local", state: "idle" }]);
    assert.equal(d.calls("remote.call").length, 0, "a local call is not remote");

    const om = app.machine("omarchy", { timeout: "4s" });
    assert.ok(!om.isLocal);
    const pane = await om.panes.spawn(["/bin/sh", "-c", "true"], { cwd: "/tmp" });
    assert.deepEqual(pane, { pane: "7", session: "app-rc", node: "omarchy" });
    const sent = d.calls("remote.call")[0].params;
    assert.deepEqual(sent, { node: "omarchy", method: "pane.spawn", params: { argv: ["/bin/sh", "-c", "true"], cwd: "/tmp" }, timeout_ms: 4000 });
    assert.deepEqual(await om.agents.list(), [{ pane: "7", state: "working" }]);
    assert.equal(om.withTimeout(1500).timeoutMs, 1500);
  });
});

test("typed errors: GrantMissingOnTarget, Unreachable, OldDaemon are RpcErrors with the node", async () => {
  await withApp(async (app) => {
    const cases = [
      ["atlas", GrantMissingOnTarget, "permission_denied", "grant_missing_on_target"],
      ["devbox-7", Unreachable, "relay_down", "unreachable"],
      ["old", OldDaemon, "unknown_method", "old_daemon"],
    ];
    for (const [node, cls, kind, reason] of cases) {
      const e = await app.machine(node).agents.list().then(
        () => assert.fail(`${node} answered`),
        (e) => e,
      );
      assert.ok(e instanceof cls, `${node}: ${e?.name}`);
      assert.ok(e instanceof RemoteError && e instanceof RpcError && e instanceof Error);
      assert.equal(e.name, cls.name);
      assert.equal(e.node, node);
      assert.equal(e.kind, kind);
      assert.equal(e.reason, reason);
    }
    // other errors stay plain RpcErrors
    const e = await app.machine("omarchy").call("pane.explode").catch((e) => e);
    assert.ok(e instanceof RpcError && !(e instanceof RemoteError));
    assert.equal(e.reason, "unknown_method");
    // no answer within the per-node timeout: Unreachable
    const t0 = Date.now();
    const slow = await app.machine("slow", { timeout: 100 }).agents.list().catch((e) => e);
    assert.ok(slow instanceof Unreachable, String(slow));
    assert.equal(slow.node, "slow");
    assert.ok(Date.now() - t0 < 4000, "bounded by the timeout");
  });
});

test("machines(): every node, in parallel, one result each, within the per-node timeout", async () => {
  await withApp(async (app, d) => {
    const ms = app.machines({ label: "host" }, { timeout: 200 });
    assert.ok(ms instanceof Machines);
    assert.deepEqual(await ms.nodes(), NODES);
    assert.deepEqual(d.calls("remote.nodes")[0].params, { selector: { label: "host" } });
    NODES.push("slow");
    try {
      const t0 = Date.now();
      const rs = await app.machines("*", { timeout: 200 }).agents.list();
      const took = Date.now() - t0;
      assert.ok(took < 200 + 2000 + 1000, `within the per-node timeout (${took} ms)`);
      assert.deepEqual(
        rs.map((r) => [r.node, r.ok, r.ok ? r.value.length : r.error.constructor.name]),
        [
          ["atlas", false, "GrantMissingOnTarget"],
          ["devbox-7", false, "Unreachable"],
          ["forge", true, 1],
          ["omarchy", true, 1],
          ["slow", false, "Unreachable"],
        ],
      );
    } finally {
      NODES.pop();
    }
    const st = await app.machines({ nodes: ["omarchy"] }).call("agents.list");
    assert.equal(st.length, 4, "the daemon resolves the selector (this fake answers every node)");
  });
});

test("machine().follow(): NDJSON lines in order from the one-shot socket; ends on EOF; close()", async () => {
  const dir = fs.mkdtempSync(path.join("/tmp", "mmr"));
  followPath = path.join(dir, "f.sock");
  let peer;
  const server = net.createServer((c) => {
    peer = c;
    for (let i = 1; i <= 3; i++) c.write(JSON.stringify({ seq: i, t_ms: i, stream: "out", text: `line ${i}` }) + "\n");
    c.end();
  });
  await new Promise((r) => server.listen(followPath, r));
  try {
    await withApp(async (app, d) => {
      const f = await app.machine("omarchy").follow("host", { sinceSeq: 0 });
      assert.equal(f.node, "omarchy");
      assert.deepEqual(d.calls("remote.call").at(-1).params.params, { role: "host", since_seq: 0, follow: true });
      const got = [];
      for await (const l of f) got.push(l.seq);
      assert.deepEqual(got, [1, 2, 3], "in order, then EOF ends it");
      // close() from the caller's side ends the peer's socket
      const f2 = await app.machine("omarchy").follow("host");
      f2.close();
      await new Promise((r) => (peer.destroyed ? r() : peer.once("close", r)));
    });
  } finally {
    server.close();
    fs.rmSync(dir, { recursive: true, force: true });
  }
});
