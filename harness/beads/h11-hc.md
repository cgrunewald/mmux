# hc shim CLI over mmuxd
Owns: `crates/mmux-cli/src/bin/hc.rs`, `crates/mmux-cli/src/hc/`, `crates/mmux-cli/tests/hc.rs`, `docs/hc.md`
Deps: h10-labels-osc

`hc` binary (CONTRACTS "Daemon side"): `ls [--json]`, `get <addr> [--json]`, `label <addr> k=v… [k=]`, `send <addr> <text>`
(writes text + Enter to the pane), `machine ls|add|rename [--json]` (hosts from mmux config). Addresses `t<n>` / `<machine>/t<n>`;
`$HC_TERMINAL_ID` default for label/get. JSON fields = what Pixel HQ reads (grep `harness/ref/px` for `hc(` and `"hc"` users,
INVENTORY §2.1/§7.4); document the shapes in `docs/hc.md`. Exit codes: 0 ok, 1 error, 2 usage. Add the `[[bin]]` to mmux-cli
Cargo.toml (one-line exception) and install it beside `mmux` in scripts that install the CLI (report each line).
Prove: `cargo test -p mmux-cli --test hc` against an in-process mmuxd: every subcommand, Pixel HQ's `claude-statusline.sh` label call
run verbatim with HC_TERMINAL_ID set, `hermes-announce.sh`'s `hc get --json` parse. Break address parsing once.
