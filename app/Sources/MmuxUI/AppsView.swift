// The Apps inspector tab (harness/apps/CONTRACTS.md §12): one block per fleet app, its instances
// (`<app>/<role>@<node>`), actions (restart, logs, roll back, remove, panel) and one instance's logs.
// Core builds every row (crates/mmux-model/src/apps.rs `AppsView`); this file draws it and reports each
// element's rect under the model's id, like AgentsView.swift / RelayView.swift, so `ctl click --el` hits
// the drawn control.
//
//   ● mbp · Apps                                         (sub-header row, InspectorContentView.draw)
//   ┌ ⚠ prod-box: old daemon · update mmuxd ┐            one banner per node too old for apps
//   ▾ ● beads-fleet  0.3.0 · 5f2c9a1e        3/3 running  insp.apps.row:<app> (⏎ / click: expand)
//       3 ready · 2 claimed                               `[ui] status` text
//       Board   Restart   Roll back   Remove              insp.apps.action:<a>:<app>
//     ● server@atlas                       running · 2h   insp.apps.instance:<app>/<role>@<node>
//       0 restarts · 5f2c9a1e · 4 ms     Restart   Logs   insp.apps.action:<restart|logs>:<key>
//       ┌ sup start pid 48211 …                     ┐     insp.apps.logs:<key> (tail, `sup` dimmed)
//
// f43: selection, collapsed apps and the inline confirm are core state (AppsModel.selected/collapsed/
// confirming), so a click, `ctl click --el` and a key all drive the same thing. Remove and Roll back
// confirm inline: the first click arms (core `apps ask`), the box's buttons are `insp.apps.confirm:*` /
// `insp.apps.cancel:*`. Keys while the inspector has focus on this tab are core's `[mode.apps.binding]`
// (↑/↓ select, ⏎ expand/collapse an app or toggle an instance's logs, `r` restart, `l` logs, Esc close
// the confirm / back to the pane); this file only draws and keeps the selection in view.
import AppKit

/// Core `AppsView` (field names mirror core JSON). Every field is optional so older and newer
/// cores decode.
public struct AppsViewModel: Codable, Equatable, Sendable {
    public struct Action: Codable, Equatable, Sendable {
        public var id: String
        public var label: String?
        /// The command a click runs.
        public var command: String?
    }
    public struct Logs: Codable, Equatable, Sendable {
        public var id: String
        /// `<stream> <text>`, stream = out | err | sup.
        public var lines: [String]?
    }
    public struct Instance: Codable, Equatable, Sendable {
        public var id: String
        /// `<app>/<role>@<node>`
        public var key: String?
        /// running | starting | backoff | failed | stopped | unknown (newer cores may add states)
        public var state: String?
        public var label: String?
        public var old_daemon: Bool?
        public var actions: [Action]?
        public var logs: Logs?
        public var role: String? = nil
        public var node: String? = nil
        /// `<role>@<node>`
        public var at: String? = nil
        /// Time in state (`2h`).
        public var age: String? = nil
        public var restarts: Int? = nil
        /// Bundle tree sha8.
        public var version: String? = nil
        /// Last health round trip (`4 ms`).
        public var health: String? = nil
        public var reason: String? = nil
    }
    public struct Row: Codable, Equatable, Sendable {
        public var id: String
        public var app: String?
        /// running | degraded | failed | consent
        public var state: String?
        public var title: String?
        public var detail: String?
        public var instances: [Instance]?
        public var actions: [Action]?
        public var version: String? = nil
        public var tree8: String? = nil
        public var status_text: String? = nil
        /// f43: core: the user collapsed its instances.
        public var collapsed: Bool? = nil
        /// f43: core: the armed Remove / Roll back's inline confirm.
        public var confirm: Confirm? = nil
    }
    /// f43: `ConfirmView` (core).
    public struct Confirm: Codable, Equatable, Sendable {
        public var kind: String?
        public var label: String?
        public var question: String?
        public var confirm_id: String
        public var cancel_id: String
    }
    public struct Empty: Codable, Equatable, Sendable {
        public var title: String?
        public var detail: String?
    }
    public struct Banner: Codable, Equatable, Sendable {
        public var node: String
        public var text: String?
    }
    public var header: String?
    public var rows: [Row]?
    public var empty: Empty?
    public var banners: [Banner]? = nil
    /// f43: core: the selected row id.
    public var selected: String? = nil
    public init() {}
}

/// Draws an `AppsViewModel` into the inspector content view.
struct AppsView {
    let model: AppsViewModel

    static let pad: CGFloat = 16
    static let headH: CGFloat = 28
    static let instH: CGFloat = 44
    static let logLineH: CGFloat = 16
    /// Log lines shown (the tail); earlier ones are summarized in one line.
    static let logTail = 14

    // MARK: the view to redraw; the last selection brought into view (f43: the rest is core state)

    nonisolated(unsafe) private static weak var view: NSView?
    nonisolated(unsafe) private static var revealed: String?

    /// Called by the inspector before it draws the Apps tab.
    static func attach(_ v: NSView) { view = v }

    static func redraw() { view?.needsDisplay = true }

    /// f43: a click on an Apps element goes to core as is (its route: `apps toggle|select|ask|cancel|…`).
    @discardableResult
    static func click(_ id: String?, model: AppsViewModel?, sink: CoreSink?) -> String? {
        _ = (model, sink)
        if id?.hasPrefix("insp.apps.") == true { redraw() }
        return nil
    }

    /// f43: the keys are core's (`[mode.apps.binding]`): never taken here.
    static func key(_ e: NSEvent, model vm: ViewModelUI?, sink: CoreSink?) -> Bool {
        _ = (e, vm, sink)
        return false
    }

    /// f43: after a draw, bring a newly selected row into view (keys move the selection in core).
    static func didDraw(selected: String?) {
        guard selected != revealed else { return }
        revealed = selected
        guard selected != nil else { return }
        DispatchQueue.main.async { MainActor.assumeIsolated { revealSelected() } }
    }

    @MainActor
    static func revealSelected() {
        guard let v = view, let s = revealed else { return }
        if let c = v as? InspectorContentView, c.elements.isEmpty || c.needsDisplay { c.display() }
        guard let r = (v as? ChromeView)?.elements.first(where: { $0.0 == s })?.1 else { return }
        v.scrollToVisible(r.insetBy(dx: 0, dy: -8))
    }

    /// f43: counts (`2/3 running`, status text numbers) in tabular digits so rows line up.
    static func num(_ size: CGFloat, _ weight: NSFont.Weight = .regular) -> NSFont { NSFont.monospacedDigitSystemFont(ofSize: size, weight: weight) }

    // MARK: colours

    /// Theme token for an app health.
    static func healthToken(_ s: String?) -> String {
        switch s {
        case "running": return "ok"
        case "failed": return "err"
        case "degraded", "consent": return "warn"
        default: return "faint"
        }
    }

    /// Theme token for an instance state. `starting` (process up, not serving yet) is never green.
    static func stateToken(_ s: String?) -> String {
        switch s {
        case "running": return "ok"
        case "starting": return "fn"
        case "backoff", "restarting", "stopping": return "warn"
        case "failed": return "err"
        default: return "faint"
        }
    }

    // MARK: drawing

    /// One pass measures (draw: false) and draws; returns the bottom y.
    func layout(y y0: CGFloat, width w: CGFloat, theme t: UITheme, draw: Bool, els: inout [(String, CGRect)]) -> CGFloat {
        let p = AppsView.pad
        let right = w - p
        var y = y0 + 4

        // nodes whose daemon can't run apps: one quiet banner each (warn on the glyph + border only)
        for b in model.banners ?? [] {
            let box = CGRect(x: p, y: y, width: right - p, height: 28)
            if draw {
                Draw.fill(box, t["warn"].withAlphaComponent(t.isLight ? 0.07 : 0.08), radius: 7)
                Draw.stroke(box, t["warn"].withAlphaComponent(0.4), radius: 7)
                Draw.text("⚠", x: box.minX + 10, midY: box.midY, font: UITheme.sans(11), color: t["warn"])
                let e = Draw.text(b.node, x: box.minX + 28, midY: box.midY, font: UITheme.sans(12, .medium), color: t["fg"],
                                  maxWidth: max(0, box.maxX - 10 - box.minX - 28))
                Draw.text(": mmuxd there is too old to run apps · update it", x: e,   // f43: plain words
                           midY: box.midY, font: UITheme.sans(12), color: t["muted"],
                          maxWidth: max(0, box.maxX - 10 - e))
            }
            els.append(("insp.apps.banner:\(b.node)", box))
            y = box.maxY + 8
        }
        if !(model.banners ?? []).isEmpty { y += 4 }

        if let e = model.empty, (model.rows ?? []).isEmpty {
            let r = CGRect(x: 0, y: y, width: w, height: 150)
            if draw {
                Draw.emptyState(EmptyStateModel(title: e.title ?? "No apps", detail: e.detail ?? "mmux apps install <dir>"), in: r, theme: t)
            }
            els.append(("insp.apps.empty", r))
            return r.maxY + 8
        }

        let rows = model.rows ?? []
        if draw { AppsView.didDraw(selected: model.selected) }   // f43
        for (ri, r) in rows.enumerated() {
            y = layoutApp(r, y: y, p: p, right: right, t: t, draw: draw, els: &els)
            if draw, ri < rows.count - 1 { Draw.hline(y + 5, x0: p, x1: right, t["line"]) }
            y += 12
        }
        return y + 4
    }

    private func layoutApp(_ r: AppsViewModel.Row, y y0: CGFloat, p: CGFloat, right: CGFloat, t: UITheme, draw: Bool,
                           els: inout [(String, CGRect)]) -> CGFloat {
        var y = y0
        let open = r.collapsed != true   // f43: core
        let health = r.state ?? "running"
        let insts = r.instances ?? []
        let live = insts.filter { $0.old_daemon != true }
        let up = live.filter { $0.state == "running" }.count
        let x1 = p + 30   // text column under the name

        // header: chevron · health dot · name · version · tree8 ……… n/m running
        let head = CGRect(x: p - 8, y: y, width: right - p + 16, height: AppsView.headH)
        if draw {
            if model.selected == r.id { Draw.fill(head.insetBy(dx: 0, dy: 1), t["sel"], radius: 6) }   // f43: core
            let mid = head.midY
            Draw.text(open ? "▾" : "▸", x: p, midY: mid, font: UITheme.sans(10), color: t["faint"])
            Draw.dot(t[AppsView.healthToken(health)], center: CGPoint(x: p + 18.5, y: mid))
            let word: String
            switch health {
            case "consent": word = "needs consent"
            case "failed": word = live.isEmpty ? "failed" : "failed · \(up)/\(live.count) up"
            default: word = "\(up)/\(live.count) running"
            }
            let wx = Draw.textRight(word, right: right, midY: mid, font: AppsView.num(11.5, health == "running" ? .regular : .medium),   // f43: tabular
                                    color: health == "running" ? t["muted"] : t[AppsView.healthToken(health)])
            let e = Draw.text(r.title ?? r.app ?? "", x: x1, midY: mid, font: UITheme.sans(13, .semibold), color: t["fg"],
                              maxWidth: max(0, wx - 12 - x1))
            let ver = [r.version, r.tree8].compactMap { $0.flatMap { $0.isEmpty ? nil : $0 } }.joined(separator: " · ")
            if !ver.isEmpty, e + 30 < wx { Draw.text(ver, x: e + 8, midY: mid + 0.5, font: UITheme.mono(11), color: t["muted"], maxWidth: max(0, wx - 12 - e - 8)) }
        }
        y = head.maxY

        // `[ui] status` text
        if let s = r.status_text, !s.isEmpty {
            if draw { Draw.text(s, x: x1, midY: y + 8, font: AppsView.num(12), color: t["text"], maxWidth: max(0, right - x1)) }   // f43: tabular
            y += 20
        }

        // actions, or the armed Remove / Roll back's inline confirm
        let acts = r.actions ?? []
        if let c = r.confirm {   // f43: core's ConfirmView
            let rm = c.kind == "rm"
            let box = CGRect(x: x1 - 8, y: y + 2, width: right - x1 + 8, height: 30)
            let bf = UITheme.sans(11.5, .medium)
            let cancel = "Cancel", go = c.label ?? (rm ? "Remove" : "Roll back")
            let cw = Draw.width(cancel, bf) + 16, gw = Draw.width(go, bf) + 16
            let cr = CGRect(x: box.maxX - 6 - cw, y: box.midY - 10, width: cw, height: 20)
            let gr = CGRect(x: cr.minX - 6 - gw, y: box.midY - 10, width: gw, height: 20)
            if draw {
                let tone = rm ? t["err"] : t["warn"]
                Draw.fill(box, tone.withAlphaComponent(t.isLight ? 0.06 : 0.08), radius: 7)
                Draw.stroke(box, tone.withAlphaComponent(0.4), radius: 7)
                let q = c.question ?? (rm ? "Remove from all machines?" : "Roll back to the last version?")
                Draw.text(q, x: box.minX + 10, midY: box.midY, font: UITheme.sans(12), color: t["fg"], maxWidth: max(0, gr.minX - 8 - box.minX - 10))
                Draw.fill(gr, tone.withAlphaComponent(t.isLight ? 0.14 : 0.18), radius: 5)
                Draw.text(go, x: gr.minX + 8, midY: gr.midY, font: bf, color: tone)
                Draw.stroke(cr, t["line2"], radius: 5)
                Draw.text(cancel, x: cr.minX + 8, midY: cr.midY, font: bf, color: t["muted"])
            }
            els.append((c.confirm_id, gr))
            els.append((c.cancel_id, cr))
            y = box.maxY + 4
        } else if !acts.isEmpty {
            let bf = UITheme.sans(11.5, .medium)
            var x = x1
            var mid = y + 11
            for a in acts {
                let label = a.label ?? a.id
                let bw = Draw.width(label, bf)
                if x > x1, x + bw > right { x = x1; mid += 22; y += 22 }   // f43 (Diptych P1): a narrow inspector wraps the actions, never drops them
                let br = CGRect(x: x - 5, y: mid - 10, width: bw + 10, height: 20)
                if draw { Draw.text(label, x: x, midY: mid, font: bf, color: a.id.hasPrefix("insp.apps.action:panel:") ? t["fn"] : t["muted"]) }
                els.append((a.id, br))
                x += bw + 16
            }
            y += 24
        }

        // instances
        if open {
            y += 2
            for i in insts { y = layoutInstance(i, y: y, x1: x1, p: p, right: right, t: t, draw: draw, els: &els) }
        }
        els.append((r.id, CGRect(x: p - 8, y: y0, width: right - p + 16, height: y - y0)))
        return y
    }

    private func layoutInstance(_ i: AppsViewModel.Instance, y y0: CGFloat, x1: CGFloat, p: CGFloat, right: CGFloat, t: UITheme, draw: Bool,
                                els: inout [(String, CGRect)]) -> CGFloat {
        var y = y0
        let old = i.old_daemon == true
        let st = old ? "old daemon" : (i.state ?? "unknown")
        let at = i.at ?? i.key?.split(separator: "/", maxSplits: 1).last.map(String.init) ?? i.label ?? ""
        let rect = CGRect(x: x1 - 8, y: y, width: right - x1 + 8 + 8, height: AppsView.instH)
        let mid1 = y + 13, mid2 = y + 31
        let x2 = x1 + 14
        if draw {
            if model.selected == i.id { Draw.fill(rect.insetBy(dx: 0, dy: 1), t["sel"], radius: 6) }   // f43: core
            let c = t[AppsView.stateToken(old ? nil : st)]
            // dot: filled when running / failed; a ring while starting, backing off, stopped or unknown
            if st == "running" || st == "failed" { Draw.dot(c, center: CGPoint(x: x1 + 3.5, y: mid1)) }
            else { Draw.stroke(CGRect(x: x1 + 0.5, y: mid1 - 3, width: 6, height: 6), c, radius: 3, width: 1.2) }
            // right: state word · time in state
            let af = UITheme.mono(11)
            var rx = right
            if let a = i.age, !a.isEmpty, !old {
                rx = Draw.textRight(a, right: rx, midY: mid1, font: af, color: t["muted"])
                rx = Draw.textRight(" · ", right: rx, midY: mid1, font: UITheme.sans(11.5), color: t["faint"])
            }
            let quiet = st == "running" || old || st == "stopped" || st == "unknown"
            rx = Draw.textRight(st, right: rx, midY: mid1, font: AppsView.num(11.5, quiet ? .regular : .medium), color: quiet ? (old ? t["faint"] : t["muted"]) : c)   // f43: tabular
            Draw.text(at, x: x2, midY: mid1, font: UITheme.mono(11.5), color: old ? t["muted"] : t["fg"], maxWidth: max(0, rx - 12 - x2))
        }

        // second line: reason · restarts · version · health ……… Restart  Logs
        var bx = right
        let bf = UITheme.sans(11.5, .medium)
        for a in (i.actions ?? []).reversed() {
            let label = a.label ?? a.id
            let bw = Draw.width(label, bf)
            let br = CGRect(x: bx - bw - 5, y: mid2 - 10, width: bw + 10, height: 20)
            let on = a.id.hasPrefix("insp.apps.action:logs:") && i.logs != nil
            if draw {
                if on { Draw.fill(br, t["sel"], radius: 5) }
                Draw.text(label, x: bx - bw, midY: mid2, font: bf, color: on ? t["fg"] : t["muted"])
            }
            els.append((a.id, br))
            bx -= bw + 16
        }
        if draw {
            let mf = UITheme.mono(11)
            var x = x2
            let lim = bx - 6
            func part(_ s: String, _ c: NSColor) {
                guard !s.isEmpty, x + 16 < lim else { return }
                if x > x2 { x = Draw.text(" · ", x: x, midY: mid2, font: UITheme.sans(11), color: t["faint"], maxWidth: max(0, lim - x)) }
                x = Draw.text(s, x: x, midY: mid2, font: mf, color: c, maxWidth: max(0, lim - x))
            }
            if old {
                part("update mmuxd on \(i.node ?? at.split(separator: "@").last.map(String.init) ?? "")", t["muted"])
            } else {
                if let r = i.reason, !r.isEmpty, st != "running" { part(r, st == "failed" ? t["err"] : t["warn"]) }
                let n = i.restarts ?? 0
                part("\(n) restart\(n == 1 ? "" : "s")", n >= 3 ? t["warn"] : t["muted"])
                part(i.version ?? "", t["muted"])
                part(i.health ?? "", t["muted"])
            }
        }
        y += AppsView.instH

        // logs: the tail, monospaced; supervisor lines dimmed, stderr tinted
        if let l = i.logs {
            let all = l.lines ?? []
            let tail = Array(all.suffix(AppsView.logTail))
            let hidden = all.count - tail.count
            let n = max(1, tail.count) + (hidden > 0 ? 1 : 0)
            let box = CGRect(x: x2 - 6, y: y, width: right - x2 + 6, height: CGFloat(n) * AppsView.logLineH + 12)
            if draw {
                Draw.fill(box, t["hover"], radius: 6)
                Draw.stroke(box, t["line"], radius: 6)
                let f = UITheme.mono(11)
                var ly = box.minY + 6 + AppsView.logLineH / 2
                if hidden > 0 {
                    Draw.text("… \(hidden) earlier line\(hidden == 1 ? "" : "s")", x: box.minX + 8, midY: ly, font: f, color: t["muted"])
                    ly += AppsView.logLineH
                }
                if tail.isEmpty { Draw.text("no output yet", x: box.minX + 8, midY: ly, font: f, color: t["muted"]) }
                for line in tail {
                    var stream = "out", text = line
                    if let sp = line.firstIndex(of: " "), ["out", "err", "sup"].contains(String(line[..<sp])) {
                        stream = String(line[..<sp]); text = String(line[line.index(after: sp)...])
                    } else if ["out", "err", "sup"].contains(line) { stream = line; text = "" }
                    let c: NSColor = stream == "sup" ? t["muted"] : stream == "err" ? t["err"] : t["text"]
                    var x = box.minX + 8
                    if stream == "sup" { x = Draw.text("▸ ", x: x, midY: ly, font: f, color: t["faint"]) }
                    Draw.text(text, x: x, midY: ly, font: f, color: c, maxWidth: max(0, box.maxX - 8 - x))
                    ly += AppsView.logLineH
                }
            }
            els.append((l.id, box))
            y = box.maxY + 6
        }
        els.append((i.id, CGRect(x: rect.minX, y: y0, width: rect.width, height: y - y0)))
        return y
    }
}

private extension String {
    func removingPrefix(_ p: String) -> String? { hasPrefix(p) ? String(dropFirst(p.count)) : nil }
}
