// A request to role:beads-fleet/server from inside a machine, as that machine's worker instance
// (bead f42): the same app socket ($MMUX_APP_SOCKET) and SDK the worker uses, so the daemon signs
// it as this node and the hub checks the [talk] rule `worker -> server topic:beads.*`.
//   MMUX_APP=beads-fleet MMUX_ROLE=worker MMUX_APP_SOCKET=<…/apps/beads-fleet.worker.sock> node ask.mjs <sdk.mjs> <topic> [json] [timeout]
// Prints the reply as one JSON line; exit 1 with the error on stderr.
const [sdk, topic, data = "{}", timeout = "15s"] = process.argv.slice(2);
const { App } = await import(sdk);
const app = new App(process.env, { backoff: [100, 1_000] });
try {
  const r = await app.request({ role: "server" }, topic, JSON.parse(data), { timeout });
  console.log(JSON.stringify(r));
} catch (e) {
  console.error(`ask ${topic}: ${e.kind ?? e.code ?? ""} ${e.message}`);
  process.exitCode = 1;
} finally {
  app.close();
}
