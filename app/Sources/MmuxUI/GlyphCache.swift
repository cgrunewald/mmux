// Glyph cache for the cell grid (D16): grapheme cluster + face → (font, glyph), with font fallback.
// Clusters that don't map to one glyph (emoji ZWJ, combining marks) are cached as a CTLine.
import AppKit
import CoreText

public struct CellMetrics: Equatable {
    public var cellW: CGFloat
    public var cellH: CGFloat
    public var ascent: CGFloat
    public var descent: CGFloat
    public var baseline: CGFloat   // from the cell top
    public var underlinePos: CGFloat  // from the cell top
    public var underlineThickness: CGFloat
    public var xHeight: CGFloat

    /// Metrics for a monospaced font. Cell sizes are snapped to the device pixel grid.
    public static func make(font: NSFont, lineHeight: CGFloat = 1.5, scale: CGFloat = 2) -> CellMetrics {
        let ct = font as CTFont
        var g = CTFontGetGlyphWithName(ct, "M" as CFString)
        if g == 0 { var ch: UniChar = 0x4D; CTFontGetGlyphsForCharacters(ct, &ch, &g, 1) }
        var adv = CGSize.zero
        CTFontGetAdvancesForGlyphs(ct, .horizontal, &g, &adv, 1)
        let snap = { (v: CGFloat) in (v * scale).rounded() / scale }
        let w = snap(adv.width)
        let asc = CTFontGetAscent(ct), desc = CTFontGetDescent(ct)
        let h = snap(max(font.pointSize * lineHeight, asc + desc))
        let base = snap((h - (asc + desc)) / 2 + asc)
        let ulPos = base - CTFontGetUnderlinePosition(ct)
        return CellMetrics(cellW: w, cellH: h, ascent: asc, descent: desc, baseline: base,
                           underlinePos: ulPos, underlineThickness: max(1 / scale, CTFontGetUnderlineThickness(ct)),
                           xHeight: CTFontGetXHeight(ct))
    }
}

public final class GlyphCache {
    public enum Entry {
        case glyph(CTFont, CGGlyph)
        case line(CTLine)
        case box   // drawn in code (BoxDrawing)
        case blank
    }
    struct Key: Hashable { let cluster: String; let face: UInt8 }

    public let base: NSFont
    private var faces: [UInt8: CTFont] = [:]
    private var entries: [Key: Entry] = [:]
    public private(set) var hits = 0
    public private(set) var misses = 0

    public init(font: NSFont) { base = font }

    /// face bits: 1 bold, 2 italic
    func font(face: UInt8) -> CTFont {
        if let f = faces[face] { return f }
        var traits: CTFontSymbolicTraits = []
        if face & 1 != 0 { traits.insert(.traitBold) }
        if face & 2 != 0 { traits.insert(.traitItalic) }
        let b = base as CTFont
        var f = b
        if !traits.isEmpty {
            if let t = CTFontCreateCopyWithSymbolicTraits(b, 0, nil, traits, traits) { f = t }
            else if face & 1 != 0 { f = UITheme.mono(base.pointSize, .semibold) as CTFont }
        }
        faces[face] = f
        return f
    }

    public func entry(_ cluster: String, bold: Bool, italic: Bool) -> Entry {
        let face: UInt8 = (bold ? 1 : 0) | (italic ? 2 : 0)
        let k = Key(cluster: cluster, face: face)
        if let e = entries[k] { hits += 1; return e }
        misses += 1
        let e = build(cluster, face: face)
        entries[k] = e
        return e
    }

    private func build(_ s: String, face: UInt8) -> Entry {
        if s.isEmpty || s == " " { return .blank }
        if let u = s.unicodeScalars.first, s.unicodeScalars.count == 1, BoxDrawing.handles(u) { return .box }
        let utf16 = Array(s.utf16)
        let f = font(face: face)
        if let g = single(f, utf16) { return .glyph(f, g) }
        let fb = CTFontCreateForString(f, s as CFString, CFRange(location: 0, length: utf16.count))
        if let g = single(fb, utf16) { return .glyph(fb, g) }
        let attr = NSAttributedString(string: s, attributes: [
            NSAttributedString.Key(kCTFontAttributeName as String): f,
            NSAttributedString.Key(kCTForegroundColorFromContextAttributeName as String): true,
        ])
        return .line(CTLineCreateWithAttributedString(attr))
    }

    private func single(_ f: CTFont, _ utf16: [UniChar]) -> CGGlyph? {
        var chars = utf16
        var glyphs = [CGGlyph](repeating: 0, count: chars.count)
        guard CTFontGetGlyphsForCharacters(f, &chars, &glyphs, chars.count) else { return nil }
        // one code unit → one glyph; surrogate pair → glyph + 0
        if chars.count == 1 { return glyphs[0] }
        if chars.count == 2, glyphs[1] == 0, glyphs[0] != 0 { return glyphs[0] }
        return nil
    }
}
