# swift: HerdrCanvasView draws the display list, hosts panes
Owns: `app/Sources/MmuxUI/Herdr*.swift`, `app/Tests/`
Deps: h13-ffi

`HerdrCanvasView` (AppKit): draws DisplayItems with CoreGraphics (rects, gradients, rounded clips, shadows), CoreText (fonts,
truncate), ImageIO (PNG/JPEG/GIF/WebP, animated frames on a CADisplayLink-free timer honoring frame delays), svg paths as CGPath;
hosts existing PaneView instances at `Slot::Pane` rects and native views at `Slot::Native`; forwards mouse/key/scroll/drop as `Input`;
titlebar none + traffic-light positioning + window drag; registers the CoreText measure callback. Shown instead of RootView chrome
when a layout is active; switching back restores the native UI. Edits to RootView/CoreAdapter limited to the switch (report them).
Prove: `scripts/build-app.sh`; `scripts/vm-run.sh` UI test that loads the px fixture layout and captures `docs/img/app/herdr-pixel-hq.png`
+ `herdr-main.png`; clicking a space switches the focused session; typing reaches the terminal pane. Never run the app on the host.
