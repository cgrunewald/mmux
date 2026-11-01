# Final fix round 2
Inputs: docs/ux/REVIEW-final-visual-2.md and docs/ux/REVIEW-final-qa-2.md. Every open item (NOT FIXED + new findings,
majors AND minors/nits) gets FIXED (with proof) or REJECTED (spec clause) in docs/ux/FIXES-final.md under "Round 2".
Orchestrator decisions:
- Machine colors: pick per-theme machine palettes whose hues are ≥40° from every status color (needs/attention yellow,
  error/deletion red, success green) and from each other; verify numerically (ΔE2000 ≥ 30 vs status colors) in a test.
- "needs input" text must show on the session row whenever attention is set (regression N1-visual).
- Connect sheet uses the host's real machine color (not the offline-dimmed one); Verify contrast ≥ 4.5:1.
- Hunk single click → nvim.open is spec'd (N3 task: "Hunk click … → nvim.open; focus pane") — keep it, but the
  diff keys s/u must act on the diff while the inspector has keyboard focus: inspector keeps focus unless the user
  double-clicks; REJECT only the "opens editor" part citing the spec.
- Clean worktree: "No changes" empty state, no live Stage all.
- Min pane size applies to BOTH split directions; refuse with a toast at the limit.
OWNERSHIP: Rust agent = model/core/ffi/fixture/themes/keymap/ctl (V8, N1-visual, N2, M1, M6, m2, m12, split-burst→tabs,
⌃S literal inside prompts, approve bogus group → ok:false, signed-out host reconnect from sidebar, unified-diff old/new
line numbers N6 if core-side). Swift agent = palette row click (QA N1), split-diff wrap indent (N3), which-key layout (N4),
scroll track (N5), PR markdown rendering, plugin priority control sends text_field_focus, other drawing items.
Protocol: Rust finishes and writes "RUST R2 DONE" at the end of its FIXES section; Swift codes in parallel but does its
final REBUILD_CORE=1 + full `scripts/vm-run.sh 'scripts/ui-test.sh'` + all QA journeys only after that marker.
HOST SAFETY (docs/briefs/common.md) absolute.
