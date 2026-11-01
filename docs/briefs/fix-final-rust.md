# Final fix round — RUST owner (mmux-model, mmux-core, mmux-ffi incl. fixture/ctl, mmux-proto additive)
Your findings: everything whose root cause is state, logic, layout geometry, keymap, ctl, fixture or theme data. From QA:
B1, B2, M1 (min pane size, balance), M2 (resize mode no fallthrough), M3 (handle element ids/hit rects), M4, M5, M6,
M7 (picker element tree), M9–M14 (PR/log tab loading, rename-tab + new-worktree prompts, sidebar session click,
empty-workspace state, ⌃S inside palette, toast expiry + config error clearing), plus the approval-prompt-in-offscreen
issue (offscreen+require_approval must be testable: ctl can answer approvals in fixture/test mode). From visual: paper
theme terminal palette, nightfall/any theme accent collisions, host-state consistency, exited/dead actions model,
agent overlay lifetime. Coordinate with the Swift agent through docs/ffi-api.md (additive fields only).
Tests for each (model/ffi tests), then VM journeys. Read docs/briefs/fix-final-common.md first.
