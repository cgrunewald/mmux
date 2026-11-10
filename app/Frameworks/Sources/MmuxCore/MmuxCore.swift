// Typed Swift wrapper over the C ABI in MmuxCoreFFI (include/mmux_core.h). docs/ffi-api.md.
import Foundation
import MmuxCoreFFI

/// Callbacks from the core. Called on a Rust thread; `MmuxCore` re-dispatches them to
/// `callbackQueue` (main by default) before calling these.
public protocol CoreObserver: AnyObject {
    func onState(_ diff: StateDiff)
    func onPaneFrame(_ frame: PaneFrame)
    /// Perform the request, then call `core.ctlReply(id, result)` (any thread).
    func onCtlRequest(id: UInt64, _ request: CtlUiRequest)
    func onToast(_ toast: ToastView)
    func onOpenURL(_ url: URL)
}

public struct MmuxError: Error, CustomStringConvertible {
    public let code: Int32
    public let message: String
    public var description: String { "mmux error \(code): \(message)" }
}

private final class ObserverBox {
    weak var observer: CoreObserver?
    let queue: DispatchQueue
    let decoder = JSONDecoder()
    init(_ o: CoreObserver, _ q: DispatchQueue) { observer = o; queue = q }
}

private func box(_ ctx: UnsafeMutableRawPointer?) -> ObserverBox {
    Unmanaged<ObserverBox>.fromOpaque(ctx!).takeUnretainedValue()
}

private func str(_ p: UnsafePointer<CChar>?) -> String { p.map { String(cString: $0) } ?? "" }

private let cOnState: @convention(c) (UnsafeMutableRawPointer?, UnsafePointer<CChar>?) -> Void = { ctx, j in
    let b = box(ctx); let data = Data(str(j).utf8)
    guard let d = try? b.decoder.decode(StateDiff.self, from: data) else { return }
    b.queue.async { b.observer?.onState(d) }
}
private let cOnPaneFrame: @convention(c) (UnsafeMutableRawPointer?, UnsafePointer<CChar>?, UnsafePointer<CChar>?) -> Void = { ctx, _, j in
    let b = box(ctx); let data = Data(str(j).utf8)
    guard let f = try? b.decoder.decode(PaneFrame.self, from: data) else { return }
    b.queue.async { b.observer?.onPaneFrame(f) }
}
private let cOnCtl: @convention(c) (UnsafeMutableRawPointer?, UInt64, UnsafePointer<CChar>?) -> Void = { ctx, id, j in
    let b = box(ctx); let data = Data(str(j).utf8)
    guard let r = try? b.decoder.decode(CtlUiRequest.self, from: data) else { return }
    b.queue.async { b.observer?.onCtlRequest(id: id, r) }
}
private let cOnToast: @convention(c) (UnsafeMutableRawPointer?, UnsafePointer<CChar>?) -> Void = { ctx, j in
    let b = box(ctx); let data = Data(str(j).utf8)
    guard let t = try? b.decoder.decode(ToastView.self, from: data) else { return }
    b.queue.async { b.observer?.onToast(t) }
}
private let cOnURL: @convention(c) (UnsafeMutableRawPointer?, UnsafePointer<CChar>?) -> Void = { ctx, u in
    let b = box(ctx)
    guard let url = URL(string: str(u)) else { return }
    b.queue.async { b.observer?.onOpenURL(url) }
}
private let cRelease: @convention(c) (UnsafeMutableRawPointer?) -> Void = { ctx in
    Unmanaged<ObserverBox>.fromOpaque(ctx!).release()
}

private func takeString(_ p: UnsafeMutablePointer<CChar>?) -> String? {
    guard let p else { return nil }
    defer { mmux_string_free(p) }
    return String(cString: p)
}

/// The core's logger (docs/logging.md): Swift records land in `app.jsonl` beside the Rust core's.
public enum CoreLog {
    /// Install the logger once, before `MmuxCore.init` (`dir` nil = ~/.local/state/mmux/logs).
    /// `false` = already installed.
    @discardableResult
    public static func bootstrap(dir: String? = nil) -> Bool { mmux_log_init(dir) == MMUX_OK }

    /// One record. `level`: 0 trace, 1 debug, 2 info, 3 warn, 4 error.
    public static func log(_ level: Int32, _ category: String, _ message: String) { mmux_log(level, category, message) }

    /// Change the log filter (`debug`, `info,mmux_ffi=trace`); returns the previous one.
    /// An empty filter returns the current one unchanged.
    public static func setFilter(_ filter: String) throws -> String {
        var err: UnsafeMutablePointer<CChar>?
        guard let p = mmux_log_set_filter(filter, &err) else {
            throw MmuxError(code: MMUX_ERR_INVALID_ARG, message: takeString(err) ?? "bad filter")
        }
        return takeString(p) ?? ""
    }
}

/// The one core object (§11 FFI surface).
public final class MmuxCore {
    var raw: OpaquePointer?   // internal: Herdr.swift (same module)

    /// - Parameters:
    ///   - configDir: dir holding config.toml (MMUX_CONFIG overrides).
    ///   - dataDir: ~/Library/Application Support/mmux
    ///   - mode: `.live` or `.fixture(path:)` (offscreen tests, screenshots).
    ///   - ctlSocket: override the ctl socket path; `ctl: false` disables the socket.
    ///   - callbackQueue: where observer methods run (default main).
    public init(configDir: String, dataDir: String, mode: CoreMode = .live, observer: CoreObserver,
                ctlSocket: String? = nil, ctl: Bool = true, callbackQueue: DispatchQueue = .main) throws {
        let b = ObserverBox(observer, callbackQueue)
        let ctx = Unmanaged.passRetained(b).toOpaque()
        let obs = MmuxObserver(ctx: ctx, on_state: cOnState, on_pane_frame: cOnPaneFrame, on_ctl_request: cOnCtl,
                               on_toast: cOnToast, on_open_url: cOnURL, release: cRelease)
        var err: UnsafeMutablePointer<CChar>?
        let p = mmux_core_new(configDir, dataDir, mode.json(ctlSocket: ctlSocket, ctl: ctl), obs, &err)
        guard let p else {
            // release() is called by the core even on failure (the observer was moved in).
            throw MmuxError(code: MMUX_ERR_INVALID_ARG, message: takeString(err) ?? "mmux_core_new failed")
        }
        raw = p
    }

    deinit { if let raw { mmux_core_free(raw) } }

    public static var version: String { String(cString: mmux_core_version()) }

    /// Stop the runtime, flush the journal, close the ctl socket. No callbacks after this.
    public func shutdown() { if let raw { mmux_core_shutdown(raw) } }

    // MARK: intents

    public func dispatch(_ intent: Intent) throws {
        var err: UnsafeMutablePointer<CChar>?
        let rc = mmux_core_dispatch(raw, intent.json, &err)
        if rc != MMUX_OK { throw MmuxError(code: rc, message: takeString(err) ?? "") }
    }

    /// Run a command-language string (`split right --host forge; workspace 2`).
    public func command(_ text: String) { _ = mmux_core_command(raw, text) }

    // MARK: input

    @discardableResult
    public func keyEvent(_ ev: KeyEvent) -> KeyResult {
        let rc: Int32 = ev.chars.withCString { c in
            (ev.text ?? "").withCString { t in
                var e = MmuxKeyEvent(keycode: ev.keycode, chars: c, text: ev.text == nil ? nil : t, mods: ev.mods.rawValue,
                                     is_repeat: ev.isRepeat, is_release: ev.isRelease, synthetic: ev.synthetic)
                return mmux_core_key_event(raw, &e)
            }
        }
        return KeyResult(rawValue: rc) ?? .ignored
    }

    public func mouseEvent(_ ev: MouseEvent) {
        func call(_ el: UnsafePointer<CChar>?) {
            var e = MmuxMouseEvent(window: ev.window, x: ev.x, y: ev.y, kind: ev.kind.rawValue, button: ev.button.rawValue,
                                   mods: ev.mods.rawValue, click_count: ev.clickCount, dx: ev.dx, dy: ev.dy,
                                   precise: ev.precise, synthetic: ev.synthetic, element: el)
            _ = mmux_core_mouse_event(raw, &e)
        }
        if let el = ev.element { el.withCString { call($0) } } else { call(nil) }
    }

    /// Paste into a pane (nil = focused). Bracketed when the pane asked for it.
    public func paste(_ text: String, pane: PaneRef? = nil) {
        if let pane { _ = mmux_core_paste(raw, pane.string, text) } else { _ = mmux_core_paste(raw, nil, text) }
    }

    // MARK: geometry

    public func viewport(window: UInt64, w: Double, h: Double, cellW: Double, cellH: Double, scale: Double) {
        mmux_core_viewport(raw, window, w, h, cellW, cellH, scale)
    }

    /// Report element frames after a layout pass (hit-testing, find, marks, click --el are done in Rust).
    public func frames(window: UInt64, _ frames: [ElementFrame]) {
        let j = String(decoding: (try? JSONEncoder().encode(frames)) ?? Data("[]".utf8), as: UTF8.self)
        _ = mmux_core_frames(raw, window, j)
    }

    public func requestFullFrame(pane: PaneRef? = nil) {
        if let pane { mmux_core_request_full_frame(raw, pane.string) } else { mmux_core_request_full_frame(raw, nil) }
    }

    // MARK: reads

    public func viewModel() -> ViewModel? {
        takeString(mmux_core_view_json(raw)).flatMap { try? JSONDecoder().decode(ViewModel.self, from: Data($0.utf8)) }
    }
    public func stateJSON(path: String? = nil) -> String {
        (path.map { takeString(mmux_core_state_json(raw, $0)) } ?? takeString(mmux_core_state_json(raw, nil))) ?? "{}"
    }
    public func treeJSON(window: UInt64) -> String { takeString(mmux_core_tree_json(raw, window)) ?? "{}" }
    public var ctlSocketPath: String { takeString(mmux_core_ctl_socket_path(raw)) ?? "" }

    // MARK: mmux:// scheme

    /// Blocking; call from the WKURLSchemeHandler task thread, never main.
    public func schemeFetch(_ url: String) -> SchemeResponse {
        var body = MmuxBytes(ptr: nil, len: 0, cap: 0)
        var mime: UnsafeMutablePointer<CChar>?
        let status = mmux_core_scheme_fetch(raw, url, &body, &mime)
        let data = body.ptr.map { Data(bytes: $0, count: body.len) } ?? Data()
        mmux_bytes_free(body)
        return SchemeResponse(status: status, mime: takeString(mime) ?? "application/octet-stream", body: data)
    }

    // MARK: ctl

    public func ctlReply(_ id: UInt64, _ result: CtlUiResult) {
        let j = String(decoding: (try? JSONEncoder().encode(result)) ?? Data("{\"ok\":false}".utf8), as: UTF8.self)
        _ = mmux_core_ctl_reply(raw, id, j)
    }
}
