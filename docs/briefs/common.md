## Common rules (apply to every mmux build agent)
- Repo: /Users/calvin/projects/multimachinemux. Cargo workspace (members = crates/*). Spec: docs/design.html (long; grep `<h2 id=` to navigate). Build log: docs/BUILD.md. Proof ledger: docs/proof.js + docs/proof/*.txt.
- NO copyleft code or crates (see THIRD_PARTY.md). NEVER open ~/scratch/herdr or any AGPL/GPL/LGPL source. If you need behaviour that only exists in copyleft code, clean-room it from public specs.
- Do NOT git commit or open PRs.
- Stay inside the directories you own (listed in your brief). Other agents work in parallel on other crates. If you need a change in a crate you don't own, write it down in your report instead of editing.
- Use existing crates: crates/mmux-proto (wire types/codec), crates/mmux-vt (libghostty-vt wrapper). Read their pub API (src/lib.rs) before using them.
- Every feature you build needs automated tests that pass. Write proof files docs/proof/<TASKID>.txt containing: what was built, the exact commands, and pasted test output (names + pass counts). Don't edit docs/proof.js (orchestrator owns it).
- Linux builds: `cargo zigbuild --target aarch64-unknown-linux-musl` (cargo-zigbuild installed; zig via `mise exec zig@0.16.0 --`). Docker multi-host harness: scripts/e2e-up.sh, e2e/.state/ssh_config, hosts atlas/forge/prod-box(bastion+corp-ssh). See docs/proof/E2E-harness.txt.
- Final reply: SHORT (≤30 lines): done/not done per task id, test counts, spec deviations (each with reason), and follow-ups.
- HOST SAFETY (user rule, after herdr crashed on the host): NEVER launch mmux.app, post input events, move the mouse,
  activate apps, or run UI/ctl tests on the host Mac. All app/GUI/ctl/ux-compare/ui-test runs go in the macOS VM
  (tart, see docs/proof/VM-harness.txt / scripts/vm-*.sh). Linux hosts stay in docker. Kill any daemons you start.
- NEVER run `herdr`, `tmux` or `zellij` on the host (a herdr client would talk to the user's live herdr server). Nested-mux
  tests run those programs inside docker hosts only. Never kill/signal processes you didn't start (no broad pkill on host).
- Waiting: never write `until ! pgrep -f "<x>"` loops — pgrep -f matches the loop's own command line, so it never exits.
  Run the long job itself with run_in_background and wait for its notification, or poll a pidfile/`kill -0 $PID`.
- Disk: don't create full repo clones with their own target/ (one cost 42 GB). Reuse the main target/ or remove your
  scratch workspace when done. Check `df -h /` before big builds.
