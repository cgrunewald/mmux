# wiring: screen watching, byte counts and typed input reach the agent engine
Owns: `crates/mmuxd/src/agents/mod.rs`, `crates/mmuxd/src/pane.rs`, `crates/mmuxd/src/daemon.rs`, `crates/mmuxd/src/server.rs`, `crates/mmuxd/tests/agents_wiring.rs`
Deps: a02-skeleton, a03-engine, a06-screen

Contract: CONTRACTS §3 (timing), §5 (sources), a02/a03/a06 close reasons (`bd show mr-6i6 mr-2iy mr-p97`).

Goal: close the gaps a02, a03 and a06 left between them, so the screen heuristic and done→idle work live in a real mmuxd.
1. **Watch agent panes**: the registry calls `PaneHandle::agent_watch(Some(Watch::from(&timing)))` when a pane becomes an agent (any source), `agent_watch(None)` when it goes gone, and re-sends on `agent.configure` timing changes and after a re-exec handoff restore. Unwatched panes stay at zero cost (a06's test keeps passing).
2. **Byte counts**: `PaneNote::AgentScreen` carries `output_bytes: u64` (from a06's `ScreenNote.output_bytes`) instead of / beside `active`; `agents_on_screen` passes the real count to `Obs::Screen.output_bytes`.
3. **Typed input**: the `Call::PaneWrite` arm in daemon.rs and client INPUT frames in server.rs call `agents_on_input(pane)`. Paste bytes count as input.
4. **Gone on exit**: on pane exit/removal, call engine `remove` right away (not just on the 250 ms tick).

Proof: `cargo test -p mmuxd --test agents_wiring` over a real in-process daemon with tests/fixtures/agents/fake-agent.py, with no OSC and no hooks. (a) The fake claude prints steadily, then gets `working` from the screen source. It then goes quiet with a `(y/n)` prompt and becomes `blocked`. (b) A done agent (via report) goes `idle` after a `pane.write`. (c) `pane.kill` gives `gone` within 100 ms. Plus `cargo test -p mmuxd` all green, and clippy -D warnings.
Break: drop the `agent_watch(Some(..))` call. Case (a) must fail.
