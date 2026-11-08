// f63: app.commands / app.machine(node).commands (CONTRACTS §19.3) against the fake app socket.
// Run: npm test
import { test } from "node:test";
import assert from "node:assert/strict";
import { App, RpcError, ErrorCodes, CommandsApi, UI_NODE, GrantMissingOnTarget } from "../dist/index.js";
import { fakeDaemon, rpcErr } from "./fake-daemon.mjs";

/** The UI node `mac` answers through remote.call; studio has no grant; this node (forge) has no UI. */
function handle(method, p) {
  if (method === "ui.commands.run") throw rpcErr(ErrorCodes.NotFound, "not_found", "no mmux UI is attached to forge", "no_ui");
  if (method !== "remote.call") return undefined;
  if (p.method !== "ui.commands.run") throw rpcErr(ErrorCodes.Internal, "internal", "?");
  if (p.node === "studio") throw rpcErr(ErrorCodes.PermissionDenied, "permission_denied", "ui.commands is not granted on studio", "grant_missing_on_target");
  const cmds = p.params.commands;
  if (cmds.some((c) => c.startsWith("install-cli"))) throw rpcErr(ErrorCodes.PermissionDenied, "permission_denied", "`install-cli` apps can never run it", "denied");
  return { ok: true, results: cmds.map((command) => ({ command, ok: true })), node: p.node };
}

async function withApp(fn) {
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

test("app.commands runs on the UI node (mac) through remote.call; a string or a list", async () => {
  await withApp(async (app, d) => {
    assert.equal(UI_NODE, "mac");
    assert.ok(app.commands instanceof CommandsApi);
    assert.equal(app.commands.node, "mac");
    const r = await app.commands.run("split right; focus left", { context: { pane: "1" } });
    assert.deepEqual(r, { ok: true, results: [{ command: "split right; focus left", ok: true }], node: "mac" });
    const [call] = d.calls("remote.call");
    assert.equal(call.params.node, "mac");
    assert.equal(call.params.method, "ui.commands.run");
    assert.deepEqual(call.params.params, { commands: ["split right; focus left"], context: { pane: "1" } });
    const two = await app.machine("mac").commands.run(["zoom", "open-url https://example.com/pr/1"]);
    assert.equal(two.results.length, 2);
    assert.deepEqual(d.calls("remote.call")[1].params.params, { commands: ["zoom", "open-url https://example.com/pr/1"], context: null });
  });
});

test("refusals are typed: denied, grant missing on the target, no UI", async () => {
  await withApp(async (app) => {
    await assert.rejects(app.commands.run("install-cli"), (e) => e instanceof RpcError && e.kind === "permission_denied" && e.reason === "denied");
    await assert.rejects(app.machine("studio").commands.run("zoom"), (e) => e instanceof GrantMissingOnTarget && e.node === "studio");
    // this node (forge): the local method, no remote.call
    await assert.rejects(app.machine("forge").commands.run("zoom"), (e) => e instanceof RpcError && e.kind === "not_found" && e.reason === "no_ui");
    await assert.rejects(app.commands.run([1]), TypeError);
  });
});
