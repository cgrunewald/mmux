// {{name}}: everything but the bus, so test/lib.test.mjs can test it with a fake tool on PATH.
// Edit `toolArgs` and `parse` for your tool; keep the rest: validation before argv, execFile with
// an argv array (never a shell string), a timeout, an output cap, typed errors and a cache.
// The full reference is apps/gh-prs/lib.mjs.
import { execFile } from "node:child_process";

/** A target the tool may get as an argument: no spaces, no shell characters, no leading `-`. */
export const TARGET_RE = /^[\w.\/:@-]{1,200}$/;
export const MAX_TARGETS = 20;
export const CONCURRENCY = 4;
/** The tool's stdout cap (bytes): beyond it the run fails `too_large`. */
export const MAX_OUTPUT = 4 * 1024 * 1024;
export const CODES = ["tool_missing", "tool_auth", "timeout", "too_large", "invalid_target", "tool_failed"];

export function validTarget(t) {
  return typeof t === "string" && TARGET_RE.test(t) && !t.startsWith("-") && !t.split("/").includes("..");
}

/** EDIT: the tool's argv for one target (validated first; nothing unchecked reaches argv). */
export function toolArgs(target) {
  if (!validTarget(target)) throw new ToolError("invalid_target", `${JSON.stringify(String(target)).slice(0, 80)} is not a valid target.`);
  return ["list", "--json", target];
}

/** EDIT: the tool's stdout → a value (JSON when it is JSON, else its non-empty lines). */
export function parse(stdout) {
  try {
    return JSON.parse(stdout);
  } catch {
    return String(stdout).split("\n").filter((l) => l.trim());
  }
}

/** `"a, b"` or `["a", "b"]` → `["a", "b"]` (trimmed, deduped). */
export function list(v) {
  const raw = Array.isArray(v) ? v : typeof v === "string" ? v.split(/[\s,]+/) : [];
  const out = [];
  for (const x of raw) {
    const s = typeof x === "string" ? x.trim() : "";
    if (s && !out.includes(s)) out.push(s);
  }
  return out;
}

/** `[config]` → settings. */
export function settings(c = {}) {
  const num = (v, d, min) => (v !== "" && v !== null && Number.isFinite(Number(v)) && Number(v) >= min ? Number(v) : d);
  return { bin: typeof c.bin === "string" && c.bin ? c.bin : "{{name}}", targets: list(c.targets), cacheMs: num(c.cache_s, 30, 0) * 1000, timeoutMs: num(c.timeout_s, 15, 1) * 1000 };
}

export class BadRequest extends Error {}

/** `{{name}}.list` data → `{targets, refresh}`. */
export function listParams(data, defaults = []) {
  const d = data && typeof data === "object" ? data : {};
  const targets = d.targets === undefined || d.targets === null ? defaults.slice() : list(d.targets);
  if (targets.length > MAX_TARGETS) throw new BadRequest(`at most ${MAX_TARGETS} targets per request`);
  return { targets, refresh: d.refresh === true };
}

/** A typed failure with a message that says what to do. */
export class ToolError extends Error {
  constructor(code, message) {
    super(message);
    this.code = code;
  }
}

/** execFile's error + stderr → ToolError. EDIT the auth pattern for your tool. */
export function classify(e, stderr, ctx) {
  const node = ctx.node || "this machine";
  const err = String(stderr || "");
  if (e && e.code === "ENOENT") return new ToolError("tool_missing", `${ctx.bin} is not installed on ${node} (not on the service's PATH).`);
  if (e && e.code === "ERR_CHILD_PROCESS_STDIO_MAXBUFFER") return new ToolError("too_large", `${ctx.bin} printed more than ${MAX_OUTPUT} bytes.`);
  if (e && (e.killed || e.signal)) return new ToolError("timeout", `${ctx.bin} did not answer within ${Math.round(ctx.timeoutMs / 1000)} s on ${node} (timeout_s raises the limit).`);
  if (/log ?in|unauthori[sz]ed|authenticat|credentials/i.test(err)) return new ToolError("tool_auth", `${ctx.bin} is not logged in on ${node}: log in there.`);
  const status = e && typeof e.code === "number" ? ` (exit ${e.code})` : "";
  return new ToolError("tool_failed", `${ctx.bin} failed${status}`);
}

/** The child's env: ours without the app socket (the tool has no business on it). */
export function toolEnv(base) {
  const env = { ...base };
  delete env.MMUX_APP_SOCKET;
  delete env.MMUXD_SOCKET;
  return env;
}

/** Run `bin args…` with execFile (no shell). → stdout, or throws a ToolError. */
export function runTool(args, opts) {
  return new Promise((resolve, reject) => {
    execFile(opts.bin, args, { env: opts.env ?? process.env, timeout: opts.timeoutMs, killSignal: "SIGKILL", maxBuffer: opts.maxBuffer ?? MAX_OUTPUT, encoding: "utf8" }, (e, stdout, stderr) => {
      if (e) reject(classify(e, stderr, opts));
      else resolve(stdout);
    });
  });
}

/** Results per key for `ttlMs` (errors too), one run in flight per key; `refresh` runs again. */
export class Cache {
  constructor(ttlMs, now = Date.now) {
    this.ttlMs = ttlMs;
    this.now = now;
    this.map = new Map();
    this.inflight = new Map();
  }

  async get(key, load, refresh = false) {
    const hit = this.map.get(key);
    if (hit && !refresh && this.now() < hit.at + this.ttlMs) return { ...hit, cached: true };
    const running = this.inflight.get(key);
    if (running) return { ...(await running), cached: true };
    const p = (async () => {
      const at = this.now();
      let entry;
      try {
        entry = { value: await load(), at };
      } catch (e) {
        entry = { error: e, at };
      }
      if (this.ttlMs > 0) this.map.set(key, entry);
      if (this.map.size > 512) this.map.delete(this.map.keys().next().value);
      return entry;
    })();
    this.inflight.set(key, p);
    try {
      return { ...(await p), cached: false };
    } finally {
      this.inflight.delete(key);
    }
  }
}

/** `{{name}}.list`: every target through the cache; a failing target is its own error row. */
export async function run(p, ctx) {
  const results = new Array(p.targets.length);
  let i = 0;
  const work = async () => {
    while (i < p.targets.length) {
      const k = i++;
      const t = p.targets[k];
      results[k] = { target: t, ...(await ctx.cache.get(t, async () => parse(await runTool(toolArgs(t), ctx.run)), p.refresh)) };
    }
  };
  await Promise.all(Array.from({ length: Math.min(CONCURRENCY, p.targets.length) }, work));
  const items = [];
  const errors = [];
  for (const r of results) {
    if (r.error) errors.push({ target: r.target, code: r.error.code ?? "tool_failed", message: r.error.message });
    else items.push({ target: r.target, value: r.value });
  }
  return { node: ctx.run.node ?? "", targets: p.targets, items, errors };
}

/** The status item's text. */
export function summaryText(r) {
  if (!r.targets.length) return "nothing configured";
  return r.errors.length ? `${r.items.length} ok · ${r.errors.length} failed` : `${r.items.length} ok`;
}
