# GH #1: apps_cli install times out while a worker is still starting on loaded macOS CI
Owns: `crates/mmux-cli/tests/apps_cli.rs`, `crates/mmux-fleetctl/src/install.rs`, `crates/mmux-fleetctl/tests/`, `crates/mmux-fakefleet/`
Deps:

GitHub issue #1 (`gh issue view 1 --repo cgrunewald/mmux`): the Monitor suite on macOS fails in
`mmux-cli::apps_cli install_consent_status_logs_rollback_secrets_new_rm` (apps_cli.rs:290). Log from
run 49672518354 (`gh run view 49672518354 --repo cgrunewald/mmux --log-failed`):

    installed echo 0.1.0 (tree db5ceed7): 2 machine(s), 24 chunk(s) sent
      atlas  ok
      forge  FAILED: worker: starting at db5ceed7
      echo/worker@forge  starting  1m  restarts 0  v db5ceed7

`apps install` reports a node FAILED because the instance is still `starting` when install's wait ends,
under heavy load (2343 tests on a macOS runner). Find the real cause: is install's wait for `running` a
fixed or short deadline (CLAUDE.md: never a fixed sleep or short deadline; use generous caps /
`MMUX_TEST_TIME_SCALE`), or is the fake service's first exec slow (macOS scans a new binary on first
exec: `warm()` / `link_exec()` in mmux-testkit)? Fix the cause in product or test code within Owns.
A product timeout a user would also hit under load is a product bug: fix it there, not only in the test.

Prove: `cargo nextest run -p mmux-cli --test apps_cli --retries 0` passes, and passes 5x in a row while
the machine is loaded (run it alongside `cargo nextest run --workspace --retries 0 --test-threads 16`
or a CPU burner). Reproduce the failure first if you can (e.g. MMUX_TEST_TIME_SCALE or a slowed fake
service), then show the fix makes it pass.
