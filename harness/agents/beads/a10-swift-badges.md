# swift: agent badges in the sidebar, pane headers and status bar
Owns: `app/Sources/MmuxUI/AgentBadges.swift`, `app/Sources/MmuxUI/SidebarView.swift`, `app/Sources/MmuxUI/StatusBarView.swift`, `app/Sources/MmuxUI/PaneFrame.swift`, `app/Tests/approved/agents-badges.png`, `app/Tests/approved/dracula-agents-badges.png`, `docs/img/app/agents-badges.png`, `docs/img/app/dracula-agents-badges.png`
Deps: a09-ffi

Contract: §6 view fields (`SessionRow.agents`, `PaneHeader.agent`, `StatusView.agents`), §8 ids, docs/design.html sidebar/status styling.

Goal: at a glance, which sessions/panes have agents working or waiting, on every machine.
1. Sidebar session row: right-aligned compact badge (`◆1` in warn colour, `●2` spinner-dot in accent that pulses unless reduced motion, `✓1` for unseen done); reports frame as `sidebar.agents:<host>/<session>`.
2. Pane header: chip `claude · needs you · 1m` (state colour; heuristic source drawn dimmer + `~`), id `pane.agent:<host>/<pane>`.
3. Status bar: `status.agents` text, click runs `agents open`.
4. Theme tokens only (no literal colours); truncation keeps the badge, eats the branch.

Prove: `scripts/build-app.sh`; `scripts/vm-run.sh 'ONLY="agents-badges dracula-agents-badges" scripts/ui-test.sh'` produces the shots; look at them, then `APPROVE=1` the same run; `ctl find sidebar.agents` in the run's drive log returns ≥ 3 ids. Break: draw the badge without reporting its frame; the `find` check must fail. Restore.

Done: approved PNGs committed, existing ui-test states unaffected (`scripts/vm-run.sh 'ONLY="default focus agent" scripts/ui-test.sh'` passes).
