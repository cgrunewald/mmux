# relay rule: built-in `* -> mac topic:agent.*` (deniable), and no echo back to the sender
Owns: `crates/mmux-relay/src/policy.rs`, `crates/mmux-relay/src/router.rs`, `crates/mmux-relay/tests/policy.rs`, `crates/mmux-relay/tests/router.rs`, `crates/mmuxd/tests/agents_bus.rs`, `docs/relay.md`
Deps: a15-bus

Contract: CONTRACTS §13.2 and a15's close reason (`bd show mr-bsw`).

Goal:
1. `Policy::new` adds a built-in rule `* -> mac topic:agent.*` (and `topic:notify.agent`, which the agent-notify example sends). It's listed by `mmux relay list` and marked built-in. `mmux relay check atlas mac agent.state` allows it. Users opt out in relay.toml (e.g. `builtin = { agents = false }`, or a `deny` line that wins — pick the one that fits the existing deny-by-default design and document it).
2. The router never delivers a message back to the node it came from. Without this, the Mac's own daemon gets its own `agent.state` twice: once locally and once relayed back as `to: mac`.
3. Update a15's relay test (tests/agents_bus.rs): the "denied" half turns the built-in off with the opt-out. Add a test that the Mac's local daemon gets exactly one copy.
4. docs/relay.md: one short section on built-in rules and the opt-out.

Proof: `cargo test -p mmux-relay` all green (incl. existing policy/router tests and e2e), `cargo test -p mmuxd --test agents_bus`, clippy -D warnings on both crates, `scripts/relay-demo.sh` still passes and its negative control still fails at step 5.
Break: remove the built-in rule. `relay check atlas mac agent.state` must be denied and the a15 test that needs the rule must fail.
