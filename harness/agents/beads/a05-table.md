# table: built-in agent programs, merge, argv naming and screen patterns
Owns: `crates/mmux-proto/src/agents_match.rs`, `crates/mmux-proto/tests/agents_match.rs`
Deps: a01-interfaces

Contract: §4 "Detection table" items 1–4, §3 limits.

Goal: pure functions shared by the daemon and the app's legacy path.
1. `default_table()`: claude, codex, gemini, aider, opencode, cursor-agent, amp, goose, hermes with labels ("Claude Code", "Codex", …). Screen patterns: the generic set; app-specific strings only when verified from public docs/screenshots (cite each URL in the close reason, or leave none).
2. `unwrap_argv`, `name_of`: port from `crates/mmux-cli/src/hc/proc.rs` (same behavior, same tests); hc keeps its copy (dedupe is a follow-up, not this bead).
3. `match_app(table, argv)`: `match` vs `name_of(unwrap_argv(argv))`, then all `argv` substrings; first enabled rule in key order wins.
4. `merge(base, over)`: per app key, field by field; `enabled=false` drops; limits enforced → `Err(String)` naming the key.
5. `screen_match(rule, tail)`: substring, `^`/`$` anchors per line; blocked checked before idle before working.

Prove: `cargo test -p mmux-proto --test agents_match`: `node /x/bin/claude` → claude; `python3 -m aider` with rule argv `-m aider` → aider; `env -i A=1 codex` → codex; disabled goose never matches; user rule overrides one field and keeps the rest; 65 programs → Err; anchors (`^Allow` matches line start only); blocked wins over idle on the same tail. Break: make `merge` replace whole rules instead of fields; the override test must fail. Restore.

Done: green, clippy clean, close reason lists the final built-in table and pattern sources.
