// The projects film's starting state: five project files and which machine works on which, written
// into <dir> (the hub's `[config] dir`). atlas is on "search"; devbox-7 is not a project machine yet
// (the film turns it on). Times are relative to now.
//   node projects-seed.mjs <dir> <checkout repo on devbox-7>
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { toMarkdown } from "../../../../../apps/projects/lib.mjs";

const [dir, repo] = process.argv.slice(2);
if (!dir || !repo) throw new Error("usage: projects-seed.mjs <dir> <repo>");
mkdirSync(dir, { recursive: true });
const now = Date.now(), H = 3600e3, M = 60e3;
const P = (id, o) => writeFileSync(join(dir, `${id}.md`), toMarkdown({ tags: [], body: "", todos: [], journal: [], created: now - 40 * 24 * H, updated: now - H, ...o }));

P("checkout", {
  title: "Checkout v2", status: "active", priority: "p0", start: "2026-12-01", due: "2027-01-15", owner: "maya", repo, tags: ["web", "q1"],
  summary: "card form moved to the new API; Apple Pay next",
  body: "Why: the old checkout drops 4% of carts on mobile.\n\n## Plan\n\n1. Card form on the payments API\n2. Apple Pay and Google Pay\n3. One-page flow behind a flag\n\n> Keep the old flow until the flag is at 100%.",
  todos: [
    { id: "t1", text: "Card form on the new API", done: true, by: "you" },
    { id: "t2", text: "Apple Pay button", done: false, by: "you" },
  ],
  journal: [{ at: now - 3 * H, kind: "note", by: "you", text: "Design signed off the one-page layout." }],
});
P("search", {
  title: "Search relevance", status: "active", priority: "p1", due: "2027-02-01", repo: "~/src/search",
  summary: "evaluating BM25 vs. embeddings on the golden set",
  todos: [{ id: "t1", text: "Build the golden set", done: true }, { id: "t2", text: "Run the eval", done: false }],
  journal: [{ at: now - 20 * M, kind: "finding", by: "atlas · claude", text: "Embeddings win on long queries (+11% nDCG), lose on part numbers." }],
});
P("onboarding", { title: "Onboarding emails", status: "planned", priority: "p2", tags: ["growth"], todos: [{ id: "t1", text: "Draft the 3-email sequence", done: false }] });
P("billing-export", {
  title: "Billing CSV export", status: "blocked", priority: "p1", repo: "~/src/billing", summary: "blocked on the finance schema",
  journal: [{ at: now - 26 * H, kind: "blocker", by: "omarchy · codex", text: "The finance team hasn't decided the column set." }],
});
P("old-dashboard", { title: "Retire the old dashboard", status: "done", priority: "p3" });

writeFileSync(join(dir, ".machines.json"), JSON.stringify({ machines: { atlas: { enabled: true, projects: ["search"] }, omarchy: { enabled: false, projects: [] } } }, null, 2));
console.log(`seeded ${dir}`);
