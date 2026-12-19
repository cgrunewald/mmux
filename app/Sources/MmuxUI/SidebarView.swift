// A7 Sidebar (herdr-style): workspaces › sessions (status glyph, name + branch, machine dots),
// hosts with latency at the bottom. G5: when core sends `tree` rows they are drawn instead.
// GH #28: the bottom is a tabbed footer (core `SidebarFoot`): Agents (default: every agent session, where it is)
// and Hosts; core sizes it (`sidebar_scroll.footer_top`), its divider (`sidebar.foot.divider`) drags in core.
//
//   ─────────────────────────────  sidebar.foot.divider (±3 pt)
//   Agents ◆1 ●3   Hosts 11        sidebar.foot.tab:agents|hosts
//   ◆ fix PR #3046064          1m  sidebar.foot.agent:<host>/<pane>   glyph · title · time in state
//     [1] hero · ●                 workspace chip · session · host dot · app chip (blocked: the note)
import AppKit

extension SessionRowModel {
    var hasSecondLine: Bool {
        [branch, detail, attention, AgentBadges.text(agents)].contains { !($0 ?? "").isEmpty }
    }

    /// GH #3: an app panel open as a web pane (core's `kind: web` row; id `sidebar.session:web/<pane>`).
    /// Drawn like a session: the panel title, the app's `[ui] status` text as the second line, the health dot
    /// (◆ + the health word in the meaning colour when the app needs the user). Click = focus the pane (core).
    var isWebPane: Bool { id.hasPrefix("sidebar.session:web/") }

    /// An app's own session (`app:<app>[/<role>]`: the agents it started) reads as `<app> agents`, not its key.
    static func displayName(_ name: String) -> String {
        guard name.hasPrefix("app:") else { return name }
        let app = name.dropFirst(4).split(separator: "/").first.map(String.init) ?? ""
        return app.isEmpty ? name : "\(app) agents"
    }

    func sidebarTitle(soleSessionOf workspace: String?) -> String {
        if name.hasPrefix("app:") { return Self.displayName(name) }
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
    /// GH #34: a workspace header (a section label) and the gap between workspaces (core: `metrics::SIDEBAR_WS_HEAD_H`,
    /// `SIDEBAR_GROUP_GAP`): tight to its own rows, apart from the next group.
    static let wsHeadH: CGFloat = 22
    static let groupGap: CGFloat = 12
    /// GH #34: session rows sit this far right of the header column (glyph, title, nested panels).
    static let rowIndent: CGFloat = 6
    static let rowH: CGFloat = 42
    /// GH #27: one nested app panel line under its session's row (core `metrics::SIDEBAR_PANEL_H`).
    static let panelH: CGFloat = 20
    static let hostH: CGFloat = 23.5
    /// GH #28: core `metrics::SIDEBAR_FOOT_TABS_H` / `SIDEBAR_AGENT_H` / `SIDEBAR_FOOT_EMPTY_H`.
    static let footTabsH: CGFloat = 26
    static let agentH: CGFloat = 38
    static let footEmptyH: CGFloat = 30
    /// GH #28: machine colours by host name (`ViewModelUI.host_colors`) for the Agents rows' host dots.
    var hostColors: [String: CSS] = [:] { didSet { if oldValue != hostColors { needsDisplay = true } } }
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
        let hostsH = 18 + m.hosts.reduce(CGFloat.zero) { $0 + Self.hostHeight($1) }
        let footH = m.foot == nil ? hostsH : Self.footTabsH + (m.foot?.tab == "hosts" ? hostsH : Self.agentsBodyH(m.foot))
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
            for (wi, ws) in m.workspaces.enumerated() {
                // GH #34: the header is a section label (index chip in the workspace colour, the name in small caps),
                // a hairline above every group but the first, and a rail in the workspace colour down the group
                let groupTop = y
                let head = CGRect(x: 8, y: y, width: bounds.width - 16, height: SidebarView.wsHeadH)
                if wi > 0 { Draw.fill(CGRect(x: 16, y: (head.minY - Self.groupGap / 2).rounded(), width: right - 16, height: 1), t["line"]) }
                let wc = ws.color.map { CSSColor.parse($0) }
                let ink = ws.active ? t["fg"] : t["muted"]
                let idxF = UITheme.mono(10.5, .semibold)
                let chip = CGRect(x: 12, y: (head.midY - 8).rounded(), width: max(18, Draw.width(ws.index, idxF) + 8), height: 16)
                Draw.fill(chip, (wc ?? t["muted"]).withAlphaComponent(Self.chipAlpha(ws.color)), radius: 4)
                // the index in full ink on any chip (muted on a tinted chip can fall below AA); the name carries active/inactive
                Draw.text(ws.index, x: chip.midX - Draw.width(ws.index, idxF) / 2, midY: head.midY, font: idxF, color: t["fg"])
                // unnamed: "WORKSPACE" beside its number, not "1  1" or "WORKSPACE 1" beside a 1
                let label = (ws.name == ws.index ? "Workspace" : ws.name).uppercased()
                Draw.text(label, x: chip.maxX + 8, midY: head.midY, font: UITheme.sans(10.5, .semibold), color: ink,
                          maxWidth: right - chip.maxX - 8, kern: 0.8)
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
                    drawSession(r, in: rr, title: r.sidebarTitle(soleSessionOf: sole), selection: block, workspaceColor: ws.color)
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
                if let wc, y - groupTop > 8 {
                    Draw.fill(CGRect(x: 3, y: groupTop + 4, width: 2, height: y - groupTop - 4), wc.withAlphaComponent(0.7), radius: 1)
                }
                y += Self.groupGap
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
        // GH #28: the tab strip, then the shown tab's body (scrolled by core's `host_offset`)
        var body = footer
        if let foot = m.foot {
            els.append(("sidebar.foot.divider", CGRect(x: 0, y: fy - 3, width: bounds.width, height: 6)))
            els += drawFootTabs(foot, y: fy)
            body = CGRect(x: 0, y: fy + Self.footTabsH, width: bounds.width, height: max(0, bounds.height - fy - Self.footTabsH))
            NSBezierPath(rect: body).addClip()
        }
        if let foot = m.foot, foot.tab != "hosts" {
            els += drawAgents(foot, top: body.minY - (scroll?.host_offset ?? 0), clip: body)
        } else {
            els += drawHosts(m.hosts, top: body.minY + 10 - (scroll?.host_offset ?? 0), clip: body)
        }
        NSGraphicsContext.restoreGraphicsState()
        elements = els
    }

    /// GH #28: the Agents body's height (core `SidebarFoot::body_h`).
    static func agentsBodyH(_ f: SidebarFootModel?) -> CGFloat {
        let n = f?.agents?.count ?? 0
        return n == 0 ? footEmptyH : 8 + CGFloat(n) * agentH
    }

    /// GH #28: `Agents ◆1 ●3   Hosts 11`: the active tab in the foreground with a short underline; the agents count in
    /// the top state's colour (warn while one needs you).
    func drawFootTabs(_ foot: SidebarFootModel, y fy: CGFloat) -> [(String, CGRect)] {
        let t = theme
        var els: [(String, CGRect)] = []
        var x: CGFloat = 16
        let lf = UITheme.sans(11.5, .semibold), cf = UITheme.mono(10.5)
        for tab in foot.tabs {
            let on = tab.active
            let count = tab.count ?? ""
            let w = Draw.width(tab.label, lf) + (count.isEmpty ? 0 : 5 + Draw.width(count, cf))
            let r = CGRect(x: x - 6, y: fy + 1, width: w + 12, height: Self.footTabsH - 1)
            let e = Draw.text(tab.label, x: x, midY: r.midY, font: lf, color: on ? t["fg"] : t["muted"])
            if !count.isEmpty {
                let cc = tab.count_state.map { t[AgentBadges.token($0)] } ?? t["muted"]
                Draw.text(count, x: e + 5, midY: r.midY, font: cf, color: on ? cc : cc.withAlphaComponent(0.8))
            }
            if on { Draw.fill(CGRect(x: x, y: r.maxY - 3, width: w, height: 2), t["fg"], radius: 1) }
            els.append((tab.id, r))
            x = r.maxX + 8
        }
        return els
    }

    /// GH #28: one row per agent session (core's order: blocked, working, done, idle). Line 1: the state glyph
    /// (pulsing while working), the title, the time in state; line 2: where it is (workspace chip, session, host
    /// dot, the app's chip), or for a blocked agent what it waits for. The human-mode chip sits by the time.
    func drawAgents(_ foot: SidebarFootModel, top: CGFloat, clip: CGRect) -> [(String, CGRect)] {
        let t = theme
        var els: [(String, CGRect)] = []
        let right = bounds.width - 16
        let rows = foot.agents ?? []
        if rows.isEmpty {
            let r = CGRect(x: 8, y: top, width: bounds.width - 16, height: Self.footEmptyH)
            Draw.text(foot.empty ?? "No agents running", x: 16, midY: r.midY, font: UITheme.sans(12), color: t["muted"], maxWidth: right - 16)
            if let hit = Self.clipped(r, to: clip) { els.append(("sidebar.foot.empty", hit)) }
            return els
        }
        var y = top + 4
        for r in rows {
            let rr = CGRect(x: 8, y: y, width: bounds.width - 16, height: Self.agentH)
            y += Self.agentH
            guard rr.intersects(clip) else { continue }
            if foot.focused == true, foot.selected == r.id { Draw.fill(rr, t["sel"], radius: 6) }
            let st = r.state ?? "idle"
            let blocked = st == "blocked"
            let mid1 = rr.minY + 12, mid2 = rr.minY + 28
            var gc = t[AgentBadges.token(st)]
            if st == "working" { gc = gc.withAlphaComponent(1 - 0.65 * pulse) }
            let g = r.glyph.flatMap { $0.isEmpty ? nil : $0 } ?? AgentsView.glyph(st)
            let gf = UITheme.sans(10)
            Draw.text(g, x: 19.5 - Draw.width(g, gf) / 2, midY: mid1, font: gf, color: gc)
            // right: time in state, then (taken over) the human-mode chip
            var tr = right
            let age = AgentsView.liveAge(r)
            if !age.isEmpty { tr = Draw.textRight(age, right: right, midY: mid1, font: UITheme.mono(11), color: t["muted"]) - 6 }
            if r.agent_session?.human != nil {
                let hf = UITheme.sans(10.5, .medium)
                let hw = Draw.width("you", hf) + 14
                let hr = CGRect(x: tr - hw, y: mid1 - 7, width: hw, height: 14)
                Draw.fill(hr, t["warn"].withAlphaComponent(t.isLight ? 0.14 : 0.18), radius: 7)
                Draw.text("you", x: hr.minX + 7, midY: mid1, font: hf, color: t["warn"])
                tr = hr.minX - 6
            }
            let title = r.title.flatMap { $0.isEmpty ? nil : $0 } ?? r.label ?? r.key ?? ""
            Draw.text(title, x: 36, midY: mid1, font: UITheme.sans(12.5, blocked ? .semibold : .medium),
                      color: st == "idle" ? t["muted"] : t["fg"], maxWidth: max(0, tr - 36))
            // line 2
            var x: CGFloat = 36
            let sf = UITheme.sans(11), mf = UITheme.mono(10.5)
            if blocked, let n = r.note, !n.isEmpty {
                Draw.text(n, x: x, midY: mid2, font: mf, color: t["warn"], maxWidth: right - x)
            } else {
                if let w = r.workspace {
                    let wc = w.color.map { t.color($0) }
                    let cf = UITheme.mono(10, .semibold)
                    let cw = max(14, Draw.width(w.index, cf) + 7)
                    let cr = CGRect(x: x, y: mid2 - 7, width: cw, height: 14)
                    Draw.fill(cr, (wc ?? t["muted"]).withAlphaComponent(t.isLight ? 0.16 : 0.22), radius: 3)
                    Draw.text(w.index, x: cr.midX - Draw.width(w.index, cf) / 2, midY: mid2, font: cf, color: wc ?? t["fg"])
                    x = cr.maxX + 6
                } else if r.attach != nil {
                    // no pane on this Mac: opening it attaches the session
                    x = Draw.text("↗", x: x, midY: mid2, font: sf, color: t["muted"]) + 5
                }
                // the app's own session is said by its app chip (`· projects`): not `app:projects` as well
                if let s = r.session, !s.isEmpty, !(s.hasPrefix("app:") && r.app_chip?.isEmpty == false) {
                    x = Draw.text(s, x: x, midY: mid2, font: sf, color: t["muted"], maxWidth: max(0, min(right - x, 110)))
                }
                if let mname = r.machine ?? r.host, !mname.isEmpty, x + 12 < right {
                    Draw.dot(t.color(hostColors[mname] ?? "muted"), center: CGPoint(x: x + 8, y: mid2), d: 6)
                    x += 15
                }
                if let a = r.app_chip, !a.isEmpty, x + 30 < right {
                    x = Draw.text("· ", x: x, midY: mid2, font: sf, color: t.decor)
                    Draw.text(a, x: x, midY: mid2, font: mf, color: t["fn"], maxWidth: max(0, right - x))
                }
            }
            if let hit = Self.clipped(rr, to: clip) { els.append((r.id, hit)) }
        }
        return els
    }

    /// The hosts list (the footer's Hosts tab; the whole footer for an older core).
    func drawHosts(_ hosts: [HostRowModel], top: CGFloat, clip footer: CGRect) -> [(String, CGRect)] {
        let t = theme
        let right = bounds.width - 16
        var els: [(String, CGRect)] = []
        var hy = top
        for h in hosts {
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
        return els
    }

    /// GH #27: an app panel nested under its session's row: one quiet indented line, a small health glyph,
    /// the panel title (full colour while it is the focused pane) and the app's status text (attention first,
    /// in the meaning colour). Click = focus that mount (its own id `sidebar.session:web/<pane>`).
    /// GH #34: how strongly a workspace header's index chip is tinted: its colour, or `muted` when it has none.
    static func chipAlpha(_ color: CSS?) -> CGFloat { color == nil ? 0.14 : 0.24 }

    /// GH #34: the machine dots a session row draws: none when its one dot is the workspace's own colour (the rail says it).
    static func rowDots(_ dots: [Dot], workspaceColor: String?) -> [Dot] {
        guard dots.count == 1, let w = workspaceColor, dots[0].color.caseInsensitiveCompare(w) == .orderedSame else { return dots }
        return []
    }

    func drawPanel(_ p: SessionRowModel, in pr: CGRect) {
        let t = theme
        let mid = pr.midY
        let gc = p.status_color.map { t.color($0) } ?? t["muted"]
        Draw.text(p.glyph, x: 37 + Self.rowIndent, midY: mid, font: UITheme.sans(8), color: gc)
        let tx: CGFloat = 48 + Self.rowIndent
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

    /// `workspaceColor`: the group's colour (GH #34): a sole host dot of that colour isn't repeated on the row.
    func drawSession(_ r: SessionRowModel, in rr: CGRect, title: String, selection: CGRect? = nil, workspaceColor: String? = nil) {
        let t = theme
        if r.active { Draw.fill(selection ?? rr, t["sel"], radius: 6) }
        let mid = rr.midY
        var gc = r.status_color.map { t.color($0) } ?? (r.pulse ? t["muted"] : t["muted"])
        if r.pulse { gc = gc.withAlphaComponent(1 - 0.65 * pulse) }
        if let k = r.key_hint {
            // GH #29: the prefix is pending: the key that selects the row, in place of the status glyph
            let kf = UITheme.mono(10.5, .semibold)
            let kw = max(15, Draw.width(k, kf) + 8)
            let kr = CGRect(x: (19.5 + Self.rowIndent - kw / 2).rounded(), y: (mid - 8).rounded(), width: kw, height: 16)
            Draw.fill(kr, t["fg"], radius: 4)
            Draw.text(k, x: kr.midX - Draw.width(k, kf) / 2, midY: mid, font: kf, color: t["side"])
        } else {
            let gf = UITheme.sans(10)
            let gw = Draw.width(r.glyph, gf)
            Draw.text(r.glyph, x: 19.5 + Self.rowIndent - gw / 2, midY: mid, font: gf, color: gc)
        }
        let tx: CGFloat = 36 + Self.rowIndent
        let dots = Self.rowDots(r.host_dots, workspaceColor: workspaceColor)
        let dotsW = dots.isEmpty ? -8 : CGFloat(dots.count) * 10 - 3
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
        for d in dots {
            Draw.dot(CSSColor.parse(d.color), center: CGPoint(x: dx + 3.5, y: mid))
            dx += 10
        }
    }
}
