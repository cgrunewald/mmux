// gh-prs panel (bead f63): rows from the fake gh (lib.mjs list(), the same rows prs serves) drawn by
// web/panel.js in a stub DOM; a click or Enter on a row asks the bridge for
// mmux.app.commands.run("open-url <the PR's url>"); a URL that isn't plain https is never sent; a
// refusal (no ui.commands grant) is shown. The real `gh` never runs.
import assert from "node:assert/strict";
import { mkdtempSync, readFileSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";
import { after, test } from "node:test";
import vm from "node:vm";
import { Cache, ghEnv, list, listParams } from "../lib.mjs";

const here = dirname(fileURLToPath(import.meta.url));
const tmp = mkdtempSync(join(tmpdir(), "ghprs-panel-"));
after(() => rmSync(tmp, { recursive: true, force: true }));

/** A DOM element with what panel.js touches. */
function el(tag) {
  const e = {
    tag, children: [], listeners: {}, attrs: {}, style: { setProperty() {} }, hidden: false, textContent: "", className: "", value: "", checked: false,
    appendChild(c) { this.children.push(c); return c; },
    addEventListener(t, f) { (this.listeners[t] ??= []).push(f); },
    setAttribute(k, v) { this.attrs[k] = v; },
    removeAttribute(k) { delete this.attrs[k]; },
    fire(t, ev = {}) { for (const f of this.listeners[t] ?? []) f(ev); },
  };
  Object.defineProperty(e, "textContent", { get() { return this._t ?? ""; }, set(v) { this._t = v; if (v === "") this.children = []; } });
  return e;
}

/** panel.js in a fresh context whose bridge answers prs.list with `reply` and records commands.run. */
async function panel(reply, run) {
  const ids = Object.fromEntries(["table", "rows", "summary", "empty", "error", "refresh", "state", "author", "drafts"].map((id) => [id, el(id)]));
  ids.state.value = "open";
  const ran = [];
  const mmux = {
    app: {
      theme: {},
      request: async (role, topic) => { assert.deepEqual([role, topic], ["prs", "prs.list"]); return reply; },
      commands: { run: async (c) => { ran.push(c); return run(c); } },
    },
  };
  const window = { mmux, addEventListener() {} };
  const ctx = vm.createContext({
    window, mmux,
    document: { getElementById: (id) => ids[id], createElement: el, documentElement: el("html") },
    setInterval: () => 1, clearInterval() {}, Date, Promise,
  });
  vm.runInContext(readFileSync(join(here, "../web/panel.js"), "utf8"), ctx, { filename: "panel.js" });
  await new Promise((r) => setTimeout(r, 10));
  const rows = ids.rows.children.filter((tr) => tr.id && tr.id.startsWith("pr-"));
  return { ids, rows, ran };
}

const fakeRows = async () => {
  const env = ghEnv({ PATH: "/usr/bin:/bin", MMUX_NODE: "ghbox", FAKE_GH_LOG: join(tmp, "calls.log"), FAKE_GH_DIR: join(here, "fixtures") }, "");
  return list(listParams({}, ["acme/web", "acme/api"]), { cache: new Cache(0), run: { bin: join(here, "fake-gh.sh"), env, timeoutMs: 30_000, node: "ghbox" } });
};

test("a row opens its PR through mmux.app.commands.run(open-url …)", async () => {
  const r = await fakeRows();
  assert.equal(r.rows.length, 4, "the fake gh's rows");
  const p = await panel(r, (c) => ({ ok: true, results: [{ command: c, ok: true }], node: "mac" }));
  assert.equal(p.rows.length, 4);
  const pr409 = p.rows.find((tr) => tr.id === "pr-acme/web#409");
  assert.equal(pr409.className, "link");
  pr409.fire("click");
  p.rows.find((tr) => tr.id === "pr-acme/api#" + r.rows.find((x) => x.repo === "acme/api").number).fire("keydown", { key: "Enter" });
  p.rows[0].fire("keydown", { key: "a" });
  await new Promise((res) => setTimeout(res, 10));
  assert.deepEqual(p.ran, ["open-url https://github.com/acme/web/pull/409", "open-url " + r.rows.find((x) => x.repo === "acme/api").url]);
  assert.equal(p.ids.error.hidden, true);
});

test("only plain https URLs are sent; a refusal is shown", async () => {
  const r = await fakeRows();
  const bad = ["http://github.com/acme/web/pull/1", "https://x.dev/a;quit", "javascript:alert(1)", "https://x.dev/a b", "https://x.dev/'a'"];
  r.rows = r.rows.slice(0, 1).concat(bad.map((url, i) => ({ ...r.rows[0], number: 900 + i, url })));
  const p = await panel(r, () => Promise.reject({ code: "denied", message: "gh-prs has no `ui.commands` grant on this node" }));
  for (const tr of p.rows) tr.fire("click");
  await new Promise((res) => setTimeout(res, 10));
  assert.deepEqual(p.ran, [`open-url ${r.rows[0].url}`], "only the https row");
  assert.match(r.rows[0].url, /^https:\/\/github.com\/acme\/web\/pull\/\d+$/);
  assert.equal(p.ids.error.hidden, false);
  assert.match(p.ids.error.textContent, /ui\.commands grant \(open-url\)/);
});
