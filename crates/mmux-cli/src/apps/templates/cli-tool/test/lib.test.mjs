// {{name}} lib.mjs against a fake tool on PATH (a sh script in a temp dir): never the real tool.
//   node --test test/*.test.mjs
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { chmodSync, existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { after, test } from "node:test";
import { Cache, classify, listParams, run, settings, summaryText, toolArgs, toolEnv, validTarget } from "../lib.mjs";

const cfg = settings({ targets: "ok, locked" });
const dir = mkdtempSync(join(tmpdir(), "{{name}}-test-"));
const LOG = join(dir, "calls.log");
const EMPTY = mkdtempSync(join(tmpdir(), "{{name}}-nopath-"));
after(() => {
  rmSync(dir, { recursive: true, force: true });
  rmSync(EMPTY, { recursive: true, force: true });
});
// the fake tool: logs its argv, answers by target (the last argument)
writeFileSync(
  join(dir, cfg.bin),
  `#!/bin/sh
echo "$*" >> "${LOG}"
for t in "$@"; do last="$t"; done
case "$last" in
  ok) echo '{"items": 3}' ;;
  locked) echo "error: please log in first" >&2; exit 1 ;;
  slow) exec sleep 30 ;;
  *) printf 'one\\ntwo\\n' ;;
esac
`,
);
chmodSync(join(dir, cfg.bin), 0o755);
// warm up: the first exec of a new file can stall on macOS under load (its assessment); not timed
spawnSync(join(dir, cfg.bin), ["warm-up"], { env: { PATH: "/usr/bin:/bin" } });
writeFileSync(LOG, "");
const PATH = `${dir}:/usr/bin:/bin`;
const ctx = (o = {}) => ({ cache: new Cache(30_000), run: { bin: cfg.bin, env: toolEnv({ PATH, MMUX_APP_SOCKET: "/tmp/x" }), timeoutMs: o.timeoutMs ?? 30_000, node: "box" } });
const calls = () => (existsSync(LOG) ? readFileSync(LOG, "utf8").split("\n").filter(Boolean) : []);
const reset = () => writeFileSync(LOG, "");

test("targets are validated before argv: injection and flags never run", async () => {
  for (const bad of ["x;rm -rf y", "--help", "-v", "a b", "$(id)", "../x", ""]) {
    assert.equal(validTarget(bad), false, bad);
    assert.throws(() => toolArgs(bad));
  }
  reset();
  const r = await run(listParams({ targets: ["x;rm -rf y", "--help", "ok"] }), ctx());
  assert.deepEqual(r.errors.map((e) => [e.target, e.code]), [["x;rm -rf y", "invalid_target"], ["--help", "invalid_target"]]);
  assert.deepEqual(calls(), ["list --json ok"], "the tool ran only for the valid target");
});

test("a run: parsed output, per-target errors, cache", async () => {
  reset();
  const c = ctx();
  const r = await run(listParams({}, cfg.targets), c);
  assert.deepEqual(r.items, [{ target: "ok", value: { items: 3 } }]);
  assert.deepEqual(r.errors.map((e) => e.code), ["tool_auth"]);
  assert.match(r.errors[0].message, /not logged in on box/);
  assert.equal(summaryText(r), "1 ok · 1 failed");
  await run(listParams({}, cfg.targets), c);
  assert.equal(calls().length, 2, "second ask comes from the cache");
  await run(listParams({ refresh: true }, cfg.targets), c);
  assert.equal(calls().length, 4, "refresh runs again");
  assert.deepEqual((await run(listParams({ targets: ["lines"] }), c)).items[0].value, ["one", "two"]);
  assert.equal(c.run.env.MMUX_APP_SOCKET, undefined, "the tool gets no app socket");
});

test("timeout kills the tool; missing tool; error mapping", async () => {
  const t0 = Date.now();
  const r = await run(listParams({ targets: ["slow"] }), ctx({ timeoutMs: 300 }));
  assert.equal(r.errors[0].code, "timeout");
  assert.ok(Date.now() - t0 < 25_000, "not after sleep 30");
  const missing = ctx();
  missing.run.env = { PATH: EMPTY };
  assert.equal((await run(listParams({ targets: ["ok"] }), missing)).errors[0].code, "tool_missing");
  assert.equal(classify({ code: "ERR_CHILD_PROCESS_STDIO_MAXBUFFER" }, "", { bin: "x" }).code, "too_large");
  assert.equal(classify({ code: 2 }, "boom", { bin: "x" }).message, "x failed (exit 2)");
  assert.equal(summaryText({ targets: [], items: [], errors: [] }), "nothing configured");
});
