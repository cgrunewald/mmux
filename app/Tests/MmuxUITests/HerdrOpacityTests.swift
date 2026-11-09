// herdr `terminal_opacity` (layout root key, herdr-app "terminal background opacity") fades only the hosted pane's
// background: text, cursor and selection stay fully opaque, the herdr canvas shows through the background.
// Fixtures: herdr-lumiere / win98 ship 0, eva .55, middle-earth .5.
import AppKit
import XCTest
@testable import MmuxUI

final class HerdrOpacityTests: XCTestCase {
    /// Hosts pane "h/p" in a herdr canvas at `op` and renders it with a solid block of text at the grid origin.
    func hosted(_ op: CGFloat) -> (PaneView, NSBitmapImageRep) {
        let root = RootView(windowId: 1, frame: CGRect(x: 0, y: 0, width: 800, height: 600))
        let c = HerdrCanvasView()
        c.root = root
        c.frame = root.bounds
        root.addSubview(c)
        var f = HerdrFrame()
        f.items = [.pane(rect: CGRect(x: 100, y: 80, width: 300, height: 200), pane: "h/p",
                         padding: CGSize(width: 10, height: 10), opacity: op)]
        c.rebuild(f)
        let v = c.paneViews["h/p"]!
        v.apply(frame(full: true, rows: [FrameRow(y: 0, runs: [FrameRun(x: 0, w: 3, t: "███", s: 0)])]))
        return (v, Snapshot.render(v, scale: 1)!)
    }

    func testTerminalOpacityFadesOnlyTheBackground() {
        for op: CGFloat in [0, 0.55] {
            let (v, rep) = hosted(op)
            XCTAssertEqual(v.alphaValue, 1, "terminal_opacity \(op): the pane view itself is not faded")
            let bg = rep.colorAt(x: 290, y: 190)!
            XCTAssertEqual(bg.alphaComponent, op, accuracy: 0.02, "terminal_opacity \(op): background alpha")
            let glyph = rep.colorAt(x: 14, y: 16)!.usingColorSpace(.sRGB)!
            XCTAssertEqual(glyph.alphaComponent, 1, accuracy: 0.01, "terminal_opacity \(op): text stays opaque")
            XCTAssertGreaterThan(glyph.redComponent, 0.95, "terminal_opacity \(op): text keeps its colour")
        }
    }

    func testOpaqueLayoutKeepsOpaqueBackground() {
        let (v, rep) = hosted(1)
        XCTAssertEqual(v.alphaValue, 1)
        XCTAssertEqual(rep.colorAt(x: 290, y: 190)!.alphaComponent, 1, accuracy: 0.01)
    }
}
