// I4 Inspector: resource tabs (machine dot + 2px underline in the machine colour), "+" picker,
// and the active tab's content — diff (G6), page (WKWebView over mmux://), file, log, PR, plugin UI (X4).
import AppKit
import WebKit

public protocol SchemeFetcher: AnyObject {
    /// Blocking fetch of mmux://host/path → (status, body, mime). Called off the main thread.
    func schemeFetch(_ url: String) -> (Int32, Data, String)
}

public final class InspectorView: ChromeView {
    public var model: InspectorModel? { didSet { if oldValue != model { reload() } } }
    public weak var fetcher: SchemeFetcher? { didSet { schemeHandler.fetcher = fetcher } }
    public static let tabsH: CGFloat = 44

    let scroll = NSScrollView()
    let content = InspectorContentView()
    private(set) var web: WKWebView?
    private let schemeHandler = MmuxSchemeHandler()
    private var loadedURL: String?
    private var loadedRev = 0
    /// Last WKWebView snapshot (offscreen shots can't capture a live WKWebView).
    var webSnapshot: NSImage?

    public override init(frame: NSRect) {
        super.init(frame: frame)
        scroll.drawsBackground = false
        // V-r2 N5: a thin theme-coloured knob, never the system's legacy light track (VMs / mice get "always")
        scroll.verticalScroller = ThemedScroller()
        scroll.hasVerticalScroller = true
        scroll.autohidesScrollers = true
        scroll.scrollerStyle = .overlay
        scroll.documentView = content
        scroll.contentView.postsBoundsChangedNotifications = true
        addSubview(scroll)
    }
    required init?(coder: NSCoder) { fatalError() }

    public override var theme: UITheme {
        didSet {
            content.theme = theme; (scroll.verticalScroller as? ThemedScroller)?.knobColor = theme["faint"]
            web?.appearance = NSAppearance(named: theme.isLight ? .aqua : .darkAqua)
            WebPanelView.find(in: content)?.theme = theme // f36
            needsDisplay = true
        }
    }

    public override func layout() {
        super.layout()
        scroll.scrollerStyle = .overlay   // the system resets it when the preferred style changes
        scroll.frame = CGRect(x: 1, y: InspectorView.tabsH, width: bounds.width - 1, height: max(0, bounds.height - InspectorView.tabsH))
        content.frame.size.width = scroll.contentSize.width
        content.relayout()
        layoutWeb()
        // collapsed to a rail: only the rail draws; the body (and a page's web view) stays hidden
        let rail = model?.collapsed == true
        scroll.isHidden = rail
        if rail { web?.isHidden = true }
    }

    func reload() {
        content.model = model?.content
        content.theme = theme
        content.frame.size.width = scroll.contentSize.width
        content.relayout()
        let c = model?.content
        if let c, c.kind == "page" || c.kind == "url", let u = c.url {
            ensureWeb()
            if loadedURL != u, let url = URL(string: u) {
                loadedURL = u
                loadedRev = c.rev ?? 0
                webSnapshot = nil
                web?.load(URLRequest(url: url))
            } else if loadedRev != (c.rev ?? 0) {
                // R-OPEN live reload: the page file changed on its host
                loadedRev = c.rev ?? 0
                webSnapshot = nil
                web?.reloadFromOrigin()
            }
            web?.isHidden = model?.collapsed == true
        } else {
            web?.isHidden = true
        }
        WebPanelView.sync(in: content, inspector: model, theme: theme) // f36: app web panels (WebPanel.swift)
        needsDisplay = true
        needsLayout = true
    }

    func ensureWeb() {
        guard web == nil else { return }
        let cfg = WKWebViewConfiguration()
        cfg.setURLSchemeHandler(schemeHandler, forURLScheme: "mmux")
        // V-r2 N8: pages that support dark mode (prefers-color-scheme / color-scheme) follow the theme; pages with
        // their own fixed styles keep them (§11). The script declares support only when the page's CSS has a dark variant.
        // A light-only page with no background of its own gets a white one, as in a browser (dry run: dark text on the
        // dark theme was unreadable).
        let js = """
        (function(){try{var dark=false;for(const s of document.styleSheets){try{for(const r of s.cssRules){if((r.conditionText||'').includes('prefers-color-scheme')){dark=true}}}catch(e){}}
        if(dark&&!document.querySelector('meta[name=color-scheme]')){document.documentElement.style.colorScheme='light dark'}
        var clear=function(e){var c=getComputedStyle(e).backgroundColor;return c==='transparent'||c==='rgba(0, 0, 0, 0)'};
        if(!dark&&!document.querySelector('meta[name=color-scheme]')&&clear(document.documentElement)&&(!document.body||clear(document.body))){document.documentElement.style.background='#fff'}}catch(e){}})();
        """
        cfg.userContentController.addUserScript(WKUserScript(source: js, injectionTime: .atDocumentEnd, forMainFrameOnly: true))
        let w = WKWebView(frame: .zero, configuration: cfg)
        w.setValue(false, forKey: "drawsBackground")
        w.appearance = NSAppearance(named: theme.isLight ? .aqua : .darkAqua)
        web = w
        content.addSubview(w)
    }

    func layoutWeb() {
        guard let w = web else { return }
        w.frame = content.pageRect
    }

    /// Takes a WKWebView snapshot so offscreen shots include the page.
    public func prepareSnapshot(_ done: @escaping () -> Void) {
        if let p = WebPanelView.find(in: content), !p.isHidden { p.prepareSnapshot(done); return } // f36
        guard let w = web, !w.isHidden, w.bounds.width > 0 else { done(); return }
        w.takeSnapshot(with: nil) { [weak self] img, _ in
            self?.webSnapshot = img
            self?.content.webSnapshot = img
            done()
        }
    }

    public override func draw(_ dirty: NSRect) {
        let t = theme
        Draw.fill(bounds, t["insp"])
        Draw.fill(CGRect(x: 0, y: 0, width: 1, height: bounds.height), t["line"])
        Draw.fill(CGRect(x: 0, y: InspectorView.tabsH - 1, width: bounds.width, height: 1), t["line"])
        var els: [(String, CGRect)] = [("insp", bounds)]
        guard let m = model else { elements = els; return }
        if m.collapsed == true {
            // rail: expand button on top, the tab count under it
            let exp = CGRect(x: 0, y: 0, width: bounds.width, height: InspectorView.tabsH - 1)
            Draw.text("‹", x: exp.midX - 4, midY: exp.midY - 1, font: UITheme.sans(15), color: t["muted"])
            if !m.tabs.isEmpty {
                let n = "\(m.tabs.count)"
                Draw.text(n, x: exp.midX - Draw.width(n, UITheme.sans(11)) / 2, midY: InspectorView.tabsH + 14,
                          font: UITheme.sans(11), color: t["faint"])
            }
            els.append(("insp.expand", CGRect(x: 0, y: 0, width: bounds.width, height: bounds.height)))
            elements = els
            return
        }
        if m.tabs.isEmpty, let e = m.empty {
            // m9: no tab open — quiet text where the body would be (the "+" stays)
            els.append(("insp.empty", Draw.emptyState(e, in: CGRect(x: 0, y: InspectorView.tabsH, width: bounds.width, height: bounds.height - InspectorView.tabsH), theme: t)))
        }
        let mid = InspectorView.tabsH / 2
        let f = UITheme.sans(11.5)
        let invalid = m.content?.pmodel?.body.kind == "invalid"
        func title(_ tab: InspectorTabModel) -> String {
            // plugin tabs: sentence case, like their sub-header (§12); file names keep their case
            guard tab.kind.hasPrefix("plugin"), let c = tab.title.first else { return tab.title }
            return c.uppercased() + tab.title.dropFirst()
        }
        let natural = m.tabs.map { 8 + 7 + 6 + Draw.width(title($0), f) + 6 + 9 + 8 }
        let add = CGRect(x: bounds.width - 58, y: 0, width: 28, height: InspectorView.tabsH - 1)
        let collapse = CGRect(x: bounds.width - 30, y: 0, width: 26, height: InspectorView.tabsH - 1)
        let fit = InspectorView.fitTabs(natural, active: m.tabs.firstIndex { $0.active } ?? 0, avail: add.minX - 7 - 4)
        var x: CGFloat = 7
        var closeRect: CGRect?
        removeAllToolTips()
        for (i, tw) in fit.visible {
            let tab = m.tabs[i]
            let r = CGRect(x: x, y: 0, width: tw, height: InspectorView.tabsH - 1)
            if tw < natural[i] { addToolTip(r, owner: title(tab) as NSString, userData: nil) }   // cut title: the whole one
            let c = CSSColor.parse(tab.color)
            Draw.dot(c, center: CGPoint(x: x + 8 + 3.5, y: mid))
            let tx = Draw.text(title(tab), x: x + 8 + 7 + 6, midY: mid, font: f, color: tab.active ? t["fg"] : t["muted"],
                               maxWidth: max(0, tw - (8 + 7 + 6) - (tab.active ? 6 + 9 + 8 : 8)))
            if tab.active {
                if invalid { Draw.text("!", x: tx + 4, midY: mid, font: UITheme.sans(11.5, .bold), color: t["err"]) }
                // × on the label's baseline: same size as the label
                let cx = tx + (invalid ? 14 : 6)
                Draw.text("×", x: cx, midY: mid - 0.5, font: f, color: t["faint"])
                closeRect = CGRect(x: cx - 5, y: 0, width: 18, height: InspectorView.tabsH - 1)
                Draw.fill(CGRect(x: x + 8, y: InspectorView.tabsH - 2, width: tw - 16, height: 1), c)  // UX-1 #11: 1px
            }
            if tab.pinned { Draw.dot(t["faint"], center: CGPoint(x: r.maxX - 4, y: 12), d: 3) }
            els.append((tab.id, r))
            if tab.active, let cr = closeRect { els.append(("insp.close", cr)) }
            x += tw
        }
        if fit.hidden > 0 {
            // tabs that don't fit: a count before "+" (never under it); ⌃S ] / [ still cycle through all
            let o = CGRect(x: add.minX - 30, y: 0, width: 28, height: InspectorView.tabsH - 1)
            Draw.text("+\(fit.hidden)", x: o.minX + 4, midY: mid, font: UITheme.sans(11), color: t["faint"], maxWidth: 24)
            els.append(("insp.overflow", o))
        }
        Draw.text("+", x: add.minX + 8, midY: mid - 1, font: UITheme.sans(16), color: t["faint"])
        els.append(("insp.add", add))
        Draw.text("›", x: collapse.minX + 9, midY: mid - 1, font: UITheme.sans(15), color: t["faint"])
        els.append(("insp.collapse", collapse))
        els.append(("insp.content", scroll.frame))
        elements = els
    }

    /// Inspector tab strip that never runs under "+": natural widths when they fit; else the active tab keeps its
    /// whole title and the others shrink (titles truncate, full title in a tooltip) down to `minW`; else a window of
    /// tabs around the active one plus a hidden count, with fewer tabs shown rather than a cut active title (a
    /// 960 pt window showed the Agents tab as "Ag…").
    public static func fitTabs(_ natural: [CGFloat], active: Int, avail: CGFloat, minW: CGFloat = 64)
        -> (visible: [(Int, CGFloat)], hidden: Int) {
        let n = natural.count
        guard n > 0 else { return ([], 0) }
        if natural.reduce(0, +) <= avail { return (natural.enumerated().map { ($0.offset, $0.element) }, 0) }
        let a = min(max(0, active), n - 1)
        // equal cap c with Σ min(w, c) = room
        func cap(_ ws: [CGFloat], _ room: CGFloat) -> CGFloat {
            guard !ws.isEmpty else { return .infinity }
            var rest = room, left = ws.count
            for w in ws.sorted() {
                if w <= rest / CGFloat(left) { rest -= w; left -= 1 } else { return rest / CGFloat(left) }
            }
            return .infinity
        }
        // tabs i..<j around the active one, the active one first
        func lay(_ idx: [Int], _ room: CGFloat) -> [(Int, CGFloat)]? {
            let others = idx.filter { $0 != a }
            let aw = min(natural[a], room - CGFloat(others.count) * minW)
            guard aw >= natural[a] || others.isEmpty else { return nil }
            let c = cap(others.map { natural[$0] }, room - aw)
            guard c >= minW || others.isEmpty else { return nil }
            return idx.map { ($0, $0 == a ? max(0, aw) : min(natural[$0], c.rounded(.down))) }
        }
        if let all = lay(Array(0..<n), avail) { return (all, 0) }
        let room = avail - 30
        var k = min(n, max(1, Int(room / minW)))
        while k >= 1 {
            let start = min(max(0, a - k / 2), n - k)
            if let v = lay(Array(start..<(start + k)), room) { return (v, n - k) }
            k -= 1
        }
        return ([(a, max(0, room))], n - 1)
    }

    /// Visible content elements (hunks, files, buttons…) in this view's coordinates.
    func contentElements(fresh: Bool = false) -> [(String, CGRect)] {
        // element rects come from the draw pass: draw now when the body changed since the last one, so a frame
        // report never carries a stale id (R→S1: "Unstage all" was reported under the old stage-all id)
        if content.model != nil, content.elements.isEmpty || (fresh && content.needsDisplay) { content.display() }
        let origin = scroll.frame.origin
        let visible = scroll.contentView.bounds
        return content.elements.compactMap { id, r in
            let rr = r.offsetBy(dx: origin.x - visible.minX, dy: origin.y - visible.minY)
            return rr.intersects(scroll.frame) ? (id, rr.intersection(scroll.frame)) : nil
        }
    }
}

/// Scrollable content of the active inspector tab.
final class InspectorContentView: ChromeView {
    var model: InspectorContent? {
        didSet {
            // X4 form edits survive the body going away (inspector hide/show, tab switch): they are kept per
            // plugin view and restored when that form comes back; only a submit clears them
            if let k = InspectorContentView.formKey(oldValue), !formValues.isEmpty { InspectorContentView.savedForms[k] = formValues }
            if InspectorContentView.formKey(oldValue) != InspectorContentView.formKey(model) {
                formValues = InspectorContentView.formKey(model).flatMap { InspectorContentView.savedForms[$0] } ?? [:]
                formFocus = nil; formErrors = []
            }
            // element rects come from the draw pass: drop the old body's so the next frame report
            // lays this body out first (a plugin form's fields were missing from ctl until a redraw)
            elements = []
            needsDisplay = true
        }
    }
    /// X4 form: local edits (key → value) until submit, and the focused text field's key.
    var formValues: [String: JSONScalar] = [:] {
        didSet {
            needsDisplay = true
            formErrors = formErrors.filter { (formValues[$0]?.display ?? "").trimmingCharacters(in: .whitespaces).isEmpty }
        }
    }
    var formFocus: String? { didSet { needsDisplay = true; if oldValue != formFocus { formCaret = nil; formSelectAll = false } } }
    /// QA-r3 N19: caret (character offset in the focused field; nil = end) and ⌘A select-all.
    var formCaret: Int? { didSet { needsDisplay = true } }
    var formSelectAll = false { didSet { needsDisplay = true } }
    /// Required fields left empty on the last submit (cleared as soon as they get text).
    var formErrors: Set<String> = [] { didSet { if oldValue != formErrors { needsDisplay = true } } }
    nonisolated(unsafe) static var savedForms: [String: [String: JSONScalar]] = [:]
    static func formKey(_ c: InspectorContent?) -> String? {
        guard let pm = c?.pmodel, pm.body.kind == "form" else { return nil }
        return "\(pm.plugin)/\(pm.view)"
    }
    func clearSavedForm() {
        if let k = InspectorContentView.formKey(model) { InspectorContentView.savedForms[k] = nil }
        formValues = [:]
    }
    var pageRect: CGRect = .zero
    var webSnapshot: NSImage?
    private var height: CGFloat = 0

    func relayout() {
        height = measure()
        let h = max(height, superview?.bounds.height ?? 0)
        if frame.height != h { setFrameSize(CGSize(width: frame.width, height: h)) }
        needsDisplay = true
    }

    static let mono115 = UITheme.mono(11.5)
    static let lineH: CGFloat = 18.4
    static let subH: CGFloat = 40

    func measure() -> CGFloat {
        guard let c = model else { return 0 }
        var y: CGFloat = c.sub == nil ? 8 : InspectorContentView.subH
        switch c.kind {
        case "diff":
            var none: [(String, CGRect)] = []
            y = layoutDiff(c, y: y, draw: false, els: &none)
        case "page", "url":
            // the page fills the content area edge to edge (§12: no cards); the sub-header row says where it's from
            pageRect = CGRect(x: 0, y: y, width: bounds.width, height: max(200, (superview?.bounds.height ?? 600) - y))
            y = pageRect.maxY
        case "log", "file", "error":
            y += CGFloat(c.lines?.count ?? 0) * InspectorContentView.lineH + 16
        case "markdown":
            y = layoutMarkdown(c.markdown ?? "", y: y, draw: false)
        case "pr":
            y += 30 + 30 + CGFloat(c.pr?.checks.count ?? 0) * 32 + 80
        case "plugin":
            if let pm = c.pmodel { var none: [(String, CGRect)] = []; y = layoutPluginVM(pm, y: y, draw: false, els: &none) }
            else { y += pluginHeight(c.plugin) }
        case "relay":
            var none: [(String, CGRect)] = []
            y = layoutRelay(c, y: y, draw: false, els: &none)
        case "agents": var none: [(String, CGRect)] = []; y = layoutAgents(c, y: y, draw: false, els: &none)
        case "apps": var none: [(String, CGRect)] = []; y = layoutApps(c, y: y, draw: false, els: &none)   // f35
        case "app_panel": var none: [(String, CGRect)] = []; y = layoutAppPanel(c, y: y, draw: false, els: &none) // f36
        default: break
        }
        return y
    }

    override func draw(_ dirty: NSRect) {
        let t = theme
        Draw.fill(bounds, t["insp"])
        var els: [(String, CGRect)] = []
        defer { elements = els }
        guard let c = model else { return }
        var y: CGFloat = 8
        if let s = c.sub {
            let mid: CGFloat = 12 + 9
            Draw.dot(t.color(s.color), center: CGPoint(x: 16 + 3.5, y: mid))
            var right = bounds.width - 16
            // actions are text (muted), right end of the row: diff "Stage all", plugin toolbar ("Refresh")
            var acts: [(String, String)] = []
            if let a = s.action { acts.append((a, s.action_id ?? "insp.action")) }
            if let pm = c.pmodel { for id in pm.toolbar { acts.append((pm.action(id)?.title ?? id, id)) } }
            let af = UITheme.sans(11.5, .medium)
            for (i, (a, id)) in acts.enumerated().reversed() {
                let w = Draw.width(a, af)
                let r = CGRect(x: right - w, y: mid - 10, width: w, height: 20)
                Draw.text(a, x: r.minX, midY: mid, font: af, color: t["muted"])
                els.append((id, r.insetBy(dx: -4, dy: 0)))
                right = r.minX - (i > 0 ? Draw.width(" · ", af) : 0)
                if i > 0 { Draw.text(" · ", x: right, midY: mid, font: af, color: t["faint"]) }
            }
            if !acts.isEmpty { right -= 12 }
            if let sum = s.summary {
                let f = UITheme.sans(11.5)
                let w = sum.reduce(0) { $0 + Draw.width($1.t, f) }
                Draw.spans(sum, x: right - w, midY: mid, font: f, theme: t, defaultColor: "faint")
                right -= w + 8
            }
            // machine in SF Pro, the rest (branch / path / view) in SF Mono like everywhere else
            let x0: CGFloat = 16 + 7 + 8
            if let r = s.text.range(of: " · ") {
                let e = Draw.text(String(s.text[..<r.lowerBound]), x: x0, midY: mid, font: UITheme.sans(11.5), color: t["faint"], maxWidth: max(0, right - x0))
                // V-r2 N11: the separator is set in SF Pro (as in the pane header); only the path/branch is mono
                let e2 = Draw.text(" · ", x: e, midY: mid, font: UITheme.sans(11.5), color: t["faint"], maxWidth: max(0, right - e))
                Draw.text(String(s.text[r.upperBound...]), x: e2, midY: mid, font: UITheme.mono(11), color: t["faint"], maxWidth: max(0, right - e2))
            } else {
                Draw.text(s.text, x: x0, midY: mid, font: UITheme.sans(11.5), color: t["faint"], maxWidth: max(0, right - x0))
            }
            y = InspectorContentView.subH
        }
        switch c.kind {
        case "diff": _ = layoutDiff(c, y: y, draw: true, els: &els)
        case "page", "url": drawPageFrame(c, y: y)
        case "error":
            // quiet error state: red only on the glyph
            Draw.text("⚠", x: 16, midY: y + 12, font: UITheme.sans(11), color: t["err"])
            Draw.spans(c.lines?.first ?? [], x: 34, midY: y + 12, font: UITheme.sans(12.5), theme: t, defaultColor: "muted", maxX: bounds.width - 16)
        case "log", "file":
            let f = InspectorContentView.mono115
            for (i, line) in (c.lines ?? []).enumerated() {
                let mid = y + CGFloat(i) * InspectorContentView.lineH + InspectorContentView.lineH / 2
                if mid < dirty.minY - 20 || mid > dirty.maxY + 20 { continue }
                Draw.spans(line, x: 16, midY: mid, font: f, theme: t, maxX: bounds.width - 8)
            }
        case "markdown": _ = layoutMarkdown(c.markdown ?? "", y: y, draw: true)
        case "pr": if let pr = c.pr { drawPR(pr, y: y, els: &els) }
        case "plugin":
            if let pm = c.pmodel { _ = layoutPluginVM(pm, y: y, draw: true, els: &els) }
            else if let p = c.plugin { _ = drawPlugin(p, x: 16, y: y, depth: 0, els: &els) }
        case "relay": _ = layoutRelay(c, y: y, draw: true, els: &els)
        case "agents": AgentsView.attach(self); _ = layoutAgents(c, y: y, draw: true, els: &els)
        case "apps": AppsView.attach(self); _ = layoutApps(c, y: y, draw: true, els: &els)   // f35
        case "app_panel": _ = layoutAppPanel(c, y: y, draw: true, els: &els) // f36
        default: break
        }
    }

    func drawPageFrame(_ c: InspectorContent, y: CGFloat) {
        // edge to edge: no card, no inner URL bar (the sub-header row carries host · path)
        guard let img = webSnapshot else { return }
        NSGraphicsContext.saveGraphicsState()
        NSBezierPath(rect: pageRect).addClip()
        img.draw(in: pageRect, from: .zero, operation: .sourceOver, fraction: 1, respectFlipped: true, hints: nil)
        NSGraphicsContext.restoreGraphicsState()
    }

    func drawPR(_ pr: PRModel, y y0: CGFloat, els: inout [(String, CGRect)]) {
        let t = theme
        var y = y0
        Draw.text(pr.title, x: 16, midY: y + 12, font: UITheme.sans(15, .semibold), color: t["fg"], maxWidth: bounds.width - 32)
        y += 26
        Draw.text(pr.by, x: 16, midY: y + 8, font: UITheme.sans(12), color: t["faint"])
        y += 30
        for (i, c) in pr.checks.enumerated() {
            let r = CGRect(x: 16, y: y, width: bounds.width - 32, height: 32)
            let (g, col): (String, NSColor) = c.state == "pass" ? ("✓", t["addfg"]) : c.state == "fail" ? ("✕", t["delfg"]) : ("○", t["faint"])
            Draw.text(g, x: r.minX + 2, midY: r.midY, font: UITheme.sans(12.5), color: col)
            Draw.text(c.name, x: r.minX + 24, midY: r.midY, font: UITheme.sans(12.5), color: t["fg"], maxWidth: r.width - 90)
            Draw.textRight(c.time, right: r.maxX, midY: r.midY, font: UITheme.mono(11), color: t["faint"])
            Draw.fill(CGRect(x: r.minX, y: r.maxY - 1, width: r.width, height: 1), t["line"])
            els.append(("insp.check:\(i)", r))
            y += 32
        }
        y += 12
        let p = NSMutableParagraphStyle(); p.lineHeightMultiple = 1.2
        (pr.body as NSString).draw(with: CGRect(x: 16, y: y, width: bounds.width - 32, height: 200),
                                   options: [.usesLineFragmentOrigin],
                                   attributes: [.font: UITheme.sans(12.5), .foregroundColor: t["muted"], .paragraphStyle: p])
    }

    // X4 declared UI: tree / list / table / markdown / form / text / button.
    func pluginHeight(_ n: PluginNode?) -> CGFloat {
        guard let n else { return 0 }
        switch n.kind {
        case "table": return 28 + CGFloat(n.rows?.count ?? 0) * 24 + 8
        case "markdown": return 120
        case "button": return 34
        case "text": return 24
        default: return 24 + (n.children ?? []).reduce(0) { $0 + pluginHeight($1) }
        }
    }

    func drawPlugin(_ n: PluginNode, x: CGFloat, y: CGFloat, depth: Int, els: inout [(String, CGRect)]) -> CGFloat {
        let t = theme
        var y = y
        switch n.kind {
        case "text":
            Draw.text(n.text ?? "", x: x, midY: y + 12, font: UITheme.sans(12.5), color: t.color(n.color ?? "fg"), maxWidth: bounds.width - x - 16)
            y += 24
        case "button":
            let f = UITheme.sans(11.5, .medium)
            let w = Draw.width(n.text ?? "", f) + 18
            let r = CGRect(x: x, y: y + 6, width: w, height: 22)
            Draw.stroke(r, t["line2"], radius: 6)
            Draw.text(n.text ?? "", x: r.minX + 9, midY: r.midY, font: f, color: t["muted"])
            if let id = n.id { els.append(("plugin:\(id)", r)) }
            y += 34
        case "table":
            let cols = n.columns ?? []
            let cw = (bounds.width - x - 16) / CGFloat(max(1, cols.count))
            for (i, c) in cols.enumerated() {
                Draw.text(c, x: x + CGFloat(i) * cw, midY: y + 14, font: UITheme.sans(11.5, .medium), color: t["faint"], maxWidth: cw - 8)
            }
            y += 28
            for (ri, row) in (n.rows ?? []).enumerated() {
                for (i, c) in row.enumerated() {
                    Draw.text(c, x: x + CGFloat(i) * cw, midY: y + 12, font: UITheme.sans(12.5), color: t["fg"], maxWidth: cw - 8)
                }
                if let id = n.id { els.append(("plugin:\(id).row:\(ri)", CGRect(x: x, y: y, width: bounds.width - x - 16, height: 24))) }
                Draw.fill(CGRect(x: x, y: y + 23, width: bounds.width - x - 16, height: 1), t["line"])
                y += 24
            }
            y += 8
        case "markdown":
            let s = (try? NSAttributedString(markdown: n.text ?? "", options: .init(interpretedSyntax: .inlineOnlyPreservingWhitespace))) ?? NSAttributedString(string: n.text ?? "")
            let m = NSMutableAttributedString(attributedString: s)
            m.addAttributes([.foregroundColor: t["text"]], range: NSRange(location: 0, length: m.length))
            m.enumerateAttribute(.font, in: NSRange(location: 0, length: m.length)) { v, r, _ in
                if v == nil { m.addAttribute(.font, value: UITheme.sans(12.5), range: r) }
            }
            m.draw(with: CGRect(x: x, y: y, width: bounds.width - x - 16, height: 116), options: [.usesLineFragmentOrigin])
            y += 120
        default: // list / tree / form / group
            if let title = n.text {
                Draw.text(title, x: x, midY: y + 12, font: UITheme.sans(12, depth == 0 ? .semibold : .regular),
                          color: depth == 0 ? t["muted"] : t["fg"], maxWidth: bounds.width - x - 16)
                if let id = n.id { els.append(("plugin:\(id)", CGRect(x: x, y: y, width: bounds.width - x - 16, height: 24))) }
                y += 24
            }
            for ch in n.children ?? [] {
                y = drawPlugin(ch, x: x + (n.kind == "tree" ? 14 : 0), y: y, depth: depth + 1, els: &els)
            }
        }
        return y
    }
}

/// WKURLSchemeHandler for mmux://host/path → core.scheme_fetch (blocking, off main).
final class MmuxSchemeHandler: NSObject, WKURLSchemeHandler {
    weak var fetcher: SchemeFetcher?
    private var stopped = Set<ObjectIdentifier>()
    private let lock = NSLock()

    func webView(_ webView: WKWebView, start task: WKURLSchemeTask) {
        let url = task.request.url?.absoluteString ?? ""
        let f = fetcher
        let key = ObjectIdentifier(task)
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            let (status, body, mime) = f?.schemeFetch(url) ?? (502, Data("no core".utf8), "text/plain")
            DispatchQueue.main.async {
                guard let self else { return }
                self.lock.lock(); let gone = self.stopped.remove(key) != nil; self.lock.unlock()
                if gone { return }
                let resp = HTTPURLResponse(url: task.request.url ?? URL(string: "mmux://x/")!, statusCode: Int(status),
                                           httpVersion: "HTTP/1.1", headerFields: ["Content-Type": mime])!
                task.didReceive(resp)
                task.didReceive(body)
                task.didFinish()
            }
        }
    }

    func webView(_ webView: WKWebView, stop task: WKURLSchemeTask) {
        lock.lock(); stopped.insert(ObjectIdentifier(task)); lock.unlock()
    }
}


/// Overlay-style scroller: no slot/track, a rounded knob in the theme's faint colour.
final class ThemedScroller: NSScroller {
    var knobColor: NSColor = .tertiaryLabelColor { didSet { needsDisplay = true } }
    override class var isCompatibleWithOverlayScrollers: Bool { true }
    override class func scrollerWidth(for controlSize: NSControl.ControlSize, scrollerStyle: NSScroller.Style) -> CGFloat { 8 }
    override func drawKnobSlot(in slotRect: NSRect, highlight flag: Bool) {}
    override func draw(_ dirtyRect: NSRect) { drawKnob() }
    override func drawKnob() {
        let r = rect(for: .knob).insetBy(dx: 2, dy: 2)
        guard r.height > 4, knobProportion < 1 else { return }
        knobColor.withAlphaComponent(0.55).setFill()
        NSBezierPath(roundedRect: r, xRadius: r.width / 2, yRadius: r.width / 2).fill()
    }
}
