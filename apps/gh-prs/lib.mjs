// gh-prs: everything but the bus. Repo validation, the `gh` argv, running it (execFile with an argv
// array, a timeout and an output cap, never a shell), parsing its JSON, the check-status rollup,
// typed errors, the per-repo cache and the status text. prs.mjs wires these to the bus;
// test/lib.test.mjs tests them against a fake `gh` (never the real one).
import { execFile } from "node:child_process";

/** `owner/name`: GitHub's characters only, so nothing a shell or `gh` could read as a flag or a word. */
export const REPO_RE = /^[\w.-]+\/[\w.-]+$/;
/** `gh pr list --state` values. */
export const STATES = ["open", "closed", "merged", "all"];
/** A GitHub login (or `@me`): letters, digits, single hyphens inside, ≤ 39. */
export const AUTHOR_RE = /^(@me|[A-Za-z0-9](?:[A-Za-z0-9]|-(?=[A-Za-z0-9])){0,38})$/;
export const DEFAULT_LIMIT = 30;
export const MAX_LIMIT = 100;
/** Repos one request may name. */
export const MAX_REPOS = 20;
/** At most this many `gh` processes at once per request. */
export const CONCURRENCY = 4;
/** `gh`'s stdout cap (bytes): beyond it the run fails `too_large` instead of growing. */
export const MAX_OUTPUT = 4 * 1024 * 1024;
/** Titles are cut to this many characters (replies stay far below the bus's 256 KiB). */
export const MAX_TITLE = 300;
/** The fields `gh pr list --json` returns. */
export const GH_FIELDS = "number,title,author,isDraft,reviewDecision,statusCheckRollup,updatedAt,url";

/** Error codes in replies (`errors[].code`), each with a message that says what to do. */
export const CODES = ["gh_missing", "gh_auth", "rate_limited", "repo_not_found", "timeout", "too_large", "invalid_repo", "gh_failed"];

/** A repo name `gh -R` may get: the pattern, no leading `-`/`.`, no `.`/`..` parts. */
export function validRepo(r) {
  if (typeof r !== "string" || r.length > 200 || !REPO_RE.test(r)) return false;
  return r.split("/").every((p) => p !== "." && p !== ".." && !p.startsWith("-"));
}

/** `"a/b, c/d"` or `["a/b", "c/d"]` → `["a/b", "c/d"]` (trimmed, deduped, empty dropped; not validated). */
export function repoList(v) {
  const raw = Array.isArray(v) ? v : typeof v === "string" ? v.split(/[\s,]+/) : [];
  const out = [];
  for (const r of raw) {
    const s = typeof r === "string" ? r.trim() : "";
    if (s && !out.includes(s)) out.push(s);
  }
  return out;
}

/** The role's settings from `[config]` (app.toml has the defaults). */
export function settings(config = {}) {
  const num = (v, d, min) => (Number.isFinite(Number(v)) && v !== "" && v !== null && Number(v) >= min ? Number(v) : d);
  return {
    repos: repoList(config.repos),
    cacheMs: num(config.cache_s, 30, 0) * 1000,
    timeoutMs: num(config.timeout_s, 15, 1) * 1000,
    tokenSecret: typeof config.token_secret === "string" ? config.token_secret.trim() : "",
  };
}

/** Thrown for bad request data (the bus reply is `invalid_params`). */
export class BadRequest extends Error {}

/**
 * `prs.list` / `prs.summary` data → `{repos, state, author, limit, refresh}`. Repos are not
 * validated here: a bad one becomes that repo's `invalid_repo` error row (the others still run).
 */
export function listParams(data, defaults = []) {
  const d = data && typeof data === "object" ? data : {};
  const repos = d.repos === undefined || d.repos === null ? defaults.slice() : repoList(d.repos);
  if (repos.length > MAX_REPOS) throw new BadRequest(`at most ${MAX_REPOS} repos per request (got ${repos.length})`);
  const state = d.state === undefined || d.state === null || d.state === "" ? "open" : d.state;
  if (!STATES.includes(state)) throw new BadRequest(`state must be one of ${STATES.join(", ")}`);
  let author = d.author === undefined || d.author === null ? "" : String(d.author).trim();
  if (author && !AUTHOR_RE.test(author)) throw new BadRequest("author must be a GitHub login or @me");
  const limit = d.limit === undefined || d.limit === null ? DEFAULT_LIMIT : Number(d.limit);
  if (!Number.isInteger(limit) || limit < 1 || limit > MAX_LIMIT) throw new BadRequest(`limit must be 1..${MAX_LIMIT}`);
  return { repos, state, author, limit, refresh: d.refresh === true };
}

/** `gh` argv for one repo (validated first: throws on a bad name, so nothing unchecked reaches argv). */
export function ghArgs(repo, p) {
  if (!validRepo(repo)) throw new BadRequest(`not a repo name: ${JSON.stringify(String(repo)).slice(0, 80)}`);
  const a = ["pr", "list", "-R", repo, "--state", p.state, "--limit", String(p.limit), "--json", GH_FIELDS];
  if (p.author) a.push("--author", p.author);
  return a;
}

// ------------------------------------------------------------------ parsing

const FAIL = new Set(["FAILURE", "ERROR", "TIMED_OUT", "CANCELLED", "ACTION_REQUIRED", "STARTUP_FAILURE"]);
const PASS = new Set(["SUCCESS", "NEUTRAL", "SKIPPED"]);

/** One check's state: CheckRun (`status` + `conclusion`) or StatusContext (`state`). */
function checkState(c) {
  if (!c || typeof c !== "object") return null;
  if (typeof c.status === "string" || c.__typename === "CheckRun") {
    if (c.status && c.status !== "COMPLETED") return "pending";
    const k = String(c.conclusion || "").toUpperCase();
    if (FAIL.has(k)) return "fail";
    if (PASS.has(k)) return "pass";
    return "pending";
  }
  const s = String(c.state || "").toUpperCase();
  if (FAIL.has(s)) return "fail";
  if (s === "SUCCESS") return "pass";
  if (s === "PENDING" || s === "EXPECTED") return "pending";
  return null;
}

/** `statusCheckRollup` → `pass | fail | pending | none`: any failure wins, then anything running. */
export function rollup(checks) {
  if (!Array.isArray(checks)) return "none";
  let pass = false;
  let pending = false;
  for (const c of checks) {
    const s = checkState(c);
    if (s === "fail") return "fail";
    if (s === "pending") pending = true;
    if (s === "pass") pass = true;
  }
  return pending ? "pending" : pass ? "pass" : "none";
}

/** One `gh pr list --json` item → the reply row. */
export function toRow(repo, pr) {
  const p = pr && typeof pr === "object" ? pr : {};
  const title = typeof p.title === "string" ? p.title : "";
  return {
    repo,
    number: Number.isInteger(p.number) ? p.number : null,
    title: title.length > MAX_TITLE ? `${title.slice(0, MAX_TITLE - 1)}…` : title,
    author: p.author && typeof p.author.login === "string" ? p.author.login : typeof p.author === "string" ? p.author : "",
    isDraft: p.isDraft === true,
    reviewDecision: typeof p.reviewDecision === "string" && p.reviewDecision ? p.reviewDecision : null,
    checks: rollup(p.statusCheckRollup),
    updatedAt: typeof p.updatedAt === "string" ? p.updatedAt : null,
    url: typeof p.url === "string" && p.url.startsWith("https://") ? p.url : null,
  };
}

/** `gh`'s stdout → rows (throws `gh_failed` on anything that is not a JSON array). */
export function parseList(repo, stdout) {
  let v;
  try {
    v = JSON.parse(stdout);
  } catch {
    throw new GhError("gh_failed", `gh printed something that is not JSON for ${repo}`);
  }
  if (!Array.isArray(v)) throw new GhError("gh_failed", `gh printed JSON that is not a list for ${repo}`);
  return v.map((pr) => toRow(repo, pr));
}

// ------------------------------------------------------------------ errors

/** A typed failure: `code` ∈ CODES, a message that says what to do, `reset_ms` for rate limits. */
export class GhError extends Error {
  constructor(code, message, extra = {}) {
    super(message);
    this.code = code;
    Object.assign(this, extra);
  }
  /** The reply's error row. */
  row(repo) {
    const r = { repo, code: this.code, message: this.message };
    if (this.reset_ms !== undefined) r.reset_ms = this.reset_ms;
    return r;
  }
}

/** Anything token-shaped in text we pass on (gh's stderr line for unknown errors) → `[redacted]`. */
export function redact(s) {
  return String(s).replace(/\b(gh[opusr]_[A-Za-z0-9_]{8,}|github_pat_[A-Za-z0-9_]{8,})/g, "[redacted]");
}

/**
 * A failed run → GhError. `e` is execFile's error (`code` ENOENT / exit status, `killed`, …),
 * `stderr` gh's stderr. Messages name the machine: that is where the fix happens.
 */
export function classify(e, stderr, ctx) {
  const node = ctx.node || "this machine";
  const repo = ctx.repo || "";
  const err = String(stderr || "");
  if (e && e.code === "ENOENT") return new GhError("gh_missing", `gh is not installed on ${node} (not on the service's PATH). Install GitHub CLI there (https://cli.github.com), then run \`gh auth login\` on ${node}.`);
  if (e && e.code === "ERR_CHILD_PROCESS_STDIO_MAXBUFFER") return new GhError("too_large", `gh printed more than ${MAX_OUTPUT} bytes for ${repo}; ask for fewer (limit).`);
  if (e && (e.killed || e.signal === "SIGKILL" || e.signal === "SIGTERM")) return new GhError("timeout", `gh did not answer within ${Math.round(ctx.timeoutMs / 1000)} s for ${repo} on ${node}; GitHub may be slow (timeout_s raises the limit).`);
  if (/rate limit/i.test(err)) return new GhError("rate_limited", `GitHub's API rate limit is used up for ${node}'s gh account; it resets later. Results are cached, so fewer refreshes help.`);
  if ((e && e.code === 4) || /gh auth login|Bad credentials|HTTP 401|authentication|not logged in/i.test(err)) return new GhError("gh_auth", `gh is not logged in on ${node}: run \`gh auth login\` on ${node}.`);
  if (/Could not resolve to a Repository|HTTP 404|not found/i.test(err)) return new GhError("repo_not_found", `${repo} was not found, or ${node}'s gh account cannot see it. Check the name in [config] repos.`);
  const line = redact(err.split("\n").find((l) => l.trim()) || "").trim().slice(0, 200);
  const status = e && typeof e.code === "number" ? ` (exit ${e.code})` : "";
  return new GhError("gh_failed", `gh failed for ${repo}${status}${line ? `: ${line}` : ""}`);
}

// ------------------------------------------------------------------ running gh

/**
 * The child's env: ours minus the app socket (the CLI has no business on it), no prompts, no
 * colors, no update check; `GH_TOKEN` set when a secret token is given.
 */
export function ghEnv(base, token) {
  const env = { ...base };
  delete env.MMUX_APP_SOCKET;
  delete env.MMUXD_SOCKET;
  Object.assign(env, { GH_PROMPT_DISABLED: "1", GH_NO_UPDATE_NOTIFIER: "1", NO_COLOR: "1", GH_PAGER: "", PAGER: "cat" });
  if (token) env.GH_TOKEN = token;
  return env;
}

/**
 * Run `bin args…` (execFile: an argv array, no shell). → stdout, or throws a GhError.
 * `opts`: `{bin = "gh", env, timeoutMs, maxBuffer = MAX_OUTPUT, node, repo}`.
 */
export function runGh(args, opts) {
  const timeoutMs = opts.timeoutMs ?? 15_000;
  return new Promise((resolve, reject) => {
    execFile(
      opts.bin ?? "gh",
      args,
      { env: opts.env ?? process.env, timeout: timeoutMs, killSignal: "SIGKILL", maxBuffer: opts.maxBuffer ?? MAX_OUTPUT, windowsHide: true, encoding: "utf8" },
      (e, stdout, stderr) => {
        if (e) reject(classify(e, stderr, { node: opts.node, repo: opts.repo, timeoutMs }));
        else resolve(stdout);
      },
    );
  });
}

/** `gh api rate_limit` → when the GraphQL limit resets (ms since epoch), or undefined. */
export async function rateReset(opts) {
  try {
    const out = await runGh(["api", "rate_limit"], { ...opts, timeoutMs: Math.min(opts.timeoutMs ?? 5_000, 5_000), maxBuffer: 64 * 1024 });
    const v = JSON.parse(out);
    const r = v?.resources?.graphql?.reset ?? v?.rate?.reset;
    return Number.isFinite(r) && r > 0 ? r * 1000 : undefined;
  } catch {
    return undefined;
  }
}

/** One repo's rows (throws GhError). A rate limit asks gh when it resets and says so. */
export async function listRepo(repo, p, opts) {
  let args;
  try {
    args = ghArgs(repo, p);
  } catch (e) {
    throw new GhError("invalid_repo", `${JSON.stringify(String(repo)).slice(0, 80)} is not a repo name (want owner/name).`);
  }
  try {
    return parseList(repo, await runGh(args, { ...opts, repo }));
  } catch (e) {
    if (e instanceof GhError && e.code === "rate_limited") {
      const reset = await rateReset(opts);
      if (reset !== undefined) {
        e.reset_ms = reset;
        e.message = `GitHub's API rate limit is used up for ${opts.node || "this machine"}'s gh account; it resets at ${new Date(reset).toISOString()}.`;
      }
    }
    throw e;
  }
}

// ------------------------------------------------------------------ cache

/**
 * Per-key results for `ttlMs` (rows and errors alike: a logged-out gh is not asked again every
 * poll), with one load in flight per key: the status item and the panel share it. A rate-limit
 * error is kept until its reset when that is later. `refresh` loads again (still one at a time).
 */
export class Cache {
  constructor(ttlMs, now = Date.now) {
    this.ttlMs = ttlMs;
    this.now = now;
    this.map = new Map();
    this.inflight = new Map();
    this.loads = 0;
  }

  /** → `{value | error, at, cached}`. */
  async get(key, load, refresh = false) {
    const hit = this.map.get(key);
    if (hit && !refresh && this.now() < hit.until) return { ...hit, cached: true };
    const running = this.inflight.get(key);
    if (running) return { ...(await running), cached: true };
    const p = (async () => {
      this.loads += 1;
      const at = this.now();
      let entry;
      try {
        entry = { value: await load(), at };
      } catch (e) {
        entry = { error: e, at };
      }
      let until = at + this.ttlMs;
      if (entry.error && Number.isFinite(entry.error.reset_ms)) until = Math.max(until, entry.error.reset_ms);
      entry.until = until;
      if (this.ttlMs > 0 || entry.error?.reset_ms) this.map.set(key, entry);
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

/** The cache key of one repo's list. */
export function cacheKey(repo, p) {
  return `${repo}\0${p.state}\0${p.author}\0${p.limit}`;
}

/** Run `fn` over `items`, at most `n` at a time, results in order. */
export async function pool(items, n, fn) {
  const out = new Array(items.length);
  let i = 0;
  const work = async () => {
    while (i < items.length) {
      const k = i++;
      out[k] = await fn(items[k], k);
    }
  };
  await Promise.all(Array.from({ length: Math.min(n, items.length) }, work));
  return out;
}

/**
 * `prs.list`: every repo through the cache; one bad repo is its own error row, the rest still
 * answer. → `{node, now, state, repos, rows, errors, cached}`.
 */
export async function list(p, ctx) {
  const results = await pool(p.repos, CONCURRENCY, (repo) =>
    ctx.cache.get(cacheKey(repo, p), () => listRepo(repo, p, ctx.run), p.refresh).then((r) => ({ repo, ...r })),
  );
  const rows = [];
  const errors = [];
  let cached = 0;
  for (const r of results) {
    if (r.cached) cached += 1;
    if (r.error) errors.push(r.error instanceof GhError ? r.error.row(r.repo) : { repo: r.repo, code: "gh_failed", message: String(r.error?.message ?? r.error) });
    else rows.push(...r.value);
  }
  return { node: ctx.run.node ?? "", now: ctx.now ? ctx.now() : Date.now(), state: p.state, repos: p.repos, rows, errors, cached };
}

const ERROR_TEXT = {
  gh_missing: "gh missing",
  gh_auth: "gh not logged in",
  rate_limited: "rate limited",
  repo_not_found: "repo not found",
  timeout: "gh timed out",
  too_large: "too many PRs",
  invalid_repo: "bad repo name",
  gh_failed: "gh failed",
};

/**
 * The status item's text from a `list` reply: `"4 open · 1 failing"`, `"0 open"`,
 * `"4 open · 1 failing · 1 repo error"`; every repo failing the same way → that way
 * (`"gh not logged in on ghbox"`); no repos → `"no repos configured"`.
 */
export function summaryText(r, node = "") {
  if (!r.repos || r.repos.length === 0) return "no repos configured";
  const errs = r.errors || [];
  if (r.rows.length === 0 && errs.length > 0 && errs.length === r.repos.length && errs.every((e) => e.code === errs[0].code)) {
    const t = ERROR_TEXT[errs[0].code] || "gh failed";
    return errs[0].code === "gh_auth" || errs[0].code === "gh_missing" ? `${t}${node ? ` on ${node}` : ""}` : t;
  }
  const word = r.state === "all" ? "PRs" : r.state;
  const parts = [`${r.rows.length} ${word}`];
  const failing = r.rows.filter((x) => x.checks === "fail").length;
  if (failing) parts.push(`${failing} failing`);
  if (errs.length) parts.push(`${errs.length} repo ${errs.length === 1 ? "error" : "errors"}`);
  return parts.join(" · ");
}
