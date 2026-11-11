// The apps consent sheet (harness/apps/CONTRACTS.md §9.4, §12.3; bead f37). A security boundary:
// it draws exactly what the plan grants, per machine (roles, grants with a plain-language line,
// talk rules, exposed ports, secrets, link drivers with sha8), the plan's warnings and, for an
// update, what is new. Untick a grant to withhold it, then Approve or Cancel.
//
//   core ViewModel.consent (ConsentView) ──► ConsentOverlay.draw ──► element frames (ctl find / click)
//   Effect::AppConsentPrompt {plan} ──► ConsentSheet.present ──► extras (source, exposes) by app+version
//   click sheet.consent.grant:<node>:<grant> / .approve / .cancel ──► core apps::click (model answer)
//   Esc = Cancel, ⌘↩ = Approve (when enabled), Tab / ⇧Tab = next / previous permission, Space = tick it
//
// Rules the sheet enforces (RootView forwards nothing else while it is open):
//   1. modal: clicks outside the sheet and plain keys are swallowed (never reach panes or core);
//   2. Approve is disabled until the list has been seen to its end (f43; it no longer needs a ticked
//      permission: none ticked = install without the optional ones): its click is swallowed;
//   3. Cancel / Esc answers approved=false (the control plane installs nothing);
//   4. f43 (Diptych P0/P1): no default button (Return does nothing: a sheet that pops up while you type must not
//      take a keystroke as consent); keys are ignored for 1 s after it appears; core starts new powerful grants
//      unticked and the summary (powerful grants, warnings) is pinned above the list.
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
    /// f43: pinned above the list: powerful grants (`added` false) and warnings (`added` true).
    public var summary: [Line]? = nil   // f43
    /// Scheduled job roles in plain words (`sheet.consent.schedule:<role>`).
    public struct Schedule: Codable, Equatable, Sendable {
        public var id: String?
        public var role: String?
        /// `every day at 03:00 local on machines labelled devbox (3 now)`.
        public var text: String?
        /// `runs ./backup.sh · up to 5m late per machine · …`.
        public var detail: String?
    }
    public var schedules: [Schedule]? = nil
    /// The app's blob store in plain words (`blobs: up to 256 MB per machine · …`, docs/apps.md §16).
    public var blobs: Line? = nil

    public var approveId: String { approve_id ?? "sheet.consent.approve" }
    public var cancelId: String { cancel_id ?? "sheet.consent.cancel" }
    var allGrants: [Grant] { grants ?? (machines ?? []).flatMap { $0.grants ?? [] } }
    /// f43 (Diptych P2): Approve with nothing ticked installs the app with no optional permissions (new powerful
    /// grants start unticked, so a plan of only those must still be installable). The sheet gates on "seen to the end".
    public var canApprove: Bool { true }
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

    /// f43: `apps consent toggle <node>:<grant>`.
    static func toggle(_ grantId: String) -> String {
        Intents.commands([Intents.cmd("apps", ["consent": ["toggle": String(grantId.dropFirst("sheet.consent.grant:".count))]])])
    }

    /// Keys while the sheet is open: Esc = Cancel, ⌘↩ = Approve (when enabled), Tab / ⇧Tab move the focus over the
    /// permissions, Space ticks the focused one, ↑/↓/page keys scroll, other ⌘-keys pass, everything else is
    /// swallowed (f43: Return is not Approve; nothing but ⌘-keys counts for the first second). True = taken.
    @MainActor
    public static func key(_ e: NSEvent, overlay: ConsentOverlay, sink: CoreSink?) -> Bool {
        guard let m = overlay.model, !overlay.isHidden else { return false }
        if e.modifierFlags.contains(.command) {   // f43: ⌘↩ approves; other ⌘-keys pass
            guard e.keyCode == 36 || e.keyCode == 76 else { return false }
            if e.type == .keyDown, overlay.settled, overlay.canApprove { sink?.dispatch(answer(m, approved: true)) }
            return true
        }
        guard e.type == .keyDown, overlay.settled else { return true }   // f43: typed-ahead keys never answer
        switch e.keyCode {
        case 53: sink?.dispatch(answer(m, approved: false))           // esc: Cancel
        case 48: overlay.moveFocus(e.modifierFlags.contains(.shift) ? -1 : 1)   // f43: tab / shift-tab
        case 49: if let id = overlay.focusedGrant { sink?.dispatch(toggle(id)) }   // f43: space ticks the focused permission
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
            if oldValue?.app != model?.app || oldValue?.version != model?.version {
                offset = 0; seenEnd = false; focus = nil; appeared = Date()   // f43
            }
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
        if offset >= maxOffset - 1 { seenEnd = true }   // f43
        needsDisplay = true
    }

    // f43 (Diptych P0/P1): Approve waits until the whole list has been on screen; keys wait 1 s after the sheet
    // appears; Tab / Space move over and tick the permissions.
    private(set) var seenEnd = false   // f43
    private var appeared = Date()   // f43
    var settled: Bool { Date().timeIntervalSince(appeared) >= (ProcessInfo.processInfo.environment["MMUX_CONSENT_SETTLE_MS"].flatMap(Double.init) ?? 1000) / 1000 }   // f43
    var canApprove: Bool { (model?.canApprove ?? false) && seenEnd }   // f43
    private var focus: Int?   // f43: index into the grants, in drawn order
    private var grantTops: [String: CGFloat] = [:]   // f43: list-relative top of each grant row (for scroll-into-view)
    var focusedGrant: String? { focus.flatMap { i in model?.allGrants.indices.contains(i) == true ? model?.allGrants[i].id : nil } }   // f43
    func moveFocus(_ d: Int) {   // f43
        let n = model?.allGrants.count ?? 0
        guard n > 0 else { return }
        focus = ((focus ?? (d > 0 ? -1 : n)) + d + n) % n
        if let id = focusedGrant, let top = grantTops[id] {
            if top - offset < 0 { scroll(by: offset - top) } else if top + 40 - offset > page + 40 { scroll(by: -(top + 40 - offset - page - 40)) }
        }
        needsDisplay = true
    }

    /// Whether a click on `id` may reach core: an enabled control of this sheet only.
    public func allows(_ id: String?) -> Bool {
        guard let m = model, !isHidden else { return true }
        guard let id, id.hasPrefix("sheet.consent") else { return false }
        if id == m.approveId { return canApprove }   // f43: + seen to the end
        return id == m.cancelId || id.hasPrefix("sheet.consent.grant:")
    }

    // MARK: layout

    static let width: CGFloat = 580
    static let maxHeight: CGFloat = 640
    static let pad: CGFloat = 22

    // f43: a security sheet never truncates what it asks for: grant meanings, tool descriptions, talk lines and
    // warnings wrap onto more lines (rows grow by `step` per extra line) instead of ending in `…`.
    static let grantFont = UITheme.mono(12, .medium)
    static let meaningFont = UITheme.sans(12.5)
    static let lineFont = UITheme.mono(11.5)
    static let noteFont = UITheme.sans(12)
    static let step: CGFloat = 16

    enum Row {
        case machine(String, [String])
        case grant(ConsentSheetModel.Grant, [String], Bool)   // f43: meaning lines, inline (first line beside the name)
        case line(String, [String], Bool)   // label, text lines (f43: wrapped), added
        case none
        case gap(CGFloat)
        case rule
        case note(String, [String])          // token, text lines (f43: wrapped)
        case job(String, [String])           // scheduled job: element id, text lines (role: when; then its detail)

        var height: CGFloat {
            switch self {
            case .machine: return 30
            case .grant(_, let l, let inline): return 28 + ConsentOverlay.step * CGFloat(max(0, l.count - (inline ? 1 : 0)))   // f43
            case .line(_, let l, _): return 21 + ConsentOverlay.step * CGFloat(max(0, l.count - 1))   // f43
            case .none: return 21
            case .gap(let h): return h
            case .rule: return 17
            case .note(_, let l): return 22 + ConsentOverlay.step * CGFloat(max(0, l.count - 1))   // f43
            case .job(_, let l): return 21 + ConsentOverlay.step * CGFloat(max(0, l.count - 1))
            }
        }
    }

    /// f43: word-wrap with no line cap (a word wider than the line is broken by characters).
    static func wrap(_ s: String, font: NSFont, width: CGFloat) -> [String] {
        guard width > 20, Draw.width(s, font) > width else { return [s] }
        var out: [String] = []
        var cur = ""
        for word in s.split(separator: " ").map(String.init) {
            let next = cur.isEmpty ? word : cur + " " + word
            if Draw.width(next, font) <= width { cur = next; continue }
            if !cur.isEmpty { out.append(cur) }
            cur = word
            while Draw.width(cur, font) > width, cur.count > 1 {   // a long token (sha, path): break it
                var head = ""
                for ch in cur { if Draw.width(head + String(ch), font) > width { break }; head.append(ch) }
                if head.isEmpty { head = String(cur.prefix(1)) }
                out.append(head)
                cur = String(cur.dropFirst(head.count))
            }
        }
        if !cur.isEmpty { out.append(cur) }
        return out
    }

    /// Width of the label column of `.line` rows, and the tag room on the right.
    static let lineIndent: CGFloat = 84
    static let tagNew: CGFloat = 40
    static let tagPowerful: CGFloat = 74

    /// The grant's meaning, wrapped: inline (first line beside the name) when the name leaves room, else below it.
    static func grantLines(_ g: ConsentSheetModel.Grant, update: Bool, inner: CGFloat) -> ([String], Bool) {   // f43
        let grant = g.grant ?? ""
        let meaning = g.meaning.flatMap { $0.isEmpty ? nil : $0 } ?? ConsentSheet.meaning(grant)
        guard !meaning.isEmpty else { return ([], true) }
        let tagW = (update && g.added == true ? tagNew : 0) + (g.powerful == true ? tagPowerful : 0)
        let nameW = 24 + Draw.width(grant, grantFont) + 8
        let text = "— " + meaning
        let first = inner - tagW - nameW
        if Draw.width(text, meaningFont) <= first { return ([text], true) }
        // below the name, from the name's x, the full width minus the tags on the first line only
        return (wrap(meaning, font: meaningFont, width: inner - 24 - tagW), false)
    }

    func rows(_ m: ConsentSheetModel, extras: ConsentSheet.Extras?, inner: CGFloat = ConsentOverlay.width - 2 * ConsentOverlay.pad) -> [Row] {   // f43: + inner (text width)
        var out: [Row] = []
        let update = m.isUpdate
        let lw = inner - Self.lineIndent
        func line(_ label: String, _ text: String, _ added: Bool) -> Row {   // f43: wrapped, room for the `new` tag
            .line(label, Self.wrap(text, font: Self.lineFont, width: lw - (added ? Self.tagNew : 0)), added)
        }
        for (i, mc) in (m.machines ?? []).enumerated() {
            let node = mc.node ?? ""
            if i > 0 { out.append(.rule) }
            out.append(.machine(node, mc.roles ?? []))
            let grants = mc.grants ?? []
            for g in grants {
                let (l, inline) = Self.grantLines(g, update: update, inner: inner)   // f43
                out.append(.grant(g, l, inline))
                for t in g.tools ?? [] { out.append(line("tool", t.text ?? "", update && t.added == true)) }   // f52: agents.tools names
            }
            for l in mc.talk ?? [] { out.append(line("talks", l.text ?? "", update && l.added == true)) }
            for x in extras?.exposes[node] ?? [] { out.append(line("exposes", x, false)) }
            for l in mc.secrets ?? [] { out.append(line("secret", l.text ?? "", update && l.added == true)) }
            for l in mc.drivers ?? [] { out.append(line("driver", ConsentSheet.driverLabel(l.text ?? ""), update && l.added == true)) }
            if grants.isEmpty && (mc.talk ?? []).isEmpty && (mc.secrets ?? []).isEmpty && (mc.drivers ?? []).isEmpty
                && (extras?.exposes[node] ?? []).isEmpty { out.append(.none) }
        }
        let cmds = (m.commands ?? []).filter { !($0.text ?? "").isEmpty }   // f63
        if !cmds.isEmpty { out.append(.rule) }   // f63
        for l in cmds { out.append(line("command", l.text ?? "", false)) }   // f63: palette / keys / `mmux commands`
        if let b = m.blobs?.text, !b.isEmpty {   // §16: `blobs: up to 256 MB per machine · …`
            if cmds.isEmpty { out.append(.rule) }
            out.append(line("storage", String(b.drop(while: { $0 != ":" }).dropFirst().drop(while: { $0 == " " })), false))
        }
        let jobs = (m.schedules ?? []).filter { !($0.text ?? "").isEmpty }   // scheduled jobs, in plain words
        if !jobs.isEmpty { out.append(.rule) }
        for j in jobs {
            var l = Self.wrap("\(j.role ?? ""): \(j.text ?? "")", font: Self.lineFont, width: lw)
            if let d = j.detail, !d.isEmpty { l += Self.wrap(d, font: Self.lineFont, width: lw) }
            out.append(.job(j.id ?? "sheet.consent.schedule:\(j.role ?? "")", l))
        }
        let removed = (m.removed ?? []).filter { !$0.isEmpty }
        let warnings = (m.warnings ?? []).filter { !$0.isEmpty }
        if !removed.isEmpty || (!warnings.isEmpty && (m.summary ?? []).isEmpty) { out.append(.gap(10)) }   // f43
        let nw = inner - 18
        for r in removed { out.append(.note("muted", Self.wrap("no longer asked: \(r)", font: Self.noteFont, width: nw))) }   // f43: wrapped
        if (m.summary ?? []).isEmpty { for w in warnings { out.append(.note("warn", Self.wrap(w, font: Self.noteFont, width: nw))) } }   // f43: wrapped; pinned above when core sends a summary
        return out
    }

    /// f43: what an update adds that the sheet highlights: new grants, new tool / talk / secret / driver lines.
    static func newCount(_ m: ConsentSheetModel) -> Int {
        let lines: [ConsentSheetModel.Line] = (m.machines ?? []).flatMap { mc -> [ConsentSheetModel.Line] in
            (mc.talk ?? []) + (mc.secrets ?? []) + (mc.drivers ?? []) + (mc.grants ?? []).flatMap { $0.tools ?? [] }   // f43: + tool lines
        }
        return m.allGrants.filter { $0.added == true }.count + lines.filter { $0.added == true }.count
    }

    // MARK: draw

    public override func draw(_ dirty: NSRect) {
        guard let m = model else { elements = []; return }
        let t = theme
        Draw.fill(bounds, CSSColor.parse(t.isLight ? "rgba(20,22,30,.22)" : "rgba(10,11,16,.42)"))
        let pad = Self.pad
        let w = min(Self.width, bounds.width - 32)
        let extras = ConsentSheet.extras.flatMap { $0.app == (m.app ?? "") && $0.version == (m.version ?? "") ? $0 : nil }
        let rows = rows(m, extras: extras, inner: w - 2 * pad)   // f43: wrap to the sheet's width
        let update = m.isUpdate
        let newCount = update ? Self.newCount(m) : 0   // f43: counts tool lines too
        let source = extras?.source.map(ConsentSheet.sourceLabel)
        // f43 (Diptych P0): the pinned summary: powerful grants and warnings, read before the list
        let sumW = w - 2 * pad - 36
        let pinned: [(Bool, [String])] = (m.summary ?? []).compactMap { l in
            guard let tx = l.text, !tx.isEmpty else { return nil }
            return (l.added == true, Self.wrap(tx, font: Self.noteFont, width: sumW))
        }
        let pinH: CGFloat = pinned.isEmpty ? 0 : pinned.reduce(CGFloat(14)) { $0 + Self.step * CGFloat($1.1.count) + 4 } + 10
        // header: title, source, what to do (+ f43 the pinned summary)
        let headH: CGFloat = 20 + 22 + (source != nil ? 19 : 0) + 22 + 14 + pinH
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
            let fx = Draw.text("from", x: r.minX + pad, midY: y + 9, font: UITheme.sans(12), color: t["muted"])
            Draw.text(s, x: fx + 5, midY: y + 9, font: UITheme.mono(11.5), color: t["muted"], maxWidth: r.maxX - pad - fx - 5)
            y += 19
        }
        let ask = update
            ? (newCount == 0 ? "Nothing new since the version you approved. Untick a permission to withhold it."   // f43: not "0 new items"
                : newCount == 1 ? "1 new item is highlighted. Untick a permission to withhold it." : "\(newCount) new items are highlighted. Untick a permission to withhold it.")
            : "It asks for this on each machine. Untick a permission to withhold it."
        Draw.text(ask, x: r.minX + pad, midY: y + 12, font: UITheme.sans(12.5), color: t["muted"], maxWidth: w - 2 * pad)
        y += 22 + 14
        if !pinned.isEmpty {   // f43: pinned, never scrolled away
            let box = CGRect(x: r.minX + pad - 4, y: y - 6, width: w - 2 * pad + 8, height: pinH - 10)
            let tone = pinned.contains { !$0.0 } ? t["err"] : t["warn"]
            Draw.fill(box, tone.withAlphaComponent(t.isLight ? 0.08 : 0.10), radius: 8)
            Draw.stroke(box, tone.withAlphaComponent(0.45), radius: 8)
            var py = box.minY + 8
            for (warn, lines) in pinned {
                Draw.text(warn ? "▲" : "!", x: box.minX + 12, midY: py + 8, font: UITheme.sans(11, .bold), color: warn ? t["warn"] : t["err"])
                for (i, l) in lines.enumerated() {
                    Draw.text(l, x: box.minX + 30, midY: py + 8 + Self.step * CGFloat(i), font: Self.noteFont, color: t["fg"])
                }
                py += Self.step * CGFloat(lines.count) + 4
            }
            y += pinH
        }

        // the list, clipped and scrolled
        let list = CGRect(x: r.minX, y: y, width: w, height: viewH)
        maxOffset = max(0, listH - viewH)
        offset = min(offset, maxOffset)
        if offset >= maxOffset - 1 { seenEnd = true }   // f43: a list that fits (or was scrolled to its end) has been seen
        grantTops = [:]   // f43
        var axRows: [(String, String, Bool, CGRect)] = []   // f43: accessibility (id, label, ticked, rect)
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
                              font: UITheme.mono(11), color: t["muted"], maxWidth: rx - nx - 10)
                }
            case .grant(let g, let mlines, let inline):   // f43: wrapped meaning
                let on = g.checked ?? true
                let added = update && g.added == true
                let rowR = CGRect(x: lx - 8, y: ry + 2, width: rx - lx + 16, height: rh - 4)
                grantTops[g.id] = ry - (list.minY + 6 - offset)   // f43
                if added { Draw.fill(rowR, t["warn"].withAlphaComponent(t.isLight ? 0.12 : 0.10), radius: 6) }
                if focusedGrant == g.id { Draw.stroke(rowR.insetBy(dx: 1, dy: 1), t["fn"], radius: 6, width: 2) }   // f43: keyboard focus
                let top = ry + 14   // f43: the first line's mid (rows grow downwards)
                let cb = CGRect(x: lx, y: (top - 7).rounded(), width: 14, height: 14)
                if on {
                    Draw.fill(cb, t["fn"], radius: 3.5)
                    let ck = "✓", f = UITheme.sans(10.5, .bold)
                    Draw.text(ck, x: cb.midX - Draw.width(ck, f) / 2, midY: cb.midY, font: f, color: CSSColor.bestInk(on: t["fn"]))
                } else {
                    Draw.stroke(cb, t["muted"], radius: 3.5, width: 1)
                }
                let grant = g.grant ?? ""
                let gx = Draw.text(grant, x: cb.maxX + 10, midY: top, font: Self.grantFont, color: on ? t["fg"] : t["muted"])   // f43: muted, not faint (contrast)
                let powerful = g.powerful == true   // f52
                let mc = on ? t["muted"] : t["muted"]
                for (i, l) in mlines.enumerated() {   // f43: every line of the meaning, none truncated
                    if inline && i == 0 { Draw.text(l, x: gx + 8, midY: top, font: Self.meaningFont, color: mc); continue }
                    Draw.text(l, x: cb.maxX + 10, midY: top + Self.step * CGFloat(i + (inline ? 0 : 1)), font: Self.meaningFont, color: mc)
                }
                if added { tag("new", right: rx, midY: top) }
                if powerful { tag("powerful", right: rx - (added ? Self.tagNew : 0), midY: top, token: "err") }   // f52
                // the whole row is the click target (Fitts): checkbox + words
                let vis = rowR.intersection(list)
                if vis.height >= rowR.height / 2 { els.append((g.id, vis)) }
                if !vis.isEmpty { axRows.append((g.id, "\(g.node ?? ""): \(grant)\(powerful ? ", powerful" : "")\(added ? ", new" : "") — \(mlines.joined(separator: " "))", on, vis)) }   // f43
            case .line(let label, let lines, let added):   // f43: wrapped
                if added { Draw.fill(CGRect(x: lx - 8, y: ry + 1, width: rx - lx + 16, height: rh - 2), t["warn"].withAlphaComponent(t.isLight ? 0.12 : 0.10), radius: 6) }
                let top = ry + 10.5
                Draw.text(label, x: lx + 24, midY: top, font: UITheme.sans(11.5), color: t["muted"])
                for (i, l) in lines.enumerated() {
                    Draw.text(l, x: lx + Self.lineIndent, midY: top + Self.step * CGFloat(i), font: Self.lineFont, color: t["text"])
                }
                if added { tag("new", right: rx, midY: top) }
            case .job(let id, let lines):
                let top = ry + 10.5
                Draw.text("job", x: lx + 24, midY: top, font: UITheme.sans(11.5), color: t["muted"])
                for (i, l) in lines.enumerated() {
                    Draw.text(l, x: lx + Self.lineIndent, midY: top + Self.step * CGFloat(i), font: Self.lineFont, color: i == 0 ? t["text"] : t["muted"])
                }
                let vis = CGRect(x: lx - 8, y: ry + 1, width: rx - lx + 16, height: rh - 2).intersection(list)
                if vis.height >= (rh - 2) / 2 { els.append((id, vis)) }
                if !vis.isEmpty { axRows.append((id, "scheduled job " + lines.joined(separator: " "), true, vis)) }
            case .none:
                Draw.text("runs here with no permissions", x: lx + 24, midY: mid, font: UITheme.sans(12), color: t["muted"])
            case .gap:
                break
            case .rule:
                Draw.hline((ry + rh / 2).rounded(), x0: lx, x1: rx, t["line"])
            case .note(let token, let lines):   // f43: wrapped
                let c = t[token]
                let top = ry + 11
                Draw.text(token == "warn" ? "▲" : "–", x: lx, midY: top, font: UITheme.sans(10.5), color: c)
                for (i, l) in lines.enumerated() {
                    Draw.text(l, x: lx + 18, midY: top + Self.step * CGFloat(i), font: Self.noteFont, color: token == "warn" ? c : t["muted"])
                }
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
        let enabled = canApprove   // f43: + seen to the end
        let approve = update ? "Approve update" : "Approve"
        let aw = Draw.width(approve, bf) + 30
        let ar = CGRect(x: r.maxX - pad - aw, y: fy + 15, width: aw, height: 30)
        Draw.fill(ar, enabled ? t["fn"] : t["line2"], radius: 7)
        Draw.text(approve, x: ar.minX + 15, midY: ar.midY, font: bf, color: enabled ? CSSColor.bestInk(on: t["fn"]) : t["muted"])
        let cw = Draw.width("Cancel", bf) + 30
        let cr = CGRect(x: ar.minX - 10 - cw, y: ar.minY, width: cw, height: 30)
        Draw.stroke(cr, t.input, radius: 7)   // f43: a visible outline (line2 was 1.3:1); fu-ui: the control-outline token
        Draw.text("Cancel", x: cr.minX + 15, midY: cr.midY, font: bf, color: t["fg"])
        let all = m.allGrants
        let on = all.filter { $0.checked ?? true }.count
        let summary = !seenEnd ? "Scroll to the end to approve"   // f43
            : !all.isEmpty && on == 0 ? "No permissions granted: it runs without them"   // f43
            : all.isEmpty ? "No permissions asked"
            : "\(on) of \(all.count) permission\(all.count == 1 ? "" : "s") granted"
        Draw.text(summary, x: r.minX + pad, midY: ar.midY, font: UITheme.sans(12), color: enabled ? t["muted"] : t["warn"], maxWidth: cr.minX - r.minX - pad - 10)   // f43: muted, not faint
        els.append((m.cancelId, cr))
        els.append((m.approveId, ar))
        elements = els
        // f43 (Diptych P1): VoiceOver sees each permission as a checkbox and the two buttons
        var ax: [NSAccessibilityElement] = axRows.map { row in
            let e = NSAccessibilityElement.element(withRole: .checkBox, frame: NSAccessibility.screenRect(fromView: self, rect: row.3), label: row.1, parent: self) as! NSAccessibilityElement
            e.setAccessibilityValue(row.2 ? 1 : 0)
            e.setAccessibilityIdentifier(row.0)
            return e
        }
        for (id, label, rect, on) in [(m.cancelId, "Cancel", cr, true), (m.approveId, approve, ar, enabled)] {
            let e = NSAccessibilityElement.element(withRole: .button, frame: NSAccessibility.screenRect(fromView: self, rect: rect), label: label, parent: self) as! NSAccessibilityElement
            e.setAccessibilityIdentifier(id)
            e.setAccessibilityEnabled(on)
            ax.append(e)
        }
        axChildren = ax
    }

    private var axChildren: [NSAccessibilityElement] = []   // f43
    public override func isAccessibilityElement() -> Bool { false }   // f43
    public override func accessibilityRole() -> NSAccessibility.Role? { .sheet }   // f43
    public override func accessibilityLabel() -> String? { model.map { "Permissions for \($0.app ?? "app")" } }   // f43
    public override func accessibilityChildren() -> [Any]? { isHidden ? [] : axChildren }   // f43

    private func tag(_ s: String, right: CGFloat, midY: CGFloat, token: String = "warn") {   // f52: + token
        let f = UITheme.sans(10.5, .semibold)
        let w = Draw.width(s, f) + 12
        let r = CGRect(x: right - w, y: (midY - 8).rounded(), width: w, height: 16)
        Draw.fill(r, theme[token].withAlphaComponent(0.22), radius: 8)
        Draw.text(s, x: r.minX + 6, midY: r.midY, font: f, color: theme.isLight ? theme["fg"] : theme[token])
    }
}
