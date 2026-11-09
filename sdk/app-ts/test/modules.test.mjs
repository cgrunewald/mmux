// f51: the SDK loads module by module as well as from the single-file dist. tsc's per-module output (what
// crates/mmux-fakefleet/tests/fakefleet.rs vendors) must import in any entry order without an ESM cycle
// (`Cannot access 'RpcError' before initialization`), and every entry point (index, remote, agents, the
// package subpaths) shares one RpcError class, so `instanceof` holds across them.
import { test } from "node:test";
import assert from "node:assert/strict";
import * as fs from "node:fs";
import * as path from "node:path";
import * as os from "node:os";
import { execFileSync } from "node:child_process";
import { fileURLToPath, pathToFileURL } from "node:url";

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");
const tsc = path.join(root, "node_modules/typescript/bin/tsc");

/** Import `entry` in a fresh node process (module cache per process) and report what it exports. */
function load(dir, entries, check) {
  const code = `
    const mods = {};
    for (const e of ${JSON.stringify(entries)}) mods[e] = await import(${JSON.stringify(pathToFileURL(dir).href + "/")} + e);
    ${check}
  `;
  return execFileSync(process.execPath, ["--input-type=module", "-e", code], { encoding: "utf8", stdio: ["ignore", "pipe", "pipe"] });
}

test("per-module tsc output: index / remote / agents each import first, no cycle", { skip: !fs.existsSync(tsc) }, () => {
  const out = fs.mkdtempSync(path.join(os.tmpdir(), "msdkmod"));
  try {
    execFileSync(process.execPath, [tsc, "-p", root, "--outDir", out, "--declaration", "false"], { stdio: "pipe" });
    for (const first of ["index.js", "remote.js", "agents.js"]) {
      const r = load(out, [first], `console.log(Object.keys(mods[${JSON.stringify(first)}]).length)`);
      assert.ok(Number(r) > 0, `${first} loads`);
    }
    const r = load(
      out,
      ["agents.js", "remote.js", "index.js"],
      `const { RpcError, App, AgentsApi, HumanHasControl, Machine, GrantMissingOnTarget } = mods["index.js"];
       const e = new mods["agents.js"].HumanHasControl(null, RpcError.of("busy", "x", "human_has_control"), async () => 1);
       console.log([typeof App, typeof AgentsApi, typeof Machine, e instanceof RpcError, e instanceof HumanHasControl,
         mods["remote.js"].RemoteError === mods["index.js"].RemoteError, typeof GrantMissingOnTarget].join(","));`,
    );
    assert.equal(r.trim(), "function,function,function,true,true,true,function");
  } finally {
    fs.rmSync(out, { recursive: true, force: true });
  }
});

test("dist and the package subpaths share one RpcError (instanceof across entry points)", () => {
  const dist = path.join(root, "dist");
  const r = load(
    dist,
    ["index.js", "remote.js", "agents.js"],
    `const i = mods["index.js"], r = mods["remote.js"], a = mods["agents.js"];
     const err = a.RpcError.of("busy", "x");
     console.log([err instanceof i.RpcError, err instanceof r.RpcError, i.App === a.App, i.Machine === r.Machine, i.AgentsApi === a.AgentsApi].join(","));`,
  );
  assert.equal(r.trim(), "true,true,true,true,true");
  const pkg = JSON.parse(fs.readFileSync(path.join(root, "package.json"), "utf8"));
  for (const [sub, e] of Object.entries(pkg.exports)) assert.ok(fs.existsSync(path.join(root, e.import)), `${sub} → ${e.import}`);
});
