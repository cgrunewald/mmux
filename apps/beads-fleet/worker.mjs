// beads-fleet worker role. From `const server` to the end, this is the worker loop of
// docs/apps.md §1 as written (test/design-diff.sh checks it): each bead runs in an interactive,
// steerable agent session tagged with the bead, and the agent finishes it by calling the
// injected MCP tool `mmux__beads-fleet__bead_done`. `beadJob` (lib.mjs) holds the tools, the
// lease check, nudges and the timeout; `adapt` maps the bead's own harness, a scripted
// `config.agent_cmd`, the pane badge and the `[config]` timers.
import { App } from "./vendor/mmux-app-sdk.mjs";
import { adapt, beadJob } from "./lib.mjs";
const app = new App();
adapt(app);
await app.ready();
console.log(`worker ready on ${app.node}`);
const server = { role: "server" };

app.loop(async () => {
  const bead = await app.request(server, "beads.claim",
    { worker: app.node, max: app.config.max_agents },
    { timeout: "30s", key: app.newKey() });   // idempotent
  if (!bead) return app.sleep("10s");

  const job = beadJob(app, server, bead);   // bead_done / bead_note tools, the lease check
  const lease = app.keepAlive(server, "beads.renew", { id: bead.id, lease: bead.lease }, "60s", job.lost);
  const out = await app.agents.start({
    harness: app.config.harness ?? "claude", prompt: job.prompt, cwd: bead.repo,
    tags: { bead: bead.id }, tools: job.tools, yield: "pause",   // interactive: a human can step in
  }).then(job.run, job.failed);   // until the agent calls bead_done, exits or gives up
  lease.stop();
  if (!out.done && !out.lost)
    await app.request(server, "beads.release", { id: bead.id, lease: bead.lease }, { durable: true });
});
