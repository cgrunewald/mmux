// The real-agent run's starting state (tools/real-fleet.sh on the host): the same five projects as
// projects-seed.mjs, with real work in real repos. Checkout v2's open todo is a failing test in
// <base>/repos/checkout; Search relevance is atlas's, in <base>/repos/search. devbox-7 is not a project
// machine yet (the film turns it on).
//   node projects-seed-real.mjs <base>        → <base>/projects-data
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { toMarkdown } from "../../../../../apps/projects/lib.mjs";

const [base] = process.argv.slice(2);
if (!base) throw new Error("usage: projects-seed-real.mjs <base>");
const dir = join(base, "projects-data");
mkdirSync(dir, { recursive: true });
const now = Date.now(), H = 3600e3;
const P = (id, o) => writeFileSync(join(dir, `${id}.md`), toMarkdown({ tags: [], body: "", todos: [], journal: [], created: now - 40 * 24 * H, updated: now - H, ...o }));

P("checkout", {
  title: "Checkout v2", status: "active", priority: "p0", start: "2026-12-01", due: "2027-01-15", owner: "maya", repo: join(base, "repos/checkout"), tags: ["web", "q1"],
  summary: "card form on the new API; card numbers next",
  body: "Why: the old checkout drops 4% of carts on mobile.\n\n## Plan\n\n1. Card form on the payments API\n2. Accept card numbers the way people type them\n3. Apple Pay and Google Pay\n\n`npm test` runs the tests.",
  todos: [
    { id: "t1", text: "Card form on the new API", done: true, by: "you" },
    { id: "t2", text: "Accept card numbers with spaces and dashes (test/card.test.js fails)", done: false, by: "you" },
    { id: "t3", text: "Apple Pay button", done: false, by: "you" },
  ],
  journal: [{ at: now - 3 * H, kind: "note", by: "you", text: "Design signed off the one-page layout." }],
});
P("search", {
  title: "Search relevance", status: "active", priority: "p1", due: "2027-02-01", repo: join(base, "repos/search"),
  summary: "word-share ranking in; exact phrases next",
  todos: [{ id: "t1", text: "Word-share ranking", done: true }, { id: "t2", text: "Rank exact phrase matches first, with a test", done: false }],
});
P("onboarding", { title: "Onboarding emails", status: "planned", priority: "p2", tags: ["growth"], todos: [{ id: "t1", text: "Draft the 3-email sequence", done: false }] });
P("billing-export", {
  title: "Billing CSV export", status: "blocked", priority: "p1", summary: "blocked on the finance schema",
  journal: [{ at: now - 26 * H, kind: "blocker", by: "you", text: "The finance team hasn't decided the column set." }],
});
P("old-dashboard", { title: "Retire the old dashboard", status: "done", priority: "p3" });

writeFileSync(join(dir, ".machines.json"), JSON.stringify({ machines: { atlas: { enabled: true, projects: ["search"] } } }, null, 2));
console.log(`seeded ${dir}`);
