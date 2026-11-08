# gh-prs: third reference app — list pull requests via the `gh` CLI on the machine where gh is logged in; scaffold template `--template cli-tool`
Owns: `apps/gh-prs/**`, `crates/mmux-cli/src/apps/templates/cli-tool/**`, `crates/mmux-cli/tests/scaffold_cli_tool.rs`
Deps: f52-agents-ui-cli

Why: the user asked how to build "a mini app to list PRs via the gh CLI". The answer is the role-runs-the-tool model: the role is placed on the machine whose CLI is authenticated, runs the tool itself (`execFile`, never a shell string) and serves the result on the bus; panels, status items and other machines (§18 `machine(n)`) ask that role. This bead makes that pattern a tested reference app and a scaffold template so it's the obvious path.

Goal:
1. `apps/gh-prs` (TS, vendored SDK from sdk/app-ts/dist/index.js like beads-fleet/fleet-health, README with sha256):
   - role `prs`: `place = { count = 1, prefer = ["label:gh"] }`; serves `prs.list` `{repos?, state?: open|closed|merged|all, author?, limit?}` → rows `{repo, number, title, author, isDraft, reviewDecision, checks: pass|fail|pending|none, updatedAt, url}`; and `prs.summary` for the status item ("4 open · 1 failing"). Runs `gh pr list -R <repo> --json … --limit n` via execFile with an argv array, a timeout (config, default 15 s), max output size, a per-repo cache (config `cache_s`, default 30 s) so the status item and panel don't hammer GitHub, and repo names validated (`^[\w.-]+/[\w.-]+$`) before reaching argv.
   - Errors are typed and actionable: `gh_missing` (not on PATH), `gh_auth` ("run `gh auth login` on <node>"), `rate_limited` (with reset time), `repo_not_found`, `timeout` — one bad repo doesn't fail the others (per-repo error rows).
   - Optional `prs.open {repo, number}` signal → opens the URL on the Mac (via the existing app UI open-url path if one exists; otherwise skip and note it).
   - Web panel: table grouped by repo, filters (state, author, draft hidden), check-status dots, relative times, Refresh, empty/error states that tell the user what to do; follows the existing panel theme bridge (fleet-health web/ as reference).
   - `[ui] status` = prs.summary every 60 s.
   - Manifest: config `repos`, `cache_s`, `timeout_s`; only the grants it needs (none beyond defaults if possible — say which); `[talk]` mac → prs only.
   - Token: uses the machine's own `gh` auth; optionally `GH_TOKEN` from fleet app secrets (f46) when configured — never logged, never sent on the bus.
2. Scaffold: `mmux apps new <name> --template cli-tool` produces this shape generically (one role wrapping a CLI with execFile, cache, typed errors, a panel stub, a test with a fake CLI on PATH). Existing templates unchanged.
3. docs/apps.md: a short "Wrapping a CLI tool (gh, kubectl, bd…)" section pointing at gh-prs, stating the rule: run tools inside the role on the machine that has the credentials; argv arrays, never shell strings. Mark the section `<!-- f61 -->`.

Tests (NEVER run the real `gh` — it uses the user's GitHub account; a fake `gh` script on PATH in a temp dir that returns canned JSON / auth errors / rate limits / slow responses):
- node unit tests for parsing, check-status rollup, summary text, repo validation, cache, error mapping.
- a fakefleet test (like fleet-health's test crate) that installs gh-prs on a 3-node fake fleet, places `prs` on the node labeled `gh`, and asserts: panel request from mac gets rows; status summary text; per-repo error row when one repo fails auth; cache hit (fake gh call count); timeout → `timeout` error not a hang; a remote request via §18 from another node works; a node without the label never runs gh.
- scaffold test: `mmux apps new x --template cli-tool` → the generated app's own test passes.
- Break: remove repo validation → the injection test (repo `a/b;rm -rf x` or `--help`) fails. Restore.

Prove: all of the above green 3× with --retries 0; clippy -D warnings on any Rust; 0 leftovers. CARGO_TARGET_DIR=/Users/calvin/projects/mmux-targets/f61.
