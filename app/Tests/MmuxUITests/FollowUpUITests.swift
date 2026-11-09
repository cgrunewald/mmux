// fu-ui: deferred UX gaps from the Diptych review (f43 follow-ups): the Remove undo toast's button, app health in the
// status bar beyond colour, app badges that can't pass for the agent chip, and the blocked note's spacing.
import AppKit
import XCTest
@testable import MmuxUI

final class FollowUpUITests: XCTestCase {
    func bitmap(_ w: Int, _ h: Int, _ body: () -> Void) {
        let rep = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: w, pixelsHigh: h, bitsPerSample: 8, samplesPerPixel: 4,
                                   hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)!
        NSGraphicsContext.saveGraphicsState()
        NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: rep)
        body()
        NSGraphicsContext.restoreGraphicsState()
    }

    /// core's toast JSON carries the Undo button; the overlay draws it as its own (smaller) element.
    func testUndoToastHasAButtonElement() throws {
        let json = #"{"id":7,"text":"Removing beads-fleet from all machines in 6 s","level":"warn","key":"apps.rm:beads-fleet","action":{"label":"Undo","id":"toast.undo:apps.rm:beads-fleet"}}"#
        let toast = try JSONDecoder().decode(ToastModel.self, from: Data(json.utf8))
        XCTAssertEqual(toast.action, ToastActionModel(label: "Undo", id: "toast.undo:apps.rm:beads-fleet"))
        let plain = try JSONDecoder().decode(ToastModel.self, from: Data(#"{"id":1,"text":"hi","level":"info"}"#.utf8))
        XCTAssertNil(plain.action)
        let o = ToastOverlay(frame: NSRect(x: 0, y: 0, width: 900, height: 600))
        o.statusRect = CGRect(x: 0, y: 576, width: 900, height: 24)
        o.model = [toast]
        bitmap(900, 600) { o.draw(o.bounds) }
        let t = try XCTUnwrap(o.elements.first { $0.0 == "toast:7" }?.1)
        let b = try XCTUnwrap(o.elements.first { $0.0 == "toast.undo:apps.rm:beads-fleet" }?.1, "no Undo element")
        XCTAssertTrue(t.contains(CGPoint(x: b.midX, y: b.midY)), "the button sits on its toast")
        XCTAssertLessThan(b.width * b.height, t.width * t.height, "smaller: it wins the hit test")
        XCTAssertGreaterThanOrEqual(b.height, 24, "a comfortable target")
    }

    /// A failing / degraded app says so in words, not only with the dot's colour.
    func testStatusItemNamesBadHealth() {
        XCTAssertEqual(AppContrib.healthWord("failed"), "failed")
        XCTAssertEqual(AppContrib.healthWord("degraded"), "degraded")
        XCTAssertEqual(AppContrib.healthWord("consent"), "needs consent")
        XCTAssertNil(AppContrib.healthWord("running"))
        var it = AppStatusItemModel(id: "status.app:gh-prs", app: "gh-prs", label: "3 open", command: nil, tooltip: nil, state: "running")
        let ok = AppContrib.itemWidth(it, name: true)
        it.state = "failed"
        XCTAssertGreaterThan(AppContrib.itemWidth(it, name: true), ok + Draw.width("failed", AppContrib.wordFont), "the word is drawn")
        it.state = nil
        XCTAssertEqual(AppContrib.itemWidth(it, name: true), ok)
    }

    /// An app badge is an outlined sans tag; the agent chip is a filled mono pill. Same text, different shape.
    func testAppBadgeIsNotShapedLikeTheAgentChip() {
        let t = UITheme(BuiltinThemes.model("graphite"))
        var right: CGFloat = 400
        var els: [(String, CGRect)] = []
        bitmap(420, 30) {
            els = AppContrib.drawPaneBadges([AppBadgeModel(id: "pane.appbadge:x/atlas/1", app: "x", label: "x: needs you", tone: "warn")],
                                            right: &right, minX: 0, midY: 15, theme: t)
        }
        XCTAssertEqual(els.count, 1)
        XCTAssertNotEqual(AppContrib.badgeFont.fontName, UITheme.mono(11).fontName, "the chip's font is reserved")
        XCTAssertFalse(AppContrib.badgeFont.isFixedPitch)
    }

    /// Diptych P3: a blocked row's note (`permission: Bash`) and the session chips under it don't touch.
    func testBlockedNoteClearsTheChipsBelow() {
        let base: CGFloat = 46 + 18                       // AgentsView row: two lines + the note line
        let noteBottom = AgentsView.noteMid + UITheme.mono(11).boundingRectForFont.height / 2
        let chipsTop = base + AgentsView.sessionGap(note: true)
        XCTAssertGreaterThanOrEqual(chipsTop - noteBottom, 4, "note bottom \(noteBottom), chips top \(chipsTop)")
        XCTAssertEqual(AgentsView.sessionGap(note: false), -6, "rows without a note keep their layout")
    }
}
