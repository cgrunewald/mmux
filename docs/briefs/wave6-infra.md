# Wave 6 — infra/daemon backlog (tasks S4 R3 R5 R9 K5-e2e H1)
Own: crates/mmuxd, crates/mmux-cli/tests, e2e/, scripts/ (except vm-*.sh, ui-test.sh, ux-compare.sh). Don't touch
crates/mmux-model, mmux-core src, mmux-ffi, app/ (other agents). Spec tasks table in docs/design.html (grep '\["H1"' etc).
1. S4: one static mmuxd for x86_64+aarch64 musl + universal darwin; size < 15 MB (strip, lto, opt-level=z if needed); scripts/dist.sh.
2. R3: launchd (macOS: only *generate + lint* the plist with plutil, never load it on the host) and systemd --user
   registration exercised in a systemd-capable docker image; `mmuxd upgrade`.
3. R5: finish harness; CLI bootstrap/attach/resume checks in docker.
4. R9 + K5 e2e: nested herdr + tmux over ssh in a fixture pane INSIDE docker: keys, mouse, resize, kitty graphics
   round-trip, reattach. herdr: install its released binary in the docker image (do not read its source, AGPL).
   If no Linux herdr binary is obtainable, do tmux+zellij and record herdr as blocked with the reason.
5. H1: re-exec upgrade handoff (fds passed to new mmuxd, panes survive) with an e2e test.
Run the full docker matrix (crates/mmux-cli/tests/matrix.rs + e2e) at the end; paste results.
Proof files docs/proof/<ID>.txt. Follow common.md HOST SAFETY.
