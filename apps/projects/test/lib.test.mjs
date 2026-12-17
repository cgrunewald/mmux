// node --test apps/projects/test/lib.test.mjs: the markdown file, the store, the hub's rules
// (one project per machine, only enabled machines, writes only to the machine's own project)
// and the desk's tool checks, without a fleet.
import assert from "node:assert/strict";
import { mkdtemp, readFile, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { adoptable, briefText, deskTools, editTodos, fromMarkdown, makeHub, slug, stamp, Store, toMarkdown } from "../lib.mjs";

const T0 = Date.parse("2026-12-17T10:00:00Z");

async function store() {
  let t = T0;
  const s = new Store(await mkdtemp(join(tmpdir(), "projects-")), { now: () => (t += 1000) });
  await s.load();
  return s;
}

const kindOf = (e) => e?.kind;

test("markdown round trip: metadata, notes, todos, journal (newest first), escapes", () => {
  const p = {
    id: "payments", title: "Payments revamp", status: "active", priority: "p1", start: "2026-12-01", due: "2027-01-15",
    owner: "cal", repo: "~/src/payments", tags: ["billing", "q1"], summary: "webhooks next", created: T0, updated: T0 + 5000,
    body: "Why: the old one drops events.\n\n## Design\n\n- queue\n## Journal\nnot a section",
    todos: [{ id: "t1", text: "Port the handler", done: true, by: "atlas · claude · as-1" }, { id: "t3", text: "Write the migration", done: false }],
    journal: [
      { at: T0 + 2000, kind: "haiku", by: "atlas · claude · as-1", text: "events flow like streams\n### not a heading\n# nor this" },
      { at: T0 + 1000, kind: "update", by: "you", text: "kicked off" },
    ],
  };
  const md = toMarkdown(p);
  assert.match(md, /^---\ntitle: Payments revamp\nstatus: active\npriority: p1\nstart: 2026-12-01\n/);
  assert.match(md, /\n- \[x\] Port the handler <!-- t1 · done by atlas · claude · as-1 -->\n/);
  assert.match(md, /\n### 2026-12-17 10:00:02 UTC · haiku · atlas · claude · as-1\n\nevents flow like streams\n\\### not a heading\n\\# nor this\n/);
  assert.match(md, /\n\\## Journal\nnot a section/, "a body line that reads as a managed section is escaped");
  const back = fromMarkdown("payments", md);
  for (const k of ["title", "status", "priority", "start", "due", "owner", "repo", "summary", "created", "updated", "body"]) assert.deepEqual(back[k], p[k], k);
  assert.deepEqual(back.tags, p.tags);
  assert.deepEqual(back.todos, p.todos);
  assert.deepEqual(back.journal, p.journal);
});

test("a hand-written file: no front matter end, todos without ids, unknown keys kept", () => {
  const p = fromMarkdown("x", "---\ntitle: X\nstatus: weird\ncolor: blue\n---\nnotes\n\n## Todos\n- [ ] one\n- [X] two <!-- t7 -->\n- [ ] three\njunk\n\n## Journal\n\n### 2026-12-17 10:00:00 UTC · note · you\n\nhi\n### garbage heading\nmore");
  assert.equal(p.status, "idea", "unknown status → idea");
  assert.deepEqual(p.extra, { color: "blue" });
  assert.deepEqual(p.todos.map((t) => [t.id, t.text, t.done]), [["t8", "one", false], ["t7", "two", true], ["t9", "three", false]]);
  assert.equal(p.journal.length, 1);
  assert.equal(p.journal[0].text, "hi\n### garbage heading\nmore");
  assert.equal(p.body, "notes");
});

test("store: rescan finds new and removed files; a write never races a re-read", async () => {
  const s = await store();
  await s.create({ title: "Alpha" });
  await writeFile(join(s.dir, "beta.md"), "---\ntitle: Beta\n---\nby hand");
  await writeFile(join(s.dir, "Not An Id.md"), "ignored");
  assert.equal(await s.rescan(), 1);
  assert.equal(s.get("beta").body, "by hand");
  // a change queued while a rescan runs: both land, in order
  const f = join(s.dir, "alpha.md");
  await writeFile(f, (await readFile(f, "utf8")).replace("title: Alpha", "title: Alpha (renamed by hand)"));
  const [n, p] = await Promise.all([s.rescan(), s.change("alpha", (p) => { p.summary = "from an agent"; })]);
  assert.equal(n, 1);
  assert.deepEqual([p.title, p.summary], ["Alpha (renamed by hand)", "from an agent"]);
  assert.match(await readFile(f, "utf8"), /title: Alpha \(renamed by hand\)\n[^]*summary: from an agent/);
  const { rm } = await import("node:fs/promises");
  await rm(join(s.dir, "beta.md"));
  assert.equal(await s.rescan(), 1);
  assert.throws(() => s.get("beta"), /no project/);
});

test("slug and stamp", () => {
  assert.equal(slug("Payments Revamp!"), "payments-revamp");
  assert.equal(slug("Payments Revamp", new Set(["payments-revamp"])), "payments-revamp-2");
  assert.equal(slug("¿?"), "project");
  assert.equal(stamp(T0), "2026-12-17 10:00:00 UTC");
});

test("todos: add, done, reopen, remove, unknown ids", () => {
  const p = { todos: [{ id: "t2", text: "a", done: false }] };
  const r = editTodos(p, { add: ["b", "c"], done: "t2", remove: ["t9"] }, "atlas");
  assert.deepEqual(r, { added: ["t3", "t4"], done: ["t2"], reopened: [], removed: [], unknown: ["t9"] });
  editTodos(p, { reopen: ["t2"], remove: "t3" });
  assert.deepEqual(p.todos.map((t) => [t.id, t.done]), [["t2", false], ["t4", false]]);
  assert.throws(() => editTodos(p, { add: "" }), /todo/);
});

test("store: create, change, remove (to .trash), reload from disk, hand edits", async () => {
  const s = await store();
  const a = await s.create({ title: "Alpha", priority: "p0", tags: "x, y" }, "notes");
  assert.equal(a.id, "alpha");
  await assert.rejects(s.create({ title: "Alpha", id: "alpha" }), /exists/);
  await assert.rejects(s.create({ title: "Bad", status: "nope" }), /status/);
  await s.change("alpha", (p) => { p.summary = "going"; });
  const s2 = new Store(s.dir);
  await s2.load();
  assert.equal(s2.get("alpha").summary, "going");
  assert.deepEqual(s2.get("alpha").tags, ["x", "y"]);
  const f = join(s.dir, "alpha.md");
  await writeFile(f, (await readFile(f, "utf8")).replace("summary: going", "summary: edited by hand"));
  assert.equal(await s2.rescan(), 1, "the hand edit is picked up");
  assert.equal(s2.get("alpha").summary, "edited by hand");
  assert.equal(await s2.rescan(), 0, "nothing new");
  await s2.remove("alpha");
  assert.throws(() => s2.get("alpha"), /no project/);
});

/** A hub over a temp store with a fake clock; `as(node)` sends like that node's desk. */
async function hubFixture() {
  const s = await store();
  let t = T0;
  const saved = [];
  const hub = makeHub({ store: s, saveState: async (x) => saved.push(x), now: () => t, stale: 30_000 });
  const call = (topic, data, from = "mac") => hub.handlers[topic]({ from, data });
  for (const title of ["Alpha", "Beta", "Gamma"]) await call("projects.create", { title });
  for (const n of ["omarchy", "atlas", "anvil"]) await call("projects.desk.sync", { sessions: [] }, n);
  return { s, hub, call, saved, tick: (ms) => (t += ms) };
}

test("hub: a machine must be enabled before it gets a project; one project per machine", async () => {
  const { hub, call, saved } = await hubFixture();
  await assert.rejects(call("projects.machine.set", { node: "anvil", project: "gamma" }), /not a project machine/);
  await assert.rejects(call("projects.machine.set", { node: "nowhere", enabled: true }), /no desk/);
  await call("projects.machine.set", { node: "omarchy", enabled: true, project: "alpha" });
  await call("projects.machine.set", { node: "atlas", enabled: true, project: "beta" });
  await assert.rejects(call("projects.machine.set", { node: "atlas", project: "nope" }), /no project nope/);
  assert.deepEqual(hub.working().sort(), ["alpha", "beta"]);
  // pointing atlas at gamma: beta stops being worked on; still two
  await call("projects.machine.set", { node: "atlas", project: "gamma" });
  assert.deepEqual(hub.working().sort(), ["alpha", "gamma"]);
  const list = await call("projects.list", {});
  assert.deepEqual(list.projects.filter((p) => p.working).map((p) => p.id).sort(), ["alpha", "gamma"]);
  assert.deepEqual(list.machines.map((m) => [m.node, m.enabled, m.project]), [["anvil", false, null], ["atlas", true, "gamma"], ["omarchy", true, "alpha"]]);
  assert.deepEqual(saved.at(-1).machines.atlas, { enabled: true, project: "gamma" });
  // disabling drops the project
  await call("projects.machine.set", { node: "omarchy", enabled: false });
  assert.deepEqual(hub.working(), ["gamma"]);
});

test("hub: desks write only to their machine's project; anything goes as kind and text", async () => {
  const { s, call } = await hubFixture();
  await call("projects.machine.set", { node: "omarchy", enabled: true, project: "alpha" });
  const w = (from, project, kind, text) => call("projects.desk.journal", { project, kind, text, session: "as-1", harness: "claude" }, from);
  await w("omarchy", "alpha", "followup", "ask Sam about **retries**\n\n```js\nx()\n```");
  await w("omarchy", "alpha", "haiku", "small diffs land / tests hum quietly at night / the queue drains to zero");
  await assert.rejects(w("omarchy", "beta", "update", "x"), /omarchy is on project alpha, not beta/);
  await assert.rejects(w("anvil", "alpha", "update", "x"), /anvil is not a project machine/);
  await assert.rejects(w("omarchy", "alpha", "Bad Kind!", "x"), /kind/);
  await assert.rejects(w("omarchy", "alpha", "update", "  "), /text/);
  const t = await call("projects.desk.todo", { project: "alpha", add: ["write tests", "ship"], session: "as-1", harness: "claude" }, "omarchy");
  assert.deepEqual(t.open.map((x) => x.text), ["write tests", "ship"]);
  await call("projects.desk.status", { project: "alpha", summary: "half way", status: "active" }, "omarchy");
  const p = s.get("alpha");
  assert.deepEqual(p.journal.map(kindOf), ["status", "haiku", "followup"]);
  assert.equal(p.journal[2].by, "omarchy · claude · as-1");
  assert.equal(p.summary, "half way");
  assert.equal(p.todos[0].by, "omarchy · claude · as-1");
  // and it is all in the file
  const md = await readFile(join(s.dir, "alpha.md"), "utf8");
  assert.match(md, /· haiku · omarchy · claude · as-1\n\nsmall diffs land/);
  assert.match(md, /- \[ \] write tests <!-- t1 · added by omarchy · claude · as-1 -->/);
  assert.match(briefText(p), /## Open todos\n- \[t1\] write tests\n- \[t2\] ship/);
});

test("hub: desk sync long-polls until its assignment changes; actions reach only that desk", async () => {
  const { call } = await hubFixture();
  const first = await call("projects.desk.sync", { sessions: [] }, "atlas");
  assert.deepEqual([first.enabled, first.project], [false, null]);
  const waiting = call("projects.desk.sync", { wait_ms: 5000, version: first.version, sessions: [] }, "atlas");
  let done = false;
  waiting.then(() => (done = true));
  await new Promise((r) => setTimeout(r, 30));
  assert.equal(done, false, "nothing changed: still waiting");
  await call("projects.machine.set", { node: "atlas", enabled: true, project: "beta" });
  const r = await waiting;
  assert.equal(r.enabled, true);
  assert.equal(r.project.id, "beta");
  assert.match(r.project.brief, /^# Beta \(beta\)/);
  await assert.rejects(call("projects.agent.start", { node: "anvil" }), /not a project machine/);
  const a = await call("projects.agent.start", { node: "atlas", prompt: "fix the flake" });
  const other = await call("projects.desk.sync", { sessions: [] }, "omarchy");
  assert.deepEqual(other.actions, []);
  const mine = await call("projects.desk.sync", { version: r.version, sessions: [] }, "atlas");
  assert.deepEqual(mine.actions.map((x) => [x.id, x.kind, x.project, x.prompt]), [[a.request, "start", "beta", "fix the flake"]]);
  await call("projects.desk.sync", { results: [{ id: a.request, session: "as-9", pane: "p1" }], sessions: [{ id: "as-9", harness: "claude", state: "working", project: "beta" }] }, "atlas");
  assert.deepEqual(await call("projects.agent.result", { request: a.request }), { node: "atlas", session: "as-9", pane: "p1", error: null, done_ms: T0 });
  const list = await call("projects.list", {});
  assert.deepEqual(list.projects.find((p) => p.id === "beta").agents.map((x) => [x.id, x.node]), [["as-9", "atlas"]]);
  assert.match(await call("projects.summary", {}), /^1 working · 3 projects · 1 machines · 1 agents$/);
});

test("hub: a desk not heard from is offline; its project is not being worked on", async () => {
  const { hub, call, tick } = await hubFixture();
  await call("projects.machine.set", { node: "omarchy", enabled: true, project: "alpha" });
  assert.deepEqual(hub.working(), ["alpha"]);
  tick(31_000);
  assert.deepEqual(hub.working(), []);
  await call("projects.desk.sync", {}, "omarchy");
  assert.deepEqual(hub.working(), ["alpha"]);
});

test("desk tools: refuse when the machine has no project or the session belongs to another", async () => {
  let cur = { id: "alpha" };
  const sessions = new Map([["as-1", { project: "alpha", harness: "claude" }], ["as-2", { project: "beta", harness: "codex" }]]);
  const asked = [];
  const tools = Object.fromEntries(deskTools({ current: () => cur, session: (id) => sessions.get(id), ask: async (topic, data) => (asked.push([topic, data]), { project: data.project, kind: data.kind ?? "update", at: "now" }) }).map((t) => [t.name, t]));
  assert.deepEqual(Object.keys(tools), ["project_brief", "project_journal", "project_todo", "project_status"]);
  assert.match(await tools.project_journal.handler({ text: "hi", kind: "followup" }, { session: "as-1" }), /journaled \(followup\) on alpha/);
  assert.deepEqual(asked[0], ["projects.desk.journal", { project: "alpha", session: "as-1", harness: "claude", text: "hi", kind: "followup" }]);
  await assert.rejects(tools.project_journal.handler({ text: "hi" }, { session: "as-2" }), /belongs to project beta/);
  cur = null;
  await assert.rejects(tools.project_journal.handler({ text: "hi" }, { session: "as-1" }), /not working on a project/);
});

test("adoptable: hand-started claude / codex, live, no controller", () => {
  const r = { harness: "claude", started_by: { kind: "detected" } };
  assert.equal(adoptable(r), true);
  assert.equal(adoptable({ ...r, harness: "generic" }), false);
  assert.equal(adoptable({ ...r, started_by: { kind: "app" } }), false);
  assert.equal(adoptable({ ...r, controller: { app: "beads-fleet" } }), false);
  assert.equal(adoptable({ ...r, exited: { code: 0 } }), false);
});

test("start context: the project, its brief, the mmux tool lines; short enough for mmuxd", async () => {
  const { startContext } = await import("../lib.mjs");
  const t = startContext("atlas", { id: "alpha", title: "Alpha", brief: "# Alpha (alpha)\nstatus active\n\n## Open todos\n- [t1] ship it" });
  assert.match(t, /^mmux projects: this machine \(atlas\) is working on the project "Alpha" \(alpha\)/);
  assert.match(t, /- \[t1\] ship it/);
  assert.match(t, /mmux tool project_journal '\{"kind": "update", "text": "…"\}'/);
  assert.ok(startContext("n", { id: "x", title: "X", brief: "y".repeat(9000) }).length <= 3500);
});

test("hook status: a SessionStart hook that runs mmux agents report, per agent", async () => {
  const { hookStatus } = await import("../lib.mjs");
  const files = {
    "/h/.claude/settings.json": JSON.stringify({ hooks: { SessionStart: [{ hooks: [{ type: "command", command: "/bin/mmux agents report --from claude" }] }] } }),
    "/c/hooks.json": "{}",
    "/c/config.toml": 'notify = ["/bin/mmux", "agents", "report", "--from", "codex"]\n[[hooks.SessionStart]]\n[[hooks.SessionStart.hooks]]\ncommand = "/bin/mmux agents report --from codex"\n',
  };
  const read = (p) => { if (!(p in files)) throw new Error("ENOENT"); return files[p]; };
  assert.deepEqual(hookStatus({ CODEX_HOME: "/c" }, read, "/h"), { claude: true, codex: true });
  assert.deepEqual(hookStatus({}, read, "/h"), { claude: true, codex: false });
  delete files["/h/.claude/settings.json"];
  assert.deepEqual(hookStatus({ CODEX_HOME: "/c" }, read, "/h"), { claude: false, codex: true });
});

test("hub: a change to a project wakes the machines on it (their desks refresh the start brief)", async () => {
  const { call } = await hubFixture();
  await call("projects.machine.set", { node: "atlas", enabled: true, project: "beta" });
  const r0 = await call("projects.desk.sync", { sessions: [] }, "atlas");
  const other = call("projects.desk.sync", { wait_ms: 300, version: "0::0", sessions: [] }, "anvil");
  const t0 = Date.now();
  const waiting = call("projects.desk.sync", { wait_ms: 5000, version: r0.version, sessions: [] }, "atlas");
  await new Promise((r) => setTimeout(r, 30));
  await call("projects.desk.journal", { project: "beta", kind: "finding", text: "found it", session: "as-1", harness: "claude" }, "atlas");
  const r = await waiting;
  assert.ok(Date.now() - t0 < 2000, "woken, not timed out");
  assert.notEqual(r.version, r0.version);
  assert.match(r.project.brief, /finding \(atlas · claude · as-1\): found it/);
  await other;
});
