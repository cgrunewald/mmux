// Draws herdr DisplayItems with CoreGraphics (rects, gradients, rounded clips, shadows, borders), CoreText
// (text; the same font resolution and line breaking as HerdrText.measure, the engine's measure callback) and
// ImageIO (PNG/JPEG/GIF/WebP, animated frames picked by the canvas clock). Coordinates: window points, y down.
import AppKit
import CoreText
import ImageIO

// MARK: text

public enum HerdrText {
    private struct Key: Hashable { var family: String; var size: CGFloat; var weight: Int; var italic: Bool }
    private static let lock = NSLock()
    nonisolated(unsafe) private static var fonts: [Key: CTFont] = [:]

    static func nsWeight(_ w: Int) -> NSFont.Weight {
        switch w {
        case ..<150: return .ultraLight
        case ..<250: return .thin
        case ..<350: return .light
        case ..<450: return .regular
        case ..<550: return .medium
        case ..<650: return .semibold
        case ..<750: return .bold
        case ..<850: return .heavy
        default: return .black
        }
    }

    static func isMono(_ family: String) -> Bool {
        let f = family.lowercased()
        return f.contains("mono") || f.contains("code") || f.contains("courier") || f == "menlo" || f.contains("consol")
            || f.contains("terminal") || f.contains("nerd")
    }

    /// CONTRACTS decision 9: a family that is not installed falls back (mono → SF Mono / Menlo, else the system font).
    public static func font(_ spec: HerdrFont) -> CTFont {
        let k = Key(family: spec.family, size: spec.size, weight: spec.weight, italic: spec.italic)
        lock.lock(); defer { lock.unlock() }
        if let f = fonts[k] { return f }
        let w = nsWeight(spec.weight)
        let fam = spec.family.split(separator: ",").map { $0.trimmingCharacters(in: CharacterSet(charactersIn: " \"'")) }
        var font: NSFont?
        for name in fam where !name.isEmpty {
            let l = name.lowercased()
            if ["system-ui", "sans-serif", "system", "-apple-system", "blinkmacsystemfont", "ui-sans-serif", ".sf ns"].contains(l) {
                font = NSFont.systemFont(ofSize: spec.size, weight: w); break
            }
            if ["monospace", "ui-monospace"].contains(l) { font = NSFont.monospacedSystemFont(ofSize: spec.size, weight: w); break }
            let d = NSFontDescriptor(fontAttributes: [.family: name, .traits: [NSFontDescriptor.TraitKey.weight: w]])
            if let f = NSFont(descriptor: d, size: spec.size), f.familyName?.lowercased() == l { font = f; break }
        }
        if font == nil {
            font = isMono(spec.family) ? NSFont.monospacedSystemFont(ofSize: spec.size, weight: w) : NSFont.systemFont(ofSize: spec.size, weight: w)
        }
        var out = font! as CTFont
        if spec.italic, let it = CTFontCreateCopyWithSymbolicTraits(out, spec.size, nil, .traitItalic, .traitItalic) { out = it }
        fonts[k] = out
        return out
    }

    /// One line's natural height (ascent + descent + leading, rounded up).
    public static func lineHeight(_ f: CTFont) -> CGFloat { ceil(CTFontGetAscent(f) + CTFontGetDescent(f) + CTFontGetLeading(f)) }

    static func attributed(_ s: String, _ f: CTFont, _ color: CGColor?) -> NSAttributedString {
        var a: [NSAttributedString.Key: Any] = [NSAttributedString.Key(kCTFontAttributeName as String): f]
        if let color { a[NSAttributedString.Key(kCTForegroundColorAttributeName as String)] = color }
        return NSAttributedString(string: s, attributes: a)
    }

    /// Lines of `text`: split on `\n`, each wrapped at `maxW` (nil = no wrap), at least one char per line.
    public static func lines(_ text: String, font f: CTFont, color: CGColor? = nil, maxW: CGFloat?) -> [CTLine] {
        var out: [CTLine] = []
        for para in text.components(separatedBy: "\n") {
            let a = attributed(para, f, color)
            guard let w = maxW, !para.isEmpty else { out.append(CTLineCreateWithAttributedString(a)); continue }
            let ts = CTTypesetterCreateWithAttributedString(a)
            var start = 0
            let n = a.length
            while start < n {
                var len = CTTypesetterSuggestLineBreak(ts, start, Double(max(1, w)))
                if len <= 0 { len = 1 }
                out.append(CTTypesetterCreateLine(ts, CFRange(location: start, length: len)))
                start += len
            }
        }
        return out
    }

    public static func width(_ l: CTLine) -> CGFloat { CGFloat(CTLineGetTypographicBounds(l, nil, nil, nil) - CTLineGetTrailingWhitespaceWidth(l)) }

    /// The engine's text measure (called on the herdr thread): (max line width, lines × natural line height).
    public static func measure(text: String, family: String, size: Float, weight: UInt16, italic: Bool, maxW: Float?) -> (Float, Float) {
        let f = font(HerdrFont(family: family, size: CGFloat(size), weight: Int(weight), italic: italic))
        let ls = lines(text, font: f, maxW: maxW.map { CGFloat($0) })
        let w = ls.map(width).max() ?? 0
        return (Float(ceil(w * 2) / 2), Float(CGFloat(max(1, ls.count)) * lineHeight(f)))
    }
}

// MARK: images

/// Decoded images (ImageIO) keyed by path + mtime; animated GIF/WebP/APNG keep every frame and its delay.
public final class HerdrImages {
    public struct Entry {
        public var frames: [CGImage]
        /// Seconds per frame.
        public var delays: [Double]
        public var total: Double { delays.reduce(0, +) }
        public var animated: Bool { frames.count > 1 }
        public func frame(at t: Double) -> CGImage {
            guard animated, total > 0 else { return frames[0] }
            var r = t.truncatingRemainder(dividingBy: total)
            for (i, d) in delays.enumerated() { if r < d { return frames[i] }; r -= d }
            return frames[frames.count - 1]
        }
    }
    private var cache: [String: (Date?, Entry?)] = [:]
    public init() {}

    public func get(_ path: String) -> Entry? {
        let mt = (try? FileManager.default.attributesOfItem(atPath: path))?[.modificationDate] as? Date
        if let c = cache[path], c.0 == mt { return c.1 }
        let e = HerdrImages.load(path)
        cache[path] = (mt, e)
        return e
    }

    static func load(_ path: String) -> Entry? {
        guard let src = CGImageSourceCreateWithURL(URL(fileURLWithPath: path) as CFURL, nil) else { return nil }
        let n = CGImageSourceGetCount(src)
        var frames: [CGImage] = [], delays: [Double] = []
        for i in 0..<n {
            guard let img = CGImageSourceCreateImageAtIndex(src, i, nil) else { continue }
            frames.append(img)
            delays.append(delay(src, i))
        }
        return frames.isEmpty ? nil : Entry(frames: frames, delays: delays)
    }

    /// Frame delay (unclamped, else clamped; browsers treat < 20 ms as 100 ms).
    static func delay(_ src: CGImageSource, _ i: Int) -> Double {
        guard let p = CGImageSourceCopyPropertiesAtIndex(src, i, nil) as? [CFString: Any] else { return 0.1 }
        let dicts: [(CFString, CFString, CFString)] = [
            (kCGImagePropertyGIFDictionary, kCGImagePropertyGIFUnclampedDelayTime, kCGImagePropertyGIFDelayTime),
            (kCGImagePropertyPNGDictionary, kCGImagePropertyAPNGUnclampedDelayTime, kCGImagePropertyAPNGDelayTime),
            (kCGImagePropertyWebPDictionary, kCGImagePropertyWebPUnclampedDelayTime, kCGImagePropertyWebPDelayTime),
        ]
        for (dk, uk, ck) in dicts {
            guard let d = p[dk] as? [CFString: Any] else { continue }
            let v = (d[uk] as? NSNumber)?.doubleValue ?? (d[ck] as? NSNumber)?.doubleValue ?? 0.1
            return v < 0.02 ? 0.1 : v
        }
        return 0.1
    }
}

// MARK: painter

public struct HerdrPainter {
    public let ctx: CGContext
    public var svgs: [Int: HerdrSvg]
    public var images: HerdrImages
    /// Seconds on the animation clock (image frames).
    public var time: Double
    /// Called once per svg id the table doesn't have.
    public var missingSvg: (Int) -> Void = { _ in }
    /// Set when an animated image was drawn (the canvas keeps its animation timer running).
    public private(set) var animatedDelay: Double?

    public init(ctx: CGContext, svgs: [Int: HerdrSvg], images: HerdrImages, time: Double) {
        self.ctx = ctx; self.svgs = svgs; self.images = images; self.time = time
    }

    // geometry

    public static func roundedPath(_ r: CGRect, _ c: HerdrCorners) -> CGPath {
        if c.isZero { return CGPath(rect: r, transform: nil) }
        let m = min(r.width, r.height) / 2
        let tl = min(c.tl, m), tr = min(c.tr, m), br = min(c.br, m), bl = min(c.bl, m)
        let p = CGMutablePath()
        p.move(to: CGPoint(x: r.minX + tl, y: r.minY))
        p.addLine(to: CGPoint(x: r.maxX - tr, y: r.minY))
        if tr > 0 { p.addArc(tangent1End: CGPoint(x: r.maxX, y: r.minY), tangent2End: CGPoint(x: r.maxX, y: r.minY + tr), radius: tr) }
        p.addLine(to: CGPoint(x: r.maxX, y: r.maxY - br))
        if br > 0 { p.addArc(tangent1End: CGPoint(x: r.maxX, y: r.maxY), tangent2End: CGPoint(x: r.maxX - br, y: r.maxY), radius: br) }
        p.addLine(to: CGPoint(x: r.minX + bl, y: r.maxY))
        if bl > 0 { p.addArc(tangent1End: CGPoint(x: r.minX, y: r.maxY), tangent2End: CGPoint(x: r.minX, y: r.maxY - bl), radius: bl) }
        p.addLine(to: CGPoint(x: r.minX, y: r.minY + tl))
        if tl > 0 { p.addArc(tangent1End: CGPoint(x: r.minX, y: r.minY), tangent2End: CGPoint(x: r.minX + tl, y: r.minY), radius: tl) }
        p.closeSubpath()
        return p
    }

    static func grow(_ c: HerdrCorners, _ d: CGFloat) -> HerdrCorners {
        HerdrCorners(tl: max(0, c.tl + d), tr: max(0, c.tr + d), br: max(0, c.br + d), bl: max(0, c.bl + d))
    }

    static func alpha(_ c: CGColor, _ a: CGFloat) -> CGColor { c.copy(alpha: c.alpha * a) ?? c }

    // items

    /// Draws `items` in order. Clip pushes not popped inside `items` are restored at the end; `clips` are clip
    /// pushes still open when this run starts (a run after a hosted slot).
    public mutating func draw(_ items: ArraySlice<HerdrItem>, openClips clips: [(CGRect, HerdrCorners)] = []) {
        ctx.saveGState()
        for (r, c) in clips { ctx.addPath(HerdrPainter.roundedPath(r, c)); ctx.clip() }
        var depth = 0
        for it in items {
            switch it {
            case .pushClip(let r, let c):
                ctx.saveGState(); depth += 1
                ctx.addPath(HerdrPainter.roundedPath(r, c)); ctx.clip()
            case .popClip:
                if depth > 0 { ctx.restoreGState(); depth -= 1 }
            default: drawOne(it)
            }
        }
        while depth > 0 { ctx.restoreGState(); depth -= 1 }
        ctx.restoreGState()
    }

    mutating func drawOne(_ it: HerdrItem) {
        switch it {
        case .rect(let r, let fill, let radius, let border, let shadow, let op): rect(r, fill, radius, border, shadow, op)
        case .text(let r, let s, let f, let c, let a, let tr, let lh, let op): text(r, s, f, c, a, tr, lh, op)
        case .image(let r, let p, let fit, let radius, let op, let gray): image(r, p, fit, radius, op, gray)
        case .svg(let r, let id, let tint, let rot, let op): svg(r, id, tint, rot, op)
        default: break
        }
    }

    func fillPaint(_ path: CGPath, _ p: HerdrPaint, _ bounds: CGRect, _ op: CGFloat) {
        switch p {
        case .solid(let c):
            ctx.addPath(path); ctx.setFillColor(HerdrPainter.alpha(c, op)); ctx.fillPath()
        case .linear(let angle, let stops):
            guard !stops.isEmpty else { return }
            let colors = stops.map { HerdrPainter.alpha($0.1, op) } as CFArray
            var locs = stops.map { $0.0 }
            guard let g = CGGradient(colorsSpace: CGColorSpace(name: CGColorSpace.sRGB), colors: colors, locations: &locs) else { return }
            // CSS: 0deg = to top, 90deg = to right; gradient line length |w sin| + |h cos|
            let a = angle * .pi / 180
            let dir = CGPoint(x: sin(a), y: -cos(a))
            let len = abs(bounds.width * sin(a)) + abs(bounds.height * cos(a))
            let c = CGPoint(x: bounds.midX, y: bounds.midY)
            ctx.saveGState()
            ctx.addPath(path); ctx.clip()
            ctx.drawLinearGradient(g, start: CGPoint(x: c.x - dir.x * len / 2, y: c.y - dir.y * len / 2),
                                   end: CGPoint(x: c.x + dir.x * len / 2, y: c.y + dir.y * len / 2),
                                   options: [.drawsBeforeStartLocation, .drawsAfterEndLocation])
            ctx.restoreGState()
        }
    }

    func rect(_ r: CGRect, _ fill: HerdrPaint?, _ radius: HerdrCorners, _ border: (CGFloat, CGColor)?, _ shadow: HerdrShadow?, _ op: CGFloat) {
        guard op > 0, r.width > 0 || r.height > 0 else { return }
        let path = HerdrPainter.roundedPath(r, radius)
        if let s = shadow, s.color.alpha > 0 {
            // CSS box-shadow: outside the box only; offsets/blur are in points (CG shadows are in base space)
            let ctm = ctx.ctm
            let scale = sqrt(abs(ctm.a * ctm.d - ctm.b * ctm.c))
            let flip: CGFloat = ctm.d < 0 ? -1 : 1
            let sr = r.insetBy(dx: -s.spread, dy: -s.spread)
            let spath = HerdrPainter.roundedPath(sr, HerdrPainter.grow(radius, s.spread))
            ctx.saveGState()
            let outside = CGMutablePath()
            outside.addRect(r.insetBy(dx: -(abs(s.dx) + s.blur * 3 + s.spread + 4), dy: -(abs(s.dy) + s.blur * 3 + s.spread + 4)))
            outside.addPath(path)
            ctx.addPath(outside); ctx.clip(using: .evenOdd)
            ctx.setShadow(offset: CGSize(width: s.dx * scale, height: s.dy * scale * flip), blur: s.blur * scale,
                          color: HerdrPainter.alpha(s.color, op))
            ctx.addPath(spath); ctx.setFillColor(HerdrPainter.alpha(s.color, op)); ctx.fillPath()
            ctx.restoreGState()
            // the shadow source itself sits under the box: only its blur outside the box shows
        }
        if let f = fill { fillPaint(path, f, r, op) }
        if let (w, c) = border, w > 0, c.alpha > 0 {
            let inner = r.insetBy(dx: w / 2, dy: w / 2)
            let bp = HerdrPainter.roundedPath(inner, HerdrPainter.grow(radius, -w / 2))
            ctx.addPath(bp); ctx.setStrokeColor(HerdrPainter.alpha(c, op)); ctx.setLineWidth(w); ctx.strokePath()
        }
    }

    func text(_ r: CGRect, _ s: String, _ spec: HerdrFont, _ color: CGColor, _ align: HerdrAlign, _ truncate: Bool, _ lh: CGFloat, _ op: CGFloat) {
        guard op > 0, !s.isEmpty else { return }
        let f = HerdrText.font(spec)
        let c = HerdrPainter.alpha(color, op)
        // the engine laid the text out with HerdrText.measure: wrap at the rect width (+ rounding slack); truncated
        // text arrives already ellipsized, one line
        var ls = HerdrText.lines(s, font: f, color: c, maxW: truncate ? nil : r.width + 1)
        if truncate, ls.count > 1 { ls = [ls[0]] }
        let asc = CTFontGetAscent(f), desc = CTFontGetDescent(f)
        let line = lh > 0 ? lh : HerdrText.lineHeight(f)
        for (i, l) in ls.enumerated() {
            let w = HerdrText.width(l)
            let x: CGFloat
            switch align {
            case .left: x = r.minX
            case .center: x = r.minX + (r.width - w) / 2
            case .right: x = r.maxX - w
            }
            let top = r.minY + CGFloat(i) * line
            let baseline = top + (line - (asc + desc)) / 2 + asc
            ctx.saveGState()
            ctx.textMatrix = .identity
            ctx.translateBy(x: x, y: baseline)
            ctx.scaleBy(x: 1, y: -1)
            ctx.textPosition = .zero
            CTLineDraw(l, ctx)
            ctx.restoreGState()
        }
    }

    static func fitRect(_ img: CGSize, in r: CGRect, _ fit: HerdrFit) -> CGRect {
        guard img.width > 0, img.height > 0 else { return r }
        let sx = r.width / img.width, sy = r.height / img.height
        var s: CGFloat
        switch fit {
        case .fill: return r
        case .contain: s = min(sx, sy)
        case .cover: s = max(sx, sy)
        case .scale_down: s = min(1, min(sx, sy))
        case .none: s = 1
        }
        let w = img.width * s, h = img.height * s
        return CGRect(x: r.midX - w / 2, y: r.midY - h / 2, width: w, height: h)
    }

    mutating func image(_ r: CGRect, _ path: String, _ fit: HerdrFit, _ radius: HerdrCorners, _ op: CGFloat, _ gray: Bool) {
        guard op > 0, let e = images.get(path) else { return }
        if e.animated { animatedDelay = min(animatedDelay ?? 1, e.delays.min() ?? 0.1) }
        let img = e.frame(at: time)
        // ScreenScale-independent: image pixels are points ÷ 1 (herdr sizes images in CSS px)
        let dr = HerdrPainter.fitRect(CGSize(width: img.width, height: img.height), in: r, fit)
        ctx.saveGState()
        ctx.addPath(HerdrPainter.roundedPath(r, radius)); ctx.clip()
        ctx.setAlpha(op)
        ctx.beginTransparencyLayer(auxiliaryInfo: nil)
        ctx.interpolationQuality = (dr.width >= CGFloat(img.width) * 1.5) ? .none : .high   // pixel art stays crisp
        // flipped view: draw the image upright
        ctx.saveGState()
        ctx.translateBy(x: dr.minX, y: dr.maxY); ctx.scaleBy(x: 1, y: -1)
        let local = CGRect(origin: .zero, size: dr.size)
        ctx.draw(img, in: local)
        if gray {
            ctx.clip(to: local, mask: img)
            ctx.setBlendMode(.saturation)
            ctx.setFillColor(CGColor(gray: 0.5, alpha: 1))
            ctx.fill(local)
        }
        ctx.restoreGState()
        ctx.endTransparencyLayer()
        ctx.restoreGState()
    }

    func svg(_ r: CGRect, _ id: Int, _ tint: CGColor?, _ rot: CGFloat, _ op: CGFloat) {
        guard op > 0 else { return }
        guard let s = svgs[id] else { missingSvg(id); return }
        let vb = s.viewBox.width > 0 && s.viewBox.height > 0 ? s.viewBox : CGRect(x: 0, y: 0, width: max(1, r.width), height: max(1, r.height))
        // preserveAspectRatio xMidYMid meet
        let k = min(r.width / vb.width, r.height / vb.height)
        ctx.saveGState()
        ctx.translateBy(x: r.midX, y: r.midY)
        if rot != 0 { ctx.rotate(by: rot * .pi / 180) }
        ctx.scaleBy(x: k, y: k)
        ctx.translateBy(x: -vb.midX, y: -vb.midY)
        for p in s.paths {
            let a = op * p.opacity
            if let fill = p.fill {
                ctx.addPath(p.path)
                ctx.setFillColor(HerdrPainter.alpha(tint ?? fill, a * (tint == nil ? 1 : fill.alpha)))
                ctx.fillPath(using: p.evenOdd ? .evenOdd : .winding)
            }
            if let (w, c) = p.stroke, w > 0 {
                ctx.addPath(p.path)
                ctx.setStrokeColor(HerdrPainter.alpha(tint ?? c, a * (tint == nil ? 1 : c.alpha)))
                ctx.setLineWidth(w); ctx.setLineCap(.round); ctx.setLineJoin(.round)
                ctx.strokePath()
            }
        }
        ctx.restoreGState()
    }

    /// Three window buttons at `origin` (offscreen shots have no system title bar to place).
    public func trafficLights(at o: CGPoint) {
        let colors: [(CGFloat, CGFloat, CGFloat)] = [(1, 0.373, 0.341), (0.996, 0.737, 0.18), (0.157, 0.784, 0.251)]
        for (i, c) in colors.enumerated() {
            let r = CGRect(x: o.x + CGFloat(i) * 20, y: o.y, width: 12, height: 12)
            ctx.setFillColor(CGColor(srgbRed: c.0, green: c.1, blue: c.2, alpha: 1))
            ctx.fillEllipse(in: r)
            ctx.setStrokeColor(CGColor(gray: 0, alpha: 0.12)); ctx.setLineWidth(0.5)
            ctx.strokeEllipse(in: r.insetBy(dx: 0.25, dy: 0.25))
        }
    }
}
