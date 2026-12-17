// Sample projects for looking at the panels: the hub's own logic (lib.mjs makeHub) over an
// in-memory store with five projects, two machines on projects (agents, hooks): `on[0]` with one
// slot (payments, in its repo), `on[1]` with 3 slots and worktrees (search and billing-export, a
// worktree each; one slot free). Used by
// test/preview/mock.js (a browser) and crates/mmux-ffi/fixtures/apps-real.mjs (the app's UI tests).
import { makeHub } from "../lib.mjs";

const H = 3600e3;
const mem = new Map();
const store = {
  clock: () => Date.now(),
  all: () => [...mem.values()],
  get(id) { const p = mem.get(id); if (!p) throw Object.assign(new Error(`no project ${id}`), { code: "not_found" }); return p; },
  async change(id, fn) { const p = structuredClone(this.get(id)); await fn(p); p.updated = this.clock(); mem.set(id, p); return p; },
  async create(m, body) { const id = m.title.toLowerCase().replace(/[^a-z0-9]+/g, "-"); const p = { id, status: "planned", priority: "p2", tags: [], ...m, body, todos: [], journal: [], created: Date.now(), updated: Date.now() }; mem.set(id, p); return p; },
  async remove(id) { mem.delete(id); return { id }; },
};
/** The sample projects, their times relative to `now`. */
function seed(now, a, b) {
  mem.clear();
  const P = (id, o) => mem.set(id, { id, tags: [], body: "", todos: [], journal: [], created: now - 90 * 24 * H, updated: now - H, ...o });
  P("payments", {
    title: "Payments revamp", status: "active", priority: "p0", start: "2026-12-01", due: "2027-01-15", repo: "~/src/payments", tags: ["billing", "q1"],
    summary: "migration written; waiting on Sam about webhook retries",
    body: "Why: the old pipeline drops events under load.\n\n## Plan\n\n1. Move webhooks onto the queue\n2. Idempotency keys on every handler\n3. Dead-letter queue + a replay command\n\n> Keep the old path until the replay works.",
    todos: [{ id: "t1", text: "Write the migration", done: true, by: `${a} · claude · as-01MA2` }, { id: "t2", text: "Ask Sam whether webhooks retry on 5xx", done: false, by: `${a} · claude · as-01MA2` }, { id: "t3", text: "Replay command for the dead-letter queue", done: false, by: "you" }],
    journal: [
      { at: now - 4 * 60e3, kind: "status", by: `${a} · claude · as-01MA2`, text: "status → active: migration written; waiting on Sam" },
      { at: now - 9 * 60e3, kind: "followup", by: `${a} · claude · as-01MA2`, text: "Sam: do webhooks retry on 5xx?\n\n- if yes: idempotency keys are enough\n- if no: we need the dead-letter queue first" },
      { at: now - 30 * 60e3, kind: "decision", by: `${a} · claude · as-01MA2`, text: "Use the existing `jobs` table for the queue instead of adding Redis." },
      { at: now - 2 * H, kind: "note", by: "you", text: "Talked to finance: the **January** close is the deadline." },
    ],
  });
  P("search", { title: "Search relevance", status: "active", priority: "p1", due: "2027-02-01", repo: "~/src/search", summary: "evaluating BM25 vs. embeddings on the golden set", todos: [{ id: "t1", text: "Build the golden set", done: true }, { id: "t2", text: "Run the eval", done: false }], journal: [{ at: now - 20 * 60e3, kind: "finding", by: `${b} · claude · as-01MB7`, text: "Embeddings win on long queries (+11% nDCG), lose on part numbers." }] });
  P("onboarding", { title: "Onboarding emails", status: "planned", priority: "p2", tags: ["growth"], todos: [{ id: "t1", text: "Draft the 3-email sequence", done: false }] });
  P("billing-export", { title: "Billing CSV export", status: "blocked", priority: "p1", repo: "~/src/billing", summary: "blocked on the finance schema", journal: [{ at: now - 26 * H, kind: "blocker", by: `${b} · codex · as-01M9Z`, text: "The finance team hasn't decided the column set." }] });
  P("old-dashboard", { title: "Retire the old dashboard", status: "done", priority: "p3" });
}

/** A hub over the sample projects: `nodes` checked in, `on[0]` on payments, `on[1]` on search and billing-export (worktrees); times from `now`. */
export async function sampleHub({ nodes = ["anvil", "atlas", "mac", "omarchy"], on = ["omarchy", "atlas"], now = Date.now() } = {}) {
  seed(now, on[0], on[1]);
  const clock = () => now;
  store.clock = clock;
  const hub = makeHub({ store, now: clock });
  const call = (topic, data, from = "mac") => hub.handlers[topic]({ from, data });
  const wt = "/home/you/.mmux/worktrees";
  const caps = { [on[0]]: { slots: 1, worktrees: false, root: wt }, [on[1]]: { slots: 3, worktrees: true, root: wt } };
  for (const n of nodes) await call("projects.desk.sync", { sessions: [], capacity: caps[n] ?? { slots: 1, worktrees: false, root: wt } }, n);
  await call("projects.machine.set", { node: on[0], enabled: true, project: "payments" });
  await call("projects.machine.set", { node: on[1], enabled: true, add: "search" });
  await call("projects.machine.set", { node: on[1], add: "billing-export" });
  await call("projects.desk.sync", { dirs: [{ id: "payments", dir: "/home/you/src/payments" }], sessions: [{ id: "as-01MA2", harness: "claude", state: "working", mode: "auto", pane: "p1", started_by: "app", project: "payments" }, { id: "as-01MA9", harness: "claude", state: "idle", mode: "human", pane: "p4", started_by: "detected", project: "payments" }] }, on[0]);
  await call("projects.desk.sync", { hooks: { claude: true, codex: true } }, on[0]);
  await call("projects.desk.sync", { hooks: { claude: true, codex: false }, dirs: [{ id: "search", dir: `${wt}/search` }, { id: "billing-export", dir: `${wt}/billing-export` }], sessions: [{ id: "as-01MB7", harness: "claude", state: "blocked", mode: "auto", pane: "p2", started_by: "app", project: "search" }, { id: "as-01MC1", harness: "codex", state: "idle", mode: "auto", pane: "p3", started_by: "detected", project: "billing-export" }] }, on[1]);
  return call;
}

