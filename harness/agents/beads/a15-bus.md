# bus: agent.state signals for hooks and plugins on every node (+ the Mac with a rule)
Owns: `crates/mmuxd/src/agents/bus.rs`, `crates/mmuxd/tests/agents_bus.rs`, `plugins/examples/agent-notify/`
Deps: a02-skeleton

Contract: §5 (all), docs/relay.md §4 (hook.toml), harness/CONTRACTS.md bus limits.

Goal: `publish_state(daemon, ev)`: local dispatch always (`Bus::dispatch_local`), plus `to:"mac"` signal when a relay is attached; data = `AgentStateEvent` JSON; ≤ 10/s per daemon (coalesce latest per pane; blocked/done/gone never dropped). Example hook bundle `plugins/examples/agent-notify/` (`hook.toml` on `agent.state`, `run.sh` that runs `mmux signal notify.agent --to mac` when `state == "blocked"`), with a README line on the needed relay rule `* -> mac topic:agent.*`.

Prove: `cargo test -p mmuxd --test agents_bus`: a hook installed on the daemon (no relay) runs on a fake agent's blocked transition with the JSON on stdin; `mmux listen agent.*`-equivalent listener gets it; with an in-process Relay + `* -> mac topic:agent.*` the mac node gets it, without the rule it is denied (relay feed shows the denial); 100 working/idle flips in 1 s → ≤ 10 signals, the final blocked always arrives. Break: publish only through the relay (no local dispatch); the no-relay hook test must fail. Restore.

Done: green, clippy clean, example bundle validates with `mmux push` dry validation.
