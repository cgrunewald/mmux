import XCTest
@testable import MmuxUI

/// Fix round 2 (docs/ux/REVIEW-final-*-2.md), Swift side.
final class R2Tests: XCTestCase {
    /// QA-r2 N1: a click on a palette row hits the row (never a pane element under it) and is not an outside click.
    func testPaletteRowOwnsItsClick() {
        let root = RootView(windowId: 1, frame: CGRect(x: 0, y: 0, width: 1480, height: 860))
        root.offscreen = true
        let (vm, _) = PreviewScene.make(state: "palette", theme: "graphite", metrics: root.renderer.metrics)
        root.apply(vm)
        _ = Snapshot.render(root, scale: 1)
        for (id, r) in root.palette.elements where id.hasPrefix("palette.item:") {
            let p = root.convert(CGPoint(x: r.midX, y: r.midY), from: root.palette)
            XCTAssertEqual(root.element(at: p), id)
        }
        XCTAssertNotNil(root.element(at: CGPoint(x: 5, y: 500)).map { !$0.hasPrefix("palette") })
    }

    /// N1 as ctl drives it: palette opens and filters with no draw in between, then the row is clicked.
    func testPaletteRowHitWithoutARender() {
        let root = RootView(windowId: 1, frame: CGRect(x: 0, y: 0, width: 1480, height: 860))
        root.offscreen = true
        var (vm, _) = PreviewScene.make(state: "palette", theme: "graphite", metrics: root.renderer.metrics)
        let pal = vm.palette
        vm.palette = nil
        root.apply(vm)
        _ = Snapshot.render(root, scale: 1)
        vm.palette = pal
        root.apply(vm)                       // no render: like `keys ⌘K` then `click --el palette.item:0`
        let probe = RootView(windowId: 2, frame: root.frame); probe.offscreen = true
        probe.apply(vm); _ = Snapshot.render(probe, scale: 1)
        let row = probe.palette.elements.first { $0.0 == "palette.item:0" }!.1
        XCTAssertEqual(root.element(at: CGPoint(x: row.midX, y: row.midY)), "palette.item:0")
    }

    /// V-r2 N3: a wrapped line's continuation starts right of the line's own indent; breaks prefer spaces.
    func testWrapHangsPastTheLineIndent() {
        let f = InspectorContentView.mono115
        let cw = Draw.width("M", f)
        for (line, cols) in [("        self.state = State::Lagging;", 26), ("        self.queue.clear();", 22),
                             ("    let n = sub.queue.len();", 24), ("        sub.send_resync(self.vt.snapshot()).await?;", 30),
                             ("        self.state = State::Lagging;", 23)] {
            let parts = InspectorContentView.wrap(line, width: CGFloat(cols) * cw + 0.5, font: f)
            XCTAssertGreaterThan(parts.count, 1, line)
            let lead = line.prefix { $0 == " " }.count
            for p in parts.dropFirst() { XCTAssertGreaterThan(p.prefix { $0 == " " }.count, lead, "\(line) → \(parts)") }
            // never inside an identifier when a boundary exists (V-r2 review: `State::Laggin` / `g;`)
            for (a, b) in zip(parts, parts.dropFirst()) {
                let l = a.last!, r = b.trimmingCharacters(in: .whitespaces).first!
                XCTAssertFalse((l.isLetter || l.isNumber || l == "_") && (r.isLetter || r.isNumber || r == "_"), "\(parts)")
            }
            XCTAssertEqual(parts.joined().replacingOccurrences(of: " ", with: ""), line.replacingOccurrences(of: " ", with: ""), "no code dropped")
        }
    }

    /// The groups core sends after ⌃S (as in the approved `whichkey` golden).
    static let coreWhichKey: WhichKeyModel = {
        func g(_ t: String, _ e: [(String, String)]) -> WhichKeyGroupModel { WhichKeyGroupModel(title: t, entries: e.map { KeyHintModel(key: $0.0, title: $0.1) }) }
        return WhichKeyModel(sequence: "⌃S", groups: [
            g("Focus", [(";", "Focus last pane"), ("h", "Focus left"), ("j", "Focus down"), ("k", "Focus up"), ("l", "Focus right")]),
            g("Layout", [("-", "Split down"), ("=", "Balance sizes"), ("\\", "Split right"), ("z", "Zoom pane")]),
            g("Tabs", [(",", "Rename tab"), ("c", "New tab"), ("n", "Next tab"), ("p", "Previous tab"), ("⇥", "Previous workspace"), ("⇧X", "Close tab")]),
            g("Panes", [("d", "Detach pane"), ("x", "Close pane")]),
            g("Inspector", [("[", "Previous inspector tab"), ("]", "Next inspector tab"), ("i", "Show or hide inspector"), ("o", "Open resource")]),
            g("Git", [("w", "New worktree…")]),
            g("Modes", [("r", "Resize mode")]),
            g("Other", [(".", "Repeat last command"), ("a", "Message the assistant"), ("b", "Toggle sidebar"), ("space", "Command palette"), ("⇧R", "Reload config"), ("⌃S", "Send prefix to pane")]),
        ])
    }()

    /// V-r2 N4 / V-r3 R5: groups whole, titled, all 8 in one band at the default window size.
    func testWhichKeyKeepsGroupsWhole() {
        let root = RootView(windowId: 1, frame: CGRect(x: 0, y: 0, width: 1480, height: 860))
        root.offscreen = true
        var (vm, _) = PreviewScene.make(state: "default", theme: "graphite", metrics: root.renderer.metrics)
        vm.which_key = R2Tests.coreWhichKey
        root.apply(vm)
        _ = Snapshot.render(root, scale: 1)
        let items = root.whichKey.elements.filter { $0.0.hasPrefix("whichkey.item:") }
        XCTAssertEqual(items.count, 29, "every entry drawn")
        // Focus h/j/k/l share one x (one column)
        let xs = Set(items[0..<5].map { $0.1.minX })
        XCTAssertEqual(xs.count, 1)
        // V-r3 R5: one band (every group's first entry on the same row) at the default 1480pt window
        XCTAssertEqual(Set(items.map { $0.1.minY }).count, 6, "rows = tallest group (Tabs/Other: 6), no second band")
    }

    static let prMarkdown = "# #14 pty: fan out frames to every subscriber\n\nfeat/fanout → main · 2 commits · checks passing\n\n## Summary\n\n- One reader per pane; frames are pushed to every attached client.\n- A slow subscriber is marked lagging and resynced from a snapshot instead of blocking the pane.\n\n## Checks\n\n- `cargo test -p mmuxd` — passed\n- bench fanout/8_sub/64KiB — −12.4%"

    /// QA-r2 N6: a text/markdown resource (PR) renders as blocks, not raw `#`/`-` source.
    func testMarkdownBodyRenders() throws {
        let b = InspectorContentView.markdownBlocks(R2Tests.prMarkdown)
        XCTAssertEqual(b.first, .heading(1, "#14 pty: fan out frames to every subscriber"))
        XCTAssertEqual(b.filter { if case .bullet = $0 { return true }; return false }.count, 4)
        XCTAssertTrue(b.contains(.heading(2, "Summary")))
        let v = CoreAdapter.inspector(["visible": true, "tabs": [] as [Any], "content": ["type": "text", "mime": "text/markdown", "text": R2Tests.prMarkdown, "header": "gh · #14"]])
        let data = try JSONSerialization.data(withJSONObject: v["content"]!)
        let c = try JSONDecoder().decode(InspectorContent.self, from: data)
        XCTAssertEqual(c.kind, "markdown")
        XCTAssertEqual(c.markdown, R2Tests.prMarkdown)
    }

    /// V-r2 N1: core's `attention` ("needs input") is drawn on the waiting row, in the status colour.
    func testWaitingRowShowsAttention() throws {
        let root = RootView(windowId: 1, frame: CGRect(x: 0, y: 0, width: 1480, height: 860))
        root.offscreen = true
        var (vm, _) = PreviewScene.make(state: "default", theme: "graphite", metrics: root.renderer.metrics)
        let i = try XCTUnwrap(vm.sidebar.sessions.firstIndex { $0.name == "keymap engine" })
        // as core sends it: detail (→ branch via CoreAdapter) already starts with the attention
        vm.sidebar.sessions[i].branch = "needs input · feat/keymap"; vm.sidebar.sessions[i].detail = nil
        vm.sidebar.sessions[i].attention = "needs input"
        root.apply(vm)
        let rep = try XCTUnwrap(Snapshot.render(root.sidebar, scale: 1))
        let row = try XCTUnwrap(root.sidebar.elements.first { $0.0 == "sidebar.session:S2" }?.1)
        let warn = root.theme.color(vm.sidebar.sessions[i].status_color!).usingColorSpace(.sRGB)!
        var hits = 0
        for x in Int(row.minX + 40)..<Int(row.minX + 140) {
            for y in Int(row.midY + 2)..<Int(row.maxY) {
                guard let c = rep.colorAt(x: x, y: y)?.usingColorSpace(.sRGB) else { continue }
                if abs(c.redComponent - warn.redComponent) < 0.08 && abs(c.greenComponent - warn.greenComponent) < 0.08 && abs(c.blueComponent - warn.blueComponent) < 0.08 { hits += 1 }
            }
        }
        XCTAssertGreaterThan(hits, 10, "needs input drawn in the waiting colour")
        // drawn once: no waiting-colour pixels right of "needs input · feat/keymap"'s attention part
        var late = 0
        let aw = Draw.width("needs input", UITheme.mono(11))
        for x in Int(row.minX + 28 + 14 + 8 + aw + 4)..<Int(row.maxX - 30) {
            for y in Int(row.midY + 2)..<Int(row.maxY) {
                guard let c = rep.colorAt(x: x, y: y)?.usingColorSpace(.sRGB) else { continue }
                if abs(c.redComponent - warn.redComponent) < 0.08 && abs(c.greenComponent - warn.greenComponent) < 0.08 && abs(c.blueComponent - warn.blueComponent) < 0.08 { late += 1 }
            }
        }
        XCTAssertEqual(late, 0, "attention not repeated")
    }

    /// V-r2 N2: the connect sheet's primary label is ≥ 4.5:1 on any host colour (the dim (117,79,135) gave 2.63:1).
    func testVerifyLabelContrast() {
        for hex in ["#754f87", "#b8409a", "#8fb8ff", "#c3e06f", "#3d6fd9", "#ffa86c", "#bd93f9"] {
            let bg = CSSColor.parse(hex)
            XCTAssertGreaterThanOrEqual(CSSColor.contrast(CSSColor.bestInk(on: bg), bg), 4.5, hex)
        }
    }

    /// QA-r2 m2/N11: a clean worktree says "No changes" and offers no Stage all.
    func testCleanDiffHasNoStageAll() throws {
        let v = CoreAdapter.inspector(["visible": true, "tabs": [] as [Any], "content": ["type": "diff", "files": [] as [Any], "added": 0, "deleted": 0, "header": "~/x", "stage_all_id": "insp.diff.stage_all"]])
        let c = try JSONDecoder().decode(InspectorContent.self, from: JSONSerialization.data(withJSONObject: v["content"]!))
        XCTAssertNil(c.sub?.action)
        XCTAssertNil(c.sub?.action_id)
        XCTAssertEqual(c.sub?.summary?.first?.t, "No changes")
    }

    /// QA-r3 N19: caret editing (← → ⌦ ⌘A ⌫) in a plugin text field; the submit sends the edited value.
    func testFormFieldCaretEditing() throws {
        let w7 = Wave7Tests()
        let form = try w7.pluginContent(["kind": "form", "submit": "plugin.act:0", "fields": [
            ["id": "plugin.field:title", "key": "title", "label": "Title", "input": "text", "value": "", "multiline": false, "options": [], "required": true],
            ["id": "plugin.field:notes", "key": "notes", "label": "Notes", "input": "text", "value": "Draft", "multiline": false, "options": [], "required": false]]])
        let sink = RecordingSink()
        let root = RootView(windowId: 1, frame: CGRect(x: 0, y: 0, width: 1480, height: 860))
        root.sink = sink
        var vm = try w7.decode(w7.load("core-vm.json"))
        vm.inspector.content = form; vm.connect = nil
        root.apply(vm)
        func key(_ s: String, _ code: UInt16 = 0, _ mods: NSEvent.ModifierFlags = []) -> NSEvent {
            NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: mods, timestamp: 0, windowNumber: 0, context: nil,
                             characters: s, charactersIgnoringModifiers: s, isARepeat: false, keyCode: code)!
        }
        root.pluginClick("plugin.field:title")
        for ch in "abcd" { root.keyDown(with: key(String(ch))) }
        root.keyDown(with: key("\u{7f}", 51)); root.keyDown(with: key("\u{7f}", 51))          // ab
        root.keyDown(with: key("", 123)); root.keyDown(with: key("X")); root.keyDown(with: key("", 117))  // aXb → aX
        XCTAssertEqual(root.inspector.content.formValues["title"], .string("aX"))
        root.keyDown(with: key("a", 0, .command)); root.keyDown(with: key("Z"))                // ⌘A then type replaces
        XCTAssertEqual(root.inspector.content.formValues["title"], .string("Z"))
        root.keyDown(with: key("\t", 48))                                                      // Tab into Notes ("Draft")
        root.keyDown(with: key("a", 0, .command)); root.keyDown(with: key("\u{7f}", 51))       // ⌘A ⌫ clears it
        XCTAssertEqual(root.inspector.content.formValues["notes"], .string(""))
        root.keyDown(with: key("ok"))
        root.keyDown(with: key("\r", 36))
        let sent = try XCTUnwrap(sink.intents.last { $0.contains("plugin_action") })
        let o = try JSONSerialization.jsonObject(with: Data(sent.utf8)) as! [String: Any]
        XCTAssertEqual((o["values"] as? [String: Any])?["title"] as? String, "Z")
        XCTAssertEqual((o["values"] as? [String: Any])?["notes"] as? String, "ok", "never the stale Draft")
    }

    /// QA-r3 N17: the palette's row frames reach core in the same apply that opens it (no queued report).
    func testPaletteFramesReportedOnOpen() {
        let sink = RecordingSink()
        let root = RootView(windowId: 1, frame: CGRect(x: 0, y: 0, width: 1480, height: 860))
        root.offscreen = true; root.sink = sink
        var (vm, _) = PreviewScene.make(state: "palette", theme: "graphite", metrics: root.renderer.metrics)
        let pal = vm.palette; vm.palette = nil
        root.apply(vm); _ = Snapshot.render(root, scale: 1)
        vm.palette = pal
        root.apply(vm)            // no run-loop turn: the async report has not run
        XCTAssertNotNil(sink.lastFrames["palette.item:0"])
    }

    /// QA-r3 N15: a shot to a missing, uncreatable directory names the directory.
    func testShotToMissingDirSaysSo() throws {
        let rep = try XCTUnwrap(NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: 2, pixelsHigh: 2, bitsPerSample: 8, samplesPerPixel: 4,
                                                 hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0))
        XCTAssertThrowsError(try Snapshot.write(rep, to: "/nonexistent/dir/x.png")) { e in
            XCTAssertTrue(e.localizedDescription.contains("no such directory `/nonexistent/dir`"), e.localizedDescription)
        }
    }

    /// V-r3 R6: the 380pt inspector shows unified (with a hint) even when split is selected; wide ones split.
    func testSplitFallsBackWhenNarrow() {
        let f = InspectorContentView.mono115
        XCTAssertFalse(InspectorContentView.splitFits(width: 379, font: f))
        XCTAssertTrue(InspectorContentView.splitFits(width: 1000, font: f))
    }

    /// Review aid (no assertions): MMUX_DUMP=<dir> writes offscreen previews of the given states as PNGs.
    func testDumpPreviews() throws {
        guard let dir = ProcessInfo.processInfo.environment["MMUX_DUMP"] else { return }
        let states = (ProcessInfo.processInfo.environment["MMUX_DUMP_STATES"] ?? "whichkey").split(separator: ",").map(String.init)
        for st in states {
            let parts = st.split(separator: "@").map(String.init)
            let root = RootView(windowId: 1, frame: CGRect(x: 0, y: 0, width: 1480, height: 860))
            root.offscreen = true
            let theme = parts.count > 1 ? parts[1] : "graphite"
            var (vm, _) = PreviewScene.make(state: parts[0], theme: theme, metrics: root.renderer.metrics)
            if parts[0] == "whichkey" { vm.which_key = R2Tests.coreWhichKey }
            if parts[0] == "pr" { vm.inspector.content = InspectorContent(kind: "markdown", sub: vm.inspector.content?.sub, markdown: R2Tests.prMarkdown) }
            root.apply(vm)
            _ = Snapshot.render(root, scale: 1)
            let rep = try XCTUnwrap(Snapshot.render(root, scale: 2))
            try Snapshot.png(rep)?.write(to: URL(fileURLWithPath: dir).appendingPathComponent("\(st).png"))
        }
    }
}
