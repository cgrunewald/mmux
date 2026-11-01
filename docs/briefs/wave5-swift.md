# Wave 5 — mmux.app (Swift, UI ONLY) (tasks A1 A2 A3 A4 A5 A6 A7 A9 G5 G6 I4 X4 Z4 Z5 Z7(app part) N3 S5)
Own: app/ (Xcode project or SwiftPM executable + app bundle script — choose what builds headlessly with
`xcodebuild`/`swift build` from the CLI; Xcode 27.2 is installed), scripts/build-app.sh, scripts/ui-test.sh, docs/proof.
Spec: §11 Mac app (Rule: Swift is the view layer only — no domain logic; split table; FFI surface; key event flow;
D16 rendering: draw PaneFrames from core with Core Text in layer-backed views; input goes to core raw), §12 UX
(ALL UX rules — they're acceptance criteria), §13 (which-key popover, status bar mode/prefix, palette UI), §14 (Swift
side of ctl: synthesize NSEvents via NSApp.sendEvent for click/move/drag/scroll/keys from on_ctl_request, ghost pointer
+ ripple + "claude is driving · esc to stop", offscreen window render to PNG (no Screen Recording permission), --marks
overlay, report element frames to core after each layout pass), and the mocks: docs/mocks.html is the visual target —
match it closely (sidebar herdr-style, panes with 1-line header + 2px machine-color focus line + 62% dim unfocused,
inspector tabs with machine dots, diff view, live page view via WKWebView + mmux:// scheme handler → core.scheme_fetch,
PR view, log view, resource picker popover, palette, resize mode, prefix pending which-key, connect sheet with OTP
boxes, agent ghost pointer, themes graphite/dracula/nightfall/paper, per-machine colors). Fonts: SF Pro / SF Mono.
FFI: docs/ffi-api.md (written by the runtime agent; link MmuxCore.xcframework built by scripts/build-xcframework.sh).
If the doc and the code disagree, the code wins; report mismatches.
Build:
1. A1 shell: app bundle `mmux.app`, windows, sidebar | panes | inspector layout + status bar, all driven by core view model.
2. A2 PaneView: draws PaneFrame cell grid (glyph cache, wide chars, box drawing in code, cursor styles, selection,
   underline kinds, colors from frame), keyDown/flagsChanged/mouse → core.key_event / mouse_event; reports cell size +
   viewport → core.viewport.
3. Everything else in the task list above, each rendering core view models only.
4. CLI flags: `mmux.app/Contents/MacOS/mmux --offscreen --fixture <path>` (no visible window; render offscreen) and
   `--drive` (read ctl commands on stdin). Offscreen + fixture must work in CI-like headless runs from the terminal.
5. UI tests = ctl scripts (scripts/ui-test.sh): launch offscreen with crates/mmux-ffi/fixtures/three-hosts.json, then
   for each mock state (docs/mocks.html #state=…: default, palette, picker, resize, prefix, focus, connect, agent) drive
   the app with `mmux-ctl` (keys/click --el/run) to reach that state, `shot` to docs/img/app/<state>.png, and compare to
   approved images in app/Tests/approved/ (create them on first run after you visually check them — read the PNGs with
   your image-viewing tool and fix anything ugly or wrong before approving). Also all 4 themes.
6. Real-host run: launch the app (visible) against the docker hosts config and capture a screenshot proving panes from
   atlas + forge + local side by side.
Proof: docs/proof/<TASK>.txt for each task id + the screenshots. Reply ≤30 lines.
