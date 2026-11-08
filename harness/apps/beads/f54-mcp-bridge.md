# MCP bridge (§17.7): `mmuxd mcp-bridge --session <id>` serves the app-registered tools to the agent over stdio and routes calls to the registering app
Owns: `crates/mmuxd/src/agents/mcp.rs`, `crates/mmuxd/src/agents/tools.rs`, `crates/mmuxd/tests/agent_mcp.rs`
Deps: f49-agent-sessions

Contract: CONTRACTS §17.5 (`agents.tools.*`), §17.7, §17.8, §6.7 (talk rules), §13.

Goal:
1. Session tool table: `tools` on `agents.start` and `agents.tools.add/remove`; names namespaced `mmux__<app>__<name>`; only the controller app's tools; removed on detach/app removal; `list_changed` sent to live bridges.
2. Bridge subcommand: MCP over stdio (pin and document the protocol revision; implement initialize, tools/list, tools/call, notifications/tools/list_changed, ping, cancellation), connects to the local daemon over the session's socket; no logic or credentials in the bridge.
3. Routing: tools/call → bus request `agent.tool.<name>` to the registering role's instance (local or remote; talk rules + the implicit rule of §17.7 only for that role) → result/`isError`; timeouts, 256 KiB cap, 10 calls/s; each call emits `tool{source:"mcp", name, phase, ok, ms}` events (no args/results above trace).
4. Grants: `agents.tools` to register; the consent sheet data (plan) lists tool names (feed f27's plan diff with one `// f54` line if needed).
Prove: `cargo nextest run -p mmuxd --test agent_mcp`: a Rust MCP client test harness (spawn the bridge) and an app instance serving `agent.tool.*`: list shows only that app's tools; call round-trips; remote app on another node through the relay; handler error → isError; timeout; oversize result → error; rate limit; tools of app B invisible in app A's session; add/remove mid-session → list_changed; detach removes. Break: drop the session scoping → the cross-app visibility case fails. Restore.
Shared lines `// f54`. CARGO_TARGET_DIR=/Users/calvin/projects/mmux-targets/f54.
