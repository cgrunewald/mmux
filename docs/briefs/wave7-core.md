# Wave 7 — core/ffi backlog (Rust only). Tasks: live-diff wiring, I3, G8, N3(core), X4(core), Z8, Y3, Y4, K3(core), N4, S3(Rust half), H3
Own: crates/mmux-model, crates/mmux-core, crates/mmux-ffi, crates/mmux-cli (non-test src), plugins/nvim (new, Lua).
Do NOT touch app/ (Swift agent), crates/mmuxd or e2e/ (infra agent; if you need a daemon change write it in your report).
Spec: task table in docs/design.html (grep '\["Y3"' etc.) + the sections they cite. docs/ffi-api.md is the FFI contract —
add new fields there (additive only; never rename existing fields, the Swift agent decodes them).
1. Live diffs: core opens Changes/diff resources by calling git.diff on the daemon (not only fixture). Follow-up from UX1-core.
2. I3: inspector tabs, pinning, follow-focus, per-workspace persistence; mmux:// scheme backed by daemon FETCH.
3. G8: diff display rows incl aligned side-by-side; hunk actions (stage/unstage/discard) as intents → daemon.
4. N3 core: hunk click / file double-click → nvim.open on the right host; focus pane or insert split.
5. X4 core: normalize plugin view schema → view model (tree/list/table/markdown/form) + actions → intents.
6. Z8: ⌃S a wait-message with context (pane text, selection, inspector resource), say/notify; `mmux skill install`.
7. Y3: Ghostty config passthrough, per-host settings, worktree root config, [hooks]. Y4: layout.get/put session layouts, LWW.
8. K3 core: CLI → running app socket so `mmux <cmd>` drives the UI (test with the headless core, not the app).
9. N4: plugins/nvim mmux.nvim (Lua): buffer/cursor/diagnostics notifications → daemon; test with headless `nvim --headless`
   (fine on host — nvim is not a mux) against a test daemon you start and stop yourself.
10. S3 (Rust half) + H3: benches — byte stream through the C ABI callback (target 50 MB/s), key_event→INPUT p99,
   100 idle panes CPU, cat 1GB throughput, keystroke p99 over ssh to docker atlas. Record numbers.
Tests for everything; proof files docs/proof/<ID>.txt. Follow common.md HOST SAFETY.
