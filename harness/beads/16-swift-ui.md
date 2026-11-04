# swift-ui: draw the Relay inspector tab and status item
Owns: `app/Sources/MmuxUI/RelayView.swift`, `app/Sources/MmuxUI/StatusBarView.swift`, `app/Tests/approved/relay*.png`, `docs/img/app/relay*.png`, `scripts/ui-test.sh`
Deps: 15-ffi

Draw `InspectorContentView.relay` natively in the existing inspector visual language (read `InspectorBodies.swift`, `InspectorView.swift`, `docs/mocks.html`, the approved shots in `app/Tests/approved/`): sections Nodes / Bridges / Activity / Rules; host color dots; bridge row with state pill, stats line, error line, and a kill (×) button that sends the bound command; feed as a compact monospaced table, denied rows in the warn color with the allow hint selectable/copyable; config error banner; EmptyView. Status bar: draw `status.relay` on the right before the context, using existing status item styling. Every control reports its frame with the element ids from the model (ctl `click --el` must work). All themes (default, paper, dracula, nightfall).

Add ui-test states `relay` and `paper-relay` (fixture with `relay.json`; open the tab with `@intent {"intent":"command","text":"relay open"}`) and `relay-empty`.

Prove (VM only, never on the host): `scripts/build-app.sh` on the host, then `scripts/vm-run.sh 'ONLY="relay paper-relay relay-empty" scripts/ui-test.sh'`; look at every shot yourself (Read the PNGs), fix what is off (alignment, truncation, contrast), then approve with `APPROVE=1` and re-run to show they match; also run the full `scripts/vm-run.sh 'scripts/ui-test.sh'` and confirm no previously approved shot changed. A ctl `click --el insp.relay.kill:<id>` in the VM produces the kill effect (assert via the fixture's event log or the view). Break the kill binding once and show the ctl check fails.
