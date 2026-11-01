# Review-2 fixes (daemon / plugin-host / git)
Read docs/proof/REVIEW-2.md fully. Fix every finding in your area with a regression test that fails before the fix:
F1 (plugin backpressure: per-plugin bounded queue + timeout, slow plugin gets dropped/marked lagging, never blocks the bus
or cwd→worktree/git refresh), F2 (gate resource.* and every event family by permission; default deny), F3, F4 (set
SessionState::Dead + notify), F5 (hunk ids independent of context lines, or re-diff with requester's context), F6
(pane.write / pane.read permissions actually work, scoped), F8 (restore never re-runs one-shot commands: only rules that
mark a program resumable; ssh with a remote command is not resumable), F9 (no command lines with secrets in journal/state:
store argv only for resumable programs, redact env-assignments/tokens), F10 (restored default shells are login shells),
plus the "missing" items in your area: per-repo worktree root + watch budget settings in mmuxd, `pr` resource kind
(via `gh` if present, else clear error), Client model populated, and the untested items you can test in docker
(exit_empty, ctl/MMUX_CTL scoping, embedded-hash check).
Own: crates/mmux-plugin-host, crates/mmux-git, and in crates/mmuxd ONLY: daemon.rs session/worktree code, journal/restore
modules, plugin wiring, resource wiring. Another agent (infra) owns mmuxd upgrade/handoff (H1), dist/service files and e2e/;
coordinate by keeping edits minimal and rebuilding often. Don't touch mmux-core/mmux-ffi/mmux-model/app.
Proof: docs/proof/REVIEW-2-fixes.txt (finding → test name → pass). Follow common.md HOST SAFETY.
