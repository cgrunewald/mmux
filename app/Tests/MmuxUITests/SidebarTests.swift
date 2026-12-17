import XCTest
@testable import MmuxUI

final class SidebarTests: XCTestCase {
    private var shell: SessionRowModel {
        SessionRowModel(id: "sidebar.session:hero", glyph: "○", status: "idle", pulse: false, name: "hero",
                        host_dots: [Dot(name: "devbox", color: "#123456")], active: false)
    }

    func testSingleLineAndRepeatedTitle() {
        var row = shell
        XCTAssertFalse(row.hasSecondLine)
        XCTAssertEqual(row.sidebarTitle(soleSessionOf: "hero"), "devbox")
        XCTAssertEqual(row.sidebarTitle(soleSessionOf: nil), "hero")
        XCTAssertEqual(row.sidebarTitle(soleSessionOf: "other"), "hero")
        row.host_dots[0].name = "hero"
        XCTAssertEqual(row.sidebarTitle(soleSessionOf: "hero"), "@hero")
        XCTAssertEqual(row.id, "sidebar.session:hero")
    }

    func testDenseSidebarExposesOnlyVisibleFrames() throws {
        let root = RootView(windowId: 1, frame: CGRect(origin: .zero, size: PreviewScene.size))
        root.offscreen = true
        var (vm, _) = PreviewScene.make(state: "default", theme: "graphite", metrics: root.renderer.metrics)
        vm.sidebar.sessions = (1...20).map { i in
            var row = shell
            row.id = "sidebar.session:test\(i)"
            row.workspace = vm.sidebar.workspaces[0].id
            return row
        }
        vm.windows[0].sidebar_scroll = SidebarScrollModel(offset: 267, footer_top: 290, host_offset: 0)
        root.apply(vm)
        _ = try XCTUnwrap(Snapshot.render(root.sidebar, scale: 1))
        let rows = root.sidebar.elements.filter { $0.0.hasPrefix("sidebar.session:") }
        XCTAssertEqual(rows.first?.0, "sidebar.session:test11")
        XCTAssertEqual(rows.last?.0, "sidebar.session:test20")
        XCTAssertEqual(rows.count, 10)
        XCTAssertEqual(rows.last?.1.maxY, 290)
        XCTAssertTrue(rows.allSatisfy { $0.1.height == 24 })
    }

    func testScrolledRowsNeverHitTitlebarOrFooter() {
        let list = CGRect(x: 0, y: 50, width: 232, height: 200)
        func row(_ y: CGFloat) -> CGRect? {
            SidebarView.clipped(CGRect(x: 8, y: y, width: 216, height: 24), to: list)
        }
        XCTAssertNil(row(26))
        XCTAssertEqual(row(40)?.minY, 50)
        XCTAssertEqual(row(240)?.maxY, 250)
        XCTAssertNil(row(250))
    }

    /// GH #27: a session row may carry its nested app panels; JSON without `panels` (older cores) still decodes.
    func testPanelsDecodeAndOldRowsStillDecode() throws {
        let old = #"{"id":"sidebar.session:hero","glyph":"○","status":"idle","pulse":false,"name":"hero","host_dots":[],"active":false}"#
        XCTAssertNil(try JSONDecoder().decode(SessionRowModel.self, from: Data(old.utf8)).panels)
        let new = #"{"id":"sidebar.session:hero","glyph":"○","status":"idle","pulse":false,"name":"hero","host_dots":[],"active":true,"#
            + #""panels":[{"id":"sidebar.session:web/P1","glyph":"●","status":"running","pulse":false,"name":"Factory","host_dots":[],"#
            + #""active":true,"detail":"2 need you","kind":"web","app":"factory","pane":"web/P1"}]}"#
        let row = try JSONDecoder().decode(SessionRowModel.self, from: Data(new.utf8))
        XCTAssertEqual(row.panels?.map(\.id), ["sidebar.session:web/P1"])
        XCTAssertEqual(row.panels?.first?.name, "Factory")
        XCTAssertTrue(row.panels?.first?.isWebPane == true)
    }

    /// GH #27: nested panels are drawn as one line each under their session row, each its own clickable element.
    func testNestedPanelsAreLinesUnderTheirSession() throws {
        let root = RootView(windowId: 1, frame: CGRect(origin: .zero, size: PreviewScene.size))
        root.offscreen = true
        var (vm, _) = PreviewScene.make(state: "default", theme: "graphite", metrics: root.renderer.metrics)
        var row = shell
        row.workspace = vm.sidebar.workspaces[0].id
        row.active = true
        var panel = shell
        panel.id = "sidebar.session:web/P1"
        panel.name = "Factory"
        panel.glyph = "●"
        panel.host_dots = []
        panel.detail = "2 need you"
        panel.active = true
        var log = panel
        log.id = "sidebar.session:web/P2"
        log.name = "Factory log"
        log.active = false
        row.panels = [panel, log]
        vm.sidebar.sessions = [row]
        vm.windows[0].sidebar_scroll = nil
        root.apply(vm)
        _ = try XCTUnwrap(Snapshot.render(root.sidebar, scale: 1))
        let els = Dictionary(root.sidebar.elements.map { ($0.0, $0.1) }, uniquingKeysWith: { a, _ in a })
        let s = try XCTUnwrap(els["sidebar.session:hero"])
        let p1 = try XCTUnwrap(els["sidebar.session:web/P1"])
        let p2 = try XCTUnwrap(els["sidebar.session:web/P2"])
        XCTAssertEqual(p1.minY, s.maxY)
        XCTAssertEqual(p2.minY, p1.maxY)
        XCTAssertEqual(p1.height, SidebarView.panelH)
        XCTAssertEqual(SidebarView.panelH, 20, "core's metrics::SIDEBAR_PANEL_H")
    }

    func testEachSecondaryLabelReservesSecondLine() {
        var row = shell
        for key in [\SessionRowModel.branch, \.detail, \.attention] {
            row[keyPath: key] = "detail"
            XCTAssertTrue(row.hasSecondLine)
            row[keyPath: key] = ""
            XCTAssertFalse(row.hasSecondLine)
        }
        row.agents = AgentBadgeModel()
        XCTAssertFalse(row.hasSecondLine)
        row.agents?.text = "◆1"
        XCTAssertTrue(row.hasSecondLine)
    }
}
