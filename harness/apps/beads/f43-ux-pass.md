# ux pass: look at every apps surface in the VM with real data, fix what reads badly, re-approve shots
Owns: `app/Sources/MmuxUI/AppsView.swift`, `app/Sources/MmuxUI/WebPanel.swift`, `app/Sources/MmuxUI/ConsentSheet.swift`, `app/Sources/MmuxUI/AppContrib.swift`, `app/Resources/mmux-app-bridge.js`, `app/Tests/approved/apps-view.png`, `app/Tests/approved/apps-view-logs.png`, `app/Tests/approved/apps-view-failed.png`, `app/Tests/approved/apps-old-daemon.png`, `app/Tests/approved/paper-apps-view.png`, `app/Tests/approved/apps-panel.png`, `app/Tests/approved/dracula-apps-panel.png`, `app/Tests/approved/apps-consent.png`, `app/Tests/approved/apps-status-item.png`, `apps/fleet-health/web/`, `apps/beads-fleet/web/`, `docs/img/apps/`
Deps: f35-swift-apps-view, f36-swift-webpanel, f37-swift-consent-contrib, f41-integration

Contract: CONTRACTS §12 (all), §2 (VM only); load `diptych-design` and run `diptych-review` on the surfaces; existing shots in `docs/img/app/` for the house style.

Goal: the apps surfaces look and read like the rest of mmux.
1. In the VM: `scripts/vm-run.sh 'scripts/fleet-demo.sh & …'` — the app against the demo fleet (headless fake fleet inside the VM, app pointed at it) with beads-fleet and fleet-health installed; walk: install via the consent sheet (fresh + update with an added grant), Apps view (healthy, one crash-looping, one old daemon, logs), both panels in all four themes, status items, palette commands, pane badges, a notification. Screenshot each (`scripts/vm-run.sh` screenshot path used by `scripts/ui-test.sh`).
2. `diptych-review` findings P0–P2 fixed in the owned files; P3 listed in the close reason.
3. Copy: grant one-liners, empty states, error banners (`placement_frozen`, `old daemon`, `consent required`) in plain words; numbers aligned (tabular), no truncated app names at 1280×800.
4. Re-approve every apps PNG after looking (`APPROVE=1`), and write `docs/img/apps/*.png` (consent, apps view, beads board, fleet-health panel) for `docs/apps.md`.

Prove: `scripts/vm-run.sh 'ONLY="apps-view apps-view-logs apps-view-failed apps-old-daemon paper-apps-view apps-panel dracula-apps-panel apps-consent apps-status-item" scripts/ui-test.sh'` PASS after approval; full `scripts/vm-run.sh 'scripts/ui-test.sh'` no failures; `scripts/vm-run.sh 'scripts/webpanel-sandbox-test.sh'` still green; `harness/apps/check` still green. Break: set the consent sheet's added-grant highlight to the normal row style; `apps-consent` must FAIL against the approved PNG. Restore.

Done: close reason lists each fix (before → after, one line each) and links the new `docs/img/apps/` files.
