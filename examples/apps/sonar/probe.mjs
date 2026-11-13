import { App } from "./vendor/mmux-app-sdk.mjs";
const app = new App();
await app.ready();
let busy = false,
  lost = 0;
async function ping() {
  if (busy) return;
  busy = true;
  const t = performance.now();
  try {
    const { node } = await app.request({ role: "station" }, "echo.ping", {}, { timeout: "4s" });
    const ms = Math.round((performance.now() - t) * 10) / 10;
    await app.signal({ role: "station" }, "echo.sample", { ms, lost, station: node });
    lost = 0;
  } catch {
    lost++;
  } finally {
    busy = false;
  }
}
await app.on("echo.sweep", ping);
await app.loop(async () => {
  await ping();
  await app.sleep(10000);
});
