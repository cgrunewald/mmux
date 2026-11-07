// beads-fleet worker role. From `const server` to the end, this is the design's worker code as
// written (harness/apps/design.html, "The worker's code is the same in both"; test/design-diff.sh
// checks it). `adapt` maps its literal `["claude", bead.prompt]` onto `config.agent_cmd` and
// posts the pane badge; see lib.mjs.
import { App } from "./vendor/mmux-app-sdk.mjs";
import { adapt } from "./lib.mjs";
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

  const lease = app.keepAlive(server, "beads.renew", { id: bead.id }, "60s");
  const pane = await app.panes.spawn(["claude", bead.prompt], { cwd: bead.repo });
  const out = await app.agents.waitDone(pane);
  lease.stop();
  await app.request(server, "beads.done",
    { id: bead.id, summary: out.summary }, { durable: true });
});
