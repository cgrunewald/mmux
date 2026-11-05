import AppKit
import XCTest
@testable import MmuxUI

/// Final review fix round (docs/ux/FIXES-final.md, Swift section).
final class FinalFixTests: XCTestCase {
    let w7 = Wave7Tests()

    func render(_ c: InspectorContent, width: CGFloat = 380) -> InspectorContentView { w7.render(c, width: width) }

    // V2: split diff wraps (never ellipsizes), both sides keep a gutter and left-aligned code
    func testWrapNeverDropsCode() {
        let f = InspectorContentView.mono115
        let s = "        if self.queued + frame.len() > self.cap {"
        let chunks = InspectorContentView.wrap(s, width: 120, font: f)
        XCTAssertGreaterThan(chunks.count, 1)
        let pad = chunks[1].prefix { $0 == " " }.count
        XCTAssertTrue((1...8).contains(pad), "continuations hang (indent capped at a third of the column)")
        XCTAssertEqual(chunks[0] + chunks.dropFirst().map { String($0.dropFirst(pad)) }.joined(), s,
                       "wrapping keeps every character")
        XCTAssertFalse(chunks.contains { $0.contains("…") })
        XCTAssertEqual(InspectorContentView.wrap("short", width: 300, font: f), ["short"])
        XCTAssertEqual(InspectorContentView.commonIndent(["    a", "        b", "", "  "]), 4)
    }

    func testSplitDiffRowsGrowWithWrappedLines() throws {
        let c = try XCTUnwrap(w7.decode(w7.load("core-vm-split.json")).inspector.content)
        let narrow = render(c, width: 380), wide = render(c, width: 1400)
        XCTAssertGreaterThan(narrow.measure(), wide.measure(), "narrow split wraps onto extra rows instead of cutting code")
        let h = try XCTUnwrap(c.diff?.first?.hunks.first)
        let r = try XCTUnwrap(narrow.elements.first { $0.0 == h.id }?.1)
        XCTAssertGreaterThanOrEqual(r.height, InspectorContentView.hunkHeadH + CGFloat(h.rows?.count ?? 0) * InspectorContentView.lineH)
    }

    // V14/V15: counts stay right-aligned; actions are text ids reported for ctl
    func testDiffActionsAreTextAndCountsStayRight() throws {
        let c = try XCTUnwrap(w7.decode(w7.load("core-vm-split.json")).inspector.content)
        let v = render(c)
        let f = try XCTUnwrap(c.diff?.first)
        let stage = try XCTUnwrap(v.elements.first { $0.0 == f.stage_id }?.1)
        let discard = try XCTUnwrap(v.elements.first { $0.0 == f.discard_id }?.1)
        XCTAssertLessThan(stage.maxX, discard.minX)
        XCTAssertLessThan(discard.maxX, v.bounds.width - 16 - 30, "file actions sit left of the right-aligned counts")
    }

    // M8: the tab strip never runs under "+"
    func testInspectorTabsFitOrOverflowBeforePlus() {
        let natural: [CGFloat] = [110, 120, 90, 80, 150]
        let ok = InspectorView.fitTabs(natural, active: 0, avail: 1000)
        XCTAssertEqual(ok.hidden, 0); XCTAssertEqual(ok.visible.map(\.1), natural)
        // (420: the others shrink to >= 64 while the active one keeps its 150; at 400 one hides instead)
        let shrunk = InspectorView.fitTabs(natural, active: 4, avail: 420)
        XCTAssertEqual(shrunk.hidden, 0)
        XCTAssertLessThanOrEqual(shrunk.visible.reduce(0) { $0 + $1.1 }, 420)
        let tight = InspectorView.fitTabs(natural, active: 4, avail: 200)
        XCTAssertGreaterThan(tight.hidden, 0)
        XCTAssertTrue(tight.visible.contains { $0.0 == 4 }, "the active tab stays visible")
        XCTAssertLessThanOrEqual(tight.visible.reduce(0) { $0 + $1.1 } + 30, 200)
    }

    // the active tab's title is never cut while other tabs can shrink or hide (960 pt: the Agents tab was "Ag…")
    func testActiveInspectorTabKeepsItsTitle() {
        let natural: [CGFloat] = [84, 96, 90, 82]   // Changes, design.html, PR #14, Agents (active)
        for avail in stride(from: CGFloat(140), through: 360, by: 10) {
            let f = InspectorView.fitTabs(natural, active: 3, avail: avail)
            let active = f.visible.first { $0.0 == 3 }
            XCTAssertEqual(active?.1, 82, "avail \(avail): the active tab keeps its natural width")
            XCTAssertLessThanOrEqual(f.visible.reduce(0) { $0 + $1.1 } + (f.hidden > 0 ? 30 : 0), avail, "avail \(avail): before +")
            XCTAssertTrue(f.visible.allSatisfy { $0.0 == 3 || $0.1 >= 64 }, "avail \(avail): others stay >= minW")
        }
        let one = InspectorView.fitTabs(natural, active: 3, avail: 90)
        XCTAssertEqual(one.visible.map(\.0), [3]); XCTAssertEqual(one.hidden, 3)
    }

    // V4/V5/#22: header keeps host + path, drops the branch first
    func testHeaderDropsBranchBeforePath() {
        let fits = PaneView.fitHeader(left: 60, right: 600, cwdW: 200, branchW: 80, fixedRightW: 0)
        XCTAssertTrue(fits.showBranch)
        let tight = PaneView.fitHeader(left: 60, right: 340, cwdW: 230, branchW: 80, fixedRightW: 0)
        XCTAssertFalse(tight.showBranch)
        XCTAssertGreaterThanOrEqual(tight.cwdMax, 230, "the path is not truncated while the branch can go")
    }

    // decisions: exited/dead panes show actions, no cursor; state is header text (no pill)
    func testExitedPaneHasActionsAndNoCursor() {
        var m = PaneViewTests().model(true)
        m.exited = true; m.overlay = "exited · 101"; m.overlay_color = "err"
        m.actions = [PaneActionModel(id: "pane.restart:h/p", key: "⏎", title: "restart"),
                     PaneActionModel(id: "pane.close:h/p", key: "⌃S x", title: "close")]
        XCTAssertTrue(m.isDeadEnd)
        let v = PaneView(model: m, renderer: GridRenderer(font: UITheme.mono(12.5)), source: nil)
        v.frame = CGRect(x: 0, y: 0, width: 300, height: 200)
        let img = NSImage(size: v.bounds.size); img.lockFocusFlipped(true); v.draw(v.bounds); img.unlockFocus()
        let ids = v.elements.map(\.0)
        XCTAssertEqual(ids, ["pane.restart:h/p", "pane.close:h/p"])
        XCTAssertGreaterThan(v.elements[0].1.minY, 150, "one line at the pane bottom")
        // the cursor is not drawn on a dead-end pane
        let g = GridBuffer()
        g.apply(PaneFrameModel(pane: "h/p", seq: 1, cols: 10, rows: 3, full: true, default_fg: "#ffffff", default_bg: "#000000",
                               cursor: FrameCursor(x: 0, y: 0), styles: [.plain], lines: []))
        var o = GridRenderer.Options(); o.hideCursor = true
        let px = renderGrid(g, GridRenderer(font: UITheme.mono(12.5)), opts: o)
        XCTAssertEqual(px(3, 8).0, 0, "no cursor block")
    }

    // B3: form values survive inspector hide/show; ⏎ submits; submit has its plugin.act id
    func testPluginFormPersistsAcrossHideShowAndSubmitsOnEnter() throws {
        let form = try w7.pluginContent(["kind": "form", "submit": "plugin.act:0", "fields": [
            ["id": "plugin.field:title", "key": "title", "label": "Title", "input": "text", "value": "", "multiline": false,
             "options": [], "required": true],
            ["id": "plugin.field:pri", "key": "pri", "label": "Priority", "input": "number", "value": 2, "multiline": false,
             "options": [], "required": false]]])
        let sink = RecordingSink()
        let root = RootView(windowId: 1, frame: CGRect(x: 0, y: 0, width: 1480, height: 860))
        root.sink = sink
        var vm = try w7.decode(w7.load("core-vm.json"))
        vm.inspector.content = form; vm.connect = nil
        root.apply(vm)
        let ids = Set(render(form).elements.map(\.0))
        XCTAssertTrue(ids.contains("plugin.act:0"), "submit is a ctl target under its action id")
        XCTAssertTrue(ids.contains("plugin.field:pri=3"), "priority is a segmented control")
        root.pluginClick("plugin.field:title")
        func key(_ s: String, _ code: UInt16 = 0) -> NSEvent {
            NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: [], timestamp: 0, windowNumber: 0, context: nil,
                             characters: s, charactersIgnoringModifiers: s, isARepeat: false, keyCode: code)!
        }
        for ch in "Oat milk" { _ = root.editForm(key(String(ch))) }
        // ⌃S i twice: the inspector goes away and comes back
        var hidden = vm; hidden.inspector.visible = false
        root.apply(hidden); root.apply(vm)
        XCTAssertEqual(root.inspector.content.formValues["title"], .string("Oat milk"))
        root.pluginClick("plugin.field:pri=3")
        root.pluginClick("plugin.field:title")
        XCTAssertTrue(root.editForm(key("\r", 36)))
        let sent = try XCTUnwrap(sink.intents.last { $0.contains("plugin_action") })
        let o = try JSONSerialization.jsonObject(with: Data(sent.utf8)) as! [String: Any]
        XCTAssertEqual(o["action"] as? Int, 0)
        XCTAssertEqual((o["values"] as? [String: Any])?["title"] as? String, "Oat milk")
        XCTAssertEqual((o["values"] as? [String: Any])?["pri"] as? Double, 3)
        root.apply(hidden); root.apply(vm)
        XCTAssertNil(root.inspector.content.formValues["title"], "a submitted form starts empty")
    }

    // V10: invalid plugin view is a friendly state with recovery actions
    func testInvalidPluginViewIsFriendly() throws {
        XCTAssertEqual(InspectorContentView.friendlyInvalid("unknown view kind `chart` (tree|list|table|markdown|form)"),
                       "Unknown view kind \"chart\". Supported: tree, list, table, markdown, form.")
        let bad = try w7.pluginContent(["kind": "invalid", "message": "unknown view kind `chart` (tree|list)"])
        let ids = Set(render(bad).elements.map(\.0))
        XCTAssertTrue(ids.isSuperset(of: ["plugin.open_manifest", "plugin.reload"]))
    }

    func testCheckboxIconsAndSegments() {
        XCTAssertEqual(InspectorContentView.checkboxIcon("○"), false)
        XCTAssertEqual(InspectorContentView.checkboxIcon("✓"), true)
        XCTAssertNil(InspectorContentView.checkboxIcon("📁"))
    }

    // V31: long which-key groups continue in an untitled column
    func testWhichKeyColumnsBalance() {
        let e = (0..<6).map { KeyHintModel(key: "\($0)", title: "t\($0)") }
        let cols = WhichKeyOverlay.columns([WhichKeyGroupModel(title: "Panes", entries: Array(e.prefix(2))),
                                            WhichKeyGroupModel(title: "Other", entries: e)])
        // V-r2 N4: one titled column per group; a ≤ 6 group never splits, even when short columns are asked for
        XCTAssertEqual(cols.map(\.title), ["Panes", "Other"])
        XCTAssertEqual(cols.map(\.entries.count), [2, 6])
        let e9 = (0..<9).map { KeyHintModel(key: "\($0)", title: "t\($0)") }
        XCTAssertEqual(WhichKeyOverlay.columns([WhichKeyGroupModel(title: "Focus", entries: Array(e9.prefix(4))),
                                                WhichKeyGroupModel(title: "Big", entries: e9)], maxPerColumn: 4).map(\.entries.count), [4, 4, 4, 1])
    }

    // M12: popovers stay inside a 700×450 window
    func testPopoversFitSmallWindow() {
        let size = CGSize(width: 700, height: 450)
        for state in ["palette", "picker", "whichkey", "connect"] {
            let root = RootView(windowId: 1, frame: CGRect(origin: .zero, size: size))
            root.offscreen = true
            var (vm, _) = PreviewScene.make(state: state, theme: "graphite", metrics: root.renderer.metrics)
            if var p = vm.palette {   // many rows: the list must scroll, not run off the window
                p.items = (0..<30).map { i in var r = p.items[0]; r.id = "palette.item:\(i)"; return r }
                p.selected = 25
                vm.palette = p
            }
            root.apply(vm)
            _ = Snapshot.render(root, scale: 1)
            let bounds = CGRect(origin: .zero, size: size)
            for v in [root.palette, root.picker, root.whichKey, root.connect] as [ChromeView] where !v.isHidden {
                for (id, r) in v.elements { XCTAssertTrue(bounds.contains(r.integral.insetBy(dx: 1, dy: 1)), "\(state): \(id) \(r)") }
            }
            if state == "palette" {
                XCTAssertTrue(root.palette.elements.contains { $0.0 == "palette.item:25" }, "the selected row scrolls into view")
            }
        }
    }

    // R→S1: after Stage all, the header action is reported under insp.diff.unstage_all (fresh frames, no stale id)
    func testUnstageAllFrameIsReported() throws {
        let sink = RecordingSink()
        let root = RootView(windowId: 1, frame: CGRect(x: 0, y: 0, width: 1480, height: 860))
        root.sink = sink
        var s = try w7.load("core-vm.json")
        var vm = try w7.decode(s); vm.connect = nil
        root.apply(vm)
        _ = Snapshot.render(root, scale: 1)
        root.reportFrames()
        XCTAssertNotNil(sink.lastFrames["insp.diff.stage_all"])
        var insp = s["inspector"] as! [String: Any]
        var content = insp["content"] as! [String: Any]
        content["staged"] = true; content["unstage_all_id"] = "insp.diff.unstage_all"
        insp["content"] = content; s["inspector"] = insp
        vm = try w7.decode(s); vm.connect = nil
        root.apply(vm)
        root.reportFrames()   // no draw in between: the report must still be fresh
        XCTAssertNotNil(sink.lastFrames["insp.diff.unstage_all"])
        XCTAssertNil(sink.lastFrames["insp.diff.stage_all"])
    }

    // M11 / m9: core's empty states are drawn and reported
    func testEmptyStatesDraw() throws {
        let root = RootView(windowId: 1, frame: CGRect(x: 0, y: 0, width: 1480, height: 860))
        var vm = try w7.decode(w7.load("core-vm.json")); vm.connect = nil
        vm.windows[0].panes = []
        vm.windows[0].empty = EmptyStateModel(title: "No panes in ledger-api", detail: "2 sessions on forge",
                                              hints: [KeyHintModel(key: "⌃S \\", title: "split")])
        vm.inspector.tabs = []; vm.inspector.content = nil
        vm.inspector.empty = EmptyStateModel(title: "Nothing open", detail: nil, hints: nil)
        root.apply(vm)
        _ = Snapshot.render(root, scale: 1)
        let sink = RecordingSink(); root.sink = sink; root.reportFrames()
        XCTAssertNotNil(sink.lastFrames["panes.empty"])
        XCTAssertNotNil(sink.lastFrames["insp.empty"])
    }
}
