// Tests for the built SDK (dist/). Run: npm test
import { test } from "node:test";
import assert from "node:assert/strict";
import * as net from "node:net";
import * as fs from "node:fs";
import * as os from "node:os";
import * as path from "node:path";
import { Client, Decoder, encode, RpcError, ErrorCodes, App, parseDuration } from "../dist/index.js";

/** A fake daemon on a temp unix socket: answers `app.hello`, fails `kv.get`, pushes a notification. */
function fakeDaemon() {
  const dir = fs.mkdtempSync(path.join("/tmp", "mmf"));
  const sock = path.join(dir, "app.sock");
  const seen = [];
  const server = net.createServer((c) => {
    const d = new Decoder();
    c.on("data", (chunk) => {
      for (const m of d.push(chunk)) {
        seen.push(m);
        if (m.method === "app.hello") {
          c.write(encode({ jsonrpc: "2.0", method: "bus.signal", params: { msg: { id: "s1", topic: "hello.seen", from: "atlas", data: {} } } }));
          // split one reply across two writes: the client's decoder must reassemble it
          const buf = encode({ jsonrpc: "2.0", id: m.id, result: { app: "beads-fleet", role: "server", node: "atlas", version: "5f2c9a1e", config: {}, grants: [] } });
          c.write(buf.subarray(0, 7));
          setTimeout(() => c.write(buf.subarray(7)), 10);
        } else if (m.method === "kv.get") {
          c.write(encode({ jsonrpc: "2.0", id: m.id, error: { code: ErrorCodes.PermissionDenied, message: "no", data: { reason: "grant_missing" } } }));
        } else if (m.method === "hang") {
          // never answered
        } else if (m.method === "bye") {
          c.destroy();
        }
      }
    });
  });
  return new Promise((resolve) => server.listen(sock, () => resolve({ sock, seen, close: () => { server.close(); fs.rmSync(dir, { recursive: true, force: true }); } })));
}

test("Client round trip over a unix socket: result, error with reason, notification, timeout, close", async () => {
  const d = await fakeDaemon();
  try {
    const c = await Client.connect(d.sock);
    const notes = [];
    c.onNotification((method, params) => notes.push([method, params]));
    const hello = await c.call("app.hello", { sdk: "ts", version: "0.1.0" });
    assert.equal(hello.app, "beads-fleet");
    assert.equal(hello.node, "atlas");
    assert.deepEqual(d.seen[0], { jsonrpc: "2.0", id: 1, method: "app.hello", params: { sdk: "ts", version: "0.1.0" } });
    assert.deepEqual(notes, [["bus.signal", { msg: { id: "s1", topic: "hello.seen", from: "atlas", data: {} } }]]);

    await assert.rejects(c.call("kv.get", { key: "x" }), (e) => e instanceof RpcError && e.code === ErrorCodes.PermissionDenied && e.reason === "grant_missing" && !e.retryable);
    await assert.rejects(c.call("hang", {}, { timeoutMs: 50 }), (e) => e instanceof RpcError && e.code === ErrorCodes.Timeout && e.retryable);

    // the daemon goes away: in-flight calls fail RelayDown, later calls too
    const inflight = c.call("bye");
    await assert.rejects(inflight, (e) => e instanceof RpcError && e.code === ErrorCodes.RelayDown);
    assert.ok(c.isClosed);
    await assert.rejects(c.call("app.hello"), (e) => e.code === ErrorCodes.RelayDown);
  } finally {
    d.close();
  }
});

test("App reads the env (config from MMUX_CONFIG_*); parseDuration; newKey is a fresh ULID", async () => {
  const app = new App({ MMUX_APP: "beads-fleet", MMUX_ROLE: "worker", MMUX_NODE: "forge", MMUX_APP_VERSION: "5f2c9a1e", MMUX_CONFIG_MAX_AGENTS: "3", MMUX_CONFIG_LABEL: "gpu box" });
  assert.equal(app.role, "worker");
  assert.equal(app.node, "forge");
  assert.deepEqual(app.config, { max_agents: 3, label: "gpu box" });
  assert.equal(app.wire({ role: "server" }), "role:beads-fleet/server");
  const a = app.newKey();
  const b = app.newKey();
  assert.match(a, /^[0-9A-HJKMNP-TV-Z]{26}$/);
  assert.notEqual(a, b);
  assert.ok(a.slice(0, 10) <= b.slice(0, 10), "time-ordered prefix");
  // no socket: calls fail at once with invalid_params, not a hang
  await assert.rejects(app.request({ role: "server" }, "board.list"), (e) => e instanceof RpcError && e.kind === "invalid_params");
  assert.equal(parseDuration("30s"), 30_000);
  assert.equal(parseDuration("5m"), 300_000);
  assert.equal(parseDuration(250), 250);
  assert.equal(parseDuration("250"), 250);
  assert.equal(parseDuration("soon"), undefined);
  await assert.rejects(Client.connect(undefined), /MMUX_APP_SOCKET/);
});
