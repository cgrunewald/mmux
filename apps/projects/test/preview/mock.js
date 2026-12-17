// A stand-in for the mmux panel bridge (mmux.app) over the real hub logic (lib.mjs makeHub on an
// in-memory store), so the panels can be looked at in a plain browser: test/preview/*.html.
import { makeHub, editTodos } from "../../lib.mjs";

const now = Date.now();
const H = 3600e3;
const mem = new Map();
const store = {
  all: () => [...mem.values()],
  get(id) { const p = mem.get(id); if (!p) throw Object.assign(new Error(`no project ${id}`), { code: "not_found" }); return p; },
  async change(id, fn) { const p = structuredClone(this.get(id)); await fn(p); p.updated = Date.now(); mem.set(id, p); return p; },
  async create(m, body) { const id = m.title.toLowerCase().replace(/[^a-z0-9]+/g, "-"); const p = { id, status: "planned", priority: "p2", tags: [], ...m, body, todos: [], journal: [], created: Date.now(), updated: Date.now() }; mem.set(id, p); return p; },
  async remove(id) { mem.delete(id); return { id }; },
};
const P = (id, o) => mem.set(id, { id, tags: [], body: "", todos: [], journal: [], created: now - 90 * 24 * H, updated: now - H, ...o });
P("payments", {
  title: "Payments revamp", status: "active", priority: "p0", start: "2026-12-01", due: "2027-01-15", repo: "~/src/payments", tags: ["billing", "q1"],
  summary: "migration written; waiting on Sam about webhook retries",
  body: "Why: the old pipeline drops events under load.\n\n## Plan\n\n1. Move webhooks onto the queue\n2. Idempotency keys on every handler\n3. Dead-letter queue + a replay command\n\n> Keep the old path until the replay works.",
  todos: [{ id: "t1", text: "Write the migration", done: true, by: "omarchy · claude · as-01MA2" }, { id: "t2", text: "Ask Sam whether webhooks retry on 5xx", done: false, by: "omarchy · claude · as-01MA2" }, { id: "t3", text: "Replay command for the dead-letter queue", done: false, by: "you" }],
  journal: [
    { at: now - 4 * 60e3, kind: "status", by: "omarchy · claude · as-01MA2", text: "status → active: migration written; waiting on Sam" },
    { at: now - 9 * 60e3, kind: "followup", by: "omarchy · claude · as-01MA2", text: "Sam: do webhooks retry on 5xx?\n\n- if yes: idempotency keys are enough\n- if no: we need the dead-letter queue first" },
    { at: now - 30 * 60e3, kind: "decision", by: "omarchy · claude · as-01MA2", text: "Use the existing `jobs` table for the queue instead of adding Redis." },
    { at: now - 2 * H, kind: "note", by: "you", text: "Talked to finance: the **January** close is the deadline." },
  ],
});
P("search", { title: "Search relevance", status: "active", priority: "p1", due: "2027-02-01", repo: "~/src/search", summary: "evaluating BM25 vs. embeddings on the golden set", todos: [{ id: "t1", text: "Build the golden set", done: true }, { id: "t2", text: "Run the eval", done: false }], journal: [{ at: now - 20 * 60e3, kind: "finding", by: "atlas · claude · as-01MB7", text: "Embeddings win on long queries (+11% nDCG), lose on part numbers." }] });
P("onboarding", { title: "Onboarding emails", status: "planned", priority: "p2", tags: ["growth"], todos: [{ id: "t1", text: "Draft the 3-email sequence", done: false }] });
P("billing-export", { title: "Billing CSV export", status: "blocked", priority: "p1", summary: "blocked on the finance schema", journal: [{ at: now - 26 * H, kind: "blocker", by: "atlas · codex · as-01M9Z", text: "The finance team hasn't decided the column set." }] });
P("old-dashboard", { title: "Retire the old dashboard", status: "done", priority: "p3" });

let t = now;
const hub = makeHub({ store, now: () => Date.now() });
const call = (topic, data, from = "mac") => hub.handlers[topic]({ from, data });
const ready = (async () => {
  for (const n of ["anvil", "atlas", "mac", "omarchy"]) await call("projects.desk.sync", { sessions: [] }, n);
  await call("projects.machine.set", { node: "omarchy", enabled: true, project: "payments" });
  await call("projects.machine.set", { node: "atlas", enabled: true, project: "search" });
  await call("projects.desk.sync", { sessions: [{ id: "as-01MA2", harness: "claude", state: "working", mode: "auto", pane: "p1", started_by: "app", project: "payments" }, { id: "as-01MA9", harness: "claude", state: "idle", mode: "human", pane: "p4", started_by: "detected", project: "payments" }] }, "omarchy");
  await call("projects.desk.sync", { sessions: [{ id: "as-01MB7", harness: "claude", state: "blocked", mode: "auto", pane: "p2", started_by: "app", project: "search" }] }, "atlas");
})();
void t;
void editTodos;

const ctx = { workspace: { id: "2", index: 2, name: new URLSearchParams(location.search).get("ws") ?? "payments" }, pane: { node: new URLSearchParams(location.search).get("node") ?? "omarchy", pane: "p1" }, worktree: null, panel: { app: "projects", panel: "project" } };
window.mmux = {
  app: {
    name: "projects",
    theme: {},
    async request(role, topic, data) {
      await ready;
      try { return structuredClone(await call(topic, data)); } catch (e) { throw { code: e.code ?? e.kind ?? "internal", message: e.message, origin: "service" }; }
    },
    subscribe() {},
    commands: { run: async (c) => ({ ok: true, results: [{ ok: true, command: c }] }) },
    onContext(cb) { setTimeout(() => cb(ctx), 0); return () => {}; },
    context: async () => ctx,
  },
};
