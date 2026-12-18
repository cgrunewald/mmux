// Sample projects for looking at the panels: the hub's own logic (lib.mjs makeHub) over an
// in-memory store with five projects, two machines on projects (agents, hooks): `on[0]` with one
// slot (payments, in its repo), `on[1]` with 3 slots and worktrees (search and billing-export, a
// worktree each; one slot free). Used by
// test/preview/mock.js (a browser) and crates/mmux-ffi/fixtures/apps-real.mjs (the app's UI tests).
import { makeHub, stamp } from "../lib.mjs";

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
  const A = `${a} · claude · as-01MA2`, B = `${b} · claude · as-01MB7`;
  const q1 = now - 52 * 60e3;
  P("payments", {
    title: "Payments revamp", status: "active", priority: "p0", start: "2026-12-01", due: "2027-01-15", repo: "~/src/payments", tags: ["billing", "q1"],
    summary: "webhooks on the queue, idempotent; dead-letter queue next",
    body: "Why: the old pipeline drops events under load (~0.4% of Stripe webhooks at peak).\n\n## Plan\n\n1. Move webhooks onto the queue\n2. Idempotency keys on every handler\n3. Dead-letter queue + a replay command\n\n## Done when\n\n- zero dropped events in a 24 h soak at 3× peak\n- `bin/replay` can re-run any hour of events\n\n> Keep the old path until the replay works.",
    todos: [
      { id: "t1", text: "Write the migration", done: true, by: A },
      { id: "t2", text: "Idempotency key on every webhook handler", done: true, by: A },
      { id: "t3", text: "Ask Sam whether webhooks retry on 5xx", done: false, by: A },
      { id: "t4", text: "Dead-letter queue + replay command", done: false, by: "you" },
      { id: "t5", text: "24 h soak at 3× peak", done: false, by: "you" },
    ],
    journal: [
      { at: now - 3 * 60e3, kind: "update", by: A, text: "Moved the webhook handlers onto the `jobs` queue.\n\n- `POST /webhooks/stripe` now enqueues and answers **202** in ~4 ms (was 180 ms)\n- every handler is idempotent on `event.id` (unique index below)\n- a failed job retries 5× with backoff, then stays `failed` for the dead-letter queue\n\n```sql\ncreate unique index webhook_events_event_id on webhook_events (event_id);\n```\n\nTests: 48 passed, 0 failed. The old `/v1/hooks` path still runs alongside (see my question)." },
      { at: now - 4 * 60e3, kind: "status", by: A, text: "status → active: webhooks on the queue, idempotent; dead-letter queue next" },
      { at: now - 9 * 60e3, kind: "followup", by: A, text: "Sam: do Stripe webhooks retry on 5xx for us, or did we turn that off?\n\n- if they retry: idempotency keys are enough, and the dead-letter queue can wait\n- if not: we need the dead-letter queue **before** cutting the old path" },
      { at: now - 21 * 60e3, kind: "question", by: A, text: "Keep the old `/v1/hooks` path until the replay command works, or cut it now? Cutting it removes ~400 lines and one cron, but Stripe's in-flight retries to it would 404 for up to 3 days." },
      { at: now - 40 * 60e3, kind: "answer", by: "you", text: `re: ${stamp(q1)}\n\nThe jobs table. No new infra this quarter.` },
      { at: q1, kind: "question", by: A, text: "Queue on Redis streams, or the existing `jobs` table? Redis is faster; the table needs no new infra and we already back it up." },
      { at: now - 58 * 60e3, kind: "decision", by: A, text: "Handlers return 202 as soon as the event is stored; work happens on the queue." },
      { at: now - 2 * H, kind: "note", by: "you", text: "Talked to finance: the **January** close is the deadline." },
    ],
  });
  P("search", { title: "Search relevance", status: "active", priority: "p1", due: "2027-02-01", repo: "~/src/search", summary: "embeddings win on long queries; part numbers need exact match", todos: [{ id: "t1", text: "Build the golden set", done: true, by: B }, { id: "t2", text: "Run the eval", done: true, by: B }, { id: "t3", text: "Hybrid ranker: BM25 for part numbers", done: false, by: B }], journal: [{ at: now - 6 * 60e3, kind: "blocker", by: B, text: "12 of the 300 golden queries have no judged results, so their nDCG is 0 whatever we do. Can someone judge them, or should I drop them from the set?" }, { at: now - 20 * 60e3, kind: "finding", by: B, text: "Embeddings win on long queries (**+11% nDCG@10**), lose on part numbers (−23%).\n\nA hybrid (BM25 when the query looks like a part number) gets both." }] });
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

