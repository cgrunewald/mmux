# swift paste: ⌘V images/files and drag-drop onto a pane, TIFF→PNG, downscale, provider for the bridge
Owns: `app/Sources/MmuxUI/PasteBridge.swift`, `app/Sources/MmuxUI/RootView.swift`, `app/Sources/MmuxUI/PaneView.swift`, `app/Tests/approved/paste-progress.png`, `app/Tests/approved/paste-old-daemon.png`, `docs/img/app/paste-progress.png`, `docs/img/app/paste-old-daemon.png`
Deps: p04-paste-ffi

Contract: §11 flow and item 1 (text-only ⌘V unchanged), §8 ids, §9 paste states.

Goal: `PasteBridge.collect(pasteboard) -> [Item]`: PNG data, TIFF → PNG (ImageIO), file URLs (images and any file), multiple items in order; `max_edge > 0` → downscale long edge with ImageIO thumbnailing (Retina screenshots); write temp files in the app's temp dir; call `mmux_paste`. Hooks: RootView ⌘V paste path (text-only stays the old path), PaneView `registerForDraggedTypes([.fileURL, .png, .tiff])` → paste into the drop target pane. Provider callback for p07: current pasteboard PNG (converted) on demand, on the main thread, ≤ 64 MiB.

Prove: `scripts/build-app.sh`; `scripts/vm-run.sh 'ONLY="paste-progress paste-old-daemon" scripts/ui-test.sh'` (fake daemon slowed by `MMUX_FAKE_PUT_DELAY_MS`): progress toast visible, then the pane shows the pasted path; old-daemon toast names `mmux host test`; review then APPROVE; the existing `selection`, `terminal` states still pass (text paste untouched). Break: route text-only ⌘V through PasteBridge; the text paste check in the drive log must fail. Restore.

Done: 2 approved PNGs; RootView/PaneView edits listed in the report.
