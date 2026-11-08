// The apps consent sheet (harness/apps/CONTRACTS.md §9.4, §12.3; bead f37). A security boundary:
// it draws exactly what the plan grants, per machine (roles, grants with a plain-language line,
// talk rules, exposed ports, secrets, link drivers with sha8), the plan's warnings and, for an
// update, what is new. Untick a grant to withhold it, then Approve or Cancel.
//
//   core ViewModel.consent (ConsentView) ──► ConsentOverlay.draw ──► element frames (ctl find / click)
//   Effect::AppConsentPrompt {plan} ──► ConsentSheet.present ──► extras (source, exposes) by app+version
//   click sheet.consent.grant:<node>:<grant> / .approve / .cancel ──► core apps::click (model answer)
//   Esc = Cancel, Return = Approve (when enabled): Intent::AppConsentAnswer
//
// Rules the sheet enforces (RootView forwards nothing else while it is open):
//   1. modal: clicks outside the sheet and plain keys are swallowed (never reach panes or core);
//   2. Approve is disabled while the plan has grants and none is ticked: its click is swallowed;
//   3. Cancel / Esc answers approved=false (the control plane installs nothing).
// Ids: `sheet.consent`, `sheet.consent.grant:<node>:<grant>`, `sheet.consent.approve`, `sheet.consent.cancel`.
import AppKit

/// Core `ViewModel.consent` (`mmux_model::apps::ConsentView`).
public struct ConsentSheetModel: Codable, Equatable, Sendable {
    public struct Grant: Codable, Equatable, Sendable {
        public var id: String
        public var node: String?
        public var grant: String?
        public var checked: Bool?
        /// New since the installed version.
        public var added: Bool?
        /// f52: core's plain-language line (agents.* grants); absent → `ConsentSheet.meaning`.
        public var meaning: String? = nil   // f52
        /// f52: flagged "powerful" (agents.approve).
        public var powerful: Bool? = nil   // f52
        /// f52: agents.tools: the declared tools (`name — description`).
        public var tools: [Line]? = nil   // f52
    }
    /// A talk / driver / secret line.
    public struct Line: Codable, Equatable, Sendable {
        public var text: String?
        public var added: Bool?
    }
    public struct Machine: Codable, Equatable, Sendable {
        public var node: String?
        public var roles: [String]?
        public var grants: [Grant]?
        public var talk: [Line]?
        public var drivers: [Line]?
        public var secrets: [Line]?
    }
    public var id: String
    public var app: String?
    public var version: String?
    public var grants: [Grant]?
    public var warnings: [String]?
    public var approve_id: String?
    public var cancel_id: String?
    public var machines: [Machine]?
    /// The plan's diff vs the installed version (`forge: pane.spawn`, `talk …`, `driver …`).
    public var added: [String]?
    public var removed: [String]?
    /// f63: the commands the app registers (`<app>.<name> — <title>`).
    public var commands: [Line]? = nil   // f63

    public var approveId: String { approve_id ?? "sheet.consent.approve" }
    public var cancelId: String { cancel_id ?? "sheet.consent.cancel" }
    var allGrants: [Grant] { grants ?? (machines ?? []).flatMap { $0.grants ?? [] } }
    /// Approve is enabled unless the plan asks for grants and every one is unticked.
    public var canApprove: Bool {
        let g = allGrants
        return g.isEmpty || g.contains { $0.checked ?? true }
    }
    /// An update (some of what is asked was granted before): only then are `added` items highlighted.
    /// A first install lists everything as added.
    public var isUpdate: Bool {
        let g = allGrants
        let talk = (machines ?? []).flatMap { $0.talk ?? [] }
        if !(removed ?? []).isEmpty { return true }
        if g.isEmpty && talk.isEmpty { return false }
        return g.contains { $0.added != true } || talk.contains { $0.added != true }
    }
}

public enum ConsentSheet {
    /// What the plan JSON carries beyond the view model: the bundle source and each machine's exposed ports.
    public struct Extras: Equatable {
        public var app = ""
        public var version = ""
        /// As staged: a folder or `git+https://…#<sha>`.
        public var source: String?
        /// node → `<role> <name> :<port>`.
        public var exposes: [String: [String]] = [:]
    }

    /// The newest prompt's extras (main thread).
    public private(set) static var extras: Extras?
    static let changed = Notification.Name("mmux.consent.extras")

    /// `app_consent` callback (Effect::AppConsentPrompt JSON `{plan}`): keep the extras and ask for attention
    /// when mmux is in the background (the sheet itself is drawn from the view model).
    public static func present(_ json: String) {
        let o = (try? JSONSerialization.jsonObject(with: Data(json.utf8))) as? [String: Any] ?? [:]
        let plan = o["plan"] as? [String: Any] ?? o
        extras = parse(plan)
        NotificationCenter.default.post(name: changed, object: nil)
        if !NSApp.isActive, NSApp.activationPolicy() == .regular { NSApp.requestUserAttention(.criticalRequest) }
    }

    static func parse(_ plan: [String: Any]) -> Extras {
        var e = Extras()
        e.app = plan["app"] as? String ?? ""
        e.version = plan["version"] as? String ?? ""
        e.source = (plan["source"] as? String).flatMap { $0.isEmpty ? nil : $0 }
        for (node, m) in plan["machines"] as? [String: Any] ?? [:] {
            let ex = ((m as? [String: Any])?["exposes"] as? [String] ?? []).filter { !$0.isEmpty }
            if !ex.isEmpty { e.exposes[node] = ex }
        }
        return e
    }

    /// `git+https://github.com/a/b#<sha>` → `github.com/a/b @ 1a2b3c4d`; a home folder → `~/…`.
    public static func sourceLabel(_ s: String) -> String {
        if s.hasPrefix("git+") {
            let rest = String(s.dropFirst(4))
            let (url, sha) = rest.firstIndex(of: "#").map { (String(rest[..<$0]), String(rest[rest.index(after: $0)...])) } ?? (rest, "")
            var u = url
            for p in ["https://", "ssh://", "file://", "git@"] where u.hasPrefix(p) { u = String(u.dropFirst(p.count)) }
            if u.hasSuffix(".git") { u = String(u.dropLast(4)) }
            return sha.isEmpty ? u : "\(u) @ \(sha.prefix(8))"
        }
        let home = NSHomeDirectory()
        return s.hasPrefix(home + "/") ? "~" + s.dropFirst(home.count) : s
    }

    /// What a grant lets the app do, in plain words.
    public static func meaning(_ grant: String) -> String {
        if grant.hasPrefix("secrets:") { return "read the secret \(grant.dropFirst(8))" }
        switch grant {
        case "pane.spawn": return "open terminals"
        case "pane.read": return "read what terminals show"
        case "pane.write": return "type into terminals"
        case "agents.read": return "see coding agents' state"
        case "fs.read": return "read files"
        case "net": return "use the network"
        case "kv": return "keep shared data"
        case "queue": return "use work queues"
        case "stream": return "open byte streams"
        default: return ""
        }
    }

    /// `name sha256:<64 hex>` → `name sha256:1a2b3c4d`.
    static func driverLabel(_ s: String) -> String {
        guard let r = s.range(of: "sha256:") else { return s }
        let hex = s[r.upperBound...].prefix { $0.isHexDigit }
        return String(s[..<r.upperBound]) + String(hex.prefix(8)) + String(s[r.upperBound...].dropFirst(hex.count))
    }

    static func answer(_ m: ConsentSheetModel, approved: Bool) -> String {
        Intents.appsConsent(approved: approved) // f62: `apps consent approve|cancel`
    }

    /// Keys while the sheet is open: Esc = Cancel, Return = Approve (when enabled), ↑/↓/page keys scroll,
    /// ⌘-keys pass, everything else is swallowed. True = taken.
    @MainActor
    public static func key(_ e: NSEvent, overlay: ConsentOverlay, sink: CoreSink?) -> Bool {
        guard let m = overlay.model, !overlay.isHidden else { return false }
        if e.modifierFlags.contains(.command) { return false }
        guard e.type == .keyDown else { return true }
        switch e.keyCode {
        case 53: sink?.dispatch(answer(m, approved: false))           // esc: Cancel
        case 36, 76: if m.canApprove { sink?.dispatch(answer(m, approved: true)) }   // return / enter: the default button
        case 126: overlay.scroll(by: 40)
        case 125: overlay.scroll(by: -40)
        case 116: overlay.scroll(by: overlay.page)
        case 121: overlay.scroll(by: -overlay.page)
        default: break
        }
        return true
    }
}

/// The sheet, drawn over the window (like the connect sheet).
public final class ConsentOverlay: ChromeView {
    public var model: ConsentSheetModel? {
        didSet {
            guard oldValue != model else { return }
            if oldValue?.app != model?.app || oldValue?.version != model?.version { offset = 0 }
            // a tick changes no geometry: keep the frames (ctl click right after a toggle) until the next draw
            if model == nil { elements = [] }
            needsDisplay = true
        }
    }
    /// List scroll offset (points from the top of the list).
    private(set) var offset: CGFloat = 0
    private var maxOffset: CGFloat = 0
    private(set) var page: CGFloat = 200
    private var observer: NSObjectProtocol?

    public override init(frame: NSRect) {
        super.init(frame: frame)
        observer = NotificationCenter.default.addObserver(forName: ConsentSheet.changed, object: nil, queue: .main) { [weak self] _ in
            MainActor.assumeIsolated { self?.needsDisplay = true }
        }
    }
    required init?(coder: NSCoder) { fatalError() }

    /// Positive `dy` scrolls up (towards the top), like a wheel's `scrollingDeltaY`.
    public func scroll(by dy: CGFloat) {
        let o = min(max(0, offset - dy), maxOffset)
        guard o != offset else { return }
        offset = o
        needsDisplay = true
    }

    /// Whether a click on `id` may reach core: an enabled control of this sheet only.
    public func allows(_ id: String?) -> Bool {
        guard let m = model, !isHidden else { return true }
        guard let id, id.hasPrefix("sheet.consent") else { return false }
        if id == m.approveId { return m.canApprove }
        return id == m.cancelId || id.hasPrefix("sheet.consent.grant:")
    }

    // MARK: layout

    static let width: CGFloat = 580
    static let maxHeight: CGFloat = 640
    static let pad: CGFloat = 22

    enum Row {
        case machine(String, [String])
        case grant(ConsentSheetModel.Grant)
        case line(String, String, Bool)   // label, text, added
        case none
        case gap(CGFloat)
        case rule
        case note(String, String)          // token, text

        var height: CGFloat {
            switch self {
            case .machine: return 30
            case .grant: return 28
            case .line: return 21
            case .none: return 21
            case .gap(let h): return h
            case .rule: return 17
            case .note: return 22
            }
        }
    }

    func rows(_ m: ConsentSheetModel, extras: ConsentSheet.Extras?) -> [Row] {
        var out: [Row] = []
        let update = m.isUpdate
        for (i, mc) in (m.machines ?? []).enumerated() {
            let node = mc.node ?? ""
            if i > 0 { out.append(.rule) }
            out.append(.machine(node, mc.roles ?? []))
            let grants = mc.grants ?? []
            for g in grants {
                out.append(.grant(g))
                for l in g.tools ?? [] { out.append(.line("tool", l.text ?? "", update && l.added == true)) }   // f52: agents.tools names
            }
            for l in mc.talk ?? [] { out.append(.line("talks", l.text ?? "", update && l.added == true)) }
            for x in extras?.exposes[node] ?? [] { out.append(.line("exposes", x, false)) }
            for l in mc.secrets ?? [] { out.append(.line("secret", l.text ?? "", update && l.added == true)) }
            for l in mc.drivers ?? [] { out.append(.line("driver", ConsentSheet.driverLabel(l.text ?? ""), update && l.added == true)) }
            if grants.isEmpty && (mc.talk ?? []).isEmpty && (mc.secrets ?? []).isEmpty && (mc.drivers ?? []).isEmpty
                && (extras?.exposes[node] ?? []).isEmpty { out.append(.none) }
        }
        let cmds = (m.commands ?? []).filter { !($0.text ?? "").isEmpty }   // f63
        if !cmds.isEmpty { out.append(.rule) }   // f63
        for l in cmds { out.append(.line("command", l.text ?? "", false)) }   // f63: palette / keys / `mmux commands`
        let removed = (m.removed ?? []).filter { !$0.isEmpty }
        let warnings = (m.warnings ?? []).filter { !$0.isEmpty }
        if !removed.isEmpty || !warnings.isEmpty { out.append(.gap(10)) }
        for r in removed { out.append(.note("muted", "no longer asked: \(r)")) }
        for w in warnings { out.append(.note("warn", w)) }
        return out
    }

    // MARK: draw

    public override func draw(_ dirty: NSRect) {
        guard let m = model else { elements = []; return }
        let t = theme
        Draw.fill(bounds, CSSColor.parse(t.isLight ? "rgba(20,22,30,.22)" : "rgba(10,11,16,.42)"))
        let pad = Self.pad
        let w = min(Self.width, bounds.width - 32)
        let extras = ConsentSheet.extras.flatMap { $0.app == (m.app ?? "") && $0.version == (m.version ?? "") ? $0 : nil }
        let rows = rows(m, extras: extras)
        let update = m.isUpdate
        var newCount = 0
        if update {
            let lines: [ConsentSheetModel.Line] = (m.machines ?? []).flatMap { mc -> [ConsentSheetModel.Line] in (mc.talk ?? []) + (mc.secrets ?? []) + (mc.drivers ?? []) }
            newCount = m.allGrants.filter { $0.added == true }.count + lines.filter { $0.added == true }.count
        }
        let source = extras?.source.map(ConsentSheet.sourceLabel)
        // header: title, source, what to do
        let headH: CGFloat = 20 + 22 + (source != nil ? 19 : 0) + 22 + 14
        let footH: CGFloat = 1 + 14 + 30 + 16
        let listH = rows.reduce(0) { $0 + $1.height } + 6
        let maxH = min(Self.maxHeight, bounds.height - 24)
        let viewH = max(60, min(listH, maxH - headH - footH))
        let h = headH + viewH + footH
        let r = CGRect(x: ((bounds.width - w) / 2).rounded(), y: max(12, min(80, (bounds.height - h) / 2)).rounded(), width: w, height: h)
        Draw.popover(r, theme: t, radius: 12)
        var els: [(String, CGRect)] = [(m.id, r)]

        var y = r.minY + 20
        let app = m.app ?? "app"
        let verb = update ? "Update \(app) to" : "Install \(app)"
        let tx = Draw.text(verb, x: r.minX + pad, midY: y + 10, font: UITheme.sans(15, .semibold), color: t["fg"])
        if let v = m.version, !v.isEmpty {
            Draw.text(v, x: tx + 7, midY: y + 10.5, font: UITheme.mono(12.5), color: t["muted"])
        }
        y += 22
        if let s = source {
            let fx = Draw.text("from", x: r.minX + pad, midY: y + 9, font: UITheme.sans(12), color: t["faint"])
            Draw.text(s, x: fx + 5, midY: y + 9, font: UITheme.mono(11.5), color: t["muted"], maxWidth: r.maxX - pad - fx - 5)
            y += 19
        }
        let ask = update
            ? (newCount == 1 ? "1 new item is highlighted. Untick a permission to withhold it." : "\(newCount) new items are highlighted. Untick a permission to withhold it.")
            : "It asks for this on each machine. Untick a permission to withhold it."
        Draw.text(ask, x: r.minX + pad, midY: y + 12, font: UITheme.sans(12.5), color: t["muted"], maxWidth: w - 2 * pad)
        y += 22 + 14

        // the list, clipped and scrolled
        let list = CGRect(x: r.minX, y: y, width: w, height: viewH)
        maxOffset = max(0, listH - viewH)
        offset = min(offset, maxOffset)
        page = max(40, viewH - 40)
        Draw.hline(list.minY, x0: r.minX + 1, x1: r.maxX - 1, t["line2"])
        NSGraphicsContext.saveGraphicsState()
        NSBezierPath(rect: list).addClip()
        var ry = list.minY + 6 - offset
        let lx = r.minX + pad, rx = r.maxX - pad
        for row in rows {
            let rh = row.height
            defer { ry += rh }
            guard ry + rh > list.minY - 1, ry < list.maxY + 1 else { continue }
            let mid = ry + rh / 2
            switch row {
            case .machine(let node, let roles):
                let nx = Draw.text(node, x: lx, midY: mid + 2, font: UITheme.sans(13, .semibold), color: t["fg"])
                if !roles.isEmpty {
                    Draw.text((roles.count == 1 ? "role " : "roles ") + roles.joined(separator: ", "), x: nx + 10, midY: mid + 2.5,
                              font: UITheme.mono(11), color: t["faint"], maxWidth: rx - nx - 10)
                }
            case .grant(let g):
                let on = g.checked ?? true
                let added = update && g.added == true
                let rowR = CGRect(x: lx - 8, y: ry + 2, width: rx - lx + 16, height: rh - 4)
                if added { Draw.fill(rowR, t["warn"].withAlphaComponent(t.isLight ? 0.12 : 0.10), radius: 6) }
                let cb = CGRect(x: lx, y: (mid - 7).rounded(), width: 14, height: 14)
                if on {
                    Draw.fill(cb, t["fn"], radius: 3.5)
                    let ck = "✓", f = UITheme.sans(10.5, .bold)
                    Draw.text(ck, x: cb.midX - Draw.width(ck, f) / 2, midY: cb.midY, font: f, color: CSSColor.bestInk(on: t["fn"]))
                } else {
                    Draw.stroke(cb, t["muted"], radius: 3.5, width: 1)
                }
                let grant = g.grant ?? ""
                let gx = Draw.text(grant, x: cb.maxX + 10, midY: mid, font: UITheme.mono(12, .medium), color: on ? t["fg"] : t["faint"])
                let powerful = g.powerful == true   // f52
                let tagW: CGFloat = (added ? 40 : 0) + (powerful ? 74 : 0)   // f52: + powerful
                let meaning = g.meaning.flatMap { $0.isEmpty ? nil : $0 } ?? ConsentSheet.meaning(grant)   // f52: core's line first
                if !meaning.isEmpty {
                    Draw.text("— " + meaning, x: gx + 8, midY: mid, font: UITheme.sans(12.5), color: on ? t["muted"] : t["faint"],
                              maxWidth: rx - tagW - gx - 8)
                }
                if added { tag("new", right: rx, midY: mid) }
                if powerful { tag("powerful", right: rx - (added ? 40 : 0), midY: mid, token: "err") }   // f52
                // the whole row is the click target (Fitts): checkbox + words
                let vis = rowR.intersection(list)
                if vis.height >= rowR.height / 2 { els.append((g.id, vis)) }
            case .line(let label, let text, let added):
                if added { Draw.fill(CGRect(x: lx - 8, y: ry + 1, width: rx - lx + 16, height: rh - 2), t["warn"].withAlphaComponent(t.isLight ? 0.12 : 0.10), radius: 6) }
                Draw.text(label, x: lx + 24, midY: mid, font: UITheme.sans(11.5), color: t["faint"])
                Draw.text(text, x: lx + 84, midY: mid, font: UITheme.mono(11.5), color: t["text"], maxWidth: rx - (added ? 40 : 0) - lx - 84)
                if added { tag("new", right: rx, midY: mid) }
            case .none:
                Draw.text("runs here with no permissions", x: lx + 24, midY: mid, font: UITheme.sans(12), color: t["faint"])
            case .gap:
                break
            case .rule:
                Draw.hline((ry + rh / 2).rounded(), x0: lx, x1: rx, t["line"])
            case .note(let token, let text):
                let c = t[token]
                Draw.text(token == "warn" ? "▲" : "–", x: lx, midY: mid, font: UITheme.sans(10.5), color: c)
                Draw.text(text, x: lx + 18, midY: mid, font: UITheme.sans(12), color: token == "warn" ? c : t["muted"], maxWidth: rx - lx - 18)
            }
        }
        NSGraphicsContext.restoreGraphicsState()
        // more above / below: a hairline shadow edge and a thin scroll bar
        if maxOffset > 0 {
            let bh = max(24, viewH * viewH / listH)
            let by = list.minY + (viewH - bh) * (offset / maxOffset)
            Draw.fill(CGRect(x: r.maxX - 7, y: by + 2, width: 3, height: bh - 4), t["line2"], radius: 1.5)
            if offset < maxOffset { Draw.fill(CGRect(x: r.minX + 1, y: list.maxY - 10, width: w - 2, height: 10), t["pop"].withAlphaComponent(0.6)) }
        }

        // footer
        let fy = list.maxY
        Draw.hline(fy, x0: r.minX + 1, x1: r.maxX - 1, t["line2"])
        let bf = UITheme.sans(12.5, .medium)
        let enabled = m.canApprove
        let approve = update ? "Approve update" : "Approve"
        let aw = Draw.width(approve, bf) + 30
        let ar = CGRect(x: r.maxX - pad - aw, y: fy + 15, width: aw, height: 30)
        Draw.fill(ar, enabled ? t["fn"] : t["line2"], radius: 7)
        Draw.text(approve, x: ar.minX + 15, midY: ar.midY, font: bf, color: enabled ? CSSColor.bestInk(on: t["fn"]) : t["faint"])
        let cw = Draw.width("Cancel", bf) + 30
        let cr = CGRect(x: ar.minX - 10 - cw, y: ar.minY, width: cw, height: 30)
        Draw.stroke(cr, t["line2"], radius: 7)
        Draw.text("Cancel", x: cr.minX + 15, midY: cr.midY, font: bf, color: t["fg"])
        let all = m.allGrants
        let on = all.filter { $0.checked ?? true }.count
        let summary = all.isEmpty ? "No permissions asked"
            : enabled ? "\(on) of \(all.count) permission\(all.count == 1 ? "" : "s") granted"
            : "Tick at least one permission to approve"
        Draw.text(summary, x: r.minX + pad, midY: ar.midY, font: UITheme.sans(12), color: enabled ? t["faint"] : t["warn"], maxWidth: cr.minX - r.minX - pad - 10)
        els.append((m.cancelId, cr))
        els.append((m.approveId, ar))
        elements = els
    }

    private func tag(_ s: String, right: CGFloat, midY: CGFloat, token: String = "warn") {   // f52: + token
        let f = UITheme.sans(10.5, .semibold)
        let w = Draw.width(s, f) + 12
        let r = CGRect(x: right - w, y: (midY - 8).rounded(), width: w, height: 16)
        Draw.fill(r, theme[token].withAlphaComponent(0.22), radius: 8)
        Draw.text(s, x: r.minX + 6, midY: r.midY, font: f, color: theme.isLight ? theme["fg"] : theme[token])
    }
}
