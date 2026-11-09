# apps_state queue tests flake under full-suite load
Owns: `crates/mmuxd/tests/apps_state.rs`
Deps: f50-harness-adapters

Why: in the orchestrator's full `cargo nextest run -p mmuxd -p mmux-fleet -p mmux-fakefleet -p mmux-proto` (656 tests, commit after f50/f54), `apps_state queue_survives_a_daemon_restart` and `queue_over_the_bus_leases_expire_and_stay_app_scoped` failed on try 1 (0.8–1.0 s) and passed on retry. Alone, 0/15 failing runs with and without f50/f54 — load-dependent, pre-existing. f49 already fixed one cause (session store opened on first tick).

Goal: find the mechanism (rca skill: evidence before patch) — likely a fixed deadline, a lease/expiry timer racing a slow restart, or shared temp state between tests. Fix the test (condition waits, per-test dirs) or, if it's a production race, fix it with a `// f60` line and a regression test. Do not just raise timeouts.

Prove: reproduce first (e.g. run apps_state under `stress`-style parallel load or 30× within the full mmuxd suite) and record the failure rate; after the fix, 0 FAIL/FLAKY across 30 full-suite runs of `-p mmuxd` with `--retries 0`. CARGO_TARGET_DIR=/Users/calvin/projects/mmux-targets/f60.
