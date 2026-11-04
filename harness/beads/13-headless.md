# headless: `mmux relay`, `mmux bridge`, `mmux push` on the Mac
Owns: `crates/mmux-cli/src/relay.rs`, `crates/mmux-cli/tests/relay_cli.rs`
Deps: 09-router, 11-bridges, 12-push

CLI per CONTRACTS "CLI (On the Mac)": `mmux relay run` connects the hosts from the app config (`config.toml` hosts via the same connector registry the CLI already uses for `mmux new <host>`; `--hosts` limits; the local daemon is a node), runs `Relay`, prints one line per `RelayEvent` (human) or JSON lines with `--json`, reloads `relay.toml` on change (poll 1 s, like config_watch), exits cleanly on SIGINT/SIGTERM. `allow/deny/list/check` and `bridge add/rm/list` and `push` edit `relay.toml` through `policy::edit_*` and print what changed; `check` prints allowed/denied and the hint.

Prove: `cargo test -p mmux-cli --test relay_cli` running the built `mmux` binary with `MMUX_RELAY_CONFIG` + temp `XDG_CONFIG_HOME`: allow/deny/list round trip, idempotent allow, bad rule exits 2 and leaves the file unchanged, bridge add/rm, `check`; `mmux relay run --json` against two local daemons routes a signal (`mmux signal … --to beta` on alpha, `mmux listen` on beta) and prints a `routed` line; editing relay.toml while running flips a denial to delivery. Break the reload once and show the last test fails.
