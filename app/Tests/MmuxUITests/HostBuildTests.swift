import XCTest
@testable import MmuxUI

final class HostBuildTests: XCTestCase {
    @MainActor func testBuildFailureGetsItsOwnLine() {
        var host = HostRowModel(id: "sidebar.host:atlas", name: "atlas", color: "#abcdef", state: "failed",
                                latency: "no daemon build for Linux aarch64", latency_color: nil, dim: true)
        XCTAssertGreaterThan(SidebarView.hostHeight(host), SidebarView.hostH)
        host.latency = "retrying in 1m"
        XCTAssertEqual(SidebarView.hostHeight(host), SidebarView.hostH)
    }
}
