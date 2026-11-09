// Tests for the built SDK (dist/). Run: node --test test/*.test.mjs
import { test } from "node:test";
import assert from "node:assert/strict";
import { PassThrough } from "node:stream";
import { encode, Decoder, Plugin, RpcError, ErrorCodes, topicMatches, busTopicMatches, patternSpecificity } from "../dist/index.js";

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

test("busTopicMatches + patternSpecificity follow the daemon's bus grammar", () => {
  const yes = [["deploy.*", "deploy.done"], ["deploy.**", "deploy.a.b"], ["deploy.**", "deploy.done"], ["*", "x"], ["a.*.c", "a.b.c"], ["**", "a.b"], ["a.b", "a.b"]];
  const no = [["deploy.*", "deploy.a.b"], ["deploy.**", "deploy"], ["*", "a.b"], ["a.*.c", "a.b.d"], ["a.**.c", "a.b.c"], ["a.b", "a.bc"]];
  for (const [p, t] of yes) assert.ok(busTopicMatches(p, t), `${p} ~ ${t}`);
  for (const [p, t] of no) assert.ok(!busTopicMatches(p, t), `${p} !~ ${t}`);
  assert.deepEqual(patternSpecificity("db.migrate"), [2, 2]);
  assert.deepEqual(patternSpecificity("db.**"), [1, 2]);
});

test("plugin: bus signals, serve (most specific wins), publish", async () => {
  const msg = (topic, data) => ({ id: "01J", topic, kind: "request", from: "atlas", to: null, data, durable: false, ttl_ms: 0, sent_ms: 0, hops: 1 });
  const p = new Plugin()
    .onSignal("deploy.*", (m, pl) => pl.notify("info", `${m.topic} from ${m.from} ${JSON.stringify(m.data)}`))
    .serve("echo.**", (m) => ({ echo: m.data }))
    .serve("echo.special", () => "special")
    .serve("fail.*", () => {
      throw new RpcError(ErrorCodes.Busy, "later");
    })
    .command("t.pub", async (_, pl) => (await pl.publish("db.migrate", { v: 3 }, { kind: "request", to: "forge" })).reply);
  const h = harness(p);

  h.toPlugin.write(encode({ jsonrpc: "2.0", method: "event", params: { topic: "bus.message", data: msg("other.x", 0) } }));
  h.toPlugin.write(encode({ jsonrpc: "2.0", method: "event", params: { topic: "bus.message", data: msg("deploy.done", { sha: "abc" }) } }));
  const n = await h.next((m) => m.method === "notify");
  assert.deepEqual(n.params, { level: "info", text: 'deploy.done from atlas {"sha":"abc"}' });

  assert.deepEqual((await h.request("bus.request", { msg: msg("echo.a.b", [1]) })).result, { echo: [1] });
  assert.equal((await h.request("bus.request", { msg: msg("echo.special", 1) })).result, "special");
  const none = await h.request("bus.request", { msg: msg("nobody.home", 1) });
  assert.deepEqual([none.error.code, none.error.message], [ErrorCodes.NotFound, "no handler for nobody.home"]);
  const failed = await h.request("bus.request", { msg: msg("fail.x", 1) });
  assert.deepEqual([failed.error.code, failed.error.message], [ErrorCodes.Busy, "later"]);

  const r = h.request("command", { id: "t.pub" });
  const call = await h.next((m) => m.method === "bus.publish");
  assert.deepEqual(call.params, { topic: "db.migrate", data: { v: 3 }, kind: "request", to: "forge" });
  h.toPlugin.write(encode({ jsonrpc: "2.0", id: call.id, result: { id: "P1", queued: false, reply: { ok: 1 } } }));
  assert.deepEqual((await r).result, { ok: 1 });
  h.toPlugin.end();
  await h.done;
});

test("plugin: publish inside a bus handler carries the incoming hops", async () => {
  const msg = (topic, kind, hops) => ({ id: "01J", topic, kind, from: "atlas", to: null, data: 0, durable: false, ttl_ms: 0, sent_ms: 0, hops });
  const p = new Plugin()
    .onSignal("loop.*", async (m, pl) => {
      await new Promise((r) => setTimeout(r, 5)); // survives an await
      await pl.publish(m.topic, 1);
    })
    .serve("loop.b", async (m, pl) => (await pl.publish(m.topic, 1)).id)
    .serve("loop.c", async (m, pl) => (await pl.publish(m.topic, 1, { hops: 4 })).id)
    .command("t.pub", async (_, pl) => (await pl.publish("fresh.x", 1)).id);
  const h = harness(p);
  const answer = async (want) => {
    const call = await h.next((m) => m.method === "bus.publish");
    assert.equal(call.params.hops, want, `${call.params.topic}`);
    h.toPlugin.write(encode({ jsonrpc: "2.0", id: call.id, result: { id: call.params.topic, queued: false } }));
  };
  h.toPlugin.write(encode({ jsonrpc: "2.0", method: "event", params: { topic: "bus.message", data: msg("loop.a", "signal", 3) } }));
  await answer(3);
  const b = h.request("bus.request", { msg: msg("loop.b", "request", 2) });
  await answer(2);
  assert.equal((await b).result, "loop.b");
  const c = h.request("bus.request", { msg: msg("loop.c", "request", 1) });
  await answer(4);
  await c;
  const f = h.request("command", { id: "t.pub" });
  await answer(undefined); // outside a bus handler: a fresh message
  await f;
  h.toPlugin.end();
  await h.done;
});
