# Final fix round — SWIFT owner (app/, scripts/ui-test.sh)
Your findings: rendering/interaction in Swift. From visual: diff-split blocker (left-aligned code, indentation, old/new
line numbers, no 25-char truncation — horizontal scroll or wrap per mock), stray hollow cursor after nvim statusline
(check whether core sends cursor there; if so tell the Rust agent), pane-header baseline alignment with traffic lights
and inspector tabs, pane-state header text (see decisions), page tab styling (no white card in dark inspector — follow
theme), terminal grid must wrap at pane cols (fanout.rs:142 clipped), plugin-invalid friendly error + recovery action,
light/dark theme coverage: add ui-test states for palette/picker/connect/diff/plugin in paper (and one dark theme).
From QA: B3 plugin form (state persists across inspector hide/show, ⏎ submits, Add button has an element frame),
M8 inspector tab strip overflow (scroll/overflow menu, never covers +), palette/which-key/sidebar at small window
sizes (700×450: clamp/scroll, no overlap), any other Swift-side items. Coordinate with the Rust agent via docs/ffi-api.md.
Read docs/briefs/fix-final-common.md first. End with full `scripts/vm-run.sh 'scripts/ui-test.sh'` → all PASS.
