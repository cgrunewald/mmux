# herdr paste-image: map herdr's `terminal paste-image` to the paste path
Owns: `crates/mmux-ffi/src/herdr.rs`, `app/Sources/MmuxUI/HerdrCanvasView.swift`, `crates/mmux-ffi/tests/herdr_paste.rs`
Deps: a16-herdr-feed, p08-swift-paste

Contract: §11; `crates/mmux-herdr/src/api/commands.rs` row `terminal.paste_image` → `Mmux("terminal paste-image")`; harness/herdr/CONTRACTS.md command table.

Goal: `herdr.rs` handles `"terminal paste-image"` → `Effect::App("paste_image")`; `HerdrCanvasView` `case "paste_image"` → `PasteBridge` on the focused pane (same as ⌘V with an image); also herdr's ⌘V app action prefers PasteBridge when the pasteboard has an image (text stays `sink.paste`). Remove it from the unmapped list in herdr.rs.

Prove: `cargo test -p mmux-ffi --test herdr_paste`: running the herdr command emits the `paste_image` app effect for the focused pane; unknown-command diag no longer fires for it; `cargo test -p mmux-herdr --test api` still green; `scripts/build-app.sh` builds. Break: map it to `"paste"`; the effect assertion must fail. Restore.

Done: green; VM check folded into p10.
