// R-AUTOCONNECT + lifecycle hooks: tell the core when the Mac sleeps / wakes, the screen locks /
// unlocks, the user comes back from idle, or the network path changes. View-only: it posts
// `system wake <s>|lock|unlock <s>|active <s>|network`; retry policy (autoconnect.rs) and hook
// events (`resume` threshold + debounce, mmux-model hooks.rs) live in Rust.
import AppKit
import CoreGraphics
import MmuxUI
import Network

final class SystemWatch {
    private let post: (String) -> Void
    private let monitor = NWPathMonitor()
    private var lastPath: String?
    private var obs: [(NotificationCenter, NSObjectProtocol)] = []
    private var reports = PresenceReports()
    private var idleTimer: Timer?

    init(post: @escaping (String) -> Void) {
        self.post = post
        let ws = NSWorkspace.shared.notificationCenter
        on(ws, NSWorkspace.willSleepNotification) { $0.reports.willSleep(at: Date()) }
        on(ws, NSWorkspace.didWakeNotification) { $0.post($0.reports.didWake(at: Date())) }
        let dist = DistributedNotificationCenter.default()
        on(dist, Notification.Name("com.apple.screenIsLocked")) { $0.post($0.reports.locked(at: Date())) }
        on(dist, Notification.Name("com.apple.screenIsUnlocked")) { $0.post($0.reports.unlocked(at: Date())) }
        // HID idle (any key / mouse / trackpad), every 2 s: cheap, no permissions needed
        idleTimer = Timer.scheduledTimer(withTimeInterval: 2, repeats: true) { [weak self] _ in
            guard let self else { return }
            let any = CGEventType(rawValue: ~0)!
            let s = CGEventSource.secondsSinceLastEventType(.combinedSessionState, eventType: any)
            if let r = self.reports.idle(s) { self.post(r) }
        }
        idleTimer?.tolerance = 1
        monitor.pathUpdateHandler = { [weak self] path in
            // interfaces + status: a VPN coming up or Wi-Fi switching changes it
            let key = "\(path.status) " + path.availableInterfaces.map { $0.name }.joined(separator: ",")
            DispatchQueue.main.async {
                guard let self else { return }
                defer { self.lastPath = key }
                // the first report is the current state, not a change
                if let last = self.lastPath, last != key, path.status == .satisfied { self.post("network") }
            }
        }
        monitor.start(queue: DispatchQueue(label: "mmux.netpath"))
    }

    private func on(_ c: NotificationCenter, _ name: Notification.Name, _ f: @escaping (SystemWatch) -> Void) {
        let o = c.addObserver(forName: name, object: nil, queue: .main) { [weak self] _ in
            if let self { f(self) }
        }
        obs.append((c, o))
    }

    deinit {
        monitor.cancel()
        idleTimer?.invalidate()
        for (c, o) in obs { c.removeObserver(o) }
    }
}
