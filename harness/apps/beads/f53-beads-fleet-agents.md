# beads-fleet on agent sessions: workers start interactive, steerable Claude sessions tagged with the bead, claim/complete through injected MCP tools; fleet tests with fake harnesses; opt-in real smoke
Owns: `apps/beads-fleet/**`, `crates/mmux-fakefleet/tests/agent_fleet.rs`, `scripts/agent-smoke.sh`
Deps: f51-sdk-agents, f47-test-timers

Contract: CONTRACTS §17; design's beads-fleet worker loop (keep design-diff meaningful: update the design snippet in docs/apps.md and the check together).

Goal:
1. Worker: `app.agents.start({harness: config.harness ?? "claude", prompt, cwd, tags: {bead: id}, tools: [bead_done, bead_note], yield: "pause"})` — interactive (no `-p`); the agent calls `mmux__beads-fleet__bead_done` to finish; lease renew while the session works; human takeover pauses renew-driven timeouts (lease kept while mode=human).
2. Board panel and status item show sessions per bead (via tags).
3. Fleet test (fakefleet, fast timers): 6 beads on 3 nodes with fake-claude and fake-codex mixed; each bead's session tagged; done via MCP tool exactly once; a human keystroke on one session → it pauses, others continue, release → it completes; kill an agent mid-bead → reclaim + new session; `mmux agents ls --tag beads-fleet/bead=<id>` finds it.
4. `scripts/agent-smoke.sh`: OPT-IN only (refuses unless MMUX_AGENT_SMOKE=1), runs one real `claude` and one real `codex` session against a temp repo with one tiny bead, prints the event log; never in CI, never run by workers (the user runs it; it uses their account).
Prove: run.sh green 3× with 0 FLAKY and 0 leftovers; break: make bead_done skip the lease check → exactly-once fails. Restore. CARGO_TARGET_DIR=/Users/calvin/projects/mmux-targets/f53.
