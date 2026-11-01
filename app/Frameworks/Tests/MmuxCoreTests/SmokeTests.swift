import XCTest
@testable import MmuxCore

final class Obs: CoreObserver {
    var diffs: [StateDiff] = []
    let store = ViewModelStore()
    func onState(_ d: StateDiff) { diffs.append(d); _ = try? store.apply(d) }
    func onPaneFrame(_ f: PaneFrame) {}
    func onCtlRequest(id: UInt64, _ r: CtlUiRequest) {}
    func onToast(_ t: ToastView) {}
    func onOpenURL(_ u: URL) {}
}

final class SmokeTests: XCTestCase {
    func testCreateDispatchAndDecodeViewModel() throws {
        let tmp = FileManager.default.temporaryDirectory.appendingPathComponent("mmux-swift-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: tmp, withIntermediateDirectories: true)
        let o = Obs()
        let core = try MmuxCore(configDir: tmp.path, dataDir: tmp.path, mode: .offline, observer: o, ctl: false, callbackQueue: .main)
        XCTAssertFalse(MmuxCore.version.isEmpty)
        core.viewport(window: 1, w: 1200, h: 800, cellW: 8, cellH: 17, scale: 2)
        try core.dispatch(.command("sidebar toggle"))
        RunLoop.main.run(until: Date().addingTimeInterval(0.3))
        XCTAssertTrue(o.diffs.first?.full ?? false)
        XCTAssertNotNil(o.store.model, "ViewModel decodes from merged StateDiffs")
        XCTAssertNotNil(core.viewModel())
        XCTAssertEqual(core.keyEvent(KeyEvent(keycode: 0, chars: "a")).rawValue >= 0, true)
        let r = core.schemeFetch("mmux://atlas/nope.html")
        XCTAssertEqual(r.status, 502, "unknown / unconnected host")
        core.shutdown()
    }
}

final class FixtureObs: CoreObserver {
    var frames: [PaneFrame] = []
    var requests: [CtlUiRequest] = []
    let store = ViewModelStore()
    var decodeErrors: [String] = []
    weak var core: MmuxCore?
    func onState(_ d: StateDiff) { do { try store.apply(d) } catch { decodeErrors.append("\(error)") } }
    func onPaneFrame(_ f: PaneFrame) { frames.append(f) }
    func onCtlRequest(id: UInt64, _ r: CtlUiRequest) { requests.append(r); core?.ctlReply(id, .success) }
    func onToast(_ t: ToastView) {}
    func onOpenURL(_ u: URL) {}
}

final class FixtureTests: XCTestCase {
    /// Rust JSON ⇄ Swift Codable agree on the real fixture (view model, frames, ctl requests).
    func testFixtureDecodesEverything() throws {
        let root = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent()
            .deletingLastPathComponent().deletingLastPathComponent().deletingLastPathComponent()
        let fx = root.appendingPathComponent("crates/mmux-ffi/fixtures/three-hosts.json").path
        try XCTSkipUnless(FileManager.default.fileExists(atPath: fx), "fixture not found at \(fx)")
        let tmp = FileManager.default.temporaryDirectory.appendingPathComponent("mmux-fx-\(UUID().uuidString)")
        try FileManager.default.createDirectory(at: tmp, withIntermediateDirectories: true)
        let o = FixtureObs()
        let sock = "/tmp/mmux-swift-\(getpid()).sock"
        let core = try MmuxCore(configDir: tmp.path, dataDir: tmp.path, mode: .fixture(path: fx), observer: o, ctlSocket: sock)
        o.core = core
        RunLoop.main.run(until: Date().addingTimeInterval(0.5))
        XCTAssertEqual(o.decodeErrors, [])
        let vm = try XCTUnwrap(o.store.model)
        XCTAssertEqual(vm.windows.first?.panes.count, 3)
        XCTAssertEqual(vm.connect?.host, "prod-box")
        XCTAssertEqual(vm.inspector.tabs.map(\.title), ["Changes", "design.html", "PR #14", "log"])
        XCTAssertFalse(o.frames.isEmpty, "PaneFrames decode")
        XCTAssertTrue(o.frames.contains { $0.lines.contains { $0.runs.contains { $0.t.contains("FAILED") } } })
        // a ctl click goes Rust → Swift → ctlReply
        core.frames(window: 1, [ElementFrame(id: "insp.tab:doc", rect: RectF(x: 1100, y: 0, w: 80, h: 40))])
        XCTAssertEqual(core.ctlSocketPath, sock)
        let done = expectation(description: "ctl click")
        DispatchQueue.global().async {
            let fd = socket(AF_UNIX, SOCK_STREAM, 0)
            var addr = sockaddr_un(); addr.sun_family = sa_family_t(AF_UNIX)
            _ = withUnsafeMutablePointer(to: &addr.sun_path) { p in sock.withCString { strcpy(UnsafeMutableRawPointer(p).assumingMemoryBound(to: CChar.self), $0) } }
            _ = withUnsafePointer(to: &addr) { $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { connect(fd, $0, socklen_t(MemoryLayout<sockaddr_un>.size)) } }
            let req = "{\"id\":1,\"cmd\":\"click\",\"args\":{\"el\":\"insp.tab:doc\"}}\n"
            _ = req.withCString { write(fd, $0, strlen($0)) }
            var buf = [UInt8](repeating: 0, count: 65536)
            let n = read(fd, &buf, buf.count)
            close(fd)
            let reply = String(decoding: buf[0..<max(n, 0)], as: UTF8.self)
            XCTAssertTrue(reply.contains("\"ok\":true"), reply)
            XCTAssertTrue(reply.contains("insp.tab:doc"), reply)
            done.fulfill()
        }
        wait(for: [done], timeout: 10)
        XCTAssertTrue(o.requests.contains { if case .click = $0 { return true } else { return false } })
        core.shutdown()
    }
}
