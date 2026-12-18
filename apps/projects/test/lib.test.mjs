// node --test apps/projects/test/lib.test.mjs: the markdown file, the store, the hub's rules
// (as many projects per machine as its slots, slots > 1 only with worktrees, only enabled
// machines, writes only to the machine's own projects), the desk's tool checks, its working dirs
// (real git worktrees in a temp dir), cwd → project and the start contexts, without a fleet.
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { existsSync, mkdirSync, realpathSync, statSync } from "node:fs";
import { mkdtemp, readFile, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { adoptable, briefText, contextEntries, deskCapacity, deskTools, editTodos, effectiveSlots, fromMarkdown, machinesFrom, makeHub, projectForCwd, slug, stamp, Store, toMarkdown, workDir } from "../lib.mjs";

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

/**
 * A hub over a temp store with a fake clock; `call(topic, data, from)` sends like that node.
 * `caps`: what each desk reports as its capacity at check-in (none: an old desk, 1 slot).
 */
async function hubFixture({ caps = {}, state } = {}) {
  const s = await store();
  let t = T0;
  const saved = [];
  const hub = makeHub({ store: s, state, saveState: async (x) => saved.push(x), now: () => t, stale: 30_000 });
  const call = (topic, data, from = "mac") => hub.handlers[topic]({ from, data });
  for (const title of ["Alpha", "Beta", "Gamma", "Delta"]) await call("projects.create", { title });
  for (const n of ["omarchy", "atlas", "anvil"]) await call("projects.desk.sync", { sessions: [], ...(caps[n] ? { capacity: caps[n] } : {}) }, n);
  return { s, hub, call, saved, tick: (ms) => (t += ms) };
}

const projectsOf = (list) => list.machines.map((m) => [m.node, m.enabled, m.projects]);

test("hub: a machine must be enabled before it gets a project; `project` sets exactly one", async () => {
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
  assert.deepEqual(projectsOf(list), [["anvil", false, []], ["atlas", true, ["gamma"]], ["omarchy", true, ["alpha"]]]);
  assert.deepEqual(saved.at(-1).machines.atlas, { enabled: true, projects: ["gamma"], capacity: null });
  await call("projects.machine.set", { node: "atlas", project: null });
  assert.deepEqual(hub.working(), ["alpha"]);
  await call("projects.machine.set", { node: "atlas", project: "gamma" });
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
  assert.deepEqual([first.enabled, first.projects], [false, []]);
  const waiting = call("projects.desk.sync", { wait_ms: 5000, version: first.version, sessions: [] }, "atlas");
  let done = false;
  waiting.then(() => (done = true));
  await new Promise((r) => setTimeout(r, 30));
  assert.equal(done, false, "nothing changed: still waiting");
  await call("projects.machine.set", { node: "atlas", enabled: true, project: "beta" });
  const r = await waiting;
  assert.equal(r.enabled, true);
  assert.deepEqual(r.projects.map((p) => p.id), ["beta"]);
  assert.match(r.projects[0].brief, /^# Beta \(beta\)/);
  await assert.rejects(call("projects.agent.start", { node: "anvil" }), /not a project machine/);
  const a = await call("projects.agent.start", { node: "atlas", prompt: "fix the flake" });
  const other = await call("projects.desk.sync", { sessions: [] }, "omarchy");
  assert.deepEqual(other.actions, []);
  const mine = await call("projects.desk.sync", { version: r.version, sessions: [] }, "atlas");
  assert.deepEqual(mine.actions.map((x) => [x.id, x.kind, x.project, x.prompt]), [[a.request, "start", "beta", "fix the flake"]]);
  await call("projects.desk.sync", { results: [{ id: a.request, session: "as-9", pane: "p1" }], sessions: [{ id: "as-9", harness: "claude", state: "working", project: "beta" }] }, "atlas");
  assert.deepEqual(await call("projects.agent.result", { request: a.request }), { node: "atlas", project: "beta", session: "as-9", pane: "p1", error: null, done_ms: T0 });
  const list = await call("projects.list", {});
  assert.deepEqual(list.projects.find((p) => p.id === "beta").agents.map((x) => [x.id, x.node]), [["as-9", "atlas"]]);
  assert.match(await call("projects.summary", {}), /^(1 agent working · )?4 projects · 1 machine$/);
});

test("hub: an agent blocked on \"trust this folder?\" is a trust card; the answer goes to its desk", async () => {
  const { call } = await hubFixture();
  await call("projects.desk.sync", { sessions: [] }, "atlas");
  await call("projects.machine.set", { node: "atlas", enabled: true, project: "beta" });
  const blocked = { id: "as-9", harness: "claude", state: "blocked", detail: "trust folder", cwd: "/Users/dev/src/beta", mode: "auto", started_by: "app", project: "beta" };
  await call("projects.desk.sync", { sessions: [blocked] }, "atlas");
  const list = await call("projects.list", {});
  const card = list.inbox.find((x) => x.session === "as-9");
  assert.deepEqual([card.type, card.kind, card.cwd, card.node, card.project], ["agent", "trust", "/Users/dev/src/beta", "atlas", "beta"]);
  assert.match(card.text, /Claude Code asks to trust this folder before it starts/);
  assert.match(await call("projects.summary", {}).then((x) => x.text), /^1 needs you · /);
  // a state change reaches the hub on its own (the desk's session watch), not only with a check-in
  await call("projects.desk.sessions", { sessions: [{ ...blocked, state: "working", detail: null }] }, "atlas");
  assert.equal((await call("projects.list", {})).inbox.some((x) => x.session === "as-9"), false);
  assert.equal(await call("projects.summary", {}), "1 agent working · 4 projects · 1 machine");
  await call("projects.desk.sessions", { sessions: [blocked] }, "atlas");
  await assert.rejects(call("projects.desk.sessions", {}, "atlas"), /sessions/);
  await assert.rejects(call("projects.agent.answer", { node: "atlas", session: "as-9", answer: "rm -rf" }), /answer/);
  const a = await call("projects.agent.answer", { node: "atlas", session: "as-9", answer: "trust", allow: true });
  const mine = await call("projects.desk.sync", { sessions: [blocked] }, "atlas");
  assert.deepEqual(mine.actions.map((x) => [x.id, x.kind, x.session, x.answer, x.allow]), [[a.request, "answer", "as-9", "trust", true]]);
  // answered: the agent works, the card is gone
  await call("projects.desk.sync", { results: [{ id: a.request, session: "as-9" }], sessions: [{ ...blocked, state: "working", detail: null }] }, "atlas");
  assert.equal((await call("projects.list", {})).inbox.some((x) => x.session === "as-9"), false);
  assert.equal((await call("projects.agent.result", { request: a.request })).error, null);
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

test("desk tools: the session's own project, one of the machine's; refused otherwise", async () => {
  let cur = [{ id: "alpha" }];
  const sessions = new Map([["as-1", { project: "alpha", harness: "claude" }], ["as-2", { project: "beta", harness: "codex" }], ["as-3", { harness: "claude" }]]);
  const asked = [];
  const tools = Object.fromEntries(deskTools({ current: () => cur, session: (id) => sessions.get(id), ask: async (topic, data) => (asked.push([topic, data]), { project: data.project, kind: data.kind ?? "update", at: "now" }) }).map((t) => [t.name, t]));
  assert.deepEqual(Object.keys(tools), ["project_brief", "project_journal", "project_todo", "project_status"]);
  assert.match(await tools.project_journal.handler({ text: "hi", kind: "followup" }, { session: "as-1" }), /journaled \(followup\) on alpha/);
  assert.deepEqual(asked[0], ["projects.desk.journal", { project: "alpha", session: "as-1", harness: "claude", text: "hi", kind: "followup" }]);
  await assert.rejects(tools.project_journal.handler({ text: "hi" }, { session: "as-2" }), /belongs to project beta/);
  // untagged yet (a quick call during adoption) on a one-project machine: that project
  assert.match(await tools.project_journal.handler({ text: "hi" }, { session: "as-3" }), /on alpha/);
  // two projects: each session writes to its own; an untagged one to neither
  cur = [{ id: "alpha" }, { id: "beta" }];
  assert.match(await tools.project_journal.handler({ text: "hi" }, { session: "as-2" }), /on beta/);
  assert.match(await tools.project_journal.handler({ text: "hi" }, { session: "as-1" }), /on alpha/);
  await assert.rejects(tools.project_journal.handler({ text: "hi" }, { session: "as-3" }), /no project: this machine works on alpha, beta/);
  cur = [];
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
  const other = call("projects.desk.sync", { wait_ms: 300, version: "0:", sessions: [] }, "anvil");
  const t0 = Date.now();
  const waiting = call("projects.desk.sync", { wait_ms: 5000, version: r0.version, sessions: [] }, "atlas");
  await new Promise((r) => setTimeout(r, 30));
  await call("projects.desk.journal", { project: "beta", kind: "finding", text: "found it", session: "as-1", harness: "claude" }, "atlas");
  const r = await waiting;
  assert.ok(Date.now() - t0 < 2000, "woken, not timed out");
  assert.notEqual(r.version, r0.version);
  assert.match(r.projects[0].brief, /finding \(atlas · claude · as-1\): found it/);
  await other;
});

const W2 = { slots: 2, worktrees: true, root: "/wt" };

test("capacity: per machine config → slots; without worktrees one slot whatever slots says", () => {
  assert.deepEqual(deskCapacity({}, "/h"), { slots: 1, worktrees: false, root: "/h/.mmux/worktrees" });
  assert.deepEqual(deskCapacity({ slots: 3, worktrees: true, worktree_root: "~/wt" }, "/h"), { slots: 3, worktrees: true, root: "/h/wt" });
  assert.deepEqual(deskCapacity({ slots: "99", worktrees: "true" }, "/h").slots, 16, "clamped (env values are text)");
  assert.equal(effectiveSlots({ slots: 3, worktrees: false }), 1);
  assert.equal(effectiveSlots({ slots: 3, worktrees: true }), 3);
  assert.equal(effectiveSlots(null), 1, "a desk that never said: one");
});

test("hub: add / remove up to the machine's slots; full is refused with how to raise it", async () => {
  const { hub, call, saved } = await hubFixture({ caps: { omarchy: W2, atlas: { slots: 3, worktrees: false, root: "/wt" } } });
  await call("projects.machine.set", { node: "omarchy", enabled: true, add: "alpha" });
  await call("projects.machine.set", { node: "omarchy", add: "beta" });
  await call("projects.machine.set", { node: "omarchy", add: "beta" }); // already on it: no change
  const full = await call("projects.machine.set", { node: "omarchy", add: "gamma" }).then(() => null, (e) => e);
  assert.equal(full.kind ?? full.code, "permission_denied");
  assert.equal(full.reason, "full");
  assert.match(full.message, /omarchy is full: it works on projects alpha, beta \(2 slots\)\. .*mmux apps config projects slots=3 worktrees=true --on omarchy/);
  // atlas: slots=3 but no worktrees → one slot
  await call("projects.machine.set", { node: "atlas", enabled: true, project: "gamma" });
  await assert.rejects(call("projects.machine.set", { node: "atlas", add: "delta" }), /atlas is full: .*1 slot: without worktrees.*slots=2 worktrees=true --on atlas/);
  // a machine that is off gets nothing
  await assert.rejects(call("projects.machine.set", { node: "anvil", add: "delta" }), /anvil is not a project machine/);
  assert.deepEqual(hub.working(), ["alpha", "beta", "gamma"]);
  const list = await call("projects.list", {});
  assert.equal(list.slots, 3, "Σ effective slots of the enabled machines");
  assert.ok(list.working.length <= list.slots);
  const om = list.machines.find((m) => m.node === "omarchy");
  assert.deepEqual([om.projects, om.slots, om.free, om.capacity], [["alpha", "beta"], 2, 0, W2]);
  assert.deepEqual(saved.at(-1).machines.omarchy, { enabled: true, projects: ["alpha", "beta"], capacity: W2 });
  // remove frees the slot; `project` sets exactly one (the old call)
  await call("projects.machine.set", { node: "omarchy", remove: "alpha" });
  await call("projects.machine.set", { node: "omarchy", add: "delta" });
  assert.deepEqual(hub.machines.omarchy.projects, ["beta", "delta"]);
  await call("projects.machine.set", { node: "omarchy", project: "alpha" });
  assert.deepEqual(hub.machines.omarchy.projects, ["alpha"]);
  // one refused part changes nothing (enable + a project that doesn't exist)
  await assert.rejects(call("projects.machine.set", { node: "anvil", enabled: true, add: "nope" }), /no project nope/);
  assert.equal(hub.machines.anvil.enabled, false);
});

test("hub: writes go to any of the machine's projects, nothing else; agent start names one", async () => {
  const { s, call } = await hubFixture({ caps: { omarchy: W2 } });
  await call("projects.machine.set", { node: "omarchy", enabled: true, add: "alpha" });
  await call("projects.machine.set", { node: "omarchy", add: "beta" });
  const w = (project) => call("projects.desk.journal", { project, kind: "update", text: `on ${project}`, session: "as-1", harness: "claude" }, "omarchy");
  await w("alpha");
  await w("beta");
  await assert.rejects(w("gamma"), /omarchy is on projects alpha, beta, not gamma/);
  assert.equal(s.get("alpha").journal[0].text, "on alpha");
  assert.equal(s.get("beta").journal[0].text, "on beta");
  await assert.rejects(call("projects.agent.start", { node: "omarchy" }), /`project` is required: omarchy works on alpha, beta/);
  await assert.rejects(call("projects.agent.start", { node: "omarchy", project: "gamma" }), /not gamma/);
  const a = await call("projects.agent.start", { node: "omarchy", project: "beta" });
  assert.equal(a.project, "beta");
  // the desk hears both projects (in order), with their briefs; reports its dirs; the rows show them
  const r = await call("projects.desk.sync", { sessions: [{ id: "as-1", harness: "claude", state: "working", project: "alpha" }, { id: "as-2", harness: "claude", state: "idle", project: "beta" }], dirs: [{ id: "alpha", dir: "/wt/alpha" }, { id: "beta", dir: null, error: "not a git repo" }] }, "omarchy");
  assert.deepEqual(r.projects.map((p) => p.id), ["alpha", "beta"]);
  assert.deepEqual(r.actions.map((x) => x.project), ["beta"]);
  const list = await call("projects.list", {});
  const row = (id) => list.projects.find((p) => p.id === id);
  assert.deepEqual(row("alpha").dirs, [{ node: "omarchy", dir: "/wt/alpha", error: null }]);
  assert.deepEqual(row("beta").dirs, [{ node: "omarchy", dir: null, error: "not a git repo" }]);
  assert.deepEqual([row("alpha").agents.map((x) => x.id), row("beta").agents.map((x) => x.id)], [["as-1"], ["as-2"]], "each project's agents only");
  assert.deepEqual(list.machines.find((m) => m.node === "omarchy").dirs, { alpha: { dir: "/wt/alpha", error: null }, beta: { dir: null, error: "not a git repo" } });
});

test("hub: a desk whose capacity went down keeps its first projects only", async () => {
  const { hub, call, saved } = await hubFixture({ caps: { omarchy: { slots: 3, worktrees: true, root: "/wt" } } });
  for (const id of ["alpha", "beta", "gamma"]) await call("projects.machine.set", { node: "omarchy", enabled: true, add: id });
  assert.deepEqual(hub.working(), ["alpha", "beta", "gamma"]);
  const r = await call("projects.desk.sync", { capacity: W2 }, "omarchy");
  assert.deepEqual(r.projects.map((p) => p.id), ["alpha", "beta"]);
  assert.deepEqual(saved.at(-1).machines.omarchy.projects, ["alpha", "beta"]);
  await call("projects.desk.sync", { capacity: { slots: 2, worktrees: false, root: "/wt" } }, "omarchy");
  assert.deepEqual(hub.working(), ["alpha"], "worktrees off: one");
});

test("hub: .machines.json from before slots (`project`) is read as a list; capacity kept", async () => {
  const machines = machinesFrom({ machines: { atlas: { enabled: true, project: "beta" }, anvil: { enabled: false, project: null }, omarchy: { enabled: true, projects: ["alpha", "gamma", "alpha"], capacity: W2 } } });
  assert.deepEqual(Object.fromEntries(Object.entries(machines).map(([n, m]) => [n, [m.enabled, m.projects, m.capacity]])), { atlas: [true, ["beta"], null], anvil: [false, [], null], omarchy: [true, ["alpha", "gamma"], W2] });
  const { hub, call } = await hubFixture({ state: { machines }, caps: { omarchy: W2 } });
  assert.deepEqual(hub.working(), ["alpha", "beta", "gamma"]);
  assert.equal(hub.slots(), 3);
  await assert.rejects(call("projects.machine.set", { node: "omarchy", add: "delta" }), /full/);
});

test("cwd → project: inside a project's dir (real paths, longest wins); one project: any; several: none", () => {
  const a = { id: "alpha" };
  const b = { id: "beta" };
  const dirs = new Map([["alpha", { dir: "/wt/alpha" }], ["beta", { dir: "/wt/beta" }]]);
  const real = (p) => p.replace(/^\/link/, "/wt");
  assert.equal(projectForCwd("/wt/alpha", [a, b], dirs), a);
  assert.equal(projectForCwd("/wt/beta/src/x", [a, b], dirs), b);
  assert.equal(projectForCwd("/link/beta/src", [a, b], dirs, real), b, "the real path counts");
  assert.equal(projectForCwd("/wt/alphabet", [a, b], dirs), null, "a name prefix is not the dir");
  assert.equal(projectForCwd("/home/me", [a, b], dirs), null, "several projects, outside them: none");
  assert.equal(projectForCwd("", [a, b], dirs), null);
  assert.equal(projectForCwd("/home/me", [a], dirs), a, "one project: any session works on it");
  assert.equal(projectForCwd("/wt/beta", [a], dirs), a, "…even in a dir the machine left");
  const nested = new Map([["alpha", { dir: "/r" }], ["beta", { dir: "/r/sub" }]]);
  assert.equal(projectForCwd("/r/sub/x", [a, b], nested), b, "the longest dir wins");
  assert.equal(projectForCwd("/x", [], dirs), null);
});

test("start contexts: one project → one machine-wide; several → a list + one per project dir", () => {
  const a = { id: "alpha", title: "Alpha", brief: "# Alpha (alpha)\n\n## Open todos\n- [t1] ship" };
  const b = { id: "beta", title: "Beta", brief: "# Beta (beta)\n\n## Open todos\n- [t4] backups" };
  const dirs = new Map([["alpha", { dir: "/wt/alpha" }], ["beta", { dir: null, error: "not a git repo" }]]);
  const one = contextEntries("omarchy", [a], dirs);
  assert.deepEqual(one.map((e) => e.cwd), [null]);
  assert.match(one[0].text, /^mmux projects: this machine \(omarchy\) is working on the project "Alpha" \(alpha\)/);
  dirs.set("beta", { dir: "/wt/beta" });
  const two = contextEntries("omarchy", [a, b], dirs);
  assert.deepEqual(two.map((e) => e.cwd), [null, "/wt/alpha", "/wt/beta"]);
  assert.match(two[0].text, /works on 2 projects at once, each in its own dir:\n- "Alpha" \(alpha\): cd \/wt\/alpha\n- "Beta" \(beta\): cd \/wt\/beta\n/);
  assert.match(two[0].text, /no project tools/);
  assert.match(two[2].text, /^mmux projects: you are in \/wt\/beta, the working dir of the project "Beta" \(beta\) on omarchy/);
  assert.match(two[2].text, /- \[t4\] backups/);
  assert.match(two[2].text, /mmux tool project_journal/);
  assert.doesNotMatch(two[2].text, /Alpha|t1/, "beta's context says nothing of alpha");
  dirs.set("beta", { dir: null, error: "not a git repo" });
  const err = contextEntries("omarchy", [a, b], dirs);
  assert.deepEqual(err.map((e) => e.cwd), [null, "/wt/alpha"], "no dir: no entry for it");
  assert.match(err[0].text, /"Beta" \(beta\): no working dir here \(not a git repo\)/);
  assert.ok(two.every((e) => e.text.length <= 3500));
  assert.deepEqual(contextEntries("omarchy", [], dirs), []);
});

/** A real git repo with one commit in `dir`. */
function gitRepo(dir) {
  mkdirSync(dir, { recursive: true });
  const g = (...a) => execFileSync("git", ["-C", dir, ...a], { stdio: "pipe", env: { ...process.env, GIT_AUTHOR_NAME: "t", GIT_AUTHOR_EMAIL: "t@t", GIT_COMMITTER_NAME: "t", GIT_COMMITTER_EMAIL: "t@t" } });
  g("init", "-q", "-b", "main");
  execFileSync("sh", ["-c", "echo hi > README"], { cwd: dir });
  g("add", "README");
  g("commit", "-q", "-m", "one");
  return g;
}

const realIo = {
  git: async (args) => execFileSync("git", args, { stdio: "pipe" }).toString(),
  isDir: (p) => existsSync(p) && statSync(p).isDirectory(),
  exists: existsSync,
  mkdir: (p) => mkdirSync(p, { recursive: true }),
  real: (p) => { try { return realpathSync(p); } catch { return p; } },
};

test("working dirs: a git worktree per project (made once, reused, never overwritten); else the repo", async () => {
  const tmp = realpathSync(await mkdtemp(join(tmpdir(), "projects-wt-")));
  const repo = join(tmp, "repo");
  const g = gitRepo(repo);
  const cap = { slots: 2, worktrees: true, root: join(tmp, "wt") };
  const a = await workDir({ id: "alpha", repo }, cap, realIo);
  assert.deepEqual(a, { id: "alpha", dir: join(tmp, "wt", "alpha") });
  assert.match(g("-C", a.dir, "branch", "--show-current").toString(), /^projects\/alpha/);
  const b = await workDir({ id: "beta", repo }, cap, realIo);
  assert.equal(b.dir, join(tmp, "wt", "beta"));
  assert.notEqual(a.dir, b.dir);
  // again (a desk restart): the same worktree
  assert.deepEqual(await workDir({ id: "alpha", repo }, cap, realIo), a);
  // the branch exists but its worktree is gone (pruned by hand): a new worktree on that branch
  execFileSync("git", ["-C", repo, "worktree", "remove", b.dir]);
  assert.deepEqual(await workDir({ id: "beta", repo }, cap, realIo), b);
  // a dir in the way that is not a worktree: left alone, an error
  mkdirSync(join(tmp, "wt", "gamma"));
  await writeFile(join(tmp, "wt", "gamma", "mine.txt"), "keep me");
  const c = await workDir({ id: "gamma", repo }, cap, realIo);
  assert.equal(c.dir, null);
  assert.match(c.error, /exists and is not a worktree/);
  assert.equal(await readFile(join(tmp, "wt", "gamma", "mine.txt"), "utf8"), "keep me");
  // not a git repo, missing, none
  mkdirSync(join(tmp, "plain"));
  assert.match((await workDir({ id: "d", repo: join(tmp, "plain") }, cap, realIo)).error, /not a git repo/);
  assert.match((await workDir({ id: "d", repo: join(tmp, "nope") }, cap, realIo)).error, /is not a directory/);
  assert.match((await workDir({ id: "d", repo: "" }, cap, realIo)).error, /no repo/);
  // without worktrees: the repo itself (any dir), no repo: no dir and no error
  const one = { slots: 1, worktrees: false, root: cap.root };
  assert.deepEqual(await workDir({ id: "alpha", repo: join(tmp, "plain") }, one, realIo), { id: "alpha", dir: join(tmp, "plain") });
  assert.deepEqual(await workDir({ id: "alpha", repo: "" }, one, realIo), { id: "alpha", dir: null });
});

test("asks: open questions, follow-ups and blockers reach the inbox until answered, resolved or made a todo", async () => {
  const { s, call } = await hubFixture();
  await call("projects.machine.set", { node: "omarchy", enabled: true, project: "alpha" });
  await call("projects.desk.sync", { sessions: [{ id: "as-1", harness: "claude", state: "blocked", mode: "auto", pane: "p1", started_by: "app", project: "alpha" }] }, "omarchy");
  const w = (kind, text) => call("projects.desk.journal", { project: "alpha", kind, text, session: "as-1", harness: "claude" }, "omarchy");
  await w("question", "Postgres or SQLite?");
  await w("followup", "Ask Sam about retries\n\nhe owns the webhooks");
  await w("blocker", "CI has no database");
  await w("update", "wired the handler");
  let l = await call("projects.list", {});
  const asks = l.inbox.filter((x) => x.type === "ask");
  assert.deepEqual(asks.map((x) => x.kind), ["blocker", "followup", "question"], "newest first");
  assert.ok(asks.every((x) => x.project === "alpha" && x.title && x.ref && x.by === "omarchy · claude · as-1"));
  const waiting = l.inbox.find((x) => x.type === "agent");
  assert.equal(waiting.session, "as-1", "a blocked agent needs a person too");
  assert.equal(waiting.text, "wired the handler", "with what it last wrote");
  assert.deepEqual(await call("projects.summary", {}), { text: "4 need you · 4 projects · 1 machine", attention: true }, "the status line counts the same");
  // a blocker you wrote stays open for the agents (their brief) but is not waiting on you
  await call("projects.journal", { id: "alpha", kind: "blocker", text: "waiting on finance" });
  assert.equal((await call("projects.list", {})).inbox.length, 4);
  assert.match(briefText(s.get("alpha")), /blocker \(you\): waiting on finance/);
  const [blocker, followup, question] = asks;
  // answer → an `answer` entry naming it; the agent reads it in its brief
  await call("projects.answer", { id: "alpha", ref: question.ref, text: "SQLite: one file" });
  // resolve → a `resolved` entry; make todo → a todo + a resolved entry
  await call("projects.answer", { id: "alpha", ref: blocker.ref, resolve: true });
  await call("projects.answer", { id: "alpha", ref: followup.ref, todo: true });
  const p = s.get("alpha");
  assert.equal(p.journal[2].kind, "answer");
  assert.equal(p.journal[2].text, `re: ${question.ref}\n\nSQLite: one file`);
  assert.equal(p.journal[0].text, `re: ${followup.ref}\n\n→ todo t1`);
  assert.deepEqual(p.todos.map((t) => [t.text, t.by]), [["Ask Sam about retries", "you"]]);
  assert.match(briefText(p), /SQLite: one file/);
  l = await call("projects.list", {});
  assert.deepEqual(l.inbox.filter((x) => x.type === "ask"), [], "all closed");
  assert.deepEqual(l.projects[0].asks.map((a) => [a.kind, a.by]), [["blocker", "you"]], "yours stays open (for the agents)");
  // survives the file: the `re:` line is plain journal text
  const again = fromMarkdown("alpha", toMarkdown(p));
  assert.equal(again.journal[2].text, `re: ${question.ref}\n\nSQLite: one file`);
  await assert.rejects(call("projects.answer", { id: "alpha", ref: "2001-01-01 00:00:00 UTC", text: "x" }), /no journal entry/);
  await assert.rejects(call("projects.answer", { id: "alpha", ref: question.ref }), /text/);
  // each agent's latest entry rides along with it
  const g = await call("projects.get", { id: "alpha" });
  assert.equal(g.agents[0].last.kind, "update");
});

test("every topic a panel asks the hub for is allowed by the app's mac -> hub talk line", async () => {
  // a request the bus refuses shows up only as a dead button (the trust card did, before this test)
  const dir = new URL("..", import.meta.url).pathname;
  const toml = await readFile(join(dir, "app.toml"), "utf8");
  const line = toml.split("\n").find((l) => l.startsWith('"mac -> hub"'));
  const allowed = new Set([...line.matchAll(/topic:([a-z.]+)/g)].map((m) => m[1]));
  const { readdirSync } = await import("node:fs");
  const asked = new Set();
  for (const f of readdirSync(join(dir, "web")).filter((f) => f.endsWith(".js"))) {
    const src = await readFile(join(dir, "web", f), "utf8");
    for (const m of src.matchAll(/P\.ask\(\s*"([a-z.]+)"/g)) asked.add(m[1]);
  }
  assert.ok(asked.size >= 8, `found the panels' requests (${[...asked]})`);
  assert.deepEqual([...asked].filter((t) => !allowed.has(t)), []);
});
