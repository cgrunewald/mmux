# SDK agents API (Rust + TS): start/attach/list/watch/tag sessions, typed events, control verbs, MCP tools with in-app handlers, human-takeover aware
Owns: `sdk/app-ts/src/agents.ts`, `sdk/app-ts/test/agents.test.mjs`, `crates/mmux-app-sdk/src/agents.rs`, `crates/mmux-app-sdk/tests/agents.rs`
Deps: f50-harness-adapters, f54-mcp-bridge

Contract: CONTRACTS §17 (all), §12.2 style for TS docs.

Goal (same surface in both SDKs, idiomatic per language):
- `app.agents.start({harness, prompt, cwd, model, args, tags, tools: [{name, description, input, handler, timeout}], yield})` → `AgentSession` handle; `app.agents.attach(sessionOrPane)`; `app.agents.sessions.list(filter)` / `get(id)` / `watch(filter)` (async iterator / Rust iterator+callback).
- handle: `events({since})` async iterator (typed kinds), `send`, `approve(id)`, `deny(id)`, `interrupt`, `stop`, `resume`, `tag({set, remove})`, `tools.add/remove`, `waitFor(state | predicate, {timeout})`, `waitDone()` (keeps today's AgentDone shape), `detach`.
- tool handlers run in the app process: the SDK serves `agent.tool.*` and dispatches by name; handler errors → isError; respects per-tool timeout.
- `Busy human_has_control` surfaces as a typed error with `retryAfterRelease()` helper; reconnect resumes `events` from the last seq.
- §18: everything above works on `app.machine(node)` and fans out on `app.machines(selector)` (f55 facade), e.g. `app.machines("*").agents.sessions.list({tags})`; tests cover a remote start + events + tool call from another node.
- Keep existing `agents.list/wait/waitDone` working (compat; mark legacy in docs).
- docs: `docs/apps.md` agents section with the examples from the design (claude session + approve Bash + tool).
Prove: both SDK test suites against an in-process daemon with fake-claude: start → events → approve → tool call handled in-app → waitDone; attach to a detected session; list/watch by tag; human takeover error + release; reconnect replay without gaps or dups. Break: drop the since-seq resume → the reconnect test fails. Restore. Re-vendor the TS SDK into apps/beads-fleet and apps/fleet-health (update README shas).
Shared lines `// f51` (index.ts exports, lib.rs mod). CARGO_TARGET_DIR=/Users/calvin/projects/mmux-targets/f51.
