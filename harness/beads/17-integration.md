# integration: end-to-end relay demo with a negative control, docs, harness/check
Owns: `crates/mmux-relay/tests/e2e.rs`, `scripts/relay-demo.sh`, `harness/check`, `plugins/examples/relay-hooks/`
Deps: 03-bus-daemon, 04-durable, 05-hooks, 06-rport, 07-plugin-bus, 09-router, 11-bridges, 12-push, 13-headless

One demo, real binaries, three local daemons (`mac`, `atlas`, `forge`, each its own socket/state/data dir) and the headless `mmux relay run --json`:

1. relay.toml: `forge -> atlas topic:deploy.**`, `atlas -> forge port:<pg>`, `* -> mac topic:notify.*`, a bridge `atlas:<p> → forge:<pg>`, `[push] atlas = [plugins/examples/relay-hooks/db]`.
2. push: the `db` hook lands on atlas (serves `db.migrate`, on `deploy.done` it runs `mmux signal notify.migrated --to mac`).
3. `mmux signal deploy.done '{"sha":"abc"}' --to atlas` on forge → hook runs → `notify.migrated` reaches `mmux listen notify.*` on mac.
4. `mmux signal db.migrate '{}' --to atlas --wait` on forge returns the hook's JSON reply.
5. Denied: `mmux signal deploy.done --to forge` from atlas exits 3 and the relay prints a `denied` line with the hint.
6. Durable: stop the relay, `mmux signal deploy.done --durable --to atlas` on forge (queued), start the relay, the message is delivered exactly once.
7. Bridge: a TCP echo/"pg" server on forge:`<pg>`; client connects to atlas:`<p>`; 1 MiB round trip.
8. Plugin: `bus-echo` example plugin enabled on mac serves `echo.**`; forge `mmux signal echo.hi '"x"' --to mac --wait` → `"x"`. (Needs `forge -> mac topic:echo.**`.)

Negative control: `MMUX_RELAY_NEGATIVE=allow-all scripts/relay-demo.sh` sets a test-only env read by the router (the one place this bead may add 3 lines in router.rs, with a comment) that makes `Policy::allows_*` return true; step 5 must then FAIL and the demo must exit non-zero naming step 5.

`crates/mmux-relay/tests/e2e.rs` runs the same journey in-process (no shell) so CI covers it. `harness/check`: `cargo build --workspace --all-targets`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `scripts/relay-demo.sh`, and the negative control expecting failure.

Prove: `harness/check` passes; `scripts/relay-demo.sh` passes 3 times; negative control fails at step 5 for the expected reason. Report the real output (trimmed).
