# swift apps view (D3): every app's instances on every machine with state, version, logs, restart, roll back
Owns: `app/Sources/MmuxUI/AppsView.swift`, `app/Tests/approved/apps-view.png`, `app/Tests/approved/apps-view-logs.png`, `app/Tests/approved/apps-view-failed.png`, `app/Tests/approved/apps-old-daemon.png`, `app/Tests/approved/paper-apps-view.png`
Deps: f34-ffi-apps

Contract: CONTRACTS §12.1, §12.3, §12.4; pattern = `app/Sources/MmuxUI/AgentsView.swift` and `RelayView.swift` (drawing, element ids, themes). Load the `diptych-design` skill.

Goal: the Apps inspector tab (`apps open`), AppKit, drawn like the Agents and Relay views.
1. Rows per app (name, version tree8, health dot, status text), expandable instance rows `role@node  state  age  restarts  version`, `old daemon · update mmuxd` banner per node, empty state (`insp.apps.empty`: "No apps · `mmux apps install <dir>`").
2. Actions per app and instance (restart, logs, roll back, remove, open panel) as buttons with §12.3 ids; remove and roll back confirm inline (no modal).
3. Logs pane for one instance (monospace, follows the tail, `sup` lines dimmed), from `logs_view`.
4. All four themes; keyboard: ↑/↓ move, ⏎ expand, `r` restart, `l` logs.

Prove: `scripts/build-app.sh`; `scripts/vm-run.sh 'ONLY="apps-view apps-view-logs apps-view-failed apps-old-daemon paper-apps-view" scripts/ui-test.sh'` → look at each PNG, then approve with `APPROVE=1` in the same VM command, re-run → PASS; `ctl click insp.apps.action:restart:beads-fleet/worker@forge` in a ui-test step produces the `AppAction` effect (check_for). Break: drop the instance element ids; the ctl click step must fail. Restore. Full `scripts/vm-run.sh 'scripts/ui-test.sh'`: no new failures besides f36/f37 states.

Done: PNGs approved after looking; close reason describes each shot in one line.
