# ffi test stragglers: relay and apps_ffi still build mmuxd once per test (SLOW > 60 s); autoconnect flakes under load on a fixed 10 s wait
Owns: `crates/mmux-ffi/tests/relay.rs`, `crates/mmux-ffi/tests/apps_ffi.rs`, `crates/mmux-ffi/tests/autoconnect.rs`
Deps: f48-slow-ffi-tests

Why: after f48, a warm `cargo nextest run -p mmux-ffi` still has `relay live_relay_routes_and_follows_relay_toml` and `apps_ffi live_install_consent_and_panel_bridge` SLOW (> 60 s): they build target/debug/mmuxd per test instead of f48's `common::bin` (built once per run). `autoconnect live_hosts_retry_on_their_own_except_manual_and_interactive` failed once in the orchestrator's verify and was FLAKY for f48 — a fixed 10 s wait under load.

Goal: move relay.rs and apps_ffi.rs onto tests/common (bins + reaper); in autoconnect replace the fixed wait with a wait on the actual condition, and make its retry timer configurable if it is a production timer (f47/f48 pattern, defaults unchanged + unit test).

Prove: `cargo nextest run -p mmux-ffi` warm: no test > 30 s, 5 consecutive runs 0 FAIL 0 FLAKY with other workers' load present, 0 leftovers. Break: make autoconnect retry manual hosts → its assertion fails. Restore. CARGO_TARGET_DIR=/Users/calvin/projects/mmux-targets/f59.
