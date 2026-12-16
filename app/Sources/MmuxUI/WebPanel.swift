// App web panels (harness/apps/CONTRACTS.md §12.2): a sandboxed WKWebView per
// `InspectorContentView::AppPanel{app, panel, entry}` (tab `app:<app>/<panel>`, element `apppanel:<app>/<panel>`).
//
//   mmux-app://<app>/<entry> ─► AppSchemeHandler ─► WebPanelView.file(app, path) = mmux_app_panel_file
//   mmux-app://<app>/_blob/<id> (+ Range) ─► WebPanelView.blob = mmux_app_panel_blob (200 / 206)
//                                 (only host == the panel's app; §12.2 CSP + nosniff + no-store headers)
//   WKContentRuleList        ─► block every URL, then ignore-previous-rules for ^mmux-app://<app>/
//   WKNavigationDelegate     ─► cancel any other origin, target=_blank, downloads; uiDelegate opens no windows
//   websiteDataStore = .nonPersistent(), no file URLs ever loaded, Safe Browsing lookups off (no network)
//   WKUserScript (document start, main frame) = app/Resources/mmux-app-bridge.js with {name, panel, theme, scheme}
//   page postMessage {id, op, args} ─► WebPanelView.call(panel id FROM THE TAB, json) = mmux_app_panel_call
//      (main frame of mmux-app://<app> only; the body's own `app` is never read — webpanel.rs ignores it too)
//   core `app_panel_reply` {panel, id, json} ─► reply(): window.__mmuxAppReply(id, ok, value) (main thread)
//   core `app_panel_reply` {panel, event: {sub, msg}} ─► window.__mmuxAppEvent(sub, msg)
//   core `app_panel_reply` {panel, event: {context}}  ─► window.__mmuxAppContext(context)
//      (workspace / focused pane / worktree, computed + coalesced in mmux-ffi apps.rs; Swift only forwards)
//   theme change ─► window.__mmuxAppTheme(vars, scheme) ("mmux:theme" event) · tab closed ─► __mmuxAppClosed()
//   offscreen shots: prepareSnapshot() → takeSnapshot, drawn by draw() (cacheDisplay can't see a WKWebView)
//   GH #8 ctl eval: core `app_panel_reply` {panel, eval: {id, js}} ─► evaluate(): the panel's shown page
//      (callAsyncJavaScript, page world: an expression or a function body, awaited, JSON.stringify'd)
//      ─► call(panel, {op: "ctl.evalResult", args: {eval: id, ok, json | error}}) (webpanel.rs eval_finish;
//      a page posting that op itself is refused in received())
//   GH #7 frames: requestAnimationFrame never ran in a pane while WebKit counted the page as hidden. WebKit's
//      own signal is the window's occlusion state, which macOS reports as "not visible" with the display
//      asleep, the screen locked or a headless/VM session, while mmux is showing the pane: occlusion
//      detection is off for every panel (as it was for offscreen ones), and frameScript backs rAF with a
//      50 ms timer while mmux shows the panel (pageVisible: in a window, not hidden, not minimized) — a
//      pane that isn't shown (another workspace or tab, docked/collapsed, herdr layout, minimized) has
//      neither, and WebKit throttles it as before.
//
// MmuxUI has no FFI: the app target installs `call` / `file` (app/Sources/mmux/CoreBridge.swift, `// f36`).
// MMUX_WEBPANEL_LOG=1: one stderr line per bridge call / reply / blocked load / title change (no data, no bodies).
import AppKit
import WebKit

/// Core `InspectorContentView::AppPanel` (`{"type": "app_panel", "app", "panel", "entry"}`).
public struct AppPanelModel: Codable, Equatable, Sendable {
    public var app: String
    public var panel: String
    /// The `[[ui.panel]] entry` inside the app's bundle (`web/index.html`); empty until the app is known.
    public var entry: String? = nil
    /// Part of equality so show(_:) recreates the page on install or explicit reload.
    public var revision: String? = nil
    /// Element id `apppanel:<app>/<panel>`.
    public var id: String { "apppanel:\(app)/\(panel)" }
    /// The bridge's panel id `<app>/<panel>` (mmux_app_panel_call).
    public var key: String { "\(app)/\(panel)" }
}

/// The core shares a bridge by app/panel. Each page owns only its own subscriptions.
struct PanelEventRoutes {
    private(set) var subscriptions = Set<UInt64>()
    private(set) var watchesContext = false

    mutating func registered(_ sub: UInt64) { subscriptions.insert(sub) }

    mutating func begin(_ op: String, args: Any?) -> Bool {
        // The core accepts both positional and named arguments.
        let first = (args as? [Any])?.first
        let named = args as? [String: Any]
        if op == "unsubscribe" {
            guard let sub = (first ?? named?["sub"]) as? UInt64 else { return false }
            return subscriptions.remove(sub) != nil
        }
        if op == "context", let options = (first ?? named?["opts"]) as? [String: Any],
           let watch = options["watch"] as? Bool {
            watchesContext = watch
        }
        return true
    }
}

/// The panel's host view: one sandboxed WKWebView, its bridge, and its offscreen snapshot.
public final class WebPanelView: NSView, WKNavigationDelegate, WKUIDelegate {
    /// `mmux_app_panel_call(panel, json)`; the reply comes back through `reply(_:)`. Set by the app target.
    nonisolated(unsafe) public static var call: ((_ panel: String, _ json: String) -> Void)?
    /// `mmux_app_panel_file(app, path)` (blocking; called off the main thread). Set by the app target.
    nonisolated(unsafe) public static var file: ((_ app: String, _ path: String) -> Data?)?
    /// `mmux_app_panel_blob(app, id, start, end)` → (bytes, offset, total, type) (blocking; off the main
    /// thread): `mmux-app://<app>/_blob/<id>`, `start < 0` = no Range. Set by the app target.
    nonisolated(unsafe) public static var blob: ((_ app: String, _ id: String, _ start: Int64, _ end: Int64) -> BlobSlice?)?
    /// app/Resources/mmux-app-bridge.js (Contents/Resources in the bundle); override for tests.
    nonisolated(unsafe) public static var bridgeSource: String? = WebPanelView.loadBridge()
    nonisolated(unsafe) static var verbose = ProcessInfo.processInfo.environment["MMUX_WEBPANEL_LOG"] == "1"
    private nonisolated(unsafe) static var live = NSHashTable<WebPanelView>.weakObjects()
    private nonisolated(unsafe) static var rules: [String: WKContentRuleList] = [:]

    public private(set) var panel: AppPanelModel?
    public var theme: UITheme = UITheme(BuiltinThemes.model("graphite")) { didSet { if oldValue !== theme { pushTheme() } } }
    private(set) var web: WKWebView?
    // The page starts at id 1 after every reload. A late reply must never resolve a new promise.
    private var pending: [String: Any] = [:]
    private var routes = PanelEventRoutes()
    private var failure: String?
    private var snapshot: NSImage?
    private var titleWatch: NSKeyValueObservation?
    private var generation = 0
    /// Web content process restarts (a page that keeps crashing stops being reloaded).
    private var restarts: [Date] = []
    /// `--offscreen` only: a transparent, click-through window that hosts the web view (see `offscreen(_:)`).
    private var offscreenHost: NSWindow?

    public override var isFlipped: Bool { true }

    public override init(frame: NSRect) {
        super.init(frame: frame)
        WebPanelView.live.add(self)
    }
    required init?(coder: NSCoder) { fatalError() }

    public override func setFrameSize(_ s: NSSize) {
        super.setFrameSize(s)
        web?.frame = CGRect(origin: .zero, size: bounds.size)
        if let h = offscreenHost { h.setContentSize(bounds.size) }
        syncVisibility()   // GH #7: an empty frame is not shown
    }

    // MARK: inspector glue (InspectorView / InspectorBodies call these)

    /// The panel view inside the inspector content view, if any.
    static func find(in host: NSView) -> WebPanelView? { host.subviews.lazy.compactMap { $0 as? WebPanelView }.first }

    /// Shows the active tab's panel (creating the view), hides it on other tabs, and closes it when
    /// its tab is gone (pending promises reject `internal`).
    static func sync(in host: NSView, inspector m: InspectorModel?, theme: UITheme) {
        let c = m?.content
        let p = c?.kind == "app_panel" ? c?.app_panel : nil
        var v = find(in: host)
        if let v, let cur = v.panel, p?.key != cur.key,
           !(m?.tabs.contains { $0.uri.hasSuffix("app:\(cur.app)/\(cur.panel)") } ?? false) {
            v.close()
        }
        guard let p else { v?.isHidden = true; return }
        if v == nil {
            let nv = WebPanelView(frame: .zero)
            host.addSubview(nv)
            v = nv
        }
        v?.theme = theme
        v?.show(p)
        v?.isHidden = m?.collapsed == true
    }

    /// Frames the panel view (from InspectorBodies.layoutAppPanel).
    static func place(in host: NSView, rect: CGRect) {
        guard let v = find(in: host), v.frame != rect else { return }
        v.frame = rect
    }

    public func show(_ p: AppPanelModel?) {
        guard p != panel else { return }
        guard let p else { close(); return }
        teardown()
        panel = p
        restarts.removeAll()
        load(p)
    }

    // MARK: load

    static func loadBridge() -> String? {
        let candidates = [Bundle.main.url(forResource: "mmux-app-bridge", withExtension: "js")].compactMap { $0 }
        for u in candidates { if let s = try? String(contentsOf: u, encoding: .utf8) { return s } }
        return nil
    }

    /// App and panel names are DNS-label-like (the URL host is the app): `[a-z0-9][a-z0-9-]*`, ≤ 63.
    static func validName(_ s: String) -> Bool {
        guard !s.isEmpty, s.count <= 63, let f = s.unicodeScalars.first, f != "-" else { return false }
        return s.unicodeScalars.allSatisfy { ("a"..."z").contains($0) || ("0"..."9").contains($0) || $0 == "-" }
    }

    /// `mmux-app://<app>/<entry>` with each path segment percent-encoded; nil for an unsafe entry.
    static func entryURL(_ p: AppPanelModel) -> URL? {
        guard let e = p.entry, !e.isEmpty, !e.hasPrefix("/"), !e.contains("\\") else { return nil }
        let segs = e.split(separator: "/", omittingEmptySubsequences: false).map(String.init)
        guard !segs.contains(where: { $0.isEmpty || $0 == "." || $0 == ".." }) else { return nil }
        let enc = segs.map { $0.addingPercentEncoding(withAllowedCharacters: .urlPathAllowed.subtracting(CharacterSet(charactersIn: "/?#;"))) ?? "" }
        return URL(string: "mmux-app://\(p.app)/\(enc.joined(separator: "/"))")
    }

    /// The content rules: block everything, then let `mmux-app://<app>/…` and inline `data:` (no I/O; CSP
    /// `img-src data:`) through.
    static func ruleJSON(app: String) -> String {
        """
        [{"trigger":{"url-filter":".*"},"action":{"type":"block"}},\
        {"trigger":{"url-filter":"^mmux-app://\(app)/","url-filter-is-case-sensitive":true},"action":{"type":"ignore-previous-rules"}},\
        {"trigger":{"url-filter":"^data:"},"action":{"type":"ignore-previous-rules"}}]
        """
    }

    /// Compiles (once per app) the rule list into a store under the temp dir (never ~/Library).
    static func ruleList(app: String, _ done: @escaping (WKContentRuleList?, String?) -> Void) {
        if let r = rules[app] { done(r, nil); return }
        let dir = URL(fileURLWithPath: NSTemporaryDirectory()).appendingPathComponent("mmux-webpanel-rules", isDirectory: true)
        try? FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true)
        guard let store = WKContentRuleListStore(url: dir) else { done(nil, "no content rule store"); return }
        store.compileContentRuleList(forIdentifier: "mmux-app.\(app)", encodedContentRuleList: ruleJSON(app: app)) { list, err in
            DispatchQueue.main.async {
                if let list { rules[app] = list }
                done(list, list == nil ? "content rules: \(err?.localizedDescription ?? "failed")" : nil)
            }
        }
    }

    private func fail(_ why: String) {
        failure = why
        Self.log("\(panel?.key ?? "-") cannot load: \(why)")
        needsDisplay = true
    }

    private func load(_ p: AppPanelModel) {
        failure = nil
        snapshot = nil
        needsDisplay = true
        guard Self.validName(p.app), Self.validName(p.panel) else { fail("bad app or panel name"); return }
        guard p.entry?.isEmpty == false else { failure = "Loading \(p.panel)…"; return }   // app not in the model yet
        guard let url = Self.entryURL(p) else { fail("bad panel entry \(p.entry ?? "")"); return }
        guard let js = Self.bridgeSource else { fail("mmux-app-bridge.js is missing from the app bundle"); return }
        generation += 1
        let gen = generation
        // no rule list, no page: the rules are a required layer, not an optimisation
        Self.ruleList(app: p.app) { [weak self] list, err in
            guard let self, self.generation == gen, self.panel == p else { return }
            guard let list else { self.fail(err ?? "content rules failed"); return }
            self.start(p, url: url, js: js, rules: list)
        }
    }

    private func start(_ p: AppPanelModel, url: URL, js: String, rules: WKContentRuleList) {
        let cfg = WKWebViewConfiguration()
        cfg.websiteDataStore = .nonPersistent()
        cfg.setURLSchemeHandler(AppSchemeHandler(app: p.app), forURLScheme: "mmux-app")
        let ucc = cfg.userContentController
        ucc.add(rules)
        let initJSON = Self.json(["name": p.app, "panel": p.panel, "theme": Self.vars(theme), "scheme": theme.isLight ? "light" : "dark"])
        ucc.addUserScript(WKUserScript(source: js.replacingOccurrences(of: "/*@MMUX_INIT@*/null", with: initJSON),
                                       injectionTime: .atDocumentStart, forMainFrameOnly: true))
        // GH #7: rAF keeps running while mmux shows the panel (file header)
        ucc.addUserScript(WKUserScript(source: Self.frameScript.replacingOccurrences(of: "/*@MMUX_VISIBLE@*/false", with: pageVisible ? "true" : "false"),
                                       injectionTime: .atDocumentStart, forMainFrameOnly: true))
        ucc.add(WeakHandler(self), name: "mmuxApp")
        cfg.preferences.javaScriptCanOpenWindowsAutomatically = false
        cfg.preferences.isFraudulentWebsiteWarningEnabled = false   // Safe Browsing lookups are network
        cfg.preferences.isElementFullscreenEnabled = false
        cfg.defaultWebpagePreferences.allowsContentJavaScript = true
        cfg.mediaTypesRequiringUserActionForPlayback = .all
        cfg.suppressesIncrementalRendering = false
        if Self.offscreen(self) { Self.noHiddenThrottling(cfg.preferences) }
        let w = KeyedWebView(frame: bounds, configuration: cfg)   // web panes: keys through core first (WebPane.swift)
        w.owner = self
        w.navigationDelegate = self
        w.uiDelegate = self
        w.allowsBackForwardNavigationGestures = false
        w.allowsLinkPreview = false
        w.allowsMagnification = false
        w.setValue(false, forKey: "drawsBackground")
        w.appearance = NSAppearance(named: theme.isLight ? .aqua : .darkAqua)
        w.autoresizingMask = [.width, .height]
        titleWatch = w.observe(\.title, options: [.new]) { [weak self] wv, _ in
            MainActor.assumeIsolated {
                guard let self, Self.verbose else { return }
                Self.log("\(self.panel?.key ?? "-") title \(wv.title ?? "")")
            }
        }
        web = w
        // GH #7: WebKit's "page hidden" comes from the window's occlusion state, which is wrong for a pane mmux
        // shows (display asleep, locked screen, headless / VM session; offscreen: an alpha-0 host). mmux knows
        // when the panel is shown (pageVisible); a hidden / removed view or a minimized window still hides it.
        if w.responds(to: NSSelectorFromString("_setWindowOcclusionDetectionEnabled:")) { w.setValue(false, forKey: "windowOcclusionDetectionEnabled") }
        sentVisible = nil
        if Self.offscreen(self) {
            let h = Self.sharedOffscreenHost(size: bounds.size)
            h.contentView?.addSubview(w)
            w.frame = CGRect(origin: .zero, size: bounds.size)
            offscreenHost = h
        } else {
            addSubview(w)
        }
        w.load(URLRequest(url: url, cachePolicy: .reloadIgnoringLocalCacheData))
        Self.log("\(p.key) load \(url.absoluteString)")
    }

    /// Panel closed: reject pending promises (`internal`), then drop the page.
    func close() {
        if let w = web {
            w.evaluateJavaScript("window.__mmuxAppClosed && window.__mmuxAppClosed()") { _, _ in w.removeFromSuperview() }
        }
        teardown(remove: false)
        panel = nil
        removeFromSuperview()
    }

    private func teardown(remove: Bool = true) {
        generation += 1
        titleWatch = nil
        if let w = web {
            w.configuration.userContentController.removeScriptMessageHandler(forName: "mmuxApp")
            w.navigationDelegate = nil
            w.uiDelegate = nil
            w.stopLoading()
            if remove { w.removeFromSuperview() }
        }
        // the shared host window stays ordered in: closing or releasing it would be the app's "last window
        // closed" (applicationShouldTerminateAfterLastWindowClosed) when offscreen — the app quit on `inspector close`
        offscreenHost = nil
        web = nil
        if let panel {
            for sub in routes.subscriptions { Self.unsubscribe(panel.key, sub) }
        }
        routes = PanelEventRoutes()
        pending.removeAll()
        snapshot = nil
        failure = nil
    }

    // MARK: theme

    /// The panel's CSS variables (`--mmux-<name>`; fleet-health / beads-fleet boards use these names). `--mmux-faint` is
    /// decorative only (fu-ui); text is `--mmux-muted`, control outlines `--mmux-input`.
    static func vars(_ t: UITheme) -> [String: String] {
        let u = t.model.ui
        let pick: [(String, String, String)] = [
            ("bg", "insp", "#1c1f29"), ("fg", "fg", "#dfe2ea"), ("muted", "muted", "#9399a9"), ("faint", "faint", "#5c6274"),
            ("surface", "sel", "rgba(255,255,255,.07)"), ("border", "line2", "rgba(255,255,255,.1)"),
            // fu-ui: form-control outlines (selects, text fields, buttons) ≥ 3:1; `border` stays the table hairline
            ("input", "input", "rgba(255,255,255,.36)"),
            ("accent", "fn", "#8fb8ff"), ("ok", "ok", "#9fe0c4"), ("warn", "warn", "#f5d06a"), ("error", "err", "#f3a0a8"),
        ]
        var o: [String: String] = [:]
        for (k, tok, dflt) in pick { o[k] = u[tok] ?? dflt }
        return o
    }

    private func pushTheme() {
        needsDisplay = true
        guard let w = web else { return }
        w.appearance = NSAppearance(named: theme.isLight ? .aqua : .darkAqua)
        let args = Self.json([Self.vars(theme), theme.isLight ? "light" : "dark"] as [Any])
        w.evaluateJavaScript("window.__mmuxAppTheme && window.__mmuxAppTheme.apply(null, \(args))")
        snapshot = nil
    }

    // MARK: bridge

    /// A page message: only from this panel's web view, main frame, origin mmux-app://<app>.
    fileprivate func received(_ m: WKScriptMessage) {
        guard let p = panel, let w = web, m.webView === w, m.frameInfo.isMainFrame,
              m.frameInfo.securityOrigin.protocol == "mmux-app", m.frameInfo.securityOrigin.host == p.app else {
            Self.log("\(panel?.key ?? "-") refused a message from \(m.frameInfo.securityOrigin.protocol)://\(m.frameInfo.securityOrigin.host)")
            return
        }
        var body = m.body as? [String: Any] ?? [:]
        let id = body["id"]
        // GH #8: only Swift answers a ctl eval (evaluate()); a page can't post that op
        if body["op"] as? String == Self.evalOp {
            Self.log("\(p.key) refused a page message with op \(Self.evalOp)")
            deliver(id: id ?? NSNull(), ok: false, value: ["code": "invalid", "message": "unknown op \"\(Self.evalOp)\""])
            return
        }
        let wire = (body["op"] as? String == "subscribe" ? "sub:" : "") + UUID().uuidString
        body["id"] = wire
        guard JSONSerialization.isValidJSONObject(body), let d = try? JSONSerialization.data(withJSONObject: body),
              let s = String(data: d, encoding: .utf8) else {
            if let id { deliver(id: id, ok: false, value: ["code": "invalid", "message": "not a JSON object {id, op, args}"]) }
            return
        }
        let key = id.map { Self.json($0) } ?? "null"
        Self.log("\(p.key) call op=\(body["op"] as? String ?? "?") id=\(key)")
        guard let call = Self.call else {
            deliver(id: id ?? NSNull(), ok: false, value: ["code": "internal", "message": "no core"])
            return
        }
        // Match MAX_MESSAGE in webpanel.rs before copying data into the FFI queue.
        guard d.count <= Self.maxMessageBytes else {
            deliver(id: id ?? NSNull(), ok: false, value: ["code": "invalid", "reason": "too_large",
                    "message": "message is \(d.count) bytes (max \(Self.maxMessageBytes)) (too_large)"])
            return
        }
        let op = body["op"] as? String ?? ""
        guard routes.begin(op, args: body["args"]) else {
            deliver(id: id ?? NSNull(), ok: true, value: ["removed": false])
            return
        }
        pending[wire] = id ?? NSNull()
        // A local watch:false must not switch off another window's shared watch.
        if op == "context", !routes.watchesContext,
           Self.live.allObjects.contains(where: { $0 !== self && $0.panel?.key == p.key && $0.routes.watchesContext }) {
            call(p.key, Self.json(["op": "context", "id": wire]))
        } else {
            call(p.key, s)
        }
    }

    static let maxMessageBytes = 256 * 1024

    private static func unsubscribe(_ panel: String, _ sub: UInt64) {
        call?(panel, json(["op": "unsubscribe", "args": [sub]] as [String: Any]))
    }

    private func deliver(id: Any, ok: Bool, value: Any) {
        let key = Self.json(id)
        guard let w = web else { return }
        let v = value is NSNull ? "null" : Self.json(value)
        Self.log("\(panel?.key ?? "-") reply id=\(key) \(ok ? "ok" : "err \((value as? [String: Any])?["code"] as? String ?? "?")")")
        w.evaluateJavaScript("window.__mmuxAppReply(\(key), \(ok), \(v))")
    }

    private func event(sub: Any, msg: Any) {
        guard let w = web else { return }
        Self.log("\(panel?.key ?? "-") event sub=\(Self.json(sub))")
        w.evaluateJavaScript("window.__mmuxAppEvent(\(Self.json(sub)), \(Self.json(msg)))")
    }

    private func contextEvent(_ ctx: Any) {
        guard let w = web else { return }
        Self.log("\(panel?.key ?? "-") context")
        w.evaluateJavaScript("window.__mmuxAppContext && window.__mmuxAppContext(\(Self.json(ctx)))")
    }

    /// `app_panel_reply` callback kind: `{panel, id, json: {id, ok, value}}`, `{panel, event: {sub, msg}}`
    /// or `{panel, event: {context}}`.
    public static func reply(_ json: String) {
        let route = {
            guard let o = (try? JSONSerialization.jsonObject(with: Data(json.utf8), options: [.fragmentsAllowed])) as? [String: Any],
                  let key = o["panel"] as? String else { return }
            let views = live.allObjects.filter { $0.panel?.key == key && $0.web != nil }
            if let ev = o["eval"] as? [String: Any], let id = ev["id"] as? String {
                // GH #8: the page the user sees (a pane or the active tab), else any live one
                guard let v = views.first(where: { $0.pageVisible }) ?? views.first else {
                    evalResult(key, id, ["ok": false, "error": "panel \(key) is not open"])
                    return
                }
                v.evaluate(id: id, js: ev["js"] as? String ?? "")
                return
            }
            if let ev = o["event"] as? [String: Any], let ctx = ev["context"] {
                for v in views where v.routes.watchesContext { v.contextEvent(ctx) }
                return
            }
            if let ev = o["event"] as? [String: Any] {
                guard let sub = ev["sub"] as? UInt64 else { return }
                for v in views where v.routes.subscriptions.contains(sub) {
                    v.event(sub: sub, msg: ev["msg"] ?? NSNull())
                }
                return
            }
            let r = o["json"] as? [String: Any] ?? [:]
            guard let wire = (r["id"] ?? o["id"]) as? String else { return }
            let ok = r["ok"] as? Bool ?? false
            let sub = ok && wire.hasPrefix("sub:") ? (r["value"] as? [String: Any])?["sub"] as? UInt64 : nil
            guard let v = views.first(where: { $0.pending[wire] != nil }),
                  let id = v.pending.removeValue(forKey: wire) else {
                // Subscribe may finish just after the old page was torn down.
                if let sub { unsubscribe(key, sub) }
                return
            }
            if let sub { v.routes.registered(sub) }
            v.deliver(id: id, ok: ok, value: r["value"] ?? NSNull())
        }
        if Thread.isMainThread { MainActor.assumeIsolated { route() } } else { DispatchQueue.main.async { route() } }
    }

    // MARK: GH #8: ctl eval

    /// The bridge op of an eval answer (webpanel.rs EVAL_OP).
    static let evalOp = "ctl.evalResult"
    /// webpanel.rs MAX_EVAL_RESULT.
    static let maxEvalResult = 200 * 1024

    /// Answers eval `id` of `panel` to core.
    static func evalResult(_ panel: String, _ id: String, _ args: [String: Any]) {
        var a = args
        a["eval"] = id
        log("\(panel) eval \((args["ok"] as? Bool) == true ? "ok" : "err")")
        call?(panel, json(["id": "ctl-eval-reply", "op": evalOp, "args": a] as [String: Any]))
    }

    /// The function body callAsyncJavaScript runs: `js` as an expression (`document.title`) or as statements
    /// (`const n = 1; return n`), awaited; the value as JSON text (undefined / functions → null).
    static func evalBody(_ js: String, expression: Bool, marker: String) -> String {
        var e = js.trimmingCharacters(in: .whitespacesAndNewlines)
        while e.hasSuffix(";") { e = String(e.dropLast()).trimmingCharacters(in: .whitespacesAndNewlines) }
        let m = json(marker)
        // expression: a marker on window says the body compiled and started (removed when it finishes)
        let inner = expression ? "return (\n\(e)\n);" : js
        return (expression ? "window[\(m)] = true;\n" : "")
            + "const __mmuxEvalValue = await (async () => {\n\(inner)\n})();\n"
            + (expression ? "delete window[\(m)];\n" : "")
            + "const __mmuxEvalJSON = JSON.stringify(__mmuxEvalValue);\nreturn __mmuxEvalJSON === undefined ? \"null\" : __mmuxEvalJSON;"
    }

    static func jsError(_ e: Error) -> String {
        let ns = e as NSError
        return ns.userInfo["WKJavaScriptExceptionMessage"] as? String ?? ns.localizedDescription
    }

    /// Runs a ctl eval in this page (main thread) and answers core. An expression first; if that does not
    /// even compile (the marker never ran), the same text as a function body.
    func evaluate(id: String, js: String) {
        guard let p = panel, let w = web, failure == nil else {
            Self.evalResult(panel?.key ?? "-", id, ["ok": false, "error": "the panel has no page (\(failure ?? "not loaded"))"])
            return
        }
        let key = p.key
        let marker = "__mmuxEvalRan_\(UUID().uuidString.replacingOccurrences(of: "-", with: ""))"
        let done: (Result<Any, Error>) -> Void = { r in
            switch r {
            case .success(let v):
                let s = v as? String ?? "null"
                if s.utf8.count > Self.maxEvalResult {
                    Self.evalResult(key, id, ["ok": false, "error": "result is \(s.utf8.count) bytes of JSON (max \(Self.maxEvalResult))"])
                } else {
                    Self.evalResult(key, id, ["ok": true, "json": s])
                }
            case .failure(let e): Self.evalResult(key, id, ["ok": false, "error": Self.jsError(e)])
            }
        }
        Self.log("\(key) eval id=\(id)")
        w.callAsyncJavaScript(Self.evalBody(js, expression: true, marker: marker), arguments: [:], in: nil, in: .page) { [weak self, weak w] r in
            guard case .failure(let e) = r, let w else { done(r); return }
            // failed: did the expression start? (reads and clears the marker) A SyntaxError before it started means
            // the text is statements: run it as a function body (never twice: nothing of it ran)
            w.callAsyncJavaScript("const r = window[m] === true; delete window[m]; return r;", arguments: ["m": marker], in: nil, in: .page) { ran in
                let started = (try? ran.get()) as? Bool ?? true
                guard !started, Self.jsError(e).contains("SyntaxError"), self?.web === w else { done(r); return }
                w.callAsyncJavaScript(Self.evalBody(js, expression: false, marker: marker), arguments: [:], in: nil, in: .page, completionHandler: done)
            }
        }
    }

    // MARK: GH #7: frames while shown

    /// Document start, page world: `requestAnimationFrame` callbacks also get a 50 ms timer while mmux shows the
    /// panel (`__mmuxAppVisible(true)`), so a page that draws in rAF works even when WebKit's own frames stop;
    /// when WebKit's frames run (the normal case) they come first and the timer does nothing. Hidden: native only.
    static let frameScript = """
    (function () {
      "use strict";
      var raf = window.requestAnimationFrame.bind(window), caf = window.cancelAnimationFrame.bind(window);
      var setT = window.setTimeout.bind(window), clearT = window.clearTimeout.bind(window);
      var now = performance.now.bind(performance);
      var visible = /*@MMUX_VISIBLE@*/false, next = 1, cbs = new Map();
      function run(id, t) {
        var c = cbs.get(id); if (!c) return;
        cbs.delete(id); caf(c.n); if (c.t) clearT(c.t);
        c.f(t);
      }
      function arm(id, c) { if (visible && !c.t) c.t = setT(function () { run(id, now()); }, 50); }
      Object.defineProperty(window, "requestAnimationFrame", { configurable: true, writable: true, value: function requestAnimationFrame(f) {
        if (typeof f !== "function") return raf(f);
        var id = next++, c = { f: f, n: 0, t: 0 };
        c.n = raf(function (t) { run(id, t); });
        cbs.set(id, c); arm(id, c);
        return id;
      } });
      Object.defineProperty(window, "cancelAnimationFrame", { configurable: true, writable: true, value: function cancelAnimationFrame(id) {
        var c = cbs.get(id); if (!c) return;
        cbs.delete(id); caf(c.n); if (c.t) clearT(c.t);
      } });
      Object.defineProperty(window, "__mmuxAppVisible", { value: function (v) {
        visible = v === true;
        cbs.forEach(function (c, id) { if (visible) arm(id, c); else if (c.t) { clearT(c.t); c.t = 0; } });
      } });
    })();
    """

    /// mmux shows this panel: in a window, not hidden (itself or an ancestor: another tab, collapsed, herdr), the
    /// page's window ordered in and not minimized (offscreen runs: the shared host window).
    var pageVisible: Bool {
        guard let w = web, let pw = w.window, window != nil, pw.isVisible, !pw.isMiniaturized else { return false }
        return !isHiddenOrHasHiddenAncestor && bounds.width > 0 && bounds.height > 0
    }
    private var sentVisible: Bool?
    private var windowObservers: [NSObjectProtocol] = []

    /// Tells the page when it starts / stops being shown (frameScript).
    func syncVisibility(force: Bool = false) {
        guard let w = web else { return }
        let v = pageVisible
        guard force || v != sentVisible else { return }
        sentVisible = v
        Self.log("\(panel?.key ?? "-") visible \(v)")
        w.evaluateJavaScript("window.__mmuxAppVisible && window.__mmuxAppVisible(\(v))")
    }

    public override func viewDidMoveToWindow() {
        super.viewDidMoveToWindow()
        for o in windowObservers { NotificationCenter.default.removeObserver(o) }
        windowObservers = []
        if let win = window {
            for n in [NSWindow.didMiniaturizeNotification, NSWindow.didDeminiaturizeNotification] {
                windowObservers.append(NotificationCenter.default.addObserver(forName: n, object: win, queue: .main) { [weak self] _ in
                    MainActor.assumeIsolated { self?.syncVisibility() }
                })
            }
        }
        syncVisibility()
    }
    public override func viewDidHide() { super.viewDidHide(); syncVisibility() }
    public override func viewDidUnhide() { super.viewDidUnhide(); syncVisibility() }

    // MARK: navigation (no other origin, no new windows, no downloads)

    static func allowed(_ u: URL?, app: String) -> Bool {
        guard let u else { return false }
        return u.scheme == "mmux-app" && u.host == app
    }

    public func webView(_ webView: WKWebView, decidePolicyFor a: WKNavigationAction,
                        decisionHandler: @escaping @MainActor @Sendable (WKNavigationActionPolicy) -> Void) {
        let ok = a.targetFrame != nil && !a.shouldPerformDownload && Self.allowed(a.request.url, app: panel?.app ?? "")
        if !ok { Self.log("\(panel?.key ?? "-") blocked navigation to \(Self.origin(a.request.url))\(a.targetFrame == nil ? " (new window)" : "")") }
        decisionHandler(ok ? .allow : .cancel)
    }

    public func webView(_ webView: WKWebView, decidePolicyFor r: WKNavigationResponse,
                        decisionHandler: @escaping @MainActor @Sendable (WKNavigationResponsePolicy) -> Void) {
        let ok = r.canShowMIMEType && Self.allowed(r.response.url, app: panel?.app ?? "")
        if !ok { Self.log("\(panel?.key ?? "-") blocked response from \(Self.origin(r.response.url))") }
        decisionHandler(ok ? .allow : .cancel)
    }

    public func webView(_ webView: WKWebView, createWebViewWith configuration: WKWebViewConfiguration,
                        for a: WKNavigationAction, windowFeatures: WKWindowFeatures) -> WKWebView? {
        Self.log("\(panel?.key ?? "-") blocked window.open to \(Self.origin(a.request.url))")
        return nil
    }

    public func webView(_ webView: WKWebView, didFinish navigation: WKNavigation!) {
        guard webView === web else { return }
        snapshot = nil
        needsDisplay = true
        syncVisibility(force: true)   // GH #7: the new document's frameScript starts from the load-time value
    }

    public func webView(_ webView: WKWebView, didFail navigation: WKNavigation!, withError error: Error) {
        guard webView === web else { return }
        loadFailed(error)   // f43 (Diptych P1): say so, with Retry, instead of a blank panel
    }

    public func webView(_ webView: WKWebView, didFailProvisionalNavigation navigation: WKNavigation!, withError error: Error) {
        guard webView === web else { return }
        loadFailed(error)   // f43
    }

    private func loadFailed(_ error: Error) {   // f43
        if (error as NSError).code == NSURLErrorCancelled { return }   // a reload replaced it
        teardown()
        fail("the page didn't load (\(error.localizedDescription))")
    }

    /// f43: the Retry link under a failure line (window-independent, view coordinates).
    private var retryRect: CGRect?

    public override func mouseDown(with e: NSEvent) {   // f43: Retry
        let p = convert(e.locationInWindow, from: nil)
        if failure != nil, let r = retryRect, r.contains(p), let pp = panel { restarts = []; teardown(); load(pp); return }
        super.mouseDown(with: e)
    }

    public func webViewWebContentProcessDidTerminate(_ webView: WKWebView) {
        guard webView === web else { return }
        // the page's promises died with it; start over
        guard let p = panel else { return }
        restarts = restarts.filter { $0.timeIntervalSinceNow > -60 } + [Date()]
        teardown()
        if restarts.count > 3 { fail("the page stopped 4 times in a minute"); return }
        Self.log("\(p.key) web content process ended; reloading")
        load(p)
    }

    // MARK: drawing + shots

    /// Takes a WKWebView snapshot so offscreen shots include the panel.
    public func prepareSnapshot(_ done: @escaping () -> Void) {
        guard let w = web, !isHidden, w.bounds.width > 0, w.bounds.height > 0 else { done(); return }
        let requested = generation
        w.takeSnapshot(with: nil) { [weak self] img, _ in
            defer { done() }
            guard let self, generation == requested else { return }
            snapshot = img
            needsDisplay = true
        }
    }

    public override func draw(_ dirty: NSRect) {
        let t = theme
        Draw.fill(bounds, t["insp"])
        if let img = snapshot {
            img.draw(in: bounds, from: .zero, operation: .sourceOver, fraction: 1, respectFlipped: true, hints: nil)
        } else if let f = failure {
            // quiet state: red only on the glyph when it is an error
            let loading = f.hasSuffix("…")
            if !loading { Draw.text("⚠", x: 16, midY: 20, font: UITheme.sans(11), color: t["err"]) }
            Draw.text(loading ? f : "This panel can't load: \(f)", x: loading ? 16 : 34, midY: 20, font: UITheme.sans(12.5),
                      color: t["muted"], maxWidth: max(0, bounds.width - 50))
            retryRect = nil
            if !loading {   // f43: Retry (reloads the page; the app's logs are in the Apps tab)
                let f = UITheme.sans(12.5, .medium)
                let end = Draw.text("Retry", x: 34, midY: 44, font: f, color: t["fn"])
                retryRect = CGRect(x: 28, y: 32, width: end - 22, height: 24)
                Draw.text("· logs: Apps tab › \(panel?.app ?? "app") › Logs", x: end + 8, midY: 44, font: UITheme.sans(12), color: t["muted"], maxWidth: max(0, bounds.width - end - 20))
            }
        }
    }

    // MARK: helpers

    /// `--offscreen` (ui tests): the app window is never ordered in, so WebKit treats the page as hidden,
    /// throttles its timers and suspends its processes until the GPU process is killed as unresponsive (seen
    /// in the VM ~3 s after load). Only there: the web view lives in an ordered-in, fully transparent,
    /// click-through window, and hidden-page throttling is off (WKPreferences / WKWebView SPI via KVC's
    /// `_set<Key>:` lookup, skipped when absent). Shots use takeSnapshot either way.
    static func offscreen(_ v: NSView) -> Bool {
        var p: NSView? = v
        while let q = p, !(q is RootView) { p = q.superview }
        return (p as? RootView)?.offscreen == true
    }

    /// One transparent, click-through window for every offscreen panel; created once, never closed.
    private nonisolated(unsafe) static var offscreenWindow: NSWindow?
    static func sharedOffscreenHost(size: CGSize) -> NSWindow {
        if let h = offscreenWindow {
            h.setContentSize(CGSize(width: max(1, size.width), height: max(1, size.height)))
            return h
        }
        let h = NSWindow(contentRect: CGRect(x: 0, y: 0, width: max(1, size.width), height: max(1, size.height)),
                         styleMask: .borderless, backing: .buffered, defer: false)
        h.isReleasedWhenClosed = false
        h.alphaValue = 0
        h.ignoresMouseEvents = true
        h.collectionBehavior = [.transient, .ignoresCycle, .stationary]
        h.orderFrontRegardless()
        offscreenWindow = h
        return h
    }

    static func noHiddenThrottling(_ prefs: WKPreferences) {
        for key in ["hiddenPageDOMTimerThrottlingEnabled", "hiddenPageDOMTimerThrottlingAutoIncreases", "pageVisibilityBasedProcessSuppressionEnabled"] {
            let setter = NSSelectorFromString("_set\(key.prefix(1).uppercased())\(key.dropFirst()):")
            if prefs.responds(to: setter) { prefs.setValue(false, forKey: key) }
        }
        // the VM's GPU process stops answering ~3 s after a page renders offscreen; WebKit then kills it and,
        // after 3 in 30 s, every web content process. Offscreen only: draw in the web content process instead
        // (`+[WKPreferences _features]` / `-_setEnabled:forFeature:` SPI; skipped when absent).
        let featuresSel = NSSelectorFromString("_features"), setSel = NSSelectorFromString("_setEnabled:forFeature:")
        guard (WKPreferences.self as AnyObject).responds(to: featuresSel), prefs.responds(to: setSel),
              let features = (WKPreferences.self as AnyObject).perform(featuresSel)?.takeUnretainedValue() as? [NSObject] else { return }
        typealias SetFn = @convention(c) (AnyObject, Selector, Bool, AnyObject) -> Void
        let set = unsafeBitCast(prefs.method(for: setSel), to: SetFn.self)
        for f in features {
            guard let key = f.value(forKey: "key") as? String, key.hasPrefix("UseGPUProcessFor") else { continue }
            set(prefs, setSel, false, f)
            log("offscreen: \(key) off")
        }
    }

    static func json(_ v: Any) -> String {
        guard let d = try? JSONSerialization.data(withJSONObject: v, options: [.fragmentsAllowed, .withoutEscapingSlashes]),
              var s = String(data: d, encoding: .utf8) else { return "null" }
        // JSON is JS except U+2028/2029 in older engines; never let "</script>"-like text matter either
        s = s.replacingOccurrences(of: "\u{2028}", with: "\\u2028").replacingOccurrences(of: "\u{2029}", with: "\\u2029")
        return s
    }

    static func origin(_ u: URL?) -> String {
        guard let u else { return "(none)" }
        return "\(u.scheme ?? "?")://\(u.host ?? "")\(u.port.map { ":\($0)" } ?? "")"
    }

    static func log(_ s: String) {
        guard verbose else { return }
        FileHandle.standardError.write(Data("webpanel: \(s)\n".utf8))
    }
}

/// The content controller retains its handlers: a weak hop so a closed panel can go away.
private final class WeakHandler: NSObject, WKScriptMessageHandler {
    weak var view: WebPanelView?
    init(_ v: WebPanelView) { view = v }
    func userContentController(_ ucc: WKUserContentController, didReceive m: WKScriptMessage) {
        MainActor.assumeIsolated { view?.received(m) }
    }
}

/// One answer to a `_blob/<id>` request (docs/apps.md §16).
public struct BlobSlice: Sendable {
    public let bytes: Data
    public let offset: UInt64
    public let total: UInt64
    public let type: String
    public init(bytes: Data, offset: UInt64, total: UInt64, type: String) { self.bytes = bytes; self.offset = offset; self.total = total; self.type = type }
}

/// `mmux-app://<app>/<path>` → the panel's bundle files (core: relative, no `..`, no symlink out);
/// `mmux-app://<app>/_blob/<sha256-…>` → the app's blob through the Mac's daemon (Range → 206).
final class AppSchemeHandler: NSObject, WKURLSchemeHandler {
    /// §12.2 response CSP, plus `style-src mmux-app: 'unsafe-inline'`: without it `default-src` blocks every
    /// inline `<style>` (the fixture board, fleet-health and beads-fleet all use one). CSS `url()` loads stay
    /// under img-src / font-src (= default-src), so inline styles open no network path.
    static let csp = "default-src mmux-app:; script-src mmux-app: 'unsafe-inline'; style-src mmux-app: 'unsafe-inline'; connect-src 'none'; img-src mmux-app: data:; frame-src 'none'"
    let app: String
    private var stopped = Set<ObjectIdentifier>()
    private let lock = NSLock()

    init(app: String) { self.app = app }

    static func mime(_ path: String) -> String {
        switch (path as NSString).pathExtension.lowercased() {
        case "html", "htm": return "text/html; charset=utf-8"
        case "js", "mjs": return "text/javascript; charset=utf-8"
        case "css": return "text/css; charset=utf-8"
        case "json", "map": return "application/json"
        case "svg": return "image/svg+xml"
        case "png": return "image/png"
        case "jpg", "jpeg": return "image/jpeg"
        case "gif": return "image/gif"
        case "webp": return "image/webp"
        case "ico": return "image/x-icon"
        case "woff2": return "font/woff2"
        case "woff": return "font/woff"
        case "ttf": return "font/ttf"
        case "otf": return "font/otf"
        case "wasm": return "application/wasm"
        case "txt", "md": return "text/plain; charset=utf-8"
        default: return "application/octet-stream"
        }
    }

    func webView(_ webView: WKWebView, start task: WKURLSchemeTask) {
        let url = task.request.url
        let key = ObjectIdentifier(task)
        let app = self.app
        // another app's files are never served to this panel (the rule list stops them first)
        guard let url, url.scheme == "mmux-app", url.host == app else {
            WebPanelView.log("\(app) refused a cross-app file request to \(WebPanelView.origin(url))")
            finish(task, key: key, url: url, status: 403, body: Data(), mime: "text/plain")
            return
        }
        let path = String(url.path.drop(while: { $0 == "/" }))
        if path.hasPrefix("_blob/") {
            blob(task, key: key, url: url, id: String(path.dropFirst("_blob/".count)))
            return
        }
        let fetch = WebPanelView.file
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            let body = path.isEmpty ? nil : fetch?(app, path)
            DispatchQueue.main.async {
                self?.finish(task, key: key, url: url, status: body == nil ? 404 : 200, body: body ?? Data(),
                             mime: body == nil ? "text/plain" : AppSchemeHandler.mime(path))
            }
        }
    }

    /// `bytes=a-b` / `bytes=a-` / `bytes=-n` → (start, end) for the core (`end < 0`: to the end; a
    /// suffix asks for the size first); nil: no (single) range.
    static func range(_ h: String?) -> (Int64, Int64)? {
        guard let h, h.hasPrefix("bytes="), !h.contains(",") else { return nil }
        let spec = h.dropFirst("bytes=".count)
        let parts = spec.split(separator: "-", maxSplits: 1, omittingEmptySubsequences: false).map { $0.trimmingCharacters(in: .whitespaces) }
        guard parts.count == 2 else { return nil }
        if parts[0].isEmpty { return Int64(parts[1]).map { (-2 - $0, -1) } } // suffix: resolved below
        guard let a = Int64(parts[0]), a >= 0 else { return nil }
        if parts[1].isEmpty { return (a, -1) }
        guard let b = Int64(parts[1]), b >= a else { return nil }
        return (a, b)
    }

    private func blob(_ task: WKURLSchemeTask, key: ObjectIdentifier, url: URL, id: String) {
        let app = self.app
        let rangeHeader = task.request.value(forHTTPHeaderField: "Range")
        let fetch = WebPanelView.blob
        DispatchQueue.global(qos: .userInitiated).async { [weak self] in
            var r = AppSchemeHandler.range(rangeHeader)
            if let (s, _) = r, s <= -2 { // bytes=-n: the last n bytes, once the size is known
                let n = -2 - s
                let total = fetch?(app, id, 0, 0)?.total ?? 0
                r = (max(0, Int64(total) - n), -1)
            }
            let slice = fetch?(app, id, r?.0 ?? -1, r?.1 ?? -1)
            DispatchQueue.main.async {
                guard let self else { return }
                guard let slice else {
                    self.finish(task, key: key, url: url, status: rangeHeader == nil ? 404 : 416, body: Data(), mime: "text/plain")
                    return
                }
                var extra = ["Accept-Ranges": "bytes"]
                if r != nil {
                    let last = slice.bytes.isEmpty ? slice.offset : slice.offset + UInt64(slice.bytes.count) - 1
                    extra["Content-Range"] = "bytes \(slice.offset)-\(last)/\(slice.total)"
                }
                self.finish(task, key: key, url: url, status: r == nil ? 200 : 206, body: slice.bytes, mime: slice.type, extra: extra)
            }
        }
    }

    private func finish(_ task: WKURLSchemeTask, key: ObjectIdentifier, url: URL?, status: Int, body: Data, mime: String, extra: [String: String] = [:]) {
        lock.lock(); let gone = stopped.remove(key) != nil; lock.unlock()
        if gone { return }
        var headers = ["Content-Type": mime, "Content-Security-Policy": AppSchemeHandler.csp,
                       "X-Content-Type-Options": "nosniff", "Cache-Control": "no-store", "Content-Length": "\(body.count)"]
        headers.merge(extra) { _, b in b }
        let resp = HTTPURLResponse(url: url ?? URL(string: "mmux-app://invalid/")!, statusCode: status, httpVersion: "HTTP/1.1", headerFields: headers)!
        task.didReceive(resp)
        task.didReceive(body)
        task.didFinish()
    }

    func webView(_ webView: WKWebView, stop task: WKURLSchemeTask) {
        lock.lock(); stopped.insert(ObjectIdentifier(task)); lock.unlock()
    }
}
