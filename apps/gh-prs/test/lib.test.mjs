// gh-prs lib.mjs: parsing, the check rollup, the status text, repo validation, the cache, error
// mapping and the gh runner. Every run uses test/fake-gh.sh by absolute path (or a PATH holding
// nothing at all for gh_missing): the real `gh` never runs here.
import assert from "node:assert/strict";
import { mkdtempSync, readFileSync, rmSync, writeFileSync, existsSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, dirname } from "node:path";
import { fileURLToPath } from "node:url";
import { after, test } from "node:test";
import {
  Cache,
  CODES,
  classify,
  GhError,
  ghArgs,
  ghEnv,
  list,
  listParams,
  listRepo,
  parseList,
  redact,
  repoList,
  rollup,
  runGh,
  settings,
  summaryText,
  toRow,
  validRepo,
} from "../lib.mjs";

const here = dirname(fileURLToPath(import.meta.url));
const FAKE = join(here, "fake-gh.sh");
const tmp = mkdtempSync(join(tmpdir(), "ghprs-"));
const LOG = join(tmp, "calls.log");
const EMPTY = mkdtempSync(join(tmpdir(), "ghprs-nopath-"));
after(() => {
  rmSync(tmp, { recursive: true, force: true });
  rmSync(EMPTY, { recursive: true, force: true });
});

/** The runner's options: the fake by absolute path, its log and fixtures, nothing of the real env. */
function fake(extra = {}) {
  const env = ghEnv({ PATH: "/usr/bin:/bin", MMUX_NODE: "ghbox", MMUX_APP_SOCKET: "/tmp/x.sock", FAKE_GH_LOG: LOG, FAKE_GH_DIR: join(here, "fixtures") }, extra.token);
  return { bin: FAKE, env, timeoutMs: extra.timeoutMs ?? 30_000, node: "ghbox", ...(extra.maxBuffer ? { maxBuffer: extra.maxBuffer } : {}) };
}
const calls = () => (existsSync(LOG) ? readFileSync(LOG, "utf8").split("\n").filter(Boolean) : []);
const reset = () => writeFileSync(LOG, "");
const P = (o = {}) => listParams(o, ["acme/web", "acme/api"]);

test("repo validation: owner/name only; injection and flags never reach argv", () => {
  for (const ok of ["acme/web", "a-b/c.d", "x_y/z-9", "o/.github"]) assert.equal(validRepo(ok), true, ok);
  for (const bad of ["a/b;rm -rf x", "--help", "-R/x", "a/-x", "acme", "a/b/c", "a b/c", "a/b c", "$(id)/x", "a/`id`", "../x", "a/..", "./x", "", "a/b\n", 7, null]) {
    assert.equal(validRepo(bad), false, JSON.stringify(bad));
    assert.throws(() => ghArgs(bad, P()), /not a repo name/, JSON.stringify(bad));
  }
  assert.deepEqual(ghArgs("acme/web", P({ author: "octocat", state: "all", limit: 5 })), [
    "pr", "list", "-R", "acme/web", "--state", "all", "--limit", "5",
    "--json", "number,title,author,isDraft,reviewDecision,statusCheckRollup,updatedAt,url", "--author", "octocat",
  ]);
});

test("injection: a bad repo is its own invalid_repo row and gh never runs for it", async () => {
  reset();
  const cache = new Cache(30_000);
  const r = await list(P({ repos: ["a/b;rm -rf x", "--help", "acme/web"] }), { cache, run: fake() });
  assert.deepEqual(r.errors.map((e) => [e.repo, e.code]), [["a/b;rm -rf x", "invalid_repo"], ["--help", "invalid_repo"]]);
  assert.equal(r.rows.length, 3, "acme/web still answers");
  const c = calls();
  assert.equal(c.length, 1, `gh ran only for acme/web: ${c.join(" | ")}`);
  assert.match(c[0], /-R acme\/web /);
});

test("request params: defaults, state, author, limit; repos as list or string", () => {
  assert.deepEqual(P(), { repos: ["acme/web", "acme/api"], state: "open", author: "", limit: 30, refresh: false });
  assert.deepEqual(listParams({ repos: "a/b, c/d  a/b", state: "merged", author: "@me", limit: 100, refresh: true }), { repos: ["a/b", "c/d"], state: "merged", author: "@me", limit: 100, refresh: true });
  assert.deepEqual(listParams(null, ["x/y"]).repos, ["x/y"]);
  assert.deepEqual(listParams({ repos: [] }, ["x/y"]).repos, [], "an explicit empty list is empty");
  assert.throws(() => listParams({ state: "draft" }), /state must be/);
  assert.throws(() => listParams({ author: "--help" }), /author must be/);
  assert.throws(() => listParams({ author: "a b" }), /author must be/);
  assert.throws(() => listParams({ limit: 0 }), /limit/);
  assert.throws(() => listParams({ limit: 101 }), /limit/);
  assert.throws(() => listParams({ limit: "5; rm" }), /limit/);
  assert.throws(() => listParams({ repos: Array.from({ length: 21 }, (_, i) => `a/r${i}`) }), /at most 20/);
  assert.deepEqual(repoList(["a/b", " a/b ", "", 3]), ["a/b"]);
});

test("config: repos string, cache_s, timeout_s, token_secret", () => {
  assert.deepEqual(settings({ repos: "acme/web acme/api", cache_s: 0, timeout_s: 2, token_secret: " GH_TOKEN " }), { repos: ["acme/web", "acme/api"], cacheMs: 0, timeoutMs: 2000, tokenSecret: "GH_TOKEN" });
  assert.deepEqual(settings({}), { repos: [], cacheMs: 30_000, timeoutMs: 15_000, tokenSecret: "" });
  assert.equal(settings({ timeout_s: 0 }).timeoutMs, 15_000, "timeout below 1 s → default");
});

test("check rollup: any failure wins, then running, then pass; nothing → none", () => {
  const run = (status, conclusion) => ({ __typename: "CheckRun", status, conclusion });
  const ctx = (state) => ({ __typename: "StatusContext", state });
  assert.equal(rollup(undefined), "none");
  assert.equal(rollup([]), "none");
  assert.equal(rollup([run("COMPLETED", "SUCCESS"), ctx("SUCCESS")]), "pass");
  assert.equal(rollup([run("COMPLETED", "SKIPPED"), run("COMPLETED", "NEUTRAL")]), "pass");
  assert.equal(rollup([run("COMPLETED", "SUCCESS"), run("IN_PROGRESS", "")]), "pending");
  assert.equal(rollup([run("QUEUED", ""), run("COMPLETED", "FAILURE")]), "fail");
  assert.equal(rollup([ctx("PENDING"), ctx("SUCCESS")]), "pending");
  assert.equal(rollup([ctx("ERROR")]), "fail");
  for (const c of ["TIMED_OUT", "CANCELLED", "ACTION_REQUIRED", "STARTUP_FAILURE"]) assert.equal(rollup([run("COMPLETED", c)]), "fail", c);
  assert.equal(rollup([{ weird: true }]), "none");
});

test("parsing gh's JSON into rows", () => {
  const rows = parseList("acme/web", readFileSync(join(here, "fixtures/web.json"), "utf8"));
  assert.deepEqual(rows[0], { repo: "acme/web", number: 412, title: "Cache the PR list per repo", author: "octocat", isDraft: false, reviewDecision: "APPROVED", checks: "pass", updatedAt: "2026-12-08T15:00:00Z", url: "https://github.com/acme/web/pull/412" });
  assert.deepEqual(rows.map((r) => [r.number, r.checks, r.isDraft, r.reviewDecision]), [[412, "pass", false, "APPROVED"], [409, "fail", false, "CHANGES_REQUESTED"], [415, "pending", true, null]]);
  assert.equal(toRow("a/b", { title: "x".repeat(400), url: "javascript:alert(1)" }).title.length, 300);
  assert.equal(toRow("a/b", { url: "javascript:alert(1)" }).url, null, "only https URLs");
  assert.throws(() => parseList("a/b", "not json"), (e) => e instanceof GhError && e.code === "gh_failed");
  assert.throws(() => parseList("a/b", "{}"), (e) => e instanceof GhError && e.code === "gh_failed");
});

test("status text", () => {
  const row = (checks, repo = "acme/web") => ({ repo, checks });
  const r = (rows, errors = [], repos = ["acme/web", "acme/api"], state = "open") => ({ rows, errors, repos, state });
  assert.equal(summaryText(r([row("pass"), row("fail"), row("pending"), row("none")])), "4 open · 1 failing");
  assert.equal(summaryText(r([])), "0 open");
  assert.equal(summaryText(r([row("pass")], [{ repo: "acme/api", code: "gh_auth" }])), "1 open · 1 repo error");
  assert.equal(summaryText(r([], [{ code: "gh_auth" }, { code: "gh_auth" }]), "ghbox"), "gh not logged in on ghbox");
  assert.equal(summaryText(r([], [{ code: "rate_limited" }, { code: "rate_limited" }])), "rate limited");
  assert.equal(summaryText(r([], [{ code: "timeout" }, { code: "gh_auth" }])), "0 open · 2 repo errors");
  assert.equal(summaryText(r([], [], [])), "no repos configured");
  assert.equal(summaryText(r([row("pass")], [], ["a/b"], "all")), "1 PRs");
});

test("cache: one gh run per repo within cache_s; concurrent asks share it; refresh and expiry run again", async () => {
  let now = 1_000;
  const cache = new Cache(30_000, () => now);
  let runs = 0;
  const load = async () => {
    runs += 1;
    await new Promise((r) => setTimeout(r, 20));
    return [runs];
  };
  const [a, b] = await Promise.all([cache.get("k", load), cache.get("k", load)]);
  assert.equal(runs, 1, "two at once: one run");
  assert.deepEqual([a.value, a.cached, b.cached], [[1], false, true]);
  now += 29_999;
  assert.deepEqual((await cache.get("k", load)).value, [1]);
  assert.equal(runs, 1, "within cache_s");
  assert.deepEqual((await cache.get("k", load, true)).value, [2], "refresh runs again");
  now += 30_000;
  assert.deepEqual((await cache.get("k", load)).value, [3], "expired");
  assert.equal(cache.loads, 3);
  // errors are cached too (a logged-out gh is not asked every poll); a rate limit until its reset
  const fail = async () => {
    runs += 1;
    throw new GhError("rate_limited", "x", { reset_ms: now + 120_000 });
  };
  runs = 0;
  await cache.get("e", fail);
  now += 60_000;
  const e = await cache.get("e", fail);
  assert.equal(runs, 1);
  assert.equal(e.error.code, "rate_limited");
  now += 61_000;
  await cache.get("e", fail);
  assert.equal(runs, 2, "after the reset");
  // cache_s = 0: every ask runs (concurrent ones still share)
  const zero = new Cache(0, () => now);
  runs = 0;
  await zero.get("k", load);
  await zero.get("k", load);
  assert.equal(runs, 2);
});

test("cache through list(): the fake gh runs once per repo for list + summary, again on refresh", async () => {
  reset();
  const cache = new Cache(30_000);
  const run = fake();
  const a = await list(P(), { cache, run });
  const b = await list(P(), { cache, run });
  assert.equal(calls().length, 2, "web + api once");
  assert.equal(a.cached, 0);
  assert.equal(b.cached, 2);
  assert.equal(summaryText(b), "4 open · 1 failing");
  await list(P({ refresh: true }), { cache, run });
  assert.equal(calls().length, 4);
  await list(P({ author: "octocat" }), { cache, run });
  assert.equal(calls().length, 6, "another filter is another key");
});

test("error mapping: execFile errors and gh's stderr → typed, actionable errors", () => {
  const ctx = { node: "ghbox", repo: "acme/x", timeoutMs: 15_000 };
  const c = (e, s) => classify(e, s, ctx);
  assert.equal(c({ code: "ENOENT" }, "").code, "gh_missing");
  assert.match(c({ code: "ENOENT" }, "").message, /not installed on ghbox.*gh auth login/);
  assert.equal(c({ killed: true, signal: "SIGKILL" }, "").code, "timeout");
  assert.match(c({ killed: true }, "").message, /within 15 s/);
  assert.equal(c({ code: "ERR_CHILD_PROCESS_STDIO_MAXBUFFER" }, "").code, "too_large");
  assert.equal(c({ code: 4 }, "To get started with GitHub CLI, please run:  gh auth login").code, "gh_auth");
  assert.match(c({ code: 1 }, "HTTP 401: Bad credentials").message, /run `gh auth login` on ghbox/);
  assert.equal(c({ code: 1 }, "HTTP 403: API rate limit exceeded for 1.2.3.4").code, "rate_limited");
  assert.equal(c({ code: 1 }, "GraphQL: Could not resolve to a Repository with the name 'acme/x'.").code, "repo_not_found");
  const other = c({ code: 1 }, "\nboom with ghp_abcdefghijklmnop1234 inside\nmore");
  assert.equal(other.code, "gh_failed");
  assert.equal(other.message, "gh failed for acme/x (exit 1): boom with [redacted] inside");
  assert.equal(redact("github_pat_11ABCDEFG0123456789_xyz"), "[redacted]");
  for (const code of ["gh_missing", "gh_auth", "rate_limited", "repo_not_found", "timeout"]) assert.ok(CODES.includes(code));
});

test("the runner against the fake gh: auth, not found, rate limit with reset, timeout, too large", async () => {
  reset();
  const run = fake();
  const err = async (repo, opts = run) => {
    try {
      await listRepo(repo, P(), opts);
    } catch (e) {
      return e;
    }
    assert.fail(`${repo}: no error`);
  };
  assert.equal((await listRepo("acme/api", P(), run))[0].number, 77);
  const auth = await err("acme/locked");
  assert.deepEqual([auth.code, auth.message], ["gh_auth", "gh is not logged in on ghbox: run `gh auth login` on ghbox."]);
  assert.equal((await err("acme/gone")).code, "repo_not_found");
  const lim = await err("acme/limited");
  assert.equal(lim.code, "rate_limited");
  assert.equal(lim.reset_ms, 1765300000 * 1000, "graphql reset from gh api rate_limit");
  assert.match(lim.message, /resets at 2025-12-09T/);
  assert.deepEqual(lim.row("acme/limited"), { repo: "acme/limited", code: "rate_limited", message: lim.message, reset_ms: 1765300000000 });
  const t0 = Date.now();
  const slow = await err("acme/slow", fake({ timeoutMs: 300 }));
  assert.equal(slow.code, "timeout");
  assert.ok(Date.now() - t0 < 20_000, `killed at the timeout, not after sleep 30 (${Date.now() - t0} ms)`);
  assert.equal((await err("acme/huge", fake({ maxBuffer: 1000 }))).code, "too_large");
  const unknown = await err("acme/other");
  assert.equal(unknown.code, "gh_failed");
  assert.doesNotMatch(unknown.message, /ghp_/, "token-shaped text redacted");
});

test("gh_missing: gh is not on PATH", async () => {
  const e = await runGh(["pr", "list"], { bin: "gh", env: { PATH: EMPTY }, timeoutMs: 30_000, node: "ghbox", repo: "acme/web" }).then(
    () => assert.fail("ran something"),
    (e) => e,
  );
  assert.equal(e.code, "gh_missing");
});

test("one bad repo does not fail the others; the token goes to gh as GH_TOKEN, never elsewhere", async () => {
  reset();
  const cache = new Cache(30_000);
  const run = fake({ token: "s3cret-token-f61" });
  assert.equal(run.env.MMUX_APP_SOCKET, undefined, "gh gets no app socket");
  const r = await list(P({ repos: ["acme/web", "acme/locked", "acme/gone", "acme/api"] }), { cache, run });
  assert.equal(r.rows.length, 4);
  assert.deepEqual(r.errors.map((e) => [e.repo, e.code]), [["acme/locked", "gh_auth"], ["acme/gone", "repo_not_found"]]);
  assert.equal(r.node, "ghbox");
  assert.ok(calls().every((l) => l.includes("token=yes")), "every run had GH_TOKEN");
  assert.doesNotMatch(JSON.stringify(r), /s3cret-token-f61/);
  assert.equal(ghEnv({ PATH: "/bin" }, "").GH_TOKEN, undefined, "no secret → the machine's own gh auth");
});
