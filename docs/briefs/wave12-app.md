# Wave 12 — last app tasks: X4 plugin tab, A6 reconnect states, Z10 --os, polish gaps
Own: app/, crates/mmux-ffi (fixture, ctl), crates/mmux-model (layout/fixture-facing only), scripts/ui-test.sh.
A throughput agent edits mmuxd bridge + mmux-core src/conn/**; a WASM agent edits mmux-plugin-host — stay out.
ALL GUI/ctl runs only in the VM: scripts/vm-run.sh '<cmd>' (build on host first; one VM run at a time, lock is automatic).
1. X4: fixture gets real plugin tabs (inspector tab per plugin view: tree, table, form, markdown, invalid) so the 5
   plugin-* ui-test states show the right tab title; then shoot, review, APPROVE only if polished.
2. A6: stale / dead / exited / reconnecting pane states rendered from the core view model (overlay per spec §11/§12).
   Add fixture switches + ui-test states (pane-stale, pane-dead, pane-exited, reconnecting); review + approve.
3. Z10: `mmux ctl --os` — CGEvent pointer move/click/keys system-wide, Accessibility permission required, off by default
   (config + flag), returns {hit, rect, state_after} like the synthetic path. Test it ONLY in the VM: grant Accessibility
   to the test binary inside the guest (e.g. `lume sip` / TCC as needed — VM only, never on the host) and run an e2e that
   clicks a real element of the app by element id via --os and verifies state_after. Never post CGEvents on the host.
4. Polish gaps from round 3: right-column split ~8pt higher than mock (core layout), diff sub-header machine-color dot,
   long nvim lines end in "…" instead of clipping (if the spec/mock says so; else leave).
Re-run the whole suite in the VM at the end (`scripts/vm-run.sh 'scripts/ui-test.sh'`): all states PASS.
Proof: docs/proof/X4.txt, A6.txt, Z10.txt (append), UI-VM.txt (append the final run). Follow common.md HOST SAFETY.
