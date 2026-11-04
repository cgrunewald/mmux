# daemon: pane labels, OSC 7501 agent status, HC_TERMINAL_ID
Owns: `crates/mmuxd/src/osc.rs`, `crates/mmuxd/src/labels.rs`, `crates/mmuxd/tests/labels.rs`, `crates/mmux-proto/src/labels.rs`
Deps: h01-interfaces

Per CONTRACTS "Daemon side". Proto: methods + `PaneInfo.labels`/`agent_status` (serde default, old clients fine), event.
mmuxd: label store per pane (limits, persisted in the daemon journal so labels survive handoff/restore), OSC 7501 parse in the
scanner, pane env `HC_TERMINAL_ID` + `MMUX_HERDR=1`. Wiring lines in daemon.rs/pane.rs/lib.rs are allowed (report each).
Prove: `cargo test -p mmuxd --test labels`: set/get/clear, limits → InvalidParams, labels survive a handoff upgrade test harness,
OSC 7501 split across reads with BEL and ST, unknown keys ignored, env var visible in a spawned shell. Break the ST terminator.
