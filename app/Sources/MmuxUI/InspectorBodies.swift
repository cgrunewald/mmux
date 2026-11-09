// Inspector bodies for wave 7: diff (G8: unified/split, cursor + selection, stage/unstage/discard
// per hunk and file) and the X4 plugin view model (tree, list, table, markdown, form, invalid).
// One layout pass both measures (draw: false) and draws, so element rects always match the pixels.
import AppKit

extension InspectorContentView {
    static let hunkHeadH: CGFloat = 26
    static let fileHeadH: CGFloat = 28

    // MARK: diff

    func isCursor(_ c: InspectorContent, hunk h: DiffHunk) -> Bool {
        guard let cur = c.cursor else { return h.selected == true }
        let hid = h.id.replacingOccurrences(of: "insp.diff.hunk:", with: "")
        return cur == "hunk:\(hid)" || h.selected == true
    }
    func isCursor(_ c: InspectorContent, file f: DiffFile) -> Bool {
        (c.cursor.map { $0 == "file:\(f.path)" } ?? false) || f.selected == true
    }

    /// Text actions (`Stage · Discard`), right-aligned at `right`, muted (§12 text instead of boxes).
    /// Returns the left edge. Element rects are reported whether or not they are drawn.
    @discardableResult
    func diffButtons(_ items: [(String, String?)], right: CGFloat, midY: CGFloat, draw: Bool, visible: Bool,
                     els: inout [(String, CGRect)]) -> CGFloat {
        let t = theme
        let f = UITheme.sans(11.5, .medium)
        let sep = Draw.width(" · ", f)
        var x = right
        let live = items.filter { !($0.1 ?? "").isEmpty }
        for (i, (title, id)) in live.enumerated().reversed() {
            let w = Draw.width(title, f)
            let r = CGRect(x: x - w, y: midY - 9, width: w, height: 18)
            if draw && visible {
                Draw.text(title, x: r.minX, midY: midY, font: f, color: t["muted"])
                if i > 0 { Draw.text(" · ", x: r.minX - sep, midY: midY, font: f, color: t.decor) }
            }
            els.append((id!, r.insetBy(dx: -3, dy: 0)))
            x = r.minX - (i > 0 ? sep : 0)
        }
        return x
    }

    /// Monospace wrap: code is never ellipsized (split and unified both wrap at the column). Breaks after a
    /// space or punctuation when one is in the back half of the line; continuation lines hang at the line's
    /// own indentation so the structure stays readable. Joining the chunks (minus hanging indent) gives `s`.
    static func wrap(_ s: String, width: CGFloat, font: NSFont) -> [String] {
        let cw = max(1, Draw.width("M", font))
        let n = max(8, Int((width / cw).rounded(.down)))
        let chars = Array(s)
        guard chars.count > n else { return [s] }
        // V-r2 N3: continuations hang 2 cells past the line's own indent (never left of it), keeping ≥ 12 cells of room
        let lead = chars.prefix { $0 == " " || $0 == "\t" }.count
        let indent = max(0, min(lead + 2, n - 12))
        let pad = String(repeating: " ", count: indent)
        var out: [String] = []
        var i = 0
        var first = true
        while i < chars.count {
            let room = first ? n : n - indent
            var end = min(chars.count, i + room)
            if end < chars.count {
                // break preference: after a space or comma, then before a `.`, then after `(` / `;` — never inside
                // the indent or an operator (`+=`, `->`), and never on the first third of the line
                let lo = max(i + (first ? lead : 0) + 1, i + room / 3)
                if lo < end {
                    if let k = (lo..<end).last(where: { chars[$0] == " " || chars[$0] == "," }) { end = k + 1 }
                    // path / member boundaries: before `.`, after `::` (never mid-identifier when one exists)
                    else if let k = (lo..<end).last(where: { chars[$0] == "." || ($0 >= 2 && chars[$0 - 1] == ":" && chars[$0 - 2] == ":" && chars[$0] != ":") }) { end = k }
                    else if let k = (lo..<end).last(where: { chars[$0] == "(" || chars[$0] == ";" }) { end = k + 1 }
                }
            }
            out.append((first ? "" : pad) + String(chars[i..<end]))
            i = end; first = false
        }
        return out
    }

    // MARK: markdown documents (text/markdown resources: PR descriptions, READMEs)

    enum MDBlock: Equatable { case heading(Int, String), bullet(String), code(String), para(String), rule }

    /// Block structure: `#`… headings, `-`/`*`/`1.` items, fenced code, `---`, paragraphs (soft-wrapped lines joined).
    static func markdownBlocks(_ src: String) -> [MDBlock] {
        var out: [MDBlock] = []
        var para: [String] = []
        var code: [String]? = nil
        func flush() { if !para.isEmpty { out.append(.para(para.joined(separator: " "))); para = [] } }
        for raw in src.components(separatedBy: "\n") {
            let l = raw.trimmingCharacters(in: .whitespaces)
            if l.hasPrefix("```") {
                if let c = code { out.append(.code(c.joined(separator: "\n"))); code = nil } else { flush(); code = [] }
                continue
            }
            if code != nil { code!.append(raw); continue }
            if l.isEmpty { flush(); continue }
            if let h = l.firstIndex(where: { $0 != "#" }), l.hasPrefix("#"), l[h] == " " {
                flush(); out.append(.heading(l.distance(from: l.startIndex, to: h), String(l[h...]).trimmingCharacters(in: .whitespaces))); continue
            }
            if l == "---" || l == "***" { flush(); out.append(.rule); continue }
            if l.hasPrefix("- ") || l.hasPrefix("* ") { flush(); out.append(.bullet(String(l.dropFirst(2)))); continue }
            if let dot = l.firstIndex(of: "."), l[..<dot].allSatisfy(\.isNumber), !l[..<dot].isEmpty, l[l.index(after: dot)...].hasPrefix(" ") {
                flush(); out.append(.bullet(String(l[...dot]) + " " + l[l.index(dot, offsetBy: 2)...])); continue
            }
            if case .bullet(let b)? = out.last, para.isEmpty, raw.hasPrefix("  ") { out[out.count - 1] = .bullet(b + " " + l); continue }
            para.append(l)
        }
        if let c = code { out.append(.code(c.joined(separator: "\n"))) }
        flush()
        return out
    }

    /// Inline markdown (bold, italic, `code`, links) in `font`/`color`.
    func mdInline(_ s: String, font: NSFont, color: NSColor) -> NSAttributedString {
        let base = (try? NSAttributedString(markdown: s, options: .init(interpretedSyntax: .inlineOnlyPreservingWhitespace))) ?? NSAttributedString(string: s)
        let m = NSMutableAttributedString(attributedString: base)
        let full = NSRange(location: 0, length: m.length)
        m.addAttribute(.foregroundColor, value: color, range: full)
        m.enumerateAttributes(in: full) { a, r, _ in
            var f = font
            if let intent = a[.inlinePresentationIntent] as? UInt {
                let ip = InlinePresentationIntent(rawValue: intent)
                if ip.contains(.code) { f = UITheme.mono(font.pointSize - 1); m.addAttribute(.foregroundColor, value: theme["fn"], range: r) }
                if ip.contains(.stronglyEmphasized) { f = NSFontManager.shared.convert(f, toHaveTrait: .boldFontMask) }
                if ip.contains(.emphasized) { f = NSFontManager.shared.convert(f, toHaveTrait: .italicFontMask) }
            }
            if a[.link] != nil { m.addAttribute(.foregroundColor, value: theme["fn"], range: r); m.removeAttribute(.link, range: r) }
            m.addAttribute(.font, value: f, range: r)
        }
        return m
    }

    /// Lays out (and draws) a markdown document from `y0`; returns the bottom.
    func layoutMarkdown(_ src: String, y y0: CGFloat, draw: Bool) -> CGFloat {
        let t = theme
        let x: CGFloat = 16
        let w = max(40, bounds.width - 32)
        var y = y0 + 4
        func put(_ a: NSAttributedString, x: CGFloat, w: CGFloat) -> CGFloat {
            let h = ceil(a.boundingRect(with: CGSize(width: w, height: 10_000), options: [.usesLineFragmentOrigin, .usesFontLeading]).height)
            if draw { a.draw(with: CGRect(x: x, y: y, width: w, height: h), options: [.usesLineFragmentOrigin, .usesFontLeading]) }
            return h
        }
        var prev: MDBlock? = nil
        for b in InspectorContentView.markdownBlocks(src) {
            switch b {
            case .heading(let lvl, let s):
                if prev != nil { y += lvl <= 1 ? 6 : 12 }
                let f = UITheme.sans(lvl <= 1 ? 15 : lvl == 2 ? 13 : 12.5, .semibold)
                y += put(mdInline(s, font: f, color: t["fg"]), x: x, w: w) + 6
            case .para(let s):
                y += put(mdInline(s, font: UITheme.sans(12.5), color: t["muted"]), x: x, w: w) + 8
            case .bullet(let s):
                let f = UITheme.sans(12.5)
                if draw { Draw.text("•", x: x + 2, midY: y + 8, font: f, color: t["muted"]) }
                y += put(mdInline(s, font: f, color: t["fg"]), x: x + 16, w: w - 16) + 4
            case .code(let s):
                let a = NSAttributedString(string: s, attributes: [.font: InspectorContentView.mono115, .foregroundColor: t["fg"]])
                let h = ceil(a.boundingRect(with: CGSize(width: w - 20, height: 10_000), options: .usesLineFragmentOrigin).height)
                if draw { Draw.fill(CGRect(x: x, y: y, width: w, height: h + 12), t["sel"], radius: 6) }
                y += 6; _ = put(a, x: x + 10, w: w - 20); y += h + 6 + 8
            case .rule:
                if draw { Draw.fill(CGRect(x: x, y: y + 6, width: w, height: 1), t["line"]) }
                y += 13
            }
            prev = b
        }
        return y + 12
    }

    /// Leading spaces every non-blank line shares.
    static func commonIndent(_ lines: [String]) -> Int {
        lines.filter { !$0.trimmingCharacters(in: .whitespaces).isEmpty }.map { $0.prefix { $0 == " " }.count }.min() ?? 0
    }

    static let splitMinCells = 40
    /// Whether both halves of a split diff get ≥ `splitMinCells` code cells at this width.
    static func splitFits(width w: CGFloat, font f: NSFont) -> Bool {
        let half = (w / 2).rounded(.down)
        return max(20, half - splitGutter - 6) >= CGFloat(splitMinCells) * Draw.width("M", f)
    }

    /// Split cell geometry: gutter (line number) then code, each side the same.
    static let splitGutter: CGFloat = 34
    func splitTextWidth(_ cellW: CGFloat) -> CGFloat { max(20, cellW - InspectorContentView.splitGutter - 6) }

    func layoutDiff(_ c: InspectorContent, y y0: CGFloat, draw: Bool, els: inout [(String, CGRect)]) -> CGFloat {
        let t = theme
        var y = y0
        let f = InspectorContentView.mono115
        let lh = InspectorContentView.lineH
        let staged = c.staged == true
        let w = bounds.width
        // V-r3 R6: split needs ≥ 40 code cells per half; narrower (the 380pt inspector) falls back to unified + a hint
        let wantsSplit = c.layout == "split"
        let split = wantsSplit && InspectorContentView.splitFits(width: w, font: f)
        if wantsSplit && !split {
            if draw {
                Draw.text("Split view needs a wider inspector · showing unified", x: 16, midY: y + 10,
                          font: UITheme.sans(11.5), color: t["muted"], maxWidth: w - 32)
            }
            y += 22
        }
        let accent = t.color(c.sub?.color ?? "fn")
        for file in c.diff ?? [] {
            let fh = CGRect(x: 0, y: y, width: w, height: InspectorContentView.fileHeadH)
            let fsel = isCursor(c, file: file)
            if draw && fsel { Draw.fill(CGRect(x: 0, y: fh.minY, width: 2, height: fh.height), accent) }
            // counts stay right-aligned in every state; the file's actions sit left of them when it has the cursor
            var right = w - 16
            if file.del > 0 { right = (draw ? Draw.textRight("−\(file.del)", right: right, midY: fh.midY, font: UITheme.mono(11), color: t["delfg"]) : right - Draw.width("−\(file.del)", UITheme.mono(11))) - 4 }
            if file.add > 0 { right = (draw ? Draw.textRight("+\(file.add)", right: right, midY: fh.midY, font: UITheme.mono(11), color: t["addfg"]) : right - Draw.width("+\(file.add)", UITheme.mono(11))) - 4 }
            let fbtn: [(String, String?)] = staged ? [] : [("Stage", file.stage_id), ("Discard", file.discard_id)]
            let bl = diffButtons(fbtn, right: right - 10, midY: fh.midY, draw: draw, visible: fsel, els: &els)
            if fsel { right = bl }
            if draw {
                let label = file.old_path.map { "\($0) → \(file.path)" } ?? file.path
                Draw.text(label, x: 16, midY: fh.midY, font: UITheme.mono(12), color: t["fg"], maxWidth: max(0, right - 8 - 16))
            }
            els.append((file.id.flatMap { $0.isEmpty ? nil : $0 } ?? "insp.file:\(file.path)", fh))
            y += InspectorContentView.fileHeadH
            for h in file.hunks {
                let y0h = y
                let hcur = isCursor(c, hunk: h)
                let head = CGRect(x: 0, y: y, width: w, height: InspectorContentView.hunkHeadH)
                if draw && hcur { Draw.fill(head, t["sel"]) }
                let hb: [(String, String?)] = staged ? [("Unstage", h.unstage_id)] : [("Stage", h.stage_id), ("Discard", h.discard_id)]
                let hl = diffButtons(hb, right: w - 16, midY: head.midY, draw: draw, visible: hcur, els: &els)
                if draw {
                    Draw.text(h.header, x: 16, midY: head.midY, font: f, color: t["muted"], maxWidth: (hcur ? hl - 8 : w - 16) - 16)
                }
                y += InspectorContentView.hunkHeadH
                if split, let rows = h.rows {
                    let half = (w / 2).rounded()
                    // half-width columns: drop the hunk's common indentation (relative indentation is kept on both sides)
                    let d = InspectorContentView.commonIndent(rows.flatMap { [$0.left?.t, $0.right?.t].compactMap { $0 } })
                    for r in rows {
                        let lw = InspectorContentView.wrap(String((r.left?.t ?? "").dropFirst(d)), width: splitTextWidth(half), font: f)
                        let rw = InspectorContentView.wrap(String((r.right?.t ?? "").dropFirst(d)), width: splitTextWidth(w - half), font: f)
                        let n = max(lw.count, rw.count)
                        if draw {
                            drawSplitCell(r.left, chunks: lw, x: 0, width: half, y: y, rows: n, old: true)
                            drawSplitCell(r.right, chunks: rw, x: half, width: w - half, y: y, rows: n, old: false)
                            Draw.fill(CGRect(x: half, y: y, width: 1, height: CGFloat(n) * lh), t["line"])
                        }
                        y += CGFloat(n) * lh
                    }
                } else {
                    for l in h.lines {
                        let chunks = InspectorContentView.wrap(l.t, width: w - 40 - 16, font: f)
                        let r = CGRect(x: 0, y: y, width: w, height: CGFloat(chunks.count) * lh)
                        if draw {
                            var fg = t["fg"]
                            if l.k == "+" { Draw.fill(r, t["add"]); fg = t["addfg"] }
                            if l.k == "-" { Draw.fill(r, t["del"]); fg = t["delfg"] }
                            // unified: removed rows carry no number (old numbers belong to split view, V-r2 N6)
                            if l.k != "-", let n = l.n ?? l.o { Draw.textRight(String(n), right: 30, midY: r.minY + lh / 2, font: f, color: t["muted"]) }
                            for (i, ch) in chunks.enumerated() {
                                Draw.text(ch, x: 40, midY: r.minY + CGFloat(i) * lh + lh / 2, font: f, color: fg)
                            }
                        }
                        y += r.height
                    }
                }
                let hr = CGRect(x: 0, y: y0h, width: w, height: y - y0h)
                if draw && hcur { Draw.fill(CGRect(x: 0, y: hr.minY, width: 2, height: hr.height), accent) }
                els.append((h.id.hasPrefix("insp.") ? h.id : "insp.hunk:\(h.id)", hr))
            }
            y += 14
        }
        return y
    }

    /// One side of a split row: line number in the left gutter (old side: old numbers), code left-aligned
    /// from the gutter with its own indentation, wrapped over `rows` lines.
    func drawSplitCell(_ l: DiffLine?, chunks: [String], x: CGFloat, width: CGFloat, y: CGFloat, rows: Int, old: Bool) {
        let t = theme
        let lh = InspectorContentView.lineH
        let f = InspectorContentView.mono115
        let r = CGRect(x: x, y: y, width: width, height: CGFloat(rows) * lh)
        guard let l else { Draw.fill(r, t["hover"]); return }  // filler: nothing on this side
        var fg = t["fg"]
        if l.k == "-" { Draw.fill(r, t["del"]); fg = t["delfg"] }
        if l.k == "+" { Draw.fill(r, t["add"]); fg = t["addfg"] }
        let no = old ? (l.o ?? l.n) : l.n
        if let no { Draw.textRight(String(no), right: x + InspectorContentView.splitGutter - 6, midY: y + lh / 2, font: f, color: t["muted"]) }
        for (i, ch) in chunks.enumerated() {
            Draw.text(ch, x: x + InspectorContentView.splitGutter, midY: y + CGFloat(i) * lh + lh / 2, font: f, color: fg)
        }
    }

    // MARK: relay (docs/relay.html; RelayView.swift draws it)

    func layoutRelay(_ c: InspectorContent, y: CGFloat, draw: Bool, els: inout [(String, CGRect)]) -> CGFloat {
        RelayView(model: c.relay ?? RelayModel()).layout(y: y, width: bounds.width, theme: theme, draw: draw, els: &els)
    }

    // MARK: agents (harness/agents/CONTRACTS.md §6; AgentsView.swift draws it)

    func layoutAgents(_ c: InspectorContent, y: CGFloat, draw: Bool, els: inout [(String, CGRect)]) -> CGFloat {
        AgentsView(model: c.agents ?? AgentsViewModel()).layout(y: y, width: bounds.width, theme: theme, draw: draw, els: &els)
    }

    // MARK: apps (harness/apps/CONTRACTS.md §12; AppsView.swift / WebPanel.swift draw them)

    func layoutApps(_ c: InspectorContent, y: CGFloat, draw: Bool, els: inout [(String, CGRect)]) -> CGFloat {
        AppsView(model: c.apps ?? AppsViewModel()).layout(y: y, width: bounds.width, theme: theme, draw: draw, els: &els)
    }

    func layoutAppPanel(_ c: InspectorContent, y: CGFloat, draw: Bool, els: inout [(String, CGRect)]) -> CGFloat {
        // f36: the panel fills the content area edge to edge under the sub-header (like a page); WebPanelView draws it
        let r = CGRect(x: 0, y: y, width: bounds.width, height: max(200, (superview?.bounds.height ?? 600) - y))
        WebPanelView.place(in: self, rect: r)
        if draw, let p = c.app_panel { els.append((p.id, r)) }
        return r.maxY
    }

    // MARK: X4 plugin view model

    static let pRowH: CGFloat = 24

    func formValue(_ fld: PluginBodyModel.Field) -> JSONScalar {
        formValues[fld.key] ?? fld.value ?? .null
    }

    /// Values sent with the form submit (`plugin_action{action, values}`).
    public func formSubmitValues() -> [String: Any] {
        guard let fields = model?.pmodel?.body.fields else { return [:] }
        var o: [String: Any] = [:]
        for fld in fields {
            var v = formValue(fld)
            if fld.input == "number", case .string(let s) = v, let n = Double(s) { v = .number(n) }
            o[fld.key] = v.any
        }
        return o
    }

    func layoutPluginVM(_ m: PluginVM, y y0: CGFloat, draw: Bool, els: inout [(String, CGRect)]) -> CGFloat {
        let t = theme
        var y = y0
        let w = bounds.width
        let rowH = InspectorContentView.pRowH
        // toolbar actions are drawn as text at the right end of the sub-header row (InspectorContentView.draw)
        let b = m.body
        switch b.kind {
        case "tree", "list":
            for r in b.rows ?? [] {
                let rr = CGRect(x: 8, y: y, width: w - 16, height: rowH)
                if draw {
                    var x = 16 + CGFloat(r.depth ?? 0) * 14
                    if b.kind == "tree" {
                        if r.has_children == true {
                            Draw.text(r.expanded == true ? "▾" : "▸", x: x, midY: rr.midY, font: UITheme.sans(13), color: t["muted"])
                        }
                        x += 14
                    }
                    if let ic = r.icon, !ic.isEmpty {
                        if let done = InspectorContentView.checkboxIcon(ic) {
                            // a todo checkbox is a square (○ is the sidebar's "idle" glyph, §12)
                            let box = CGRect(x: x, y: rr.midY - 6, width: 12, height: 12)
                            if done { Draw.fill(box, t["muted"], radius: 3); Draw.text("✓", x: box.minX + 1.5, midY: box.midY, font: UITheme.sans(9, .bold), color: t["insp"]) }
                            else { Draw.stroke(box, t["muted"], radius: 3) }
                        } else {
                            Draw.text(ic, x: x, midY: rr.midY, font: UITheme.sans(12), color: t["muted"])
                        }
                        x += 18
                    }
                    var right = rr.maxX - 8
                    if let bd = r.badge, !bd.isEmpty {
                        right = Draw.textRight(bd, right: right, midY: rr.midY, font: UITheme.mono(11), color: t["muted"]) - 8
                    }
                    let e = Draw.text(r.label ?? "", x: x, midY: rr.midY, font: UITheme.sans(12.5), color: t["fg"], maxWidth: max(0, right - x))
                    if let d = r.description, !d.isEmpty {
                        Draw.text(d, x: e + 8, midY: rr.midY, font: UITheme.sans(12), color: t["muted"], maxWidth: max(0, right - e - 8))
                    }
                }
                els.append((r.id, rr))
                y += rowH
            }
        case "table":
            let cols = b.columns ?? []
            let cw = (w - 32) / CGFloat(max(1, cols.count))
            // symmetric 16pt padding: right-aligned cells end flush with the row rule
            func cell(_ s: String, _ i: Int, _ mid: CGFloat, _ font: NSFont, _ color: NSColor) {
                let x0 = 16 + CGFloat(i) * cw
                switch cols.indices.contains(i) ? cols[i].align ?? "left" : "left" {
                case "right": Draw.textRight(s, right: x0 + cw, midY: mid, font: font, color: color)
                case "center": Draw.text(s, x: x0 + max(0, (cw - Draw.width(s, font)) / 2), midY: mid, font: font, color: color, maxWidth: cw - 8)
                default: Draw.text(s, x: x0, midY: mid, font: font, color: color, maxWidth: cw - 8)
                }
            }
            if draw { for (i, c) in cols.enumerated() { cell(c.title, i, y + 14, UITheme.sans(11.5, .medium), t["muted"]) } }
            y += 28
            for r in b.rows ?? [] {
                let rr = CGRect(x: 16, y: y, width: w - 32, height: rowH)
                if draw {
                    for (i, s) in (r.cells ?? []).enumerated() { cell(s, i, rr.midY, UITheme.sans(12.5), t["fg"]) }
                    Draw.fill(CGRect(x: 16, y: rr.maxY - 1, width: w - 32, height: 1), t["line"])
                }
                els.append((r.id, rr))
                y += rowH
            }
            y += 8
        case "markdown":
            let s = (try? NSAttributedString(markdown: b.text ?? "", options: .init(interpretedSyntax: .inlineOnlyPreservingWhitespace)))
                ?? NSAttributedString(string: b.text ?? "")
            let m = NSMutableAttributedString(attributedString: s)
            m.addAttributes([.foregroundColor: t["text"]], range: NSRange(location: 0, length: m.length))
            InspectorContentView.styleMarkdown(m, theme: t)
            let box = m.boundingRect(with: CGSize(width: w - 32, height: 10_000), options: [.usesLineFragmentOrigin])
            if draw { m.draw(with: CGRect(x: 16, y: y + 4, width: w - 32, height: ceil(box.height) + 4), options: [.usesLineFragmentOrigin]) }
            y += ceil(box.height) + 16
        case "form":
            for fld in b.fields ?? [] {
                let v = formValue(fld)
                if fld.input == "checkbox" {
                    let box = CGRect(x: 16, y: y + 5, width: 14, height: 14)
                    if draw {
                        let on: Bool = { if case .bool(true) = v { return true }; return false }()
                        if on { Draw.fill(box, t["fn"], radius: 3); Draw.text("✓", x: box.minX + 2, midY: box.midY, font: UITheme.sans(10, .bold), color: t["term"]) }
                        else { Draw.stroke(box, t.input, radius: 3) }
                        if formFocus == fld.key { Draw.stroke(box.insetBy(dx: -3, dy: -3), t.color(model?.sub?.color ?? "fn").withAlphaComponent(0.6), radius: 5) }
                        Draw.text(fld.label, x: box.maxX + 8, midY: box.midY, font: UITheme.sans(12.5), color: t["fg"])
                    }
                    els.append((fld.id, CGRect(x: 16, y: y, width: w - 32, height: 24)))
                    y += 30
                    continue
                }
                if draw {
                    let le = Draw.text(fld.label + (fld.required == true ? " *" : ""), x: 16, midY: y + 8, font: UITheme.sans(11.5), color: t["muted"])
                    if formErrors.contains(fld.key) { Draw.text("  required", x: le, midY: y + 8, font: UITheme.sans(11.5), color: t["err"]) }
                }
                y += 18
                if let opts = InspectorContentView.segments(fld) {
                    // small integer range (priority 1–3): a segmented control, not free text
                    let sw: CGFloat = 40
                    let cur = Double(v.display).map { Int($0) }
                    for (i, n) in opts.enumerated() {
                        let r = CGRect(x: 16 + CGFloat(i) * sw, y: y, width: sw, height: 26)
                        if draw {
                            if n == cur { Draw.fill(r, t["sel"], radius: 6); Draw.stroke(r, t.color(model?.sub?.color ?? "fn"), radius: 6) }
                            else { Draw.stroke(r, t.input, radius: 6) }
                            let lw = Draw.width("\(n)", UITheme.sans(12.5))
                            Draw.text("\(n)", x: r.midX - lw / 2, midY: r.midY, font: UITheme.sans(12.5), color: n == cur ? t["fg"] : t["muted"])
                        }
                        els.append(("\(fld.id)=\(n)", r))
                    }
                    let gr = CGRect(x: 16, y: y, width: CGFloat(opts.count) * sw, height: 26)
                    if draw && formFocus == fld.key { Draw.stroke(gr.insetBy(dx: -3, dy: -3), t.color(model?.sub?.color ?? "fn").withAlphaComponent(0.6), radius: 8) }
                    els.append((fld.id, gr))
                    y += 26 + 10
                    continue
                }
                let h: CGFloat = fld.multiline == true ? 60 : 26
                let r = CGRect(x: 16, y: y, width: w - 32, height: h)
                if draw {
                    Draw.fill(r, t["hover"], radius: 6)
                    Draw.stroke(r, formErrors.contains(fld.key) ? t["err"] : formFocus == fld.key ? t.color(model?.sub?.color ?? "fn") : t.input, radius: 6)
                    var shown = v.display
                    if fld.input == "select", let o = fld.options?.first(where: { $0.value == v }) { shown = o.label ?? shown }
                    if shown.isEmpty {
                        if formFocus == fld.key { Draw.fill(CGRect(x: r.minX + 8, y: r.minY + 6, width: 1.5, height: 14), t["fg"]) }
                        Draw.text(fld.placeholder ?? "", x: r.minX + 8, midY: fld.multiline == true ? r.minY + 13 : r.midY, font: UITheme.sans(12.5), color: t["muted"], maxWidth: r.width - 16)
                    } else {
                        let tf = UITheme.sans(12.5)
                        let tmid = fld.multiline == true ? r.minY + 13 : r.midY
                        let focused = formFocus == fld.key
                        if focused && formSelectAll {   // ⌘A: whole value selected
                            Draw.fill(CGRect(x: r.minX + 7, y: tmid - 9, width: min(Draw.width(shown, tf) + 2, r.width - 22), height: 18), t["sel"], radius: 3)
                        }
                        _ = Draw.text(shown, x: r.minX + 8, midY: tmid, font: tf, color: t["fg"], maxWidth: r.width - 24)
                        if focused && !formSelectAll {
                            let ci = min(formCaret ?? shown.count, shown.count)
                            let cx = min(r.minX + 8 + Draw.width(String(shown.prefix(ci)), tf), r.maxX - 16)
                            Draw.fill(CGRect(x: cx + 0.5, y: r.minY + 6, width: 1.5, height: 14), t["fg"])
                        }
                    }
                    if fld.input == "select" { Draw.textRight("⌄", right: r.maxX - 8, midY: r.midY - 2, font: UITheme.sans(12), color: t["muted"]) }
                }
                els.append((fld.id, r))
                y += h + 10
            }
            if b.submit != nil {
                let f = UITheme.sans(12, .medium)
                let title = m.action(b.submit)?.title ?? "Submit"
                let bw = Draw.width(title, f) + 24
                let r = CGRect(x: 16, y: y + 2, width: bw, height: 26)
                if draw {
                    Draw.fill(r, t.color(model?.sub?.color ?? "fn"), radius: 7)
                    Draw.text(title, x: r.minX + 12, midY: r.midY, font: f, color: CSSColor.parse("#1a1b22"))
                }
                // reported under its action id (`plugin.act:<n>`, ctl click --el); RootView submits it with the
                // values and tells core the hit was `plugin.form.submit` so the action doesn't run twice
                els.append((b.submit ?? InspectorContentView.formSubmitId, r))
                y += 40
            }
        default: // invalid: a quiet two-line state with a way out (red only on the glyph)
            let msg = InspectorContentView.friendlyInvalid(b.message ?? "")
            if draw {
                Draw.text("⚠", x: 16, midY: y + 12, font: UITheme.sans(11), color: t["err"])
                Draw.text("\(m.plugin) can't show this view", x: 34, midY: y + 12, font: UITheme.sans(12.5, .medium), color: t["fg"], maxWidth: w - 50)
            }
            let para = NSMutableParagraphStyle(); para.lineBreakMode = .byWordWrapping
            let at = NSAttributedString(string: msg, attributes: [.font: UITheme.sans(12), .foregroundColor: t["muted"], .paragraphStyle: para])
            let box = at.boundingRect(with: CGSize(width: w - 50, height: 200), options: [.usesLineFragmentOrigin])
            if draw { at.draw(with: CGRect(x: 34, y: y + 22, width: w - 50, height: ceil(box.height) + 2), options: [.usesLineFragmentOrigin]) }
            y += 22 + ceil(box.height) + 10
            var x: CGFloat = 34
            let af = UITheme.sans(12, .medium)
            for (i, (title, id)) in [("Open plugin.toml", "plugin.open_manifest"), ("Reload", "plugin.reload")].enumerated() {
                if i > 0 { x = draw ? Draw.text(" · ", x: x, midY: y + 10, font: af, color: t.decor) : x + Draw.width(" · ", af) }
                let tw = Draw.width(title, af)
                if draw { Draw.text(title, x: x, midY: y + 10, font: af, color: t.readable(t.color(model?.sub?.color ?? "fn"), on: t["insp"])) }   // fu-ui: ≥ 4.5:1
                els.append((id, CGRect(x: x - 3, y: y, width: tw + 6, height: 20)))
                x += tw
            }
            y += 30
        }
        return y
    }

    public static let formSubmitId = "plugin.form.submit"

    /// `○`/`●`/`✓` icons on a todo-like row → checkbox state (nil = a plain icon).
    static func checkboxIcon(_ ic: String) -> Bool? {
        switch ic { case "○", "◯", "☐": return false; case "●", "✓", "☑", "✔": return true; default: return nil }
    }

    /// A number field with a small integer range (or none given, a 1…3 priority) → segment values.
    static func segments(_ f: PluginBodyModel.Field) -> [Int]? {
        guard f.input == "number" else { return nil }
        let lo = Int(f.min ?? 1), hi = Int(f.max ?? 3)
        if f.min == nil && f.max == nil && !f.key.lowercased().hasPrefix("pri") { return nil }
        guard hi >= lo, hi - lo <= 5 else { return nil }
        return Array(lo...hi)
    }

    /// Core's lint message (``unknown view kind `chart` (tree|list|table|markdown|form)``) as a sentence.
    static func friendlyInvalid(_ m: String) -> String {
        var s = m
        if let open = s.range(of: " ("), s.hasSuffix(")"), s[open.upperBound...].contains("|") {
            let kinds = s[open.upperBound..<s.index(before: s.endIndex)].split(separator: "|").joined(separator: ", ")
            s = String(s[..<open.lowerBound]) + ". Supported: \(kinds)."
        }
        s = s.replacingOccurrences(of: "`", with: "\"")
        if let f = s.first { s = f.uppercased() + s.dropFirst() }
        return s
    }

    /// Markdown inline intents → fonts (bold, italic, code) at the inspector's sizes.
    static func styleMarkdown(_ m: NSMutableAttributedString, theme t: UITheme) {
        let all = NSRange(location: 0, length: m.length)
        m.addAttribute(.font, value: UITheme.sans(12.5), range: all)
        m.enumerateAttribute(.inlinePresentationIntent, in: all) { v, r, _ in
            guard let raw = (v as? NSNumber)?.uintValue else { return }
            let i = InlinePresentationIntent(rawValue: raw)
            var f = UITheme.sans(12.5, i.contains(.stronglyEmphasized) ? .semibold : .regular)
            if i.contains(.code) {
                f = UITheme.mono(11.5)
                m.addAttribute(.backgroundColor, value: t["hover"], range: r)
            }
            if i.contains(.emphasized) { f = NSFontManager.shared.convert(f, toHaveTrait: .italicFontMask) }
            m.addAttribute(.font, value: f, range: r)
        }
    }
}
