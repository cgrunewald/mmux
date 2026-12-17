// projects hub role: keeps the projects (one markdown file each) and which machine is on which
// project. Exactly one machine (prefers the label projects-hub). The files live in
// `[config] dir` (default `$MMUX_APP_STATE/projects`): open them in any editor; a file changed
// on disk is read again within `rescan`.
import { readFile, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { App, parseDuration } from "./vendor/mmux-app-sdk.mjs";
import { expandHome, makeHub, Store } from "./lib.mjs";

const app = new App();
await app.ready();
const dir = expandHome(app.config.dir) || join(process.env.MMUX_APP_STATE ?? ".", "projects");
const store = new Store(dir);
console.log(`projects hub on ${app.node}: ${await store.load()} projects in ${dir}`);

// which machines are enabled and on which project: <dir>/.machines.json
const statePath = join(dir, ".machines.json");
let state = { machines: {} };
try {
  const saved = JSON.parse(await readFile(statePath, "utf8"));
  for (const [n, m] of Object.entries(saved.machines ?? {})) state.machines[n] = { enabled: m.enabled === true, project: m.project ?? null, seen: 0, sessions: [] };
} catch {
  // first run
}

let pending = null;
const changed = () => {
  if (pending) return;
  pending = setTimeout(() => {
    pending = null;
    app.signal("mac", "projects.changed", {}).catch(() => {});
  }, 150);
  pending.unref?.();
};

const hub = makeHub({
  store,
  state,
  saveState: (s) => writeFile(statePath, JSON.stringify(s, null, 2), { mode: 0o600 }),
  changed,
  stale: parseDuration(app.config.stale ?? "30s"),
});
for (const [topic, h] of Object.entries(hub.handlers)) await app.serve(topic, h);
await app.serve("projects.ping", () => "ok");

// files edited by hand: picked up within `rescan` (new, changed and removed files)
app.loop(async () => {
  await app.sleep(app.config.rescan ?? "3s");
  if (await store.rescan()) changed();
});
