// node --test app/Tests/bridge-errors.cjs
const test = require("node:test");
const assert = require("node:assert/strict");
const vm = require("node:vm");
const fs = require("node:fs");
const path = require("node:path");

test("identical panel codes retain the reply origin and optional reason", async () => {
  const source = fs.readFileSync(path.join(__dirname, "../Resources/mmux-app-bridge.js"), "utf8");
  let id;
  const handler = { postMessage(msg) { id = msg.id; } };
  const window = { webkit: { messageHandlers: { mmuxApp: handler } }, setTimeout, clearTimeout };
  const document = { documentElement: { style: { setProperty() {} } } };
  vm.runInNewContext(source.replace("/*@MMUX_INIT@*/null", "{}"), { window, document });
  for (const origin of ["service", "bus"]) {
    const response = { code: "not_found", message: "missing", origin };
    if (origin === "service") response.reason = "bd_missing";
    const request = window.mmux.app.request("hub", "factory.list", {});
    window.__mmuxAppReply(id, false, response);
    await assert.rejects(request, error => {
      assert.ok(Object.isFrozen(error));
      assert.deepEqual({ ...error }, response);
      return true;
    });
  }
});

test("page deadline stays behind the core timeout, including oversized timeouts", async () => {
  const source = fs.readFileSync(path.join(__dirname, "../Resources/mmux-app-bridge.js"), "utf8");
  let sent, delay;
  const handler = { postMessage(msg) { sent = msg; } };
  const window = { webkit: { messageHandlers: { mmuxApp: handler } },
    setTimeout(_, ms) { delay = ms; }, clearTimeout() {} };
  const document = { documentElement: { style: { setProperty() {} } } };
  vm.runInNewContext(source.replace("/*@MMUX_INIT@*/null", "{}"), { window, document });
  for (const [timeout, expected] of [[undefined, undefined], [125, 125], [0.5, 1], [2 ** 32, 60000]]) {
    const p = window.mmux.app.request("hub", "factory.list", {}, { timeout });
    assert.equal(sent.args[3].timeout, expected);
    assert.equal(delay, expected === undefined ? 30000 : expected + 1000);
    window.__mmuxAppReply(sent.id, true, 42);
    assert.equal(await p, 42);
  }
});
