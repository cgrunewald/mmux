// projects desk role: one on every machine. Checks in with the hub (long poll) to learn whether
// this machine is a project machine and which project it is on, then
//   - starts agents for that project when asked (Projects panel → "Start agent"): an interactive
//     session tagged projects/project=<id> with the project_* MCP tools, yield pause (you can type);
//   - adopts the agents you start by hand here (claude / codex): gives them the same tools
//     (reachable with `mmux tool` from inside their pane) and the project tag;
//   - when the machine moves to another project: stops the agents it started for the old one and
//     re-tags the adopted ones; when it is disabled: stops / lets go of all of them.
// Every tool call is checked twice: here (the session's project is the machine's) and on the hub
// (this machine is enabled and on that project).
import { readFileSync, statSync } from "node:fs";
import { homedir } from "node:os";
import { App, parseDuration } from "./vendor/mmux-app-sdk.mjs";
import { adoptable, deskTools, expandHome, hookStatus, sessionReport, startContext, startPrompt } from "./lib.mjs";

const app = new App();
await app.ready();
const hub = { role: "hub" };
const wait = parseDuration(app.config.poll ?? "20s");
console.log(`projects desk on ${app.node}`);

let enabled = false;
let cur = null; // {id, title, repo, brief}
let version = "";
const mine = new Map(); // session id → {project, harness, started, handle}
const refused = new Set(); // sessions we could not adopt (tried once)
const results = [];
let hubDown = null;

const ask = (topic, data) => app.request(hub, topic, data, { timeout: "20s" });
// a tool call can arrive before agents.start returned (the agent is quick): read its record then
const info = async (id) => mine.get(id) ?? app.agents.sessions.get(id).then((r) => ({ project: r.tags?.[`${app.app}/project`], harness: r.harness }), () => undefined);
const tools = deskTools({ current: () => (enabled ? cur : null), session: info, ask });

const isDir = (p) => {
  try {
    return statSync(p).isDirectory();
  } catch {
    return false;
  }
};

/**
 * What a new agent here is told at start (mmuxd hands it to the SessionStart hooks of
 * `mmux agents hooks install claude|codex`): the project and how to reach its tools, or nothing.
 * Set again every round: mmuxd forgets it within 2 min unless refreshed (a stopped desk's text
 * never lingers).
 */
let contextSent = null;
let contextAt = 0;
async function setContext() {
  const text = enabled && cur ? startContext(app.node, cur) : "";
  if (text === contextSent && Date.now() - contextAt < 30_000) return;
  try {
    await app.call("agents.context.set", { text });
    contextSent = text;
    contextAt = Date.now();
  } catch (e) {
    if (contextSent !== "!") console.log(`start context: ${e.message}`);
    contextSent = "!";
  }
}

/** One scan at a time; a scan asked for while one runs runs once more after it. */
let scanning = null;
let rescan = false;
function scanNow() {
  if (scanning) {
    rescan = true;
    return scanning;
  }
  scanning = scan().finally(() => {
    scanning = null;
    if (rescan) {
      rescan = false;
      scanNow().catch(() => {});
    }
  });
  return scanning;
}

// a new agent session here is adopted at once (its SessionStart context points it at `mmux tool`),
// not at the next check-in
void (async () => {
  for (;;) {
    try {
      for await (const _ of app.agents.sessions.watch({})) if (enabled && cur) scanNow().catch(() => {});
    } catch (e) {
      console.log(`session watch: ${e.message}`);
    }
    await app.sleep("2s");
  }
})();

/** Sessions on this node: forget ended ones, adopt hand-started ones, re-take our own after a restart. */
async function scan() {
  const recs = await app.agents.sessions.list({});
  const live = new Set();
  for (const r of recs) {
    if (r.exited) {
      mine.delete(r.id);
      continue;
    }
    live.add(r.id);
    const ours = r.controller?.app === app.app && r.controller?.role === app.role;
    if (mine.has(r.id)) {
      mine.get(r.id).harness = r.harness;
      continue;
    }
    if (!enabled || !cur || refused.has(r.id)) continue;
    if (!(adoptable(r) || ours)) continue;
    const tagged = r.tags?.[`${app.app}/project`];
    const started = r.started_by?.kind === "app";
    try {
      const s = await app.agents.attach(r.id, { yield: "pause", tools });
      if (ours && started && tagged !== cur.id) {
        // ours from before a restart, started for a project this machine has left
        await s.stop();
        console.log(`stopped agent session ${r.id}: it was started for ${tagged}, the machine is on ${cur.id}`);
        continue;
      }
      if (tagged !== cur.id) await s.tag({ set: { project: cur.id } });
      mine.set(r.id, { project: cur.id, harness: r.harness, started, handle: s });
      console.log(`${ours ? "re-took" : "adopted"} agent session ${r.id} (${r.harness}) for ${cur.id}`);
    } catch (e) {
      refused.add(r.id); // not again (another app has it, it ended…)
      console.log(`could not adopt agent session ${r.id}: ${e.message}`);
    }
  }
  for (const id of [...refused]) if (!live.has(id)) refused.delete(id);
  for (const id of [...mine.keys()]) if (!live.has(id)) mine.delete(id);
  return recs.filter((r) => mine.has(r.id) && !r.exited).map((r) => sessionReport(r, app.app));
}

/** The machine's assignment changed: stop / re-tag / let go of what belongs to the old one. */
async function moved(next) {
  for (const [id, m] of [...mine]) {
    if (next && m.project === next.id) continue;
    try {
      if (m.started) {
        await m.handle.stop();
        mine.delete(id);
        console.log(`stopped agent session ${id}: ${next ? `the machine moved to ${next.id}` : "no project here now"}`);
      } else if (next) {
        await m.handle.tag({ set: { project: next.id } });
        m.project = next.id;
        console.log(`agent session ${id} now works on ${next.id}`);
      } else {
        await m.handle.detach();
        mine.delete(id);
        console.log(`let go of agent session ${id}: no project here now`);
      }
    } catch (e) {
      console.log(`agent session ${id}: ${e.message}`);
      mine.delete(id);
    }
  }
}

async function start(a) {
  if (!enabled || !cur || a.project !== cur.id) return { id: a.id, error: `this machine is not on project ${a.project} now` };
  const repo = expandHome(cur.repo);
  const harness = a.harness || app.config.harness || "claude";
  try {
    const s = await app.agents.start({
      harness, prompt: startPrompt(cur, a.prompt), cwd: repo && isDir(repo) ? repo : undefined,
      tags: { project: cur.id }, tools, yield: "pause",
    });
    mine.set(s.id, { project: cur.id, harness, started: true, handle: s });
    console.log(`started agent session ${s.id} (${harness}) for ${cur.id}`);
    return { id: a.id, session: s.id, pane: s.pane };
  } catch (e) {
    console.log(`start for ${cur.id} failed: ${e.message}`);
    return { id: a.id, error: e.message };
  }
}

app.loop(async () => {
  await setContext();
  const sessions = await scanNow().catch((e) => {
    console.log(`sessions: ${e.message}`);
    return undefined;
  });
  const out = results.splice(0);
  let r;
  try {
    const hooks = hookStatus(process.env, (p) => readFileSync(p, "utf8"), homedir());
    r = await app.request(hub, "projects.desk.sync", { wait_ms: wait, version, sessions, results: out, hooks }, { timeout: wait + 15_000 });
  } catch (e) {
    results.unshift(...out); // report them next time
    // the hub not placed / not serving yet (install, restart): wait quietly, say it once
    if (e.kind === "not_found" || e.kind === "timeout" || e.kind === "relay_down") {
      if (hubDown !== e.message) console.log(`hub not reachable yet: ${e.message}`);
      hubDown = e.message;
      return app.sleep("2s");
    }
    throw e;
  }
  if (hubDown) console.log("hub reachable");
  hubDown = null;
  if (r.version !== version) {
    const next = r.enabled && r.project ? r.project : null;
    if ((cur?.id ?? null) !== (next?.id ?? null) || enabled !== r.enabled) {
      console.log(next ? `on project ${next.id}` : r.enabled ? "enabled, no project" : "not a project machine");
      await moved(next);
    }
    enabled = r.enabled;
    cur = next;
    version = r.version;
    await setContext();
    if (enabled && cur) scanNow().catch(() => {}); // sessions already running here join the project
  }
  for (const a of r.actions ?? []) results.push(await start(a));
  if (results.length) return; // report at once
});
