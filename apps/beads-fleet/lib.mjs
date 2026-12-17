// beads-fleet: the parts of server.mjs and worker.mjs that do not need a live socket, so
// test/lib.test.mjs can run them against a fake queue and a fake app.
//
//   worker ── beads.claim ──► handlers.claim ── queue.claim{worker: msg.from, lease} ──► bead + lease
//          ── agents.start{harness, prompt, tags {bead}, tools [bead_done, bead_note], yield pause}
//          ── beads.renew {id, lease} (keepAlive) ──► the leased item of msg.from with that lease ── queue.heartbeat
//   agent ── mmux__beads-fleet__bead_done ──► beadJob's handler: the lease check (this claim's own
//          session, lease still held) ── beads.done {id, lease, session} ──► queue.ack{node, session, summary}
//   agent exits / gives up / times out ── beads.release {id, lease} ──► queue.nack (ready again, attempt + 1)
//   mac / command ─ beads.add / list (+ agent sessions per bead, via tags) / summary
//
// The server keeps no state of its own: the lease of a bead is found again in queue.list
// (state "leased", worker = the requesting node, lease = the claim's), so a restarted server
// carries on. Prompts, notes and summaries are never logged.

import { execFile } from "node:child_process";
import { parseDuration, RpcError } from "./vendor/mmux-app-sdk.mjs";

/** A bus error reply (`code`, `reason` reach the caller). */
export function busError(kind, message, reason) {
  return RpcError.of(kind, message, reason);
}

/** The tag the worker puts on each bead's agent session, as stored (`<app>/bead`). */
export const BEAD_TAG = "beads-fleet/bead";

/** "5 ready · 2 claimed · 14 done" (+ " · 1 dead"), then the live agents by state ("agents 1 working, 1 taken over"). */
export function summaryText(stats, sessions = []) {
  const s = stats ?? {};
  let t = `${s.ready ?? 0} ready · ${s.leased ?? 0} claimed · ${s.done ?? 0} done`;
  if (s.dead) t += ` · ${s.dead} dead`;
  // f43: counts, not one entry per bead, so the status bar item stays short (the board lists each session)
  const n = new Map();
  for (const x of (sessions ?? []).filter((x) => !x.exited)) {
    const k = x.mode === "human" ? "taken over" : x.state === "blocked" ? "need you" : x.state === "working" ? "working" : "idle";
    n.set(k, (n.get(k) ?? 0) + 1);
  }
  const agents = ["working", "need you", "taken over", "idle"].filter((k) => n.has(k)).map((k) => `${n.get(k)} ${k === "need you" && n.get(k) === 1 ? "needs you" : k}`);
  if (agents.length) t += ` · agents ${agents.join(", ")}`;
  return t;
}

/** One board row from a queue item (`queue.list` entry). */
export function beadRow(item) {
  const d = item.data ?? {};
  const r = item.result ?? {};
  return {
    id: item.id,
    state: item.state === "leased" ? "claimed" : item.state,
    title: d.title ?? d.prompt ?? "",
    prompt: d.prompt ?? "",
    node: item.state === "leased" ? workerNode(item.worker) : r.node ?? null,
    attempt: item.attempt ?? 1,
    summary: r.summary ?? null,
  };
}

/** Claims are made with worker = the requesting node; older ids look like app/role@node. */
export function workerNode(w) {
  if (typeof w !== "string") return null;
  const at = w.lastIndexOf("@");
  return at >= 0 ? w.slice(at + 1) : w;
}

/** Columns for the board panel: ready / claimed / done (dead rows go with done). */
export function columns(rows) {
  const out = { ready: [], claimed: [], done: [] };
  for (const r of rows) (out[r.state] ?? out.done).push(r);
  return out;
}

/**
 * Agent session records (from every worker node, `agents.sessions.list` by tag) → short rows,
 * oldest first: `{id, bead, node, harness, state, mode, exited?}`. Records without the bead tag
 * are dropped.
 */
export function sessionRows(records) {
  return (records ?? [])
    .filter((r) => r && typeof r.tags?.[BEAD_TAG] === "string")
    .sort((a, b) => (a.created_ms ?? 0) - (b.created_ms ?? 0))
    .map((r) => {
      const row = { id: r.id, bead: r.tags[BEAD_TAG], node: r.node, harness: r.harness, state: r.state, mode: r.mode };
      if (r.exited) row.exited = true;
      return row;
    });
}

/** The design's default `agent_cmd`: not a command to run (the worker starts agent sessions). */
export const DEFAULT_AGENT_CMD = 'claude -p "$BEAD"';

/** `sh -c <agent_cmd>`: the command line runs with $BEAD / $BEAD_ID in its env. */
export function agentArgv(agentCmd) {
  const cmd = typeof agentCmd === "string" && agentCmd.trim() ? agentCmd : DEFAULT_AGENT_CMD;
  return ["sh", "-c", cmd];
}

/**
 * A scripted agent command (`config.agent_cmd` changed from the default): the worker runs it as a
 * `generic` session (no MCP tools; done = it says done over OSC 7501, or exits 0). `null` = none.
 */
export function legacyCmd(agentCmd) {
  return typeof agentCmd === "string" && agentCmd.trim() && agentCmd.trim() !== DEFAULT_AGENT_CMD ? agentCmd : null;
}

/** `bd ready --json` output → queue puts `{id, data}` (id = bead id: importing twice adds nothing). */
export function bdItems(json) {
  let v;
  try {
    v = JSON.parse(json);
  } catch {
    return [];
  }
  const list = Array.isArray(v) ? v : Array.isArray(v?.issues) ? v.issues : [];
  return list
    .filter((b) => b && typeof b.id === "string" && b.id)
    .map((b) => ({ id: b.id, data: { title: b.title ?? b.id, prompt: [b.title, b.description].filter(Boolean).join("\n\n") || b.id } }));
}

/**
 * Run `bd ready --json` and put every bead into `queue` by its id (a second import adds
 * nothing). → `{n, error?}`; bd missing or failing is an `error`, never a throw.
 */
export function importBd(queue, { bin = "bd", env = process.env, timeout = 30_000 } = {}) {
  return new Promise((resolve) => {
    execFile(bin, ["ready", "--json"], { env, timeout, maxBuffer: 16 << 20 }, async (err, stdout) => {
      if (err) return resolve({ n: 0, error: err.code === "ENOENT" ? `${bin} is not on PATH` : err.message });
      let n = 0;
      const errors = [];
      for (const { id, data } of bdItems(stdout)) {
        try {
          await queue.put(data, { id });
          n += 1;
        } catch (e) {
          errors.push(`${id}: ${e.message}`);
        }
      }
      resolve(errors.length ? { n, error: errors.join("; ") } : { n });
    });
  });
}

const MAX_NOTES = 20;
const MAX_NOTE = 500;
const HARNESS_RE = /^[a-z][a-z0-9_-]{0,31}$/;

/**
 * The server's handlers over a queue (`app.queue("work")` or a fake): `{topic → (msg) => reply}`.
 * `changed()` is called after every change (the server signals the board). `sessions()` → agent
 * session records tagged with a bead, from every worker node (the board and the status item
 * show them per bead); failing or absent = none.
 */
export function makeServer({ queue, lease = "5m", changed = () => {}, sessions = async () => [] }) {
  // the lease check: the item is leased by the asking node and, when the worker names it, with
  // that claim's lease (a newer claim of the same bead on the same node is another lease)
  const leasedBy = async (id, from, token) => {
    const items = await queue.list({ state: "leased", limit: 1000 });
    return items.find((i) => i.id === id && workerNode(i.worker) === from && (token === undefined || i.lease === token));
  };
  const lost = (id, from) => busError("not_found", `bead ${id}: no lease held by ${from} (lease lost)`, "lease_lost");
  const needId = (m) => {
    const id = m.data?.id;
    if (typeof id !== "string" || !id) throw busError("invalid_params", "`id` is required");
    return id;
  };
  const tokenOf = (m) => (typeof m.data?.lease === "string" && m.data.lease ? m.data.lease : undefined);
  // in-memory progress notes of claimed beads (bead_note); the done result keeps them for good
  const notes = new Map();
  const liveSessions = async () => {
    try {
      return sessionRows(await sessions());
    } catch {
      return [];
    }
  };
  const list = async () => {
    const rows = [];
    for (const state of ["leased", "ready", "done", "dead"]) {
      for (const i of await queue.list({ state, limit: 1000 })) {
        const row = beadRow(i);
        const n = i.state === "done" ? i.result?.notes : notes.get(i.id);
        if (Array.isArray(n) && n.length) row.notes = n.slice(-MAX_NOTES);
        if (i.state === "done" && i.result?.session) row.session = i.result.session;
        rows.push(row);
      }
    }
    const per = new Map();
    for (const s of await liveSessions()) per.set(s.bead, [...(per.get(s.bead) ?? []), s]);
    for (const r of rows) r.sessions = per.get(r.id) ?? [];
    return rows;
  };

  const h = {
    async "beads.claim"(m) {
      // the lease is held by the node that asked (the bus sets msg.from; data.worker is advisory)
      const [l] = await queue.claim({ max: 1, lease, worker: m.from });
      if (!l) return null;
      changed();
      const d = l.data ?? {};
      const b = { id: l.id, prompt: d.prompt ?? "", title: d.title ?? d.prompt ?? "", repo: d.repo, attempt: l.attempt, expires_ms: l.expires_ms, lease: l.lease };
      if (d.harness) b.harness = d.harness;
      return b;
    },
    async "beads.renew"(m) {
      const id = needId(m);
      const it = await leasedBy(id, m.from, tokenOf(m));
      if (!it) throw lost(id, m.from);
      return { id, expires_ms: await queue.heartbeat(it.lease, lease) };
    },
    async "beads.done"(m) {
      const id = needId(m);
      const token = tokenOf(m);
      const it = await leasedBy(id, m.from, token);
      if (!it) {
        // a retry of a done that already landed (same node, same lease): answer it again
        const done = (await queue.list({ state: "done", limit: 1000 })).find((i) => i.id === id);
        if (done && done.result?.node === m.from && (token === undefined || done.result?.lease === token)) return { id, already: true };
        throw lost(id, m.from);
      }
      const result = { node: m.from, summary: typeof m.data?.summary === "string" ? m.data.summary : "", done_ms: Date.now() };
      if (token) result.lease = token;
      if (typeof m.data?.session === "string" && m.data.session) result.session = m.data.session;
      const n = notes.get(id);
      if (n?.length) result.notes = n;
      await queue.ack(it.lease, result);
      notes.delete(id);
      changed();
      return { id };
    },
    async "beads.release"(m) {
      // the worker's agent exited or gave up: ready again now (attempt + 1), not after the lease
      const id = needId(m);
      const it = await leasedBy(id, m.from, tokenOf(m));
      if (!it) throw lost(id, m.from);
      await queue.nack(it.lease, { retryIn: 0 });
      changed();
      return { id };
    },
    async "beads.note"(m) {
      const id = needId(m);
      const text = typeof m.data?.text === "string" ? m.data.text.trim().slice(0, MAX_NOTE) : "";
      if (!text) throw busError("invalid_params", "`text` is required");
      if (!(await leasedBy(id, m.from, tokenOf(m)))) throw lost(id, m.from);
      const n = notes.get(id) ?? [];
      n.push(text);
      notes.set(id, n.slice(-MAX_NOTES));
      changed();
      return { id, notes: notes.get(id).length };
    },
    async "beads.add"(m) {
      const d = m.data ?? {};
      const prompt = typeof d.prompt === "string" ? d.prompt.trim() : "";
      if (!prompt) throw busError("invalid_params", "`prompt` is required");
      const data = { prompt, title: typeof d.title === "string" && d.title ? d.title : prompt.split("\n")[0].slice(0, 80) };
      if (typeof d.repo === "string" && d.repo) data.repo = d.repo;
      if (d.harness !== undefined) {
        if (typeof d.harness !== "string" || !HARNESS_RE.test(d.harness)) throw busError("invalid_params", "`harness`: a harness name (claude, codex, …)");
        data.harness = d.harness;
      }
      const opts = {};
      if (typeof d.id === "string" && d.id) opts.id = d.id;
      if (m.key) opts.key = m.key.slice(0, 128);
      const id = await queue.put(data, opts);
      changed();
      return { id };
    },
    async "beads.list"() {
      return { beads: await list(), stats: await queue.stats() };
    },
    async "beads.summary"() {
      const leased = new Set((await queue.list({ state: "leased", limit: 1000 })).map((i) => i.id));
      return summaryText(await queue.stats(), (await liveSessions()).filter((s) => leased.has(s.bead)));
    },
    async "beads.ping"() {
      return { ok: true };
    },
  };
  h["beads.heartbeat"] = h["beads.renew"];
  return h;
}

/** The loop's timers from `[config]` (app.toml defaults = the design's literals). */
export const TIMER_DEFAULTS = { idle: "10s", renew: "60s", retry_max: "5s" };

/** The worker's agent limits from `[config]` (app.toml defaults). */
export const JOB_DEFAULTS = { bead_timeout: "2h", nudges: 2, nudge_after: "3m" };

/** `config[key]` as ms when it is a valid duration, else `undefined` (keep the caller's). */
function configMs(config, key) {
  const v = config?.[key];
  if (v === undefined || v === null || v === "") return undefined;
  try {
    const n = parseDuration(v);
    return n !== undefined && n > 0 ? n : undefined;
  } catch {
    return undefined;
  }
}

/** Typed into a session whose turn ended without `bead_done`. */
export const NUDGE = "If this bead is finished, call the bead_done tool with a one-line summary. If it is not, keep working and call bead_done when it is.";

/** The first prompt of a bead's session: the bead, then how to finish it. */
export function beadPrompt(bead) {
  return `${bead.prompt}\n\n(mmux bead ${bead.id}: when this is finished, call the bead_done tool with a one-line summary; bead_note records progress.)`;
}

const isHuman = (e) => e?.reason === "human_has_control";
const pause = (ms) => new Promise((r) => setTimeout(r, ms).unref?.());

/**
 * One claimed bead's agent session: the tools it gets, the lease check, nudges, the timeout.
 *
 * - `tools`: `bead_done {summary}` (→ `beads.done {id, lease, session}` once; a repeat from the
 *   same session gets the same answer) and `bead_note {text}` (→ `beads.note`). **The lease check**:
 *   a call counts only from the session started for this claim, while the claim's lease is held.
 *   Any other session (an orphan of a restarted worker, another bead's) gets an error, and is
 *   stopped when nobody here started it.
 * - `run(session)` → `{done, lost?, reason?, summary?}`: resolves when the agent called `bead_done`
 *   (done), the lease was lost (`lost`, nothing to release), or the agent exited, ended
 *   `config.nudges` turns after the first without `bead_done`, or worked past
 *   `config.bead_timeout` (time while a human has the session does not count; the lease is
 *   renewed all along). A `generic` session (a scripted `agent_cmd`, no tools) is done when it
 *   says `done` or exits 0; the worker reports `beads.done` for it.
 * - `lost()`: the keepAlive's `onLost` (the lease is gone): the session is stopped — unless this
 *   claim's `beads.done` is in flight (its ack ends the lease): then that report decides.
 * - `failed(err)`: `agents.start` failed → `{done: false}` (the loop releases the bead).
 */
export function beadJob(app, server, bead, { log = (s) => console.log(s), now = Date.now, tick = 250, sessionWait = 10_000, turnEndWait = 10_000 } = {}) {
  let session = null;
  let ready;
  const started = new Promise((r) => (ready = r));
  let outcome = null;
  let settle;
  const settled = new Promise((r) => (settle = r));
  const finish = (o) => {
    if (outcome) return;
    outcome = o;
    settle(o);
  };
  const notes = [];
  let doneCall = null; // the in-flight / landed beads.done of this claim
  let leaseGone = false; // the keepAlive said lease_lost while a beads.done was in flight
  const lost = () => {
    // the server's ack of our own beads.done ends the lease, so a renew that lands after it sees
    // lease_lost (and under load its reply can overtake the done reply): the done report decides
    if (doneCall) leaseGone = true;
    else finish({ done: false, lost: true, reason: "lease_lost" });
  };

  const waitSession = () => (session ? Promise.resolve() : Promise.race([started, pause(sessionWait)]));
  // the lease check (see above)
  const holds = (call) => session !== null && call.session === session.id && (outcome === null || outcome.done === true);
  const refuse = (call, tool) => {
    log(`${bead.id}: refused ${tool} from session ${call.session} (not this claim's session, or its lease is gone)`);
    if (session === null || call.session !== session.id) {
      // an orphan (its worker restarted, its lease is gone): stop it once the error is back
      setTimeout(() => app.agents.session(call.session).stop().catch(() => {}), 500).unref?.();
    }
    return busError("not_found", `bead ${bead.id}: this session does not hold the bead's lease (lost or released); stop working on it`, "lease_lost");
  };

  const report = (sessionId, summary) => {
    if (!doneCall) {
      doneCall = app
        .request(server, "beads.done", { id: bead.id, lease: bead.lease, session: sessionId, summary, notes: notes.slice() }, { durable: true })
        .then(
          () => {
            finish({ done: true, summary });
            return `bead ${bead.id} is recorded as done`;
          },
          (e) => {
            doneCall = null;
            if (e?.reason === "lease_lost" || leaseGone) finish({ done: false, lost: true, reason: "lease_lost" });
            throw e;
          },
        );
    }
    return doneCall;
  };

  const tools = [
    {
      name: "bead_done",
      description: "Call this once the bead (the task you were given) is finished. Records it as done for the fleet.",
      input: { type: "object", properties: { summary: { type: "string", description: "One line: what was done" } } },
      handler: async (args, call) => {
        await waitSession();
        if (!holds(call)) throw refuse(call, "bead_done");
        const summary = typeof args?.summary === "string" ? args.summary.slice(0, 2000) : "";
        return report(call.session, summary);
      },
    },
    {
      name: "bead_note",
      description: "Record a short progress note on the bead (shown on the fleet's board).",
      input: { type: "object", properties: { text: { type: "string", description: "The note" } }, required: ["text"] },
      handler: async (args, call) => {
        await waitSession();
        if (!holds(call)) throw refuse(call, "bead_note");
        const text = typeof args?.text === "string" ? args.text.trim().slice(0, MAX_NOTE) : "";
        if (!text) throw busError("invalid_params", "`text` is required");
        notes.push(text);
        await app.request(server, "beads.note", { id: bead.id, lease: bead.lease, text }, { timeout: "10s" });
        return "noted";
      },
    },
  ];

  const run = async (s) => {
    session = s;
    ready();
    const cfg = app.config ?? {};
    const generic = s.record?.harness === "generic";
    const timeoutMs = configMs(cfg, "bead_timeout") ?? parseDuration(JOB_DEFAULTS.bead_timeout);
    const maxNudges = Number.isInteger(cfg.nudges) && cfg.nudges >= 0 ? cfg.nudges : JOB_DEFAULTS.nudges;
    // GH #24: a turn can end on purpose while a background task runs (the agent wakes when it is done):
    // nudge only after `nudge_after` of quiet; a turn the agent starts itself resets the count
    const nudgeAfter = configMs(cfg, "nudge_after") ?? parseDuration(JOB_DEFAULTS.nudge_after);
    let mode = s.record?.mode ?? "auto";
    let worked = 0;
    let last = now();
    const timer = setInterval(() => {
      const t = now();
      if (mode !== "human") worked += t - last; // a human has the session: the clock stops
      last = t;
      if (worked > timeoutMs) finish({ done: false, reason: `worked past bead_timeout (${timeoutMs} ms)` });
    }, tick);
    timer.unref?.();

    let nudges = 0; // quiet turns nudged since the agent last started a turn by itself
    let nudging = false;
    let nudged = false; // a nudge was sent since the last turn end
    let quiet = null; // the pending nudge after a turn end
    const hush = () => {
      clearTimeout(quiet);
      quiet = null;
    };
    const nudge = async () => {
      quiet = null;
      if (outcome || nudging) return;
      if (nudges >= maxNudges) return finish({ done: false, reason: `no bead_done after ${maxNudges + 1} quiet turns` });
      nudges += 1;
      nudging = true;
      nudged = true;
      try {
        for (;;) {
          try {
            await s.send(NUDGE);
            return;
          } catch (e) {
            if (!isHuman(e)) throw e;
            log(`${bead.id}: a human has session ${s.id}; waiting for the release`);
            // until the user releases control (or the human goes idle); the lease is kept meanwhile
            while (!outcome) {
              const r = await s.waitFor((x) => x.mode !== "human" || x.exited !== undefined, { timeout: "5s" }).catch(() => null);
              if (r) break;
            }
            if (outcome) return;
          }
        }
      } catch (e) {
        log(`${bead.id}: nudge failed: ${e?.message ?? e}`);
      } finally {
        nudging = false;
      }
    };

    const stream = s.events({ since: 0 });
    const pump = (async () => {
      let inTurn = generic;
      for await (const ev of stream) {
        if (ev.kind === "mode") mode = ev.mode;
        if (outcome) {
          // done through the tool: let that turn end (the agent gets the tool's answer) before the stop
          if (!outcome.done || ev.kind === "exited" || (ev.kind === "state" && ev.state !== "working")) break;
          continue;
        }
        if (ev.kind === "prompt" || (!generic && ev.kind === "state" && ev.state === "working")) {
          // a turn starts: by a prompt, or by the agent itself (a self-wake has no prompt event)
          if (!inTurn && !generic) {
            hush();
            if (!nudged) nudges = 0; // the agent started this turn on its own: it is still working
          }
          inTurn = true;
        } else if (ev.kind === "exited") {
          if (generic && ev.code === 0) await report(s.id, "").catch(() => {});
          finish({ done: false, reason: `the agent exited (code ${ev.code ?? "signal"})` });
          break;
        } else if (ev.kind === "state" && inTurn && (ev.state === "done" || (!generic && ev.state === "idle"))) {
          inTurn = false;
          if (generic) {
            await report(s.id, ev.detail ?? "").catch(() => {});
            if (outcome) break;
          } else {
            // the turn ended without bead_done: nudge after a quiet period (a new turn cancels it)
            nudged = false;
            hush();
            quiet = setTimeout(() => void nudge(), nudgeAfter);
            quiet.unref?.();
          }
        }
      }
      finish({ done: false, reason: "the session ended" });
    })().catch((e) => finish({ done: false, reason: `events: ${e?.message ?? e}` }));

    const o = await settled;
    clearInterval(timer);
    hush();
    if (o.done) await Promise.race([pump, pause(turnEndWait)]); // the tool's turn ends (≤ 10 s)
    stream.close();
    await pump;
    await s.stop().catch((e) => {
      if (isHuman(e)) log(`${bead.id}: session ${s.id} left running: a human has it`);
    });
    log(`${bead.id}: ${o.done ? "done" : o.lost ? "lease lost" : `not done: ${o.reason}`} (session ${s.id})`);
    return o;
  };

  return {
    tools,
    prompt: beadPrompt(bead),
    run,
    lost,
    failed: (e) => {
      log(`${bead.id}: agents.start failed: ${e?.message ?? e}`);
      ready();
      return { done: false, reason: `agents.start: ${e?.message ?? e}` };
    },
  };
}

/** // f43
 * f43: an orphan is an agent session this worker (app, role, node) controls, tagged with a bead, // f43
 * that is not the session of the bead it holds now: its worker restarted (the lease went with it) // f43
 * or its job ended without the stop landing. One that never calls a tool would run until someone // f43
 * stopped it; this stops it. Left alone: the current session (`current()`), one being started // f43
 * (`starting()`), ones a human has (mode human / paused) and ones in `kept` (a human had it when // f43
 * its job ended). Returns the ids stopped. // f43
 */ // f43
export async function sweepOrphans(app, { current = () => null, starting = () => false, kept = new Set(), log = () => {} } = {}) { // f43
  const sessions = app.agents?.sessions; // f43
  if (!sessions?.list || starting()) return []; // f43
  const rows = await sessions.list({ tags: { bead: "*" }, node: app.node, controller_app: app.app }).catch(() => []); // f43
  const stopped = []; // f43
  for (const r of rows ?? []) { // f43
    const c = r.controller; // f43
    const mine = c && c.app === app.app && c.role === app.role && c.node === app.node; // f43
    if (!mine || r.exited || r.id === current() || kept.has(r.id) || r.mode === "human" || r.mode === "paused" || starting()) continue; // f43
    try { // f43
      await app.agents.session(r.id).stop(); // f43
      stopped.push(r.id); // f43
      log(`stopped orphan agent session ${r.id} (bead ${r.tags?.[`${app.app}/bead`] ?? "?"}: this worker no longer holds it)`); // f43
    } catch (e) { // f43
      if (isHuman(e)) kept.add(r.id); // f43
    } // f43
  } // f43
  return stopped; // f43
} // f43

/**
 * Fit the design's worker loop to this app without changing a line of it:
 * - `agents.start` runs the bead's own `harness` when it names one (`beads.add {harness}`); with
 *   a scripted `config.agent_cmd` (changed from the default) it starts a `generic` session running
 *   `sh -c <agent_cmd>` with $BEAD = the prompt and $BEAD_ID = the bead's id, no prompt typed and
 *   no tools;
 * - the session's pane gets a `beads.badge` (`bd-12`) at the Mac, cleared after the bead ends;
 * - its timers come from `[config]`: the idle `app.sleep` after a claim that found nothing waits
 *   `config.idle`, the lease `keepAlive("beads.renew")` beats every `config.renew`, and request
 *   retries back off up to `config.retry_max` (defaults = the design's 10 s, 60 s, 5 s);
 * - `beads.worker.ping` is served (the role's health check; also the ready gate of a role that serves).
 * Only the instance's own `request`, `sleep`, `keepAlive` and `agents` are wrapped.
 */
export function adapt(app, { log = (s) => console.log(s) } = {}) {
  let bead = null;
  let pane = null;
  let session = null;
  let idle = false; // the last claim found nothing: the next sleep is the loop's idle sleep
  let starting = 0; // f43: agents.start calls in flight
  const kept = new Set(); // f43: sessions a human had when their job tried to stop them
  // config comes from MMUX_CONFIG_* at construction and again from app.hello: apply it per request
  const retryBackoff = () => {
    const max = configMs(app.config, "retry_max");
    if (max !== undefined && Array.isArray(app.backoffMs)) app.backoffMs = [Math.min(app.backoffMs[0], max), max];
  };
  retryBackoff();
  const badge = (p, text) => {
    if (!p) return;
    app.signal("mac", "beads.badge", { pane: p, node: app.node, text, tone: "info" }).catch(() => {});
  };
  // the SDK's own log lines (a failed loop run, a lost keepAlive) go to the daemon's service log,
  // which `mmux apps logs` does not show: copy them to stdout
  if (app.log) {
    const appLog = app.log.bind(app);
    app.log = (level, msg) => {
      log(`${level}: ${msg}`);
      return appLog(level, msg);
    };
  }
  const request = app.request.bind(app);
  app.request = async (target, topic, data, opts) => {
    retryBackoff();
    const r = await request(target, topic, data, opts);
    if (topic === "beads.claim") {
      bead = r ?? null;
      idle = !bead;
      if (bead) log(`claimed ${bead.id} (attempt ${bead.attempt ?? 1})`);
    } else if (topic === "beads.done" || topic === "beads.release") {
      log(`${topic === "beads.done" ? "done" : "released"} ${data?.id}`);
      badge(pane, "");
      pane = null;
    }
    return r;
  };
  const sleep = app.sleep?.bind(app);
  if (sleep) {
    app.sleep = (d) => {
      const ms = idle ? configMs(app.config, "idle") : undefined;
      idle = false;
      return sleep(ms ?? d);
    };
  }
  const keepAlive = app.keepAlive?.bind(app);
  if (keepAlive) {
    app.keepAlive = (target, topic, data, every, onLost) => keepAlive(target, topic, data, (topic === "beads.renew" && configMs(app.config, "renew")) || every, onLost);
  }
  const agents = app.agents;
  if (agents) {
    const wrapped = Object.create(agents);
    wrapped.start = async (opts = {}) => {
      let o = { ...opts };
      if (bead?.harness) o.harness = bead.harness;
      const cmd = legacyCmd(app.config?.agent_cmd);
      if (cmd && !bead?.harness) {
        o = { harness: "generic", args: agentArgv(cmd), env: { ...(opts.env ?? {}), BEAD: String(bead?.prompt ?? ""), BEAD_ID: bead?.id ?? "" }, cwd: opts.cwd, tags: opts.tags, yield: opts.yield };
      }
      if (o.cwd === undefined || o.cwd === null || o.cwd === "") delete o.cwd;
      starting += 1; // f43: no orphan sweep while a start is in flight (its session is not ours yet)
      let s; // f43
      try { // f43
        s = await agents.start(o); // f43
      } finally { // f43
        starting -= 1; // f43
      } // f43
      const stop = s.stop?.bind(s); // f43
      if (stop) s.stop = () => stop().catch((e) => { if (isHuman(e)) kept.add(s.id); throw e; }); // f43: a human keeps it
      session = s;
      pane = s.pane;
      log(`session ${s.id} (${s.record?.harness ?? o.harness}) for ${bead?.id ?? "?"}`);
      badge(pane, bead?.id ?? "bead");
      return s;
    };
    Object.defineProperty(app, "agents", { configurable: true, value: wrapped });
  }
  if (app.serve) {
    // the worker role's health check (and its first bus.serve: the ready gate)
    app.ready?.().then(() => app.serve("beads.worker.ping", () => ({ ok: true, bead: bead?.id ?? null, session: session?.id ?? null }))).catch((e) => log(`serve beads.worker.ping: ${e?.message ?? e}`));
  }
  // f43: orphan sessions (a restarted worker's, or one whose stop never landed) are stopped at start
  // and every `config.renew` (the lease beat: an orphan outlives its lease by at most one beat)
  if (app.agents?.sessions && app.ready) { // f43
    const sweep = () => sweepOrphans(app, { current: () => session?.id ?? null, starting: () => starting > 0, kept, log }).catch(() => {}); // f43
    app.ready().then(() => { // f43
      void sweep(); // f43
      setInterval(sweep, configMs(app.config, "renew") ?? parseDuration(TIMER_DEFAULTS.renew)).unref?.(); // f43
    }).catch(() => {}); // f43
  } // f43
  return app;
}
