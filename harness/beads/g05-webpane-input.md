# GH #7 + #8: rAF runs in web panes; ctl can click/type/eval in app panels
Owns: `app/Sources/MmuxUI/WebPane.swift`, `app/Sources/MmuxUI/WebPanel.swift`, `app/Sources/MmuxUI/EventSynth.swift`, `crates/mmux-ffi/src/ctl.rs`, `crates/mmux-ffi/src/ctl_cli.rs`, `crates/mmux-ffi/src/webpanel.rs`, `crates/mmux-ffi/tests/webpanel_ctl.rs`
Deps:

GitHub issues #7 and #8 (`gh issue view 7 --repo cgrunewald/mmux`, `gh issue view 8 ...`). Read both.

#7: `requestAnimationFrame` never fires in an app panel open as a web pane (WebKit thinks the view is
hidden because panes are composited from snapshots). Find the real cause in WebPane.swift and fix it so
rAF runs while the pane is visible (and is allowed to throttle when it isn't). If that is impossible,
say why in the close reason and provide doc text for docs/apps.md §8.

#8: make panel UI testable by agents: `mmux ctl click X Y` and `mmux ctl keys` on a focused web pane
deliver real DOM events to the page, and add `mmux ctl apps panel <app>/<panel> eval '<js>'` that
returns the JSON result. eval must go through the same approval/authorization as other ctl driving
(read how ctl driving is gated today and match it exactly; never weaker).

Prove: Rust tests in `crates/mmux-ffi/tests/webpanel_ctl.rs` for the ctl plumbing and gating; build the
app with `scripts/build-app.sh` and verify in the VM ONLY via `scripts/vm-run.sh '<cmd>'` (never launch
the app on the host): a test panel that counts rAF ticks, a click and a keydown received by the page,
and eval returning JSON. Put the VM evidence (commands + output) in the close reason. Break the code
once and show a test fails. Also `cargo clippy -p mmux-ffi --all-targets -- -D warnings`.
