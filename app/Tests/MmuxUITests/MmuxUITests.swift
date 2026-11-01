import AppKit
import XCTest
@testable import MmuxUI

final class ColorTests: XCTestCase {
    func testParse() {
        XCTAssertEqual(CSSColor.parse("#191b24").hexString, "#191b24")
        XCTAssertEqual(CSSColor.parse("#ff000080").hexString, "#ff000080")
        XCTAssertEqual(CSSColor.parse("rgba(255,255,255,.06)").hexString, "#ffffff0f")
        XCTAssertEqual(CSSColor.parse("rgba(30, 33, 45, .82)").hexString, "#1e212dd1")
        XCTAssertEqual(CSSColor.parse("#abc").hexString, "#aabbcc")
    }
    func testBuiltinThemesHaveAllTokens() {
        let tokens = ["term", "side", "insp", "line", "line2", "fg", "muted", "faint", "hover", "sel", "add", "del",
                      "addfg", "delfg", "ok", "err", "warn", "kw", "fn", "text", "pop"]
        for n in BuiltinThemes.names {
            let m = BuiltinThemes.model(n)
            for t in tokens { XCTAssertNotNil(m.ui[t], "\(n).\(t)") }
            XCTAssertGreaterThanOrEqual(m.machine.count, 4)
        }
        XCTAssertEqual(BuiltinThemes.model("paper").appearance, "light")
        XCTAssertEqual(BuiltinThemes.model("dracula").ui["term"], "#282a36")
    }
}

func frame(_ pane: String = "h/p", full: Bool, rows: [FrameRow], cols: UInt16 = 10, nrows: UInt16 = 3,
           styles: [FrameStyle] = [FrameStyle()], cursor: FrameCursor = FrameCursor(x: 0, y: 0)) -> PaneFrameModel {
    PaneFrameModel(pane: pane, seq: 1, cols: cols, rows: nrows, full: full, default_fg: "#ffffff", default_bg: "#000000",
                   cursor: cursor, styles: styles, lines: rows)
}

final class GridBufferTests: XCTestCase {
    func testFullThenPartial() {
        let g = GridBuffer()
        XCTAssertNil(g.apply(frame(full: true, rows: [FrameRow(y: 0, runs: [FrameRun(x: 0, w: 5, t: "hello", s: 0)])])))
        XCTAssertEqual(g.text(row: 0), "hello")
        XCTAssertEqual(g.rows, 3)
        let changed = g.apply(frame(full: false, rows: [FrameRow(y: 2, runs: [FrameRun(x: 2, w: 3, t: "abc", s: 1)])],
                                    styles: [FrameStyle(), FrameStyle(fg: "#ff0000", flags: 1)]))
        XCTAssertEqual(changed, IndexSet(integer: 2))
        XCTAssertEqual(g.text(row: 0), "hello", "untouched rows survive a partial frame")
        XCTAssertEqual(g.text(row: 2), "  abc")
        XCTAssertEqual(g.lines[2].styles.count, 1, "row keeps only the styles it uses, re-indexed")
        XCTAssertEqual(g.lines[2].runs[0].s, 0)
        XCTAssertEqual(g.lines[2].styles[0].fg, "#ff0000")
        XCTAssertTrue(g.lines[2].styles[0].bold)
    }
    func testWideRunsAndResize() {
        let g = GridBuffer()
        g.apply(frame(full: true, rows: [FrameRow(y: 0, runs: [FrameRun(x: 0, w: 2, t: "$ ", s: 0), FrameRun(x: 2, w: 4, t: "你好", s: 0, wide: true)])]))
        XCTAssertEqual(g.text(row: 0), "$ 你 好")
        // a size change is a full redraw even when full=false
        XCTAssertNil(g.apply(frame(full: false, rows: [], cols: 20)))
        XCTAssertEqual(g.cols, 20)
    }
    func testCursorMoveMarksRows() {
        let g = GridBuffer()
        g.apply(frame(full: true, rows: [], cursor: FrameCursor(x: 0, y: 0)))
        let c = g.apply(frame(full: false, rows: [], cursor: FrameCursor(x: 3, y: 2)))
        XCTAssertEqual(c, IndexSet([0, 2]))
    }
}

final class GlyphTests: XCTestCase {
    func testCacheAndFallback() {
        let cache = GlyphCache(font: UITheme.mono(12.5))
        if case .glyph = cache.entry("a", bold: false, italic: false) {} else { XCTFail("ascii glyph") }
        _ = cache.entry("a", bold: false, italic: false)
        XCTAssertEqual(cache.hits, 1)
        XCTAssertEqual(cache.misses, 1)
        if case .box = cache.entry("─", bold: false, italic: false) {} else { XCTFail("box drawn in code") }
        if case .box = cache.entry("█", bold: false, italic: false) {} else { XCTFail("block drawn in code") }
        if case .blank = cache.entry(" ", bold: false, italic: false) {} else { XCTFail("blank") }
        switch cache.entry("你", bold: false, italic: false) {   // not in SF Mono → fallback font
        case .glyph(let f, _): XCTAssertNotEqual(CTFontCopyPostScriptName(f) as String, CTFontCopyPostScriptName(cache.base as CTFont) as String)
        case .line: break
        default: XCTFail("cjk")
        }
        if case .line = cache.entry("👩‍💻", bold: false, italic: false) {} else { XCTFail("zwj cluster → CTLine") }
    }
    func testMetricsSnapToPixels() {
        let m = CellMetrics.make(font: UITheme.mono(12.5), scale: 2)
        XCTAssertEqual((m.cellW * 2).truncatingRemainder(dividingBy: 1), 0)
        XCTAssertEqual((m.cellH * 2).truncatingRemainder(dividingBy: 1), 0)
        XCTAssertGreaterThanOrEqual(m.cellH, 18)  // mock: 12.5pt × 1.5 = 18.75 → snapped
        XCTAssertLessThan(m.baseline, m.cellH)
    }
}

/// Renders into an RGBA bitmap (flipped) and reads pixels back.
func renderGrid(_ g: GridBuffer, _ r: GridRenderer, w: Int = 200, h: Int = 80, opts: GridRenderer.Options = .init()) -> (Int, Int) -> (UInt8, UInt8, UInt8) {
    var buf = [UInt8](repeating: 0, count: w * h * 4)
    let ctx = CGContext(data: &buf, width: w, height: h, bitsPerComponent: 8, bytesPerRow: w * 4,
                        space: CGColorSpace(name: CGColorSpace.sRGB)!, bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)!
    ctx.translateBy(x: 0, y: CGFloat(h)); ctx.scaleBy(x: 1, y: -1)
    ctx.setFillColor(CGColor(srgbRed: 0, green: 0, blue: 0, alpha: 1)); ctx.fill(CGRect(x: 0, y: 0, width: w, height: h))
    r.draw(g, at: .zero, in: ctx, options: opts)
    let copy = buf
    return { x, y in let i = (y * w + x) * 4; return (copy[i], copy[i + 1], copy[i + 2]) }
}

final class RendererTests: XCTestCase {
    func testBackgroundsGlyphsUnderlineCursor() {
        let r = GridRenderer(font: UITheme.mono(12.5), scale: 1)
        let m = r.metrics
        let g = GridBuffer()
        g.apply(frame(full: true, rows: [
            FrameRow(y: 0, runs: [FrameRun(x: 0, w: 3, t: "   ", s: 1), FrameRun(x: 3, w: 3, t: "MMM", s: 2)]),
            FrameRow(y: 1, runs: [FrameRun(x: 0, w: 4, t: "────", s: 0)]),
        ], styles: [FrameStyle(), FrameStyle(bg: "#ff0000"), FrameStyle(fg: "#00ff00", u: 1)],
           cursor: FrameCursor(x: 8, y: 2, style: "block", color: "#0000ff")))
        let px = renderGrid(g, r)
        XCTAssertEqual(px(Int(m.cellW), Int(m.cellH / 2)).0, 255, "red background cell")
        // some green glyph pixels in the MMM run
        var green = 0
        for y in 0..<Int(m.cellH) { for x in Int(m.cellW * 3)..<Int(m.cellW * 6) where px(x, y).1 > 200 && px(x, y).0 < 50 { green += 1 } }
        XCTAssertGreaterThan(green, 20)
        // underline row across the whole run
        let uy = Int(min(m.cellH - 1, m.underlinePos.rounded()))
        XCTAssertGreaterThan(px(Int(m.cellW * 5.5), uy).1, 150)
        // box drawing line through the middle of row 1, continuous across cells
        let midY = Int(m.cellH + (m.cellW > 0 ? (m.cellH / 2).rounded(.down) : 0))
        XCTAssertTrue((0..<Int(m.cellW * 4)).allSatisfy { x in (midY - 1...midY + 1).contains { px(x, $0).0 > 150 } }, "box line joins")
        // cursor block
        XCTAssertEqual(px(Int(m.cellW * 8.5), Int(m.cellH * 2.5)).2, 255)
    }
    func testUnfocusedCursorIsHollowAndSelectionDrawn() {
        let r = GridRenderer(font: UITheme.mono(12.5), scale: 1)
        let m = r.metrics
        let g = GridBuffer()
        var f = frame(full: true, rows: [], cursor: FrameCursor(x: 2, y: 0, color: "#0000ff"))
        f.selection = FrameSelectionRange(start: (0, 1), end: (2, 1))
        g.apply(f)
        var o = GridRenderer.Options(); o.cursorFocused = false; o.selectionBG = .white
        let px = renderGrid(g, r, opts: o)
        XCTAssertEqual(px(Int(m.cellW * 2.5), Int(m.cellH / 2)).2, 0, "hollow cursor centre stays empty")
        XCTAssertGreaterThan(px(Int(m.cellW * 2) , Int(m.cellH / 2)).2, 100, "hollow cursor edge")
        XCTAssertEqual(px(Int(m.cellW), Int(m.cellH * 1.5)).0, 255, "selection")
    }
}

final class PaneViewTests: XCTestCase {
    func model(_ focused: Bool) -> PaneModel {
        PaneModel(id: "pane:h/p", pane: PaneRefModel(host_id: "h", pane_id: "p"), rect: Rect(x: 0, y: 0, w: 300, h: 200),
                  header_rect: Rect(x: 0, y: 0, w: 300, h: 30), term_rect: Rect(x: 10, y: 34, w: 280, h: 150), cols: 30, rows: 7,
                  focused: focused, dimmed: !focused, zoomed: false, focus_line: focused ? "#f0b36a" : nil,
                  header: PaneHeaderModel(machine: "atlas", machine_color: "#f0b36a", cwd: "~/src", branch: "main", title: ""),
                  exited: false, conn: nil, overlay: nil, overlay_color: nil)
    }
    func testSubscribesAndRendersFramesFromSource() {
        let src = FakeFrameSource()
        let v = PaneView(model: model(true), renderer: GridRenderer(font: UITheme.mono(12.5)), source: src)
        v.frame = CGRect(x: 0, y: 0, width: 300, height: 200)
        XCTAssertNotNil(src.sinks["h/p"])
        src.push(frame(full: true, rows: [FrameRow(y: 0, runs: [FrameRun(x: 0, w: 2, t: "ok", s: 0)])]))
        XCTAssertEqual(v.framesApplied, 1)
        XCTAssertEqual(v.grid.text(row: 0), "ok")
        src.push(frame("other/pane", full: true, rows: []))
        XCTAssertEqual(v.framesApplied, 1, "frames for other panes are ignored")
        // focus line in the machine colour on top, dimmed grid when unfocused
        let rep = Snapshot.render(v, scale: 1)!
        XCTAssertEqual(rep.colorAt(x: 150, y: 0)?.hexString, "#f0b36a")
        let dim = PaneView(model: model(false), renderer: GridRenderer(font: UITheme.mono(12.5)), source: nil)
        dim.frame = v.frame
        dim.apply(frame(full: true, rows: [FrameRow(y: 0, runs: [FrameRun(x: 0, w: 3, t: "███", s: 0)])]))
        let d = Snapshot.render(dim, scale: 1)!
        let c = d.colorAt(x: 15, y: 40)!.usingColorSpace(.sRGB)!
        XCTAssertLessThan(c.redComponent, 0.75, "unfocused pane dimmed (~62%)")
        XCTAssertGreaterThan(c.redComponent, 0.5)
        XCTAssertNotEqual(d.colorAt(x: 150, y: 0)?.hexString, "#f0b36a")
    }
}

final class MergerTests: XCTestCase {
    func previewJSON(_ state: String) throws -> [String: Any] {
        let (vm, _) = PreviewScene.make(state: state, metrics: CellMetrics.make(font: UITheme.mono(12.5)))
        return try JSONSerialization.jsonObject(with: JSONEncoder().encode(vm)) as! [String: Any]
    }
    func testFullThenSectionDiff() throws {
        let m = ViewModelMerger()
        let full = try JSONSerialization.data(withJSONObject: ["seq": 1, "full": true, "changed": try previewJSON("default")])
        XCTAssertGreaterThanOrEqual(try m.apply(diffJSON: full).count, 9)
        XCTAssertNil(m.model?.palette)
        let pal = try previewJSON("palette")["palette"]!
        let d = try JSONSerialization.data(withJSONObject: ["seq": 2, "full": false, "changed": ["palette": pal]])
        XCTAssertEqual(try m.apply(diffJSON: d), ["palette"])
        XCTAssertEqual(m.model?.palette?.query, "spl")
        XCTAssertEqual(m.model?.sidebar.workspaces.count, 3, "untouched sections kept")
        XCTAssertEqual(m.seq, 2)
    }
    func testDecodesCoreShapeWithoutExtFields() throws {
        // core's JSON has none of the (ext) fields: they must decode as nil
        var o = try previewJSON("default")
        var ins = o["inspector"] as! [String: Any]; ins.removeValue(forKey: "content"); o["inspector"] = ins
        o.removeValue(forKey: "picker")
        let vm = try ViewModelUI.decode(JSONSerialization.data(withJSONObject: o))
        XCTAssertNil(vm.inspector.content)
        XCTAssertEqual(vm.windows[0].panes.count, 3)
    }
}

final class RootViewTests: XCTestCase {
    func makeRoot(_ state: String, theme: String = "graphite") -> (RootView, RecordingSink, FakeFrameSource) {
        let root = RootView(windowId: 1, frame: CGRect(origin: .zero, size: PreviewScene.size))
        let sink = RecordingSink(), src = FakeFrameSource()
        root.sink = sink; root.frameSource = src; root.offscreen = true
        let (vm, frames) = PreviewScene.make(state: state, theme: theme, metrics: root.renderer.metrics)
        frames.forEach(src.push)
        root.apply(vm)
        return (root, sink, src)
    }

    func testLayoutFollowsCoreRectsAndReportsElementFrames() {
        let (root, sink, _) = makeRoot("default")
        XCTAssertEqual(root.sidebar.frame, CGRect(x: 0, y: 0, width: 232, height: 860))
        XCTAssertEqual(root.inspector.frame.minX, 1080)
        XCTAssertEqual(root.panes.count, 3)
        XCTAssertEqual(root.panes["pane:HATLAS/P1"]?.grid.text(row: 0), "❯ cargo test -p mmuxd pane::")
        _ = Snapshot.render(root, scale: 1)   // draw once (chrome views compute element rects while drawing)
        root.reportFrames()
        let ids = Set(sink.lastFrames.keys)
        for id in ["sidebar", "sidebar.ws:1", "sidebar.session:S1", "sidebar.host:atlas", "insp", "insp.tab:diff", "insp.tab:doc",
                   "insp.add", "insp.content", "insp.hunk:h1", "status", "pane:HATLAS/P1", "handle:-0", "handle:1-0"] {
            XCTAssertTrue(ids.contains(id), id)
        }
        XCTAssertEqual(sink.lastFrames["status"], Rect(x: 232, y: 834, w: 1248, h: 26))
        XCTAssertEqual(root.element(at: CGPoint(x: 1100, y: 20)), "insp.tab:diff")
    }

    func testPopoverElements() {
        for (state, ids) in [("palette", ["palette", "palette.input", "palette.item:0", "palette.item:3"]),
                             ("picker", ["picker", "picker.input", "picker.host:forge", "picker.item:0"]),
                             ("connect", ["sheet.connect", "sheet.connect.step:2", "sheet.connect.otp", "sheet.connect.submit"])] {
            let (root, sink, _) = makeRoot(state)
            _ = Snapshot.render(root, scale: 1)
            root.reportFrames()
            for id in ids { XCTAssertNotNil(sink.lastFrames[id], "\(state): \(id)") }
        }
    }

    func testKeysGoToCoreRaw() {
        let (root, sink, _) = makeRoot("default")
        let e = NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: [.control], timestamp: 0, windowNumber: 0,
                                 context: nil, characters: "\u{13}", charactersIgnoringModifiers: "s", isARepeat: false, keyCode: 1)!
        root.keyDown(with: e)
        XCTAssertEqual(sink.keys.last, RawKey(keycode: 1, chars: "s", text: "\u{13}", mods: .ctrl))
        // ⌘-keys too (nothing hardcoded in Swift)
        let w = NSWindow(contentRect: root.frame, styleMask: [.titled], backing: .buffered, defer: true)
        w.contentView = root; w.makeFirstResponder(root)
        let cmdK = NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: [.command], timestamp: 0, windowNumber: 0,
                                    context: nil, characters: "k", charactersIgnoringModifiers: "k", isARepeat: false, keyCode: 40)!
        XCTAssertTrue(root.performKeyEquivalent(with: cmdK))
        XCTAssertEqual(sink.keys.last?.mods, .cmd)
    }

    func testPaletteFieldEditsLocallyAndSendsQueryIntent() {
        let (root, sink, _) = makeRoot("palette")
        let e = NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: [], timestamp: 0, windowNumber: 0,
                                 context: nil, characters: "i", charactersIgnoringModifiers: "i", isARepeat: false, keyCode: 34)!
        root.keyDown(with: e)
        XCTAssertEqual(sink.intents.last, #"{"intent":"palette_query","query":"spli"}"#)
        XCTAssertTrue(sink.keys.isEmpty)
        let down = NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: [], timestamp: 0, windowNumber: 0,
                                    context: nil, characters: "\u{F701}", charactersIgnoringModifiers: "\u{F701}", isARepeat: false, keyCode: 125)!
        root.keyDown(with: down)
        XCTAssertEqual(sink.keys.last?.keycode, 125, "arrows still go to core")
    }

    func testSynthesizedClickReachesCoreAsSynthetic() {
        let (root, sink, _) = makeRoot("default")
        let w = NSWindow(contentRect: root.frame, styleMask: [.titled], backing: .buffered, defer: false)
        w.contentView = root
        _ = Snapshot.render(root, scale: 1)
        let r = EventSynth.perform(.click(window: 1, x: 1100, y: 20, button: "left", count: 1, mods: ["cmd"]), in: w)
        if case .failure(let e) = r { XCTFail("\(e)") }
        let downs = sink.mice.filter { $0.kind == .down }
        XCTAssertEqual(downs.count, 1)
        XCTAssertEqual(downs[0].x, 1100); XCTAssertEqual(downs[0].y, 20)
        XCTAssertTrue(downs[0].synthetic)
        XCTAssertEqual(downs[0].mods, .cmd)
        XCTAssertEqual(downs[0].element, "insp.tab:diff")
        XCTAssertFalse(RootView.synthesizing)
        _ = EventSynth.perform(.drag(window: 1, x: 685, y: 300, toX: 600, toY: 300, mods: []), in: w)
        XCTAssertEqual(sink.mice.filter { $0.kind == .drag }.count, 8)
        XCTAssertEqual(sink.mice.last?.kind, .up)
        _ = EventSynth.perform(.keys(window: 1, events: [CtlKey(keycode: 1, chars: "s", text: "\u{13}", mods: 1, is_repeat: nil, is_release: nil)]), in: w)
        XCTAssertEqual(sink.keys.last?.synthetic, true)
        XCTAssertEqual(sink.keys.last?.mods, .ctrl)
    }

    func testShotWithCropAndMarks() throws {
        let (root, _, _) = makeRoot("default")
        let dir = NSTemporaryDirectory() + "mmux-ui-\(getpid())"
        let exp = expectation(description: "shot")
        let req = try CtlUIRequest.decode(Data(#"{"kind":"shot","window":1,"out":"\#(dir)/a.png","scale":2,"crop":{"x":0,"y":0,"w":232,"h":100},"marks":[{"label":"1","id":"sidebar","rect":{"x":0,"y":0,"w":232,"h":100}}]}"#.utf8))
        EventSynth.shot(req, root: root) { o in
            XCTAssertEqual(o["ok"] as? Bool, true)
            XCTAssertEqual(o["w"] as? Int, 464)
            XCTAssertEqual(o["h"] as? Int, 200)
            exp.fulfill()
        }
        wait(for: [exp], timeout: 5)
        XCTAssertTrue(FileManager.default.fileExists(atPath: "\(dir)/a.png"))
    }

    func testEveryMockStateAndThemeRenders() {
        for theme in BuiltinThemes.names {
            for s in PreviewScene.states {
                let (root, _, _) = makeRoot(s, theme: theme)
                let rep = Snapshot.render(root, scale: 1)!
                XCTAssertEqual(rep.pixelsWide, 1480)
                // window background is the theme's terminal colour (popover states add a scrim)
                if s == "palette" || s == "connect" { continue }
                XCTAssertEqual(rep.colorAt(x: 700, y: 820)?.hexString, BuiltinThemes.model(theme).ui["term"], "\(theme)/\(s)")
            }
        }
    }

    func testResizeModeOutlinesFocusedPane() {
        let (root, _, _) = makeRoot("resize")
        XCTAssertNotNil(root.panes["pane:HATLAS/P1"]?.outline)
        XCTAssertNil(root.panes["pane:HMBP/P2"]?.outline)
        let (r2, _, _) = makeRoot("default")
        XCTAssertNil(r2.panes["pane:HATLAS/P1"]?.outline)
    }
}

final class CtlDecodeTests: XCTestCase {
    func testDecode() throws {
        XCTAssertEqual(try CtlUIRequest.decode(Data(#"{"kind":"click","window":1,"x":3,"y":4,"button":"right","count":2,"mods":["cmd"]}"#.utf8)),
                       .click(window: 1, x: 3, y: 4, button: "right", count: 2, mods: ["cmd"]))
        XCTAssertEqual(try CtlUIRequest.decode(Data(#"{"kind":"drag","window":1,"x":1,"y":2,"to_x":3,"to_y":4,"mods":[]}"#.utf8)),
                       .drag(window: 1, x: 1, y: 2, toX: 3, toY: 4, mods: []))
        XCTAssertThrowsError(try CtlUIRequest.decode(Data(#"{"kind":"nope","window":1}"#.utf8)))
    }
    func testImageCompare() {
        let (root, _, _) = RootViewTests().makeRoot("default")
        let a = Snapshot.render(root, scale: 1)!, b = Snapshot.render(root, scale: 1)!
        XCTAssertEqual(Snapshot.compare(a, b).frac, 0)
        let (r2, _, _) = RootViewTests().makeRoot("palette")
        XCTAssertGreaterThan(Snapshot.compare(a, Snapshot.render(r2, scale: 1)!).frac, 0.05)
    }
}
