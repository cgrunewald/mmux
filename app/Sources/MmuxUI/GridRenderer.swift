// Draws a GridBuffer with Core Text (D16): backgrounds, selection, glyphs from the cache,
// box drawing in code, underline kinds, strike/overline, cursor styles.
import AppKit
import CoreText

public final class GridRenderer {
    public let cache: GlyphCache
    public let metrics: CellMetrics
    public let lineHeight: CGFloat
    public init(font: NSFont, scale: CGFloat = 2, lineHeight: CGFloat = 1.5) {
        cache = GlyphCache(font: font)
        self.lineHeight = lineHeight
        metrics = CellMetrics.make(font: font, lineHeight: lineHeight, scale: scale)
    }

    public struct Options {
        public var cursorFocused: Bool = true
        /// Outline colour of the unfocused (hollow) cursor (mocks: 1px --faint).
        public var hollowColor: NSColor? = nil
        public var cursorColor: NSColor? = nil
        public var selectionBG: NSColor = NSColor(white: 1, alpha: 0.18)
        public var selectionFG: NSColor? = nil
        public var drawDefaultBG: Bool = false
        /// Y3 Ghostty `cursor-style` (overrides the app's DECSCUSR style when set).
        public var cursorStyle: String? = nil
        /// Y3 Ghostty `font-thicken`.
        public var thicken: Bool = false
        /// No cursor at all (exited / dead panes have no live program).
        public var hideCursor: Bool = false
        public init() {}
    }

    /// Draws rows `rowRange` of `grid` with the grid's top-left at `origin`. Context must be flipped (y down).
    public func draw(_ grid: GridBuffer, at origin: CGPoint, in ctx: CGContext, options o: Options = Options(),
                     rows rowRange: Range<Int>? = nil) {
        let m = metrics
        let range = rowRange ?? 0..<grid.rows
        if o.thicken { ctx.setAllowsFontSmoothing(true); ctx.setShouldSmoothFonts(true) }
        let defFG = CSSColor.parse(grid.defaultFG), defBG = CSSColor.parse(grid.defaultBG)
        let light = max(1, (m.cellH / 18).rounded())
        if o.drawDefaultBG {
            ctx.setFillColor(defBG.cgColor)
            ctx.fill(CGRect(x: origin.x, y: origin.y + CGFloat(range.lowerBound) * m.cellH,
                            width: CGFloat(grid.cols) * m.cellW, height: CGFloat(range.count) * m.cellH))
        }
        for y in range where y < grid.lines.count {
            let row = grid.lines[y]
            let top = origin.y + CGFloat(y) * m.cellH
            // pass 1: backgrounds
            for run in row.runs {
                let st = row.styles[Int(run.s)]
                var bg = st.bg.map(CSSColor.parse)
                if st.inverse { bg = st.fg.map(CSSColor.parse) ?? defFG }
                if let bg {
                    ctx.setFillColor(bg.cgColor)
                    ctx.fill(CGRect(x: origin.x + CGFloat(run.x) * m.cellW, y: top, width: CGFloat(run.w) * m.cellW, height: m.cellH))
                }
            }
            // selection
            for s in grid.selection where Int(s.y) == y {
                ctx.setFillColor(o.selectionBG.cgColor)
                ctx.fill(CGRect(x: origin.x + CGFloat(s.x0) * m.cellW, y: top, width: CGFloat(Int(s.x1) - Int(s.x0)) * m.cellW, height: m.cellH))
            }
            // pass 2: glyphs + decorations
            for run in row.runs {
                let st = row.styles[Int(run.s)]
                var fg = st.fg.map(CSSColor.parse) ?? defFG
                if st.inverse { fg = st.bg.map(CSSColor.parse) ?? defBG }
                if st.faint { fg = fg.withAlphaComponent(fg.alphaComponent * 0.5) }
                let step = run.wide == true ? 2 : 1
                var x = Int(run.x)
                if !st.invisible {
                    for ch in run.t {
                        let cell = CGRect(x: origin.x + CGFloat(x) * m.cellW, y: top, width: CGFloat(step) * m.cellW, height: m.cellH)
                        var color = fg
                        if let sfg = o.selectionFG, grid.selection.contains(where: { Int($0.y) == y && x >= Int($0.x0) && x < Int($0.x1) }) {
                            color = sfg
                        }
                        drawCluster(String(ch), cell: cell, bold: st.bold, italic: st.italic, color: color.cgColor, ctx: ctx, light: light)
                        x += step
                    }
                }
                decorate(st, x0: origin.x + CGFloat(run.x) * m.cellW, width: CGFloat(run.w) * m.cellW, top: top,
                         fg: fg, ctx: ctx, light: light)
            }
        }
        drawCursor(grid, origin: origin, ctx: ctx, o: o, defFG: defFG, defBG: defBG, light: light, range: range)
    }

    func drawCluster(_ s: String, cell: CGRect, bold: Bool, italic: Bool, color: CGColor, ctx: CGContext, light: CGFloat) {
        switch cache.entry(s, bold: bold, italic: italic) {
        case .blank: return
        case .box:
            if let u = s.unicodeScalars.first {
                BoxDrawing.draw(u, in: CGRect(x: cell.minX, y: cell.minY, width: metrics.cellW, height: cell.height),
                                ctx: ctx, light: light, color: color)
            }
        case .glyph(let font, var g):
            ctx.saveGState()
            ctx.setFillColor(color)
            ctx.textMatrix = .identity
            ctx.translateBy(x: cell.minX, y: cell.minY + metrics.baseline)
            ctx.scaleBy(x: 1, y: -1)
            var p = CGPoint.zero
            CTFontDrawGlyphs(font, &g, &p, 1, ctx)
            ctx.restoreGState()
        case .line(let line):
            ctx.saveGState()
            ctx.setFillColor(color)
            ctx.textMatrix = .identity
            ctx.translateBy(x: cell.minX, y: cell.minY + metrics.baseline)
            ctx.scaleBy(x: 1, y: -1)
            ctx.textPosition = .zero
            CTLineDraw(line, ctx)
            ctx.restoreGState()
        }
    }

    func decorate(_ st: FrameStyle, x0: CGFloat, width: CGFloat, top: CGFloat, fg: NSColor, ctx: CGContext, light: CGFloat) {
        let m = metrics
        let t = max(1, m.underlineThickness.rounded())
        if st.u != 0 {
            let c = (st.ul.map(CSSColor.parse) ?? fg).cgColor
            let y = min(top + m.cellH - t, (top + m.underlinePos).rounded())
            ctx.saveGState(); defer { ctx.restoreGState() }
            ctx.setFillColor(c); ctx.setStrokeColor(c)
            switch st.u {
            case 2:
                ctx.fill(CGRect(x: x0, y: y - t, width: width, height: t))
                ctx.fill(CGRect(x: x0, y: y + t, width: width, height: t))
            case 3: // curly
                ctx.setLineWidth(t)
                let amp = max(1, t * 1.2), period = m.cellW / 2
                var x = x0
                ctx.move(to: CGPoint(x: x, y: y))
                while x < x0 + width {
                    ctx.addQuadCurve(to: CGPoint(x: x + period, y: y), control: CGPoint(x: x + period / 2, y: y - amp * 2))
                    ctx.addQuadCurve(to: CGPoint(x: x + period * 2, y: y), control: CGPoint(x: x + period * 1.5, y: y + amp * 2))
                    x += period * 2
                }
                ctx.clip(to: CGRect(x: x0, y: top, width: width, height: m.cellH))
                ctx.strokePath()
            case 4: // dotted
                var x = x0
                while x < x0 + width { ctx.fill(CGRect(x: x, y: y, width: t, height: t)); x += t * 2 }
            case 5: // dashed
                var x = x0
                let dash = max(2, m.cellW / 2)
                while x < x0 + width { ctx.fill(CGRect(x: x, y: y, width: min(dash, x0 + width - x), height: t)); x += dash * 1.6 }
            default:
                ctx.fill(CGRect(x: x0, y: y, width: width, height: t))
            }
        }
        if st.strike {
            ctx.setFillColor(fg.cgColor)
            ctx.fill(CGRect(x: x0, y: (top + m.baseline - m.xHeight / 2).rounded(), width: width, height: t))
        }
        if st.overline {
            ctx.setFillColor(fg.cgColor)
            ctx.fill(CGRect(x: x0, y: top, width: width, height: t))
        }
    }

    func drawCursor(_ g: GridBuffer, origin: CGPoint, ctx: CGContext, o: Options, defFG: NSColor, defBG: NSColor,
                    light: CGFloat, range: Range<Int>) {
        let c = g.cursor
        guard !o.hideCursor, c.visible, Int(c.y) < g.rows, range.contains(Int(c.y)) else { return }
        let m = metrics
        let w = CGFloat(c.wide ? 2 : 1) * m.cellW
        let r = CGRect(x: origin.x + CGFloat(c.x) * m.cellW, y: origin.y + CGFloat(c.y) * m.cellH, width: w, height: m.cellH)
        let color = (o.cursorColor ?? c.color.map(CSSColor.parse) ?? defFG).cgColor
        // a text-height block (mocks: 15px tall in an 18.75px line), not the full cell
        let th = min(r.height, (m.ascent + m.descent).rounded())
        let tall = CGRect(x: r.minX, y: (r.minY + m.baseline - m.ascent + (m.ascent + m.descent - th) / 2).rounded(), width: r.width, height: th)
        ctx.saveGState(); defer { ctx.restoreGState() }
        ctx.setFillColor(color); ctx.setStrokeColor(color)
        // unfocused panes always show a hollow block (mocks: .pane:not(.focus) .cursor)
        let style = o.cursorFocused ? (o.cursorStyle ?? c.style) : "block_hollow"
        switch style {
        case "bar": ctx.fill(CGRect(x: r.minX, y: r.minY, width: max(1, light * 1.5), height: r.height))
        case "underline": ctx.fill(CGRect(x: r.minX, y: r.maxY - max(1, light * 1.5), width: r.width, height: max(1, light * 1.5)))
        case "block_hollow", "hollow":
            ctx.setLineWidth(1)
            if let h = o.hollowColor { ctx.setStrokeColor(h.cgColor) }
            ctx.stroke(tall.insetBy(dx: 0.5, dy: 0.5))
        default:
            ctx.fill(tall)
            // redraw the glyph under the cursor in the background colour
            if Int(c.y) < g.lines.count {
                let row = g.lines[Int(c.y)]
                for run in row.runs {
                    let step = run.wide == true ? 2 : 1
                    var x = Int(run.x)
                    for ch in run.t {
                        if x == Int(c.x) {
                            let st = row.styles[Int(run.s)]
                            drawCluster(String(ch), cell: r, bold: st.bold, italic: st.italic, color: defBG.cgColor, ctx: ctx, light: light)
                        }
                        x += step
                    }
                }
            }
        }
    }
}
