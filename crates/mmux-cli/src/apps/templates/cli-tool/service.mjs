// {{name}} role `{{role}}`: runs the tool on this machine and serves the result on the bus.
//   {{name}}.list    {targets?, refresh?} → {node, targets, items, errors}
//   {{name}}.summary {}                  → "3 ok · 1 failed"
// Never log the tool's output (it may hold secrets): codes and counts only.
import { App, RpcError } from "./vendor/mmux-app-sdk.mjs";
import { BadRequest, Cache, listParams, run, settings, summaryText, toolEnv } from "./lib.mjs";

const app = new App();
await app.ready();
const cfg = settings(app.config);
const cache = new Cache(cfg.cacheMs);
const ctx = { cache, run: { bin: cfg.bin, env: toolEnv(process.env), timeoutMs: cfg.timeoutMs, node: app.node } };

async function list(data) {
  let p;
  try {
    p = listParams(data, cfg.targets);
  } catch (e) {
    if (e instanceof BadRequest) throw RpcError.of("invalid_params", e.message);
    throw e;
  }
  const r = await run(p, ctx);
  if (r.errors.length) console.log(`{{name}}.list: ${r.errors.length} of ${r.targets.length} failed: ${r.errors.map((e) => e.code).join(", ")}`);
  return r;
}

await app.serve("{{name}}.list", (m) => list(m.data));
await app.serve("{{name}}.summary", async () => summaryText(await list({})));
console.log(`{{role}} serving {{name}}.* on ${app.node}: ${cfg.bin}, ${cfg.targets.length} targets`);
await app.run();
