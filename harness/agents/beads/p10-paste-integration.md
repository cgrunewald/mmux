# paste integration: bytes land on the right machine with the same sha, the pane gets the path; docs
Owns: `crates/mmux-ffi/tests/paste_e2e.rs`, `scripts/paste-demo.sh`, `docs/paste.md`, `harness/agents/check`, `docs/agents.html`, `crates/mmux-ffi/src/paste.rs`
Deps: p06-clip-shim, p07-clip-app, p09-herdr-paste, a17-integration

Contract: §10–§12.

Goal: one demo with real binaries and two daemons (`mac`, `atlas`, separate temp HOMEs):
1. `ctl`-less core path (`paste_e2e.rs`): paste a 4 MiB PNG + a TIFF (converted by a test helper equivalent to Swift's) into an atlas pane running fake `claude` → files under atlas's cache with matching sha; the pane input contains both quoted paths in one bracketed paste; a mac pane → local copy, no `file.put` seen.
2. Old daemon (caps without `files`) → error toast, nothing typed.
3. Clipboard bridge (Linux host only; skip with a printed reason on macOS): bridge on, Ctrl+V into the pane, `xclip -selection clipboard -t image/png -o | sha256sum` in that pane equals the Mac image's sha; without the Ctrl+V → exit 1.
4. herdr `terminal paste-image` drives the same path.
5. VM: `scripts/vm-run.sh 'ONLY="paste-progress paste-old-daemon" scripts/ui-test.sh'` PASS.
6. Negative control: `MMUX_PASTE_NEGATIVE=corrupt` (test-only env in ffi paste.rs, ≤ 3 lines, commented) flips one byte of the last chunk; step 1 must FAIL with `sha256 mismatch` and nothing typed; `paste-demo.sh` exits non-zero naming step 1.
7. `docs/paste.md`: how paste works, where files go, limits/cleanup, the bridge and exactly what it does and does not cover (Claude Code via xclip/wl-paste on Linux; not Codex's native clipboard, not macOS remotes, not nested ssh). Add the paste stages to `harness/agents/check`; update `docs/agents.html` statuses.

Prove: `harness/agents/check` passes (agents + paste stages); `scripts/paste-demo.sh` passes 3 times; negative control fails at step 1 for the expected reason.

Done: all green; real output trimmed in the close reason.
