// The "Pair a phone…" sheet (docs/mobile.md): core's ViewModel.pair drawn as a modal sheet: the QR (CoreImage,
// crisp square), the machines as checkable rows, the phone's name, the countdown, failures, Regenerate / Close.
import AppKit
import XCTest
@testable import MmuxUI

final class PairSheetTests: XCTestCase {
    static let ready = #"{"id":"sheet.pair","title":"Pair a phone","label":"iPhone","hosts":[{"id":"sheet.pair.host:mbp","name":"mbp","checked":true,"online":true},{"id":"sheet.pair.host:prod-box","name":"prod-box","checked":true,"online":false}],"busy":false,"uri":"mmux://pair?p=eyJ2IjoxfQ","expires_ms":1800000600000,"failed":[{"id":"sheet.pair.failed:prod-box","host":"prod-box","reason":"not connected"}]}"#
    static let empty = #"{"id":"sheet.pair","title":"Pair a phone","label":"iPhone","hosts":[{"id":"sheet.pair.host:mbp","name":"mbp","checked":false,"online":true}],"busy":false,"error":"Pick at least one machine"}"#

    func render(_ json: String) throws -> PairOverlay {
        let m = try JSONDecoder().decode(PairSheetModel.self, from: Data(json.utf8))
        let o = PairOverlay(frame: NSRect(x: 0, y: 0, width: 1000, height: 760))
        o.model = m
        let rep = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: 1000, pixelsHigh: 760, bitsPerSample: 8, samplesPerPixel: 4,
                                   hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)!
        NSGraphicsContext.saveGraphicsState()
        NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: rep)
        o.draw(o.bounds)
        NSGraphicsContext.restoreGraphicsState()
        return o
    }

    func rect(_ o: PairOverlay, _ id: String) throws -> CGRect { try XCTUnwrap(o.elements.first { $0.0 == id }?.1, id) }

    func testReadySheetLaysOutEveryControlInside() throws {
        let o = try render(Self.ready)
        XCTAssertEqual(o.elements.first?.0, "sheet.pair")
        let sheet = try rect(o, "sheet.pair"), qr = try rect(o, "sheet.pair.qr")
        XCTAssertEqual(qr.width, qr.height, "a square QR")
        for id in ["sheet.pair.qr", "sheet.pair.expiry", "sheet.pair.host:mbp", "sheet.pair.host:prod-box", "sheet.pair.label", "sheet.pair.failed:prod-box", "sheet.pair.regenerate", "sheet.pair.close"] {
            XCTAssertTrue(sheet.contains(try rect(o, id)), "\(id) inside the sheet")
        }
        XCTAssertGreaterThan(try rect(o, "sheet.pair.host:mbp").minX, qr.maxX, "machines right of the QR")
        XCTAssertGreaterThan(try rect(o, "sheet.pair.close").minX, try rect(o, "sheet.pair.regenerate").maxX, "Close right-most")
        XCTAssertGreaterThan(try rect(o, "sheet.pair.failed:prod-box").minY, qr.maxY, "failures under the QR")
    }

    func testNoCodeShowsTheErrorAndNoCountdown() throws {
        let o = try render(Self.empty)
        XCTAssertNotNil(o.elements.first { $0.0 == "sheet.pair.error" })
        XCTAssertNil(o.elements.first { $0.0 == "sheet.pair.expiry" })
    }

    @MainActor func testQRIsCachedPerURIAndSquare() throws {
        let a = try XCTUnwrap(PairSheet.qr("mmux://pair?p=abc"))
        XCTAssertEqual(a.width, a.height)
        XCTAssertTrue(PairSheet.qr("mmux://pair?p=abc") === a, "cached")
        XCTAssertFalse(PairSheet.qr("mmux://pair?p=abd") === a)
    }

    func testCountdown() {
        XCTAssertEqual(PairSheet.countdown(expires: 600_000, now: 0), "Expires in 10:00")
        XCTAssertEqual(PairSheet.countdown(expires: 600_000, now: 18_000), "Expires in 9:42")
        XCTAssertEqual(PairSheet.countdown(expires: 600_000, now: 599_500), "Expires in 0:01")
        XCTAssertNil(PairSheet.countdown(expires: 600_000, now: 600_000))
    }

    @MainActor func testModalClicksAndKeys() throws {
        let o = try render(Self.ready)
        XCTAssertTrue(o.allows("sheet.pair.host:mbp"))
        XCTAssertTrue(o.allows("sheet.pair.close"))
        XCTAssertFalse(o.allows("sheet.pair.qr"))
        XCTAssertFalse(o.allows("pane:a/b"), "clicks outside the sheet are swallowed")
        XCTAssertFalse(o.allows(nil))
        let sink = RecordingSink()
        let esc = try XCTUnwrap(NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: [], timestamp: 0, windowNumber: 0,
                                                 context: nil, characters: "\u{1b}", charactersIgnoringModifiers: "\u{1b}", isARepeat: false, keyCode: 53))
        XCTAssertFalse(PairSheet.key(esc, overlay: o, paletteOpen: true, sink: sink), "the name prompt gets the keys")
        XCTAssertTrue(PairSheet.key(esc, overlay: o, paletteOpen: false, sink: sink))
        XCTAssertEqual(sink.intents, [Intents.command("pair-phone close")])
    }
}
