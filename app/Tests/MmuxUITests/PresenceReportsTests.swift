import XCTest
@testable import MmuxUI

/// Lifecycle hooks: the Mac's presence reports (docs/hooks.md §3) carry the right durations.
final class PresenceReportsTests: XCTestCase {
    func testSleepLockAndIdleReportDurations() {
        var p = PresenceReports()
        let t0 = Date(timeIntervalSince1970: 1_000_000)
        p.willSleep(at: t0)
        XCTAssertEqual(p.didWake(at: t0.addingTimeInterval(7200)), "wake 7200")
        XCTAssertEqual(p.didWake(at: t0), "wake", "a wake without a sleep seen")
        XCTAssertEqual(p.locked(at: t0), "lock")
        XCTAssertEqual(p.unlocked(at: t0.addingTimeInterval(3605.4)), "unlock 3605")
        // idle polls: rising, then input resets it → one report with the longest idle
        XCTAssertNil(p.idle(2))
        XCTAssertNil(p.idle(30))
        XCTAssertNil(p.idle(1), "30 s of reading is not away")
        for s in stride(from: 3.0, through: 4000, by: 2) { XCTAssertNil(p.idle(s)) }
        XCTAssertEqual(p.idle(0.5), "active 3999")
        XCTAssertNil(p.idle(1.5))
        XCTAssertNil(p.idle(0.2), "once per return")
    }
}
