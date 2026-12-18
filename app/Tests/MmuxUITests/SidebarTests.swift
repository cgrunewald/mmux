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

    /// An app's own session (the agents it started) reads as `<app> agents`, never as its `app:` key.
    func testAppSessionReadsAsItsAgents() {
        var row = shell
        row.name = "app:projects"
        XCTAssertEqual(row.sidebarTitle(soleSessionOf: nil), "projects agents")
        XCTAssertEqual(row.sidebarTitle(soleSessionOf: "app:projects"), "projects agents")
        row.name = "app:beads-fleet/worker"
        XCTAssertEqual(row.sidebarTitle(soleSessionOf: nil), "beads-fleet agents")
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

    // MARK: GH #28 the tabbed footer

    /// Hand-written core JSON (crates/mmux-model/src/view.rs `SidebarFoot`, agents.rs `AgentRowView`): the app links a
    /// prebuilt core, so the shapes are pinned here.
    static let footJSON = #"""
    {"tab":"agents","focused":true,"selected":"sidebar.foot.agent:F/301",
     "tabs":[{"id":"sidebar.foot.tab:agents","tab":"agents","label":"Agents","count":"◆1 ●1","count_state":"blocked","active":true},
             {"id":"sidebar.foot.tab:hosts","tab":"hosts","label":"Hosts","count":"2","active":false}],
     "agents":[
      {"id":"sidebar.foot.agent:F/301","key":"F/301","pane":{"host_id":"F","pane_id":"301"},"host":"forge","label":"Claude Code",
       "state":"blocked","status":"needs you · 1m","detail":"","seen":false,"heuristic":false,"legacy":false,"glyph":"◆","session":"main",
       "machine":"forge","place":"","age":"1m","note":"permission: Bash","title":"main",
       "workspace":{"index":"2","name":"ledger-api","color":"#7aa2f7","key":"⌃⌥2"}},
      {"id":"sidebar.foot.agent:F/401","key":"F/401","pane":{"host_id":"F","pane_id":"401"},"host":"forge","label":"Claude Code",
       "state":"working","status":"working","detail":"","seen":false,"heuristic":false,"legacy":false,"glyph":"●","session":"",
       "machine":"forge","place":"","age":"","note":null,"title":"Claude Code","attach":"as-01JFXA0000000000000000FAC1",
       "app_chip":"factory · fx-0d7.3",
       "agent_session":{"id":"as-01JFXA0000000000000000FAC1","harness":"claude","started_by":"started by factory","mode":"human",
         "human":{"id":"insp.agents.human:as-01JFXA0000000000000000FAC1","label":"you have control"},"tags":[]}}
     ]}
    """#

    func testFootDecodesAndOlderSidebarsStillDecode() throws {
        let f = try JSONDecoder().decode(SidebarFootModel.self, from: Data(Self.footJSON.utf8))
        XCTAssertEqual(f.tab, "agents")
        XCTAssertEqual(f.tabs.map(\.id), ["sidebar.foot.tab:agents", "sidebar.foot.tab:hosts"])
        XCTAssertEqual(f.tabs.first?.count, "◆1 ●1")
        XCTAssertEqual(f.agents?.first?.workspace?.index, "2")
        XCTAssertEqual(f.agents?.first?.workspace?.color, "#7aa2f7")
        XCTAssertEqual(f.agents?.last?.attach, "as-01JFXA0000000000000000FAC1")
        XCTAssertEqual(f.agents?.last?.app_chip, "factory · fx-0d7.3")
        XCTAssertNotNil(f.agents?.last?.agent_session?.human)
        let old = #"{"visible":true,"right":false,"workspaces":[],"sessions":[],"hosts":[]}"#
        XCTAssertNil(try JSONDecoder().decode(SidebarModel.self, from: Data(old.utf8)).foot)
    }

    private func footRoot(_ foot: SidebarFootModel?, top: CGFloat = 600) throws -> RootView {
        let root = RootView(windowId: 1, frame: CGRect(origin: .zero, size: PreviewScene.size))
        root.offscreen = true
        var (vm, _) = PreviewScene.make(state: "default", theme: "graphite", metrics: root.renderer.metrics)
        vm.sidebar.foot = foot
        vm.windows[0].sidebar_scroll = SidebarScrollModel(offset: 0, footer_top: top, host_offset: 0)
        root.apply(vm)
        _ = try XCTUnwrap(Snapshot.render(root.sidebar, scale: 1))
        return root
    }

    /// The tab strip sits on the divider; agent rows are core's metrics (tabs 26, row 38, 4 pt pad) apart; the
    /// divider is a 6 pt grab strip; the Hosts tab and an older core (no `foot`) draw the hosts.
    func testFootLayoutMatchesCoreMetrics() throws {
        XCTAssertEqual(SidebarView.footTabsH, 26, "core metrics::SIDEBAR_FOOT_TABS_H")
        XCTAssertEqual(SidebarView.agentH, 38, "core metrics::SIDEBAR_AGENT_H")
        XCTAssertEqual(SidebarView.footEmptyH, 30, "core metrics::SIDEBAR_FOOT_EMPTY_H")
        let foot = try JSONDecoder().decode(SidebarFootModel.self, from: Data(Self.footJSON.utf8))
        var root = try footRoot(foot)
        var els = Dictionary(root.sidebar.elements.map { ($0.0, $0.1) }, uniquingKeysWith: { a, _ in a })
        let tab = try XCTUnwrap(els["sidebar.foot.tab:agents"])
        XCTAssertNotNil(els["sidebar.foot.tab:hosts"])
        XCTAssertEqual(tab.maxY, 600 + SidebarView.footTabsH)
        let r1 = try XCTUnwrap(els["sidebar.foot.agent:F/301"])
        let r2 = try XCTUnwrap(els["sidebar.foot.agent:F/401"])
        XCTAssertEqual(r1.minY, 600 + 26 + 4)
        XCTAssertEqual(r1.height, 38)
        XCTAssertEqual(r2.minY, r1.maxY)
        XCTAssertEqual(els["sidebar.foot.divider"]?.midY, 600)
        XCTAssertFalse(els.keys.contains { $0.hasPrefix("sidebar.host:") }, "the Hosts tab is not drawn")
        XCTAssertEqual(SidebarView.agentsBodyH(foot), 8 + 2 * 38, "core SidebarFoot::body_h")

        // empty: one quiet line
        var none = foot
        none.agents = []
        none.empty = "No agents running"
        root = try footRoot(none)
        els = Dictionary(root.sidebar.elements.map { ($0.0, $0.1) }, uniquingKeysWith: { a, _ in a })
        XCTAssertEqual(els["sidebar.foot.empty"]?.height, SidebarView.footEmptyH)

        // the Hosts tab, and an older core without a footer: the hosts list
        var hosts = foot
        hosts.tab = "hosts"
        for f in [hosts, nil] as [SidebarFootModel?] {
            root = try footRoot(f)
            let ids = root.sidebar.elements.map(\.0)
            XCTAssertTrue(ids.contains { $0.hasPrefix("sidebar.host:") }, "\(ids)")
            XCTAssertFalse(ids.contains { $0.hasPrefix("sidebar.foot.agent:") })
            XCTAssertEqual(ids.contains("sidebar.foot.divider"), f != nil)
        }
    }
}
