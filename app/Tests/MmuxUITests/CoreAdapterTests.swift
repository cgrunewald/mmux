import XCTest
@testable import MmuxUI

/// core-vm.json is the fixture view model exactly as crates/mmux-ffi emits it (three-hosts.json).
final class CoreAdapterTests: XCTestCase {
    func coreVM() throws -> [String: Any] {
        let url = URL(fileURLWithPath: #filePath).deletingLastPathComponent().appendingPathComponent("core-vm.json")
        return try JSONSerialization.jsonObject(with: Data(contentsOf: url)) as! [String: Any]
    }
    func decode(_ s: [String: Any]) throws -> ViewModelUI {
        let m = ViewModelMerger()
        try m.apply(diffJSON: JSONSerialization.data(withJSONObject: ["seq": 1, "full": true, "changed": s]))
        return try XCTUnwrap(m.model)
    }

    func testRealCoreViewModelDecodes() throws {
        let vm = try decode(coreVM())
        // pane header: editor shows `program · file` and no right label
        let mbp = try XCTUnwrap(vm.windows[0].panes.first { $0.header.machine == "mbp" })
        XCTAssertEqual(mbp.header.cwd, "nvim · fanout.rs")
        XCTAssertNil(mbp.header.branch)
        let forge = try XCTUnwrap(vm.windows[0].panes.first { $0.header.machine == "forge" })
        XCTAssertEqual(forge.header.branch, "bench")  // mock: forge header right label
        // sidebar grouped by workspace; second line = core detail
        let byWs = Dictionary(grouping: vm.sidebar.sessions, by: { $0.workspace ?? "" })
        let groups = (try coreVM()["sidebar"] as! [String: Any])["groups"] as! [[String: Any]]
        for g in groups {
            let names = (g["sessions"] as! [[String: Any]]).map { $0["name"] as! String }
            XCTAssertEqual(byWs[g["id"] as! String]?.map(\.name) ?? [], names, "group \(g["id"]!)")
        }
        XCTAssertEqual(vm.sidebar.sessions.count, groups.reduce(0) { $0 + ($1["sessions"] as! [Any]).count })
        XCTAssertEqual(vm.sidebar.sessions.first { $0.name == "keymap engine" }?.branch, "feat/keymap · needs input")
        // hosts: label replaces latency, off → dim
        XCTAssertEqual(byWs["sidebar.ws:2"]?.map(\.name), ["migrate invoices", "main"])
        let labels = ((try coreVM()["sidebar"] as! [String: Any])["hosts"] as! [[String: Any]]).map { $0["label"] as! String }
        XCTAssertEqual(vm.sidebar.hosts.map { $0.latency ?? "" }, labels)
        XCTAssertEqual(Array(labels.prefix(3)), ["local", "18 ms", "41 ms"])
        XCTAssertEqual(vm.sidebar.hosts.last?.dim, true)
        XCTAssertEqual(vm.status.ahead, "↑2")
        XCTAssertEqual(vm.status.context, "atlas · feat/fanout · ↑2")
        XCTAssertEqual(vm.status.mode_label, "main")
        // inspector Changes tab: the fixture's diff (mock: 2 files · +14 −3)
        let c = try XCTUnwrap(vm.inspector.content)
        XCTAssertEqual(c.kind, "diff")
        XCTAssertEqual(c.sub?.text, "atlas · feat/fanout")
        XCTAssertEqual(c.sub?.summary?.map(\.t).joined(), "2 files  +14 −3")
        XCTAssertEqual(c.diff?.map(\.path), ["crates/mmuxd/src/pty/fanout.rs", "crates/mmuxd/tests/pane.rs"])
    }

    func testStatusAheadAndPaletteChips() throws {
        var s = try coreVM()
        var st = s["status"] as! [String: Any]
        st["ahead"] = 2
        s["status"] = st
        s["palette"] = ["query": "spl", "selected": 0, "items": [
            ["id": "palette.item:0", "kind": "command", "title": "Split right", "subtitle": "on atlas", "score": 9,
             "color": NSNull(), "section": "Commands", "section_start": true, "key_chips": ["⌃S", "\\"], "matches": [0, 1, 2]],
        ]]
        let vm = try decode(s)
        XCTAssertEqual(vm.status.ahead, "↑2")
        let r = try XCTUnwrap(vm.palette?.items.first)
        XCTAssertEqual(r.group, "Commands")
        XCTAssertEqual(r.binding, "⌃S \\")
        XCTAssertEqual(r.matches, [0, 1, 2])
    }

    func testInspectorDiffContent() throws {
        var s = try coreVM()
        var insp = s["inspector"] as! [String: Any]
        insp["content"] = [
            "type": "diff", "header": "atlas · feat/fanout", "machine": ["name": "atlas", "color": "#f0b36a"],
            "files_count": 2, "added": 14, "deleted": 3, "summary": "2 files · +14 −3",
            "stage_all_id": "insp.diff.stage_all", "staged": false,
            "files": [["id": "insp.diff.file:a.rs", "path": "crates/mmuxd/src/pty/fanout.rs", "status": "modified",
                       "added": 11, "deleted": 3, "binary": false,
                       "hunks": [["id": "insp.diff.hunk:h1", "hunk": "h1", "header": "@@ -132,13 +132,21 @@ impl Subscriber",
                                  "stage_id": "insp.diff.stage:h1",
                                  "lines": [["kind": "ctx", "no": 134, "text": "fn push"],
                                            ["kind": "del", "no": NSNull(), "text": "if a"],
                                            ["kind": "add", "no": 135, "text": "if b"]]]]]],
        ]
        s["inspector"] = insp
        let vm = try decode(s)
        let c = try XCTUnwrap(vm.inspector.content)
        XCTAssertEqual(c.kind, "diff")
        XCTAssertEqual(c.sub?.text, "atlas · feat/fanout")
        XCTAssertEqual(c.sub?.action, "Stage all")
        XCTAssertEqual(c.sub?.summary?.map(\.t).joined(), "2 files  +14 −3")
        let f = try XCTUnwrap(c.diff?.first)
        XCTAssertEqual(f.add, 11); XCTAssertEqual(f.del, 3)
        XCTAssertEqual(f.hunks[0].lines.map(\.k), [" ", "-", "+"])
        XCTAssertEqual(f.hunks[0].lines.map(\.n), [134, nil, 135])
        // renders and reports the hunk element under core's id
        let v = InspectorContentView(frame: CGRect(x: 0, y: 0, width: 420, height: 600))
        v.model = c
        v.relayout()
        let img = NSImage(size: v.bounds.size)
        img.lockFocusFlipped(true)
        v.draw(v.bounds)
        img.unlockFocus()
        XCTAssertTrue(v.elements.contains { $0.0 == "insp.diff.hunk:h1" })
        XCTAssertTrue(v.elements.contains { $0.0 == "insp.diff.stage_all" })
        XCTAssertTrue(v.elements.contains { $0.0 == "insp.diff.stage:h1" })
        XCTAssertTrue(v.elements.contains { $0.0 == "insp.diff.file:a.rs" })
    }
}
