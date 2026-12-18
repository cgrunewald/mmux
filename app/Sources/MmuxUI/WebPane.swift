// Web panes (docs/apps.md §8): a fleet-app web panel as a tile in the pane layout, next to terminals.
//
//   core PaneView.web {app, panel, entry} ─► PaneView hosts one WebPanelView under its header (term area)
//      same WebPanelView as the inspector's: scheme handler, content rules, non-persistent store, bridge
//      injection; the bridge's panel id is the pane's own `app/panel` from core, never the page's
//   focus: core focuses the web pane (click, `focus left|right|…`) ─► RootView.syncWebFocus makes its
//      KeyedWebView first responder; any other focus (another pane, palette, sheet, inspector) takes it back
//   keys: KeyedWebView.keyDown/keyUp/performKeyEquivalent ─► RootView.routeWebKey ─► core key_event
//      consumed / pending (⌃S prefix, global bindings) ─► mmux; passthrough (no binding) ─► the page
//   inspector panels: RootView.hitTest gives points inside the inspector's app panel to its page (inspectorWebHit);
//      a field clicked there keeps the keyboard until a click elsewhere (syncWebFocus leaves it alone)
//   mouse: RootView.hitTest gives points inside the focused web pane's web view to it; a click on an
//      unfocused web pane goes to core first (focuses it), then to the page too (RootView.mouseDown/Up:
//      a button works on the first click)
//   close: the pane leaves the layout ─► RootView.syncPanes ─► WebPanelView.close() (pending promises reject)
//   offscreen shots: prepareWebPaneSnapshots ─► WebPanelView.prepareSnapshot for each web pane
//   GH #8 ctl (EventSynth): `ctl click` at a web pane's page: an unfocused pane's click goes to the root view first
//      (core focuses it, as before), then the page gets the click itself (KeyedWebView.pageMouse: real NSEvents for
//      the web view's own window, so offscreen hosts work too; left button only, a right click would open
//      WebKit's modal context menu). `ctl keys` / `ctl type` on a focused web pane: core sends each key here
//      (ctl.rs) and KeyedWebView.keyDown runs it like a real key (core first, bindings win; passthrough → page)
//   GH #7 frames: WebPanel.swift (occlusion detection off, frameScript, pageVisible / syncVisibility)
//
// Several live web views at once are fine (inspector + panes, several windows): each is its own sandboxed
// WKWebView; bridge replies go to the view that sent the call id, events to every view of that panel.
// Core mounts a panel at most once per tab (GH #27: several session tabs may each have one), and in a workspace
// it is an inspector tab or pane(s), not both.
import AppKit
import WebKit

/// The web view of a WebPanelView. In a web pane its keys go to core first (bindings win), the rest to the page.
final class KeyedWebView: WKWebView {
    weak var owner: WebPanelView?
    /// The keyDown that performKeyEquivalent already routed (AppKit offers the same event to keyDown next).
    private var routed: (TimeInterval, UInt16)?
    /// Key events handed to WebKit (the last few). WebKit sends a key the page did not use back through
    /// NSApp.sendEvent and up the responder chain to RootView. Core has already passed it through, so it ends
    /// there: RootView used to give it to core again and back to the page (deliverToWebPane), WebKit sent it up
    /// again, and so on until the stack overflowed (a typed `@` with no field focused crashed the app).
    private var toPage: [(TimeInterval, UInt16, NSEvent.EventType)] = []

    /// True for a key event this view already handed to WebKit (WebKit is returning it unused).
    func cameBack(_ e: NSEvent) -> Bool {
        toPage.contains { $0.0 == e.timestamp && $0.1 == e.keyCode && $0.2 == e.type }
    }

    private func toWebKit(_ e: NSEvent) {
        toPage.append((e.timestamp, e.keyCode, e.type))
        if toPage.count > 8 { toPage.removeFirst() }
        if e.type == .keyUp { super.keyUp(with: e) } else { super.keyDown(with: e) }
    }

    /// In a web pane (not the inspector): its keys are routed through core.
    private var root: RootView? {
        guard let o = owner, o.superview is PaneView else { return nil }
        var v: NSView? = o
        while let q = v, !(q is RootView) { v = q.superview }
        return v as? RootView
    }

    private func route(_ e: NSEvent, release: Bool) -> Bool {
        guard let r = root else { return false }
        return r.routeWebKey(e, release: release)
    }

    override func performKeyEquivalent(with e: NSEvent) -> Bool {
        guard e.type == .keyDown, window?.firstResponder === self, root != nil, !cameBack(e) else { return super.performKeyEquivalent(with: e) }
        routed = (e.timestamp, e.keyCode)
        if route(e, release: false) { return true }
        if edit(e) { routed = nil; return true }
        return super.performKeyEquivalent(with: e)
    }

    /// The standard edit chords core passed through (no binding): mmux has no Edit menu, so nothing would turn
    /// ⌘V into `paste:` and the page's field never got the pasteboard (os-e2e part 9). Same for ⌘C/⌘X/⌘A/⌘Z/⇧⌘Z.
    static func editAction(_ e: NSEvent) -> Selector? {
        let m = e.modifierFlags.intersection([.command, .shift, .option, .control])
        switch (m, (e.charactersIgnoringModifiers ?? "").lowercased()) {
        case (.command, "v"): return #selector(NSText.paste(_:))
        case (.command, "c"): return #selector(NSText.copy(_:))
        case (.command, "x"): return #selector(NSText.cut(_:))
        case (.command, "a"): return #selector(NSText.selectAll(_:))
        case (.command, "z"): return Selector(("undo:"))
        case ([.command, .shift], "z"): return Selector(("redo:"))
        default: return nil
        }
    }

    /// Performs an edit chord on the page (true) through the responder chain from this web view.
    private func edit(_ e: NSEvent) -> Bool {
        guard let sel = Self.editAction(e) else { return false }
        // WebKit ignores a `paste:` that did not come from its own Edit menu item (paste access): the pasteboard's
        // text goes in as typed text instead (an `input` event like typing); anything else tries `paste:`.
        if sel == #selector(NSText.paste(_:)), let t = NSPasteboard.general.string(forType: .string), !t.isEmpty {
            insertText(t)
            return true
        }
        return NSApp.sendAction(sel, to: nil, from: self) || tryToPerform(sel, with: self)
    }

    override func keyDown(with e: NSEvent) {
        // WebKit re-sending a key the page did not use: let it finish (it passes the key up, where it stops)
        if cameBack(e) { super.keyDown(with: e); return }
        if let r = routed, r.0 == e.timestamp, r.1 == e.keyCode {
            routed = nil
            toWebKit(e)   // core already passed it through in performKeyEquivalent
            return
        }
        if route(e, release: false) { return }
        // the window hands ⌘-keys straight to keyDown (no key-equivalent pass): edit chords are done here too
        if edit(e) { return }
        toWebKit(e)
    }

    override func keyUp(with e: NSEvent) {
        if cameBack(e) { super.keyUp(with: e); return }
        if route(e, release: true) { return }
        toWebKit(e)
    }

    /// A key core passed through while the root view had the keyboard (ctl-synthesized keys): the page gets it.
    func deliver(_ e: NSEvent) {
        if e.type == .keyDown, edit(e) { return }
        toWebKit(e)
    }

    /// GH #8: a ctl key for the focused web pane, run as a real key typed into this view (first responder of
    /// its own window, core first through keyDown / keyUp). `e` is built for this view's window.
    func ctlKey(_ e: NSEvent) {
        if let w = window, w.firstResponder !== self { w.makeFirstResponder(self) }
        if e.type == .keyUp { keyUp(with: e) } else { keyDown(with: e) }
    }

    /// GH #8: a ctl mouse event for the page at `local` (the owning WebPanelView's flipped coordinates), as an
    /// NSEvent of this view's own window (the shared host window offscreen). Core is not asked: the caller sent
    /// the click to the root view first when the pane needed focusing.
    func pageMouse(_ type: NSEvent.EventType, at local: CGPoint, flags: NSEvent.ModifierFlags, count: Int) {
        guard let w = window else { return }
        let inView = NSPoint(x: local.x, y: isFlipped ? local.y : bounds.height - local.y)
        let p = convert(inView, to: nil)
        guard let e = NSEvent.mouseEvent(with: type, location: p, modifierFlags: flags, timestamp: ProcessInfo.processInfo.systemUptime,
                                         windowNumber: w.windowNumber, context: nil, eventNumber: EventSynth.nextEventNumber(), clickCount: count,
                                         pressure: type == .leftMouseDown ? 1 : 0) else { return }
        switch type {
        case .mouseMoved: super.mouseMoved(with: e)
        case .leftMouseDown: super.mouseDown(with: e)
        case .leftMouseUp: super.mouseUp(with: e)
        default: break
        }
    }
}

extension PaneView {
    /// The pane's web panel view (web panes only).
    var webPanel: WebPanelView? { subviews.lazy.compactMap { $0 as? WebPanelView }.first }

    /// Creates / updates / removes the web panel view from `model.web`.
    func syncWeb() {
        guard let p = model.web else {
            webPanel?.close()
            return
        }
        let v: WebPanelView
        if let cur = webPanel { v = cur } else {
            v = WebPanelView(frame: .zero)
            addSubview(v)
        }
        v.theme = theme
        layoutWeb()
        v.show(p)
        v.syncVisibility()   // GH #7
        // unfocused panes are dimmed like terminals (a bit less: a page is mostly text)
        v.alphaValue = model.dimmed ? 0.72 : 1
    }

    /// The web view fills the pane under its header (1 pt clear of the hairlines).
    func layoutWeb() {
        guard let v = webPanel else { return }
        let top = model.header_rect.y + model.header_rect.h - model.rect.y
        let r = CGRect(x: hairlineLeft ? 1 : 0, y: top, width: bounds.width - (hairlineLeft ? 1 : 0), height: max(0, bounds.height - top))
        if v.frame != r { v.frame = r }
    }

    /// Closes the web panel (the pane left the layout): pending bridge promises reject, the page goes.
    func closeWeb() { webPanel?.close() }
}

extension RootView {
    /// The focused pane's web view when it is a web pane and the pane area has the keyboard.
    var focusedWebView: KeyedWebView? {
        guard model?.focus == "pane", let p = win?.panes.first(where: { $0.focused && $0.web != nil }) else { return nil }
        return panes[p.id]?.webPanel?.web as? KeyedWebView
    }

    /// Something modal / a popover owns the keyboard (the web view must not).
    var webKeysBlocked: Bool {
        model?.palette != nil || model?.picker != nil || model?.connect != nil || model?.consent != nil
            || model?.hook != nil || model?.pair != nil || herdrCanvas?.active == true
    }

    /// After each model: the focused web pane's web view has the keyboard; otherwise the root view takes it back.
    func syncWebFocus() {
        guard let w = window, !(inspectorPageHasKeys && !webKeysBlocked) else { return }
        let target = webKeysBlocked ? nil : focusedWebView
        if let t = target, t.window === w {
            if w.firstResponder !== t { w.makeFirstResponder(t) }
        } else if let fr = w.firstResponder as? NSView, fr is KeyedWebView || fr.isDescendant(of: paneArea), fr !== self {
            w.makeFirstResponder(self)
        }
    }

    /// A key from a web pane's web view: core first. True when mmux took it (binding, prefix, ignored);
    /// false hands it to the page.
    func routeWebKey(_ e: NSEvent, release: Bool) -> Bool {
        if webKeysBlocked { if release { keyUp(with: e) } else { keyDown(with: e) }; return true }
        let k = RawKey(keycode: e.keyCode, chars: e.charactersIgnoringModifiers ?? "", text: e.characters,
                       mods: RootView.mods(e.modifierFlags), isRepeat: e.type == .keyDown && e.isARepeat, isRelease: release,
                       synthetic: RootView.synthesizing)
        guard let s = sink else { return false }
        return s.key(k) != .passthrough
    }

    /// RootView.keyDown passed a key to core and core passed it through to a focused web pane
    /// (ctl-synthesized keys reach the root view): the page gets it.
    func deliverToWebPane(_ e: NSEvent) -> Bool {
        guard !webKeysBlocked, let v = focusedWebView else { return false }
        if v.cameBack(e) { return true }   // the page already had it and did not use it
        v.deliver(e)
        return true
    }

    /// A key a web view (a pane's or the inspector's) handed to WebKit and WebKit sent back up unused: core
    /// already saw it, so RootView drops it instead of routing it again.
    func webKeyCameBack(_ e: NSEvent) -> Bool {
        if let v = window?.firstResponder as? KeyedWebView, v.cameBack(e) { return true }
        return focusedWebView?.cameBack(e) == true
    }

    /// GH #8: the web pane page under `p` (root view coordinates), focused or not: its web view, the point in its
    /// panel's coordinates, and whether that pane already has the focus. Nil when something modal owns input.
    func webPage(at p: CGPoint) -> (view: KeyedWebView, local: CGPoint, focused: Bool)? {
        guard !webKeysBlocked, let w = win else { return nil }
        for pm in w.panes where pm.web != nil {
            guard let panel = panes[pm.id]?.webPanel, panel.pageVisible, let v = panel.web as? KeyedWebView else { continue }
            let local = panel.convert(p, from: self)
            guard panel.bounds.contains(local) else { continue }
            return (v, local, pm.focused && model?.focus == "pane")
        }
        return nil
    }

    /// Mouse: inside the focused web pane's web view, the page gets the event; anywhere else the root view.
    func webPaneHit(_ point: NSPoint) -> NSView? {
        guard !webKeysBlocked, let v = focusedWebView, v.window === window, let sv = v.superview else { return nil }
        let p = sv.convert(point, from: superview)
        guard v.frame.contains(p) else { return nil }
        return v.hitTest(p)
    }

    /// Mouse in the inspector's app panel (an overview beside the panes): its page gets it — hover, clicks, scroll,
    /// text selection — as in any browser view. The inspector's chrome views leave every point to the root view
    /// (ChromeView.hitTest), so without this the page never saw a real click.
    func inspectorWebHit(_ point: NSPoint) -> NSView? {
        guard !webKeysBlocked, !inspector.isHidden, let panel = WebPanelView.find(in: inspector.content), panel.pageVisible,
              let v = panel.web, v.window === window, let sv = v.superview else { return nil }
        let p = sv.convert(point, from: superview)
        guard v.frame.contains(p) else { return nil }
        return v.hitTest(p)
    }

    /// The inspector's app panel page has the keyboard (its field was clicked): typing goes to it until a click
    /// elsewhere (RootView.mouseDown takes the keyboard back).
    var inspectorPageHasKeys: Bool {
        guard let fr = window?.firstResponder as? NSView, let v = WebPanelView.find(in: inspector.content)?.web else { return false }
        return fr === v || fr.isDescendant(of: v)
    }

    /// Offscreen shots: every visible web pane takes its WKWebView snapshot first.
    func prepareWebPaneSnapshots(_ done: @escaping () -> Void) {
        let views = panes.values.compactMap { $0.webPanel }.filter { !$0.isHidden }
        guard !views.isEmpty else { done(); return }
        var left = views.count
        for v in views { v.prepareSnapshot { left -= 1; if left == 0 { done() } } }
    }
}
