# engine: the pure agent state machine with source precedence, debounce and coalescing
Owns: `crates/mmuxd/src/agents/engine.rs`, `crates/mmuxd/tests/agents_engine.rs`
Deps: a01-interfaces

Contract: §4 "State machine" + "Precedence" (all 4 rules), §3 `AgentTiming`.

Goal: `Engine::observe(pane, Obs, now_ms) -> Option<Change>` and `Engine::tick(now_ms) -> Vec<Change>`, no I/O, no clock reads (fake clock = the `now_ms` argument).
1. Presence: Process match must hold `appear_ms` before the agent appears; gone after `gone_ms` without a match; Osc/Report create immediately; pid change resets tiers.
2. State tiers Osc > Hook > Screen; a lower tier never overrides; `Input` turns `done → idle` always.
3. Heuristics (only when enabled and no explicit tier spoke): active output (≥ 16 B in `active_window_ms`, ignoring output ≤ 300 ms after input) → working; quiet ≥ `quiet_ms` → `screen_match` on the tail: blocked / idle-or-done (done iff worked ≥ `min_work_ms`) / stay working.
4. Coalescing: ≤ 1 change per pane per `coalesce_ms` (latest wins, flushed by `tick`), except into blocked/done and gone (immediate).

Prove: `cargo test -p mmuxd --test agents_engine` — table-driven, each case a list of `(t_ms, Obs)` and the expected `Change`s: flicker `claude --version` (300 ms) never appears; Osc blocked then Screen working → stays blocked; Hook working then Osc idle → idle, later Hook working ignored; Screen-only working → quiet 4 s + `(y/n)` tail → blocked; echo within 300 ms ignored; done → Input → idle; 10 working/idle flips in 200 ms → 1 change after coalesce, but a blocked in the middle is emitted at once; heuristics off → Screen ignored. Break: swap Hook and Screen tier ranks; the "Hook working, then Screen idle" case must fail. Restore.

Done: ≥ 15 cases green; clippy clean; close reason lists the case names.
