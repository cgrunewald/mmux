# cli: `mmux agents ls|watch|json|report` across machines
Owns: `crates/mmux-cli/src/agents/mod.rs`, `crates/mmux-cli/tests/agents_cli.rs`
Deps: a02-skeleton, a13-hooks

Contract: §3 wire, §6 (ctl `agents` shape), §1 rule 3.

Goal:
1. `mmux agents ls [--json] [--host h…]`: when the app's ctl socket answers (macOS), print its aggregate (`ctl agents`); else connect like `mmux ls` to the local daemon + config.toml hosts, `agent.list` each (legacy fallback per §3), merge. Table columns: `STATE APP MACHINE SESSION PANE AGE DETAIL`, blocked first. `--json`: one array of rows with `machine`.
2. `mmux agents watch [--json]`: subscribe `agent.state` on the same set; one line per change; reconnects.
3. `mmux agents json` = `ls --json` (alias for scripts).
4. `mmux agents report --from claude|codex [--state s] [--ended]`: reads hook JSON (stdin for claude, argv[1] JSON for codex notify), `hooks::map_event`, `agent.report{pane: $MMUX_PANE}` on `$MMUXD_SOCKET`. Always exit 0, ≤ 300 ms total; outside an mmux pane → silent no-op.

Prove: `cargo test -p mmux-cli --test agents_cli`: two in-process daemons (temp HOME, config.toml naming them): `ls --json` lists fake `claude` on both with machine names; `watch --json` prints the blocked transition within 1 s; `report --from claude` with a stop JSON on stdin makes `agent.list` show done; `report` with no daemon exits 0 in < 300 ms; outside a pane exits 0 and sends nothing. Break: make `report` exit non-zero on connect failure; the no-daemon test must fail. Restore.

Done: green, clippy clean, `mmux agents --help` text in the close reason.
