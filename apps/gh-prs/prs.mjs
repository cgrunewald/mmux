// gh-prs role `prs`: one machine, the one whose `gh` is logged in (`prefer = ["label:gh"]`). It
// runs `gh pr list` itself and serves the result on the bus; the Mac's panel and status item, and
// any other role on any machine, ask this role and never run gh themselves.
//
//   prs.list    {repos?, state?, author?, limit?, refresh?} → {node, now, state, repos, rows, errors, cached}
//   prs.summary {}                                          → "4 open · 1 failing"
//   prs.refresh {args, argv, context}                       → {text: "4 open · 1 failing"} (f63: the
//                                                             `gh-prs.refresh` command; gh runs again)
//
// gh runs through execFile with an argv array (never a shell string), a timeout and an output
// cap; repo names are validated before they reach argv; results are cached per repo for cache_s.
// The token is this machine's own `gh auth`, or the fleet secret named by token_secret: passed to
// gh as GH_TOKEN, never logged, never in a reply.
import { App, RpcError } from "./vendor/mmux-app-sdk.mjs";
import { BadRequest, Cache, ghEnv, list, listParams, settings, summaryText } from "./lib.mjs";

const app = new App();
await app.ready();
const cfg = settings(app.config);
const cache = new Cache(cfg.cacheMs);
const TOKEN_TTL_MS = 5 * 60_000;
let token = { value: "", until: 0 };
let tokenWarned = false;

/** The fleet secret's value (re-read every 5 min), or "" for this machine's own gh auth. */
async function ghToken() {
  if (!cfg.tokenSecret) return "";
  if (Date.now() < token.until) return token.value;
  try {
    const v = await app.secrets.get(cfg.tokenSecret);
    token = { value: typeof v === "string" ? v : "", until: Date.now() + TOKEN_TTL_MS };
    tokenWarned = false;
  } catch (e) {
    // the reason only (grant_missing, not_found…): never the value
    if (!tokenWarned) console.log(`token secret ${cfg.tokenSecret} unavailable (${e.kind ?? "error"}${e.reason ? ` ${e.reason}` : ""}); using ${app.node}'s own gh auth`);
    tokenWarned = true;
    token = { value: "", until: Date.now() + 30_000 };
  }
  return token.value;
}

async function run(data) {
  let p;
  try {
    p = listParams(data, cfg.repos);
  } catch (e) {
    if (e instanceof BadRequest) throw RpcError.of("invalid_params", e.message);
    throw e;
  }
  const env = ghEnv(process.env, await ghToken());
  const r = await list(p, { cache, run: { bin: "gh", env, timeoutMs: cfg.timeoutMs, node: app.node } });
  if (r.errors.length) console.log(`prs.list: ${r.repos.length} repos, ${r.errors.length} failed: ${r.errors.map((e) => `${e.repo} ${e.code}`).join(", ")}`);
  return r;
}

await app.serve("prs.list", (m) => run(m.data));
await app.serve("prs.summary", async () => summaryText(await run({}), app.node));
await app.serve("prs.refresh", async () => ({ text: summaryText(await run({ refresh: true }), app.node) })); // f63
console.log(`prs serving on ${app.node}: ${cfg.repos.length} repos, cache ${cfg.cacheMs / 1000} s, timeout ${cfg.timeoutMs / 1000} s${cfg.tokenSecret ? `, token from secret ${cfg.tokenSecret}` : ""}`);
await app.run();
