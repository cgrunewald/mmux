// Tests for the built SDK (dist/). Run: node --test test/
import { test } from "node:test";
import assert from "node:assert/strict";
import { PassThrough } from "node:stream";
import { encode, Decoder, Plugin, RpcError, ErrorCodes, topicMatches } from "../dist/index.js";

test("framing: encode uses byte length, decoder handles split + coalesced chunks", () => {
  const msg = { jsonrpc: "2.0", method: "notify", params: { text: "héllo 😀" } };
  const buf = encode(msg);
  const body = Buffer.from(JSON.stringify(msg), "utf8");
  assert.ok(buf.toString("latin1").startsWith(`Content-Length: ${body.length}\r\n\r\n`));
  assert.notEqual(body.length, JSON.stringify(msg).length); // multi-byte chars counted as bytes
  // byte-at-a-time
  const d = new Decoder();
  const got = [];
  for (const b of Buffer.concat([buf, encode({ a: 1 })])) got.push(...d.push(Buffer.from([b])));
  assert.deepEqual(got, [msg, { a: 1 }]);
  // coalesced with extra header
  const raw = Buffer.concat([Buffer.from("Content-Type: x\r\ncontent-length: 2\r\n\r\n{}"), encode([1])]);
  assert.deepEqual(new Decoder().push(raw), [{}, [1]]);
});

test("framing: rejects missing/bad Content-Length", () => {
  assert.throws(() => new Decoder().push("Content-Type: x\r\n\r\n{}"), /missing Content-Length/);
  assert.throws(() => new Decoder().push("Content-Length: x\r\n\r\n"), /bad Content-Length/);
  assert.throws(() => new Decoder().push("garbage\r\n\r\n"), /bad header/);
});

test("topicMatches", () => {
  assert.ok(topicMatches("*", "x") && topicMatches("git.*", "git.changed") && topicMatches("a.b", "a.b"));
  assert.ok(!topicMatches("git.*", "pane.bell") && !topicMatches("a.b", "a.bc"));
});

/** Drive a Plugin over in-memory streams like the host would. */
function harness(plugin) {
  const toPlugin = new PassThrough();
  const fromPlugin = new PassThrough();
  const dec = new Decoder();
  const inbox = [];
  const waiters = [];
  fromPlugin.on("data", (c) => {
    for (const m of dec.push(c)) {
      const w = waiters.findIndex((x) => x.pred(m));
      if (w >= 0) waiters.splice(w, 1)[0].resolve(m);
      else inbox.push(m);
    }
  });
  const next = (pred) => {
    const i = inbox.findIndex(pred);
    if (i >= 0) return Promise.resolve(inbox.splice(i, 1)[0]);
    return new Promise((resolve) => waiters.push({ pred, resolve }));
  };
  let id = 100;
  const request = async (method, params) => {
    const myId = ++id;
    toPlugin.write(encode({ jsonrpc: "2.0", id: myId, method, params }));
    return next((m) => m.id === myId && !m.method);
  };
  const done = plugin.run(toPlugin, fromPlugin);
  return { toPlugin, request, next, done };
}

test("plugin: initialize, command, view, event, host call, shutdown", async () => {
  const p = new Plugin()
    .command("t.echo", ({ args, context }) => ({ args, context }))
    .command("t.status", async (_, pl) => pl.call("git.status", { worktree: "W" }))
    .command("t.fail", () => {
      throw new RpcError(ErrorCodes.InvalidParams, "nope");
    })
    .view("t.panel", () => ({ kind: "markdown", text: "# hi" }))
    .onEvent("git.*", (ev, pl) => pl.notify("info", `got ${ev.topic}`));
  const h = harness(p);

  const init = await h.request("initialize", { api_version: 1, plugin: "t", permissions: ["git.read"], host: { name: "mmuxd", version: "0" } });
  assert.deepEqual(init.result, { subscriptions: ["git.*"] });
  assert.equal(p.init.plugin, "t");

  const echo = await h.request("command", { id: "t.echo", args: { n: 1 }, context: { worktree: "W" } });
  assert.deepEqual(echo.result, { args: { n: 1 }, context: { worktree: "W" } });

  const view = await h.request("view.render", { id: "t.panel", context: {} });
  assert.deepEqual(view.result, { kind: "markdown", text: "# hi" });

  const missing = await h.request("command", { id: "t.missing" });
  assert.equal(missing.error.code, ErrorCodes.NotFound);
  const failed = await h.request("command", { id: "t.fail" });
  assert.deepEqual([failed.error.code, failed.error.message], [ErrorCodes.InvalidParams, "nope"]);
  const unknown = await h.request("bogus", {});
  assert.equal(unknown.error.code, ErrorCodes.MethodNotFound);

  h.toPlugin.write(encode({ jsonrpc: "2.0", method: "event", params: { topic: "git.changed", data: {} } }));
  const n = await h.next((m) => m.method === "notify");
  assert.deepEqual(n.params, { level: "info", text: "got git.changed" });

  // Plugin -> host call answered by the "host"; the original command then resolves.
  const statusP = h.request("command", { id: "t.status" });
  const call = await h.next((m) => m.method === "git.status");
  assert.deepEqual(call.params, { worktree: "W" });
  h.toPlugin.write(encode({ jsonrpc: "2.0", id: call.id, result: { branch: "feature" } }));
  assert.deepEqual((await statusP).result, { branch: "feature" });

  const bye = await h.request("shutdown", null);
  assert.equal(bye.result, null);
  await h.done;
});

test("plugin: host error on a call rejects with RpcError", async () => {
  const p = new Plugin().command("t.w", async (_, pl) => {
    try {
      await pl.call("git.commit", {});
      return "unexpected";
    } catch (e) {
      return { code: e.code, message: e.message, isRpc: e instanceof RpcError };
    }
  });
  const h = harness(p);
  const r = h.request("command", { id: "t.w" });
  const call = await h.next((m) => m.method === "git.commit");
  h.toPlugin.write(encode({ jsonrpc: "2.0", id: call.id, error: { code: -32001, message: "denied" } }));
  assert.deepEqual((await r).result, { code: -32001, message: "denied", isRpc: true });
  h.toPlugin.end();
  await h.done;
});
