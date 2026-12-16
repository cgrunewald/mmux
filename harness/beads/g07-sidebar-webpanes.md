# GH #3: sidebar shows app panels (web panes) as rows with live status
Owns: `crates/mmux-model/src/view.rs`, `crates/mmux-model/src/store.rs`, `crates/mmux-model/src/apps.rs`, `crates/mmux-model/tests/sidebar_webpanes.rs`, `app/Sources/MmuxUI/SidebarView.swift`, `crates/mmux-ffi/swift/Sources/MmuxCore/Types.swift`, `crates/mmux-ffi/src/core.rs`
Deps:

GitHub issue #3 (`gh issue view 3 --repo cgrunewald/mmux`), read it in full, it has code pointers.
Each web pane gets a row under its workspace: panel title + app glyph/color; second line is the app's
live `[ui] status` text; attention marker when the status says something needs the user (reuse how
`status_items` already expresses attention, don't invent a parser if a field exists); click focuses
the web pane. Model it so existing session rows, keyboard navigation, selection and herdr-skin sidebar
rendering keep working (grep for every consumer of SidebarGroup / SessionRow, including the herdr
layouts and the ffi/JSON state that `mmux ctl state` exposes; keep JSON backward compatible by adding
fields, not renaming).

Prove: `crates/mmux-model/tests/sidebar_webpanes.rs` (row appears/disappears with the pane, status
text updates live, attention flag, click action focuses the pane, ordering among sessions), plus
`cargo nextest run -p mmux-model -p mmux-ffi -p mmux-herdr --retries 0`; build the app with
`scripts/build-app.sh` and screenshot the sidebar in the VM ONLY via `scripts/vm-run.sh '<cmd>'`
(never launch the app on the host); describe the screenshot path in the close reason. Break the code
once and show a test fails.
