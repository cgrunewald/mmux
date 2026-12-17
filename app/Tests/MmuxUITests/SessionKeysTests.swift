import XCTest
@testable import MmuxUI

/// GH #29: the session keys' view fields: the sidebar rows' number while the prefix is pending (`key_hint`), the
/// switcher's session / panel rows (workspace chip, agents badge) and the pane hints (`PaneModel.hint`).
final class SessionKeysTests: XCTestCase {
    func testNewFieldsDecodeAndOldJSONStillDecodes() throws {
        let row = #"{"id":"sidebar.session:api","glyph":"○","status":"idle","pulse":false,"name":"api","host_dots":[],"active":false,"key_hint":"2"}"#
        XCTAssertEqual(try JSONDecoder().decode(SessionRowModel.self, from: Data(row.utf8)).key_hint, "2")
        let pal = ##"{"id":"palette.item:0","kind":"session","title":"ops","subtitle":"[2] · mbp · main","workspace":"2","##
            + ##""workspace_color":"#5b8def","agents":{"working":1,"text":"●1","top":"working"}}"##
        let p = try JSONDecoder().decode(PaletteRowModel.self, from: Data(pal.utf8))
        XCTAssertEqual(p.workspace, "2")
        XCTAssertEqual(p.workspace_color, "#5b8def")
        XCTAssertEqual(p.agents?.text, "●1")
        let old = #"{"id":"palette.item:0","kind":"command","title":"Split right","subtitle":""}"#
        let o = try JSONDecoder().decode(PaletteRowModel.self, from: Data(old.utf8))
        XCTAssertNil(o.workspace)
        XCTAssertNil(o.agents)
    }

    func testPaneHintsOverlayFollowsThePanes() throws {
        let root = RootView(windowId: 1, frame: CGRect(origin: .zero, size: PreviewScene.size))
        root.offscreen = true
        var (vm, _) = PreviewScene.make(state: "default", theme: "graphite", metrics: root.renderer.metrics)
        root.apply(vm)
        XCTAssertTrue(root.paneHints.isHidden, "no hints, no overlay")
        XCTAssertFalse(vm.windows[0].panes.isEmpty)
        for i in vm.windows[0].panes.indices { vm.windows[0].panes[i].hint = "\(i + 1)" }
        root.apply(vm)
        XCTAssertFalse(root.paneHints.isHidden)
        XCTAssertEqual(root.paneHints.hints.map(\.text), vm.windows[0].panes.indices.map { "\($0 + 1)" })
        XCTAssertEqual(root.paneHints.hints.first?.rect, vm.windows[0].panes[0].rect.cg)
        _ = try XCTUnwrap(Snapshot.render(root, scale: 1))
    }

    func testKeyHintChipAndSwitcherRowsDraw() throws {
        let root = RootView(windowId: 1, frame: CGRect(origin: .zero, size: PreviewScene.size))
        root.offscreen = true
        var (vm, _) = PreviewScene.make(state: "default", theme: "graphite", metrics: root.renderer.metrics)
        for i in vm.sidebar.sessions.indices { vm.sidebar.sessions[i].key_hint = "\(i + 1)" }
        let pal = ##"{"query":"","selected":0,"placeholder":"Switch to a session or app panel","items":["##
            + ##"{"id":"palette.item:0","kind":"session","title":"api","subtitle":"[1] · mbp · main","workspace":"1","color":"#5b8def","##
            + ##""agents":{"blocked":1,"text":"◆1","top":"blocked"},"group":"Sessions"},"##
            + ##"{"id":"palette.item:1","kind":"web","title":"Factory","subtitle":"[2] devbox · factory","workspace":"2","##
            + ##""workspace_color":"#e0a040","icon":"●","group":"Sessions"}]}"##
        vm.palette = try JSONDecoder().decode(PaletteModel.self, from: Data(pal.utf8))
        root.apply(vm)
        _ = try XCTUnwrap(Snapshot.render(root.sidebar, scale: 1))
        _ = try XCTUnwrap(Snapshot.render(root.palette, scale: 1))
        XCTAssertEqual(root.palette.elements.filter { $0.0.hasPrefix("palette.item:") }.count, 2)
    }
}
