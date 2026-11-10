import MmuxClient
import SwiftUI

@main
struct MmuxSampleApp: App {
    @StateObject private var model = AppModel()
    @Environment(\.scenePhase) private var phase

    var body: some Scene {
        WindowGroup {
            NavigationView { HostsView().environmentObject(model) }
        }
        .onChange(of: phase) { p in
            // background: close sockets, hold dials; foreground: reconnect + resume panes from their seq
            for c in model.connections.values { p == .background ? c.suspend() : (p == .active ? c.resume() : ()) }
        }
    }
}

@MainActor
final class AppModel: ObservableObject {
    @Published var connections: [String: Connection] = [:]   // host name → live connection
    @Published var hosts: [Host] = []                         // persist these (UserDefaults/Keychain)
    @Published var status: [String: String] = [:]             // host name → last pairing error
    let identity: Identity
    private let monitor = NetworkMonitor()

    init() {
        let dir = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0].appendingPathComponent("mmux-id").path
        // Keychain instead of files: Identity.withKeyStore(store: KeychainStore(), deviceName:)
        identity = try! Identity.loadOrCreate(dir: dir, deviceName: UIDevice.current.name)
        monitor.onChange = { [weak self] in self?.connections.values.forEach { $0.networkChanged() } }
    }

    func pair(qr: String) async {
        do {
            let pairing = try Pairing.fromQr(payload: qr)
            for outcome in await MmuxClient.pair(pairing: pairing, identity: identity, label: nil, config: ConnectConfig(clientName: UIDevice.current.name)) {
                switch outcome {
                case let .paired(host, connection, _, _):
                    hosts.removeAll { $0.name == host.name }
                    hosts.append(host)
                    connections[host.name] = connection
                    status[host.name] = nil
                case let .failed(host, error):
                    status[host.name] = "\(error)"   // e.g. Unreachable: "…is Tailscale connected on this phone?"
                }
            }
        } catch {
            status["QR"] = "\(error)"
        }
    }

    func connection(for host: Host) async throws -> Connection {
        if let c = connections[host.name] { return c }
        let c = try await connect(host: host, identity: identity, config: ConnectConfig(clientName: UIDevice.current.name))
        connections[host.name] = c
        return c
    }
}
