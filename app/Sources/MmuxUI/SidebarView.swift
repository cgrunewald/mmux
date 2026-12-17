// A7 Sidebar (herdr-style): workspaces › sessions (status glyph, name + branch, machine dots),
// hosts with latency at the bottom. G5: when core sends `tree` rows they are drawn instead.
import AppKit

extension SessionRowModel {
    var hasSecondLine: Bool {
        [branch, detail, attention, AgentBadges.text(agents)].contains { !($0 ?? "").isEmpty }
    }

    /// GH #3: an app panel open as a web pane (core's `kind: web` row; id `sidebar.session:web/<pane>`).
    /// Drawn like a session: the panel title, the app's `[ui] status` text as the second line, the health dot
    /// (◆ + the health word in the meaning colour when the app needs the user). Click = focus the pane (core).
    var isWebPane: Bool { id.hasPrefix("sidebar.session:web/") }

    func sidebarTitle(soleSessionOf workspace: String?) -> String {
        guard name == workspace, let host = host_dots.first?.name, !host.isEmpty else { return name }
        return host == name ? "@\(host)" : host
    }
}

public final class SidebarView: ChromeView {
    public var model: SidebarModel? { didSet { if oldValue != model { needsDisplay = true } } }
    /// Offscreen windows have no system title bar; draw the traffic lights so shots match the window.
    public var drawsTrafficLights = false
    /// Pulse phase 0…1 for running glyphs (driven by RootView's animator; 0 = full opacity).
    public var pulse: CGFloat = 0 { didSet { if oldValue != pulse { needsDisplay = true } } }

    var scroll: SidebarScrollModel? { didSet { if oldValue != scroll { needsDisplay = true } } }

    /// Report only the clickable part of each row to core and ctl.
    static func clipped(_ row: CGRect, to viewport: CGRect) -> CGRect? {
        let hit = row.intersection(viewport)
        return hit.isEmpty ? nil : hit
    }

    static let lightsH: CGFloat = 44
    static let wsHeadH: CGFloat = 27
    static let rowH: CGFloat = 42
    /// GH #27: one nested app panel line under its session's row (core `metrics::SIDEBAR_PANEL_H`).
    static let panelH: CGFloat = 20
    static let hostH: CGFloat = 23.5
    static func hostHeight(_ h: HostRowModel) -> CGFloat {
        h.latency?.hasPrefix("no daemon build for ") == true ? 40 : hostH
    }
    /// Agent badges drawn by the last pass (`sidebar.agents:<host>/<session>`), reported with the rows.
    var agentEls: [(String, CGRect)] = []

    public override func draw(_ dirty: NSRect) {
        let t = theme
        Draw.fill(bounds, t["term"])
        Draw.fill(bounds, t["side"])
        Draw.fill(CGRect(x: bounds.width - 1, y: 0, width: 1, height: bounds.height), t["line"])
        if drawsTrafficLights {
            for (i, c) in ["#ff5f57", "#febc2e", "#28c840"].enumerated() {
                Draw.dot(CSSColor.parse(c), center: CGPoint(x: 22 + CGFloat(i) * 20, y: 22), d: 12)
            }
        }
        guard let m = model else { elements = []; return }
        var els: [(String, CGRect)] = [("sidebar", bounds)]
        agentEls = []
        let right = bounds.width - 16
        let top = SidebarView.lightsH + 6
        var y = top - (scroll?.offset ?? 0)
        let footH = 18 + m.hosts.reduce(CGFloat.zero) { $0 + Self.hostHeight($1) }
        let fy = scroll?.footer_top ?? (bounds.height - footH)
        let list = CGRect(x: 0, y: top, width: bounds.width, height: max(0, fy - top))
        NSGraphicsContext.saveGraphicsState()
        NSBezierPath(rect: list).addClip()

        if let tree = m.tree, !tree.isEmpty {
            for r in tree {
                let rr = CGRect(x: 8, y: y, width: bounds.width - 16, height: 30)
                if r.active == true { Draw.fill(rr, t["sel"], radius: 6) }
                let x = 16 + CGFloat(r.depth) * 14
                var tx = x
                if let g = r.glyph {
                    Draw.text(g, x: x, midY: rr.midY, font: UITheme.sans(10), color: r.color.map(CSSColor.parse) ?? t["muted"])
                    tx += 18
                }
                let end = Draw.text(r.title, x: tx, midY: rr.midY, font: UITheme.sans(12.5, r.depth == 0 ? .semibold : .regular),
                                    color: r.depth == 0 ? t["muted"] : t["fg"], maxWidth: right - tx - 30)
                if let s = r.subtitle {
                    Draw.text(s, x: end + 6, midY: rr.midY, font: UITheme.mono(11), color: t["muted"], maxWidth: max(0, right - end - 40))
                }
                if let b = r.badge { Draw.textRight(b, right: right, midY: rr.midY, font: UITheme.mono(11), color: t["muted"]) }
                els.append((r.id, rr))
                y += 30
            }
        } else {
            for ws in m.workspaces {
                let head = CGRect(x: 8, y: y, width: bounds.width - 16, height: SidebarView.wsHeadH)
                if ws.name == ws.index {
                    // unnamed: the number once ("Workspace 1"), not "1  1"
                    Draw.text("Workspace \(ws.index)", x: 16, midY: head.midY, font: UITheme.sans(12, .semibold),
                              color: ws.active ? t["fg"] : t["muted"], maxWidth: right - 16 - 40)
                } else {
                    Draw.text(ws.index, x: 16, midY: head.midY, font: UITheme.mono(11, .medium), color: t["muted"])
                    Draw.text(ws.name, x: 36, midY: head.midY, font: UITheme.sans(12, .semibold),
                              color: ws.active ? t["fg"] : t["muted"], maxWidth: right - 36 - 40)
                }
                if let c = ws.color { Draw.dot(CSSColor.parse(c), center: CGPoint(x: right - 3.5, y: head.midY), d: 7) }
                els.append((ws.id, head))
                y += SidebarView.wsHeadH
                let rows = m.sessions.filter { $0.workspace == ws.id || ($0.workspace == nil && ws.active) }
                for r in rows {
                    let rr = CGRect(x: 8, y: y, width: bounds.width - 16, height: r.hasSecondLine ? SidebarView.rowH : 24)
                    let panels = r.panels ?? []
                    // GH #27: the session's app panels are part of it: the selection covers them too
                    let block = CGRect(x: rr.minX, y: rr.minY, width: rr.width, height: rr.height + CGFloat(panels.count) * Self.panelH)
                    // a web pane row doesn't count: a workspace's one session still reads as its machine
                    let sole = rows.filter { !$0.isWebPane }.count == 1 ? ws.name : nil
                    drawSession(r, in: rr, title: r.sidebarTitle(soleSessionOf: sole), selection: block)
                    els.append((r.id, rr))
                    els += agentEls; agentEls = []
                    y += rr.height
                    for p in panels {
                        let pr = CGRect(x: rr.minX, y: y, width: rr.width, height: Self.panelH)
                        drawPanel(p, in: pr)
                        els.append((p.id, pr))
                        y += pr.height
                    }
                }
                y += 6
            }
        }

        NSGraphicsContext.restoreGraphicsState()
        els = els.compactMap { id, rect in
            if id == "sidebar" { return (id, rect) }
            return Self.clipped(rect, to: list).map { (id, $0) }
        }

        let footer = CGRect(x: 0, y: fy, width: bounds.width, height: max(0, bounds.height - fy))
        NSGraphicsContext.saveGraphicsState()
        NSBezierPath(rect: footer).addClip()
        Draw.fill(CGRect(x: 0, y: fy, width: bounds.width - 1, height: 1), t["line"])
        var hy = fy + 10 - (scroll?.host_offset ?? 0)
        for h in m.hosts {
            let hr = CGRect(x: 8, y: hy, width: bounds.width - 16, height: Self.hostHeight(h))
            // light surfaces: a pale machine colour at 50% vanishes, so dim less there (#27)
            let alpha: CGFloat = h.dim == true ? (t.isLight ? 0.7 : 0.5) : 1
            let twoLines = hr.height > Self.hostH
            let nameY = twoLines ? hr.minY + 11 : hr.midY
            Draw.dot(CSSColor.parse(h.color).withAlphaComponent(alpha), center: CGPoint(x: 19.5, y: nameY))
            let ne = Draw.text(h.name, x: 31, midY: nameY, font: UITheme.sans(12), color: t["muted"].withAlphaComponent(alpha), maxWidth: right - 31)
            if twoLines, let note = h.latency {
                Draw.text(note, x: 31, midY: hr.maxY - 11, font: UITheme.sans(11), color: t["muted"], maxWidth: right - 31)
            } else if let l = h.latency {
                // QA-r2 N10: the detail yields to the name on narrow sidebars (truncated, then dropped) — never overprints
                let lf = UITheme.mono(11)
                let lc = t.color(h.latency_color ?? "muted").withAlphaComponent(alpha)
                let avail = right - ne - 10
                if Draw.width(l, lf) <= avail { Draw.textRight(l, right: right, midY: hr.midY, font: lf, color: lc) }
                else if avail >= 28 { Draw.text(l, x: right - avail, midY: hr.midY, font: lf, color: lc, maxWidth: avail) }
            }
            if let hit = Self.clipped(hr, to: footer) { els.append((h.id, hit)) }
            hy += hr.height
        }
        NSGraphicsContext.restoreGraphicsState()
        elements = els
    }

    /// GH #27: an app panel nested under its session's row: one quiet indented line, a small health glyph,
    /// the panel title (full colour while it is the focused pane) and the app's status text (attention first,
    /// in the meaning colour). Click = focus that mount (its own id `sidebar.session:web/<pane>`).
    func drawPanel(_ p: SessionRowModel, in pr: CGRect) {
        let t = theme
        let mid = pr.midY
        let gc = p.status_color.map { t.color($0) } ?? t["muted"]
        Draw.text(p.glyph, x: 37, midY: mid, font: UITheme.sans(8), color: gc)
        let tx: CGFloat = 48
        let right = pr.maxX - 8
        let end = Draw.text(p.name, x: tx, midY: mid, font: UITheme.sans(12), color: p.active ? t["fg"] : t["muted"], maxWidth: right - tx)
        let mf = UITheme.mono(10.5)
        let avail = right - end - 6
        guard avail >= 24 else { return }
        if let a = p.attention, !a.isEmpty {
            Draw.text(a, x: end + 6, midY: mid, font: mf, color: p.status_color.map { t.color($0) } ?? t["warn"], maxWidth: avail)
        } else if let d = p.detail, !d.isEmpty, d != p.name {
            Draw.text(d, x: end + 6, midY: mid, font: mf, color: t.decor, maxWidth: avail)
        }
    }

    func drawSession(_ r: SessionRowModel, in rr: CGRect, title: String, selection: CGRect? = nil) {
        let t = theme
        if r.active { Draw.fill(selection ?? rr, t["sel"], radius: 6) }
        let mid = rr.midY
        var gc = r.status_color.map { t.color($0) } ?? (r.pulse ? t["muted"] : t["muted"])
        if r.pulse { gc = gc.withAlphaComponent(1 - 0.65 * pulse) }
        if let k = r.key_hint {
            // GH #29: the prefix is pending: the key that selects the row, in place of the status glyph
            let kf = UITheme.mono(10.5, .semibold)
            let kw = max(15, Draw.width(k, kf) + 8)
            let kr = CGRect(x: (19.5 - kw / 2).rounded(), y: (mid - 8).rounded(), width: kw, height: 16)
            Draw.fill(kr, t["fg"], radius: 4)
            Draw.text(k, x: kr.midX - Draw.width(k, kf) / 2, midY: mid, font: kf, color: t["side"])
        } else {
            let gf = UITheme.sans(10)
            let gw = Draw.width(r.glyph, gf)
            Draw.text(r.glyph, x: 19.5 - gw / 2, midY: mid, font: gf, color: gc)
        }
        let tx: CGFloat = 36
        let dotsW = CGFloat(r.host_dots.count) * 10 - 3
        let nameW = rr.maxX - 8 - dotsW - 8 - tx
        Draw.text(title, x: tx, midY: r.hasSecondLine ? mid - 8 : mid, font: UITheme.sans(13, .medium), color: t["fg"], maxWidth: nameW)
        // agents badge (`◆1 ●2`): right of the second line, left of the machine dots; the branch yields to it
        let badgeW = AgentBadges.sessionWidth(r.agents, theme: t)
        let maxW = badgeW > 0 ? max(0, nameW - badgeW - 10) : nameW
        if let br = AgentBadges.drawSession(r.agents, right: tx + nameW, midY: mid + 8.5, theme: t, pulse: pulse) {
            agentEls.append(("sidebar.agents:\(r.host_dots.first?.name ?? "")/\(r.name)", br))
        }
        var sub = r.branch ?? ""
        if let d = r.detail, !d.isEmpty { sub = sub.isEmpty ? d : "\(sub) · \(d)" }
        let mf = UITheme.mono(11)
        if let a = r.attention, !a.isEmpty {
            // V-r2 N1: attention first in the status colour, then the branch muted (dropped first when narrow)
            // core's detail already carries it (`needs input · feat/keymap`): keep only the other parts
            sub = sub.components(separatedBy: " · ").filter { $0 != a }.joined(separator: " · ")
            let ac = r.status_color.map { t.color($0) } ?? t["warn"]
            let ae = Draw.text(a, x: tx, midY: mid + 8.5, font: mf, color: ac, maxWidth: maxW)
            if !sub.isEmpty, ae + Draw.width(" · ", mf) + 24 < tx + maxW {
                Draw.text(" · " + sub, x: ae, midY: mid + 8.5, font: mf, color: t.decor, maxWidth: tx + maxW - ae)
            }
        } else {
            // attention ("needs input") outranks the branch: drop the branch before truncating it
            if Draw.width(sub, mf) > maxW, let sep = sub.range(of: " · ", options: .backwards), r.glyph == "◆" || r.status == "waiting" {
                sub = String(sub[sep.upperBound...])
            }
            Draw.text(sub, x: tx, midY: mid + 8.5, font: mf, color: t["muted"], maxWidth: maxW)
        }
        var dx = rr.maxX - 8 - dotsW
        for d in r.host_dots {
            Draw.dot(CSSColor.parse(d.color), center: CGPoint(x: dx + 3.5, y: mid))
            dx += 10
        }
    }
}
