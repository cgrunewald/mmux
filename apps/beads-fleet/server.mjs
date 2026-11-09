// beads-fleet server role: a thin wrapper over the app queue `work` (hosted by this role's
// daemon: leases, expiry and the data live there, not here). Optionally imports `bd ready --json`.
//
//   beads.claim → queue.claim (lease held by the asking node) + the bead body, or null
//   beads.renew / beads.heartbeat → queue.heartbeat      beads.done → queue.ack {node, summary}
//   beads.release → queue.nack (ready again)      beads.note → a progress note on a claimed bead
//   beads.add → queue.put      beads.list → every item + its agent sessions + stats
//   beads.summary → status text (counts + each claimed bead's live agent)
// Agent sessions per bead come from every worker node by tag (`app.machines({role: "worker"})`,
// `agents.sessions.list {tags: {bead: "*"}}`; CONTRACTS §17.2, §18).
import { App } from "./vendor/mmux-app-sdk.mjs";
import { importBd, makeServer } from "./lib.mjs";

const app = new App();
await app.ready();
const queue = app.queue("work");

// tell the board (signals to the Mac; nobody listening or the Mac away is fine)
let pending = null;
const changed = () => {
  if (pending) return;
  pending = setTimeout(() => {
    pending = null;
    app.signal("mac", "beads.changed", {}).catch(() => {});
  }, 200);
  pending.unref?.();
};

// the bead sessions on every worker node (an unreachable node is skipped, never waited on long)
const sessions = async () => {
  const per = await app.machines({ role: "worker" }, { timeout: "3s" }).agents.sessions.list({ tags: { bead: "*" } });
  return per.filter((r) => r.ok).flatMap((r) => r.value ?? []);
};

const handlers = makeServer({ queue, lease: app.config.lease ?? "5m", changed, sessions });
// one pattern per topic: each must be within the role's `serve` list
for (const [topic, h] of Object.entries(handlers)) await app.serve(topic, h);
console.log(`serving beads.* on ${app.node} (queue work, lease ${app.config.lease ?? "5m"})`);

if (app.config.import_bd === true) {
  const r = await importBd(queue);
  console.log(r.error ? `import_bd: ${r.n} beads; ${r.error}` : `import_bd: ${r.n} beads`);
  if (r.n) changed();
}

await app.run();
