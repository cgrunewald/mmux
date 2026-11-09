# test timers: the fleet failure stories run on short, configurable timers so the suite is fast, with production defaults unchanged
Owns: `crates/mmux-fakefleet/**`, `apps/beads-fleet/test/**`, `apps/beads-fleet/worker.mjs`, `apps/beads-fleet/lib.mjs`, `apps/beads-fleet/app.toml` (config defaults only), `crates/mmuxd/tests/apps_queue*.rs`, `crates/mmuxd/tests/apps_facts.rs`, `crates/mmuxd/tests/apps_streams.rs`, `crates/mmux-fakefleet/tests/**`
Deps: f40-app-beads-fleet, f46-secret-serve

Why: the fleet tests wait out real production timers: lease expiry and reclaim (~10 s per failure story), the beads-fleet worker's 10 s idle sleep, SDK retry/backoff caps (5 s), fact/heartbeat intervals, link-cut detection. beads_fleet takes ~100 s, fakefleet minutes. Under load this is what makes proofs take 10–60 min.

Goal:
1. Inventory every timer ≥ 500 ms that a test waits on (grep sleeps, `from_secs`, lease/heartbeat/backoff/idle constants in mmuxd apps, mmux-app-sdk, sdk/app-ts, fake-service, beads-fleet). Put the list (file:line, value, what waits on it) in your close reason.
2. Make each one configurable where it is not already, through the existing channel for that layer: daemon `Config` (in-process test daemons) or an `MMUX_TEST_*`-free path — prefer real config (app config keys like `lease_ms`, `idle_ms`; SDK options). Production defaults stay byte-for-byte the same; no test-only branches in shipped code beyond reading the config.
3. The tests set short values (e.g. lease 300 ms, idle 100 ms, backoff cap 200 ms, scans 50 ms) through one helper per crate (`fast_timers()`), keeping ratios sane (lease > 3× renew, etc.).
4. No assertion weakened: every exactly-once / reclaimed / refused / resumed check stays; time bounds scale with the timers.
5. Shared code outside Owns (mmux-app-sdk, sdk/app-ts + the vendored copy in apps/beads-fleet/vendor with its sha in README, mmuxd/src/apps/{facts,state,streams,queue}.rs): config plumbing only, each line marked `// f47`, listed in the close reason. NOT `crates/mmuxd/src/apps/supervisor.rs` or secrets code — f41 is editing those; if you need a supervisor knob, ask the orchestrator.

Prove (use `cargo nextest run`; CARGO_TARGET_DIR=/Users/calvin/projects/mmux-targets/f47):
- before/after wall time per test binary for mmux-fakefleet, beads-fleet run.sh, and the mmuxd apps_* tests you touched (table in close reason). Target: beads-fleet fleet tests < 30 s, fakefleet < 60 s.
- all green 3 consecutive runs, 0 FLAKY, 0 leftover processes.
- break: in the fast-timer beads-fleet run, make claim skip the lease (as f40's break did) → exactly-once must still fail. Restore.
- production defaults unchanged: a unit test per knob asserting the default equals the old constant.

Done: green, clippy clean; close reason has the inventory, the timing table and every shared-file line.
