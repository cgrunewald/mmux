import AppKit
import XCTest
@testable import MmuxUI

/// Wave 7: diff layout/cursor/actions (G8, N3), plugin view model (X4), terminal settings (Y3),
/// selection intent (Z8), approval groups (F7). JSON fixtures are core's real output.
final class Wave7Tests: XCTestCase {
    func load(_ name: String) throws -> [String: Any] {
        let url = URL(fileURLWithPath: #filePath).deletingLastPathComponent().appendingPathComponent(name)
        return try JSONSerialization.jsonObject(with: Data(contentsOf: url)) as! [String: Any]
    }
    func decode(_ s: [String: Any], overlay: [String: Any] = [:]) throws -> ViewModelUI {
        let m = ViewModelMerger()
        m.overlay = overlay
        try m.apply(diffJSON: JSONSerialization.data(withJSONObject: ["seq": 1, "full": true, "changed": s]))
        return try XCTUnwrap(m.model)
    }
    func render(_ c: InspectorContent, width: CGFloat = 420) -> InspectorContentView {
        let v = InspectorContentView(frame: CGRect(x: 0, y: 0, width: width, height: 600))
        v.model = c
        v.relayout()
        let img = NSImage(size: v.bounds.size)
        img.lockFocusFlipped(true)
        v.draw(v.bounds)
        img.unlockFocus()
        return v
    }

    // MARK: G8 / N3 diff

    func testUnifiedDiffCarriesActionIdsAndOldNumbers() throws {
        let c = try XCTUnwrap(decode(load("core-vm.json")).inspector.content)
        XCTAssertEqual(c.layout, "unified")
        let f = try XCTUnwrap(c.diff?.first)
        XCTAssertEqual(f.stage_id, "insp.diff.file_stage:crates/mmuxd/src/pty/fanout.rs")
        XCTAssertEqual(f.discard_id, "insp.diff.file_discard:crates/mmuxd/src/pty/fanout.rs")
        let h = f.hunks[0]
        XCTAssertTrue(h.discard_id?.hasPrefix("insp.diff.discard:") == true)
        XCTAssertEqual(h.lines[0].n, 134); XCTAssertEqual(h.lines[0].o, 132)
        let v = render(c)
        let ids = Set(v.elements.map(\.0))
        // every file/hunk/stage/discard id is a hit target (ctl click --el), whether or not it's drawn
        XCTAssertTrue(ids.contains(f.id!))
        XCTAssertTrue(ids.contains(h.id))
        XCTAssertTrue(ids.contains(h.stage_id!)); XCTAssertTrue(ids.contains(h.discard_id!))
        XCTAssertTrue(ids.contains(f.stage_id!)); XCTAssertTrue(ids.contains("insp.diff.stage_all"))
        XCTAssertFalse(ids.contains(h.unstage_id!))
    }

    func testSplitLayoutAlignsOldAndNewAndMarksCursorFile() throws {
        let c = try XCTUnwrap(decode(load("core-vm-split.json")).inspector.content)
        XCTAssertEqual(c.layout, "split")
        XCTAssertEqual(c.cursor, "file:crates/mmuxd/src/pty/fanout.rs")
        let f = try XCTUnwrap(c.diff?.first)
        XCTAssertEqual(f.selected, true)
        let rows = try XCTUnwrap(f.hunks[0].rows)
        XCTAssertGreaterThan(rows.count, 0)
        XCTAssertEqual(rows[1].left?.k, "-"); XCTAssertEqual(rows[1].left?.n, 133)
        XCTAssertEqual(rows[1].right?.k, "+"); XCTAssertEqual(rows[1].right?.n, 135)
        // split height = rows (not lines); unified height differs when rows pair del+add
        // wide enough that no line wraps (narrow widths wrap, see FinalFixTests)
        let split = render(c, width: 2400)
        var u = c; u.layout = "unified"
        let unified = render(u, width: 2400)
        let lines = c.diff!.flatMap(\.hunks).map(\.lines.count).reduce(0, +)
        let srows = c.diff!.flatMap(\.hunks).map { $0.rows?.count ?? 0 }.reduce(0, +)
        XCTAssertEqual(unified.measure() - split.measure(), CGFloat(lines - srows) * InspectorContentView.lineH, accuracy: 0.5)
        XCTAssertTrue(InspectorContentView(frame: .zero).isCursor(c, file: f))
    }

    func testStagedDiffOffersUnstage() throws {
        var s = try load("core-vm.json")
        var insp = s["inspector"] as! [String: Any]
        var content = insp["content"] as! [String: Any]
        content["staged"] = true
        insp["content"] = content; s["inspector"] = insp
        let c = try XCTUnwrap(decode(s).inspector.content)
        XCTAssertEqual(c.sub?.action, "Unstage all")
        XCTAssertEqual(c.sub?.action_id, "insp.diff.unstage_all")
        let ids = Set(render(c).elements.map(\.0))
        XCTAssertTrue(ids.contains(c.diff![0].hunks[0].unstage_id!))
        XCTAssertFalse(ids.contains(c.diff![0].hunks[0].discard_id!))
    }

    // MARK: X4 plugin view model

    static func plugin(_ body: [String: Any], toolbar: [String] = ["plugin.act:0"]) -> [String: Any] {
        ["inspector": ["content": ["type": "plugin", "header": "todo", "view": [:] as [String: Any], "model": [
            "plugin": "todo", "view": "main", "title": "Todos", "toolbar": toolbar,
            "actions": [["id": "plugin.act:0", "command": "refresh", "args": NSNull(), "title": "Refresh"],
                        ["id": "plugin.act:1", "command": "open", "args": ["id": 1], "title": "Open"],
                        ["id": "plugin.act:2", "command": "save", "args": NSNull(), "title": "Save"]],
            "body": body,
        ] as [String: Any]] as [String: Any]]]
    }

    func pluginContent(_ body: [String: Any]) throws -> InspectorContent {
        try XCTUnwrap(decode(load("core-vm.json"), overlay: Wave7Tests.plugin(body)).inspector.content)
    }

    func testPluginTreeListTableMarkdownInvalid() throws {
        let tree = try pluginContent(["kind": "tree", "rows": [
            ["id": "plugin.item:a", "label": "src", "depth": 0, "expanded": true, "has_children": true, "action": NSNull()],
            ["id": "plugin.item:b", "label": "main.rs", "description": "12 lines", "badge": "M", "depth": 1,
             "expanded": false, "has_children": false, "action": "plugin.act:1"]]])
        XCTAssertEqual(tree.kind, "plugin")
        XCTAssertEqual(tree.pmodel?.body.rows?.count, 2)
        var ids = Set(render(tree).elements.map(\.0))
        XCTAssertTrue(ids.isSuperset(of: ["plugin.act:0", "plugin.item:a", "plugin.item:b"]))

        let table = try pluginContent(["kind": "table",
            "columns": [["id": "n", "title": "Name", "align": "left"], ["id": "s", "title": "Size", "align": "right"]],
            "rows": [["id": "plugin.row:1", "cells": ["a.txt", "3 KB"], "action": "plugin.act:1"]]])
        XCTAssertEqual(table.pmodel?.body.columns?.last?.align, "right")
        ids = Set(render(table).elements.map(\.0))
        XCTAssertTrue(ids.contains("plugin.row:1"))

        let md = try pluginContent(["kind": "markdown", "text": "**bold** and `code`"])
        XCTAssertGreaterThan(render(md).measure(), 60)

        let bad = try pluginContent(["kind": "invalid", "message": "view.kind missing"])
        XCTAssertEqual(bad.pmodel?.body.message, "view.kind missing")
        _ = render(bad)
        XCTAssertEqual(PluginVM.actionIndex("plugin.act:12"), 12)
        XCTAssertNil(PluginVM.actionIndex("plugin.item:x"))
    }

    func testPluginFormEditsCheckboxSelectAndSubmitsValues() throws {
        let form = try pluginContent(["kind": "form", "submit": "plugin.act:2", "fields": [
            ["id": "plugin.field:title", "key": "title", "label": "Title", "input": "text", "value": "", "placeholder": "New todo",
             "multiline": false, "options": [], "required": true],
            ["id": "plugin.field:pri", "key": "pri", "label": "Priority", "input": "number", "value": 2, "multiline": false,
             "options": [], "required": false],
            ["id": "plugin.field:done", "key": "done", "label": "Done", "input": "checkbox", "value": false, "multiline": false,
             "options": [], "required": false],
            ["id": "plugin.field:list", "key": "list", "label": "List", "input": "select", "value": "work", "multiline": false,
             "options": [["value": "work", "label": "Work"], ["value": "home", "label": "Home"]], "required": false]]])
        // drive through RootView like a user: click fields, type, submit
        let sink = RecordingSink()
        let root = RootView(windowId: 1, frame: CGRect(x: 0, y: 0, width: 1480, height: 860))
        root.sink = sink
        var vm = try decode(load("core-vm.json"))
        vm.inspector.content = form
        vm.connect = nil
        root.apply(vm)
        let c = root.inspector.content
        XCTAssertNotNil(c.model?.pmodel)
        root.pluginClick("plugin.field:title")
        XCTAssertEqual(c.formFocus, "title")
        for ch in "Buy milk" {
            let e = NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: [], timestamp: 0, windowNumber: 0, context: nil,
                                     characters: String(ch), charactersIgnoringModifiers: String(ch), isARepeat: false, keyCode: 0)!
            XCTAssertTrue(root.editForm(e))
        }
        root.pluginClick("plugin.field:done")
        root.pluginClick("plugin.field:list")
        root.pluginClick(InspectorContentView.formSubmitId)
        let sent = try XCTUnwrap(sink.intents.last { $0.contains("plugin_view") })
        XCTAssertEqual(sink.intents.last, Intents.textFieldFocus(nil), "submit drops field focus")
        let o = try pluginActionSent(sent) // f62: the `plugin action` command
        XCTAssertEqual(o["action"] as? Int, 2)
        let v = o["values"] as! [String: Any]
        XCTAssertEqual(v["title"] as? String, "Buy milk")
        XCTAssertEqual(v["pri"] as? Double, 2)
        XCTAssertEqual(v["done"] as? Bool, true)
        XCTAssertEqual(v["list"] as? String, "home")
        XCTAssertNil(c.formFocus)
    }

    // MARK: Y3 terminal settings

    func testTerminalSettingsDecodeAndApply() throws {
        let vm0 = try decode(load("core-vm.json"))
        XCTAssertEqual(vm0.terminal?.font_family ?? [], [])
        let ts: [String: Any] = ["terminal": ["font_family": ["No Such Font", "Menlo"], "font_size": 14, "cursor_style": "bar",
                                              "cursor_blink": true, "window_padding_x": 8, "window_padding_y": 4,
                                              "background_opacity": 0.9, "font_thicken": true, "adjust_cell_height": "10%",
                                              "options": ["theme": "x"], "ghostty_config": "~/.config/ghostty/config"]]
        let vm = try decode(load("core-vm.json"), overlay: ts)
        let t = try XCTUnwrap(vm.terminal)
        XCTAssertEqual(t.cursor_style, "bar")
        XCTAssertEqual(t.lineHeight(fontSize: 14), 1.5 * 1.1, accuracy: 0.0001)
        XCTAssertEqual(TerminalSettingsModel(adjust_cell_height: "2").lineHeight(fontSize: 10), 1.7, accuracy: 0.0001)
        let (font, lh) = RootView.terminalFont(theme: UITheme(BuiltinThemes.model("graphite")), settings: t)
        XCTAssertEqual(font.familyName, "Menlo"); XCTAssertEqual(font.pointSize, 14)
        XCTAssertEqual(lh, 1.65, accuracy: 0.001)
        let root = RootView(windowId: 1, frame: CGRect(x: 0, y: 0, width: 1480, height: 860))
        root.apply(vm)
        XCTAssertEqual(root.renderer.cache.base.familyName, "Menlo")
        let p = try XCTUnwrap(root.panes.values.first)
        XCTAssertEqual(p.cursorStyle, "bar")
        // window-padding is core geometry now (term_rect / cols); Swift adds none of its own
        XCTAssertEqual(p.bgOpacity, 0.9, accuracy: 0.001)
        XCTAssertTrue(p.thicken)
    }

    // MARK: Z8 selection

    func testSelectionTextAndIntent() throws {
        let g = GridBuffer()
        let f = PaneFrameModel(pane: "atlas/p1", seq: 1, cols: 12, rows: 2, full: true, default_fg: "#ffffff", default_bg: "#000000",
                               cursor: FrameCursor(x: 0, y: 0), styles: [FrameStyle()],
                               lines: [FrameRow(y: 0, runs: [FrameRun(x: 0, w: 11, t: "hello world", s: 0)]),
                                       FrameRow(y: 1, runs: [FrameRun(x: 0, w: 5, t: "again", s: 0)])],
                               selection: FrameSelectionRange(start: (6, 0), end: (2, 1)))
        g.apply(f)
        XCTAssertEqual(g.selectedText(), "world\naga")
        let j = Intents.selection(pane: PaneRefModel(host_id: "atlas", pane_id: "p1"), text: "world")
        let o = try JSONSerialization.jsonObject(with: Data(j.utf8)) as! [String: Any]
        XCTAssertEqual(o["intent"] as? String, "selection")
        XCTAssertEqual((o["pane"] as? [String: String])?["pane_id"], "p1")
        XCTAssertEqual(o["text"] as? String, "world")
        let clear = try JSONSerialization.jsonObject(with: Data(Intents.selection(pane: nil, text: "").utf8)) as! [String: Any]
        XCTAssertTrue(clear["text"] is NSNull)

        // PaneView reports selection changes once per change
        let pm = try XCTUnwrap(decode(load("core-vm.json")).windows.first?.panes.first)
        let pv = PaneView(model: pm, renderer: GridRenderer(font: UITheme.mono(12.5)), source: nil)
        var got: [String] = []
        pv.onSelection = { _, t in got.append(t) }
        pv.apply(f)
        pv.apply(f)
        var f2 = f; f2.selection = nil
        pv.apply(f2)
        XCTAssertEqual(got, ["world\naga", ""])
    }

    func testCoreSelectionMouseReportingAndJSONShape() throws {
        // the exact JSON core sends (ffi-api.md §PaneFrame)
        let j = ##"{"pane":"a/p","seq":7,"cols":20,"rows":3,"full":true,"default_fg":"#d8dae5","default_bg":"#191b24","cursor":{"x":0,"y":0,"visible":true,"blinking":false,"style":"block","color":null,"wide":false},"styles":[{"flags":0,"u":0}],"lines":[{"y":0,"runs":[{"x":0,"w":11,"t":"$ cargo run","s":0}]}],"title":"t","bells":0,"selection":{"start":[2,0],"end":[6,0]},"mouse_reporting":true}"##
        let f = try JSONDecoder().decode(PaneFrameModel.self, from: Data(j.utf8))
        XCTAssertEqual(f.mouse_reporting, true)
        let g = GridBuffer()
        g.apply(f)
        XCTAssertEqual(g.selection, [FrameSelection(y: 0, x0: 2, x1: 7)])
        XCTAssertEqual(g.selectedText(), "cargo")
        XCTAssertTrue(g.mouseReporting)
        // single-cell inclusive selection is kept
        var one = f; one.selection = FrameSelectionRange(start: (2, 0), end: (2, 0))
        g.apply(one)
        XCTAssertEqual(g.selectedText(), "c")
        // absent = none (core owns the selection)
        var none = f; none.selection = nil; none.full = false; none.lines = []
        g.apply(none)
        XCTAssertTrue(g.selection.isEmpty)
    }

    func testReplacedPaneViewKeepsNewViewsFrameSink() throws {
        // a replacement view subscribes before the old one is freed; the old one must not drop the sink
        let pm = try XCTUnwrap(decode(load("core-vm.json")).windows.first?.panes.first)
        let src = FakeFrameSource()
        var old: PaneView? = PaneView(model: pm, renderer: GridRenderer(font: UITheme.mono(12.5)), source: src)
        let new = PaneView(model: pm, renderer: GridRenderer(font: UITheme.mono(12.5)), source: src)
        XCTAssertNotNil(old)
        old = nil
        XCTAssertNotNil(src.sinks[pm.pane.string], "new view still receives frames")
        let before = new.framesApplied
        src.sinks[pm.pane.string]?(frame(pm.pane.string, full: true, rows: []))
        XCTAssertEqual(new.framesApplied, before + 1)
    }

    func testTextFieldFocusIntentFollowsFormAndConnectFields() throws {
        let form = try pluginContent(["kind": "form", "submit": "plugin.act:2", "fields": [
            ["id": "plugin.field:title", "key": "title", "label": "Title", "input": "text", "value": "", "multiline": false,
             "options": [], "required": true]]])
        let sink = RecordingSink()
        let root = RootView(windowId: 1, frame: CGRect(x: 0, y: 0, width: 1480, height: 860))
        root.sink = sink
        var vm = try decode(load("core-vm.json"))
        vm.connect = nil
        vm.inspector.content = form
        root.apply(vm)
        let focusIntents = { sink.intents.filter { $0.contains("text_field_focus") } }
        XCTAssertTrue(focusIntents().isEmpty)
        root.pluginClick("plugin.field:title")
        XCTAssertEqual(focusIntents().last, Intents.textFieldFocus("plugin.field:title"))
        root.pluginClick(nil)   // click elsewhere
        XCTAssertEqual(focusIntents().last, Intents.textFieldFocus(nil))
        // the connect sheet's code field
        var vm2 = try decode(load("core-vm.json"))
        XCTAssertNotNil(vm2.connect?.prompt)
        vm2.inspector.content = form
        root.apply(vm2)
        XCTAssertEqual(focusIntents().last, Intents.textFieldFocus("sheet.connect.otp"))
        XCTAssertEqual(focusIntents().count, 3)
    }

    func testPaletteSubtitleFuzzyAndHeaderDiagnostics() throws {
        XCTAssertEqual(PaletteOverlay.fuzzyIndices("spl", in: "forge · mmux · splice-bench"), Set(15..<18))
        XCTAssertEqual(PaletteOverlay.fuzzyIndices("sb", in: "splice-bench"), [0, 7])
        XCTAssertEqual(PaletteOverlay.fuzzyIndices("zz", in: "splice"), [])
        var s = try load("core-vm.json")
        var w = (s["windows"] as! [[String: Any]])
        var panes = w[0]["panes"] as! [[String: Any]]
        var h = panes[1]["header"] as! [String: Any]
        h["path"] = "nvim · fanout.rs ●"; h["diagnostics"] = ["error": 2, "warn": 1, "info": 0, "hint": 0]
        panes[1]["header"] = h; w[0]["panes"] = panes; s["windows"] = w
        let vm = try decode(s)
        let hd = vm.windows[0].panes[1].header
        XCTAssertEqual(hd.cwd, "nvim · fanout.rs ●")
        XCTAssertEqual(hd.diagnostics, DiagBadge(error: 2, warn: 1, info: 0, hint: 0))
    }

    // MARK: F7 approval groups

    func testApproveParsesForEveryCtlGroup() throws {
        for what in ApprovalText.groups {
            let r = try CtlUIRequest.decode(JSONSerialization.data(withJSONObject: ["kind": "approve", "window": 1, "agent": "claude", "what": what]))
            guard case .approve(_, let agent, let w) = r else { return XCTFail("approve \(what)") }
            XCTAssertEqual(agent, "claude"); XCTAssertEqual(w, what)
            XCTAssertTrue(ApprovalText.title(agent: agent, what: what).hasPrefix("claude wants to "))
            XCTAssertFalse(ApprovalText.phrase(what).hasPrefix("use \(what)"), what)
        }
        XCTAssertEqual(ApprovalText.groups.count, 8)
    }

    func testPluginActionIntent() throws {
        // f62: `plugin action <n> --values <json>` as a typed command
        let raw = try JSONSerialization.jsonObject(with: Data(Intents.pluginAction(3, values: ["a": 1]).utf8)) as! [String: Any]
        XCTAssertEqual(raw["intent"] as? String, "commands")
        let o = try pluginActionSent(Intents.pluginAction(3, values: ["a": 1]))
        XCTAssertEqual(o["action"] as? Int, 3)
        XCTAssertEqual((o["values"] as? [String: Int])?["a"], 1)
    }
}

/// f62: a sent `plugin action` command → `{"action": n, "values": {…}}` (the pre-f62 intent's shape).
func pluginActionSent(_ sent: String) throws -> [String: Any] {
    let o = try JSONSerialization.jsonObject(with: Data(sent.utf8)) as! [String: Any]
    let c = try XCTUnwrap((o["commands"] as? [[String: Any]])?.first)
    XCTAssertEqual(c["cmd"] as? String, "plugin_view")
    let a = try XCTUnwrap(((c["args"] as? [String: Any])?["action"]) as? [String: Any])
    var out: [String: Any] = ["action": a["index"] as Any]
    if let v = a["values"] as? String { out["values"] = try JSONSerialization.jsonObject(with: Data(v.utf8)) }
    return out
}
