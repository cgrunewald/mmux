# swift: the Agents inspector tab (every agent across machines; enter focuses)
Owns: `app/Sources/MmuxUI/AgentsView.swift`, `app/Tests/approved/agents-view.png`, `app/Tests/approved/agents-view-needs.png`, `app/Tests/approved/paper-agents-view.png`, `app/Tests/approved/agents-legacy.png`, `docs/img/app/agents-view.png`, `docs/img/app/agents-view-needs.png`, `docs/img/app/paper-agents-view.png`, `docs/img/app/agents-legacy.png`
Deps: a09-ffi

Contract: §6 `AgentsView`, §8 ids (`insp.agents.*`), RelayView.swift as the exemplar (same row drawing, ids, hit-testing).

Goal: an inspector tab listing every agent: state glyph, label, session, machine dot + name, branch/cwd, time in state (ticks every second without a model round trip), detail line for blocked; filter pills; legacy banner; empty view. Click or Enter on a row → focus that pane (intent from the model); ↑/↓ move selection. Reports every row/filter frame by id.

Prove: `scripts/build-app.sh`; `scripts/vm-run.sh 'ONLY="agents-view agents-view-needs paper-agents-view agents-legacy" scripts/ui-test.sh'`; review, then APPROVE; in the drive log, `ctl click --el insp.agents.row:<blocked pane>` makes that pane `focused` in `ctl tree`. Break: map Enter to the wrong row index; the focus assertion must fail. Restore.

Done: 4 approved PNGs, focus check passes.
