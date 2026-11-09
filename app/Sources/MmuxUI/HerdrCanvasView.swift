// h14 HerdrCanvasView: while a herdr layout is active (`herdr layout <name>`), this view covers RootView's chrome
// and draws the engine's display list (HerdrPaint), hosts PaneViews at Slot::Pane rects and mmux's own sidebar /
// inspector / status views at Slot::Native rects, forwards mouse / key / scroll / drop as herdr Input JSON and
// applies the engine's effects. With no layout (`herdr layout off`) it hides and RootView's native UI is back.
//
// Z order follows the display list: items before the first slot are drawn by layer 0, then the slot's view, then
// the items after it by the next layer view, and so on (overlays and toasts end up above the panes).
// Engine calls block (frame ≤ 50 ms, input until it ran), so they run on one background queue in order.
import AppKit

public final class HerdrCanvasView: NSView {
    public override var isFlipped: Bool { true }
    public override var acceptsFirstResponder: Bool { false }

    public weak var root: RootView?
    public weak var host: HerdrHost?
    /// UI tests (fixed engine clock): no wake / animation timers, so shots are deterministic.
    public var fixedClock = false
    public private(set) var active = false
    public private(set) var current: HerdrFrame?
    /// Every diagnostic the engine reported (newest last, capped).
    public private(set) var diags: [HerdrDiag] = []
    public private(set) var framesApplied = 0

    var svgs: [Int: HerdrSvg] = [:]
    let images = HerdrImages()
    var layerViews: [HerdrLayerView] = []
    public private(set) var paneViews: [String: PaneView] = [:]
    var hostedNatives: [String: NSView] = [:]
    var placeholders: [String: HerdrPlaceholderView] = [:]
    /// (slot rect, pane id) of the hosted panes, back to front.
    public private(set) var paneRects: [(CGRect, String)] = []
    var nativeRects: [(CGRect, NSView)] = []
    private var lastNativeSig: [String]?

    private let queue = DispatchQueue(label: "mmux.herdr.canvas", qos: .userInteractive)
    private var inFlight = false, pending = false
    private var wakeTimer: Timer?, pollTimer: Timer?, animTimer: Timer?
    private let animStart = CACurrentMediaTime()
    private var askedResend = false
    private var lastDown: NSEvent?
    private var nativeMouse: NSView?
    private var sidebarLights = false
    private var savedButtonOrigins: [NSWindow.ButtonType: NSPoint] = [:]
    private let moveLock = NSLock()
    private var queuedMove: String?
    /// The user clicked a terminal while herdr focus handle `claim.id` was focused: keys go to the terminal
    /// until herdr focuses something else (or the user clicks herdr content).
    private var claim: (on: Bool, id: UInt64?) = (false, nil)
    /// h16: chords herdr takes while a terminal has the keyboard (frame `keys`): keys.json bindings mmux can run.
    public private(set) var boundChords: Set<String> = []
    /// h16: (pane id, terminal area) of every hosted pane, back to front: sizes the PTYs (core `hosted_panes`)
    /// and takes the pane's mouse.
    public private(set) var hostedTerms: [(String, CGRect)] = []
    private var sentHosted: [String]?
    /// A press that started in a hosted pane's terminal area: its drags and release go to core too.
    private var paneDrag: (id: String, term: CGRect)?

    public init() {
        super.init(frame: .zero)
        wantsLayer = true
        isHidden = true
        // file URLs for herdr drop targets; images too for hosted panes (p09: PasteBridge, as a PaneView drop)
        registerForDraggedTypes([.fileURL, .png, .tiff])
    }
    required init?(coder: NSCoder) { fatalError() }

    /// Adds the canvas to `root` (under its popovers: palette, picker, which-key, connect, toasts) and starts polling
    /// the engine for a layout.
    @discardableResult
    public static func install(in root: RootView, host: HerdrHost, fixedClock: Bool = false) -> HerdrCanvasView {
        let c = HerdrCanvasView()
        c.root = root
        c.host = host
        c.fixedClock = fixedClock
        c.frame = root.bounds
        c.autoresizingMask = [.width, .height]
        root.addSubview(c, positioned: .below, relativeTo: root.whichKey)
        root.herdrCanvas = c
        c.schedulePoll()
        c.requestFrame()
        return c
    }

    // MARK: engine calls

    static func nowMs() -> UInt64 { UInt64(Date().timeIntervalSince1970 * 1000) }

    /// Asks the engine for a frame (coalesced: one in flight, at most one queued).
    public func requestFrame() {
        if inFlight { pending = true; return }
        guard let host else { return }
        inFlight = true
        let now = HerdrCanvasView.nowMs()
        queue.async { [weak self] in
            let j = host.herdrFrame(nowMs: now)
            if HerdrCanvasView.debug, let j, let r = j.range(of: "\"focus\":") {
                let t = String(j[r.lowerBound...].prefix(16))
                if t != HerdrCanvasView.lastFocusJSON { HerdrCanvasView.lastFocusJSON = t; fputs("herdr-dbg: frame \(t)\n", stderr) }
            }
            let f = j.flatMap(HerdrJSON.frame)
            DispatchQueue.main.async {
                guard let self else { return }
                self.inFlight = false
                if let f { self.apply(f) }
                if self.pending { self.pending = false; self.requestFrame() }
            }
        }
    }

    /// Sends one Input JSON; its effects are applied on main, then a frame is requested.
    func send(_ json: String) {
        guard let host else { return }
        queue.async { [weak self] in
            let r = host.herdrInput(json)
            if HerdrCanvasView.debug { fputs("herdr-dbg: input \(json.prefix(200)) -> \(r ?? "nil")\n", stderr) }
            let fx = r.map(HerdrJSON.effects) ?? []
            DispatchQueue.main.async {
                guard let self else { return }
                self.perform(fx)
                self.requestFrame()
            }
        }
    }

    /// Pointer moves are coalesced: only the newest queued move is sent.
    func sendMove(_ json: String) {
        moveLock.lock()
        let wasQueued = queuedMove != nil
        queuedMove = json
        moveLock.unlock()
        if wasQueued { return }
        guard let host else { return }
        queue.async { [weak self] in
            guard let self else { return }
            self.moveLock.lock()
            let j = self.queuedMove
            self.queuedMove = nil
            self.moveLock.unlock()
            guard let j else { return }
            let fx = host.herdrInput(j).map(HerdrJSON.effects) ?? []
            DispatchQueue.main.async { self.perform(fx); self.requestFrame() }
        }
    }

    func schedulePoll() {
        pollTimer?.invalidate()
        // layout switches (`herdr layout …` from the palette / ctl), async results and data changes show up within
        // one poll; motion and timers use next_wake_ms instead
        pollTimer = Timer.scheduledTimer(withTimeInterval: active ? 0.25 : 0.5, repeats: true) { [weak self] _ in
            guard let self, !self.inFlight else { return }
            self.requestFrame()
        }
    }

    // MARK: frames

    func apply(_ f: HerdrFrame) {
        framesApplied += 1
        svgs.merge(f.svgs) { _, new in new }
        perform(f.effects)
        if let k = f.keys { boundChords = Set(k) }
        if !f.diags.isEmpty {
            diags.append(contentsOf: f.diags)
            if diags.count > 200 { diags.removeFirst(diags.count - 200) }
            for d in f.diags { fputs("herdr: \(d.text)\n", stderr) }
        }
        let wantActive = f.layout != nil
        if wantActive != active { wantActive ? activate() : deactivate() }
        guard active else { current = nil; return }
        current = f
        rebuild(f)
        applyTrafficLights(f.trafficLights, hidden: f.trafficLightsHidden)
        if let w = window, w.isKeyWindow, let p = mouseInside() { cursor(for: f.cursor).set(); _ = p }
        wakeTimer?.invalidate(); wakeTimer = nil
        if let ms = f.nextWakeMs, !fixedClock {
            wakeTimer = Timer.scheduledTimer(withTimeInterval: max(0.008, Double(ms) / 1000), repeats: false) { [weak self] _ in
                self?.requestFrame()
            }
        }
        if claim.on, claim.id != f.focus, f.focus != nil { claim = (false, nil) }
        syncKeyFocus()
        if HerdrCanvasView.debug, f.focus != lastFocusLogged {
            lastFocusLogged = f.focus
            fputs("herdr-dbg: focus \(f.focus.map(String.init) ?? "nil") claim=\(claim)\n", stderr)
        }
    }
    /// Core routes ctl / keymap keys to Swift while a native text field has focus (`text_field_focus`): a focused
    /// herdr input counts as one (RootView.focusedFieldId).
    func syncKeyFocus() {
        guard keysToHerdr != lastKeysToHerdr else { return }
        lastKeysToHerdr = keysToHerdr
        root?.syncTextFieldFocus()
    }
    private var lastKeysToHerdr = false
    nonisolated(unsafe) static var lastFocusJSON = ""
    static let debug = ProcessInfo.processInfo.environment["MMUX_DEBUG_HERDR"] != nil
    private var lastFocusLogged: UInt64?

    func mouseInside() -> CGPoint? {
        guard let w = window else { return nil }
        let p = convert(w.mouseLocationOutsideOfEventStream, from: nil)
        return bounds.contains(p) ? p : nil
    }

    func activate() {
        guard let root else { return }
        active = true
        isHidden = false
        frame = root.bounds
        root.paneArea.isHidden = true
        root.tabbar.isHidden = true
        sidebarLights = root.sidebar.drawsTrafficLights
        root.sidebar.drawsTrafficLights = false
        sendResize()
        schedulePoll()
        window?.makeFirstResponder(root)
    }

    func deactivate() {
        guard let root else { return }
        active = false
        current = nil
        wakeTimer?.invalidate(); wakeTimer = nil
        animTimer?.invalidate(); animTimer = nil
        for (_, v) in hostedNatives { restoreNative(v) }
        hostedNatives = [:]
        for v in paneViews.values { v.removeFromSuperview() }
        paneViews = [:]
        for v in layerViews { v.removeFromSuperview() }
        layerViews = []
        for v in placeholders.values { v.removeFromSuperview() }
        placeholders = [:]
        paneRects = []; nativeRects = []; lastNativeSig = nil
        hostedTerms = []; paneDrag = nil
        reportHosted()
        // the native UI's panes take their frame subscriptions back
        for v in root.panes.values { v.attach(root.frameSource) }
        root.paneArea.isHidden = false
        root.sidebar.drawsTrafficLights = sidebarLights
        restoreTrafficLights()
        isHidden = true
        syncKeyFocus()
        schedulePoll()
        root.needsLayout = true
    }

    func restoreNative(_ v: NSView) {
        guard let root else { return }
        if v.superview !== root { root.addSubview(v, positioned: .below, relativeTo: self) }
    }

    public override func setFrameSize(_ s: NSSize) {
        let changed = s != frame.size
        super.setFrameSize(s)
        if active && changed { sendResize(); requestFrame() }
    }

    func sendResize() {
        send(HerdrInput.resize(w: bounds.width, h: bounds.height, scale: window?.backingScaleFactor ?? 2))
    }

    /// Rebuilds the subviews in display-list order and redraws.
    func rebuild(_ f: HerdrFrame) {
        guard let root else { return }
        var order: [NSView] = []
        var layerIdx = 0
        var clips: [(CGRect, HerdrCorners)] = []
        var segStart = 0, segClips: [(CGRect, HerdrCorners)] = []
        var seenPanes = Set<String>(), seenNatives = Set<String>(), seenHolders = Set<String>()
        paneRects = []; nativeRects = []; hostedTerms = []

        func closeSegment(_ end: Int) {
            let range = segStart..<end
            let drawable = f.items[range].contains { if case .pushClip = $0 { return false }; if case .popClip = $0 { return false }; return true }
            if drawable {
                let v: HerdrLayerView
                if layerIdx < layerViews.count { v = layerViews[layerIdx] } else { v = HerdrLayerView(canvas: self); layerViews.append(v) }
                v.range = range
                v.openClips = segClips
                v.frame = bounds
                v.needsDisplay = true
                order.append(v)
                layerIdx += 1
            }
        }

        for (i, it) in f.items.enumerated() {
            switch it {
            case .pushClip(let r, let c): clips.append((r, c))
            case .popClip: _ = clips.popLast()
            case .pane(let r, let id, let pad, let op):
                closeSegment(i)
                let v = paneView(id)
                v.update(paneModel(id, rect: r, padding: pad))
                v.frame = r
                // terminal_opacity is the terminal *background* opacity (herdr-app): the view stays opaque so
                // text / cursor / selection keep full alpha, only PaneView's background fill takes `op`
                v.alphaValue = 1
                v.hostOpacity = op
                v.needsDisplay = true
                seenPanes.insert(id)
                paneRects.append((r, id))
                let tr = HerdrCanvasView.termRect(r, padding: pad)
                hostedTerms.append((id, tr))
                order.append(v)
                segStart = i + 1; segClips = clips
            case .native(let r, let name):
                closeSegment(i)
                if let v = nativeView(name) {
                    if v.superview !== self { v.removeFromSuperview() }
                    v.frame = r
                    v.isHidden = false
                    v.needsLayout = true
                    v.needsDisplay = true
                    hostedNatives[name] = v
                    seenNatives.insert(name)
                    nativeRects.append((r, v))
                    order.append(v)
                } else if name != "mmux.palette" {
                    // not hostable here: say what belongs in this block instead of leaving a hole
                    let ph = placeholders[name] ?? HerdrPlaceholderView(name: name)
                    placeholders[name] = ph
                    ph.frame = r
                    seenHolders.insert(name)
                    order.append(ph)
                }
                segStart = i + 1; segClips = clips
            default: break
            }
        }
        closeSegment(f.items.count)
        // the top layer also draws offscreen traffic lights (the window buttons of a titlebar-less layout)
        if root.offscreen, f.trafficLights != nil, !f.trafficLightsHidden {
            if layerIdx == 0 || !(order.last is HerdrLayerView) {
                let v: HerdrLayerView
                if layerIdx < layerViews.count { v = layerViews[layerIdx] } else { v = HerdrLayerView(canvas: self); layerViews.append(v) }
                v.range = f.items.count..<f.items.count
                v.openClips = []
                v.frame = bounds
                v.needsDisplay = true
                order.append(v)
                layerIdx += 1
            }
            (order.last as? HerdrLayerView)?.drawsLights = true
        }
        for (i, v) in layerViews.enumerated() where i < layerIdx && v !== order.last { v.drawsLights = false }
        if layerViews.count > layerIdx { layerViews.removeLast(layerViews.count - layerIdx) }

        for (id, v) in paneViews where !seenPanes.contains(id) { v.removeFromSuperview(); paneViews[id] = nil }
        for (name, v) in hostedNatives where !seenNatives.contains(name) {
            hostedNatives[name] = nil
            restoreNative(v)
            v.isHidden = true
        }
        for (name, v) in placeholders where !seenHolders.contains(name) { v.removeFromSuperview(); placeholders[name] = nil }
        // natives the layout doesn't show stay hidden under the canvas
        for v in [root.sidebar, root.inspector, root.status] as [NSView] where !hostedNatives.values.contains(where: { $0 === v }) {
            v.isHidden = true
        }
        if subviews.count != order.count || zip(subviews, order).contains(where: { $0 !== $1 }) { subviews = order }
        reportHosted()
        // core hit-tests ctl clicks with the element frames: hidden natives drop out, hosted ones move
        let sig = nativeRects.map { "\(ObjectIdentifier($0.1).hashValue)@\($0.0)" } + paneRects.map { "\($0.1)@\($0.0)" }
        if sig != lastNativeSig { lastNativeSig = sig; root.reportFrames() }
    }

    /// A herdr pane slot's terminal area: the slot rect minus its padding [v, h].
    public static func termRect(_ r: CGRect, padding pad: CGSize) -> CGRect {
        CGRect(x: r.minX + pad.width, y: r.minY + pad.height,
               width: max(0, r.width - 2 * pad.width), height: max(0, r.height - 2 * pad.height))
    }

    /// Tells core which panes this canvas hosts and their terminal areas (`hosted_panes`): core sizes their
    /// PTYs to those areas (h16 gap a) and sends their mouse there (gap f). Sent only when it changes.
    func reportHosted() {
        guard let root else { return }
        let sig = hostedTerms.map { "\($0.0)@\($0.1)" }
        guard sig != sentHosted else { return }
        sentHosted = sig
        let panes: [[String: Any]] = hostedTerms.compactMap { id, r in
            let parts = id.split(separator: "/", maxSplits: 1).map(String.init)
            guard parts.count == 2 else { return nil }
            return ["pane": ["host_id": parts[0], "pane_id": parts[1]], "x": r.minX, "y": r.minY, "w": r.width, "h": r.height]
        }
        if HerdrCanvasView.debug { fputs("herdr-dbg: hosted \(sig)\n", stderr) }
        root.sink?.dispatch(Intents.enc(["intent": "hosted_panes", "window": root.windowId, "panes": panes]))
    }

    /// Hosted pane slots by pane id (the part after `/`), in `v`'s coordinates (RootView.collectFrames).
    func hostedFrames(in v: NSView) -> [String: CGRect] {
        var out: [String: CGRect] = [:]
        for (r, id) in paneRects { out[id.split(separator: "/").last.map(String.init) ?? id] = v.convert(r, from: self) }
        return out
    }

    func hostedAt(_ p: CGPoint) -> (String, CGRect)? { hostedTerms.last { $0.1.contains(p) } }

    /// A raw mouse event to core at window point `p` (hosted panes: selection, mouse reporting, scrollback).
    func coreMouse(_ e: NSEvent, _ kind: RawMouseKind, at p: CGPoint, button: Int32 = 1) {
        guard let root else { return }
        var m = RawMouse(window: root.windowId, x: Double(p.x), y: Double(p.y), kind: kind, button: button,
                         mods: RootView.mods(e.modifierFlags), clickCount: UInt8(clamping: max(1, e.clickCount)),
                         synthetic: RootView.synthesizing)
        if kind == .scroll {
            m.dx = Double(e.scrollingDeltaX); m.dy = Double(e.scrollingDeltaY); m.precise = e.hasPreciseScrollingDeltas
            m.clickCount = 1
        }
        root.sink?.mouse(m)
    }

    func nativeView(_ name: String) -> NSView? {
        guard let root else { return nil }
        switch name {
        case "mmux.sidebar": return root.sidebar
        case "mmux.inspector": return root.inspector
        case "mmux.status": return root.status
        default: return nil
        }
    }

    func paneView(_ id: String) -> PaneView {
        if let v = paneViews[id] { return v }
        let root = self.root!
        let v = PaneView(model: paneModel(id, rect: .zero, padding: .zero), renderer: root.renderer, source: root.frameSource)
        v.theme = root.theme
        root.applyTerminal(to: v)
        paneViews[id] = v
        return v
    }

    /// The pane's core model (focus, exited, conn…) placed at the herdr slot rect: no mmux header, no focus line
    /// (herdr draws the pane frame), the grid inset by the slot padding.
    func paneModel(_ id: String, rect r: CGRect, padding pad: CGSize) -> PaneModel {
        let parts = id.split(separator: "/", maxSplits: 1).map(String.init)
        var m = root?.win?.panes.first { $0.pane.string == id }
            ?? PaneModel(id: id, pane: PaneRefModel(host_id: parts.first ?? id, pane_id: parts.count > 1 ? parts[1] : ""),
                         rect: .zero, header_rect: .zero, term_rect: .zero, cols: 80, rows: 24, focused: false, dimmed: false,
                         zoomed: false, focus_line: nil,
                         header: PaneHeaderModel(machine: "", machine_color: "#888888", cwd: "", branch: nil, title: "", diagnostics: nil),
                         exited: false)
        m.rect = Rect(r)
        // no mmux header inside a herdr pane frame: park the (empty) header rect above the view so PaneView draws
        // none of it (a zero-height rect at the top still intersects the dirty rect)
        m.header_rect = Rect(x: r.minX, y: r.minY - 10_000, w: r.width, h: 0)
        // PaneView adds its own mock padding when term_rect.x == rect.x: keep x distinct even with no h padding
        m.term_rect = Rect(x: r.minX + max(pad.width, 0.001), y: r.minY + pad.height,
                           w: max(0, r.width - 2 * pad.width), h: max(0, r.height - 2 * pad.height))
        m.focus_line = nil
        m.dimmed = false
        m.zoomed = false
        return m
    }

    /// RootView ran layout (core rects): hosted natives go back to their slot rects, the rest of the chrome stays hidden.
    public func rootDidLayout() {
        guard active, let root else { return }
        root.paneArea.isHidden = true
        root.tabbar.isHidden = true
        for (r, v) in nativeRects { v.frame = r; v.isHidden = false }
        for v in [root.sidebar, root.inspector, root.status] as [NSView] where !nativeRects.contains(where: { $0.1 === v }) { v.isHidden = true }
        if frame != root.bounds { frame = root.bounds }
    }

    /// Core's view model changed (focus, panes, theme): refresh hosted panes and ask for a frame.
    public func rootModelChanged() {
        guard let root else { return }
        if active, let f = current {
            for case .pane(let r, let id, let pad, _) in f.items {
                guard let v = paneViews[id] else { continue }
                v.theme = root.theme
                if v.renderer !== root.renderer { v.renderer = root.renderer }
                root.applyTerminal(to: v)
                v.update(paneModel(id, rect: r, padding: pad))
            }
        }
        requestFrame()
    }

    // MARK: animation clock (animated images; only while the window is visible)

    var animTime: Double { fixedClock || (root?.offscreen ?? true) ? 0 : CACurrentMediaTime() - animStart }

    func noteAnimated(_ delay: Double?) {
        guard let delay, !fixedClock, root?.offscreen == false, let w = window, w.occlusionState.contains(.visible) else {
            return
        }
        guard animTimer == nil else { return }
        animTimer = Timer.scheduledTimer(withTimeInterval: max(0.016, delay), repeats: false) { [weak self] _ in
            guard let self else { return }
            self.animTimer = nil
            for v in self.layerViews { v.needsDisplay = true }
        }
    }

    func noteMissingSvg(_ id: Int) {
        guard !askedResend else { return }
        askedResend = true
        let host = self.host
        queue.async { host?.herdrResendSvgs() }
        DispatchQueue.main.async { [weak self] in self?.requestFrame() }
        DispatchQueue.main.asyncAfter(deadline: .now() + 1) { [weak self] in self?.askedResend = false }
    }

    // MARK: effects

    func perform(_ fx: [HerdrEffect]) {
        for e in fx {
            switch e {
            case .playSound(let p): NSSound(contentsOfFile: p, byReference: true)?.play()
            case .setBadge(let s): NSApp.dockTile.badgeLabel = s
            case .setTitle(let s): window?.title = s ?? ""
            case .openURL(let u):
                if let url = URL(string: u), url.scheme != nil { NSWorkspace.shared.open(url) } else { NSWorkspace.shared.open(URL(fileURLWithPath: u)) }
            case .focusPane(let id): focusPane(id)
            case .startWindowDrag: if let d = lastDown { window?.performDrag(with: d) }
            case .maximize: window?.zoom(nil)
            case .clipboard(let s):
                NSPasteboard.general.clearContents(); NSPasteboard.general.setString(s, forType: .string)
            case .log(let level, let msg): fputs("herdr[\(level)]: \(msg)\n", stderr)
            case .app(let a): appAction(a)
            case .pickFolder, .pickFiles:
                // no FFI to hand the chosen paths back to the engine yet
                fputs("herdr: file pickers are not supported yet (\(e))\n", stderr)
            }
        }
    }

    /// h16: app actions of mapped herdr commands.
    func appAction(_ a: String) {
        switch a {
        case "minimize": window?.miniaturize(nil)
        case "close_window": window?.performClose(nil)
        case "quit": NSApp.terminate(nil)
        case "hide": NSApp.hide(nil)
        case "hide_others": NSApp.hideOtherApplications(nil)
        case "zoom_in": root?.setFontZoom((root?.fontZoom ?? 0) + 1)
        case "zoom_out": root?.setFontZoom((root?.fontZoom ?? 0) - 1)
        case "zoom_reset": root?.setFontZoom(0)
        case "paste":
            // p09: ⌘V takes the main view's path: an image / files go up to the focused pane's machine
            // (PasteBridge → core `mmux_paste`); text-only stays a text paste
            if PasteBridge.paste(.general, pane: nil) { return }
            if let t = NSPasteboard.general.string(forType: .string), !t.isEmpty { root?.sink?.paste(t) }
        case "paste_image":
            // p09: herdr `terminal paste-image` (keys.json ctrl-v): the pasteboard's image even beside text, as a
            // drop takes it. No image or file: the key stays the terminal's ^V (vim, the clipboard-bridge gate)
            if PasteBridge.paste(.general, pane: nil, drop: true) { return }
            root?.sink?.key(RawKey(keycode: 9 /* kVK_ANSI_V */, chars: "v", text: "\u{16}", mods: .ctrl,
                                   synthetic: RootView.synthesizing))
        default: fputs("herdr: unknown app action \(a)\n", stderr)
        }
    }

    /// Focus an mmux pane by its "<host>/<pane>" key (core's Focus intent).
    func focusPane(_ id: String) {
        guard let root else { return }
        if root.win?.panes.first(where: { $0.pane.string == id })?.focused == true { return }
        let parts = id.split(separator: "/", maxSplits: 1).map(String.init)
        guard parts.count == 2 else { return }
        root.sink?.dispatch(Intents.enc(["intent": "focus", "pane": ["host_id": parts[0], "pane_id": parts[1]]]))
    }

    func applyTrafficLights(_ o: CGPoint?, hidden: Bool = false) {
        guard let w = window, !(root?.offscreen ?? true) else { return }
        guard let o else { restoreTrafficLights(); return }
        for (i, t) in [NSWindow.ButtonType.closeButton, .miniaturizeButton, .zoomButton].enumerated() {
            guard let b = w.standardWindowButton(t), let sv = b.superview else { continue }
            if b.isHidden != hidden { b.isHidden = hidden }
            if savedButtonOrigins[t] == nil { savedButtonOrigins[t] = b.frame.origin }
            let x = o.x + CGFloat(i) * 20
            let y = sv.isFlipped ? o.y : sv.bounds.height - o.y - b.frame.height
            if b.frame.origin != NSPoint(x: x, y: y) { b.setFrameOrigin(NSPoint(x: x, y: y)) }
        }
    }

    func restoreTrafficLights() {
        guard let w = window else { return }
        for (t, p) in savedButtonOrigins { w.standardWindowButton(t)?.setFrameOrigin(p) }
        for t in [NSWindow.ButtonType.closeButton, .miniaturizeButton, .zoomButton] { w.standardWindowButton(t)?.isHidden = false }
        savedButtonOrigins = [:]
    }

    // MARK: keys

    /// True while keys belong to herdr: a herdr input / focus handle is focused and the user has not clicked a
    /// terminal since it got focus.
    public var keysToHerdr: Bool {
        guard active, let f = current?.focus else { return false }
        return !(claim.on && claim.id == f)
    }

    /// RootView.keyDown / performKeyEquivalent: returns true when herdr took the key.
    public func key(_ e: NSEvent) -> Bool {
        if HerdrCanvasView.debug { fputs("herdr-dbg: key \(e.keyCode) toHerdr=\(keysToHerdr) focus=\(String(describing: current?.focus))\n", stderr) }
        guard active, e.type == .keyDown else { return false }
        let f = e.modifierFlags
        // a terminal has the keyboard: herdr takes only the chords keys.json binds (to a command mmux can run);
        // everything else goes to the terminal
        if !keysToHerdr {
            guard boundChords.contains(HerdrInput.chordName(e)) else { return false }
            send(HerdrInput.key(HerdrInput.keyName(e), chars: nil, mods: f, held: e.isARepeat))
            return true
        }
        if f.contains(.command), !f.contains(.control), (e.charactersIgnoringModifiers ?? "").lowercased() == "v" {
            send(HerdrInput.paste(NSPasteboard.general.string(forType: .string) ?? ""))
            return true
        }
        let typed = e.characters.flatMap { c -> String? in
            guard !c.isEmpty, !f.contains(.control), !f.contains(.command),
                  c.unicodeScalars.allSatisfy({ $0.value >= 0x20 && $0.value != 0x7f && !(0xF700...0xF8FF).contains($0.value) })
            else { return nil }
            return c
        }
        send(HerdrInput.key(HerdrInput.keyName(e), chars: typed, mods: f, held: e.isARepeat))
        return true
    }

    // MARK: mouse

    public override func hitTest(_ point: NSPoint) -> NSView? {
        guard active, !isHidden else { return nil }
        return frame.contains(point) ? self : nil
    }

    func point(_ e: NSEvent) -> CGPoint { convert(e.locationInWindow, from: nil) }

    func nativeAt(_ p: CGPoint) -> NSView? { nativeRects.last { $0.0.contains(p) }?.1 }
    func paneAt(_ p: CGPoint) -> String? { paneRects.last { $0.0.contains(p) }?.1 }

    /// A root popover (palette, picker, connect sheet, which-key) owns the pointer while open.
    var rootPopoverOpen: Bool {
        guard let m = root?.model else { return false }
        return m.palette != nil || m.picker != nil || m.connect != nil
    }

    public override func mouseDown(with e: NSEvent) {
        guard let root else { return }
        let p = point(e)
        if rootPopoverOpen { nativeMouse = root; root.mouseDown(with: e); return }
        if let v = nativeAt(p) {
            nativeMouse = v
            claim = (true, current?.focus)
            syncKeyFocus()
            root.mouseDown(with: e)
            return
        }
        nativeMouse = nil
        lastDown = e
        window?.makeFirstResponder(root)
        if let pane = paneAt(p) {
            claim = (true, current?.focus)
            focusPane(pane)
            if let h = hostedAt(p) {
                paneDrag = (h.0, h.1)
                coreMouse(e, .down, at: p)
            }
        } else {
            claim = (false, nil)
        }
        syncKeyFocus()
        if HerdrCanvasView.debug { fputs("herdr-dbg: down \(p) pane=\(paneAt(p) ?? "-") native=\(nativeAt(p) != nil)\n", stderr) }
        send(HerdrInput.down(p, button: 0, clicks: e.clickCount, e.modifierFlags))
    }

    public override func mouseUp(with e: NSEvent) {
        if let v = nativeMouse { nativeMouse = nil; (v as? RootView ?? root)?.mouseUp(with: e); return }
        if let d = paneDrag { paneDrag = nil; coreMouse(e, .up, at: clamp(point(e), d.term)) }
        send(HerdrInput.up(point(e), button: 0, e.modifierFlags))
    }

    public override func mouseDragged(with e: NSEvent) {
        if nativeMouse != nil { root?.mouseDragged(with: e); return }
        if let d = paneDrag { coreMouse(e, .drag, at: clamp(point(e), d.term)) }
        sendMove(HerdrInput.move(point(e), e.modifierFlags))
    }

    public override func mouseMoved(with e: NSEvent) {
        guard active else { return }
        sendMove(HerdrInput.move(point(e), e.modifierFlags))
        if let f = current { cursor(for: f.cursor).set() }
    }

    /// A point kept inside a terminal area (a selection drag that leaves its pane stays in it).
    func clamp(_ p: CGPoint, _ r: CGRect) -> CGPoint {
        CGPoint(x: min(max(p.x, r.minX), r.maxX - 0.5), y: min(max(p.y, r.minY), r.maxY - 0.5))
    }

    public override func rightMouseDown(with e: NSEvent) {
        lastDown = e
        send(HerdrInput.down(point(e), button: 1, clicks: e.clickCount, e.modifierFlags))
    }
    public override func rightMouseUp(with e: NSEvent) { send(HerdrInput.up(point(e), button: 1, e.modifierFlags)) }
    public override func otherMouseDown(with e: NSEvent) { send(HerdrInput.down(point(e), button: 2, clicks: e.clickCount, e.modifierFlags)) }
    public override func otherMouseUp(with e: NSEvent) { send(HerdrInput.up(point(e), button: 2, e.modifierFlags)) }

    public override func scrollWheel(with e: NSEvent) { scroll(e, at: point(e)) }

    /// A scroll at window point `p` (real wheel, or ctl `scroll` via RootView.scrollWheelSynth): a hosted pane's
    /// terminal area scrolls that terminal in core, a native block its view, the rest goes to herdr.
    public func scroll(_ e: NSEvent, at p: CGPoint) {
        guard let root else { return }
        if let v = nativeAt(p) {
            if v === root.inspector { root.inspector.scroll.scrollWheel(with: e) }
            return
        }
        if let h = hostedAt(p) {
            coreMouse(e, .scroll, at: clamp(p, h.1), button: 0)
            return
        }
        let phase: Int
        switch e.phase {
        case .began: phase = 1
        case .changed: phase = 2
        case .ended, .cancelled: phase = 3
        default: phase = e.momentumPhase.isEmpty ? 0 : 2
        }
        send(HerdrInput.scroll(p, dx: e.scrollingDeltaX, dy: e.scrollingDeltaY, lines: !e.hasPreciseScrollingDeltas, phase: phase))
    }

    public override func updateTrackingAreas() {
        super.updateTrackingAreas()
        for a in trackingAreas { removeTrackingArea(a) }
        addTrackingArea(NSTrackingArea(rect: .zero, options: [.mouseMoved, .mouseEnteredAndExited, .activeInKeyWindow, .inVisibleRect, .cursorUpdate],
                                       owner: self, userInfo: nil))
    }
    /// The pointer left the window: herdr drops its hovers (and hides window buttons the layout did not place).
    public override func mouseExited(with e: NSEvent) {
        guard active else { return }
        sendMove(HerdrInput.move(CGPoint(x: -1, y: -1), e.modifierFlags))
    }
    public override func cursorUpdate(with e: NSEvent) { if let f = current { cursor(for: f.cursor).set() } }

    func cursor(for name: String) -> NSCursor {
        switch name {
        case "pointer": return .pointingHand
        case "text": return .iBeam
        case "grab": return .openHand
        case "grabbing": return .closedHand
        case "resize_col": return .resizeLeftRight
        case "resize_row": return .resizeUpDown
        case "crosshair": return .crosshair
        case "not_allowed": return .operationNotAllowed
        default: return .arrow
        }
    }

    // MARK: drop

    public override func draggingEntered(_ s: NSDraggingInfo) -> NSDragOperation { dragOp(s) }
    public override func draggingUpdated(_ s: NSDraggingInfo) -> NSDragOperation { dragOp(s) }
    /// Over a hosted pane: what a PaneView takes (images, files). Elsewhere: file URLs for herdr drop targets.
    func dragOp(_ s: NSDraggingInfo) -> NSDragOperation {
        guard active else { return [] }
        let types = s.draggingPasteboard.types ?? []
        if paneAt(convert(s.draggingLocation, from: nil)) != nil { return PasteBridge.wantsFiles(types, drop: true) ? .copy : [] }
        return types.contains(.fileURL) ? .copy : []
    }
    public override func performDragOperation(_ s: NSDraggingInfo) -> Bool {
        guard active else { return false }
        // p09: a drop on a herdr-hosted pane uploads to that pane's machine, as on a main-view pane (PaneView)
        if let id = paneAt(convert(s.draggingLocation, from: nil)) {
            return PasteBridge.paste(s.draggingPasteboard, pane: id, drop: true)
        }
        guard let urls = s.draggingPasteboard.readObjects(forClasses: [NSURL.self], options: [.urlReadingFileURLsOnly: true]) as? [URL],
              !urls.isEmpty else { return false }
        send(HerdrInput.drop(convert(s.draggingLocation, from: nil), paths: urls.map(\.path)))
        return true
    }
}

/// One run of display items between hosted slots (transparent; the canvas takes every event).
final class HerdrLayerView: NSView {
    weak var canvas: HerdrCanvasView?
    var range: Range<Int> = 0..<0
    var openClips: [(CGRect, HerdrCorners)] = []
    var drawsLights = false
    override var isFlipped: Bool { true }
    override var isOpaque: Bool { false }
    init(canvas: HerdrCanvasView) {
        self.canvas = canvas
        super.init(frame: .zero)
        wantsLayer = true
        layerContentsRedrawPolicy = .onSetNeedsDisplay
    }
    required init?(coder: NSCoder) { fatalError() }
    override func hitTest(_ point: NSPoint) -> NSView? { nil }

    override func draw(_ dirty: NSRect) {
        guard let c = canvas, let f = c.current, let ctx = NSGraphicsContext.current?.cgContext else { return }
        let r = range.clamped(to: 0..<f.items.count)
        var p = HerdrPainter(ctx: ctx, svgs: c.svgs, images: c.images, time: c.animTime)
        p.missingSvg = { [weak c] id in c?.noteMissingSvg(id) }
        p.draw(f.items[r], openClips: openClips)
        if drawsLights, let o = f.trafficLights, !f.trafficLightsHidden { p.trafficLights(at: o) }
        c.noteAnimated(p.animatedDelay)
    }
}

/// Stand-in for a native block mmux cannot host here (named, so the layout still reads).
final class HerdrPlaceholderView: NSView {
    let name: String
    override var isFlipped: Bool { true }
    init(name: String) {
        self.name = name
        super.init(frame: .zero)
        wantsLayer = true
    }
    required init?(coder: NSCoder) { fatalError() }
    override func hitTest(_ point: NSPoint) -> NSView? { nil }
    override func draw(_ dirty: NSRect) {
        Draw.fill(bounds, NSColor(white: 0.5, alpha: 0.08))
        Draw.stroke(bounds.insetBy(dx: 4, dy: 4), NSColor(white: 0.5, alpha: 0.35), radius: 6, width: 1, dash: [4, 3])
        let f = UITheme.mono(11)
        let w = Draw.width(name, f)
        Draw.text(name, x: bounds.midX - w / 2, midY: bounds.midY, font: f, color: NSColor(white: 0.6, alpha: 1))
    }
}
