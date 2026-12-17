// projects hub role: keeps the projects (one markdown file each) and which machine is on which
// projects (as many as its slots). Exactly one machine (prefers the label projects-hub). The files live in
// `[config] dir` (default `$MMUX_APP_STATE/projects`): open them in any editor; a file changed
// on disk is read again within `rescan`.
import { readFile, writeFile } from "node:fs/promises";
import { join } from "node:path";
import { App, parseDuration } from "./vendor/mmux-app-sdk.mjs";
import { expandHome, machinesFrom, makeHub, Store } from "./lib.mjs";

const app = new App();
await app.ready();
const dir = expandHome(app.config.dir) || join(process.env.MMUX_APP_STATE ?? ".", "projects");
const store = new Store(dir);
console.log(`projects hub on ${app.node}: ${await store.load()} projects in ${dir}`);

// which machines are enabled, on which projects, with what capacity: <dir>/.machines.json (a file
// from before slots, `project: id`, is read as a one-project list)
const statePath = join(dir, ".machines.json");
let state = { machines: {} };
try {
  state = { machines: machinesFrom(JSON.parse(await readFile(statePath, "utf8"))) };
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
