# echo flag: only agent copies already delivered locally skip the echo; `mmux signal --to mac` on the Mac works again
Owns: `crates/mmux-proto/src/relay.rs`, `crates/mmux-relay/src/router.rs`, `crates/mmux-relay/tests/router.rs`, `crates/mmuxd/src/agents/bus.rs`, `crates/mmuxd/src/bus.rs`, `crates/mmuxd/tests/agents_bus.rs`, `crates/mmuxd/tests/bus.rs`, `docs/relay.md`
Deps: a15b-relay-rule

Contract: a15b's close reason (`bd show mr-7iy`), the "Open gap" there.

Problem: a15b made the router drop every signal addressed back to its origin. That regressed `mmux signal X --to mac` run on the Mac's own daemon, which no longer reaches the Mac's own listeners, and it breaks the agent-notify example for the Mac's own agents.
Fix: add an optional `local_done: bool` (serde default false, skipped when false, so the wire stays compatible) to `BusMsg` and `BusPublishParams`. The router skips the origin only when `local_done` is set. agents/bus.rs sets it on the `to: mac` copy it publishes after `dispatch_local`. Every other publish keeps the old behavior: it's delivered back to the origin as before.
Proof: `cargo test -p mmux-relay`, `cargo test -p mmuxd --test agents_bus` (exactly one copy is still delivered), plus a new test: on the Mac's own daemon, `mmux signal demo.x --to mac` (or the bus.publish equivalent) reaches a local `bus.listen` exactly once. `scripts/relay-demo.sh` passes, and its negative control still fails at step 5. clippy -D warnings. docs/relay.md §7.1 is updated.
Break: ignore `local_done` (always skip the origin). The new `--to mac` test must fail.
