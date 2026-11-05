# swift: macOS notifications + dock badge for agents that need you or finished
Owns: `app/Sources/mmux/AgentAlerts.swift`, `app/Sources/mmux/AppDelegate.swift`, `app/Tests/approved/agents-alert.png`, `docs/img/app/agents-alert.png`
Deps: a09-ffi

Contract: §7 (rules 4–6), §1 stand-ins (`MMUX_ALERTS=log`, `MMUX_ALERT_LOG`), §8.

Goal: `Out::AgentAlert` → `UNUserNotificationCenter` request (title/body/thread id/sound from the JSON; userInfo = pane key); permission asked lazily on the first alert, denial remembered silently; click → `AgentAlertClicked{key}` intent + `NSApp.activate`; `Out::DockBadge` → `NSApp.dockTile.badgeLabel`. App active/inactive → `Intent::AppActive`. `MMUX_ALERTS=log`: append the alert JSON line to `MMUX_ALERT_LOG` and post nothing (the VM has no notification permission). No alerts in `--offscreen` fixture runs unless `MMUX_ALERTS=log`.

Prove: `scripts/build-app.sh`; `scripts/vm-run.sh 'ONLY="agents-alert" scripts/ui-test.sh'`: the fixture script blocks a pane; `check_for agents-alert` finds exactly one JSON line with the pane key; a simulated click (`ctl` intent `agent_alert_clicked`) focuses it; dock badge text in `ctl agents` drops from 2 to 1. Break: post the alert when the pane is focused (drop the suppression check in the model call path); the "focused → no line" half of check_for must fail. Restore.

Done: approved PNG, check_for passes, AppDelegate edits listed in the report.
