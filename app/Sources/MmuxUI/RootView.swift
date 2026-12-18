// A1/A4: window content. Places every view at the rect core computed, forwards all raw input to
// core, and reports element frames after each layout pass (§14 "Swift reports frames only").
import AppKit

public final class RootView: NSView {
    public override var isFlipped: Bool { true }
    public override var acceptsFirstResponder: Bool { true }

    public let windowId: UInt64
    public weak var sink: CoreSink?
    public weak var frameSource: FrameSource? { didSet { panes.values.forEach { $0.attach(frameSource) } } }
    public weak var fetcher: SchemeFetcher? { didSet { inspector.fetcher = fetcher } }

    public private(set) var model: ViewModelUI?
    public private(set) var theme = UITheme(BuiltinThemes.model("graphite"))
    public private(set) var renderer: GridRenderer
    public private(set) var panes: [String: PaneView] = [:]

    public let sidebar = SidebarView()
    public let inspector = InspectorView()
    public let status = StatusBarView()
    let tabbar = TabBarView()
    let paneArea = PaneAreaView()
    public let palette = PaletteOverlay()
    public let picker = PickerOverlay()
    public let whichKey = WhichKeyOverlay()
    public let paneHints = PaneHintsOverlay()   // GH #29: ⌃S q numbers the panes
    public let connect = ConnectOverlay()
    public let consent = ConsentOverlay()   // f37: the apps consent sheet (ConsentSheet.swift)
    public let hook = HookOverlay()   // the hook sheet (HookSheet.swift; docs/hooks.md)
    public let pair = PairOverlay()   // the "Pair a phone…" sheet (PairSheet.swift; docs/mobile.md)
    public let toasts = ToastOverlay()
    public let ghost = GhostOverlay()
    /// h14: the herdr layout canvas (HerdrCanvasView.install); covers the chrome while a herdr layout is active.
    public internal(set) var herdrCanvas: HerdrCanvasView?

    /// Offscreen: no system title bar, no animation.
    public var offscreen = false { didSet { sidebar.drawsTrafficLights = offscreen; ghost.animates = !offscreen && !reduceMotion } }
    /// Set while EventSynth is delivering ctl-synthesized events.
    public static var synthesizing = false
    public private(set) var lastReportedFrames: [String: Rect] = [:]
    private var pulseTimer: Timer?
    private var pulseStart = Date()
    var reduceMotion: Bool { NSWorkspace.shared.accessibilityDisplayShouldReduceMotion }

    public init(windowId: UInt64, frame: NSRect) {
        self.windowId = windowId
        renderer = GridRenderer(font: UITheme.mono(12.5))
        super.init(frame: frame)
        wantsLayer = true
        layer?.backgroundColor = theme["term"].cgColor
        for v: NSView in [paneArea, sidebar, inspector, tabbar, status, paneHints, whichKey, toasts, picker, palette, connect, ghost] { addSubview(v) }
        addSubview(consent, positioned: .below, relativeTo: ghost)   // f37
        addSubview(hook, positioned: .below, relativeTo: ghost)   // hooks: above the consent sheet
        addSubview(pair, positioned: .below, relativeTo: palette)   // pair: under the palette (its name prompt)
        updateTrackingAreas()
        // a scrolled inspector moves its rows: core's element frames (ctl find / click --el) must follow
        NotificationCenter.default.addObserver(forName: NSView.boundsDidChangeNotification, object: inspector.scroll.contentView,
                                               queue: .main) { [weak self] _ in MainActor.assumeIsolated { self?.reportFrames() } }
    }
    required init?(coder: NSCoder) { fatalError() }

    // MARK: model

    public func apply(_ vm: ViewModelUI) {
        let themeChanged = model?.theme != vm.theme
        let old = model
        model = vm
        syncFields(old: old, new: vm)
        if themeChanged {
            theme = UITheme(vm.theme)
            for v in allChrome { v.theme = theme }
            panes.values.forEach { $0.theme = theme }
        }
        if themeChanged || old?.terminal != vm.terminal {
            let op = CGFloat(vm.terminal?.background_opacity ?? 1)
            layer?.backgroundColor = theme["term"].withAlphaComponent(min(1, max(0, op))).cgColor
            applyTerminalFont()
            panes.values.forEach { applyTerminal(to: $0) }
            if op < 1, let w = window { w.isOpaque = false; w.backgroundColor = .clear }
        }
        let scrollChanged = sidebar.scroll != win?.sidebar_scroll
        sidebar.scroll = win?.sidebar_scroll
        sidebar.hostColors = vm.host_colors   // GH #28: the Agents rows' host dots
        sidebar.model = vm.sidebar.visible ? vm.sidebar : nil
        status.model = vm.status
        status.modeName = vm.mode
        inspector.model = vm.inspector.visible ? vm.inspector : nil
        // QA-r3 N17: a popover that just opened reports its frames synchronously (below), so a click right after
        // ⌘K never meets "has no frame yet" while the async report is still queued
        let opened = (palette.model == nil && vm.palette != nil) || (picker.model == nil && vm.picker != nil)
            || (connect.model == nil && vm.connect != nil) || (whichKey.model == nil && vm.which_key != nil)
        popoverJustOpened = popoverJustOpened || opened
        palette.model = vm.palette
        picker.model = vm.picker
        whichKey.model = vm.which_key
        connect.model = vm.connect
        if consent.model == nil && vm.consent != nil { popoverJustOpened = true }; consent.model = vm.consent   // f37
        if hook.model == nil && vm.hook != nil { popoverJustOpened = true }; hook.model = vm.hook   // hooks
        if pair.model == nil && vm.pair != nil { popoverJustOpened = true }; pair.model = vm.pair   // pair a phone
        toasts.model = vm.toasts
        ghost.model = vm.driving
        syncPanes()
        syncTextFieldFocus()
        updatePulse()
        needsLayout = true
        layoutSubtreeIfNeeded()
        // The next ctl action must see the rows drawn at the new offset.
        if scrollChanged && !sidebar.isHidden {
            // Offscreen AppKit can defer display() until an unrelated window update.
            // Sidebar hit regions are produced by draw(), including clipped rows.
            if offscreen { _ = Snapshot.render(sidebar, scale: 1) }
            reportFrames()
        }
        syncWebFocus()   // web panes (WebPane.swift)
        herdrCanvas?.rootModelChanged()
    }

    /// h16: terminal font size steps from herdr's app.zoom_in/out/reset (points added to the configured size).
    public private(set) var fontZoom: CGFloat = 0

    public func setFontZoom(_ z: CGFloat) {
        fontZoom = min(24, max(-8, z))
        applyTerminalFont()
    }

    func applyTerminalFont() {
        var (font, lh) = RootView.terminalFont(theme: theme, settings: model?.terminal)
        if fontZoom != 0 { font = NSFont(descriptor: font.fontDescriptor, size: max(6, font.pointSize + fontZoom)) ?? font }
        if font != renderer.cache.base || lh != renderer.lineHeight {
            renderer = GridRenderer(font: font, scale: window?.backingScaleFactor ?? 2, lineHeight: lh)
            panes.values.forEach { $0.renderer = renderer; $0.needsDisplay = true }
            reportViewport()
            herdrCanvas?.rootModelChanged()
        }
    }

    /// Y3: terminal font from Ghostty settings (family fallback list, size, adjust-cell-height),
    /// else the theme's [font].
    public static func terminalFont(theme: UITheme, settings ts: TerminalSettingsModel?) -> (NSFont, CGFloat) {
        let size = CGFloat(ts?.font_size ?? Double(theme.termFontSize))
        let base = theme.termFont
        let font = ts?.resolvedFont(size: size) ?? (base.pointSize == size ? base : NSFont(descriptor: base.fontDescriptor, size: size) ?? base)
        return (font, ts?.lineHeight(fontSize: size) ?? 1.5)
    }

    func applyTerminal(to v: PaneView) {
        let ts = model?.terminal
        // Ghostty window-padding is in core's term_rect / cols (ffi-api §7.1 #8): no Swift padding override
        v.cursorStyle = ts?.cursor_style
        v.thicken = ts?.font_thicken ?? false
        v.bgOpacity = CGFloat(min(1, max(0, ts?.background_opacity ?? 1)))
    }

    var allChrome: [ChromeView] { [sidebar, inspector, status, tabbar, paneArea, paneHints, pair, palette, picker, whichKey, connect, consent, hook, toasts, ghost] }   // f37: + consent; + hook

    var win: WindowModel? { model?.windows.first { $0.id == windowId } ?? model?.windows.first }

    func syncPanes() {
        let ps = win?.panes ?? []
        var keep = Set<String>()
        for p in ps {
            keep.insert(p.id)
            if let v = panes[p.id] { v.update(p) } else {
                // a herdr layout's canvas owns the pane frame subscriptions while it is active
                let v = PaneView(model: p, renderer: renderer, source: herdrCanvas?.active == true ? nil : frameSource)
                v.theme = theme
                applyTerminal(to: v)
                panes[p.id] = v
                paneArea.addSubview(v)
            }
        }
        for (id, v) in panes where !keep.contains(id) { v.closeWeb(); v.removeFromSuperview(); panes[id] = nil }
    }

    public override func layout() {
        super.layout()
        defer { herdrCanvas?.rootDidLayout() }
        guard let w = win else { return }
        sidebar.isHidden = w.sidebar_rect == nil || model?.sidebar.visible == false
        if let r = w.sidebar_rect { sidebar.frame = r.cg }
        inspector.isHidden = w.inspector_rect == nil || model?.inspector.visible == false
        if let r = w.inspector_rect { inspector.frame = r.cg; inspector.needsLayout = true }
        status.frame = w.status_rect.cg
        // workspaces live in the sidebar; a tab strip only when there is more than one tab
        tabbar.isHidden = w.tabs_rect.h <= 0 || w.tabs.count <= 1
        tabbar.frame = w.tabs_rect.cg
        tabbar.tabs = w.tabs
        paneArea.frame = w.pane_area.cg
        paneArea.handles = w.handles
        paneArea.empty = w.panes.isEmpty ? w.empty : nil
        for p in w.panes {
            guard let v = panes[p.id] else { continue }
            v.hairlineLeft = p.rect.x > w.pane_area.x + 0.5
            v.hairlineTop = p.rect.y > w.pane_area.y + 0.5
            v.frame = CGRect(x: p.rect.x - w.pane_area.x, y: p.rect.y - w.pane_area.y, width: p.rect.w, height: p.rect.h)
            // mode outline on the focused pane while a non-main mode is active (resize mode)
            v.outline = (p.focused && model?.status.mode != nil) ? p.focus_line.map(CSSColor.parse) : nil
        }
        for o in [paneHints, palette, picker, whichKey, connect, toasts, ghost] as [ChromeView] { o.frame = bounds }
        paneHints.hints = w.panes.compactMap { p in p.hint.map { PaneHintsOverlay.Hint(rect: p.rect.cg, text: $0, color: p.focus_line ?? p.header.machine_color) } }
        paneHints.isHidden = paneHints.hints.isEmpty
        picker.anchor = w.inspector_rect?.cg ?? .zero
        whichKey.statusRect = w.status_rect.cg
        toasts.statusRect = w.status_rect.cg
        palette.isHidden = palette.model == nil
        picker.isHidden = picker.model == nil
        whichKey.isHidden = whichKey.model == nil
        connect.isHidden = connect.model == nil
        consent.frame = bounds; consent.isHidden = consent.model == nil   // f37
        hook.frame = bounds; hook.isHidden = hook.model == nil   // hooks
        pair.frame = bounds; pair.isHidden = pair.model == nil   // pair a phone
        toasts.isHidden = toasts.model.isEmpty
        ghost.isHidden = ghost.model == nil
        if popoverJustOpened {
            popoverJustOpened = false
            layoutSubtreeIfNeeded()
            reportFrames()
        }
        DispatchQueue.main.async { [weak self] in self?.reportFrames() }
    }
    private var popoverJustOpened = false

    public override func setFrameSize(_ s: NSSize) {
        super.setFrameSize(s)
        reportViewport()
    }

    public override func viewDidChangeBackingProperties() {
        super.viewDidChangeBackingProperties()
        reportViewport()
    }

    public override func viewDidChangeEffectiveAppearance() {
        super.viewDidChangeEffectiveAppearance()
        let dark = effectiveAppearance.bestMatch(from: [.darkAqua, .aqua]) == .darkAqua
        sink?.dispatch(Intents.appearance(dark: dark))
    }

    public func reportViewport() {
        let m = renderer.metrics
        sink?.viewport(window: windowId, w: Double(bounds.width), h: Double(bounds.height), cellW: Double(m.cellW),
                       cellH: Double(m.cellH), scale: Double(window?.backingScaleFactor ?? 2))
    }

    // MARK: element frames (§14)

    /// Every visible element's rect in window coordinates (top-left origin, points). Drawing must have
    /// happened at least once for chrome views (they compute element rects while drawing).
    public func collectFrames() -> [(String, Rect)] {
        var out: [(String, Rect)] = []
        out.append(("window:\(windowId)", Rect(bounds)))
        if let w = win {
            out.append(("panes", w.pane_area))
            // a herdr layout places the panes itself: report where it drew them (ctl find / click --el hit the
            // drawn pane, not mmux's hidden layout); a pane the layout doesn't show gets an empty frame
            let hosted = herdrCanvas.flatMap { c in c.active ? c.hostedFrames(in: self) : nil }
            for p in w.panes {
                if let hosted {
                    let pid = p.id.split(separator: "/").last.map(String.init) ?? p.id
                    out.append((p.id, Rect(hosted[pid] ?? .zero)))
                    continue
                }
                out.append((p.id, p.rect))
                if let v = panes[p.id] { for (id, r) in v.elements { out.append((id, Rect(convert(r, from: v)))) } }
            }
            for h in w.handles { out.append((h.elementId, h.rect)) }
        }
        for v in allChrome where !v.isHidden && v !== ghost {
            // draw a changed view now (offscreen there is no display pass between ctl commands; displayIfNeeded
            // is a no-op without a window), so frames never carry the previous layout (QA-r2 N1)
            if v.needsDisplay || (v === hook && hook.stale) || (v === pair && pair.stale) || (v.elements.isEmpty && (v === palette || v === picker || v === whichKey || v === connect)) { v.display() }
            for (id, r) in v.elements { out.append((id, Rect(convert(r, from: v)))) }
            if v === inspector { for (id, r) in inspector.contentElements(fresh: true) { out.append((id, Rect(convert(r, from: v)))) } }
        }
        return out
    }

    public func reportFrames() {
        guard model != nil else { return }
        let f = collectFrames()
        let dict = Dictionary(f, uniquingKeysWith: { _, b in b })
        if dict != lastReportedFrames {
            lastReportedFrames = dict
            sink?.frames(window: windowId, f)
        }
    }

    /// Topmost element id at a window point (a hint for core's hit test).
    public func element(at p: CGPoint) -> String? {
        // QA-r2 N1: an open popover owns every point inside it. Smallest-rect-wins across layers let a pane header
        // element under the palette beat the palette row, so a row click ran on the pane and left the palette open.
        for v in [hook, consent, connect, palette, picker, whichKey, pair] as [ChromeView] where !v.isHidden {   // f37: + consent; + hook; + pair (under the palette)
            if v.needsDisplay || v.elements.isEmpty || (v === hook && hook.stale) || (v === pair && pair.stale) { v.display() }   // element rects come from draw: never hit-test a stale layout
            let q = convert(p, to: v)
            guard let panel = v.elements.first, panel.1.contains(q) else { continue }
            let inner = v.elements.dropFirst().filter { $0.1.contains(q) }.min { $0.1.width * $0.1.height < $1.1.width * $1.1.height }
            return inner?.0 ?? panel.0
        }
        let f = collectFrames()
        // later entries are drawn on top; prefer the smallest rect among the topmost layer
        var best: (String, Double)?
        for (id, r) in f.reversed() where r.cg.contains(p) && !id.hasPrefix("window:") {
            let area = r.w * r.h
            if best == nil || area < best!.1 { best = (id, area) }
        }
        return best?.0
    }

    // MARK: input → core (raw)

    static func mods(_ f: NSEvent.ModifierFlags) -> ModsMask {
        var m: ModsMask = []
        if f.contains(.control) { m.insert(.ctrl) }
        if f.contains(.option) { m.insert(.alt) }
        if f.contains(.shift) { m.insert(.shift) }
        if f.contains(.command) { m.insert(.cmd) }
        return m
    }

    func sendKey(_ e: NSEvent, release: Bool) {
        let k = RawKey(keycode: e.keyCode, chars: e.charactersIgnoringModifiers ?? "", text: e.characters,
                       mods: RootView.mods(e.modifierFlags), isRepeat: e.isARepeat, isRelease: release,
                       synthetic: RootView.synthesizing)
        // a focused web pane: what core passes through is the page's (WebPane.swift)
        if sink?.key(k) == .passthrough { _ = deliverToWebPane(e) }
    }

    /// Web panes: points inside the focused web pane's page go to its web view, points inside the inspector's app
    /// panel to its page (WebPane.swift); the rest here.
    public override func hitTest(_ point: NSPoint) -> NSView? {
        webPaneHit(point) ?? inspectorWebHit(point) ?? super.hitTest(point)
    }

    // Native text inputs (ffi-api.md §KeyEvent): the palette field and the connect-sheet prompt are
    // Swift controls. Text editing stays here; their text goes to core via intents; other keys
    // (arrows, return, esc, chords) still go to core.key_event.
    public private(set) var paletteText = ""
    public private(set) var connectText = ""

    enum Field { case palette, connect }
    var activeField: Field? {
        if model?.connect?.prompt != nil { return .connect }
        if model?.palette != nil { return .palette }
        return nil
    }

    func syncFields(old: ViewModelUI?, new vm: ViewModelUI) {
        if let p = vm.palette {
            if old?.palette == nil || p.query != paletteText { paletteText = p.query }
        } else { paletteText = "" }
        if vm.connect?.prompt == nil || old?.connect?.prompt != vm.connect?.prompt { connectText = "" }
        connect.input = connectText
    }

    /// Returns true when the key was a text edit for the active field.
    func editText(_ e: NSEvent) -> Bool {
        guard let f = activeField else { return false }
        let m = RootView.mods(e.modifierFlags)
        if m.contains(.ctrl) || m.contains(.cmd) { return false }
        var text = f == .palette ? paletteText : connectText
        switch e.keyCode {
        case 51: // delete
            guard !text.isEmpty else { return f == .connect }
            text.removeLast()
        case 36, 76: // return
            if f == .connect { sink?.dispatch(Intents.connectSubmit(connectText)); return true }
            return false
        case 53: // esc
            if f == .connect { sink?.dispatch(Intents.connectCancel); return true }
            return false
        default:
            guard let c = e.characters, !c.isEmpty, c.unicodeScalars.allSatisfy({ $0.value >= 0x20 && $0.value != 0x7f && !(0xF700...0xF8FF).contains($0.value) })
            else { return false }
            if f == .connect, let n = otpLength, text.count >= n { return true }
            // OTP boxes take digits only
            if f == .connect, otpLength != nil, !c.allSatisfy(\.isNumber) { return true }
            text += c
        }
        if f == .palette {
            paletteText = text
            sink?.dispatch(Intents.paletteQuery(text))
        } else {
            connectText = text
            connect.input = text
        }
        return true
    }

    /// Digit boxes shown by the connect sheet (core's code_len, else 6 when the prompt asks for a code).
    var otpLength: Int? {
        guard let m = model?.connect else { return nil }
        return m.digits ?? m.code_len ?? (!m.secret && (m.prompt ?? "").lowercased().contains("code") ? 6 : nil)
    }

    // MARK: native text-field focus → core (text_field_focus)

    /// The Swift text field that owns plain keys right now: a plugin form field or the connect-sheet code.
    var focusedFieldId: String? {
        if model?.connect?.prompt != nil { return "sheet.connect.otp" }
        if herdrCanvas?.keysToHerdr == true { return "herdr.input" }   // h14: a focused herdr input
        // any focused form control (text or choice) owns plain keys → core gets text_field_focus (QA-r2 N5)
        if let key = inspector.content.formFocus,
           let f = model?.inspector.content?.pmodel?.body.fields?.first(where: { $0.key == key }) { return f.id }
        return nil
    }
    private(set) var sentFieldFocus: String?
    func syncTextFieldFocus() {
        let id = focusedFieldId
        guard id != sentFieldFocus else { return }
        sentFieldFocus = id
        sink?.dispatch(Intents.textFieldFocus(id))
    }

    // MARK: X4 plugin form (Swift-owned controls; values go to core with the submit)

    var form: InspectorContentView { inspector.content }

    func submitForm() {
        guard let pm = model?.inspector.content?.pmodel, let sid = pm.body.submit, let n = PluginVM.actionIndex(sid) else { return }
        // QA-r2 N7: an empty required field is never submitted silently — mark it and put the cursor there
        let missing = (pm.body.fields ?? []).filter { $0.required == true && form.formValue($0).display.trimmingCharacters(in: .whitespaces).isEmpty }
        form.formErrors = Set(missing.map(\.key))
        if let first = missing.first { form.formFocus = first.key; syncTextFieldFocus(); return }
        sink?.dispatch(Intents.pluginAction(n, values: form.formSubmitValues()))
        form.clearSavedForm()
        form.formFocus = nil
        syncTextFieldFocus()
    }

    func pluginClick(_ id: String?) {
        defer { syncTextFieldFocus() }
        guard let pm = model?.inspector.content?.pmodel, pm.body.kind == "form" else { form.formFocus = nil; return }
        if id == InspectorContentView.formSubmitId || (id != nil && id == pm.body.submit) { submitForm(); return }
        // segmented number control: `plugin.field:<k>=<n>`
        if let id, let eq = id.lastIndex(of: "="), let n = Int(id[id.index(after: eq)...]),
           let fld = pm.body.fields?.first(where: { $0.id == String(id[..<eq]) }) {
            // QA-r2 N5: a choice control keeps the keyboard in the form (focus on it, never back to the pane)
            form.formValues[fld.key] = .number(Double(n)); form.formFocus = fld.key; return
        }
        guard let id, let fld = pm.body.fields?.first(where: { $0.id == id }) else { form.formFocus = nil; return }
        switch fld.input {
        case "checkbox":
            let on: Bool = { if case .bool(true) = form.formValue(fld) { return true }; return false }()
            form.formValues[fld.key] = .bool(!on); form.formFocus = fld.key
        case "select":
            let opts = fld.options ?? []
            guard !opts.isEmpty else { return }
            let cur = opts.firstIndex { $0.value == form.formValue(fld) } ?? -1
            form.formValues[fld.key] = opts[(cur + 1) % opts.count].value ?? .null; form.formFocus = fld.key
        default:
            form.formFocus = fld.key
        }
    }

    /// Text editing in the focused plugin form field. Returns true when handled.
    func editForm(_ e: NSEvent) -> Bool {
        guard let key = form.formFocus, let pm = model?.inspector.content?.pmodel,
              let fld = pm.body.fields?.first(where: { $0.key == key }) else { return false }
        let m = RootView.mods(e.modifierFlags)
        if m.contains(.ctrl) || m.contains(.cmd) { return false }
        var text = form.formValue(fld).display
        let isChoice = fld.input == "checkbox" || fld.input == "select" || InspectorContentView.segments(fld) != nil
        if isChoice && ![48, 53, 36, 76].contains(e.keyCode) {
            // a focused choice control: space / ←→ / digits change it; other keys are swallowed (never the pane)
            let c = e.charactersIgnoringModifiers ?? ""
            if let opts = InspectorContentView.segments(fld) {
                let cur = Double(text).map { Int($0) } ?? opts[0]
                var next = cur
                if let d = Int(c), opts.contains(d) { next = d }
                else if e.keyCode == 123 { next = max(opts.first!, cur - 1) }
                else if e.keyCode == 124 || c == " " { next = c == " " && cur == opts.last! ? opts.first! : min(opts.last!, cur + 1) }
                form.formValues[fld.key] = .number(Double(next))
            } else if c == " " || e.keyCode == 123 || e.keyCode == 124 {
                pluginClick(fld.id)
            }
            return true
        }
        // QA-r3 N19: native-style editing at a caret; ⌘A (performKeyEquivalent) selects the whole value
        var chars = Array(text)
        var caret = min(form.formCaret ?? chars.count, chars.count)
        let all = form.formSelectAll
        func replaceAll(_ with: String) { chars = Array(with); caret = chars.count }
        switch e.keyCode {
        case 51:   // ⌫
            if all { replaceAll("") }
            else if m.contains(.alt) { var k = caret; while k > 0 && chars[k - 1] == " " { k -= 1 }; while k > 0 && chars[k - 1] != " " { k -= 1 }; chars.removeSubrange(k..<caret); caret = k }
            else if caret > 0 { chars.remove(at: caret - 1); caret -= 1 }
        case 117:  // ⌦
            if all { replaceAll("") } else if caret < chars.count { chars.remove(at: caret) }
        case 123: caret = all ? 0 : max(0, caret - 1)                     // ←
        case 124: caret = all ? chars.count : min(chars.count, caret + 1) // →
        case 115, 126: caret = 0                                          // Home / ↑
        case 119, 125: caret = chars.count                                // End / ↓
        case 36, 76:
            if fld.multiline == true { if all { replaceAll("") }; chars.insert("\n", at: caret); caret += 1 } else { submitForm(); return true }
        case 48:
            // Tab / ⇧Tab: next / previous field, choice controls included (stays in the form; ⏎ then submits)
            let texts = pm.body.fields ?? []
            if let i = texts.firstIndex(where: { $0.key == key }), texts.count > 1 {
                let d = m.contains(.shift) ? texts.count - 1 : 1
                form.formFocus = texts[(i + d) % texts.count].key
            }
            syncTextFieldFocus(); return true
        case 53: form.formFocus = nil; syncTextFieldFocus(); return true
        default:
            guard let c = e.characters, !c.isEmpty,
                  c.unicodeScalars.allSatisfy({ $0.value >= 0x20 && $0.value != 0x7f && !(0xF700...0xF8FF).contains($0.value) })
            else { return true }
            if fld.input == "number", !c.allSatisfy({ $0.isNumber || $0 == "." || $0 == "-" }) { return true }
            if all { replaceAll("") }
            chars.insert(contentsOf: c, at: caret); caret += c.count
        }
        text = String(chars)
        form.formSelectAll = false
        form.formCaret = caret == text.count ? nil : caret
        form.formValues[fld.key] = .string(text)
        return true
    }

    /// ⌘A / ⌘← / ⌘→ / ⌘⌫ / ⌘V in a focused plugin text field (QA-r3 N19). Other ⌘ keys go to core as before.
    func editFormCommand(_ e: NSEvent) -> Bool {
        guard let key = form.formFocus, let fld = model?.inspector.content?.pmodel?.body.fields?.first(where: { $0.key == key }),
              !(fld.input == "checkbox" || fld.input == "select" || InspectorContentView.segments(fld) != nil) else { return false }
        let m = RootView.mods(e.modifierFlags)
        guard m.contains(.cmd), !m.contains(.ctrl) else { return false }
        let text = form.formValue(fld).display
        switch (e.charactersIgnoringModifiers ?? "").lowercased() {
        case "a": form.formSelectAll = true; return true
        case "v":
            guard let p = NSPasteboard.general.string(forType: .string) else { return true }
            var chars = form.formSelectAll ? [] : Array(text)
            let caret = form.formSelectAll ? 0 : min(form.formCaret ?? chars.count, chars.count)
            let ins = fld.multiline == true ? p : p.replacingOccurrences(of: "\n", with: " ")
            chars.insert(contentsOf: ins, at: caret)
            form.formValues[fld.key] = .string(String(chars)); form.formSelectAll = false
            form.formCaret = caret + ins.count == chars.count ? nil : caret + ins.count
            return true
        case "c":
            NSPasteboard.general.clearContents(); NSPasteboard.general.setString(text, forType: .string); return true
        default: break
        }
        switch e.keyCode {
        case 123: form.formSelectAll = false; form.formCaret = 0; return true
        case 124: form.formSelectAll = false; form.formCaret = nil; return true
        case 51:
            // ⌘⌫: delete to the start of the line (or everything when selected)
            let caret = min(form.formCaret ?? text.count, text.count)
            let rest = form.formSelectAll ? "" : String(text.dropFirst(caret))
            form.formValues[fld.key] = .string(rest)
            form.formSelectAll = false
            form.formCaret = rest.isEmpty ? nil : 0
            return true
        default: return false
        }
    }

    public override func keyDown(with e: NSEvent) {
        if webKeyCameBack(e) { return }   // a web page's unused key on its way up the responder chain (WebPane.swift)
        if HookSheet.key(e, overlay: hook, sink: sink) { return }   // hooks: modal (Esc / Return → `hooks press`)
        if PairSheet.key(e, overlay: pair, paletteOpen: model?.palette != nil, sink: sink) { return }   // pair: modal (Esc → `pair-phone close`)
        if ConsentSheet.key(e, overlay: consent, sink: sink) { return }   // f37: the consent sheet is modal (Esc = Cancel)
        if editText(e) { return }
        if activeField == nil, herdrCanvas?.key(e) == true { return }   // a focused herdr input
        // ⌘-edits also arrive here (ctl-synthesized keys go through NSWindow.sendEvent, not performKeyEquivalent)
        if activeField == nil, editFormCommand(e) { return }
        if activeField == nil, editForm(e) { return }
        if activeField == nil, AgentsView.key(e, model: model, sink: sink) { return }   // a11: ↑/↓/Enter in the Agents tab
        if activeField == nil, AppsView.key(e, model: model, sink: sink) { return }   // f35: ↑/↓/⏎/r/l in the Apps tab
        if pasteIntoField(e) { return }
        if pasteFiles(e) { return }
        sendKey(e, release: false)
    }

    /// ⌘V in the main view (CONTRACTS §11). An image or files on the pasteboard (p08): upload them to the
    /// focused pane's machine and type the paths (PasteBridge → core `mmux_paste`). Text only (p10): type the
    /// text into the focused pane (core `paste`: bracketed when the pane turned on mode 2004). Core's keymap
    /// ignores ⌘V, so before p10 a text ⌘V did nothing. Nothing to paste → false (the key goes to core).
    func pasteFiles(_ e: NSEvent) -> Bool {
        guard activeField == nil, model?.palette == nil, model?.picker == nil, model?.connect == nil,
              RootView.mods(e.modifierFlags) == .cmd, (e.charactersIgnoringModifiers ?? "").lowercased() == "v" else { return false }
        return RootView.pasteboard(.general, sink: sink)
    }

    /// ⌘V's pasteboard: files/images → PasteBridge; else its text → `sink.paste`. False when it has neither.
    static func pasteboard(_ pb: NSPasteboard, sink: CoreSink?) -> Bool {
        if PasteBridge.paste(pb, pane: nil) { return true }
        guard let t = pb.string(forType: .string), !t.isEmpty, let sink else { return false }
        sink.paste(t)
        return true
    }
    public override func keyUp(with e: NSEvent) { if webKeyCameBack(e) { return }; if !consent.isHidden || !hook.isHidden || (!pair.isHidden && model?.palette == nil) { return }; sendKey(e, release: true) }   // f37: modal sheet
    /// A real wheel / trackpad scroll. Every child view is hit-transparent, so without this the event fell off the
    /// responder chain: the inspector (a long Agents list) and the panes' scrollback never scrolled.
    public override func scrollWheel(with e: NSEvent) { scrollWheelSynth(e, at: point(e), synthetic: RootView.synthesizing) }
    public override func flagsChanged(with e: NSEvent) {
        let k = RawKey(keycode: e.keyCode, chars: "", text: nil, mods: RootView.mods(e.modifierFlags),
                       isRelease: RootView.mods(e.modifierFlags).isEmpty, synthetic: RootView.synthesizing)
        sink?.key(k)
    }
    /// Every key goes to core first — including ⌘-keys (§13 "nothing is hardcoded in Swift").
    public override func performKeyEquivalent(with e: NSEvent) -> Bool {
        guard window?.firstResponder === self, e.type == .keyDown else { return false }
        if HookSheet.key(e, overlay: hook, sink: sink) { return true }   // hooks
        if PairSheet.key(e, overlay: pair, paletteOpen: model?.palette != nil, sink: sink) { return true }   // pair a phone
        if ConsentSheet.key(e, overlay: consent, sink: sink) { return true }   // f37
        if activeField == nil, herdrCanvas?.key(e) == true { return true }
        if activeField == nil, editFormCommand(e) { return true }
        // arrows carry the function-key flag, so AppKit offers them here before keyDown: the Agents tab's ↑/↓
        // must be taken here or core gets them and the selection never moves (real keyboard, os-e2e part 5)
        if activeField == nil, AgentsView.key(e, model: model, sink: sink) { return true }
        if activeField == nil, AppsView.key(e, model: model, sink: sink) { return true }   // f35
        if pasteIntoField(e) { return true }
        if pasteFiles(e) { return true }
        sendKey(e, release: false)
        return true
    }

    /// ⌘V while the palette, the resource picker or the connect sheet's code field is open: the pasteboard's
    /// text goes into that field (one line; the code field keeps its digits), never to the pane. An image or
    /// files only: nothing happens (no upload into a pane the user can't see).
    func pasteIntoField(_ e: NSEvent) -> Bool {
        guard RootView.mods(e.modifierFlags) == .cmd, (e.charactersIgnoringModifiers ?? "").lowercased() == "v" else { return false }
        let open = activeField != nil || model?.picker != nil || model?.connect != nil
        guard open else { return false }
        let raw = NSPasteboard.general.string(forType: .string) ?? ""
        let line = raw.components(separatedBy: .newlines).map { $0.trimmingCharacters(in: .whitespaces) }.filter { !$0.isEmpty }.joined(separator: " ")
        switch activeField {
        case .palette:
            guard !line.isEmpty else { return true }
            paletteText += line
            sink?.dispatch(Intents.paletteQuery(paletteText))
        case .connect:
            var t = connectText
            if let n = otpLength {
                t += line.filter(\.isNumber)
                t = String(t.prefix(n))
            } else {
                t += line
            }
            connectText = t
            connect.input = t
            connect.needsDisplay = true
        case nil:
            guard let p = model?.picker else { return true }   // a connect sheet without a prompt: swallow
            if !line.isEmpty { sink?.dispatch(Intents.pickerQuery(p.query + line)) }
        }
        return true
    }

    func point(_ e: NSEvent) -> CGPoint { convert(e.locationInWindow, from: nil) }

    func sendMouse(_ e: NSEvent, _ kind: RawMouseKind, button: Int32, element hint: String? = nil) {
        let p = point(e)
        var m = RawMouse(window: windowId, x: Double(p.x), y: Double(p.y), kind: kind, button: button,
                         mods: RootView.mods(e.modifierFlags), clickCount: UInt8(clamping: max(1, kind == .scroll || kind == .move ? 1 : e.clickCount)),
                         synthetic: RootView.synthesizing, element: hint ?? element(at: p))
        if kind == .scroll {
            m.dx = Double(e.scrollingDeltaX); m.dy = Double(e.scrollingDeltaY); m.precise = e.hasPreciseScrollingDeltas
        }
        sink?.mouse(m)
    }

    public override func mouseDown(with e: NSEvent) {
        window?.makeFirstResponder(self)
        let p = point(e)
        if !hook.isHidden, !hook.allows(element(at: p)) { return }   // hooks: modal; only its buttons
        if !pair.isHidden, model?.palette == nil, !pair.allows(element(at: p)) { return }   // pair: modal; only its controls
        if !consent.isHidden, !consent.allows(element(at: p)) { return }   // f37: modal; a disabled Approve does nothing
        // connect-sheet buttons are Swift controls
        if ProcessInfo.processInfo.environment["MMUX_DEBUG_INPUT"] != nil { fputs("mouseDown \(p) el=\(element(at: p) ?? "-")\n", stderr) }
        if model?.connect != nil, let id = element(at: p) {
            if id == "sheet.connect.submit" { sink?.dispatch(Intents.connectSubmit(connectText)) }
            if id == "sheet.connect.cancel" { sink?.dispatch(Intents.connectCancel) }
            if id == "sheet.connect.remember", let on = model?.connect?.remember { sink?.dispatch(Intents.connectRemember(!on)) }
        }
        let hit = element(at: p)
        // popovers dismiss on a click outside them (the click itself is consumed)
        if model?.palette != nil, !(hit?.hasPrefix("palette") ?? false) {
            sink?.dispatch(Intents.paletteClose); return
        }
        if model?.picker != nil, !(hit?.hasPrefix("picker") ?? false) {
            sink?.dispatch(Intents.pickerClose); return
        }
        pluginClick(hit)
        if RelayView.click(hit, model: model?.inspector.content?.relay) { inspector.content.needsDisplay = true }   // bead 16: copy a denial's allow command
        AgentsView.click(hit, model: model?.inspector.content?.agents, sink: sink)   // a11: an Agents row focuses its pane
        let appsHit = AppsView.click(hit, model: model?.inspector.content?.apps, sink: sink)   // f35: harness/apps §12 (inline confirm swaps the id core sees)
        // the form submit is Swift's (it carries the values): tell core the hit so it doesn't run it again bare
        let isSubmit = hit != nil && hit == model?.inspector.content?.pmodel?.body.submit
            && model?.inspector.content?.pmodel?.body.kind == "form"
        // a click on an unfocused web pane's page: core focuses the pane (sendMouse), then the page gets the click
        // too, so a button works on the first click (a page is buttons, not a shell: a click that only focused it
        // was lost). Down and up at once, as ctl clicks do (EventSynth, GH #8): once the pane has the focus the
        // web view owns the mouse and this view never sees the matching mouse-up. Looked up before core runs (core
        // focuses the pane at once). In-process ctl clicks do this themselves (EventSynth.sending); `ctl --os`
        // clicks are real window-server events like a hand's, and take this path.
        let page = EventSynth.sending ? nil : webPage(at: convert(e.locationInWindow, from: nil))
        sendMouse(e, .down, button: 1, element: isSubmit ? InspectorContentView.formSubmitId : appsHit)   // f35: appsHit
        if ProcessInfo.processInfo.environment["MMUX_DEBUG_INPUT"] != nil {
            fputs("mouseDown page=\(page.map { "\($0.local) focused=\($0.focused)" } ?? "-")\n", stderr)
        }
        if let pg = page, !pg.focused {
            let n = max(1, e.clickCount)
            pg.view.pageMouse(.mouseMoved, at: pg.local, flags: e.modifierFlags, count: 0)
            pg.view.pageMouse(.leftMouseDown, at: pg.local, flags: e.modifierFlags, count: n)
            pg.view.pageMouse(.leftMouseUp, at: pg.local, flags: e.modifierFlags, count: n)
        }
    }
    // Selection is core-owned (PaneFrame.selection): raw drags (with shift for mouse-reporting apps) go to core.
    public override func mouseUp(with e: NSEvent) { sendMouse(e, .up, button: 1) }

    // Focus follows mouse (`ui.focus_follows_mouse`, core decides): tell core only when the pointer
    // enters a pane other than the focused one, not on every move.
    var hoverPane: String?
    var hoverTracking: NSTrackingArea?
    public override func updateTrackingAreas() {
        super.updateTrackingAreas()
        if let a = hoverTracking { removeTrackingArea(a) }
        let a = NSTrackingArea(rect: .zero, options: [.mouseMoved, .activeInKeyWindow, .inVisibleRect], owner: self, userInfo: nil)
        addTrackingArea(a)
        hoverTracking = a
    }
    public override func mouseMoved(with e: NSEvent) {
        guard let w = win, model?.palette == nil, model?.picker == nil, model?.connect == nil, consent.isHidden, hook.isHidden, pair.isHidden else { return }   // f37: + consent; + hook; + pair
        let p = point(e)
        let over = w.panes.first { $0.rect.cg.contains(p) }
        guard over?.id != hoverPane else { return }
        hoverPane = over?.id
        if let o = over, !o.focused { sendMouse(e, .move, button: 0) }
    }
    public override func mouseDragged(with e: NSEvent) { sendMouse(e, .drag, button: 1) }

    // MARK: pulse (running sessions, active connect step). Respects reduced motion.

    func updatePulse() {
        let footWorking = model?.sidebar.foot?.agents?.contains { $0.state == "working" } ?? false   // GH #28: the footer's glyphs pulse too
        let wants = !offscreen && !reduceMotion && ((model?.sidebar.sessions.contains { $0.pulse || ($0.agents?.working ?? 0) > 0 } ?? false) || footWorking || model?.connect != nil || model?.hook?.state == "running")
        if wants && pulseTimer == nil {
            pulseStart = Date()
            pulseTimer = Timer.scheduledTimer(withTimeInterval: 1.0 / 20, repeats: true) { [weak self] _ in
                guard let self else { return }
                let ph = Date().timeIntervalSince(self.pulseStart).truncatingRemainder(dividingBy: 1.6) / 1.6
                let v = CGFloat(0.5 - 0.5 * cos(ph * 2 * .pi))   // 0 → 1 → 0 (mocks: 50% { opacity: .35 })
                self.sidebar.pulse = v
                self.connect.pulse = v
                self.hook.pulse = v
            }
        } else if !wants {
            pulseTimer?.invalidate(); pulseTimer = nil
            sidebar.pulse = 0; connect.pulse = 0
        }
    }
}

/// Background of the pane area: 1px gaps between panes show the `line` colour.
final class PaneAreaView: ChromeView {
    var handles: [HandleModel] = []
    var empty: EmptyStateModel? { didSet { if oldValue != empty { needsDisplay = true } } }
    override func draw(_ dirty: NSRect) {
        Draw.fill(bounds, theme["term"])
        guard let e = empty else { Draw.fill(bounds, theme["line"]); elements = []; return }
        elements = [("panes.empty", Draw.emptyState(e, in: bounds, theme: theme))]
    }
    // panes are subviews; the root receives events
}

/// Workspace tabs (only when core gives the tab bar a height).
final class TabBarView: ChromeView {
    var tabs: [TabModel] = [] { didSet { if oldValue != tabs { needsDisplay = true } } }
    override func draw(_ dirty: NSRect) {
        let t = theme
        Draw.fill(bounds, t["term"])
        Draw.fill(CGRect(x: 0, y: bounds.height - 1, width: bounds.width, height: 1), t["line"])
        var x: CGFloat = 12
        var els: [(String, CGRect)] = [("tabs", bounds)]
        for tab in tabs {
            let f = UITheme.sans(12)
            let w = Draw.width(tab.name, f) + 20
            let r = CGRect(x: x, y: 0, width: w, height: bounds.height - 1)
            Draw.text(tab.name, x: x + 10, midY: r.midY, font: f, color: tab.active ? t["fg"] : t["muted"])
            if tab.active { Draw.fill(CGRect(x: x + 10, y: bounds.height - 2, width: w - 20, height: 2), t["fg"], radius: 1) }
            els.append((tab.id, r))
            x += w
        }
        elements = els
    }
}
