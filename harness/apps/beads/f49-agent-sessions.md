# agent sessions (§17.1–17.3, 17.5, 17.6): the daemon's session registry with tags, the merged event stream, and the methods
Owns: `crates/mmux-proto/src/agent_session.rs`, `crates/mmuxd/src/agents/sessions.rs`, `crates/mmuxd/src/agents/harness/mod.rs`, `crates/mmuxd/tests/agent_sessions.rs`
Deps: f41-integration, f55-remote-calls

Contract: CONTRACTS §17 (all of it is the target; this bead builds 17.1, 17.2, 17.3, 17.5, 17.6 and the harness trait of 17.4 with a `generic` adapter).

Goal:
1. Proto types: AgentSession, AgentSessionId (`as-<ULID>`), filter, AgentEvent kinds, ToolDecl, method param/result structs, topic names (`mmux.agents.*`).
2. Registry in mmuxd: every detected agent (existing engine) gets a record; `agents.start` spawns via a harness adapter (trait in `harness/mod.rs`, a `generic` adapter = argv as given, heuristics only); records + tags persisted in the state store; exited kept `keep_exited_ms`.
3. Event merger: sources hook/mcp/osc/heuristic/daemon with the §17.4 priority rule; per-session ring (1000) with `since_seq` replay; subscriptions for `agents.events` and `agents.watch` on the control socket and app socket; bus topics for remote nodes (controller-only checks like f45's sink).
4. Methods of §17.5 except `agents.tools.*` (f54 fills them; return `NotImplemented` reason `todo_f54`) and harness-specific key sequences (f50 adapters; generic: send = text + Enter, interrupt = Ctrl-C, approve/deny = NotSupported).
5. Human takeover (§17.6): human keyboard input on the pane (client input path, not app `pane.write`) → `human_input` + mode change; yield policy; `agents.release` for users.
6. Grants checked for app callers (§17.8); tag namespacing (§17.2).
7. §18: register every agents.* method in the appsock method table with its grant metadata (f55); no per-method remote code — machine A lists/controls sessions on B through `mmux.call`. Controller = {app, role, node}.
Shared lines (`// f49`): proto lib.rs, agents/mod.rs, appsock method table, control-socket dispatch, config keys, apps grants list.
Prove: `cargo nextest run -p mmuxd --test agent_sessions` (temp HOME/XDG, in-process daemon, `sh` scripts as agents emitting OSC 7501):
- start → record + `started` + state events in order; replay from since_seq; two subscribers same order.
- a hand-started agent in a pane is listed as `detected`; tags set by user and by app (namespaced); app can't remove user/other-app tags; filter by tag/harness/state; tags survive a daemon restart.
- human keystroke → `human_input`, mode human, app `send` → Busy human_has_control; release → app send works; yield=continue keeps control.
- non-controller app → not_controller; missing grant → PermissionDenied; machine A lists and controls sessions on machine B through `mmux.call` (two in-process daemons or the fake fleet), denied without the grant on B.
- no prompt/tool text in any log line at debug (scan).
Break: let a non-controller send; the test must fail. Restore. CARGO_TARGET_DIR=/Users/calvin/projects/mmux-targets/f49.
