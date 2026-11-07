# swift consent + contributions (D2 + consent): the install consent sheet, status-bar items, palette entries, pane badges, notifications, Keychain callbacks
Owns: `app/Sources/MmuxUI/ConsentSheet.swift`, `app/Sources/MmuxUI/AppContrib.swift`, `app/Tests/approved/apps-consent.png`, `app/Tests/approved/apps-status-item.png`
Deps: f34-ffi-apps

Contract: CONTRACTS §9.4, §12.1, §12.3, §0.8; patterns: `AgentBadges.swift` (badges, status item), `app/Sources/mmux/AgentAlerts.swift` (notifications, `MMUX_ALERTS=log`), the connect sheet in `RootView.swift`. Load `diptych-design`.

Goal: everything the user approves or glances at.
1. `ConsentSheet`: on `app_consent` → sheet over the window: app name/version/source (folder path or `git url @ sha8`), per machine rows (roles, grants with plain-language one-liners, e.g. `pane.spawn — open terminals`, talk lines, drivers with sha8, secrets), `added` items highlighted when updating, per-grant toggles (`sheet.consent.grant:<node>:<grant>`), Approve (default button, disabled while nothing is selected) / Cancel → ctl-equivalent answer intent; Esc = Cancel. Long lists scroll; ≤ 640 pt tall.
2. `AppContrib`: status-bar items from `StatusView.apps` (`status.app:<app>`, click → open the app's first panel or the Apps tab); palette entries come from the model (no Swift work beyond rendering); pane badges (`pane.appbadge:…`) next to agent badges; `app_notify` → the same notification path as agent alerts (respect `MMUX_ALERTS=log`); Keychain `secret_get`/`secret_set` callbacks (service `mmux.fleet`, account `<app>/<name>` or `fleet.key`).

Prove: `scripts/build-app.sh`; `scripts/vm-run.sh 'ONLY="apps-consent apps-status-item" scripts/ui-test.sh'` → look, approve; a ui-test step `ctl click sheet.consent.grant:forge:pane.spawn` then `sheet.consent.approve` → `check_for` the answer has `deselected:[["forge","pane.spawn"]]`; `MMUX_ALERTS=log` notification line for a fixture `[ui] notifications` signal; Keychain round trip test in the VM (`scripts/vm-run.sh 'MMUX_KEYCHAIN_TEST=1 <app binary> --keychain-selftest'`: set/get/delete one item under a test service name, never `mmux.fleet`). Break: make Esc approve; the Esc step (`check_for` cancel) must fail. Restore.

Done: PNGs approved after looking.
