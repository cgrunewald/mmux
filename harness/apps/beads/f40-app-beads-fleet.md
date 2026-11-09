# beads-fleet (E3 reference app): the design's server/worker app — a queue of beads claimed by workers on any machine
Owns: `apps/beads-fleet/`
Deps: f19-state-glue, f32-sdk-ts, f38-fakefleet

Contract: CONTRACTS §0 planner 9 (own TS service on the app queue, `bd` optional), §8.2 (queue), §7.4, §6.4 (keys), §12; the design's worker code verbatim (`harness/apps/design.html`, "The worker's code is the same in both").

Goal: the app the six traces run.
1. `app.toml`: roles `server` (`place = "label:beads-hub"` with fallback `any`, `queue = "work"`, `serve = ["beads.claim","beads.heartbeat","beads.done","beads.list","beads.add"]`, `failover = "none"`) and `worker` (`place = "label:worker"`, `count = "every"`, grants `pane.spawn`, `agents.wait`); `[talk]` worker → server those topics; `[network] needs = ["request"]`; `[ui]` status (`5 ready · 2 claimed · 14 done`), panel `board`, command `beads: add bead`, badges (`pane` running a bead → `bd-12`).
2. `server.mjs`: thin wrapper over the app queue (`beads.claim` → `queue.claim` + the bead body; `heartbeat`, `done` → ack with result; `add`; `list`); when `bd` is on PATH and `config.import_bd = true`, imports `bd ready --json` items on start (idempotent by bead id key). No other state.
3. `worker.mjs`: **the design's worker code as written** (request with key, `keepAlive`, `panes.spawn` with the agent command from config, `agents.waitDone`, `beads.done`), `config.agent_cmd` default `claude -p "$BEAD"`; tests use `sh -c 'echo done'`.
4. `web/` board panel (columns ready / claimed / done, live via `subscribe`), `vendor/mmux-app-sdk.mjs` (f32's dist, sha in README), README (install from folder and from `git+…#sha`).

Prove: `apps/beads-fleet/test/run.sh` (same out-of-workspace crate pattern as f39 — `apps/beads-fleet/test/Cargo.toml`, `CARGO_TARGET_DIR=$REPO/target` — temp HOME/XDG): install on the design topology; add 20 beads; workers on devbox-7, omarchy, atlas finish all 20, each exactly once (server `beads.list` done = 20; workers' `seen.jsonl` has no bead twice); kill one worker mid-bead → after the lease the bead is reclaimed and finished once; `node --test apps/beads-fleet/test/*.test.mjs`; `diff` between `worker.mjs`'s main loop and the design snippet (script `test/design-diff.sh` extracts both and compares, whitespace-insensitive). Break: claim without a lease (`queue.list` + pick first); the "each exactly once" assertion must fail under 3 workers. Restore.

Done: green; close reason has the run time for 20 beads.
