import Network

/// Wi-Fi ↔ cellular: tell every connection (QUIC migration or an immediate redial).
final class NetworkMonitor {
    var onChange: (() -> Void)?
    private let monitor = NWPathMonitor()

    init() {
        monitor.pathUpdateHandler = { [weak self] _ in DispatchQueue.main.async { self?.onChange?() } }
        monitor.start(queue: DispatchQueue(label: "mmux.path"))
    }
}
