// The worker from harness/apps/design.html ("The worker's code is the same in both"), verbatim.
// `npm run typecheck` compiles it under `tsc --strict` against the package (self-reference to
// "@mmux/app-sdk" → dist/index.d.ts); test/app.test.mjs also runs it against a fake app socket.
import { App } from "@mmux/app-sdk";
const app = new App();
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
