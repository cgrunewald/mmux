// projects desk role: one on every machine. Checks in with the hub (long poll) to learn whether
// this machine is a project machine and which projects it is on, then
//   - keeps a working dir per project: with `worktrees` (per machine [config]) its own git worktree
//     `<worktree_root>/<id>` of the project's repo (made once, never removed); without, the repo;
//   - starts agents for a project when asked (Projects panel → "Start agent"): an interactive
//     session in the project's dir, tagged projects/project=<id>, with the project_* MCP tools,
//     yield pause (you can type);
//   - adopts the agents you start by hand here (claude / codex), matched to a project by their
//     cwd (inside a project's dir → that project; a machine with one project → that one; else
//     none): gives them the same tools (reachable with `mmux tool` from inside their pane) and the
//     project tag;
//   - keeps the start context new agents get (agents.context.set): one machine-wide text, and with
//     several projects one per project dir;
//   - when a project leaves the machine: stops the agents it started for it and re-matches the
//     adopted ones; when the machine is disabled: stops / lets go of all of them.
// It reports its capacity (`slots`, `worktrees`, `worktree_root`) at every check-in: the hub never
// gives it more projects than that. Every tool call is checked twice: here (the session's project
// is one of the machine's) and on the hub (this machine is enabled and on that project).
import { execFile } from "node:child_process";
import { mkdirSync, readFileSync, realpathSync, statSync } from "node:fs";
import { homedir } from "node:os";
import { App, parseDuration } from "./vendor/mmux-app-sdk.mjs";
import { adoptable, contextEntries, deskCapacity, deskTools, hookStatus, projectForCwd, sessionReport, startPrompt, workDir } from "./lib.mjs";

const app = new App();
await app.ready();
const hub = { role: "hub" };
const wait = parseDuration(app.config.poll ?? "20s");
const cap = deskCapacity(app.config);
console.log(`projects desk on ${app.node}: ${cap.worktrees ? `${cap.slots} slot${cap.slots === 1 ? "" : "s"}, worktrees in ${cap.root}` : "1 slot (no worktrees)"}`);

let enabled = false;
let projects = []; // [{id, title, repo, brief}] in the hub's order
const dirs = new Map(); // project id → {id, dir, error?}
let version = "";
const mine = new Map(); // session id → {project, harness, started, handle}
const refused = new Set(); // sessions we could not adopt (tried once)
const results = [];
let hubDown = null;

const ask = (topic, data) => app.request(hub, topic, data, { timeout: "20s" });
// a tool call can arrive before agents.start returned (the agent is quick): read its record then
const info = async (id) => mine.get(id) ?? app.agents.sessions.get(id).then((r) => ({ project: r.tags?.[`${app.app}/project`], harness: r.harness }), () => undefined);
const tools = deskTools({ current: () => (enabled ? projects : []), session: info, ask });

const isDir = (p) => {
  try {
    return statSync(p).isDirectory();
  } catch {
    return false;
  }
};
const real = (p) => {
  try {
    return realpathSync(p);
  } catch {
    return p;
  }
};
const io = {
  git: (args) => new Promise((resolve, reject) => execFile("git", args, { timeout: 30_000, maxBuffer: 1 << 20 }, (e, out, err) => (e ? reject(new Error(String(err || e.message).trim())) : resolve(String(out))))),
  isDir,
  exists: (p) => {
    try {
      statSync(p);
      return true;
    } catch {
      return false;
    }
  },
  mkdir: (p) => mkdirSync(p, { recursive: true, mode: 0o700 }),
  real,
};
/** The project a session belongs to by its cwd (null: none, not adopted). */
const projectOf = (r) => projectForCwd(r.cwd, projects, dirs, real);

/**
 * Each project's working dir (worktrees made as needed), one project at a time (git locks the
 * repo). Again for the ones that failed every 30 s (a repo cloned later, a fixed path).
 */
let dirsAt = 0;
async function refreshDirs(force) {
  const want = new Set(projects.map((p) => p.id));
  for (const id of [...dirs.keys()]) if (!want.has(id)) dirs.delete(id);
  const retry = Date.now() - dirsAt > 30_000;
  let changed = false;
  for (const p of projects) {
    const had = dirs.get(p.id);
    if (had && !force && !(had.error && retry) && had.repo === p.repo) continue;
    const d = { ...(await workDir(p, cap, io)), repo: p.repo };
    if (JSON.stringify(d) !== JSON.stringify(had)) {
      changed = true;
      console.log(d.dir ? `${p.id}: working dir ${d.dir}` : `${p.id}: no working dir${d.error ? `: ${d.error}` : ""}`);
    }
    dirs.set(p.id, d);
  }
  if (retry) dirsAt = Date.now();
  return changed;
}

/**
 * What a new agent here is told at start (mmuxd hands it to the SessionStart hooks of
 * `mmux agents hooks install claude|codex`): per dir with several projects, else machine-wide.
 * Set again every 30 s: mmuxd forgets an entry within 2 min unless refreshed (a stopped desk's text
 * never lingers). A key no longer wanted is cleared ("").
 */
const sent = new Map(); // cwd ("" = machine-wide) → text
let contextAt = 0;
let contextErr = false;
async function setContext() {
  const want = new Map((enabled ? contextEntries(app.node, projects, dirs) : []).map((e) => [e.cwd ?? "", e.text]));
  const stale = Date.now() - contextAt > 30_000;
  const todo = [...want].filter(([k, t]) => stale || sent.get(k) !== t);
  for (const k of sent.keys()) if (!want.has(k)) todo.push([k, ""]);
  if (!todo.length) return;
  try {
    for (const [cwd, text] of todo) {
      await app.call("agents.context.set", cwd ? { text, cwd } : { text });
      if (text) sent.set(cwd, text);
      else sent.delete(cwd);
    }
    if (stale) contextAt = Date.now();
    contextErr = false;
  } catch (e) {
    if (!contextErr) console.log(`start context: ${e.message}`);
    contextErr = true;
    sent.clear(); // all again next round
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
      for await (const _ of app.agents.sessions.watch({})) if (enabled && projects.length) scanNow().then(report, () => {});
    } catch (e) {
      console.log(`session watch: ${e.message}`);
    }
    await app.sleep("2s");
  }
})();

/** What the hub last heard of this machine's sessions; a change goes to it at once (a blocked agent
 *  is a card on the page within a second, not after the check-in's long wait). */
let reported = "";
async function report(sessions) {
  if (!sessions) return;
  const s = JSON.stringify(sessions);
  if (s === reported) return;
  try {
    await app.request(hub, "projects.desk.sessions", { sessions }, { timeout: 10_000 });
    reported = s;
  } catch {
    // the check-in carries them
  }
}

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
    if (!enabled || !projects.length || refused.has(r.id)) continue;
    if (!(adoptable(r) || ours)) continue;
    const tagged = r.tags?.[`${app.app}/project`];
    const started = r.started_by?.kind === "app";
    // ours from before a restart keeps its project if the machine still has it; a hand-started one
    // goes by its cwd (none: not adopted, looked at again at the next scan: its cwd may change)
    const p = ours && started ? projects.find((x) => x.id === tagged) : projectOf(r);
    if (!p && !ours) continue;
    try {
      const s = await app.agents.attach(r.id, { yield: "pause", tools });
      if (!p) {
        // ours from before a restart, for a project this machine has left
        if (started) await s.stop();
        else await s.detach();
        console.log(`${started ? "stopped" : "let go of"} agent session ${r.id}: it was for ${tagged}, the machine is not on it now`);
        continue;
      }
      mine.set(r.id, { project: p.id, harness: r.harness, started, handle: s }); // before the tag: a quick tool call finds it
      if (tagged !== p.id) await s.tag({ set: { project: p.id } });
      console.log(`${ours ? "re-took" : "adopted"} agent session ${r.id} (${r.harness}) for ${p.id}`);
    } catch (e) {
      refused.add(r.id); // not again (another app has it, it ended…)
      console.log(`could not adopt agent session ${r.id}: ${e.message}`);
    }
  }
  for (const id of [...refused]) if (!live.has(id)) refused.delete(id);
  for (const id of [...mine.keys()]) if (!live.has(id)) mine.delete(id);
  return recs.filter((r) => mine.has(r.id) && !r.exited).map((r) => sessionReport(r, app.app));
}

/**
 * The machine's projects changed: what belongs to a project it left is stopped (started here) or
 * matched again by its cwd (started by hand: re-tagged, or let go when it matches none).
 */
async function moved() {
  const recs = new Map((await app.agents.sessions.list({}).catch(() => [])).map((r) => [r.id, r]));
  for (const [id, m] of [...mine]) {
    if (enabled && projects.some((p) => p.id === m.project)) continue;
    try {
      const next = enabled && !m.started ? projectOf(recs.get(id) ?? {}) : null;
      if (m.started) {
        await m.handle.stop();
        mine.delete(id);
        console.log(`stopped agent session ${id}: the machine left ${m.project}`);
      } else if (next) {
        await m.handle.tag({ set: { project: next.id } });
        m.project = next.id;
        console.log(`agent session ${id} now works on ${next.id}`);
      } else {
        await m.handle.detach();
        mine.delete(id);
        console.log(`let go of agent session ${id}: ${enabled ? "its dir is no project's here now" : "no project here now"}`);
      }
    } catch (e) {
      console.log(`agent session ${id}: ${e.message}`);
      mine.delete(id);
    }
  }
}

async function start(a) {
  const p = enabled ? projects.find((x) => x.id === a.project) : null;
  if (!p) return { id: a.id, error: `this machine is not on project ${a.project} now` };
  const d = dirs.get(p.id);
  // a project with worktrees but none made here (an error) never runs in someone else's checkout
  if (!d?.dir && d?.error) return { id: a.id, error: `no working dir for ${p.id} on ${app.node}: ${d.error}` };
  const harness = a.harness || app.config.harness || "claude";
  try {
    const s = await app.agents.start({
      harness, prompt: startPrompt(p, a.prompt), cwd: d?.dir && isDir(d.dir) ? d.dir : undefined,
      tags: { project: p.id }, tools, yield: "pause",
    });
    mine.set(s.id, { project: p.id, harness, started: true, handle: s });
    console.log(`started agent session ${s.id} (${harness}) for ${p.id}${d?.dir ? ` in ${d.dir}` : ""}`);
    return { id: a.id, session: s.id, pane: s.pane };
  } catch (e) {
    console.log(`start for ${p.id} failed: ${e.message}`);
    return { id: a.id, error: e.message };
  }
}

/** Answer what an agent of this machine waits for (`projects.agent.answer`): today Claude Code's
 *  "trust this folder?" (`trust`), which a person decides on the page. */
async function answer(a) {
  try {
    const s = app.agents.session(a.session);
    if (a.allow) await s.approve(a.answer);
    else await s.deny(a.answer);
    console.log(`${a.allow ? "approved" : "denied"} ${a.answer} for agent session ${a.session}`);
    return { id: a.id, session: a.session };
  } catch (e) {
    console.log(`answer ${a.answer} for ${a.session} failed: ${e.message}`);
    return { id: a.id, error: e.message };
  }
}

const dirsReport = () => projects.map((p) => ({ id: p.id, dir: dirs.get(p.id)?.dir ?? null, error: dirs.get(p.id)?.error ?? null }));

app.loop(async () => {
  if (enabled && (await refreshDirs(false))) scanNow().catch(() => {});
  await setContext();
  const sessions = await scanNow().catch((e) => {
    console.log(`sessions: ${e.message}`);
    return undefined;
  });
  const out = results.splice(0);
  let r;
  try {
    const hooks = hookStatus(process.env, (p) => readFileSync(p, "utf8"), homedir());
    const capacity = { slots: cap.slots, worktrees: cap.worktrees, root: cap.root };
    r = await app.request(hub, "projects.desk.sync", { wait_ms: wait, version, sessions, results: out, hooks, capacity, dirs: dirsReport() }, { timeout: wait + 15_000 });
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
  if (sessions) reported = JSON.stringify(sessions);
  if (hubDown) console.log("hub reachable");
  hubDown = null;
  if (r.version !== version) {
    const next = r.enabled && Array.isArray(r.projects) ? r.projects : [];
    const ids = (l) => l.map((p) => p.id).join(",");
    const changed = ids(next) !== ids(projects) || enabled !== r.enabled;
    enabled = r.enabled;
    projects = next;
    version = r.version;
    if (changed) console.log(next.length ? `on ${next.length === 1 ? "project" : "projects"} ${ids(next)}` : r.enabled ? "enabled, no project" : "not a project machine");
    if (enabled) await refreshDirs(false);
    if (changed) await moved();
    await setContext();
    if (enabled && projects.length) scanNow().catch(() => {}); // sessions already running here join their project
  }
  for (const a of r.actions ?? []) results.push(await (a.kind === "answer" ? answer(a) : start(a)));
  if (results.length) return; // report at once (the new dirs go with the next check-in, at once too)
});
