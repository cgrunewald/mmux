# screen: per-pane output activity and screen-tail sampling for the heuristic source
Owns: `crates/mmuxd/src/agents/screen.rs`, `crates/mmuxd/src/pane.rs`, `crates/mmuxd/tests/agents_screen.rs`
Deps: a01-interfaces

Contract: §4 "State machine" heuristics inputs, §3 `SCREEN_LINES`, §1 rule 8 (never log screen text).

Goal: the pane actor tells the registry what the screen is doing, cheaply.
1. `Activity` in the pane actor: bytes out per window, `last_output_ms`, `last_input_ms` (pane.write).
2. Only for panes the registry marks as agents (`watch` flag set via a `PaneOp`/note the actor reads): on the 100 ms tick, when quiet crosses `quiet_ms` (and then at most every 2 s while quiet), extract the last `SCREEN_LINES` non-blank lines of the visible screen (mmux-vt text) and send `PaneNote::AgentScreen{…}`; while active send at most one activity note per `active_window_ms`.
3. Zero cost for non-agent panes (no text extraction, no notes).
4. `PaneNote::AgentScreen` and its daemon.rs arm already exist (a01); do not edit daemon.rs.

Prove: `cargo test -p mmuxd --test agents_screen` with an in-process daemon: a watched pane printing every 200 ms yields activity notes ≤ 1 per window; after it prints `Do you want to proceed? (y/n)` and stops, one screen note with that line last arrives after ~quiet_ms; an unwatched pane producing output yields no notes; alt-screen content is what is sampled when the alt screen is active. Break: send screen notes for unwatched panes; the zero-cost assertion must fail. Restore.

Done: green; existing `cargo test -p mmuxd` suites that touch pane.rs still pass (name them); clippy clean.
