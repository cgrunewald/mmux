import XCTest
@testable import MmuxUI

final class WebPaneTests: XCTestCase {
    func testRefreshChangesPanelEqualityButPreservesBridgeIdentity() throws {
        func panel(_ revision: String) throws -> AppPanelModel {
            let raw = ["type": "app_panel", "app": "factory", "panel": "board", "entry": "index.html", "revision": revision]
            let content = CoreAdapter.inspector(["content": raw])["content"] as? CoreAdapter.J
            let data = try JSONSerialization.data(withJSONObject: XCTUnwrap(content?["app_panel"]))
            return try JSONDecoder().decode(AppPanelModel.self, from: data)
        }
        let first = try panel("tree1")
        XCTAssertEqual(first, try panel("tree1"))
        XCTAssertNotEqual(first, try panel("tree2"))
        XCTAssertEqual(first.key, try panel("tree2").key)
    }
}

extension WebPaneTests {
    @MainActor
    func testPanelHeader() {
        func pane(_ app: String) -> CoreAdapter.J {
            ["header": ["machine": app, "path": "Factory"], "web": ["app": app, "panel": "board", "title": "Factory"]]
        }
        func labels(_ panes: [CoreAdapter.J]) -> [String] {
            let w = CoreAdapter.window(["panes": panes])
            return (w["panes"] as? [CoreAdapter.J] ?? []).compactMap { ($0["header"] as? CoreAdapter.J)?["cwd"] as? String }
        }
        XCTAssertEqual(labels([pane("factory")]), ["Factory"])
        XCTAssertEqual(labels([pane("factory"), pane("other")]), ["Factory · factory/board", "Factory · other/board"])
        // GH #26: one rule for every pane kind, from core's header_mid (pane at y 300, header line at 322)
        let row = CGRect(x: 0, y: 0, width: 300, height: 26)
        XCTAssertEqual(PaneView.headerCenter(row, paneY: 300, headerMid: 322), 22)
        XCTAssertEqual(PaneView.headerCenter(row, paneY: 300, headerMid: nil), row.midY)
    }
}
