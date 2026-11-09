# ctl status: fleet-wide app status and logs aggregation for the CLI and the Apps view
Owns: `crates/mmux-fleetctl/src/status.rs`, `crates/mmux-fleetctl/tests/status.rs`
Deps: f01b-daemon-interfaces, f08-facts, f09-supervisor

Contract: CONTRACTS §7.3.6 (`InstanceStatus`), §7.3.3 (logs), §9.9 (`status`, `logs`), §12.1 (what the Apps view needs), §14.

Goal: `Controller::status()` and `logs()`, plus a live feed.
1. `status()` → `FleetStatus{apps: [AppStatus{name, version, tree, instances: [InstanceStatus + node], placed_but_missing: [(role, node)], health: running|degraded|failed}], nodes: [NodeStatus{name, reachable, old_daemon, facts_age_ms, link}]}` from `app.status` on every reachable node (parallel, 3 s timeout each; unreachable → instances `unknown`, not dropped).
2. `watch() -> broadcast::Receiver<StatusEvent>` from `app.instance` events of every connected node (subscribe on connect, re-sync with `app.status` on reconnect), coalesced ≤ 4/s per app.
3. `logs(app, role, node, since_seq, max_bytes)` → `AppLogsResult`; `follow` helper polling every 1 s with `since_seq`.
4. Text formatting helpers for the CLI (`format_status(&FleetStatus) -> String`, one line per instance: `beads-fleet/worker@forge  running  2h  restarts 0  v 3f2a91c0`).

Prove: `cargo test -p mmux-fleetctl --test status` (in-process daemons with a fake installed app via f01b/f02 glue or direct `Supervisor::ensure` on each daemon): 3 nodes, one unreachable → its instances `unknown`, app `degraded`; a crash-looping instance → app `failed` with reason; watch gets the transition within 1 s; reconnect re-syncs; logs paging returns every line once; `format_status` snapshot. Break: drop unreachable nodes' instances from the result; the `unknown` assertion must fail. Restore.

Done: green, clippy clean.
