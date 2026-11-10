// Runs with `swift test` on macOS and `xcodebuild test` on the iOS Simulator (scripts/build-mobile.sh --verify / --sim).
// The live tests need a daemon: the script starts `mmux daemon serve --quic`, authorizes an identity and passes
// MMUX_TEST_HOST (+ MMUX_TEST_CERT_B64 / MMUX_TEST_KEY_B64), and MMUX_TEST_PAIRING (a fresh QR) when the
// daemon issues pairing tokens; without them those tests are skipped.
import Foundation
import XCTest
@testable import MmuxClient

/// The Keychain seam: an app-provided `KeyStore` (here: blobs from the environment, read-only).
final class EnvKeyStore: KeyStore, @unchecked Sendable {
    let stored: StoredIdentity?
    init(cert: Data?, key: Data?) {
        if let cert, let key { stored = StoredIdentity(certDer: cert, keyPkcs8: key) } else { stored = nil }
    }
    func load() throws -> StoredIdentity? { stored }
    func save(identity: StoredIdentity) throws {
        throw MmuxError.Identity(message: "read-only test store")
    }
}

struct Timeout: Error {}

/// Run `body` with a deadline. UniFFI futures ignore Swift cancellation, so on
/// timeout the body is abandoned (not awaited): the test fails instead of hanging.
func within(_ seconds: Double, _ body: @escaping @Sendable () async throws -> Void) async throws {
    let gate = Gate()
    try await withCheckedThrowingContinuation { (k: CheckedContinuation<Void, Error>) in
        Task.detached {
            do { try await body(); gate.once { k.resume() } } catch { gate.once { k.resume(throwing: error) } }
        }
        Task.detached {
            try? await Task.sleep(nanoseconds: UInt64(seconds * 1_000_000_000))
            gate.once { k.resume(throwing: Timeout()) }
        }
    }
}

final class Gate: @unchecked Sendable {
    private let lock = NSLock()
    private var done = false
    func once(_ f: () -> Void) {
        lock.lock()
        defer { lock.unlock() }
        if !done { done = true; f() }
    }
}

/// Feed events into a byte log (stand-in for a Ghostty surface) until `needle` shows up.
func waitFor(_ pane: PaneStream, _ needle: String, log: inout Data) async throws -> [String] {
    var kinds: [String] = []
    while let ev = await pane.nextEvent() {
        switch ev {
        case let .snapshot(bytes, _, cols, rows):
            kinds.append("snapshot \(cols)x\(rows)")
            log = bytes
        case let .data(bytes, _):
            log.append(bytes)
            kinds.append("data")
        default:
            kinds.append("\(ev)")
        }
        if ProcessInfo.processInfo.environment["MMUX_TEST_TRACE"] != nil, kinds.last != "data" { print("ev \(kinds.last ?? "")") }
        if String(decoding: log, as: UTF8.self).contains(needle) { return kinds.filter { $0 != "data" } }
    }
    XCTFail("stream ended before \(needle): \(kinds) screen: \(String(decoding: log, as: UTF8.self).suffix(400))")
    return kinds
}

final class MmuxClientTests: XCTestCase {
    func testPairingParsing() throws {
        XCTAssertThrowsError(try Pairing.fromQr(payload: "not a pairing"))
        XCTAssertThrowsError(try Pairing.fromQr(payload: #"{"v":2,"hosts":[]}"#)) { err in
            guard case MmuxError.Pairing(let m) = err else { return XCTFail("\(err)") }
            XCTAssertTrue(m.contains("update the app"), m)
        }
        let fp = "sha256:" + String(repeating: "ab", count: 32)
        let token = String(repeating: "A", count: 43)
        let json = #"{"v":1,"label":"iPhone","hosts":[{"name":"atlas","addr":["atlas.tail1.ts.net:7787"],"fp":["\#(fp)"],"token":"\#(token)","exp":1800000000000}]}"#
        let p = try Pairing.fromQr(payload: json)
        XCTAssertEqual(p.label(), "iPhone")
        XCTAssertEqual(p.hosts().map(\.host.name), ["atlas"])
        XCTAssertEqual(p.hosts().first?.host.fingerprints, [fp])
        XCTAssertEqual(p.expiresMs(), 1_800_000_000_000)
        XCTAssertFalse(libraryVersion().isEmpty)
    }

    func testIdentityFileStore() throws {
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent("mmux-id-\(UUID().uuidString)").path
        defer { try? FileManager.default.removeItem(atPath: dir) }
        let a = try Identity.loadOrCreate(dir: dir, deviceName: "Test Phone")
        XCTAssertTrue(a.fingerprint().hasPrefix("sha256:"))
        XCTAssertEqual(try Identity.loadOrCreate(dir: dir, deviceName: "other").fingerprint(), a.fingerprint())
    }

    func liveIdentity() throws -> (Identity, [String: String]) {
        let env = ProcessInfo.processInfo.environment
        guard let cert = env["MMUX_TEST_CERT_B64"].flatMap({ Data(base64Encoded: $0) }),
              let key = env["MMUX_TEST_KEY_B64"].flatMap({ Data(base64Encoded: $0) })
        else { throw XCTSkip("no live daemon (run scripts/build-mobile.sh --verify)") }
        return (try Identity.withKeyStore(store: EnvKeyStore(cert: cert, key: key), deviceName: "swift-test"), env)
    }

    /// Scan and done: `mmux pair --qr` token, claim, then use the connection.
    func testLivePairFromQr() async throws {
        guard let qr = ProcessInfo.processInfo.environment["MMUX_TEST_PAIRING"], !qr.isEmpty else {
            throw XCTSkip("daemon issues no pairing tokens yet")
        }
        let pairing = try Pairing.fromQr(payload: qr)
        let dir = FileManager.default.temporaryDirectory.appendingPathComponent("mmux-pair-\(UUID().uuidString)").path
        defer { try? FileManager.default.removeItem(atPath: dir) }
        let fresh = try Identity.loadOrCreate(dir: dir, deviceName: "swift-claim")
        try await within(60) {
            let outcomes = await pair(pairing: pairing, identity: fresh, label: nil, config: ConnectConfig(clientName: "swift-claim"))
            XCTAssertEqual(outcomes.count, 1)
            guard case let .paired(host, conn, fingerprint, _) = outcomes[0] else { return XCTFail("\(outcomes[0])") }
            XCTAssertEqual(fingerprint, fresh.fingerprint())
            XCTAssertFalse(host.addrs.isEmpty)
            _ = try await conn.sessions()
            conn.close()
            // single use
            let again = await pair(pairing: pairing, identity: fresh, label: nil, config: ConnectConfig(clientName: "swift-claim"))
            guard case let .failed(_, error) = again[0], case MmuxError.Claim = error else { return XCTFail("\(again[0])") }
        }
    }

    func testLiveConnectAttachInputResizeSuspend() async throws {
        let (identity, env) = try liveIdentity()
        guard let hostJson = env["MMUX_TEST_HOST"]?.data(using: .utf8),
              let h = try JSONSerialization.jsonObject(with: hostJson) as? [String: Any],
              let name = h["name"] as? String, let addrs = h["addrs"] as? [String], let fps = h["fingerprints"] as? [String]
        else { throw XCTSkip("no MMUX_TEST_HOST") }
        let host = Host(name: name, addrs: addrs, fingerprints: fps)
        print("phone \(identity.fingerprint())")
        try await within(60) {
            print("live: connecting \(host)")
            let conn = try await connect(host: host, identity: identity, config: ConnectConfig(clientName: "swift-test"))
            print("live: connected")
            guard case .connected = conn.state() else { return XCTFail("\(conn.state())") }
            let pane = try await conn.createSession(name: "swift", cols: 80, rows: 24, cwd: nil)
            var log = Data()
            try await pane.send("echo swift-$((40+2))\r")
            print("live: session created")
            let kinds = try await waitFor(pane, "swift-42", log: &log)
            print("live: echo ok")
            XCTAssertEqual(kinds.first, "snapshot 80x24", "every stream starts with a Snapshot")

            let panes = try await conn.panes()
            XCTAssertTrue(panes.contains { $0.id == pane.paneId() && !$0.exited }, "\(panes)")
            let sessions = try await conn.sessions()
            XCTAssertTrue(sessions.contains { $0.name == "swift" && $0.paneIds.contains(pane.paneId()) })

            try await pane.resize(cols: 100, rows: 30)
            try await pane.send("stty size\r")
            _ = try await waitFor(pane, "30 100", log: &log)
            print("live: resize ok")

            // roaming + background/foreground
            conn.networkChanged()
            conn.suspend()
            XCTAssertEqual(conn.state(), .suspended)
            conn.resume()
            try await pane.send("echo back-$((1+1))\r")
            print("live: resumed")
            let after = try await waitFor(pane, "back-2", log: &log)
            print("live: after resume ok")
            XCTAssertTrue(after.contains { $0.hasPrefix("reconnected") }, "\(after)")

            // a second attach of the same pane starts from a Snapshot that already shows the screen
            try await pane.detach()
            let again = try await conn.attach(paneId: pane.paneId(), cols: 100, rows: 30)
            var log2 = Data()
            let k2 = try await waitFor(again, "back-2", log: &log2)
            XCTAssertTrue(k2.first?.hasPrefix("snapshot") ?? false, "\(k2)")
            try await again.detach()
            conn.close()
        }
    }
}
