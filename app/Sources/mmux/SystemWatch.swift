// R-AUTOCONNECT: tell the core when the Mac wakes or the network path changes, so offline
// hosts retry right away. View-only: it posts `system wake|network`; the retry policy
// (eligibility, rate limit, cadence) lives in Rust (mmux-ffi autoconnect.rs).
import AppKit
import Network

final class SystemWatch {
    private let post: (String) -> Void
    private let monitor = NWPathMonitor()
    private var lastPath: String?
    private var wakeObs: NSObjectProtocol?

    init(post: @escaping (String) -> Void) {
        self.post = post
        wakeObs = NSWorkspace.shared.notificationCenter.addObserver(
            forName: NSWorkspace.didWakeNotification, object: nil, queue: .main
        ) { [weak self] _ in self?.post("wake") }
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

    deinit {
        monitor.cancel()
        if let wakeObs { NSWorkspace.shared.notificationCenter.removeObserver(wakeObs) }
    }
}
