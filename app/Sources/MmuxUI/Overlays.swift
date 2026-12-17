// Popovers and overlays (the only floating things, §12): palette (A5), resource picker (I4),
// which-key (§13), connect sheet (A9), toasts, agent ghost pointer (Z4). Each is a full-window,
// transparent view that draws at positions derived from core rects.
import AppKit

// MARK: - Palette (A5)

public final class PaletteOverlay: ChromeView {
    public var model: PaletteModel? { didSet { if oldValue != model { elements = []; needsDisplay = true } } }
    public static let width: CGFloat = 560
    public static let top: CGFloat = 96

    static func groupTitle(_ r: PaletteRowModel) -> String {
        if let g = r.group { return g }
        switch r.kind {
        case "command": return "Commands"
        case "pane": return "Panes"
        case "worktree": return "Worktrees"
        case "key_lookup": return "Keys"
        default: return r.kind.capitalized
        }
    }

    public override func draw(_ dirty: NSRect) {
        guard let m = model else { elements = []; return }
        let t = theme
        Draw.fill(bounds, CSSColor.parse("rgba(10,11,16,.28)"))
        let f = UITheme.sans(13)
        // group consecutive rows
        // one section per group title, in order of first appearance (rows keep core's index for selection)
        var groups: [(String, [(Int, PaletteRowModel)])] = []
        for (i, r) in m.items.enumerated() {
            let g = PaletteOverlay.groupTitle(r)
            if let k = groups.firstIndex(where: { $0.0 == g }) { groups[k].1.append((i, r)) } else { groups.append((g, [(i, r)])) }
        }
        let inputH: CGFloat = 54
        let rowH: CGFloat = 33
        let full = inputH + groups.reduce(0) { $0 + 6 + 26 + CGFloat($1.1.count) * rowH + 8 }
        // fits the window: top and width shrink on small windows, the list scrolls (selection kept in view)
        let top = min(PaletteOverlay.top, max(12, (bounds.height * 0.12).rounded()))
        let pw = min(PaletteOverlay.width, bounds.width - 32)
        let h = min(full, bounds.height - top - 16)
        let r = CGRect(x: ((bounds.width - pw) / 2).rounded(), y: top, width: pw, height: h)
        Draw.popover(r, theme: t, radius: 12)
        var els: [(String, CGRect)] = [("palette", r)]
        // input
        let ir = CGRect(x: r.minX, y: r.minY, width: r.width, height: inputH)
        let qf = UITheme.sans(16)
        if m.query.isEmpty {
            Draw.text(m.placeholder ?? "Type a command, pane or worktree", x: ir.minX + 18, midY: ir.midY, font: qf, color: t["muted"])
            Draw.fill(CGRect(x: ir.minX + 18, y: ir.midY - 9, width: 1.5, height: 18), t["fg"])
        } else {
            let e = Draw.text(m.query, x: ir.minX + 18, midY: ir.midY, font: qf, color: t["fg"])
            Draw.fill(CGRect(x: e + 1, y: ir.midY - 9, width: 1.5, height: 18), t["fg"])
        }
        Draw.fill(CGRect(x: r.minX, y: ir.maxY - 1, width: r.width, height: 1), t["line"])
        els.append(("palette.input", ir))
        // scroll offset: the selected row's bottom stays inside the popover
        var selBottom = ir.maxY + 6
        for (_, rows) in groups {
            selBottom += 26
            for (i, _) in rows { selBottom += rowH; if i == m.selected { break } }
            if rows.contains(where: { $0.0 == m.selected }) { break }
            selBottom += 8
        }
        let off = max(0, selBottom - (r.maxY - 8))
        guard let ctx = NSGraphicsContext.current?.cgContext else { return }
        ctx.saveGState()
        ctx.clip(to: CGRect(x: r.minX, y: ir.maxY, width: r.width, height: r.maxY - ir.maxY - 1))
        defer { ctx.restoreGState() }
        var y = ir.maxY + 6 - off
        for (title, rows) in groups {
            Draw.text(title, x: r.minX + 18, midY: y + 13, font: UITheme.sans(11.5), color: t["muted"])
            y += 26
            for (i, row) in rows {
                let rr = CGRect(x: r.minX + 6, y: y, width: r.width - 12, height: rowH)
                if i == m.selected { Draw.fill(rr, t["sel"], radius: 7) }
                let mid = rr.midY
                // icon column (16): machine dot for host rows, else glyph
                if let c = row.color, row.kind != "command" {
                    Draw.dot(CSSColor.parse(c), center: CGPoint(x: rr.minX + 12 + 8, y: mid))
                } else if let ic = row.icon {
                    if !PaletteOverlay.symbol(ic, in: CGRect(x: rr.minX + 12, y: mid - 8, width: 16, height: 16), color: t["muted"]) {
                        let w = Draw.width(ic, f)
                        Draw.text(ic, x: rr.minX + 12 + (16 - w) / 2, midY: mid, font: f, color: t["muted"])
                    }
                }
                var x = rr.minX + 12 + 16 + 10
                var maxX = rr.maxX - 12 - (row.binding.map { Draw.width($0, UITheme.mono(10.5)) + 12 } ?? 0)
                // GH #29: session / panel rows: the workspace chip before the title, the agents badge on the right
                if let ws = row.workspace {
                    x = PaletteOverlay.workspaceChip(ws, color: row.workspace_color, x: x, mid: mid, theme: t) + 8
                }
                if let br = AgentBadges.drawSession(row.agents, right: maxX, midY: mid, theme: t, pulse: 0) { maxX = br.minX - 10 }
                x = drawMatched(row.title, matches: Set(row.matches ?? []), x: x, mid: mid, maxX: maxX)
                if !row.subtitle.isEmpty {
                    let sm = PaletteOverlay.fuzzyIndices(m.query, in: row.subtitle)
                    _ = drawMatched(row.subtitle, matches: sm, x: x + 5, mid: mid, maxX: maxX, size: 12, color: t["muted"], boldColor: t["muted"])
                }
                if let b = row.binding { Draw.textRight(b, right: rr.maxX - 12, midY: mid, font: UITheme.mono(10.5), color: t["muted"]) }
                if rr.maxY > ir.maxY && rr.minY < r.maxY { els.append((row.id, rr.intersection(CGRect(x: r.minX, y: ir.maxY, width: r.width, height: r.maxY - ir.maxY)))) }
                y += rowH
            }
            y += 8
        }
        elements = els
    }

    /// GH #29: a workspace's chip (its index on its colour, else outlined) as the switcher rows show it.
    @discardableResult
    static func workspaceChip(_ index: String, color: CSS?, x: CGFloat, mid: CGFloat, theme t: UITheme) -> CGFloat {
        let f = UITheme.mono(10.5, .medium)
        let w = max(17, Draw.width(index, f) + 8)
        let r = CGRect(x: x, y: (mid - 8).rounded(), width: w, height: 16)
        if let c = color {
            let bg = CSSColor.parse(c)
            Draw.fill(r, bg, radius: 4)
            Draw.text(index, x: r.midX - Draw.width(index, f) / 2, midY: mid, font: f, color: CSSColor.bestInk(on: bg))
        } else {
            Draw.stroke(r, t["line2"], radius: 4)
            Draw.text(index, x: r.midX - Draw.width(index, f) / 2, midY: mid, font: f, color: t["muted"])
        }
        return r.maxX
    }

    /// Core glyphs that read badly in SF Pro → SF Symbols (split right ⫿ was a hollow bar; ↻ url read as refresh).
    static let symbols: [String: String] = ["⫿": "rectangle.split.2x1", "⊟": "rectangle.split.1x2", "↻": "network"]
    @discardableResult
    static func symbol(_ glyph: String, in r: CGRect, color: NSColor) -> Bool {
        guard let name = symbols[glyph],
              let img = NSImage(systemSymbolName: name, accessibilityDescription: nil)?
                .withSymbolConfiguration(.init(pointSize: 12, weight: .regular).applying(.init(paletteColors: [color]))) else { return false }
        let s = img.size
        img.draw(in: CGRect(x: r.midX - s.width / 2, y: r.midY - s.height / 2, width: s.width, height: s.height),
                 from: .zero, operation: .sourceOver, fraction: 1, respectFlipped: true, hints: nil)
        return true
    }

    /// Query match positions in a subtitle (presentation only; core ranks): a contiguous case-insensitive
    /// match first ("spl" in "splice-bench"), else a greedy subsequence.
    static func fuzzyIndices(_ q: String, in s: String) -> Set<Int> {
        let q = Array(q.lowercased().filter { !$0.isWhitespace }), a = Array(s.lowercased())
        guard !q.isEmpty, q.count <= a.count else { return [] }
        for i in 0...(a.count - q.count) where Array(a[i..<(i + q.count)]) == q { return Set(i..<(i + q.count)) }
        var out = Set<Int>(), j = 0
        for (i, c) in a.enumerated() where j < q.count && c == q[j] { out.insert(i); j += 1 }
        return j == q.count ? out : []
    }

    func drawMatched(_ s: String, matches: Set<Int>, x: CGFloat, mid: CGFloat, maxX: CGFloat,
                     size fs: CGFloat = 13, color: NSColor? = nil, boldColor: NSColor? = nil) -> CGFloat {
        let t = theme
        let base = color ?? t["fg"]
        guard !matches.isEmpty else { return Draw.text(s, x: x, midY: mid, font: UITheme.sans(fs), color: base, maxWidth: maxX - x) }
        let m = NSMutableAttributedString()
        for (i, ch) in s.enumerated() {
            m.append(NSAttributedString(string: String(ch), attributes: [
                .font: matches.contains(i) ? UITheme.sans(fs, .bold) : UITheme.sans(fs),
                .foregroundColor: matches.contains(i) ? (boldColor ?? base) : base,
            ]))
        }
        let size = m.size()
        let w = min(size.width, maxX - x)
        let f = UITheme.sans(fs)
        m.draw(with: CGRect(x: x, y: (mid - (f.ascender - f.descender) / 2).rounded(), width: w, height: size.height),
               options: [.usesLineFragmentOrigin, .truncatesLastVisibleLine])
        return x + w
    }
}

// MARK: - Resource picker (I4)

public final class PickerOverlay: ChromeView {
    public var model: PickerModel? { didSet { if oldValue != model { elements = []; needsDisplay = true } } }
    /// Inspector rect in window coordinates (the picker hangs off its "+" button).
    public var anchor: CGRect = .zero { didSet { if oldValue != anchor { needsDisplay = true } } }

    public override func draw(_ dirty: NSRect) {
        guard let m = model else { elements = []; return }
        let t = theme
        let w: CGFloat = min(340, bounds.width - 24)
        let rowH: CGFloat = 44
        let top = anchor.minY + 48
        let maxRows = max(1, Int((bounds.height - top - 16 - (44 + 36 + 4 + 8)) / rowH))
        let shown = min(m.items.count, maxRows)
        let first = min(max(0, m.selected - shown + 1), max(0, m.items.count - shown))
        let h: CGFloat = 44 + 36 + 4 + CGFloat(shown) * rowH + 8
        let right = anchor.width > 0 ? anchor.maxX - 14 : bounds.width - 14
        let r = CGRect(x: max(12, min(right - w, bounds.width - 12 - w)), y: top, width: w, height: h)
        Draw.popover(r, theme: t, radius: 10)
        var els: [(String, CGRect)] = [("picker", r)]
        let ir = CGRect(x: r.minX, y: r.minY, width: w, height: 44)
        let qf = UITheme.sans(13.5)
        if m.query.isEmpty {
            Draw.text(m.placeholder ?? "Open a diff, file, page or log…", x: ir.minX + 14, midY: ir.midY, font: qf, color: t["muted"])
        } else {
            let e = Draw.text(m.query, x: ir.minX + 14, midY: ir.midY, font: qf, color: t["fg"])
            Draw.fill(CGRect(x: e + 1, y: ir.midY - 8, width: 1.5, height: 16), t["fg"])
        }
        Draw.fill(CGRect(x: r.minX, y: ir.maxY - 1, width: w, height: 1), t["line"])
        els.append(("picker.input", ir))
        // host chips
        var x = r.minX + 10
        let cy = ir.maxY + 8 + 12
        let cf = UITheme.sans(12)
        for hst in m.hosts {
            let cw = 8 + 7 + 6 + Draw.width(hst.name, cf) + 8
            let cr = CGRect(x: x, y: cy - 12, width: cw, height: 24)
            if hst.active { Draw.fill(cr, t["hover"], radius: 6); Draw.stroke(cr, t.input, radius: 6) }
            Draw.dot(CSSColor.parse(hst.color), center: CGPoint(x: x + 8 + 3.5, y: cy))
            Draw.text(hst.name, x: x + 8 + 7 + 6, midY: cy, font: cf, color: hst.active ? t["fg"] : t["muted"])
            els.append(("picker.host:\(hst.id)", cr))
            x += cw + 4
        }
        var y = ir.maxY + 36 + 4
        for (i, it) in m.items.enumerated() where i >= first && i < first + shown {
            let rr = CGRect(x: r.minX + 6, y: y, width: w - 12, height: rowH)
            if i == m.selected { Draw.fill(rr, t["sel"], radius: 6) }
            if !PaletteOverlay.symbol(it.icon, in: CGRect(x: rr.minX + 8, y: rr.minY + 6, width: 18, height: 16), color: t["muted"]) {
                let iw = Draw.width(it.icon, UITheme.sans(12.5))
                Draw.text(it.icon, x: rr.minX + 8 + (18 - iw) / 2, midY: rr.minY + 14, font: UITheme.sans(12.5), color: t["muted"])
            }
            let kw = Draw.width(it.kind, UITheme.sans(11.5))
            Draw.text(it.title, x: rr.minX + 8 + 18 + 8, midY: rr.minY + 14, font: UITheme.sans(12.5), color: t["fg"], maxWidth: rr.width - 60 - kw)
            Draw.text(it.path, x: rr.minX + 8 + 18 + 8, midY: rr.minY + 30, font: UITheme.mono(11.5), color: t["muted"], maxWidth: rr.width - 60 - kw)
            Draw.textRight(it.kind, right: rr.maxX - 8, midY: rr.midY, font: UITheme.sans(11.5), color: t["muted"])
            els.append(("picker.item:\(i)", rr))
            y += rowH
        }
        elements = els
    }
}

// MARK: - Which-key (§13 prefix ergonomics)

public final class WhichKeyOverlay: ChromeView {
    public var model: WhichKeyModel? { didSet { if oldValue != model { elements = []; needsDisplay = true } } }
    /// Status bar rect (window coords): the popover sits just above it.
    public var statusRect: CGRect = .zero { didSet { if oldValue != statusRect { needsDisplay = true } } }

    /// Columns: one titled column per group (V-r2 N4). Only when the window is too short does a group longer than
    /// `maxPerColumn` continue in an untitled column, and a group of ≤ 6 entries (h/j/k/l) is never split.
    static func columns(_ groups: [WhichKeyGroupModel], maxPerColumn: Int = .max) -> [(title: String, entries: [KeyHintModel])] {
        var out: [(String, [KeyHintModel])] = []
        for g in groups {
            let per = g.entries.count <= 6 ? max(maxPerColumn, 6) : maxPerColumn
            var e = g.entries[...]
            var first = true
            repeat {
                out.append((first ? g.title : "", Array(e.prefix(per))))
                e = e.dropFirst(per); first = false
            } while !e.isEmpty
        }
        return out
    }

    public override func draw(_ dirty: NSRect) {
        guard let m = model, !m.groups.isEmpty else { elements = []; return }
        let t = theme
        let entryH: CGFloat = 22
        let colGap: CGFloat = 20   // V-r3 R5: all 8 groups fit one band at the default window
        let f = UITheme.sans(12.5)
        let kf = UITheme.mono(10.5)
        let maxW = max(120, bounds.width - statusRect.minX - 24 - 32)
        let maxH = max(60, statusRect.minY - 16)
        // one column per group first; split long groups only when the window is too short for the rows
        var cols: [(title: String, entries: [KeyHintModel])] = []
        var colW: [CGFloat] = [], lines: [[Int]] = [], rowsPer: [Int] = []
        var bodyH: CGFloat = 0
        // V-r3 R5: one keycap cell per column (labels share an x), min 18pt
        func capW(_ e: KeyHintModel) -> CGFloat { max(18, Draw.width(e.key, kf) + 8) }
        var cellW: [CGFloat] = []
        for per in [Int.max, 8, 6, 4] {
            cols = WhichKeyOverlay.columns(m.groups, maxPerColumn: per)
            cellW = cols.map { c in c.entries.map(capW).max() ?? 18 }
            colW = cols.enumerated().map { i, c in
                max(Draw.width(c.title, UITheme.sans(11.5)), cellW[i] + 8 + (c.entries.map { Draw.width($0.title, f) }.max() ?? 0))
            }
            // wrap columns onto more rows when the window is too narrow (never cut a column off)
            lines = [[]]
            var lw: CGFloat = 0
            for i in cols.indices {
                let add = colW[i] + (lines[lines.count - 1].isEmpty ? 0 : colGap)
                if lw + add > maxW, !lines[lines.count - 1].isEmpty { lines.append([]); lw = 0 }
                lines[lines.count - 1].append(i); lw += add
            }
            rowsPer = lines.map { l in l.map { cols[$0].entries.count }.max() ?? 0 }
            bodyH = rowsPer.reduce(CGFloat(0)) { $0 + 22 + CGFloat($1) * entryH + 6 }
            if 32 + bodyH + 6 <= maxH { break }
        }
        let w = (lines.map { l in l.reduce(CGFloat(0)) { $0 + colW[$1] } + colGap * CGFloat(max(0, l.count - 1)) }.max() ?? 0) + 32
        let h = min(32 + bodyH + 6, maxH)
        let r = CGRect(x: statusRect.minX + 12, y: max(8, statusRect.minY - 8 - h), width: min(w, bounds.width - statusRect.minX - 24), height: h)
        Draw.popover(r, theme: t, radius: 10)
        var els: [(String, CGRect)] = [("whichkey", r)]
        Draw.text("after \(m.sequence)", x: r.minX + 16, midY: r.minY + 18, font: UITheme.sans(12.5, .semibold), color: t["fg"])
        var idx = 0
        var ly = r.minY + 32
        for (li, l) in lines.enumerated() {
            var x = r.minX + 16
            for gi in l {
                let c = cols[gi]
                var y = ly
                if !c.title.isEmpty, y + 22 <= r.maxY { Draw.text(c.title, x: x, midY: y + 11, font: UITheme.sans(11, .medium), color: t["muted"]) }
                y += 22
                for e in c.entries {
                    let er = CGRect(x: x - 4, y: y, width: colW[gi] + 8, height: entryH)
                    if er.maxY <= r.maxY {
                        Draw.kbd(e.key, x: x, midY: er.midY, theme: t)
                        Draw.text(e.title, x: x + cellW[gi] + 8, midY: er.midY, font: f, color: t["fg"])
                        els.append(("whichkey.item:\(idx)", er))
                    }
                    idx += 1
                    y += entryH
                }
                x += colW[gi] + colGap
            }
            ly += 22 + CGFloat(rowsPer[li]) * entryH + 6
        }
        elements = els
    }
}

// MARK: - Connect sheet (A9)

public final class ConnectOverlay: ChromeView {
    public var model: ConnectModel? { didSet { if oldValue != model { elements = []; needsDisplay = true } } }
    /// (ext) typed text for the prompt, held by core like the palette query.
    public var input: String = "" { didSet { if oldValue != input { needsDisplay = true } } }
    public var pulse: CGFloat = 0 { didSet { if oldValue != pulse, model != nil { needsDisplay = true } } }

    public override func draw(_ dirty: NSRect) {
        guard let m = model else { elements = []; return }
        let t = theme
        let host = CSSColor.parse(m.color)
        Draw.fill(bounds, CSSColor.parse("rgba(10,11,16,.28)"))
        let w: CGFloat = 440
        let stepH: CGFloat = 28
        let activeIdx = m.steps.firstIndex { $0.state == "active" }
        let hasPrompt = m.prompt != nil
        let otp = m.code_len ?? (!m.secret && (m.prompt ?? "").lowercased().contains("code") ? 6 : nil)
        let rememberH: CGFloat = hasPrompt && m.remember != nil ? 26 : 0
        let promptH: CGFloat = hasPrompt ? ((m.digits ?? otp) != nil ? 56 + 8 : 46 + 8) + 10 + rememberH : 0
        let errH: CGFloat = m.error != nil ? 44 : 0
        let h: CGFloat = 18 + 22 + 18 + 14 + CGFloat(m.steps.count) * stepH + 14 + promptH + errH + 30 + 16
        let r = CGRect(x: ((bounds.width - w) / 2).rounded(), y: min(110, max(12, bounds.height - h - 12)), width: w, height: h)
        Draw.popover(r, theme: t, radius: 12)
        var els: [(String, CGRect)] = [(m.id, r)]
        var y = r.minY + 18
        Draw.dot(host, center: CGPoint(x: r.minX + 20 + 3.5, y: y + 10))
        Draw.text("Connecting to \(m.host)", x: r.minX + 20 + 15, midY: y + 10, font: UITheme.sans(14, .semibold), color: t["fg"])
        y += 22
        if let via = m.via { Draw.text(via, x: r.minX + 20, midY: y + 8, font: UITheme.sans(12), color: t["muted"]) }
        y += 18 + 14
        for (i, s) in m.steps.enumerated() {
            let sr = CGRect(x: r.minX + 20, y: y, width: w - 40, height: stepH)
            let (g, gc, tc): (String, NSColor, NSColor) = {
                switch s.state {
                case "done": return ("✓", t["ok"], t["muted"])
                case "active": return ("●", host.withAlphaComponent(1 - 0.65 * pulse), t["fg"])
                case "failed": return ("✕", t["err"], t["err"])
                default: return ("○", t["muted"], t["muted"])
                }
            }()
            let gw = Draw.width(g, UITheme.sans(12.5))
            Draw.text(g, x: sr.minX + (18 - gw) / 2, midY: sr.midY, font: UITheme.sans(12.5), color: gc)
            Draw.text(s.name, x: sr.minX + 26, midY: sr.midY, font: UITheme.sans(12.5), color: tc, maxWidth: sr.width - 120)
            if let d = s.detail { Draw.textRight(d, right: sr.maxX, midY: sr.midY, font: UITheme.mono(11), color: t["muted"]) }
            els.append(("sheet.connect.step:\(i)", sr))
            y += stepH
            if hasPrompt && i == (activeIdx ?? m.steps.count - 1) {
                y += 10
                let shown = input
                // OTP digit boxes: core's code_len, else a 6-digit code when the prompt asks for a code
                // (presentation fallback until code_len is in the view model)
                if let n = m.digits ?? m.code_len ?? (!m.secret && (m.prompt ?? "").lowercased().contains("code") ? 6 : nil) {
                    var bx = r.minX + 20 + 26
                    let chars = Array(shown)
                    for k in 0..<n {
                        let br = CGRect(x: bx, y: y, width: 34, height: 40)
                        Draw.fill(br, t["hover"], radius: 7)
                        Draw.stroke(br, k == chars.count ? host : t.input, radius: 7)
                        if k < chars.count {
                            let ch = m.secret ? "•" : String(chars[k])
                            let cw = Draw.width(ch, UITheme.mono(17, .semibold))
                            Draw.text(ch, x: br.midX - cw / 2, midY: br.midY, font: UITheme.mono(17, .semibold), color: t["fg"])
                        }
                        bx += 40
                    }
                    els.append(("sheet.connect.otp", CGRect(x: r.minX + 46, y: y, width: CGFloat(n) * 40 - 6, height: 40)))
                    y += 40 + 14
                } else {
                    let fr = CGRect(x: r.minX + 46, y: y, width: w - 66, height: 30)
                    Draw.fill(fr, t["hover"], radius: 7)
                    Draw.stroke(fr, host, radius: 7)
                    let shownText = m.secret ? String(repeating: "•", count: shown.count) : shown
                    if shownText.isEmpty {
                        Draw.text(m.prompt ?? "", x: fr.minX + 10, midY: fr.midY, font: UITheme.sans(12.5), color: t["muted"])
                    } else {
                        Draw.text(shownText, x: fr.minX + 10, midY: fr.midY, font: UITheme.mono(12.5), color: t["fg"])
                    }
                    els.append(("sheet.connect.otp", fr))
                    y += 30 + 14
                }
                // R-SSHPASS: store the password in the macOS Keychain ("mmux ssh", user@host)
                if let on = m.remember {
                    let cb = CGRect(x: r.minX + 46, y: y - 4, width: 14, height: 14)
                    if on { Draw.fill(cb, host, radius: 3) } else { Draw.stroke(cb, t.input, radius: 3) }
                    if on {
                        let ck = "✓", cw = Draw.width(ck, UITheme.sans(10.5, .bold))
                        Draw.text(ck, x: cb.midX - cw / 2, midY: cb.midY, font: UITheme.sans(10.5, .bold), color: m.on_color.map(CSSColor.parse) ?? CSSColor.bestInk(on: host))
                    }
                    let label = "Remember password in Keychain"
                    Draw.text(label, x: cb.maxX + 8, midY: cb.midY, font: UITheme.sans(12), color: t["muted"])
                    els.append(("sheet.connect.remember", CGRect(x: cb.minX - 4, y: cb.minY - 5, width: Draw.width(label, UITheme.sans(12)) + 30, height: 24)))
                    y += rememberH
                }
            }
        }
        if let e = m.error {
            let er = CGRect(x: r.minX + 20, y: y, width: w - 40, height: 36)
            Draw.fill(er, t["del"], radius: 6)
            Draw.text(e, x: er.minX + 10, midY: er.midY, font: UITheme.mono(11), color: t["err"], maxWidth: er.width - 20)
            y += 44
        }
        y += 14 - 14 + 0
        // buttons
        let bf = UITheme.sans(12.5, .medium)
        // the primary button names what it does: try again after a failure, send the code or
        // password the prompt asks for; while steps just run there is nothing to press but Cancel
        // (with no prompt there is nothing to send: a dropped machine reconnects from its sidebar row)
        let primary: String? = !hasPrompt ? nil
            : m.error != nil ? "Retry"
            : m.secret && m.digits == nil && m.code_len == nil ? "Sign in" : "Verify"
        let running = m.steps.contains { $0.state == "active" }
        let cancel = hasPrompt || running ? "Cancel" : "Close"
        let pw = primary.map { Draw.width($0, bf) + 28 } ?? 0
        let pr = CGRect(x: r.maxX - 20 - pw, y: r.maxY - 16 - 28, width: pw, height: 28)
        if let primary {
            Draw.fill(pr, host, radius: 7)
            // V-r2 N2: the label takes whichever of dark ink / white reads best on the host colour (≥ 4.5:1 when possible)
            Draw.text(primary, x: pr.minX + 14, midY: pr.midY, font: bf, color: m.on_color.map(CSSColor.parse) ?? CSSColor.bestInk(on: host))
        }
        let cw = Draw.width(cancel, bf) + 28
        let cr = CGRect(x: primary == nil ? r.maxX - 20 - cw : pr.minX - 8 - cw, y: pr.minY, width: cw, height: 28)
        Draw.stroke(cr, t.input, radius: 7)
        Draw.text(cancel, x: cr.minX + 14, midY: cr.midY, font: bf, color: t["muted"])
        els.append(("sheet.connect.cancel", cr))
        if primary != nil { els.append(("sheet.connect.submit", pr)) }
        elements = els
    }
}

// MARK: - Toasts

public final class ToastOverlay: ChromeView {
    public var model: [ToastModel] = [] { didSet { if oldValue != model { needsDisplay = true } } }
    public var statusRect: CGRect = .zero

    public override func draw(_ dirty: NSRect) {
        guard !model.isEmpty else { elements = []; return }
        let t = theme
        var els: [(String, CGRect)] = []
        var y = statusRect.minY - 12
        let f = UITheme.sans(12.5)
        for toast in model.reversed() {
            // long toasts wrap (p10: the old-daemon toast ends with the fix, `mmux host test <host>`)
            // fu-ui: a toast with a button (`Undo`) keeps room for it on the right
            let bf = UITheme.sans(12.5, .semibold)
            let bw = toast.action.map { Draw.width($0.label, bf) + 20 } ?? 0
            let lines = ToastOverlay.wrap(toast.text, font: f, width: ToastOverlay.maxText - (bw > 0 ? bw + 8 : 0))
            let w = min(ToastOverlay.maxText + 44, (lines.map { Draw.width($0, f) }.max() ?? 0) + 44 + (bw > 0 ? bw + 8 : 0))
            let h = 34 + CGFloat(lines.count - 1) * ToastOverlay.lineStep
            let r = CGRect(x: statusRect.maxX - 12 - w, y: y - h, width: w, height: h)
            Draw.popover(r, theme: t, radius: 8)
            let c: NSColor = toast.level == "error" ? t["err"] : toast.level == "warn" ? t["warn"] : t["muted"]
            let top = r.minY + 17
            Draw.dot(c, center: CGPoint(x: r.minX + 14 + 3.5, y: top))
            for (i, l) in lines.enumerated() {
                Draw.text(l, x: r.minX + 30, midY: top + CGFloat(i) * ToastOverlay.lineStep, font: f, color: t["fg"], maxWidth: w - 40 - (bw > 0 ? bw + 8 : 0))
            }
            els.append(("toast:\(toast.id)", r))
            if let a = toast.action {
                // an outlined button, right-aligned on the first line; its element comes after the toast's (wins the hit)
                let br = CGRect(x: r.maxX - 10 - bw, y: top - 12, width: bw, height: 24)
                Draw.stroke(br, t.input, radius: 6)
                Draw.text(a.label, x: br.minX + 10, midY: br.midY, font: bf, color: t["fg"])
                els.append((a.id, br.insetBy(dx: -4, dy: -4)))
            }
            y -= h + 8
        }
        elements = els
    }

    /// Widest text line (the toast is ≤ this + 44 pt wide, 420 pt as before).
    public static let maxText: CGFloat = 376
    static let lineStep: CGFloat = 17
    /// At most this many lines; the last one truncates.
    static let maxLines = 4

    /// Word-wrap `s` into lines no wider than `width` (a word wider than a line stays on its own line and
    /// truncates when drawn). Breaks only at spaces, never inside a `` `…` `` or `'…'` span (a command to
    /// copy, like `` `mmux host test atlas` `` or `mmux relay allow 'atlas -> forge …'`), so it stays on one
    /// line when it fits. An apostrophe inside a word (can't) opens no span.
    public static func wrap(_ s: String, font: NSFont, width: CGFloat) -> [String] {
        var words: [String] = []
        var open: Character?
        for w in s.split(separator: " ", omittingEmptySubsequences: false).map(String.init) {
            if let q = open, let last = words.last {
                words[words.count - 1] = last + " " + w
                if w.last == q { open = nil }
                continue
            }
            words.append(w)
            if let q = w.first, q == "`" || q == "'", w.count == 1 || w.last != q { open = q }
        }
        var lines: [String] = []
        var cur = ""
        for word in words {
            let next = cur.isEmpty ? word : cur + " " + word
            if cur.isEmpty || Draw.width(next, font) <= width { cur = next; continue }
            lines.append(cur)
            cur = word
        }
        lines.append(cur)
        if lines.count > maxLines { lines = Array(lines.prefix(maxLines - 1)) + [lines[(maxLines - 1)...].joined(separator: " ")] }
        return lines
    }
}

// MARK: - Ghost pointer (Z4)

// MARK: - Pane hints (GH #29)

/// `focus pane hints` (⌃S q): core numbers the tab's panes (`PaneModel.hint`); the number is drawn big in the middle
/// of each pane, above terminals and web panes alike (tmux `display-panes`). Pressing it is core's keymap.
public final class PaneHintsOverlay: ChromeView {
    public struct Hint: Equatable {
        public var rect: CGRect
        public var text: String
        public var color: CSS?
    }
    public var hints: [Hint] = [] { didSet { if oldValue != hints { needsDisplay = true } } }

    public override func draw(_ dirty: NSRect) {
        let t = theme
        let f = UITheme.sans(30, .semibold)
        for h in hints {
            let w = max(56, Draw.width(h.text, f) + 28)
            let r = CGRect(x: (h.rect.midX - w / 2).rounded(), y: (h.rect.midY - 28).rounded(), width: w, height: 56)
            Draw.fill(r, t["term"].withAlphaComponent(0.92), radius: 12)
            Draw.stroke(r, h.color.map(CSSColor.parse) ?? t["fg"], radius: 12, width: 2)
            Draw.text(h.text, x: r.midX - Draw.width(h.text, f) / 2, midY: r.midY, font: f, color: t["fg"])
        }
    }
}

public final class GhostOverlay: ChromeView {
    public var model: DrivingModel? { didSet { if oldValue != model { needsDisplay = true; updateRipple() } } }
    /// Animate the ripple (on-screen, reduced motion off).
    public var animates = false
    private var ring: CAShapeLayer?

    func tip() -> CGPoint? {
        guard let p = model?.pointer, p.count == 2 else { return nil }
        return CGPoint(x: p[0], y: p[1])
    }

    func updateRipple() {
        ring?.removeFromSuperlayer(); ring = nil
        guard animates, model?.ripple == true, let p = tip(), let layer else { return }
        let r = CAShapeLayer()
        r.path = CGPath(ellipseIn: CGRect(x: -15, y: -15, width: 30, height: 30), transform: nil)
        r.fillColor = nil
        r.strokeColor = theme.agent.cgColor
        r.lineWidth = 2
        r.position = CGPoint(x: p.x + 1, y: isFlipped ? bounds.height - (p.y + 1) : p.y + 1)
        // layer coordinates are not flipped for layer-backed flipped views: CA uses the view's geometry
        r.position = CGPoint(x: p.x + 1, y: p.y + 1)
        let s = CABasicAnimation(keyPath: "transform.scale"); s.fromValue = 0.3; s.toValue = 1.4
        let o = CAKeyframeAnimation(keyPath: "opacity"); o.values = [0.9, 0, 0]; o.keyTimes = [0, 0.7, 1]
        let g = CAAnimationGroup(); g.animations = [s, o]; g.duration = 1.8; g.repeatCount = .infinity
        r.add(g, forKey: "rip")
        layer.addSublayer(r)
        ring = r
    }

    public override func draw(_ dirty: NSRect) {
        guard let m = model, let p = tip() else { elements = []; return }
        let t = theme
        let fnc = t.agent
        if m.ripple && !animates {
            // static ripple for shots (mid-animation frame)
            Draw.stroke(CGRect(x: p.x + 1 - 12, y: p.y + 1 - 12, width: 24, height: 24), fnc.withAlphaComponent(0.6), radius: 12, width: 2)
        }
        guard let ctx = NSGraphicsContext.current?.cgContext else { return }
        ctx.saveGState()
        ctx.translateBy(x: p.x - 1, y: p.y - 1)
        let path = CGMutablePath()
        path.move(to: CGPoint(x: 1, y: 1)); path.addLine(to: CGPoint(x: 1, y: 17)); path.addLine(to: CGPoint(x: 5.5, y: 13))
        path.addLine(to: CGPoint(x: 8.5, y: 20)); path.addLine(to: CGPoint(x: 11.5, y: 18.7)); path.addLine(to: CGPoint(x: 8.6, y: 12))
        path.addLine(to: CGPoint(x: 14.5, y: 12)); path.closeSubpath()
        ctx.setShadow(offset: CGSize(width: 0, height: -2), blur: 4, color: NSColor(white: 0, alpha: 0.4).cgColor)
        ctx.addPath(path); ctx.setFillColor(fnc.cgColor); ctx.fillPath()
        ctx.setShadow(offset: .zero, blur: 0, color: nil)
        ctx.addPath(path); ctx.setStrokeColor(t["term"].cgColor); ctx.setLineWidth(1.4); ctx.setLineJoin(.round); ctx.strokePath()
        ctx.restoreGState()
        // name tag
        let f = UITheme.sans(11, .medium)
        let tw = Draw.width(m.agent, f) + 14
        let tr = CGRect(x: p.x - 1 + 20, y: p.y - 1 + 18, width: tw, height: 18)
        Draw.fill(tr, fnc, radius: 5)
        Draw.text(m.agent, x: tr.minX + 7, midY: tr.midY, font: f, color: t["term"])
        elements = [("ghost", CGRect(x: p.x - 1, y: p.y - 1, width: tr.maxX - p.x + 1, height: tr.maxY - p.y + 1))]
    }
}
