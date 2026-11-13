import { App } from "./vendor/mmux-app-sdk.mjs";
const app = new App();
await app.ready();
const history = new Map();
let sweep = 0;
await app.serve("echo.ping", () => ({ node: app.node }));
await app.on("echo.sample", (m) => {
  const { station, ms, lost } = m.data || {};
  if (!m.from || station !== app.node || !Number.isFinite(ms) || ms < 0) return;
  const items = history.get(m.from) || [];
  items.push({ ms, at: Date.now(), lost: Number.isSafeInteger(lost) ? lost : 0 });
  history.set(m.from, items.slice(-48));
  app.signal("mac", "echo.changed", {}).catch(() => {});
});
function rows() {
  return [...history]
    .map(([name, samples]) => ({ name, samples, age: Date.now() - samples.at(-1).at }))
    .sort((a, b) => a.name.localeCompare(b.name));
}
await app.serve("echo.map", (m) => {
  if (m.data?.refresh && Date.now() - sweep > 1500) {
    sweep = Date.now();
    app.signal({ role: "probe" }, "echo.sweep", {}).catch((e) => console.warn(e.message));
  }
  return { station: app.node, rows: rows() };
});
await app.serve("echo.status", () => rows().filter((r) => r.age < 30000).length + " reporting");
await app.run();
