# hooks: `mmux agents hooks install|uninstall|status claude|codex` and the hook event → state map
Owns: `crates/mmux-cli/src/agents/hooks.rs`, `crates/mmux-cli/tests/agents_hooks.rs`
Deps: a01-interfaces

Contract: §1 rules 3–4 (temp HOME, public docs only), §3 `AgentReportParams`, §4 precedence (Hook tier).

Goal: opt-in installers that make Claude Code and Codex report exact states through `mmux agents report`.
1. **Claude Code** (settings.json hooks, per the public hooks docs; honour `CLAUDE_CONFIG_DIR`): add command hooks for the documented lifecycle events (prompt submit / tool use → working; permission or input notification → blocked; idle notification → idle; stop → done; session end → ended). Command: `mmux agents report --from claude` (stdin = the hook JSON). Merge into existing JSON: keep every user hook, mark ours by the exact command string, idempotent, `--dry-run` prints the diff, `uninstall` removes only ours, backup `settings.json.mmux-bak` once.
2. **Codex** (`$CODEX_HOME/config.toml`, else `~/.codex`; toml_edit, comments kept): the documented `notify` program (`agent-turn-complete` → done); add lifecycle hooks only if Codex's public docs document them at implementation time. If `notify` is already set to something else, do not overwrite: print how to chain and exit 3.
3. `map_event(app, json) -> Option<AgentReportParams>`: the table above; unknown events → None.
4. `status`: installed / not installed / foreign entry, per app.
Hooks must never block or fail the agent: the report verb (a14) exits 0 within 300 ms even with no daemon. Cite every doc URL in the close reason.

Prove: `cargo test -p mmux-cli --test agents_hooks` with temp HOME/CLAUDE_CONFIG_DIR/CODEX_HOME: install into an empty dir; into a settings.json with user hooks (kept, byte-identical outside `hooks`); twice = no change; uninstall restores the user file; codex config with comments kept; codex foreign `notify` → exit 3, file unchanged; `map_event` table for every documented event. Plus a grep in the test that no path under the real `$HOME` was touched. Break: make uninstall remove every hook; the user-hooks-kept test must fail. Restore.

Done: green, clippy clean, doc URLs cited.
