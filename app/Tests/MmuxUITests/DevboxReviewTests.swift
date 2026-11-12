import XCTest
@testable import MmuxUI

final class DevboxReviewTests: XCTestCase {
    func testRequestedCropNeverFallsBackToWholeWindow() throws {
        let view = NSView(frame: CGRect(x: 0, y: 0, width: 80, height: 60))
        XCTAssertEqual(Snapshot.render(view, scale: 2)?.pixelsWide, 160)
        XCTAssertNil(Snapshot.render(view, scale: 2, crop: .zero))
        XCTAssertNil(Snapshot.render(view, scale: 2, crop: CGRect(x: 90, y: 0, width: 4, height: 4)))
        let clipped = try XCTUnwrap(Snapshot.render(view, scale: 2, crop: CGRect(x: -5, y: 55, width: 20, height: 20)))
        XCTAssertEqual(clipped.pixelsWide, 30)
        XCTAssertEqual(clipped.pixelsHigh, 10)
    }

    func testScrollImmediatelyPublishesNewHitFrames() throws {
        let root = RootView(windowId: 1, frame: CGRect(origin: .zero, size: PreviewScene.size))
        root.offscreen = true
        var (vm, _) = PreviewScene.make(state: "default", theme: "graphite", metrics: root.renderer.metrics)
        let first = try XCTUnwrap(vm.sidebar.workspaces.first)
        vm.windows[0].sidebar_scroll = SidebarScrollModel(offset: 0, footer_top: 400, host_offset: 0)
        root.apply(vm)
        _ = Snapshot.render(root, scale: 1)
        root.reportFrames()
        XCTAssertNotNil(root.lastReportedFrames[first.id])
        vm.windows[0].sidebar_scroll?.offset = 80
        root.apply(vm)
        XCTAssertNil(root.lastReportedFrames[first.id])
        XCTAssertNotNil(root.lastReportedFrames[vm.sidebar.workspaces[1].id])
    }
}

extension DevboxReviewTests {
    func testTwoPagesKeepSeparateSubscriptionOwnership() throws {
        var a = PanelEventRoutes(), b = PanelEventRoutes()
        a.registered(1)
        b.registered(2)
        let args = try XCTUnwrap(JSONSerialization.jsonObject(with: Data("[1]".utf8)) as? [Any])
        XCTAssertFalse(b.begin("unsubscribe", args: args))
        XCTAssertTrue(a.subscriptions.contains(1))
        XCTAssertFalse(b.subscriptions.contains(1))
        XCTAssertTrue(a.begin("unsubscribe", args: args))
        XCTAssertFalse(a.begin("unsubscribe", args: args))
        XCTAssertEqual(b.subscriptions, [2])
        XCTAssertTrue(b.begin("unsubscribe", args: ["sub": UInt64(2)]))
        XCTAssertTrue(b.subscriptions.isEmpty)
        XCTAssertTrue(a.begin("context", args: [["watch": true]]))
        XCTAssertTrue(a.watchesContext)
        XCTAssertFalse(b.watchesContext)
        XCTAssertTrue(a.begin("context", args: []))
        XCTAssertTrue(a.watchesContext)
        XCTAssertTrue(a.begin("context", args: [["watch": false]]))
        XCTAssertFalse(a.watchesContext)
        XCTAssertTrue(b.begin("context", args: ["opts": ["watch": true]]))
        XCTAssertTrue(b.watchesContext)
    }

    func testSnapshotRejectsInvalidScale() {
        let view = NSView(frame: CGRect(x: 0, y: 0, width: 80, height: 60))
        for scale: CGFloat in [0, -1, .infinity, .nan, .greatestFiniteMagnitude] {
            XCTAssertNil(Snapshot.render(view, scale: scale))
        }
    }
}
