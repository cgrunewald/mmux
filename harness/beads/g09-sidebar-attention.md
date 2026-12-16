# GH #3 follow-up: app status can flag attention; herdr skins show web-pane rows
Owns: `crates/mmux-ffi/src/apps.rs`, `crates/mmux-ffi/src/herdr.rs`, `crates/mmux-ffi/tests/sidebar_attention.rs`, `crates/mmux-model/src/apps.rs`, `crates/mmux-model/src/store.rs`, `crates/mmux-model/src/view.rs`, `crates/mmux-model/tests/sidebar_webpanes.rs`, `sdk/app-ts/`, `crates/mmux-app-sdk/`, `docs/apps.md`
Deps: g07-sidebar-webpanes, g08-replace-key-app

Bead g07 (commit ab6c0b57; `bd show gh-rxw` close reason + notes) added sidebar rows for web panes.
Issue #3 (`gh issue view 3 --repo cgrunewald/mmux`) asks that the row be marked when the app's status
says something needs the user ("factory · 2 need you"). Today only app health (failed/degraded/consent)
marks it.

1. Let an app's `[ui] status` reply carry attention: a status reply may be `{text, attention: true}`
   (find `reply_text` in crates/mmux-ffi/src/apps.rs and how status items flow to
   `Apps::status_items` in mmux-model). Keep plain-string replies working unchanged. The status bar item
   and the sidebar row both mark attention when set. Expose it in both SDKs (TS `sdk/app-ts`, Rust
   `crates/mmux-app-sdk`) wherever a status reply is built/typed; if the TS SDK dist changes, rebuild with
   `npm run build` and say so (vendored copies are the orchestrator's job).
2. herdr skins: their sidebars are built in crates/mmux-ffi/src/herdr.rs from the session list and don't
   show web-pane rows. Include web-pane rows there with the same title/status/attention, in a way the
   existing herdr layouts render (check `harness/INVENTORY.md`/docs/herdr.md for the herdr API shape;
   add fields, don't rename).
3. docs/apps.md: document the `{text, attention}` status reply.

Prove: `crates/mmux-ffi/tests/sidebar_attention.rs` (status reply with attention -> status item + sidebar
row marked; plain string unchanged; herdr sidebar includes the web row), the existing
`sidebar_webpanes` tests, the SDK tests, `cargo nextest run -p mmux-model -p mmux-ffi -p mmux-herdr`.
Break the code once and show a test fails.
