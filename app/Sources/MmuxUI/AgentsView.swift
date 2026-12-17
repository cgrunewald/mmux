// Agents inspector tab (harness/agents/CONTRACTS.md §6, §8): filters, one row per agent,
// legacy banners, the empty state. Core builds every row (crates/mmux-model/src/agents.rs `AgentsView`);
// this file draws it and reports each element's rect under the model's id, like RelayView.swift
// (`insp.agents.filter:<f>`, `insp.agents.row:<host>/<pane>`, `insp.agents.legacy:<host>`, `insp.agents.empty`).
//
//   ● mbp · Agents · 6 on 3 machines                    (sub-header row, InspectorContentView.draw)
//   [All 6] [Needs you 1] [Working 2] [Done 1] [Idle 2]   insp.agents.filter:<f> (core sets the filter)
//   ┌ ⚠ forge: limited detection · update mmuxd ┐         insp.agents.legacy:<host>
//   ◆  Claude Code                      needs you · 1m    insp.agents.row:<host>/<pane>
//      mmux · ● atlas · feat/fanout                       session · machine dot + name · branch|cwd
//      permission: Bash                                   detail line (blocked only, warn)
//   ●  Codex                              working · 42s
//
// Time in state ticks here every second (no model round trip): each row's `age` is anchored when core
// sends it and advanced on the wall clock. Click / Enter on a row → `Intent::AgentAlertClicked{key}`
// (core focuses the pane and marks it seen); ↑/↓ move the selection while the inspector has focus.
import AppKit

/// Core `InspectorContentView::Agents` body (field names mirror core JSON). Every field is
/// optional so older and newer cores decode.
public struct AgentsViewModel: Codable, Equatable, Sendable {
    public struct Filter: Codable, Equatable, Sendable {
        public var id: String
        /// all | needs | working | done | idle
        public var filter: String?
        /// `Needs you 1`
        public var label: String?
        public var count: Int?
        public var active: Bool?
    }
    public struct Row: Codable, Equatable, Sendable {
        public var id: String
        /// `<host>/<pane>` (the `agent_alert_clicked` key).
        public var key: String?
        public var host: String?
        /// `Claude Code`
        public var label: String?
        /// Shown state: working | blocked | idle | done (seen done → idle).
        public var state: String?
        /// `needs you · 1m`
        public var status: String?
        /// `mmux · atlas · feat/x`
        public var detail: String?
        public var seen: Bool?
        public var heuristic: Bool?
        public var legacy: Bool?
        /// `◆` / `●` / `✓` / `○`
        public var glyph: String? = nil
        public var session: String? = nil
        public var machine: String? = nil
        /// Branch, else cwd.
        public var place: String? = nil
        /// Time in state: `12s`, `4m`, `2h`, `3d`.
        public var age: String? = nil
        /// `permission: Bash`
        public var note: String? = nil
        /// f52: the agent session's chips (harness, controller, tags, human mode). // f52
        public var agent_session: Session? = nil   // f52
        /// GH #28: what to call it (Claude's task title, else the session name, else `label`).
        public var title: String? = nil
        /// GH #28: the Mac workspace showing its pane (nil: no pane on the Mac).
        public var workspace: WorkspaceChip? = nil
        /// GH #28: a managed session no workspace shows: opening the row attaches it (core decides).
        public var attach: String? = nil
        /// GH #28: `factory · fx-0d7.3` (the app that controls it and its own tag).
        public var app_chip: String? = nil
    }
    /// GH #28: core `WorkspaceChip`: the sidebar group header's index, in the workspace colour.
    public struct WorkspaceChip: Codable, Equatable, Sendable {
        public var index: String
        public var name: String? = nil
        public var color: CSS? = nil
        public var key: String? = nil
    }
    // f52: agent sessions (mmux_model::agent_sessions; ids in the file header there)
    public struct Chip: Codable, Equatable, Sendable {   // f52
        public var id: String
        public var label: String?
        public var tooltip: String?
    }
    public struct Human: Codable, Equatable, Sendable {   // f52
        public var id: String
        /// `you have control`
        public var label: String?
        /// `beads-fleet paused`
        public var detail: String?
        public var release_id: String?
        public var release_label: String?
    }
    public struct Tag: Codable, Equatable, Sendable {   // f52
        public var id: String
        public var rm_id: String?
        public var key: String?
        public var value: String?
        public var label: String?
        public var active: Bool?
    }
    public struct Session: Codable, Equatable, Sendable {   // f52
        public var id: String
        public var harness: String?
        /// `started by beads-fleet` · `started by you` · `found running`
        public var started_by: String?
        public var mode: String?
        public var controller: Chip?
        public var human: Human?
        public var tags: [Tag]?
        public var tag_add_id: String?
    }
    public struct TagFilter: Codable, Equatable, Sendable {   // f52
        public var id: String
        public var label: String?
        public var count: Int?
    }
    public struct Legacy: Codable, Equatable, Sendable {
        public var id: String
        public var host: String?
        public var text: String?
    }
    public var header: String?
    public var filter: String?
    public var filters: [Filter]?
    public var rows: [Row]?
    public var legacy: [Legacy]?
    public var empty: EmptyStateModel?
    /// f52: the active tag filter pill (`insp.agents.tagfilter:clear`).
    public var tag_filter: TagFilter? = nil   // f52
    public init() {}
}

/// Draws an `AgentsViewModel` into the inspector content view.
struct AgentsView {
    let model: AgentsViewModel

    static let pad: CGFloat = 16
    static let pillH: CGFloat = 22

    // MARK: Swift-side state (selection, ticking ages, the view to redraw)

    /// Selected row id (↑/↓, click); nil until the user picks one.
    nonisolated(unsafe) static var selected: String?
    /// Per row: the `age` text core sent, the seconds it stands for, and when it arrived.
    nonisolated(unsafe) static var anchors: [String: (text: String, secs: Double, at: Date)] = [:]
    /// Host name → machine colour (`ViewModelUI.host_colors`).
    nonisolated(unsafe) static var hostColors: [String: CSS] = [:]
    nonisolated(unsafe) private static weak var view: NSView?
    nonisolated(unsafe) private static var ticker: Timer?
    /// Wall clock (tests move it).
    nonisolated(unsafe) static var now: () -> Date = { Date() }

    /// Called by the inspector before it draws the Agents tab: remembers the view (the 1 s ticker redraws it)
    /// and the machine colours of the window it lives in.
    static func attach(_ v: NSView) {
        view = v
        var p: NSView? = v
        while let q = p, !(q is RootView) { p = q.superview }
        if let m = (p as? RootView)?.model { hostColors = m.host_colors }
        guard ticker == nil else { return }
        let t = Timer(timeInterval: 1, repeats: true) { _ in
            MainActor.assumeIsolated {
                guard let v = AgentsView.view, v.window != nil,
                      (v as? InspectorContentView)?.model?.kind == "agents" else {
                    AgentsView.ticker?.invalidate(); AgentsView.ticker = nil; return
                }
                v.needsDisplay = true
            }
        }
        RunLoop.main.add(t, forMode: .common)
        ticker = t
    }

    /// `12s` / `4m` / `2h` / `3d` → seconds (the lower bound of the unit).
    static func seconds(_ s: String) -> Double? {
        guard let u = s.last, let n = Double(s.dropLast()) else { return nil }
        switch u {
        case "s": return n
        case "m": return n * 60
        case "h": return n * 3600
        case "d": return n * 86_400
        default: return nil
        }
    }

    /// Same buckets as core's `agents::age`.
    static func format(_ secs: Double) -> String {
        let s = Int(max(0, secs))
        switch s {
        case 0..<60: return "\(s)s"
        case 60..<3600: return "\(s / 60)m"
        case 3600..<86_400: return "\(s / 3600)h"
        default: return "\(s / 86_400)d"
        }
    }

    /// The row's time in state now: core's value when it arrived, plus the wall time since. A new value from
    /// core (state change, or a unit boundary on core's tick) re-anchors.
    static func liveAge(_ r: AgentsViewModel.Row) -> String {
        guard let a = r.age, let secs = seconds(a) else { return r.age ?? "" }
        let key = r.id + "|" + (r.state ?? "")
        let t = now()
        if anchors[key]?.text != a { anchors[key] = (a, secs, t) }
        guard let an = anchors[key] else { return a }
        return format(an.secs + t.timeIntervalSince(an.at))
    }

    // MARK: input (RootView forwards; the intent is core's)

    /// Rows in view order.
    static func rows(_ m: AgentsViewModel?) -> [AgentsViewModel.Row] { m?.rows ?? [] }

    /// Focus row `i`'s pane (click and Enter both land here).
    static func activate(_ i: Int, rows: [AgentsViewModel.Row], sink: CoreSink?) {
        guard rows.indices.contains(i), let key = rows[i].key, !key.isEmpty else { return }
        selected = rows[i].id
        sink?.dispatch(Intents.agentsFocus(key)) // f62: `agents focus <key>`
    }

    /// A click on `insp.agents.row:*`: select it and focus its pane. Filters are core's (click_element_n).
    @discardableResult
    static func click(_ id: String?, model: AgentsViewModel?, sink: CoreSink?) -> Bool {
        guard let id, id.hasPrefix("insp.agents.row:") else { return false }
        let rs = rows(model)
        guard let i = rs.firstIndex(where: { $0.id == id }) else { return false }
        activate(i, rows: rs, sink: sink)
        view?.needsDisplay = true
        return true
    }

    /// ↑ / ↓ / Enter / Esc while the inspector has focus on the Agents tab. Returns true when it took the key.
    /// Called from RootView.performKeyEquivalent too: AppKit offers arrow keys (function-key flag) there first.
    static func key(_ e: NSEvent, model vm: ViewModelUI?, sink: CoreSink?) -> Bool {
        guard let vm, vm.focus.hasPrefix("inspector"), vm.inspector.collapsed != true,
              vm.inspector.content?.kind == "agents" else { return false }
        guard e.modifierFlags.intersection([.command, .control, .option, .shift]).isEmpty else { return false }
        let rs = rows(vm.inspector.content?.agents)
        guard !rs.isEmpty else { return false }
        let cur = selected.flatMap { s in rs.firstIndex { $0.id == s } }
        switch e.keyCode {
        case 125: selected = rs[min(rs.count - 1, (cur ?? -1) + 1)].id   // ↓
        case 126: selected = rs[max(0, (cur ?? rs.count) - 1)].id        // ↑
        case 36, 76: activate(cur ?? 0, rows: rs, sink: sink)            // Return / Enter
        case 53: sink?.dispatch(Intents.enc(["intent": "command", "text": "focus panel pane"]))   // Esc: back to the pane
        default: return false
        }
        view?.needsDisplay = true
        revealSelected()
        return true
    }

    /// Keep the selected row on screen (↑/↓ past the inspector's bottom scroll it, 30+ agents).
    static func revealSelected() {
        guard let v = view, let s = selected else { return }
        if let c = v as? InspectorContentView, c.elements.isEmpty || c.needsDisplay { c.display() }
        guard let r = (v as? ChromeView)?.elements.first(where: { $0.0 == s })?.1 else { return }
        v.scrollToVisible(r.insetBy(dx: 0, dy: -8))
    }

    // MARK: drawing

    /// Theme token for a state (same colours as the badges).
    static func token(_ state: String?) -> String { AgentBadges.token(state) }

    /// One pass measures (draw: false) and draws; returns the bottom y.
    func layout(y y0: CGFloat, width w: CGFloat, theme t: UITheme, draw: Bool, els: inout [(String, CGRect)]) -> CGFloat {
        let p = AgentsView.pad
        let right = w - p
        var y = y0 + 4

        // filter pills (wrap when the inspector is narrow); hidden when there is nothing to filter
        let filters = model.filters ?? []
        let anyRows = (model.filters?.first { $0.filter == "all" }?.count ?? model.rows?.count ?? 0) > 0
        if anyRows, !filters.isEmpty {
            let nf = UITheme.sans(11.5, .medium), cf = UITheme.mono(10.5)
            var x = p
            for f in filters {
                let label = f.label ?? f.filter ?? ""
                // `Needs you 1` → name + count (the count quieter)
                var name = label, count = ""
                if let sp = label.lastIndex(of: " "), Int(label[label.index(after: sp)...]) != nil {
                    name = String(label[..<sp]); count = String(label[label.index(after: sp)...])
                }
                let pw = 10 + Draw.width(name, nf) + (count.isEmpty ? 0 : 5 + Draw.width(count, cf)) + 10
                if x > p, x + pw > right { x = p; y += AgentsView.pillH + 6 }
                let r = CGRect(x: x, y: y, width: pw, height: AgentsView.pillH)
                let on = f.active == true
                if draw {
                    if on { Draw.fill(r, t["sel"], radius: 11); Draw.stroke(r, t.input, radius: 11) }
                    else { Draw.stroke(r, t.input, radius: 11)   /* fu-ui: a filter chip is a control (≥ 3:1) */ }
                    let dimmed = (f.count ?? 1) == 0 && !on
                    let e = Draw.text(name, x: r.minX + 10, midY: r.midY, font: nf, color: on ? t["fg"] : dimmed ? t["muted"] : t["muted"])
                    if !count.isEmpty {
                        let cc: NSColor = f.filter == "needs" && (f.count ?? 0) > 0 ? t["warn"] : t["muted"]
                        Draw.text(count, x: e + 5, midY: r.midY, font: cf, color: cc)
                    }
                }
                els.append((f.id, r))
                x = r.maxX + 6
            }
            y += AgentsView.pillH + 12
        }
        // f52: the active tag filter: one pill, its click clears it
        if let tf = model.tag_filter {
            let f = UITheme.sans(11.5, .medium)
            let label = (tf.label ?? "tag") + "  ×"
            let r = CGRect(x: p, y: y, width: Draw.width(label, f) + 20, height: AgentsView.pillH)
            if draw {
                Draw.fill(r, t["fn"].withAlphaComponent(t.isLight ? 0.14 : 0.18), radius: 11)
                Draw.text(label, x: r.minX + 10, midY: r.midY, font: f, color: t["fn"])
            }
            els.append((tf.id, r))
            y += AgentsView.pillH + 12
        }

        // legacy daemons: one quiet banner per host (warn on the glyph + border only)
        for l in model.legacy ?? [] {
            let box = CGRect(x: p, y: y, width: right - p, height: 28)
            if draw {
                Draw.fill(box, t["warn"].withAlphaComponent(t.isLight ? 0.07 : 0.08), radius: 7)
                Draw.stroke(box, t["warn"].withAlphaComponent(0.4), radius: 7)
                Draw.text("⚠", x: box.minX + 10, midY: box.midY, font: UITheme.sans(11), color: t["warn"])
                let text = l.text ?? "\(l.host ?? ""): limited detection · update mmuxd"
                // host in the foreground, the rest muted
                if let r = text.range(of: ": ") {
                    let e = Draw.text(String(text[..<r.lowerBound]), x: box.minX + 28, midY: box.midY, font: UITheme.sans(12, .medium),
                                      color: t["fg"], maxWidth: max(0, box.maxX - 10 - box.minX - 28))
                    Draw.text(": " + text[r.upperBound...], x: e, midY: box.midY, font: UITheme.sans(12), color: t["muted"], maxWidth: max(0, box.maxX - 10 - e))
                } else {
                    Draw.text(text, x: box.minX + 28, midY: box.midY, font: UITheme.sans(12), color: t["muted"], maxWidth: max(0, box.maxX - 38 - box.minX))
                }
            }
            els.append((l.id, box))
            y = box.maxY + 8
        }
        if !(model.legacy ?? []).isEmpty { y += 4 }

        // empty: nothing anywhere, or nothing under this filter
        if let e = model.empty {
            let r = CGRect(x: 0, y: y, width: w, height: 150)
            if draw { Draw.emptyState(e, in: r, theme: t) }
            els.append(("insp.agents.empty", r))
            return r.maxY + 8
        }

        // rows
        let rows = model.rows ?? []
        for (i, r) in rows.enumerated() {
            let top = y
            let st = r.state ?? "idle"
            let blocked = st == "blocked"
            let note = blocked ? (r.note.flatMap { $0.isEmpty ? nil : $0 }) : nil
            let base: CGFloat = 46 + (note == nil ? 0 : 18)
            let sessGap = AgentsView.sessionGap(note: note != nil)
            let sess = r.agent_session.map { AgentsView.sessionLayout($0, x0: p + 20, right: right, top: top + base + sessGap) }   // f52
            let h: CGFloat = base + (sess.map { $0.height + sessGap + 6 } ?? 0)   // f52: + the session lines
            let rect = CGRect(x: p - 8, y: top, width: right - p + 16, height: h)
            if draw {
                if AgentsView.selected == r.id { Draw.fill(rect.insetBy(dx: 0, dy: 2), t["sel"], radius: 6) }
                let c = t[AgentsView.token(st)]
                let heur = r.heuristic == true
                let mid1 = top + 15
                // state glyph (a guess from the screen is dimmer)
                let g = r.glyph.flatMap { $0.isEmpty ? nil : $0 } ?? AgentsView.glyph(st)
                Draw.text(g, x: p, midY: mid1, font: UITheme.sans(12), color: heur ? c.withAlphaComponent(t.isLight ? 0.8 : 0.55) : c)
                // right: state word · time in state (ticks here)
                let word = (r.status ?? "").components(separatedBy: " · ").first ?? st
                let af = UITheme.mono(11)
                let liveAge = AgentsView.liveAge(r)
                let ax = Draw.textRight(liveAge, right: right, midY: mid1, font: af, color: t["muted"])
                let wf = UITheme.sans(11.5, blocked ? .medium : .regular)
                let wx = Draw.textRight((heur ? "~" : "") + word + (liveAge.isEmpty ? "" : " · "), right: ax, midY: mid1, font: wf, color: blocked ? t["warn"] : t["muted"])   // f52: no age (session-only row): no dot
                Draw.text(r.label ?? r.key ?? "", x: p + 20, midY: mid1, font: UITheme.sans(12.5, blocked ? .semibold : .regular),
                          color: st == "idle" ? t["text"] : t["fg"], maxWidth: max(0, wx - 10 - p - 20))
                // second line: session · ● machine · branch|cwd
                let mid2 = top + 33
                var x = p + 20
                let sf = UITheme.sans(11.5)
                let lim = right
                if let s = r.session, !s.isEmpty {
                    x = Draw.text(s, x: x, midY: mid2, font: sf, color: t["muted"], maxWidth: max(0, min(lim - x, 140)))
                    x = Draw.text(" · ", x: x, midY: mid2, font: sf, color: t.decor, maxWidth: max(0, lim - x))
                }
                if let m = r.machine ?? r.host, !m.isEmpty, x + 20 < lim {
                    Draw.dot(t.color(AgentsView.hostColors[m] ?? "muted"), center: CGPoint(x: x + 3.5, y: mid2), d: 6)
                    x = Draw.text(m, x: x + 11, midY: mid2, font: sf, color: t["muted"], maxWidth: max(0, min(lim - x - 11, 120)))
                }
                if let pl = r.place, !pl.isEmpty, x + 30 < lim {
                    x = Draw.text(" · ", x: x, midY: mid2, font: sf, color: t.decor, maxWidth: max(0, lim - x))
                    Draw.text(pl, x: x, midY: mid2, font: UITheme.mono(11), color: t["muted"], maxWidth: max(0, lim - x))
                }
                // third line: what it is waiting for
                if let n = note {
                    Draw.text(n, x: p + 20, midY: top + AgentsView.noteMid, font: UITheme.mono(11), color: t["warn"], maxWidth: max(0, right - p - 20))
                }
                if let s = r.agent_session, let sl = sess { AgentsView.drawSession(s, sl.items, theme: t) }   // f52
                if i < rows.count - 1 { Draw.hline(top + h - 1, x0: p + 20, x1: right, t["line"]) }
            }
            els.append((r.id, rect))
            for (id, ir, _) in sess?.items ?? [] where !id.isEmpty { els.append((id, ir)) }   // f52: chips and buttons (smaller: they win the hit test)
            y += h
        }
        return y + 8
    }

    // MARK: f52 agent session lines

    /// Where a blocked row's third line (`permission: Bash`) is centred, from the row top.
    static let noteMid: CGFloat = 51
    /// fu-ui (Diptych P3): the session lines start this far below the row's base height: under a blocked note 8 pt
    /// clear of it (they touched the note's descenders), else tucked up under the second line as before.
    static func sessionGap(note: Bool) -> CGFloat { note ? 2 : -6 }

    /// Item kinds of `sessionLayout`.
    enum SessionItem { case controller, startedBy, tag, tagRemove, tagAdd, human, release }

    /// f52: the lines under a row with an agent session: `[● beads-fleet] epic=auth × … + tag`
    /// (wrapping), then the "you have control" box with Release. Rects in view coordinates.
    static func sessionLayout(_ s: AgentsViewModel.Session, x0: CGFloat, right: CGFloat, top: CGFloat)
        -> (items: [(String, CGRect, SessionItem)], height: CGFloat) {
        var items: [(String, CGRect, SessionItem)] = []
        let cf = UITheme.sans(11, .medium), tf = UITheme.mono(10.5), sf = UITheme.sans(11.5)
        var x = x0, y = top
        func place(_ w: CGFloat) -> CGRect {
            if x > x0, x + w > right { x = x0; y += 22 }
            let r = CGRect(x: x, y: y, width: w, height: 18)
            x = r.maxX + 6
            return r
        }
        if let c = s.controller { items.append((c.id, place(Draw.width(c.label ?? "", cf) + 22), .controller)) }
        // who started it, unless the controller badge already says so
        if let sb = s.started_by, !sb.isEmpty, !(s.controller.map { sb == "started by " + ($0.label ?? "") } ?? false) {
            items.append(("", place(Draw.width(sb, sf) + 4), .startedBy))
        }
        for tg in s.tags ?? [] {
            let r = place(Draw.width(tg.label ?? "", tf) + 14 + 16)
            items.append((tg.id, CGRect(x: r.minX, y: r.minY, width: r.width - 16, height: r.height), .tag))
            if let rm = tg.rm_id { items.append((rm, CGRect(x: r.maxX - 16, y: r.minY, width: 16, height: r.height), .tagRemove)) }
        }
        if let a = s.tag_add_id { items.append((a, place(Draw.width("+ tag", sf) + 12), .tagAdd)) }
        var h = y + 18 - top + 8
        if let hm = s.human {
            let box = CGRect(x: x0 - 6, y: top + h, width: right - x0 + 6, height: 30)
            items.append((hm.id, box, .human))
            if let rid = hm.release_id {
                let bw = Draw.width(hm.release_label ?? "Release", cf) + 22
                items.append((rid, CGRect(x: box.maxX - 5 - bw, y: box.minY + 5, width: bw, height: 20), .release))
            }
            h += 30 + 8
        }
        return (items, h)
    }

    static func drawSession(_ s: AgentsViewModel.Session, _ items: [(String, CGRect, SessionItem)], theme t: UITheme) {
        let cf = UITheme.sans(11, .medium), tf = UITheme.mono(10.5), sf = UITheme.sans(11.5)
        for (id, r, kind) in items {
            switch kind {
            case .controller:
                Draw.fill(r, t["fn"].withAlphaComponent(t.isLight ? 0.13 : 0.17), radius: 9)
                Draw.dot(t["fn"], center: CGPoint(x: r.minX + 9, y: r.midY), d: 6)
                Draw.text(s.controller?.label ?? "", x: r.minX + 16, midY: r.midY, font: cf, color: t["fn"])
            case .startedBy:
                Draw.text(s.started_by ?? "", x: r.minX, midY: r.midY, font: sf, color: t["muted"])
            case .tag:
                let tg = s.tags?.first { $0.id == id }
                let on = tg?.active == true
                let whole = CGRect(x: r.minX, y: r.minY, width: r.width + 16, height: r.height)
                if on { Draw.fill(whole, t["sel"], radius: 9) }
                Draw.stroke(whole, on ? t["fn"] : t.input, radius: 9)
                Draw.text(tg?.label ?? "", x: r.minX + 8, midY: r.midY, font: tf, color: on ? t["fg"] : t["muted"])
            case .tagRemove:
                Draw.text("×", x: r.minX + 3, midY: r.midY - 0.5, font: UITheme.sans(11.5), color: t["muted"])
            case .tagAdd:
                Draw.text("+ tag", x: r.minX + 6, midY: r.midY, font: sf, color: t["muted"])
            case .human:
                Draw.fill(r, t["warn"].withAlphaComponent(t.isLight ? 0.10 : 0.10), radius: 7)
                Draw.stroke(r, t["warn"].withAlphaComponent(0.45), radius: 7)
                Draw.dot(t["warn"], center: CGPoint(x: r.minX + 12, y: r.midY), d: 7)
                let rel = items.first { $0.2 == .release }?.1.minX ?? r.maxX
                let e = Draw.text(s.human?.label ?? "you have control", x: r.minX + 22, midY: r.midY, font: UITheme.sans(12, .semibold),
                                  color: t["fg"], maxWidth: max(0, rel - 8 - r.minX - 22))
                if let d = s.human?.detail, !d.isEmpty {
                    Draw.text(" · " + d, x: e, midY: r.midY, font: UITheme.sans(11.5), color: t["muted"], maxWidth: max(0, rel - 8 - e))
                }
            case .release:
                Draw.fill(r, t["warn"], radius: 6)
                Draw.text(s.human?.release_label ?? "Release", x: r.minX + 11, midY: r.midY, font: cf, color: CSSColor.bestInk(on: t["warn"]))
            }
        }
    }

    /// f52: the pane header's "you have control" + Release (right to left from `right`); nothing when it does not fit.
    static func drawPaneHuman(_ h: AgentsViewModel.Human?, right: inout CGFloat, minX: CGFloat, midY: CGFloat, theme t: UITheme) -> [(String, CGRect)] {
        guard let h else { return [] }
        let bf = UITheme.sans(11, .medium), lf = UITheme.sans(11.5, .medium)
        let rel = h.release_label ?? "Release"
        let bw = Draw.width(rel, bf) + 18
        // narrow header: a shorter label, the button stays (the way out must not vanish)
        guard let label = [h.label ?? "you have control", "you"].first(where: { right - bw - 6 - (Draw.width($0, lf) + 14) >= minX }) else { return [] }
        let lw = Draw.width(label, lf) + 14
        let br = CGRect(x: right - bw, y: midY - 9, width: bw, height: 18)
        Draw.fill(br, t["warn"], radius: 5)
        Draw.text(rel, x: br.minX + 9, midY: midY, font: bf, color: CSSColor.bestInk(on: t["warn"]))
        let lr = CGRect(x: br.minX - 6 - lw, y: midY - 9, width: lw, height: 18)
        Draw.dot(t["warn"], center: CGPoint(x: lr.minX + 3.5, y: midY), d: 7)
        Draw.text(label, x: lr.minX + 12, midY: midY, font: lf, color: t["warn"])
        right = lr.minX - 12
        var out: [(String, CGRect)] = [(h.id, lr)]
        if let rid = h.release_id { out.append((rid, br)) }
        return out
    }

    static func glyph(_ st: String) -> String {
        switch st {
        case "blocked": return "◆"
        case "working": return "●"
        case "done": return "✓"
        default: return "○"
        }
    }
}
