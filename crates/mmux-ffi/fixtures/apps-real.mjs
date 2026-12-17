// f43: writes fixtures/apps-real.json — the real beads-fleet and fleet-health bundles (apps/*/web) on the
// three-hosts fixture, with panel replies built by the apps' own code (apps/*/lib.mjs: board(), toRow(),
// beadRow(), sessionRows(), summaryText()), so the Apps view and both web panels render real shapes and
// copy in the VM (scripts/ui-test.sh apps-real-*). Re-run after changing either app's reply shape:
//   node crates/mmux-ffi/fixtures/apps-real.mjs
import { writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import * as fh from "../../../apps/fleet-health/lib.mjs";
import * as bf from "../../../apps/beads-fleet/lib.mjs";
import { sampleHub } from "../../../apps/projects/test/sample.mjs";

const here = dirname(fileURLToPath(import.meta.url));
// the fixture's wall clock (crates/mmux-ffi/src/apps.rs fixture_wall_ms = newest since_ms + 2 h)
const T = 1767225600000;
const NOW = T + 2 * 3_600_000;
const GB = 1e9;

// fleet-health: four reporters (one gone quiet), the board on atlas
const staleMs = fh.ms("60s");
const report = (node, ago, d) => fh.toRow({ t: NOW - ago, ...d }, node, NOW - ago);
const rows = [
  report("atlas", 4_000, { load: [0.42, 0.51, 0.48], cpus: 16, mem_total: 64 * GB, mem_free: 41 * GB, disk_total: 2000 * GB, disk_free: 1210 * GB, platform: "linux x64", uptime_s: 19 * 86400 }),
  report("forge", 9_000, { load: [7.8, 6.9, 5.2], cpus: 8, mem_total: 32 * GB, mem_free: 3.1 * GB, disk_total: 1000 * GB, disk_free: 38 * GB, platform: "linux x64", uptime_s: 3 * 3600 }),
  report("mbp", 2_000, { load: [2.1, 2.4, 2.2], cpus: 12, mem_total: 36 * GB, mem_free: 9.4 * GB, disk_total: 994 * GB, disk_free: 402 * GB, platform: "darwin arm64", uptime_s: 6 * 86400 }),
  report("prod-box", 7 * 60_000, { load: [0.1, 0.1, 0.1], cpus: 4, mem_total: 16 * GB, mem_free: 11 * GB, disk_total: 500 * GB, disk_free: 260 * GB, platform: "linux x64", uptime_s: 41 * 86400 }),
];
const health = fh.board(rows, NOW, staleMs);

// beads-fleet: a queue with every state, two live agent sessions (one a human took over), one ended
const items = [
  { id: "mr-4kq", state: "leased", worker: "forge", attempt: 1, data: { title: "Fix flaky relay test", prompt: "Fix the flaky relay reconnect test" } },
  { id: "mr-4kr", state: "leased", worker: "mbp", attempt: 2, data: { title: "Queue leases survive a daemon restart" } },
  { id: "mr-7aa", state: "ready", data: { title: "Docs: apps.md walkthrough" } },
  { id: "mr-7ab", state: "ready", data: { title: "Hub TLS pinning" } },
  { id: "mr-7ac", state: "ready", data: { title: "KV watch over the hub" } },
  { id: "mr-3zz", state: "done", data: { title: "Placement solver" }, result: { node: "forge", summary: "solver + 14 tests; prefers label:always-on" } },
  { id: "mr-3zy", state: "done", data: { title: "Consent sheet: wrap grant text" }, result: { node: "mbp", summary: "wraps instead of truncating" } },
];
const sessions = bf.sessionRows([
  { id: "as-01JFXA0000000000000000AB01", node: "forge", harness: "claude", state: "working", mode: "auto", created_ms: NOW - 600_000, tags: { [bf.BEAD_TAG]: "mr-4kq" } },
  { id: "as-01JFXA0000000000000000AB02", node: "mbp", harness: "codex", state: "blocked", mode: "human", created_ms: NOW - 300_000, tags: { [bf.BEAD_TAG]: "mr-4kr" } },
  { id: "as-01JFXA0000000000000000AB00", node: "forge", harness: "claude", state: "done", mode: "auto", exited: { code: 0 }, created_ms: NOW - 3_600_000, tags: { [bf.BEAD_TAG]: "mr-3zz" } },
]);
const beads = items.map((i) => {
  const r = bf.beadRow(i);
  r.sessions = sessions.filter((s) => s.bead === r.id);
  if (r.id === "mr-4kq") r.notes = ["reproduced: 1 in 6 runs", "root cause: resume races the ack"];
  return r;
});
const stats = { ready: 3, leased: 2, done: 2, dead: 0 };
const beadsSummary = bf.summaryText(stats, sessions);

// projects: the sample projects (apps/projects/test/sample.mjs) on this fixture's hosts, atlas (the
// focused terminal's machine) on "Payments revamp" and forge on "Search relevance"; replies from the
// hub's own handlers
const pj = await sampleHub({ nodes: ["atlas", "forge", "mbp", "prod-box"], on: ["atlas", "forge"], now: NOW });
const pjList = await pj("projects.list", {});
const pjGet = await pj("projects.get", { id: "payments" });
const pjSummary = await pj("projects.summary", {});

const fixture = {
  base: "three-hosts.json",
  apps: [
    {
      name: "beads-fleet",
      version: "0.1.0",
      tree8: "5f2c9a1e",
      installed_ms: T,
      status_text: beadsSummary,
      panels: [{ name: "board", title: "Board", entry: "web/index.html" }],
      files: "../../../apps/beads-fleet",
      ui: { status: { command: "beads.summary", role: "server", every_ms: 10000 }, notifications: ["beads.done"], badges: "beads.badge" },
      instances: [
        { role: "server", node: "atlas", state: "running", health_ms: 4, restarts: 0, since_ms: T },
        { role: "worker", node: "forge", state: "running", health_ms: 11, restarts: 1, since_ms: T + 3_600_000 },
        { role: "worker", node: "mbp", state: "running", health_ms: 2, restarts: 0, since_ms: T },
      ],
      logs: {},
      replies: { "server beads.list": { beads, stats }, "server beads.summary": beadsSummary },
    },
    {
      name: "fleet-health",
      version: "0.1.0",
      tree8: "a81d07c4",
      installed_ms: T,
      status_text: health.summary,
      panels: [{ name: "board", title: "Health", entry: "web/index.html" }],
      files: "../../../apps/fleet-health",
      ui: { status: { command: "health.summary", role: "board", every_ms: 30000 }, notifications: ["health.alert"] },
      instances: [
        { role: "board", node: "atlas", state: "running", health_ms: 3, since_ms: T },
        { role: "reporter", node: "atlas", state: "running", health_ms: 1, since_ms: T },
        { role: "reporter", node: "forge", state: "running", health_ms: 6, since_ms: T + 1_800_000 },
        { role: "reporter", node: "mbp", state: "running", health_ms: 1, since_ms: T },
        { role: "reporter", node: "prod-box", state: "stopped", old_daemon: true, reason: "old_daemon" },
      ],
      logs: {},
      replies: { "board health.get": health, "board health.summary": health.summary },
    },
    {
      name: "projects",
      version: "0.1.0",
      tree8: "9b3e61d2",
      installed_ms: T,
      status_text: typeof pjSummary === "string" ? pjSummary : pjSummary.text,
      panels: [
        { name: "overview", title: "Projects", entry: "web/overview.html" },
        { name: "project", title: "Project", entry: "web/project.html" },
      ],
      files: "../../../apps/projects",
      ui: { status: { command: "projects.summary", role: "hub", every_ms: 10000 } },
      instances: [
        { role: "hub", node: "mbp", state: "running", health_ms: 2, since_ms: T },
        ...["atlas", "forge", "mbp"].map((node) => ({ role: "desk", node, state: "running", health_ms: 3, since_ms: T })),
      ],
      logs: {},
      replies: { "hub projects.list": pjList, "hub projects.get": pjGet, "hub projects.summary": pjSummary },
    },
  ],
};
writeFileSync(join(here, "apps-real.json"), JSON.stringify(fixture, null, 2) + "\n");
console.log(`projects: ${pjList.projects.length} projects, working ${pjList.working.join(", ")}`);
console.log(`apps-real.json: beads ${beads.length} (${beadsSummary}); health ${health.rows.length} rows (${health.summary})`);
