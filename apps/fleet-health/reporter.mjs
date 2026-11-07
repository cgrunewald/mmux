// fleet-health reporter: runs on every machine (`place = { every = true }`). Every `report_every`
// it reads load, memory and free disk and signals `health.report` to the board role, with one
// idempotency key per (node, interval): a re-send of the same interval's report is dropped by the
// board's daemon. A `health.tick` (the board asks, e.g. the panel's Refresh) reports at once.
import { statfs } from "node:fs/promises";
import os from "node:os";
import { App } from "./vendor/mmux-app-sdk.mjs";
import { reportKey, timings } from "./lib.mjs";

const app = new App();
await app.ready();
const { reportMs } = timings(app.config);
const diskPath = typeof app.config.disk_path === "string" && app.config.disk_path ? app.config.disk_path : "/";

/** This machine, now. */
async function sample() {
  let disk_total = null;
  let disk_free = null;
  try {
    const s = await statfs(diskPath);
    disk_total = s.blocks * s.bsize;
    disk_free = s.bavail * s.bsize;
  } catch (e) {
    await app.log("warn", `statfs ${diskPath}: ${e.message}`);
  }
  return {
    t: Date.now(),
    load: os.loadavg(),
    cpus: os.cpus().length,
    mem_total: os.totalmem(),
    mem_free: os.freemem(),
    disk_total,
    disk_free,
    platform: process.platform,
    uptime_s: Math.round(os.uptime()),
  };
}

async function report(key) {
  try {
    await app.signal({ role: "board" }, "health.report", await sample(), { key });
  } catch (e) {
    // no board yet (not_found / no_instance), or the link is down: the next interval tries again
    await app.log("warn", `health.report: ${e.message}`);
  }
}

// a tick reports now; its own key (per tick), so a tick delivered twice reports once
await app.on("health.tick", (m) => report(`t:${m.id}`.slice(0, 64)));
console.log(`reporter on ${app.node}: every ${reportMs} ms`);

await app.loop(async () => {
  await report(reportKey(app.node, Date.now(), reportMs));
  await app.sleep(reportMs);
});
