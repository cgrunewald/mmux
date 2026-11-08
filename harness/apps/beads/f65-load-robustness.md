# load robustness: harness --version failure cached for the daemon's life; tests that miss short states or use fixed startup limits under load
Owns: `crates/mmux-fakefleet/tests/ready.rs`, `crates/mmux-fakefleet/tests/fakefleet.rs`, `crates/mmux-cli/tests/apps_cli.rs`, `crates/mmux-cli/tests/clipshim.rs`
Deps: f62-command-coverage

Why (collected from f52/f53/f61/f62 verifies, 2026-12-08, machine load 15–40):
1. PRODUCT BUG (f53): mmuxd gives `<harness> --version` 5 s and caches a failure for the daemon's whole life — one slow first exec under load (macOS scans a new binary) makes every later `agents.start` of that harness on that node fail ("fake-claude --version did not answer"). Fix in crates/mmuxd/src/agents/harness (`// f65`): retry with backoff, cache only successes (or a failure for a short TTL), clear error naming the harness + node; unit test with a fake that is slow once.
2. `ready::starting_until_the_service_serves_and_apply_waits_for_ready` failed 5/10 under load: it catches a short state with 50 ms polling. Make the state observable without racing (event subscription / recorded transitions), no fixed sleeps.
3. `fakefleet design_topology` has a 10 s startup limit; took 11.2 s at load 27. Condition wait with a generous ceiling.
4. `mmux-cli apps_cli install_consent_status_logs_rollback_secrets_new_rm` fails on clean HEAD: its own `cargo build` of fake-service breaks under a temp HOME (sccache/mise wrapper), then times out waiting for "serving" under load. Use the prebuilt fake-service (tests/common bins pattern from mmux-ffi) and condition waits.
5. `mmux-cli clipshim`: fixed RUN = 10 s / WAIT = 15 s; 2 tests failed at exactly 10.2 s under load. Condition waits.
6. Cluster of TS-service tests (traces stream_through_hub, custom_link_driver, fakefleet install_queue_worker…, skeleton worker_request…) failed 3/10 when sdk/app-ts was changing under other workers — make these tests build/stage the TS SDK into the test's own temp dir (like fakefleet.rs ts_sdk_services does) so they never read the shared working copy mid-edit.

Prove: each fixed test 10 consecutive runs `--retries 0` 0 FAIL while the machine is loaded (record load), plus the whole `-p mmux-fakefleet -p mmux-cli` 3× 0 FAIL; the harness-version unit test fails before the fix. 0 leftovers. CARGO_TARGET_DIR=/Users/calvin/projects/mmux-targets/f65.
