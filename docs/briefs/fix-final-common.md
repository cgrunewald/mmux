# Final review fix round — shared rules
Inputs: docs/ux/REVIEW-final-visual.md (V-findings, 33) and docs/ux/REVIEW-final-qa.md (QA findings, 31; journeys in
docs/ux/qa/, runner docs/ux/qa/run-journey.sh). Every finding in your ownership gets exactly one outcome, written to
docs/ux/FIXES-final.md under your section: FIXED (test/journey/state that proves it) or REJECTED (cite the spec clause
or mock that makes the current behavior correct). No silent skips.
Orchestrator decisions (apply these):
- Pane state (dead/stale/exited/reconnecting): keep it in the pane HEADER (header is the pane's chrome per the mock),
  but as plain colored text, no bordered pill; never truncate host/path to make room — drop the branch first.
  Exited/dead panes show actions: "⏎ restart · ⌃S x close" (wire them as intents), and no live cursor.
- Host state must be consistent everywhere (sidebar, pane header dot, session-row dots, status bar): one source in core.
- "claude is driving" + ghost pointer clear when the agent's command completes (+ short linger ≤1.5 s), and `say` text
  expires; hover alone must not claim "opening …".
- Destructive palette actions (close tab, kill session, discard) require confirmation; "close" query ranks Close pane first.
- Themes: terminal 16-color palette per theme (paper must meet WCAG AA 4.5:1 for text colors on its bg); status/attention
  colors must never equal a machine color in any built-in theme (machine color is the only accent).
- Fixture mode must exercise real code paths: fixture worktrees exist so git actions (stage/unstage/discard/open) work.
- ctl replies: errors return ok:false with a message; hit/state_after must be correct (tests).
HOST SAFETY (docs/briefs/common.md) is absolute: GUI only via scripts/vm-run.sh. Re-run affected journeys + ui-test in the
VM; re-approve only images that you have looked at and that are correct.
