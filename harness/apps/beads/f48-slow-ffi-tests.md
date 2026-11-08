# slow ffi tests: clip, paste, paste_e2e, paste_hard and agents_e2e each take 1–3+ min per test under nextest; make them fast without weakening them
Owns: `crates/mmux-ffi/tests/clip.rs`, `crates/mmux-ffi/tests/paste.rs`, `crates/mmux-ffi/tests/paste_e2e.rs`, `crates/mmux-ffi/tests/paste_hard.rs`, `crates/mmux-ffi/tests/agents_e2e.rs`, `crates/mmux-ffi/tests/common/**`
Deps: f41-integration, f47-test-timers

Why: nextest (d4381c8) on mmux-ffi + mmux-fakefleet + mmuxd: 562 passed in 255 s, but 18 tests were SLOW (>60 s, several >180 s) — all in these files. Each test starts its own daemons (cold debug mmuxd start under load), waits on production timers (paste upload/stall timeouts, the 3 s clip window, 2 s rate limit, agent poll intervals) and fixed sleeps.

Goal:
1. Profile one run per file: where the time goes (daemon start, waits, sleeps, timeouts). Put the table in your close reason.
2. Share expensive setup where tests don't need isolation (one daemon pair per binary via a fixture, fresh panes/sessions per test), keeping kill-on-drop + a post-run pgrep assertion (f41 adds these; build on them).
3. Replace fixed sleeps with waits on the actual condition; make production timeouts configurable via existing config (paste stall timeout, clip window, rate limit) and set short values in tests, defaults unchanged (unit test per default).
4. No assertion weakened; time-bound assertions scale with the configured timers.
Prove: before/after nextest wall time per file (target: no test > 30 s, each file < 60 s), 3 consecutive green runs, 0 FLAKY, 0 leftover processes; break: in clip, allow a paste with no Ctrl-V → must fail. Restore.
Shared non-test lines (config plumbing) marked `// f48`, listed in the close reason. CARGO_TARGET_DIR=/Users/calvin/projects/mmux-targets/f48.
