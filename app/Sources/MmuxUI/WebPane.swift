// Web panes (docs/apps.md §8): a fleet-app web panel as a tile in the pane layout, next to terminals.
//
//   core PaneView.web {app, panel, entry} ─► PaneView hosts one WebPanelView under its header (term area)
//      same WebPanelView as the inspector's: scheme handler, content rules, non-persistent store, bridge
//      injection; the bridge's panel id is the pane's own `app/panel` from core, never the page's
//   focus: core focuses the web pane (click, `focus left|right|…`) ─► RootView.syncWebFocus makes its
//      KeyedWebView first responder; any other focus (another pane, palette, sheet, inspector) takes it back
//   keys: KeyedWebView.keyDown/keyUp/performKeyEquivalent ─► RootView.routeWebKey ─► core key_event
//      consumed / pending (⌃S prefix, global bindings) ─► mmux; passthrough (no binding) ─► the page
//   mouse: RootView.hitTest gives points inside the focused web pane's web view to it; a click on an
//      unfocused web pane goes to core first (focuses it), like a terminal pane
//   close: the pane leaves the layout ─► RootView.syncPanes ─► WebPanelView.close() (pending promises reject)
//   offscreen shots: prepareWebPaneSnapshots ─► WebPanelView.prepareSnapshot for each web pane
//
// Several live web views at once are fine (inspector + panes, several windows): each is its own sandboxed
// WKWebView; bridge replies go to the view that sent the call id, events to every view of that panel.
// Core keeps one home per panel per workspace (a pane or an inspector tab, not both).
import AppKit
import WebKit

/// The web view of a WebPanelView. In a web pane its keys go to core first (bindings win), the rest to the page.
final class KeyedWebView: WKWebView {
    weak var owner: WebPanelView?
    /// The keyDown that performKeyEquivalent already routed (AppKit offers the same event to keyDown next).
    private var routed: (TimeInterval, UInt16)?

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
        guard e.type == .keyDown, window?.firstResponder === self, root != nil else { return super.performKeyEquivalent(with: e) }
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
        if let r = routed, r.0 == e.timestamp, r.1 == e.keyCode {
            routed = nil
            super.keyDown(with: e)   // core already passed it through in performKeyEquivalent
            return
        }
        if route(e, release: false) { return }
        // the window hands ⌘-keys straight to keyDown (no key-equivalent pass): edit chords are done here too
        if edit(e) { return }
        super.keyDown(with: e)
    }

    override func keyUp(with e: NSEvent) {
        if route(e, release: true) { return }
        super.keyUp(with: e)
    }

    /// A key core passed through while the root view had the keyboard (ctl-synthesized keys): the page gets it.
    func deliver(_ e: NSEvent) {
        if e.type == .keyDown, edit(e) { return }
        if e.type == .keyUp { super.keyUp(with: e) } else { super.keyDown(with: e) }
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
        guard let w = window else { return }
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
        v.deliver(e)
        return true
    }

    /// Mouse: inside the focused web pane's web view, the page gets the event; anywhere else the root view.
    func webPaneHit(_ point: NSPoint) -> NSView? {
        guard !webKeysBlocked, let v = focusedWebView, v.window === window, let sv = v.superview else { return nil }
        let p = sv.convert(point, from: superview)
        guard v.frame.contains(p) else { return nil }
        return v.hitTest(p)
    }

    /// Offscreen shots: every visible web pane takes its WKWebView snapshot first.
    func prepareWebPaneSnapshots(_ done: @escaping () -> Void) {
        let views = panes.values.compactMap { $0.webPanel }.filter { !$0.isHidden }
        guard !views.isEmpty else { done(); return }
        var left = views.count
        for v in views { v.prepareSnapshot { left -= 1; if left == 0 { done() } } }
    }
}
