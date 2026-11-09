# headless relay: `mmux relay run` (no app) loads the signed fleet docs and routes fleet traffic like the app's relay, so a Mac — or any always-on box — can be the control node without the GUI; e2e covers the Mac relay and an install over a real hub
Owns: `crates/mmux-cli/src/relay.rs`, `crates/mmux-cli/tests/relay_fleet.rs`, `e2e/fleet/mac-relay.sh`
Deps: f42-real-e2e, f57-hub-reconnect

Why: f42 found the headless `mmux relay run` doesn't load the signed fleet docs (only the app's relay does), so it can't route app/fleet messages; the e2e therefore ran without a Mac relay, and the "3 MiB install over the bus through a real hub" from the f42 notes was not exercised.

Goal:
1. `mmux relay run` loads the fleet key + verified docs from the shared CLI/app location (`$XDG_CONFIG_HOME/mmux/fleet/`, `$XDG_DATA_HOME/mmux/fleet/`, same as f34), watches for new doc versions, enforces policy exactly like the app's relay (same code path — delegate, don't duplicate), and serves the control-node sinks the app serves (secret serve is already in mmuxd; check what else the app's relay adds and close the gap or document it).
2. If the app starts while a headless relay runs (or vice versa), they don't both act as the relay: one wins with a clear message (lock), proven.
3. e2e: `scripts/fleet-e2e.sh` gains the Mac relay on this host (loopback-bound) as the control node; add a check: install beads-fleet onto devbox-7 THROUGH the hub over the bus (≥ 3 MiB bundle), and the six traces' cross-fabric request through the Mac gateway.
Prove: `cargo nextest run -p mmux-cli --test relay_fleet` (temp XDG: forged/unsigned docs refused, policy denial reasons identical to the app relay's on the same inputs, lock behaviour); `scripts/fleet-e2e.sh up && test` with the new checks green; cleanup assertions as in f42. Break: skip doc verification in the headless relay → the forged-doc case fails. Restore. Shared lines `// f58`. CARGO_TARGET_DIR=/Users/calvin/projects/mmux-targets/f58.
