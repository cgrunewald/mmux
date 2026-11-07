# fleet-health (E2 reference app): every machine reports health; one aggregator role; a status item and a web panel
Owns: `apps/fleet-health/`
Deps: f32-sdk-ts, f38-fakefleet

Contract: CONTRACTS §0 settled (apps, roles, panels), §7.4 (TS SDK), §9.5 (placement `every`), §12.2 (panel bridge); design's "fleet-health" example. Load `diptych-design` for the panel.

Goal: a small, readable reference app that exercises `every` placement, signals, fleet KV and the UI contributions.
1. `app.toml`: roles `reporter` (`every = true`, `on = ["health.tick"]`) and `board` (one node, `kv = true`, `serve = ["health.get"]`, `failover = "control"`); `[talk]` reporter → board `health.report`; `[ui] status = { role = "board", topic = "health.summary", every = "30s" }`, `[ui] panels = [{ name = "board", file = "web/index.html" }]`, `[ui] notifications = ["health.alert"]`; no grants.
2. `reporter.mjs`: every 15 s reads cpu load, mem, disk free (node `os` + `fs.statfs`), signals `health.report` to `role:fleet-health/board` with a key per (node, minute).
3. `board.mjs`: stores the newest report per node in fleet KV (`node/<name>`), `health.get` → all rows, `health.summary` → `7 up · 1 stale` (stale = no report for 60 s), signals `health.alert` to `mac` when a node goes stale.
4. `web/index.html` + `board.js`: a table of nodes via `mmux.app.request('board','health.get')`, refresh every 5 s and on `mmux:theme`, no external assets, all four themes readable.
5. `vendor/mmux-app-sdk.mjs` = f32's `dist/index.js` copied (sha in README), README with install and dev commands.

Prove: `apps/fleet-health/test/run.sh` (bash, `set -euo pipefail`, temp HOME/XDG) runs `cargo run --manifest-path apps/fleet-health/test/Cargo.toml` — a tiny crate outside the workspace (`[workspace]` empty table) depending on `mmux-fakefleet` by path, built with `CARGO_TARGET_DIR=$REPO/target` to reuse the workspace build — which starts the design topology, installs the app, and asserts: a reporter on every node; the board holds 5 rows within 40 s (intervals shrunk via `[config]`); `health.summary` text; stopping one node's reporter → `1 stale` and exactly one `health.alert` at the Mac; `node --test apps/fleet-health/test/*.test.mjs` (pure functions: summary text, staleness). Break: drop the per-minute key (fresh key per send); the "one row per node, no duplicate alert" assertion must fail. Restore.

Done: green; the panel looked at in the VM via f43 (not here).
