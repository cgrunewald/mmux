// Agent notifications and the dock badge (harness/agents/CONTRACTS.md §7 rules 4–6): core decides
// (Effect::AgentAlert / Effect::DockBadge, suppression included), this only posts.
//   MMUX_ALERTS=log + MMUX_ALERT_LOG=<file>: one JSON line per alert appended to the file, nothing posted
//   (ui-test reads the file). --offscreen without it: no alerts.
// Permission: asked once at launch (a bundled, on-screen app only), so the first needs-you isn't spent on the
// prompt and the Dock badge shows from the start. The status is re-read before every alert and whenever mmux
// becomes active (turning notifications on in System Settings works without a restart). Every change is
// reported to core (Intent::NativeStatus → `ctl state` .native), and so is an alert macOS won't show
// (`alert_dropped`: core toasts once how to turn notifications on).
// macOS hides `badgeLabel` for an app that isn't allowed to notify, so while it isn't, the badge is drawn
// into the Dock tile instead (`[agents.alerts] dock_badge = "off"` turns both off).
import AppKit
import UserNotifications

final class AgentAlerts: NSObject, UNUserNotificationCenterDelegate {
    static let shared = AgentAlerts()

    /// Set by AppDelegate: `--offscreen` posts nothing (unless MMUX_ALERTS=log).
    var offscreen = false
    /// Notification clicked: the row key (`<host>/<pane>`). AppDelegate dispatches AgentAlertClicked + activates.
    var onClick: ((String) -> Void)?
    /// Intent JSON for core (`native_status`). Set by AppDelegate.
    var report: ((String) -> Void)?

    private let env = ProcessInfo.processInfo.environment
    private var logMode: Bool { env["MMUX_ALERTS"] == "log" }
    private var debug: Bool { env["MMUX_DEBUG_AGENTS"] != nil }
    /// Last authorization read from the system (nil: not read yet / can't post).
    private(set) var status: UNAuthorizationStatus?
    /// The system shows `badgeLabel` (authorized and "Badge application icon" on).
    private var badgeShown = false
    private var asking = false
    /// Alerts waiting for the answer to the permission prompt: the newest per row.
    private var waiting: [(key: String, req: UNNotificationRequest)] = []
    private var badge: String?
    /// Per-launch part of notification identifiers.
    static let launch = String(UInt64(Date().timeIntervalSince1970 * 1000), radix: 36)

    /// UNUserNotificationCenter needs a bundle (scripts/build-app.sh); a bare `swift run` binary has none.
    private var canPost: Bool { !offscreen && !logMode && Bundle.main.bundleIdentifier != nil }
    private var center: UNUserNotificationCenter { .current() }

    private func log(_ s: String) { fputs("mmux: notifications: \(s)\n", stderr) }

    /// Call once at launch (delegate must be set before clicks arrive, incl. the one that launched the app).
    func install() {
        guard canPost else { return }
        center.delegate = self
        refresh(ask: true)
        NotificationCenter.default.addObserver(forName: NSApplication.didBecomeActiveNotification, object: nil, queue: .main) {
            [weak self] _ in self?.refresh(ask: false)
        }
    }

    /// Re-read the settings (main thread), ask when not determined and `ask`, then `then(status)`.
    private func refresh(ask: Bool, then: ((UNAuthorizationStatus) -> Void)? = nil) {
        center.getNotificationSettings { s in
            DispatchQueue.main.async {
                self.apply(s)
                if ask, s.authorizationStatus == .notDetermined { self.request() }
                then?(s.authorizationStatus)
            }
        }
    }

    private func apply(_ s: UNNotificationSettings) {
        let shown = s.badgeSetting == .enabled && allowed(s.authorizationStatus)
        guard status != s.authorizationStatus || badgeShown != shown else { return }
        log("status \(Self.name(s.authorizationStatus)) badge=\(s.badgeSetting.rawValue) alert=\(s.alertSetting.rawValue)")
        status = s.authorizationStatus
        badgeShown = shown
        applyBadge()
    }

    private func allowed(_ st: UNAuthorizationStatus) -> Bool {
        st == .authorized || st == .provisional || st.rawValue == 4 /* .ephemeral (iOS only) */
    }

    private func request() {
        guard !asking else { return }
        asking = true
        log("asking for permission")
        // .badge: the Dock shows badgeLabel only for apps allowed to badge
        center.requestAuthorization(options: [.alert, .sound, .badge]) { ok, err in
            self.log("requestAuthorization ok=\(ok) error=\(err.map { "\($0)" } ?? "nil")")
            DispatchQueue.main.async {
                self.asking = false
                self.refresh(ask: false) { st in
                    let reqs = self.waiting
                    self.waiting = []
                    if self.allowed(st) { reqs.forEach { self.center.add($0.req) } }
                    else if !reqs.isEmpty {
                        self.log("alert not shown (notifications are off): \(reqs.count) waited on the prompt")
                        self.sendStatus(dropped: true)
                    }
                }
            }
        }
    }

    static func name(_ s: UNAuthorizationStatus?) -> String {
        switch s {
        case .none: return "off"
        case .notDetermined?: return "not-determined"
        case .denied?: return "denied"
        case .authorized?: return "authorized"
        case .provisional?: return "provisional"
        default: return "authorized"
        }
    }

    private func sendStatus(dropped: Bool = false) {
        var o: [String: Any] = ["intent": "native_status", "notifications": Self.name(status), "alert_dropped": dropped,
                                "dock_badge_drawn": drawn]
        if let b = NSApp.dockTile.badgeLabel ?? (drawn ? badge : nil) { o["dock_badge"] = b }
        guard let d = try? JSONSerialization.data(withJSONObject: o), let j = String(data: d, encoding: .utf8) else { return }
        report?(j)
    }

    // MARK: alerts

    /// `json` = core's `Effect::AgentAlert` (`{id, key, pane, title, body, state, sound}`).
    static func post(_ json: String) { shared.post(json) }

    func post(_ json: String) {
        if debug { fputs("mmux: agent alert \(json)\n", stderr) }
        if logMode { appendLog(json); return }
        guard canPost,
              let o = (try? JSONSerialization.jsonObject(with: Data(json.utf8))) as? [String: Any],
              let key = o["key"] as? String else { return }
        let c = UNMutableNotificationContent()
        c.title = o["title"] as? String ?? ""
        c.body = o["body"] as? String ?? ""
        c.threadIdentifier = key
        c.userInfo = ["key": key]
        if o["sound"] as? Bool == true { c.sound = .default }
        // unique across launches: core's ids restart at 1, and a request with a delivered one's identifier
        // replaces it silently (no banner, no sound): every alert after a restart was lost that way
        let id = "mmux.agent.\(Self.launch).\((o["id"] as? NSNumber)?.stringValue ?? UUID().uuidString)"
        let req = UNNotificationRequest(identifier: id, content: c, trigger: nil)
        // status read fresh: notifications turned on (or off) in System Settings count right away
        refresh(ask: true) { st in
            switch st {
            case .notDetermined:
                self.waiting.removeAll { $0.key == key }
                self.waiting.append((key, req))
            case .denied:
                self.log("alert not shown (notifications are off): \(c.title)")
                self.sendStatus(dropped: true)
            default:
                self.center.add(req) { err in if let err { self.log("add failed: \(err)") } }
            }
        }
    }

    private func appendLog(_ json: String) {
        guard let path = env["MMUX_ALERT_LOG"], !path.isEmpty else {
            fputs("mmux: agent alert (MMUX_ALERT_LOG unset) \(json)\n", stderr)
            return
        }
        let line = Data((json.replacingOccurrences(of: "\n", with: " ") + "\n").utf8)
        if let h = FileHandle(forWritingAtPath: path) {
            h.seekToEndOfFile()
            h.write(line)
            try? h.close()
        } else {
            FileManager.default.createFile(atPath: path, contents: line)
        }
    }

    // MARK: dock badge

    /// Set (non-nil) or clear (nil / empty) the dock badge.
    static func dockBadge(_ text: String?) { shared.dockBadge(text) }

    func dockBadge(_ text: String?) {
        if debug { fputs("mmux: dock badge \(text ?? "-")\n", stderr) }
        guard !offscreen else { return }
        badge = (text?.isEmpty ?? true) ? nil : text
        applyBadge()
    }

    /// The badge is drawn into the tile (macOS isn't showing `badgeLabel`: notifications not allowed).
    private var drawn: Bool { badge != nil && canPost && status != nil && !badgeShown }

    private func applyBadge() {
        let tile = NSApp.dockTile
        tile.badgeLabel = badge
        if drawn, let b = badge {
            let v = (tile.contentView as? BadgedIconView) ?? BadgedIconView(frame: CGRect(origin: .zero, size: tile.size))
            v.text = b
            tile.contentView = v
        } else {
            tile.contentView = nil
        }
        tile.display()
        if canPost { sendStatus() }
    }

    // MARK: UNUserNotificationCenterDelegate

    /// Core already suppressed alerts for the focused pane, so show the rest even while mmux is frontmost.
    func userNotificationCenter(_ center: UNUserNotificationCenter, willPresent n: UNNotification,
                                withCompletionHandler done: @escaping (UNNotificationPresentationOptions) -> Void) {
        done([.banner, .list, .sound])
    }

    func userNotificationCenter(_ center: UNUserNotificationCenter, didReceive r: UNNotificationResponse,
                                withCompletionHandler done: @escaping () -> Void) {
        let key = r.notification.request.content.userInfo["key"] as? String
        if debug { log("clicked \(key ?? "-") action=\(r.actionIdentifier)") }
        DispatchQueue.main.async {
            if let key, r.actionIdentifier == UNNotificationDefaultActionIdentifier { self.onClick?(key) }
            done()
        }
    }
}

/// The app icon with a red count badge, like the Dock's own (used while macOS hides `badgeLabel`).
final class BadgedIconView: NSView {
    var text = "" { didSet { needsDisplay = true } }

    override func draw(_ dirty: NSRect) {
        NSApp.applicationIconImage?.draw(in: bounds)
        let f = NSFont.systemFont(ofSize: bounds.height * 0.2, weight: .medium)
        let a: [NSAttributedString.Key: Any] = [.font: f, .foregroundColor: NSColor.white]
        let s = text as NSString
        let ts = s.size(withAttributes: a)
        let h = bounds.height * 0.3
        let w = max(h, ts.width + h * 0.6)
        let r = CGRect(x: bounds.maxX - w - bounds.width * 0.02, y: bounds.maxY - h - bounds.height * 0.02, width: w, height: h)
        NSColor.systemRed.setFill()
        NSBezierPath(roundedRect: r, xRadius: h / 2, yRadius: h / 2).fill()
        s.draw(at: CGPoint(x: r.midX - ts.width / 2, y: r.midY - ts.height / 2), withAttributes: a)
    }
}
