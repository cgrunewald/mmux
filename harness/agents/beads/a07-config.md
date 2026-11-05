# config: [agents] in config.toml with diagnostics
Owns: `crates/mmux-model/src/agents_config.rs`, `crates/mmux-model/tests/agents_config.rs`
Deps: a01-interfaces

Contract: §4 "Config" (every key and default), §7 alert keys.

Goal: `parse(item) -> (AgentsConfig, Vec<Diagnostic>)` where `AgentsConfig{enabled, heuristics, alerts: AlertsConfig, timing: AgentTiming, programs: BTreeMap<String, ProgramRule>}`; `AgentsConfig::table()` → the `AgentTable` pushed by `agent.configure`. Unknown keys warn with line/col (follow `config.rs` `Cx` diagnostics); bad types/enums error and fall back to the default for that key; limits from §3.

Prove: `cargo test -p mmux-model --test agents_config`: the §4 example parses to the expected struct; empty file = defaults; `sound = "loud"` → error at its line, default kept; `[agents.programs.x] match = 3` → error; unknown `[agents.alertz]` → warning; 17 patterns → error naming the list. Break: drop the default for `per_pane_ms`; the defaults test must fail. Restore.

Done: green, clippy clean.
