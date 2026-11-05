# ffi: Engine in the app, mmux data bridge, display-list JSON
Owns: `crates/mmux-ffi/src/herdr.rs`, `crates/mmux-ffi/tests/herdr.rs`, `crates/mmux-herdr/src/lib.rs`
Deps: h03-theme, h04-layout, h09-herdr-api, h12-overlays

`Engine` assembly in lib.rs (wire layout + kit + render + events + api + overlay) and `EngineHandle` thread. In mmux-ffi:
`HerdrData` impl from the app's live model (CONTRACTS mapping: space = session, one tab, addresses, labels, agent status),
`run` → mmux commands/intents, `exec`/`hc` → daemon; C ABI per CONTRACTS "FFI + Swift"; DisplayList JSON with an svg table sent
once per id; text-measure callback. Model/palette commands `herdr layout <name>|off`, `herdr theme <name>`, `herdr reload`
(wiring lines in mmux-model command.rs/core.rs allowed, report each). A fixture mode for UI tests (fake data, fixed clock).
Prove: `cargo test -p mmux-ffi --test herdr`: start engine with the px fixture home, first frame contains Pane slots for each pane
and no Diag errors; data change re-renders; input click on a space row runs the mapped focus command; 600 frames of Pixel HQ
headless with no JS errors and p95 frame < 8 ms (release bench, `#[ignore]`d in debug). Break the space mapping once.
