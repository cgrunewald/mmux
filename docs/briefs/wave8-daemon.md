# Wave 8 — daemon follow-ups from wave 7
Own: crates/mmuxd (except upgrade/handoff, dist, service files — infra agent), crates/mmux-proto (additive only).
1. git.discard method (hunk + file), typed in mmux-proto; mmux-core currently calls it raw — keep wire-compatible.
2. layout.put → emit session.changed with the layout blob so other clients adopt it (LWW); test with two clients.
3. nvim: on connect call nvim_set_client_info; map mmux_buffer / mmux_cursor / mmux_diagnostics notifications from
   plugins/nvim to host events (nvim.buffer, nvim.cursor, nvim.diagnostics); typed in proto; test with nvim --headless.
4. Idle CPU: 100 idle panes cost mmuxd 3.3% of a core — find the polling/timer (profile; e.g. per-pane timers, git poll,
   program detection) and make idle ≈0 (<0.3%). Re-run the H3 idle bench and record before/after in docs/proof/H3.txt.
Tests for each; proof docs/proof/W8-daemon.txt. Follow common.md HOST SAFETY.
