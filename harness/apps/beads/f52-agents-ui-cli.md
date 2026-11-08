# agents UI + CLI: session list with tags and filters, controller badge, human-takeover indicator and release, consent sheet shows the new grants and tool names; `mmux agents ls/tag/watch/release`
Owns: `crates/mmux-cli/src/agents_sessions.rs`, `crates/mmux-cli/tests/agents_sessions_cli.rs`, `app/Tests/approved/agents-sessions.png`, `app/Tests/approved/paper-agents-sessions.png`, `app/Tests/approved/agents-takeover.png`, `app/Tests/approved/apps-consent-agents.png`
Deps: f51-sdk-agents

Contract: CONTRACTS §17, §12 (UI element ids pattern).

Goal:
1. CLI: `mmux agents ls [--tag k=v] [--harness] [--state] [--node] [--all-nodes] [--json]`, `mmux agents tag <id> k=v … [--rm k]`, `mmux agents watch [filter]`, `mmux agents release <id>`, `mmux agents events <id> [--follow]`. Every command takes `--node <b>` / `--all-nodes` (§18, f55 plumbing). Exit codes per §13 mapping.
2. App (model + Swift): the Agents tab lists sessions per machine with harness, state, tags (chips), started_by, controller app badge; filter by tag; a "human has control" indicator on the pane header and the session row with a Release button; tag edit (add/remove) for users. Element ids in core's tree (so `ctl click` reaches every button — lesson from f35).
3. Consent sheet: `agents.spawn/control/approve/tag/tools` rows with plain-language lines; `agents.tools` lists tool names; `agents.approve` flagged as powerful.
Prove: CLI tests against an in-process daemon (list/filter/tag/release, JSON shape); VM ui-test states for the 4 approved shots (look at each, dark + paper where named); ctl click Release ends human mode (event seen). Break: drop the controller badge id → its check fails. Restore.
Shared lines `// f52` (InspectorView, AgentsView, ConsentSheet, mmux-model, ui-test.sh). CARGO_TARGET_DIR=/Users/calvin/projects/mmux-targets/f52.
