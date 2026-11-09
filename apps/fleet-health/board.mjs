// fleet-health board: one machine (`count = 1`, hosts the app's fleet KV). Keeps the newest
// report per node in fleet KV (`node/<name>`), answers `health.get` (every row) and
// `health.summary` (the Mac's status item: "4 up · 1 stale"), and signals `health.alert` to the
// Mac when a node stops reporting.
//
//   health.report ─► row (node = bus from) ─► memory + fleetKv node/<name>
//   every check_every: stale rows ─► health.alert to mac, re-sent for 5 min with one key per
//                      (node, minute it went stale) ─► the Mac's daemon delivers it once
import { App } from "./vendor/mmux-app-sdk.mjs";
import { board, staleAlerts, summary, timings, toRow } from "./lib.mjs";

const app = new App();
await app.ready();
const { checkMs, staleMs } = timings(app.config);
const kv = app.fleetKv;

/** node → newest row. KV is the durable copy (survives restarts and upgrades on this machine). */
const rows = new Map();
for (let after; ; ) {
  const page = await kv.list("node/", { after, limit: 500 });
  for (const e of page) if (e.value && typeof e.value.node === "string") rows.set(e.value.node, e.value);
  if (page.length < 500) break;
  after = page[page.length - 1].key;
}

await app.on("health.report", async (m) => {
  if (!m.from) return;
  const row = toRow(m.data, m.from, Date.now());
  rows.set(row.node, row);
  try {
    await kv.put(`node/${row.node}`, row);
  } catch (e) {
    await app.log("warn", `kv put node/${row.node}: ${e.message}`);
  }
});

await app.serve("health.get", async (m) => {
  if (m.data && m.data.refresh === true) {
    // ask every reporter for a report now (the panel's Refresh); best effort
    app.signal({ role: "reporter" }, "health.tick", {}).catch((e) => app.log("warn", `health.tick: ${e.message}`));
  }
  return board(rows.values(), Date.now(), staleMs);
});

await app.serve("health.summary", () => summary([...rows.values()], Date.now(), staleMs).text);
console.log(`board serving health.get on ${app.node}: ${rows.size} rows, stale after ${staleMs} ms`);

await app.loop(async () => {
  for (const a of staleAlerts([...rows.values()], Date.now(), staleMs)) {
    try {
      await app.signal("mac", "health.alert", a.data, { key: a.key });
    } catch (e) {
      // the Mac is away: the next check re-sends (same key)
      await app.log("warn", `health.alert ${a.node}: ${e.message}`);
    }
  }
  await app.sleep(checkMs);
});
