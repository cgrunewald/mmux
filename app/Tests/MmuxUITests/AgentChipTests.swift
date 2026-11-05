// Pane header agent chip in a narrow pane (tester round): the needs-you chip shortens instead of vanishing.
import AppKit
import XCTest
@testable import MmuxUI

final class AgentChipTests: XCTestCase {
    func testChipLabelsLongestFirst() {
        XCTAssertEqual(AgentBadges.chipLabels("claude · needs you · 1m", top: "blocked"),
                       ["claude · needs you · 1m", "claude · needs you", "needs you", "◆"])
        XCTAssertEqual(AgentBadges.chipLabels("codex · working", top: nil), ["codex · working", "working", "●"])
        XCTAssertEqual(AgentBadges.chipLabels("claude", top: nil), ["claude"])
    }

    /// Draws the chip into a bitmap of `width` points; returns the chip's rect (nil = not drawn).
    func chip(_ b: AgentBadgeModel, width: CGFloat, minX: CGFloat) -> CGRect? {
        let rep = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: Int(width), pixelsHigh: 30, bitsPerSample: 8, samplesPerPixel: 4,
                                   hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)!
        NSGraphicsContext.saveGraphicsState()
        NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: rep)
        defer { NSGraphicsContext.restoreGraphicsState() }
        return AgentBadges.drawPaneChip(b, right: width - 14, minX: minX, midY: 15, theme: UITheme(BuiltinThemes.model("graphite")))
    }

    func testNarrowPaneKeepsAShortChip() {
        var b = AgentBadgeModel()
        b.text = "claude · needs you · 1m"; b.top = "blocked"; b.blocked = 1
        let wide = chip(b, width: 500, minX: 100)
        let narrow = chip(b, width: 225, minX: 115)   // a 3-column layout in a 960 pt window (atlas header)
        XCTAssertNotNil(wide)
        XCTAssertNotNil(narrow, "the needs-you chip vanished in a narrow pane")
        XCTAssertLessThan(narrow!.width, wide!.width)
        XCTAssertGreaterThanOrEqual(narrow!.minX, 115)
        XCTAssertNil(chip(b, width: 140, minX: 130), "nothing fits: no chip")
    }
}

final class AgentChipContrastTests: XCTestCase {
    /// WCAG relative luminance of an sRGB pixel.
    func lum(_ p: [Int]) -> Double {
        func f(_ v: Int) -> Double { let x = Double(v) / 255; return x <= 0.03928 ? x / 12.92 : pow((x + 0.055) / 1.055, 2.4) }
        return 0.2126 * f(p[0]) + 0.7152 * f(p[1]) + 0.0722 * f(p[2])
    }

    /// The best text/background contrast inside a screen-guess (`~`) chip drawn on the theme's terminal background.
    func guessChipContrast(_ theme: String) -> Double {
        let t = UITheme(BuiltinThemes.model(theme))
        let w = 300, h = 30
        let rep = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: w, pixelsHigh: h, bitsPerSample: 8, samplesPerPixel: 4,
                                   hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)!
        NSGraphicsContext.saveGraphicsState()
        NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: rep)
        t["term"].setFill(); NSRect(x: 0, y: 0, width: w, height: h).fill()
        var b = AgentBadgeModel()
        b.text = "gemini · working · 11s"; b.top = "working"; b.working = 1; b.source = "screen"
        let r = AgentBadges.drawPaneChip(b, right: CGFloat(w) - 4, minX: 0, midY: 15, theme: t)
        NSGraphicsContext.restoreGraphicsState()
        guard let r else { return 0 }
        var px: [[Int]] = []
        for x in Int(r.minX) + 2..<Int(r.maxX) - 2 { for y in 9..<21 {
            let c = rep.colorAt(x: x, y: y)!.usingColorSpace(.sRGB)!
            px.append([Int(c.redComponent * 255), Int(c.greenComponent * 255), Int(c.blueComponent * 255)])
        } }
        let bg = Dictionary(grouping: px, by: { $0 }).max { $0.value.count < $1.value.count }!.key
        let lb = lum(bg)
        return px.map { p in let l = lum(p); return (max(l, lb) + 0.05) / (min(l, lb) + 0.05) }.max() ?? 0
    }

    func testGuessChipsReadableInEveryTheme() {
        for th in ["graphite", "paper", "dracula", "nightfall"] {
            XCTAssertGreaterThanOrEqual(guessChipContrast(th), 3.0, "\(th): ~ chip text contrast")
        }
    }
}
