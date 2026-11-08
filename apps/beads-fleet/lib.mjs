// beads-fleet: the parts of server.mjs and worker.mjs that do not touch a socket, so
// test/lib.test.mjs can run them against a fake queue.
//
//   worker ── beads.claim ──► handlers.claim ── queue.claim{worker: msg.from, lease} ──► bead
//          ── beads.renew ──► handlers.renew ── leased item of msg.from ── queue.heartbeat
//          ── beads.done ───► handlers.done ─── leased item of msg.from ── queue.ack{summary, node}
//   mac / command ─ beads.add / list / summary
//
// The server keeps no state of its own: the lease of a bead is found again in queue.list
// (state "leased", worker = the requesting node), so a restarted server carries on.

import { execFile } from "node:child_process";
import { parseDuration, RpcError } from "./vendor/mmux-app-sdk.mjs";

/** A bus error reply (`code`, `reason` reach the caller). */
export function busError(kind, message, reason) {
  return RpcError.of(kind, message, reason);
}

/** "5 ready · 2 claimed · 14 done" (+ " · 1 dead" when any are dead). */
export function summaryText(stats) {
  const s = stats ?? {};
  let t = `${s.ready ?? 0} ready · ${s.leased ?? 0} claimed · ${s.done ?? 0} done`;
  if (s.dead) t += ` · ${s.dead} dead`;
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

/** `sh -c <agent_cmd>`: the command line runs with $BEAD / $BEAD_ID in its env. */
export function agentArgv(agentCmd) {
  const cmd = typeof agentCmd === "string" && agentCmd.trim() ? agentCmd : 'claude -p "$BEAD"';
  return ["sh", "-c", cmd];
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

/**
 * The server's handlers over a queue (`app.queue("work")` or a fake): `{topic → (msg) => reply}`.
 * `changed()` is called after every change (the server signals the board).
 */
export function makeServer({ queue, lease = "5m", changed = () => {} }) {
  const leasedBy = async (id, from) => {
    const items = await queue.list({ state: "leased", limit: 1000 });
    return items.find((i) => i.id === id && workerNode(i.worker) === from);
  };
  const lost = (id, from) => busError("not_found", `bead ${id}: no lease held by ${from} (lease lost)`, "lease_lost");
  const needId = (m) => {
    const id = m.data?.id;
    if (typeof id !== "string" || !id) throw busError("invalid_params", "`id` is required");
    return id;
  };
  const list = async () => {
    const rows = [];
    for (const state of ["leased", "ready", "done", "dead"]) {
      for (const i of await queue.list({ state, limit: 1000 })) rows.push(beadRow(i));
    }
    return rows;
  };

  const h = {
    async "beads.claim"(m) {
      // the lease is held by the node that asked (the bus sets msg.from; data.worker is advisory)
      const [l] = await queue.claim({ max: 1, lease, worker: m.from });
      if (!l) return null;
      changed();
      const d = l.data ?? {};
      return { id: l.id, prompt: d.prompt ?? "", title: d.title ?? d.prompt ?? "", repo: d.repo, attempt: l.attempt, expires_ms: l.expires_ms };
    },
    async "beads.renew"(m) {
      const id = needId(m);
      const it = await leasedBy(id, m.from);
      if (!it) throw lost(id, m.from);
      return { id, expires_ms: await queue.heartbeat(it.lease, lease) };
    },
    async "beads.done"(m) {
      const id = needId(m);
      const it = await leasedBy(id, m.from);
      if (!it) {
        // a retry of a done that already landed (same node): answer it again
        const done = (await queue.list({ state: "done", limit: 1000 })).find((i) => i.id === id);
        if (done && done.result?.node === m.from) return { id, already: true };
        throw lost(id, m.from);
      }
      await queue.ack(it.lease, { node: m.from, summary: m.data?.summary ?? "", done_ms: Date.now() });
      changed();
      return { id };
    },
    async "beads.add"(m) {
      const d = m.data ?? {};
      const prompt = typeof d.prompt === "string" ? d.prompt.trim() : "";
      if (!prompt) throw busError("invalid_params", "`prompt` is required");
      const data = { prompt, title: typeof d.title === "string" && d.title ? d.title : prompt.split("\n")[0].slice(0, 80) };
      if (typeof d.repo === "string" && d.repo) data.repo = d.repo;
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
      return summaryText(await queue.stats());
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

/**
 * Fit the design's worker loop to this app without changing a line of it:
 * - `panes.spawn(["claude", prompt], opts)` runs `config.agent_cmd` (sh -c) with $BEAD = prompt
 *   and $BEAD_ID = the bead's id;
 * - the spawned pane gets a `beads.badge` (`bd-12`) at the Mac, cleared after `beads.done`;
 * - its timers come from `[config]`: the idle `app.sleep` after a claim that found nothing waits
 *   `config.idle`, the lease `keepAlive("beads.renew")` beats every `config.renew`, and request
 *   retries back off up to `config.retry_max` (defaults = the design's 10 s, 60 s, 5 s).
 * Only the instance's own `request`, `sleep`, `keepAlive` and `panes` are wrapped.
 */
export function adapt(app, { log = (s) => console.log(s) } = {}) {
  let bead = null;
  let pane = null;
  let idle = false; // the last claim found nothing: the next sleep is the loop's idle sleep
  // config comes from MMUX_CONFIG_* at construction and again from app.hello: apply it per request
  const retryBackoff = () => {
    const max = configMs(app.config, "retry_max");
    if (max !== undefined && Array.isArray(app.backoffMs)) app.backoffMs = [Math.min(app.backoffMs[0], max), max];
  };
  retryBackoff();
  const badge = (p, text) => {
    if (!p) return;
    app.signal("mac", "beads.badge", { pane: p.pane, node: app.node, text, tone: "info" }).catch(() => {});
  };
  // the SDK's own log lines (a failed loop run, a lost keepAlive) go to the daemon's service log,
  // which `mmux apps logs` does not show: copy them to stdout
  const appLog = app.log.bind(app);
  app.log = (level, msg) => {
    log(`${level}: ${msg}`);
    return appLog(level, msg);
  };
  const request = app.request.bind(app);
  app.request = async (target, topic, data, opts) => {
    retryBackoff();
    const r = await request(target, topic, data, opts);
    if (topic === "beads.claim") {
      bead = r ?? null;
      idle = !bead;
      if (bead) log(`claimed ${bead.id} (attempt ${bead.attempt ?? 1})`);
    } else if (topic === "beads.done") {
      log(`done ${data?.id}`);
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
  const panes = app.panes;
  Object.defineProperty(app, "panes", {
    configurable: true,
    value: {
      ...panes,
      spawn: async (argv, opts = {}) => {
        const [cmd, prompt] = argv;
        if (cmd !== "claude") return panes.spawn(argv, opts);
        const env = { ...(opts.env ?? {}), BEAD: String(prompt ?? ""), BEAD_ID: bead?.id ?? "" };
        const o = { ...opts, env };
        if (o.cwd === undefined || o.cwd === null || o.cwd === "") delete o.cwd;
        pane = await panes.spawn(agentArgv(app.config.agent_cmd), o);
        badge(pane, bead?.id ?? "bead");
        return pane;
      },
    },
  });
  return app;
}
