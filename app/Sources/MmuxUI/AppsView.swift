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
// Live settings (`mmux apps config`): an app with `[config]` has a Settings action; open, a box under its actions
// is the form core generates from the schema (`SettingsView`): a scope popup (All machines / each machine),
// then one row per key: the key, its control (int/float/string: a field; a click asks for the value through
// core's prompt; bool: a switch; enum: a popup), Reset when the value is set at this scope, the description and
// where the value comes from. Every edit is a core command (`apps set|unset|scope`); the popups list core's
// commands and report `insp.apps.menu` as the click so core runs nothing else.
//
//       ┌ Settings  [All machines ▾] ──────────────────┐   insp.apps.settings:<app> · insp.apps.settings.scope:<app>
//       │ max_agents                   [ 3        ] Reset│ insp.apps.setting:<app>/<key> · insp.apps.setting.reset:…
//       │ Agents this machine runs at once               │ help (description)
//       │ set for all machines · int 1–8                 │ source · detail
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
        /// Live settings: the open Settings form (core `SettingsView`).
        public var settings: Settings? = nil
    }
    /// Core `SettingsView`: an app's open Settings form.
    public struct Settings: Codable, Equatable, Sendable {
        public var id: String
        public var scope: Scope?
        public var fields: [Field]?
    }
    /// Core `ScopeView`: which machine the form shows and edits.
    public struct Scope: Codable, Equatable, Sendable {
        public var id: String
        public var label: String?
        /// `*` = all machines.
        public var value: String?
        public var options: [ScopeOption]?
    }
    public struct ScopeOption: Codable, Equatable, Sendable {
        public var value: String
        public var label: String?
        /// The core command choosing it (`apps scope <app> <value>`).
        public var command: String?
        public var selected: Bool?
    }
    /// Core `SettingView`: one `[config]` key.
    public struct Field: Codable, Equatable, Sendable {
        public var id: String
        public var key: String
        /// int | float | bool | enum | string
        public var kind: String?
        /// The value at this scope as text (empty: none).
        public var value: String?
        /// default | all machines | this machine
        public var source: String?
        public var overridden: Bool?
        public var reset_id: String?
        public var help: String?
        public var detail: String?
        public var choices: [String]?
        /// Core commands, one per choice (`apps set …`).
        public var choice_commands: [String]?
        public var per_machine: Bool?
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

    /// The id reported for a click that opened a settings popup: core runs nothing for it (registry ALLOWED).
    static let menuId = "insp.apps.menu"

    /// f43: a click on an Apps element goes to core as is (its route: `apps toggle|select|ask|cancel|…`).
    /// Live settings: the scope and an enum field pop up their choices here (each item a core command);
    /// the click is then reported as `insp.apps.menu`.
    @discardableResult
    static func click(_ id: String?, model: AppsViewModel?, sink: CoreSink?) -> String? {
        guard let id, id.hasPrefix("insp.apps.") else { return nil }
        redraw()
        guard let items = AppsView.menuItems(id, model: model), !items.isEmpty else { return nil }
        let shown = MainActor.assumeIsolated { AppsView.popup(id, items: items, sink: sink) }
        return shown ? AppsView.menuId : nil
    }

    /// The popup of a settings scope or enum field: (label, core command, checked); nil = not one.
    static func menuItems(_ id: String, model: AppsViewModel?) -> [(String, String, Bool)]? {
        for r in model?.rows ?? [] {
            guard let st = r.settings else { continue }
            if let sc = st.scope, sc.id == id {
                return (sc.options ?? []).compactMap { o in o.command.map { (o.label ?? o.value, $0, o.selected == true) } }
            }
            if let f = st.fields?.first(where: { $0.id == id }), f.kind == "enum" {
                let cmds = f.choice_commands ?? []
                return zip(f.choices ?? [], cmds).map { ($0.0, $0.1, $0.0 == f.value) }
            }
        }
        return nil
    }

    /// Pops a menu under the element; the chosen item's command goes to core. false = nothing to show at.
    @MainActor
    static func popup(_ id: String, items: [(String, String, Bool)], sink: CoreSink?) -> Bool {
        guard let v = view, let r = (v as? ChromeView)?.elements.first(where: { $0.0 == id })?.1 else { return false }
        let menu = NSMenu()
        let target = MenuTarget(sink: sink)
        for (label, cmd, on) in items {
            let it = NSMenuItem(title: label, action: #selector(MenuTarget.pick(_:)), keyEquivalent: "")
            it.target = target
            it.representedObject = cmd
            it.state = on ? .on : .off
            menu.addItem(it)
        }
        menu.popUp(positioning: nil, at: CGPoint(x: r.minX, y: r.maxY + 2), in: v)
        _ = target   // alive until the menu closed (popUp returns then)
        return true
    }

    final class MenuTarget: NSObject {
        weak var sink: CoreSink?
        init(sink: CoreSink?) { self.sink = sink }
        @objc func pick(_ item: NSMenuItem) {
            guard let cmd = item.representedObject as? String else { return }
            sink?.dispatch(Intents.command(cmd))
        }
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
        default: return "muted"
        }
    }

    /// Theme token for an instance state. `starting` (process up, not serving yet) is never green.
    static func stateToken(_ s: String?) -> String {
        switch s {
        case "running": return "ok"
        case "starting": return "fn"
        case "backoff", "restarting", "stopping": return "warn"
        case "failed": return "err"
        default: return "muted"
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
            Draw.text(open ? "▾" : "▸", x: p, midY: mid, font: UITheme.sans(10), color: t["muted"])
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
                Draw.stroke(cr, t.input, radius: 5)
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
                let on = a.id.hasPrefix("insp.apps.action:settings:") && r.settings != nil
                if draw {
                    if on { Draw.fill(br, t["sel"], radius: 5) }
                    Draw.text(label, x: x, midY: mid, font: bf, color: a.id.hasPrefix("insp.apps.action:panel:") ? t["fn"] : on ? t["fg"] : t["muted"])
                }
                els.append((a.id, br))
                x += bw + 16
            }
            y += 24
        }

        // live settings: the form core built from the app's [config]
        if let st = r.settings {
            y = layoutSettings(st, y: y, x1: x1, right: right, t: t, draw: draw, els: &els)
        }

        // instances
        if open {
            y += 2
            for i in insts { y = layoutInstance(i, y: y, x1: x1, p: p, right: right, t: t, draw: draw, els: &els) }
        }
        els.append((r.id, CGRect(x: p - 8, y: y0, width: right - p + 16, height: y - y0)))
        return y
    }

    /// The Settings form: a box like the log viewer's, the scope popup in its header, one row per key.
    private func layoutSettings(_ st: AppsViewModel.Settings, y y0: CGFloat, x1: CGFloat, right: CGFloat, t: UITheme, draw: Bool,
                                els: inout [(String, CGRect)]) -> CGFloat {
        let box = CGRect(x: x1 - 8, y: y0 + 2, width: right - x1 + 8, height: 0)
        let inL = box.minX + 10, inR = box.maxX - 10
        var y = box.minY + 6
        let bf = UITheme.sans(11.5, .medium)
        let fields = st.fields ?? []
        // measure first: the box is drawn under the rows
        var rows: [(AppsViewModel.Field, CGFloat)] = []
        var h: CGFloat = 26
        for f in fields {
            var rh: CGFloat = 24
            if let help = f.help, !help.isEmpty { rh += 15 }
            rh += 15
            rows.append((f, rh))
            h += rh + 4
        }
        let frame = CGRect(x: box.minX, y: box.minY, width: box.width, height: h + 6)
        if draw {
            Draw.fill(frame, t["hover"], radius: 6)
            Draw.stroke(frame, t["line"], radius: 6)
        }
        els.append((st.id, frame))

        // header: Settings · [scope ▾]
        let mid = y + 10
        if draw { Draw.text("Settings", x: inL, midY: mid, font: UITheme.sans(12, .semibold), color: t["fg"]) }
        if let sc = st.scope {
            let label = (sc.label ?? "All machines") + "  ▾"
            let sx = inL + Draw.width("Settings", UITheme.sans(12, .semibold)) + 12
            let sw = Draw.width(label, bf) + 16
            let sr = CGRect(x: sx, y: mid - 10, width: min(sw, max(0, inR - sx)), height: 20)
            if draw {
                Draw.stroke(sr, t.input, radius: 5)
                Draw.text(label, x: sr.minX + 8, midY: sr.midY, font: bf, color: sc.value == "*" ? t["muted"] : t["fn"], maxWidth: max(0, sr.width - 12))
            }
            els.append((sc.id, sr))
        }
        y += 26

        let resetW = Draw.width("Reset", bf) + 10
        let ctlR = inR - resetW - 6
        for (f, rh) in rows {
            let m1 = y + 11
            let kind = f.kind ?? "string"
            let value = f.value ?? ""
            // the control, right-aligned before the reset column
            let cw: CGFloat = kind == "bool" ? 30 : min(150, max(60, (ctlR - inL) * 0.45))
            let cr = CGRect(x: ctlR - cw, y: m1 - 10, width: cw, height: 20)
            if draw {
                Draw.text(f.key, x: inL, midY: m1, font: UITheme.mono(11.5), color: t["fg"], maxWidth: max(0, cr.minX - 8 - inL))
                switch kind {
                case "bool":
                    let on = value == "true"
                    let sw = CGRect(x: cr.minX + 2, y: m1 - 7, width: 26, height: 14)
                    if on { Draw.fill(sw, t["ok"].withAlphaComponent(0.85), radius: 7) } else { Draw.stroke(sw, t.input, radius: 7) }
                    let k: CGFloat = 10
                    let kx = on ? sw.maxX - k - 2 : sw.minX + 2
                    Draw.fill(CGRect(x: kx, y: sw.midY - k / 2, width: k, height: k), on ? t["insp"] : t["muted"], radius: k / 2)
                case "enum":
                    Draw.stroke(cr, t.input, radius: 5)
                    let ax = Draw.textRight("▾", right: cr.maxX - 7, midY: cr.midY, font: UITheme.sans(10), color: t["muted"])
                    Draw.text(value, x: cr.minX + 8, midY: cr.midY, font: UITheme.mono(11), color: t["text"], maxWidth: max(0, ax - 6 - cr.minX - 8))
                default:
                    Draw.fill(cr, t["insp"].withAlphaComponent(0.5), radius: 5)
                    Draw.stroke(cr, t.input, radius: 5)
                    let font = kind == "string" ? UITheme.mono(11) : AppsView.num(11.5)
                    if value.isEmpty { Draw.text("not set", x: cr.minX + 8, midY: cr.midY, font: UITheme.sans(11), color: t["muted"]) }
                    else { Draw.text(value, x: cr.minX + 8, midY: cr.midY, font: font, color: t["text"], maxWidth: max(0, cr.width - 16)) }
                }
            }
            els.append((f.id, cr))
            if let rid = f.reset_id {
                let rr = CGRect(x: inR - resetW, y: m1 - 10, width: resetW, height: 20)
                if draw { Draw.text("Reset", x: rr.minX + 5, midY: rr.midY, font: bf, color: t["muted"]) }
                els.append((rid, rr))
            }
            var ly = y + 24 + 7
            if let help = f.help, !help.isEmpty {
                if draw { Draw.text(help, x: inL, midY: ly, font: UITheme.sans(11.5), color: t["text"], maxWidth: max(0, inR - inL)) }
                ly += 15
            }
            if draw {
                let src: String
                switch f.source {
                case "this machine": src = "set on this machine"
                case "all machines": src = "set for all machines"
                default: src = "default"
                }
                let line = [src, f.detail ?? ""].filter { !$0.isEmpty }.joined(separator: " · ")
                Draw.text(line, x: inL, midY: ly, font: UITheme.sans(10.5), color: f.overridden == true ? t["fn"] : t["muted"], maxWidth: max(0, inR - inL))
            }
            y += rh + 4
        }
        return frame.maxY + 6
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
                rx = Draw.textRight(" · ", right: rx, midY: mid1, font: UITheme.sans(11.5), color: t.decor)
            }
            let quiet = st == "running" || old || st == "stopped" || st == "unknown"
            rx = Draw.textRight(st, right: rx, midY: mid1, font: AppsView.num(11.5, quiet ? .regular : .medium), color: quiet ? (old ? t["muted"] : t["muted"]) : c)   // f43: tabular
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
                if x > x2 { x = Draw.text(" · ", x: x, midY: mid2, font: UITheme.sans(11), color: t.decor, maxWidth: max(0, lim - x)) }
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
                    if stream == "sup" { x = Draw.text("▸ ", x: x, midY: ly, font: f, color: t["muted"]) }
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
