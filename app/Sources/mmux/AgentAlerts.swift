// Agent notifications and the dock badge (harness/agents/CONTRACTS.md §7 rules 4–6): core decides
// (Effect::AgentAlert / Effect::DockBadge, suppression included), this only posts.
//   MMUX_ALERTS=log + MMUX_ALERT_LOG=<file>: one JSON line per alert appended to the file, nothing posted
//   (the VM has no notification permission; ui-test reads the file). --offscreen without it: no alerts.
// Permission is asked lazily on the first alert; a denial is remembered and later alerts drop silently.
import AppKit
import UserNotifications

final class AgentAlerts: NSObject, UNUserNotificationCenterDelegate {
    static let shared = AgentAlerts()

    /// Set by AppDelegate: `--offscreen` posts nothing (unless MMUX_ALERTS=log).
    var offscreen = false
    /// Notification clicked: the row key (`<host>/<pane>`). AppDelegate dispatches AgentAlertClicked + activates.
    var onClick: ((String) -> Void)?

    private let env = ProcessInfo.processInfo.environment
    private var logMode: Bool { env["MMUX_ALERTS"] == "log" }
    private var denied = false
    private var asking = false
    private var waiting: [UNNotificationRequest] = []

    /// UNUserNotificationCenter needs a bundle (scripts/build-app.sh); a bare `swift run` binary has none.
    private var canPost: Bool { !offscreen && !logMode && Bundle.main.bundleIdentifier != nil }

    /// Call once at launch (delegate must be set before clicks arrive, incl. the one that launched the app).
    func install() {
        guard canPost else { return }
        UNUserNotificationCenter.current().delegate = self
    }

    // MARK: alerts

    /// `json` = core's `Effect::AgentAlert` (`{id, key, pane, title, body, state, sound}`).
    static func post(_ json: String) { shared.post(json) }

    func post(_ json: String) {
        if env["MMUX_DEBUG_AGENTS"] != nil { fputs("mmux: agent alert \(json)\n", stderr) }
        if logMode { appendLog(json); return }
        guard canPost, !denied,
              let o = (try? JSONSerialization.jsonObject(with: Data(json.utf8))) as? [String: Any],
              let key = o["key"] as? String else { return }
        let c = UNMutableNotificationContent()
        c.title = o["title"] as? String ?? ""
        c.body = o["body"] as? String ?? ""
        c.threadIdentifier = key
        c.userInfo = ["key": key]
        if o["sound"] as? Bool == true { c.sound = .default }
        let id = (o["id"] as? NSNumber).map { "mmux.agent.\($0)" } ?? "mmux.agent.\(UUID().uuidString)"
        let req = UNNotificationRequest(identifier: id, content: c, trigger: nil)
        UNUserNotificationCenter.current().getNotificationSettings { s in
            DispatchQueue.main.async { self.deliver(req, s.authorizationStatus) }
        }
    }

    private func deliver(_ req: UNNotificationRequest, _ status: UNAuthorizationStatus) {
        switch status {
        case .denied: denied = true
        case .notDetermined:
            waiting.append(req)
            guard !asking else { return }
            asking = true
            // .badge: the Dock shows badgeLabel only for apps allowed to badge
            UNUserNotificationCenter.current().requestAuthorization(options: [.alert, .sound, .badge]) { ok, _ in
                DispatchQueue.main.async {
                    self.asking = false
                    let reqs = self.waiting
                    self.waiting = []
                    if ok { reqs.forEach { UNUserNotificationCenter.current().add($0) } } else { self.denied = true }
                }
            }
        default: UNUserNotificationCenter.current().add(req)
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
        if env["MMUX_DEBUG_AGENTS"] != nil { fputs("mmux: dock badge \(text ?? "-")\n", stderr) }
        guard !offscreen else { return }
        NSApp.dockTile.badgeLabel = (text?.isEmpty ?? true) ? nil : text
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
        DispatchQueue.main.async {
            if let key, r.actionIdentifier == UNNotificationDefaultActionIdentifier { self.onClick?(key) }
            done()
        }
    }
}
