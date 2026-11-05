# integration: fake agents over real mmuxd daemons end to end, negative control, VM states, docs
Owns: `crates/mmux-ffi/tests/agents_e2e.rs`, `scripts/agents-demo.sh`, `harness/agents/check`, `docs/agents.md`, `docs/agents.html`, `crates/mmuxd/src/agents/engine.rs`
Deps: a03-engine, a04-procscan, a06-screen, a10-swift-badges, a11-swift-agents-view, a12-swift-alerts, a13-hooks, a14-cli, a15-bus, a16-herdr-feed

Contract: all of §3–§9.

Goal: one journey with real binaries (`target/debug/mmux`) and two daemons `mac` + `atlas` (each its own temp HOME/socket/state), fake agents in a temp bin:
1. atlas: `claude --script work:2,ask` (no OSC, no hooks) → Process presence, Screen working → blocked after quiet. `mmux agents ls --json` shows `source: screen`.
2. mac: `claude --osc --script work:1,done` → Osc working → done.
3. mac: `mmux agents hooks install claude` (temp CLAUDE_CONFIG_DIR) + `claude --hook-cmd` → Hook states arrive via `mmux agents report`.
4. Precedence: atlas pane gets `OSC 7501 state=idle` while its screen still shows `(y/n)` → state idle, source osc, and stays idle through 2 more quiet cycles.
5. `mmux agents watch --json` saw every transition in order; the `agent-notify` hook ran once for the blocked one.
6. `agents_e2e.rs`: the same journey in-process through mmux-ffi core: `ctl agents` rows, one `agent_alert` for the blocked/done transitions, none for the focused pane, dock badge counts, herdr `DataSnapshot.agents` equals the rows.
7. Negative control: `MMUX_AGENTS_NEGATIVE=flat` (test-only env read in engine.rs: ≤ 3 lines, commented) makes every tier equal (latest wins). Step 4 must then FAIL and the demo exit non-zero naming step 4.
8. VM: `scripts/vm-run.sh 'ONLY="agents-badges agents-view agents-view-needs agents-alert agents-legacy paper-agents-view dracula-agents-badges" scripts/ui-test.sh'` all PASS; full `scripts/ui-test.sh` has no new failures.
9. `docs/agents.md` user guide: what is detected and how sure, the table + config, hooks install, notifications, CLI, bus rule, old daemons. Update `docs/agents.html` bead statuses.
10. `harness/agents/check`: build, clippy, `cargo test --workspace` (flaky rerun as harness/check), `scripts/agents-demo.sh`, negative control expecting failure at step 4.

Prove: `harness/agents/check` passes; `scripts/agents-demo.sh` passes 3 times in a row; the negative control fails at step 4 for the expected reason; real output trimmed in the close reason.

Done: all of the above, docs reviewed for concision.
