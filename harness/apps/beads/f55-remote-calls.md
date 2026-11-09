# remote calls (§18): every app-socket method runs on any machine — one `mmux.call` bus sink with target-side grant checks, streams forwarded, SDK `machine()`/`machines()` in Rust + TS, CLI `--node/--all-nodes`
Owns: `crates/mmuxd/src/apps/remotecall.rs`, `crates/mmuxd/tests/apps_remotecall.rs`, `crates/mmux-app-sdk/src/remote.rs`, `sdk/app-ts/src/remote.ts`, `sdk/app-ts/test/remote.test.mjs`, `crates/mmux-fakefleet/tests/remote.rs`
Deps: f41-integration

Contract: CONTRACTS §18 (the principle — read it first), §6.7, §7.5, §9.4, §13, §14.

Goal:
1. Method table: give every app-socket method metadata `{grant: Option<Grant>, local_only: bool}` in one place (the appsock dispatch); mark local_only per §18.2. New methods (f49 agent sessions) register there and become remote automatically.
2. `remotecall::serve(d)`: bus sink for `mmux.call` on every daemon: verify signature/from/app, check `Consent.grants[this node]` for the method's grant (not revoked), dispatch through the SAME handler as the local app socket with caller identity `{app, role, node: from}`; map errors per §18.3. Subscriptions: open a §7.5 stream back to the caller and pump events; close on either side.
3. SDK (Rust + TS, same surface): `app.machine(node)` returns the full service facade bound to that node; `app.machines(selector)` fans out (selector resolution from the verified roster/placement), per-node timeout, `{node, ok, value|error}`; typed errors `GrantMissingOnTarget`, `Unreachable`, `OldDaemon`.
4. CLI: `--node/--all-nodes` on `mmux apps logs/status` and the panes/agents commands that exist today (generic flag plumbing; f52 adds agent session commands on top).
5. Shared lines `// f55`: appsock dispatch table, apps/mod.rs bind, SDK index/lib exports, CLI arg plumbing.

Prove: `cargo nextest run -p mmuxd --test apps_remotecall` and `-p mmux-fakefleet --test remote` (fast timers):
- an app instance on atlas calls `pane.spawn`/`pane.read` and `agents.list` on omarchy: works, same result shape as a local call on omarchy (compare).
- grant revoked on omarchy only -> `grant_missing_on_target` there, still works on atlas; app without any grant on devbox-7 -> denied; forged `from` -> denied; unknown method -> NotFound; local_only method -> refused.
- fan-out `machines("*")` with devbox-7's hub down -> devbox-7 `unreachable`, others ok, returns within the per-node timeout.
- a stream (log follow) from omarchy to atlas delivers in order and closes when either side stops.
- both SDK test suites cover machine()/machines() and the typed errors.
Break: check the grant on the CALLER's node instead of the target -> the revoked-on-omarchy case must fail. Restore. CARGO_TARGET_DIR=/Users/calvin/projects/mmux-targets/f55.
