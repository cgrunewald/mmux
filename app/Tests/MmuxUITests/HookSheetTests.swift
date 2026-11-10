// The hook sheet (docs/hooks.md): core's ViewModel.hook drawn as a modal sheet with live output, Cancel while
// running, Skip + Retry (right-most, primary) after a failure; Esc / Return become `hooks press esc|return`.
import AppKit
import XCTest
@testable import MmuxUI

final class HookSheetTests: XCTestCase {
    static let running = #"{"id":"sheet.hook","hook":"security-key","title":"Touch your security key","message":"Tap the key when it blinks","state":"running","status":"Running ssh-add -K","output":["Confirm user presence for key ED25519-SK SHA256:Qm3x0VrB4bzBw0kq"],"buttons":[{"id":"sheet.hook.button:cancel","label":"Cancel","primary":false}]}"#
    static let failed = #"{"id":"sheet.hook","hook":"security-key","title":"Touch your security key","message":"Tap the key when it blinks","state":"failed","status":"Exited with status 1","output":["Confirm user presence for key ED25519-SK SHA256:Qm3x0VrB4bzBw0kq","sign_and_send_pubkey: signing failed for ED25519-SK: device not found"],"buttons":[{"id":"sheet.hook.button:skip","label":"Skip","primary":false},{"id":"sheet.hook.button:retry","label":"Retry","primary":true}],"queued":1}"#

    func bitmap(_ w: Int, _ h: Int, _ body: () -> Void) {
        let rep = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: w, pixelsHigh: h, bitsPerSample: 8, samplesPerPixel: 4,
                                   hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)!
        NSGraphicsContext.saveGraphicsState()
        NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: rep)
        body()
        NSGraphicsContext.restoreGraphicsState()
    }

    func render(_ json: String) throws -> HookOverlay {
        let m = try JSONDecoder().decode(HookSheetModel.self, from: Data(json.utf8))
        let o = HookOverlay(frame: NSRect(x: 0, y: 0, width: 1000, height: 700))
        o.model = m
        bitmap(1000, 700) { o.draw(o.bounds) }
        return o
    }

    func testRunningSheetHasOnlyCancel() throws {
        let o = try render(Self.running)
        let ids = o.elements.map(\.0)
        XCTAssertEqual(ids, ["sheet.hook", "sheet.hook.output", "sheet.hook.button:cancel"])
        let sheet = o.elements[0].1, out = o.elements[1].1, cancel = o.elements[2].1
        XCTAssertTrue(sheet.contains(out) && sheet.contains(cancel), "inside the sheet")
        XCTAssertGreaterThan(cancel.minY, out.maxY, "buttons under the output")
        XCTAssertGreaterThanOrEqual(cancel.height, 28)
        XCTAssertEqual(o.model?.output?.count, 1)
    }

    func testFailedSheetHasSkipThenRetryRightMost() throws {
        let o = try render(Self.failed)
        let ids = o.elements.map(\.0)
        XCTAssertEqual(ids, ["sheet.hook", "sheet.hook.output", "sheet.hook.button:retry", "sheet.hook.button:skip"])
        let retry = try XCTUnwrap(o.elements.first { $0.0 == "sheet.hook.button:retry" }?.1)
        let skip = try XCTUnwrap(o.elements.first { $0.0 == "sheet.hook.button:skip" }?.1)
        XCTAssertGreaterThan(retry.minX, skip.maxX, "Retry is right-most")
        XCTAssertEqual(retry.minY, skip.minY)
        // two output lines need a taller box than one
        let one = try render(Self.running).elements[1].1
        XCTAssertGreaterThan(o.elements[1].1.height, one.height)
    }

    @MainActor func testModalClicksAndKeys() throws {
        let o = try render(Self.failed)
        XCTAssertTrue(o.allows("sheet.hook.button:retry"))
        XCTAssertFalse(o.allows("pane:a/b"), "clicks outside the sheet are swallowed")
        XCTAssertFalse(o.allows(nil))
        XCTAssertEqual(HookSheet.command(keyCode: 53, cmd: false), "hooks press esc")
        XCTAssertEqual(HookSheet.command(keyCode: 36, cmd: false), "hooks press return")
        XCTAssertNil(HookSheet.command(keyCode: 0, cmd: false), "plain keys do nothing")
        XCTAssertNil(HookSheet.command(keyCode: 53, cmd: true))
        let sink = RecordingSink()
        let esc = try XCTUnwrap(NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: [], timestamp: 0, windowNumber: 0,
                                                 context: nil, characters: "\u{1b}", charactersIgnoringModifiers: "\u{1b}", isARepeat: false, keyCode: 53))
        XCTAssertTrue(HookSheet.key(esc, overlay: o, sink: sink))
        XCTAssertEqual(sink.intents, [Intents.command("hooks press esc")])
        let a = try XCTUnwrap(NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: [], timestamp: 0, windowNumber: 0,
                                               context: nil, characters: "a", charactersIgnoringModifiers: "a", isARepeat: false, keyCode: 0))
        XCTAssertTrue(HookSheet.key(a, overlay: o, sink: sink), "swallowed")
        XCTAssertEqual(sink.intents.count, 1)
        let cmdK = try XCTUnwrap(NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: [.command], timestamp: 0, windowNumber: 0,
                                                  context: nil, characters: "k", charactersIgnoringModifiers: "k", isARepeat: false, keyCode: 40))
        XCTAssertFalse(HookSheet.key(cmdK, overlay: o, sink: sink), "⌘-keys pass")
    }

    func testViewModelDecodesTheHookSection() throws {
        let vm = try XCTUnwrap(try? JSONDecoder().decode(HookSheetModel.self, from: Data(Self.failed.utf8)))
        XCTAssertEqual(vm.queued, 1)
        XCTAssertEqual(vm.buttons?.last?.primary, true)
    }
}

/// ui-test `hook-failed`: the sheet opens empty, then output / status / Skip + Retry arrive with no
/// draw in between (ctl `find` right after): the reported frames are the new layout's, buttons included.
final class HookSheetFramesTests: XCTestCase {
    func testFramesFollowTheSheetAfterAnUpdateWithoutARender() throws {
        let root = RootView(windowId: 1, frame: CGRect(x: 0, y: 0, width: 1480, height: 860))
        root.offscreen = true
        var (vm, _) = PreviewScene.make(state: "default", theme: "graphite", metrics: root.renderer.metrics)
        vm.hook = try JSONDecoder().decode(HookSheetModel.self, from: Data(#"{"id":"sheet.hook","hook":"k","title":"Touch your security key","message":"Tap the key","state":"running","status":"","output":[],"buttons":[]}"#.utf8))
        root.apply(vm)
        _ = Snapshot.render(root, scale: 1)
        let first = try XCTUnwrap(root.collectFrames().first { $0.0 == "sheet.hook" }?.1)
        vm.hook = try JSONDecoder().decode(HookSheetModel.self, from: Data(HookSheetTests.failed.utf8))
        root.apply(vm)                       // no render
        let f = Dictionary(root.collectFrames(), uniquingKeysWith: { _, b in b })
        let sheet = try XCTUnwrap(f["sheet.hook"])
        XCTAssertGreaterThan(sheet.h, first.h, "the sheet grew with output, status and buttons")
        for b in ["sheet.hook.button:skip", "sheet.hook.button:retry"] {
            let r = try XCTUnwrap(f[b], "\(b) has a frame")
            XCTAssertTrue(sheet.cg.contains(CGPoint(x: r.x + r.w / 2, y: r.y + r.h / 2)), b)
        }
        let rows = root.element(at: CGPoint(x: f["sheet.hook.button:retry"]!.x + 4, y: f["sheet.hook.button:retry"]!.y + 4))
        XCTAssertEqual(rows, "sheet.hook.button:retry")
    }
}
