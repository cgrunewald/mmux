// Small drawing helpers shared by the chrome views (flipped coordinates).
import AppKit

public enum Draw {
    public static func attrs(_ font: NSFont, _ color: NSColor, kern: CGFloat = 0) -> [NSAttributedString.Key: Any] {
        let p = NSMutableParagraphStyle()
        p.lineBreakMode = .byTruncatingTail
        var a: [NSAttributedString.Key: Any] = [.font: font, .foregroundColor: color, .paragraphStyle: p]
        if kern != 0 { a[.kern] = kern }
        return a
    }

    public static func width(_ s: String, _ font: NSFont) -> CGFloat {
        (s as NSString).size(withAttributes: [.font: font]).width
    }

    /// Draws one line of text with its baseline vertically centred on `midY`. Returns the end x.
    @discardableResult
    public static func text(_ s: String, x: CGFloat, midY: CGFloat, font: NSFont, color: NSColor,
                            maxWidth: CGFloat = .greatestFiniteMagnitude, kern: CGFloat = 0) -> CGFloat {
        // no room: draw nothing (a 0-wide rect makes NSString wrap one glyph per line over its neighbours)
        guard !s.isEmpty, maxWidth >= 4 else { return x }
        let a = attrs(font, color, kern: kern)
        let size = (s as NSString).size(withAttributes: a)
        let w = min(size.width, maxWidth)
        let h = font.ascender - font.descender
        let r = CGRect(x: x, y: (midY - h / 2).rounded(), width: w, height: h + 2)
        (s as NSString).draw(with: r, options: [.usesLineFragmentOrigin, .truncatesLastVisibleLine], attributes: a)
        return x + w
    }

    /// Right-aligned text ending at `right`. Returns the start x.
    @discardableResult
    public static func textRight(_ s: String, right: CGFloat, midY: CGFloat, font: NSFont, color: NSColor) -> CGFloat {
        let w = width(s, font)
        text(s, x: right - w, midY: midY, font: font, color: color)
        return right - w
    }

    /// Spans (token colours) in sequence. Returns the end x.
    @discardableResult
    public static func spans(_ sp: [Span], x: CGFloat, midY: CGFloat, font: NSFont, boldFont: NSFont? = nil,
                             theme: UITheme, defaultColor: String = "text", maxX: CGFloat = .greatestFiniteMagnitude) -> CGFloat {
        var cx = x
        for s in sp {
            guard cx < maxX else { break }
            let f = s.bold == true ? (boldFont ?? font) : font
            cx = text(s.t, x: cx, midY: midY, font: f, color: theme.color(s.c ?? defaultColor), maxWidth: maxX - cx)
        }
        return cx
    }

    public static func dot(_ color: NSColor, center: CGPoint, d: CGFloat = 7) {
        color.setFill()
        NSBezierPath(ovalIn: CGRect(x: center.x - d / 2, y: center.y - d / 2, width: d, height: d)).fill()
    }

    public static func fill(_ r: CGRect, _ color: NSColor, radius: CGFloat = 0) {
        color.setFill()
        if radius > 0 { NSBezierPath(roundedRect: r, xRadius: radius, yRadius: radius).fill() } else { r.fill(using: .sourceOver) }
    }

    public static func stroke(_ r: CGRect, _ color: NSColor, radius: CGFloat = 0, width: CGFloat = 1, dash: [CGFloat]? = nil) {
        color.setStroke()
        let p = NSBezierPath(roundedRect: r.insetBy(dx: width / 2, dy: width / 2), xRadius: radius, yRadius: radius)
        p.lineWidth = width
        if let dash { p.setLineDash(dash, count: dash.count, phase: 0) }
        p.stroke()
    }

    public static func hline(_ y: CGFloat, x0: CGFloat, x1: CGFloat, _ color: NSColor) {
        fill(CGRect(x: x0, y: y, width: x1 - x0, height: 1), color)
    }

    /// `<kbd>`: mono 10.5 muted text in a 1px line2 box, radius 4, padding 0 4. Returns the end x.
    @discardableResult
    public static func kbd(_ s: String, x: CGFloat, midY: CGFloat, theme: UITheme) -> CGFloat {
        let f = UITheme.mono(10.5)
        let w = width(s, f) + 8
        let h: CGFloat = 15
        stroke(CGRect(x: x, y: (midY - h / 2).rounded(), width: w, height: h), theme["line2"], radius: 4)
        text(s, x: x + 4, midY: midY, font: f, color: theme["muted"])
        return x + w
    }

    /// Quiet empty state centred in `r`: title, muted detail (wrapped), then key hints. Returns the drawn block.
    @discardableResult
    public static func emptyState(_ e: EmptyStateModel, in r: CGRect, theme t: UITheme) -> CGRect {
        let w = min(r.width - 32, 420)
        let p = NSMutableParagraphStyle(); p.alignment = .center; p.lineBreakMode = .byWordWrapping
        let title = NSAttributedString(string: e.title, attributes: [.font: UITheme.sans(13, .medium), .foregroundColor: t["muted"], .paragraphStyle: p])
        let detail = NSAttributedString(string: e.detail ?? "", attributes: [.font: UITheme.sans(12), .foregroundColor: t["muted"], .paragraphStyle: p])
        let th = ceil(title.boundingRect(with: CGSize(width: w, height: 200), options: .usesLineFragmentOrigin).height)
        let dh = (e.detail ?? "").isEmpty ? 0 : ceil(detail.boundingRect(with: CGSize(width: w, height: 200), options: .usesLineFragmentOrigin).height) + 6
        let hints = e.hints ?? []
        let hh: CGFloat = hints.isEmpty ? 0 : 28
        let total = th + dh + hh
        var y = (r.midY - total / 2).rounded()
        let x = (r.midX - w / 2).rounded()
        title.draw(with: CGRect(x: x, y: y, width: w, height: th), options: .usesLineFragmentOrigin); y += th
        if dh > 0 { detail.draw(with: CGRect(x: x, y: y + 6, width: w, height: dh), options: .usesLineFragmentOrigin); y += dh }
        if !hints.isEmpty {
            let f = UITheme.sans(11.5)
            let sep = width(" · ", f)
            let widths = hints.map { h in h.key.split(separator: " ").reduce(CGFloat(0)) { $0 + width(String($1), UITheme.mono(10.5)) + 11 } + width(" " + h.title, f) }
            var hx = (r.midX - (widths.reduce(0, +) + sep * CGFloat(hints.count - 1)) / 2).rounded()
            let mid = y + 14 + 4
            for (i, h) in hints.enumerated() {
                if i > 0 { hx = text(" · ", x: hx, midY: mid, font: f, color: t.decor) }
                for (j, k) in h.key.split(separator: " ").enumerated() { hx = kbd(String(k), x: hx + (j > 0 ? 3 : 0), midY: mid, theme: t) }
                hx = text(" " + h.title, x: hx, midY: mid, font: f, color: t["muted"])
            }
        }
        return CGRect(x: x, y: (r.midY - total / 2).rounded(), width: w, height: total)
    }

    /// Soft popover shadow + rounded fill (only popovers float, §12).
    public static func popover(_ r: CGRect, theme: UITheme, radius: CGFloat = 12) {
        guard let ctx = NSGraphicsContext.current?.cgContext else { return }
        ctx.saveGState()
        ctx.setShadow(offset: CGSize(width: 0, height: -20), blur: 60, color: NSColor(white: 0, alpha: 0.5).cgColor)
        // the popover colour is translucent; shadow a solid shape, then paint the real fill
        Draw.fill(r, theme.isLight ? NSColor(white: 0.98, alpha: 1) : NSColor(white: 0.12, alpha: 1), radius: radius)
        ctx.restoreGState()
        Draw.fill(r, theme["term"], radius: radius)
        Draw.fill(r, theme["pop"], radius: radius)
        Draw.stroke(r, theme["line2"], radius: radius, width: 1)
    }
}

/// Base for chrome views: flipped, theme-aware, reports element frames for ctl (§14).
open class ChromeView: NSView {
    public var theme: UITheme = UITheme(BuiltinThemes.model("graphite")) { didSet { needsDisplay = true } }
    public override var isFlipped: Bool { true }
    /// Element ids → rects in this view's coordinates.
    public var elements: [(String, CGRect)] = []
    public override init(frame: NSRect) {
        super.init(frame: frame)
        wantsLayer = true
    }
    required public init?(coder: NSCoder) { fatalError() }
    /// Let the root view receive all mouse events (core hit-tests).
    open override func hitTest(_ point: NSPoint) -> NSView? { nil }
}
