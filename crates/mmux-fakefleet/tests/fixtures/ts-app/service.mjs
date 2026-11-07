// f38: a node service on @mmux/app-sdk (vendored). server: serve ts.* (echo,
// kv round trip, queue put + claim + ack + stats); worker: one request to
// role:server, prints "reply <json>". Both run until SIGTERM (exit 0).
import { App } from "./vendor/index.js";

const app = new App();
const mode = process.env.TS_MODE;
await app.ready();
console.log(`hello ${app.app}/${app.role} on ${app.node} mode ${mode}`);

if (mode === "server") {
  await app.serve("ts.*", async (m) => {
    console.log(`request ${m.topic}`);
    if (m.topic === "ts.kv") {
      const rev = await app.kv.put("k", m.data);
      const got = await app.kv.get("k");
      return { rev, value: got?.value ?? null };
    }
    if (m.topic === "ts.queue") {
      const q = app.queue("tsq");
      const id = await q.put(m.data, { key: "one" });
      const again = await q.put(m.data, { key: "one" });
      const leases = await q.claim({ max: 1, lease: "30s" });
      for (const l of leases) await q.ack(l.lease, { ok: true });
      return { id, again, claimed: leases.map((l) => l.id), stats: await q.stats() };
    }
    return { node: app.node, role: app.role, data: m.data };
  });
  console.log("serving ts.*");
} else {
  // the server may not run yet (not_found): retry that too, for up to 30 s
  const end = Date.now() + 30_000;
  for (;;) {
    try {
      const r = await app.request({ role: "server" }, "ts.echo", { from: app.node }, { timeout: "10s" });
      console.log(`reply ${JSON.stringify(r)}`);
      break;
    } catch (e) {
      if (Date.now() > end) {
        console.log(`error ${e.message}`);
        break;
      }
      console.log(`retry ${e.message}`);
      await app.sleep(200);
    }
  }
}
await app.run();
