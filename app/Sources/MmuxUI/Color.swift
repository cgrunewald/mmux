// CSS-ish color strings from core ("#rrggbb", "#rrggbbaa", "rgba(r,g,b,a)") → NSColor.
// Pure parsing for drawing; no domain meaning.
import AppKit

public enum CSSColor {
    private static var cache: [String: NSColor] = [:]
    private static let lock = NSLock()

    /// Parses a CSS color. Unknown strings return magenta so mistakes are visible.
    public static func parse(_ s: String) -> NSColor {
        lock.lock(); defer { lock.unlock() }
        if let c = cache[s] { return c }
        let c = parseUncached(s) ?? NSColor(srgbRed: 1, green: 0, blue: 1, alpha: 1)
        cache[s] = c
        return c
    }

    public static func parseOptional(_ s: String?) -> NSColor? { s.map(parse) }

    static func parseUncached(_ raw: String) -> NSColor? {
        let s = raw.trimmingCharacters(in: .whitespaces).lowercased()
        if s.hasPrefix("#") {
            let h = Array(s.dropFirst())
            func pair(_ i: Int) -> CGFloat? {
                guard i + 1 < h.count, let v = UInt8(String(h[i...i + 1]), radix: 16) else { return nil }
                return CGFloat(v) / 255
            }
            func single(_ i: Int) -> CGFloat? {
                guard i < h.count, let v = UInt8(String(h[i]), radix: 16) else { return nil }
                return CGFloat(v * 17) / 255
            }
            switch h.count {
            case 3, 4:
                guard let r = single(0), let g = single(1), let b = single(2) else { return nil }
                return NSColor(srgbRed: r, green: g, blue: b, alpha: h.count == 4 ? (single(3) ?? 1) : 1)
            case 6, 8:
                guard let r = pair(0), let g = pair(2), let b = pair(4) else { return nil }
                return NSColor(srgbRed: r, green: g, blue: b, alpha: h.count == 8 ? (pair(6) ?? 1) : 1)
            default: return nil
            }
        }
        if s.hasPrefix("rgb") {
            guard let open = s.firstIndex(of: "("), let close = s.lastIndex(of: ")") else { return nil }
            let parts = s[s.index(after: open)..<close].split(separator: ",").map {
                $0.trimmingCharacters(in: .whitespaces)
            }
            guard parts.count >= 3, let r = Double(parts[0]), let g = Double(parts[1]), let b = Double(parts[2])
            else { return nil }
            var a = 1.0
            if parts.count >= 4 {
                let p = parts[3]
                a = p.hasSuffix("%") ? (Double(p.dropLast()) ?? 100) / 100 : (Double(p) ?? 1)
            }
            return NSColor(srgbRed: r / 255, green: g / 255, blue: b / 255, alpha: a)
        }
        return nil
    }
}

public extension NSColor {
    /// `#rrggbb` / `#rrggbbaa` hex (sRGB) — used in tests and PNG assertions.
    var hexString: String {
        let c = usingColorSpace(.sRGB) ?? self
        let r = Int((c.redComponent * 255).rounded()), g = Int((c.greenComponent * 255).rounded())
        let b = Int((c.blueComponent * 255).rounded()), a = Int((c.alphaComponent * 255).rounded())
        return a == 255 ? String(format: "#%02x%02x%02x", r, g, b) : String(format: "#%02x%02x%02x%02x", r, g, b, a)
    }
}


extension CSSColor {
    /// WCAG relative luminance of an sRGB colour.
    public static func luminance(_ c: NSColor) -> CGFloat {
        guard let s = c.usingColorSpace(.sRGB) else { return 0 }
        func lin(_ v: CGFloat) -> CGFloat { v <= 0.03928 ? v / 12.92 : pow((v + 0.055) / 1.055, 2.4) }
        return 0.2126 * lin(s.redComponent) + 0.7152 * lin(s.greenComponent) + 0.0722 * lin(s.blueComponent)
    }
    public static func contrast(_ a: NSColor, _ b: NSColor) -> CGFloat {
        let (x, y) = (luminance(a), luminance(b))
        return (max(x, y) + 0.05) / (min(x, y) + 0.05)
    }
    /// Dark ink (#1a1b22) or white, whichever contrasts more with `bg`.
    public static func bestInk(on bg: NSColor) -> NSColor {
        let dark = parse("#1a1b22"), light = NSColor.white
        return contrast(dark, bg) >= contrast(light, bg) ? dark : light
    }
}
