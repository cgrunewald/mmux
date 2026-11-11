// The thin adapter between MmuxCore (FFI wrapper) and MmuxUI (pure views).
// Maps FFI records → view structs (by JSON, so fields core adds later flow through) and view
// events → FFI calls. No decisions here.
import AppKit
import MmuxCore
import MmuxUI

// Paste (harness/agents/CONTRACTS.md §11, §12): C ABI not in the MmuxCore wrapper yet, so bound
// directly (capi.rs `mmux_paste`, `mmux_set_pasteboard_provider`; both act on the latest core).
@_silgen_name("mmux_paste") private func mmux_paste(_ json: UnsafePointer<CChar>?) -> Int32
private typealias PasteboardFn = @convention(c) (UnsafePointer<CChar>?, UnsafeMutablePointer<Int>?) -> UnsafeMutablePointer<UInt8>?
@_silgen_name("mmux_set_pasteboard_provider") private func mmux_set_pasteboard_provider(_ cb: PasteboardFn?)
@_silgen_name("mmux_set_secret_provider") private func mmux_set_secret_provider(_ get: AppContrib.SecretGetFn?, _ set: AppContrib.SecretSetFn?)   // f37: Keychain (AppContrib.swift)
// f36: app web panels (harness/apps/CONTRACTS.md §12.2; mmux-ffi apps.rs). WebPanel.swift (MmuxUI, no FFI) calls these.
@_silgen_name("mmux_app_panel_call") private func mmux_app_panel_call(_ panel: UnsafePointer<CChar>?, _ json: UnsafePointer<CChar>?) -> Int32 // f36
@_silgen_name("mmux_app_panel_blob") private func mmux_app_panel_blob(_ app: UnsafePointer<CChar>?, _ id: UnsafePointer<CChar>?, _ start: Int64, _ end: Int64, _ len: UnsafeMutablePointer<Int>?, _ offset: UnsafeMutablePointer<UInt64>?, _ total: UnsafeMutablePointer<UInt64>?, _ type: UnsafeMutablePointer<CChar>?, _ typeCap: Int) -> UnsafeMutablePointer<UInt8>? // blobs §16
@_silgen_name("mmux_app_panel_file") private func mmux_app_panel_file(_ app: UnsafePointer<CChar>?, _ path: UnsafePointer<CChar>?, _ len: UnsafeMutablePointer<Int>?) -> UnsafeMutablePointer<UInt8>? // f36

/// Core asks for the pasteboard (clipboard bridge): a malloc'ed copy core frees.
private let pasteboardProvider: PasteboardFn = { query, outLen in
    guard let query, let d = PasteBridge.provide(String(cString: query)), !d.isEmpty,
          let p = malloc(d.count)?.assumingMemoryBound(to: UInt8.self) else { return nil }
    d.copyBytes(to: p, count: d.count)
    outLen?.pointee = d.count
    return p
}

final class CoreBridge: CoreObserver, CoreSink, FrameSource, SchemeFetcher {
    var core: MmuxCore! { didSet { if core != nil { installPasteboardProvider(); mmux_set_secret_provider(AppContrib.keychainGet, AppContrib.keychainSet) } } }   // f37: + Keychain
    let merger = ViewModelMerger()
    var onModel: ((ViewModelUI) -> Void)?
    var onCtl: ((UInt64, CtlUIRequest) -> Void)?
    private var sinks: [String: (PaneFrameModel) -> Void] = [:]
    private var lastFull: [String: PaneFrameModel] = [:]
    private let enc = JSONEncoder()
    private let dec = JSONDecoder()
    var stateErrors = 0

    // MARK: CoreObserver (main queue)

    func onState(_ diff: StateDiff) {
        do {
            let data = try enc.encode(diff)
            try merger.apply(diffJSON: data)
            if let m = merger.model { onModel?(m) }
        } catch {
            stateErrors += 1
            if stateErrors < 5 { Log.error("ui", "view model decode failed: \(error)") }
        }
    }

    func onPaneFrame(_ frame: PaneFrame) {
        guard let data = try? enc.encode(frame), let f = try? dec.decode(PaneFrameModel.self, from: data) else { return }
        // core sends "<host>/<pane>"; views subscribe by PaneRef string — same format
        if f.full { lastFull[f.pane] = f }
        if ProcessInfo.processInfo.environment["MMUX_DEBUG_FRAMES"] != nil {
            fputs("frame \(f.pane) full=\(f.full) fg=\(f.default_fg) bg=\(f.default_bg) rows=\(f.lines.count) sel=\(String(describing: f.selection))\n", stderr)
        }
        sinks[f.pane]?(f)
    }

    func onCtlRequest(id: UInt64, _ r: CtlUiRequest) {
        onCtl?(id, Self.map(r))
    }

    func onToast(_ toast: ToastView) {}  // also in the view model
    func onOpenURL(_ url: URL) {
        // agent_alert / dock_badge ride this callback (CoreAdapter.coreEvent); never opened
        if let (kind, json) = CoreAdapter.coreEvent(url) {
            switch kind {
            case "agent_alert": AgentAlerts.post(json)
            case "dock_badge":
                let o = (try? JSONSerialization.jsonObject(with: Data(json.utf8))) as? [String: Any]
                AgentAlerts.dockBadge(o?["text"] as? String)
            case "paste_image":
                let o = (try? JSONSerialization.jsonObject(with: Data(json.utf8))) as? [String: Any]
                pasteFiles(pane: o?["pane"] as? String, PasteBridge.collect(.general))
            // harness/apps/CONTRACTS.md §12
            case "app_consent": ConsentSheet.present(json)
            case "app_panel_reply": WebPanelView.reply(json)
            case "app_notify": AgentAlerts.post(AppContrib.alertJSON(json))   // f37: the agent-alert path (MMUX_ALERTS=log)
            // f62: the `copy` / `about` / `quit` commands
            case "copy":
                let o = (try? JSONSerialization.jsonObject(with: Data(json.utf8))) as? [String: Any]
                if let t = o?["text"] as? String {
                    NSPasteboard.general.clearContents()
                    NSPasteboard.general.setString(t, forType: .string)
                }
            case "app":
                let o = (try? JSONSerialization.jsonObject(with: Data(json.utf8))) as? [String: Any]
                switch o?["action"] as? String {
                case "about": NSApp.orderFrontStandardAboutPanel(nil)
                case "quit": NSApp.terminate(nil)
                default: break
                }
            default: break
            }
            return
        }
        NSWorkspace.shared.open(url)
    }

    static func map(_ r: CtlUiRequest) -> CtlUIRequest {
        func b(_ m: MouseButton) -> String { m == .right ? "right" : m == .middle ? "middle" : m == .none ? "none" : "left" }
        switch r {
        case .click(let w, let x, let y, let button, let count, let mods):
            return .click(window: w, x: x, y: y, button: b(button), count: Int(count), mods: mods)
        case .move(let w, let x, let y): return .move(window: w, x: x, y: y)
        case .drag(let w, let x, let y, let tx, let ty, let mods): return .drag(window: w, x: x, y: y, toX: tx, toY: ty, mods: mods)
        case .scroll(let w, let x, let y, let dx, let dy): return .scroll(window: w, x: x, y: y, dx: dx, dy: dy)
        case .keys(let w, let evs):
            return .keys(window: w, events: evs.map {
                CtlKey(keycode: $0.keycode, chars: $0.chars, text: $0.text, mods: $0.mods.rawValue,
                       is_repeat: $0.isRepeat, is_release: $0.isRelease)
            })
        case .approve(let w, let agent, let what): return .approve(window: w, agent: agent, what: what)
        case .os(let w, let inner): return .os(window: w, request: map(inner))
        case .shot(let w, let out, let scale, let crop, let marks):
            return .shot(window: w, out: out, scale: scale, crop: crop.map { Rect(x: $0.x, y: $0.y, w: $0.w, h: $0.h) },
                         marks: marks.map { MarkLabel(label: $0.label, id: $0.id, rect: Rect(x: $0.rect.x, y: $0.rect.y, w: $0.rect.w, h: $0.rect.h)) })
        }
    }

    func reply(_ id: UInt64, _ o: [String: Any]) {
        let r = CtlUiResult(ok: o["ok"] as? Bool ?? false, error: o["error"] as? String, path: o["path"] as? String,
                            w: (o["w"] as? Int).map { UInt32($0) }, h: (o["h"] as? Int).map { UInt32($0) })
        core.ctlReply(id, r)
    }

    // MARK: CoreSink

    func key(_ k: RawKey) -> KeyOutcome {
        let r = core.keyEvent(KeyEvent(keycode: k.keycode, chars: k.chars, text: k.text, mods: Mods(rawValue: k.mods.rawValue),
                                       isRepeat: k.isRepeat, isRelease: k.isRelease, synthetic: k.synthetic))
        return KeyOutcome(rawValue: r.rawValue) ?? .ignored
    }

    func mouse(_ m: RawMouse) {
        core.mouseEvent(MouseEvent(window: m.window, x: m.x, y: m.y, kind: MouseKind(rawValue: m.kind.rawValue) ?? .move,
                                   button: MouseButton(rawValue: m.button) ?? .none, mods: Mods(rawValue: m.mods.rawValue),
                                   clickCount: m.clickCount, dx: m.dx, dy: m.dy, precise: m.precise,
                                   synthetic: m.synthetic, element: m.element))
    }

    func dispatch(_ intentJSON: String) {
        do { try core.dispatch(.raw(intentJSON)) } catch { Log.error("ui", "dispatch \(intentJSON): \(error)") }
    }

    func paste(_ text: String) { core.paste(text) }

    /// Images / files onto the pane's machine (core uploads, then types the paths). Empty = no-op.
    func pasteFiles(pane: String?, _ items: [PasteBridge.Item], input: Bool = true) {
        guard !items.isEmpty else { return }
        _ = PasteBridge.request(pane: pane, items: items, input: input).withCString { mmux_paste($0) }
    }

    /// Register the pasteboard provider for the clipboard bridge (after the core exists).
    func installPasteboardProvider() { mmux_set_pasteboard_provider(pasteboardProvider); PasteBridge.send = { [weak self] in self?.pasteFiles(pane: $0, $1, input: $2) }
        WebPanelView.call = { p, j in _ = p.withCString { pp in j.withCString { mmux_app_panel_call(pp, $0) } } } // f36
        WebPanelView.file = { a, f in var n = 0; guard let b = a.withCString({ ap in f.withCString { mmux_app_panel_file(ap, $0, &n) } }) else { return nil }; return Data(bytesNoCopy: b, count: n, deallocator: .free) } // f36
        WebPanelView.blob = { a, id, s, e in // blobs §16
            var n = 0, off: UInt64 = 0, total: UInt64 = 0
            var ty = [CChar](repeating: 0, count: 128)
            guard let b = a.withCString({ ap in id.withCString { mmux_app_panel_blob(ap, $0, s, e, &n, &off, &total, &ty, ty.count) } }) else { return nil }
            return BlobSlice(bytes: Data(bytesNoCopy: b, count: n, deallocator: .free), offset: off, total: total, type: ty.withUnsafeBufferPointer { String(cString: $0.baseAddress!) })
        } }

    func viewport(window: UInt64, w: Double, h: Double, cellW: Double, cellH: Double, scale: Double) {
        core?.viewport(window: window, w: w, h: h, cellW: cellW, cellH: cellH, scale: scale)
    }

    func frames(window: UInt64, _ frames: [(String, Rect)]) {
        core?.frames(window: window, frames.map { ElementFrame(id: $0.0, rect: RectF(x: $0.1.x, y: $0.1.y, w: $0.1.w, h: $0.1.h)) })
    }

    // MARK: FrameSource

    func subscribe(pane: String, _ sink: @escaping (PaneFrameModel) -> Void) {
        sinks[pane] = sink
        if ProcessInfo.processInfo.environment["MMUX_DEBUG_FRAMES"] != nil { fputs("subscribe \(pane) haveFull=\(lastFull[pane] != nil)\n", stderr) }
        if let f = lastFull[pane] { sink(f) }
        core?.requestFullFrame(pane: PaneRef(pane))
    }
    func unsubscribe(pane: String) {
        if ProcessInfo.processInfo.environment["MMUX_DEBUG_FRAMES"] != nil { fputs("unsubscribe \(pane)\n", stderr) }
        sinks[pane] = nil
    }
    func requestFullFrame(pane: String) { core?.requestFullFrame(pane: PaneRef(pane)) }

    // MARK: SchemeFetcher (off main)

    func schemeFetch(_ url: String) -> (Int32, Data, String) {
        let r = core.schemeFetch(url)
        return (r.status, r.body, r.mime)
    }
}
