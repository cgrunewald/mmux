# harness adapters (§17.4): Claude Code and Codex — interactive launch, per-session hooks + MCP injected by flags, key sequences, resume; fake-claude / fake-codex for tests
Owns: `crates/mmuxd/src/agents/harness/claude.rs`, `crates/mmuxd/src/agents/harness/codex.rs`, `crates/mmuxd/src/agents/hookcmd.rs`, `crates/mmux-fakefleet/src/bin/fake-claude.rs`, `crates/mmux-fakefleet/src/bin/fake-codex.rs`, `crates/mmuxd/tests/agent_harness.rs`
Deps: f49-agent-sessions

Contract: CONTRACTS §17.3, §17.4, §17.5.

Goal:
1. Verify the real flags against the installed CLIs' `--help` only (`claude --help`, `codex --help`; never start a real session — that would use the user's account). Record the versions and flags you rely on in the close reason; adapters detect the version and refuse unsupported ones with a clear reason.
2. Claude adapter: interactive argv (never `-p`), `--settings <tmp>` with hooks (SessionStart, UserPromptSubmit, PreToolUse, PostToolUse, Notification, Stop, SubagentStop, SessionEnd) → `mmuxd agent-hook --session <id> --event <name>` (stdin JSON → daemon → events with source hook; harness_session from SessionStart), `--mcp-config <tmp>` pointing at `mmuxd mcp-bridge --session <id>` (bridge itself is f54; inject the config now), `--resume <id>`. Key sequences for prompt (bracketed paste + Enter), approve/deny for the permission prompt, interrupt (Esc).
3. Codex adapter: interactive argv, `-c notify=[mmuxd agent-hook …]`, `-c mcp_servers.mmux.command=…/args=…`, resume, approval keys. Mark which events are hook-sourced vs heuristic (capabilities()).
4. Temp files in the session runtime dir (0700, files 0600), removed on exit. NEVER write to ~/.claude, ~/.codex or any harness config; a test asserts the temp HOME's harness dirs are untouched.
5. fake-claude / fake-codex: small binaries that parse the same flags, run the hooks with realistic JSON, speak MCP as a client to the configured server (list + call tools from a script env), draw a permission prompt and react to the adapter's keys, honour resume.
Prove: `cargo nextest run -p mmuxd --test agent_harness` with the fakes: start each harness → hook events (source hook) in order; approve/deny/interrupt/send via adapters reach the fake; resume gets the same harness_session; temp files 0600 and gone after exit; harness config dirs untouched; a human keystroke during a permission prompt → human_input. Break: inject `-p`/non-interactive mode → the "interactive" assertion fails. Restore.
Shared lines `// f50` (mmuxd main/cli subcommand `agent-hook`, harness registry). CARGO_TARGET_DIR=/Users/calvin/projects/mmux-targets/f50.
