// Z4/S5: Swift side of `mmux ctl`. Core resolves targets (points / elements) and asks Swift to
// synthesize real NSEvents through the window's normal event handling, or to render a shot.
import AppKit

public struct CtlKey: Codable, Equatable, Sendable {
    public var keycode: UInt16
    public var chars: String?
    public var text: String?
    public var mods: UInt8?
    public var is_repeat: Bool?
    public var is_release: Bool?
    public init(keycode: UInt16, chars: String?, text: String?, mods: UInt8?, is_repeat: Bool?, is_release: Bool?) {
        self.keycode = keycode; self.chars = chars; self.text = text; self.mods = mods
        self.is_repeat = is_repeat; self.is_release = is_release
    }
}

public indirect enum CtlUIRequest: Equatable {
    case click(window: UInt64, x: Double, y: Double, button: String, count: Int, mods: [String])
    case move(window: UInt64, x: Double, y: Double)
    case drag(window: UInt64, x: Double, y: Double, toX: Double, toY: Double, mods: [String])
    case scroll(window: UInt64, x: Double, y: Double, dx: Double, dy: Double)
    case keys(window: UInt64, events: [CtlKey])
    case shot(window: UInt64, out: String, scale: Double, crop: Rect?, marks: [MarkLabel])
    /// `[ctl] require_approval`: ask the user once.
    case approve(window: UInt64, agent: String, what: String)
    /// Z10 `mmux ctl --os`: `request` as real system-wide CGEvents (see OSInput).
    case os(window: UInt64, request: CtlUIRequest)

    public var window: UInt64 {
        switch self {
        case .click(let w, _, _, _, _, _), .move(let w, _, _), .drag(let w, _, _, _, _, _), .scroll(let w, _, _, _, _),
             .keys(let w, _), .shot(let w, _, _, _, _), .approve(let w, _, _), .os(let w, _): return w
        }
    }

    public static func decode(_ json: Data) throws -> CtlUIRequest {
        guard let o = try JSONSerialization.jsonObject(with: json) as? [String: Any] else { throw err("not an object") }
        func d(_ k: String) -> Double { (o[k] as? NSNumber)?.doubleValue ?? 0 }
        let w = (o["window"] as? NSNumber)?.uint64Value ?? 1
        let mods = o["mods"] as? [String] ?? []
        switch o["kind"] as? String ?? "" {
        case "click": return .click(window: w, x: d("x"), y: d("y"), button: o["button"] as? String ?? "left",
                                    count: (o["count"] as? NSNumber)?.intValue ?? 1, mods: mods)
        case "move": return .move(window: w, x: d("x"), y: d("y"))
        case "drag": return .drag(window: w, x: d("x"), y: d("y"), toX: d("to_x"), toY: d("to_y"), mods: mods)
        case "scroll": return .scroll(window: w, x: d("x"), y: d("y"), dx: d("dx"), dy: d("dy"))
        case "keys":
            let ev = try JSONSerialization.data(withJSONObject: o["events"] ?? [])
            return .keys(window: w, events: try JSONDecoder().decode([CtlKey].self, from: ev))
        case "shot":
            var crop: Rect?
            if let c = o["crop"] as? [String: Any] {
                crop = Rect(x: (c["x"] as? NSNumber)?.doubleValue ?? 0, y: (c["y"] as? NSNumber)?.doubleValue ?? 0,
                            w: (c["w"] as? NSNumber)?.doubleValue ?? 0, h: (c["h"] as? NSNumber)?.doubleValue ?? 0)
            }
            let marks: [MarkLabel] = (o["marks"] as? [[String: Any]] ?? []).map { m in
                let r = m["rect"] as? [String: Any] ?? [:]
                return MarkLabel(label: "\(m["label"] ?? "")", id: m["id"] as? String ?? "",
                                 rect: Rect(x: (r["x"] as? NSNumber)?.doubleValue ?? 0, y: (r["y"] as? NSNumber)?.doubleValue ?? 0,
                                            w: (r["w"] as? NSNumber)?.doubleValue ?? 0, h: (r["h"] as? NSNumber)?.doubleValue ?? 0))
            }
            return .shot(window: w, out: o["out"] as? String ?? "", scale: (o["scale"] as? NSNumber)?.doubleValue ?? 2,
                         crop: crop, marks: marks)
        case "approve": return .approve(window: w, agent: o["agent"] as? String ?? "agent", what: o["what"] as? String ?? "")
        case "os":
            let inner = try JSONSerialization.data(withJSONObject: o["request"] ?? [:])
            return .os(window: w, request: try decode(inner))
        case let k: throw err("unknown ctl ui request kind '\(k)'")
        }
    }
    static func err(_ s: String) -> NSError { NSError(domain: "mmux.ctl", code: 1, userInfo: [NSLocalizedDescriptionKey: s]) }
}

public enum EventSynth {
    static var eventNumber = 1000
    static func nextEventNumber() -> Int { eventNumber += 1; return eventNumber }

    static func flags(_ mods: [String]) -> NSEvent.ModifierFlags {
        var f: NSEvent.ModifierFlags = []
        for m in mods {
            switch m.lowercased() {
            case "cmd", "command", "super": f.insert(.command)
            case "shift": f.insert(.shift)
            case "ctrl", "control": f.insert(.control)
            case "alt", "opt", "option": f.insert(.option)
            default: break
            }
        }
        return f
    }

    static func flags(_ m: UInt8) -> NSEvent.ModifierFlags {
        var f: NSEvent.ModifierFlags = []
        if m & 1 != 0 { f.insert(.control) }
        if m & 2 != 0 { f.insert(.option) }
        if m & 4 != 0 { f.insert(.shift) }
        if m & 8 != 0 { f.insert(.command) }
        return f
    }

    /// Top-left window points → window base coordinates (bottom-left).
    static func base(_ w: NSWindow, _ x: Double, _ y: Double) -> NSPoint {
        let h = w.contentView?.bounds.height ?? w.frame.height
        return NSPoint(x: x, y: Double(h) - y)
    }

    static func mouse(_ w: NSWindow, _ type: NSEvent.EventType, _ p: NSPoint, _ f: NSEvent.ModifierFlags, count: Int) -> NSEvent? {
        eventNumber += 1
        return NSEvent.mouseEvent(with: type, location: p, modifierFlags: f, timestamp: ProcessInfo.processInfo.systemUptime,
                                  windowNumber: w.windowNumber, context: nil, eventNumber: eventNumber, clickCount: count,
                                  pressure: type == .leftMouseDown || type == .rightMouseDown ? 1 : 0)
    }

    /// True while `send` delivers an in-process event: a click's page part is EventSynth's own (GH #8), so
    /// RootView.mouseDown does not hand it to the page again.
    static var sending = false

    static func send(_ w: NSWindow, _ e: NSEvent?) {
        guard let e else { return }
        RootView.synthesizing = true
        sending = true
        defer { RootView.synthesizing = false; sending = false }
        // A window that was never ordered in (--offscreen) drops mouse events in sendEvent; deliver
        // them to the hit view's responder methods directly — the same handlers a real click runs.
        if !w.isVisible, e.type != .keyDown, e.type != .keyUp, let cv = w.contentView {
            let p = cv.superview.map { $0.convert(e.locationInWindow, from: nil) } ?? e.locationInWindow
            guard let v = cv.hitTest(p) else { return }
            switch e.type {
            case .leftMouseDown: v.mouseDown(with: e)
            case .leftMouseUp: v.mouseUp(with: e)
            case .leftMouseDragged: v.mouseDragged(with: e)
            case .rightMouseDown: v.rightMouseDown(with: e)
            case .rightMouseUp: v.rightMouseUp(with: e)
            case .otherMouseDown: v.otherMouseDown(with: e)
            case .otherMouseUp: v.otherMouseUp(with: e)
            case .mouseMoved: v.mouseMoved(with: e)
            default: w.sendEvent(e)
            }
            return
        }
        w.sendEvent(e)
    }

    /// Performs an input request. Shots go through `shot`.
    public static func perform(_ r: CtlUIRequest, in w: NSWindow) -> Result<Void, Error> {
        switch r {
        case .click(_, let x, let y, let button, let count, let mods):
            let f = flags(mods)
            let p = base(w, x, y)
            let (down, up): (NSEvent.EventType, NSEvent.EventType) =
                button == "right" ? (.rightMouseDown, .rightMouseUp) : button == "middle" ? (.otherMouseDown, .otherMouseUp) : (.leftMouseDown, .leftMouseUp)
            // GH #8: a left click on a web pane's page reaches the page itself (WebPane.swift); an unfocused pane is
            // focused by core first, exactly as before. A focused page gets it only once (not through the window too).
            let page = button == "left" ? (w.contentView as? RootView)?.webPage(at: CGPoint(x: x, y: y)) : nil
            if page?.focused != true {
                send(w, mouse(w, .mouseMoved, p, f, count: 0))
                for c in 1...max(1, count) {
                    send(w, mouse(w, down, p, f, count: c))
                    send(w, mouse(w, up, p, f, count: c))
                }
            }
            if let pg = page {
                RootView.synthesizing = true
                defer { RootView.synthesizing = false }
                pg.view.pageMouse(.mouseMoved, at: pg.local, flags: f, count: 0)
                for c in 1...max(1, count) {
                    pg.view.pageMouse(.leftMouseDown, at: pg.local, flags: f, count: c)
                    pg.view.pageMouse(.leftMouseUp, at: pg.local, flags: f, count: c)
                }
            }
        case .move(_, let x, let y):
            send(w, mouse(w, .mouseMoved, base(w, x, y), [], count: 0))
        case .drag(_, let x, let y, let tx, let ty, let mods):
            let f = flags(mods)
            send(w, mouse(w, .mouseMoved, base(w, x, y), f, count: 0))
            send(w, mouse(w, .leftMouseDown, base(w, x, y), f, count: 1))
            let steps = 8
            for i in 1...steps {
                let t = Double(i) / Double(steps)
                send(w, mouse(w, .leftMouseDragged, base(w, x + (tx - x) * t, y + (ty - y) * t), f, count: 1))
            }
            send(w, mouse(w, .leftMouseUp, base(w, tx, ty), f, count: 1))
        case .scroll(_, let x, let y, let dx, let dy):
            // NSEvent has no public scroll constructor: build a CGEvent, aim it at the window.
            guard let cg = CGEvent(scrollWheelEvent2Source: nil, units: .pixel, wheelCount: 2,
                                   wheel1: Int32(dy.rounded()), wheel2: Int32(dx.rounded()), wheel3: 0)
            else { return .failure(CtlUIRequest.err("scroll event")) }
            let local = base(w, x, y)
            let screen = w.convertPoint(toScreen: local)
            let primaryH = NSScreen.screens.first?.frame.height ?? 0
            cg.location = CGPoint(x: screen.x, y: primaryH - screen.y)
            cg.setIntegerValueField(.mouseEventWindowUnderMousePointer, value: Int64(w.windowNumber))
            cg.setIntegerValueField(.mouseEventWindowUnderMousePointerThatCanHandleThisEvent, value: Int64(w.windowNumber))
            if let ns = NSEvent(cgEvent: cg) {
                // deliver straight to the root view: offscreen windows have no screen position to hit-test
                RootView.synthesizing = true
                defer { RootView.synthesizing = false }
                (w.contentView as? RootView)?.scrollWheelSynth(ns, at: CGPoint(x: x, y: y)) ?? w.sendEvent(ns)
            }
        case .keys(_, let events):
            for k in events {
                eventNumber += 1
                guard let e = NSEvent.keyEvent(with: k.is_release == true ? .keyUp : .keyDown, location: .zero,
                                               modifierFlags: flags(k.mods ?? 0), timestamp: ProcessInfo.processInfo.systemUptime,
                                               windowNumber: w.windowNumber, context: nil, characters: k.text ?? k.chars ?? "",
                                               charactersIgnoringModifiers: k.chars ?? k.text ?? "", isARepeat: k.is_repeat ?? false,
                                               keyCode: k.keycode)
                else { continue }
                let root = w.contentView as? RootView
                // GH #8: a focused web pane: the key goes in like a real one (its web view: core first, then the
                // page), built for the web view's own window (offscreen: the shared host window)
                if let r = root, !r.webKeysBlocked, let v = r.focusedWebView, let vw = v.window {
                    guard let ve = NSEvent.keyEvent(with: e.type, location: .zero, modifierFlags: e.modifierFlags, timestamp: e.timestamp,
                                                    windowNumber: vw.windowNumber, context: nil, characters: e.characters ?? "",
                                                    charactersIgnoringModifiers: e.charactersIgnoringModifiers ?? "", isARepeat: e.isARepeat,
                                                    keyCode: e.keyCode) else { continue }
                    RootView.synthesizing = true
                    defer { RootView.synthesizing = false }
                    v.ctlKey(ve)
                    continue
                }
                if let root, w.firstResponder !== root { w.makeFirstResponder(root) }
                send(w, e)
            }
        case .shot, .approve, .os:
            return .failure(CtlUIRequest.err("not an input request"))
        }
        return .success(())
    }

    /// Renders a shot request to PNG; completion gets the reply JSON object.
    public static func shot(_ r: CtlUIRequest, root: RootView, done: @escaping ([String: Any]) -> Void) {
        guard case .shot(_, let out, let scale, let crop, let marks) = r else { done(["ok": false, "error": "not a shot"]); return }
        root.layoutSubtreeIfNeeded()
        root.prepareWebPaneSnapshots { root.inspector.prepareSnapshot {   // web panes (WebPane.swift), then the inspector
            root.allChromeNeedsDisplay()
            guard let rep = Snapshot.render(root, scale: CGFloat(scale), crop: crop?.cg, marks: marks, theme: root.theme) else {
                done(["ok": false, "error": "render failed"]); return
            }
            do {
                try Snapshot.write(rep, to: out)
                done(["ok": true, "path": out, "w": rep.pixelsWide, "h": rep.pixelsHigh])
            } catch {
                done(["ok": false, "error": "\(error.localizedDescription)"])
            }
        } }
    }
}

extension RootView {
    func scrollWheelSynth(_ e: NSEvent, at p: CGPoint, synthetic: Bool = true) {
        // h16: a herdr layout owns the window: the canvas routes the scroll (hosted pane, native block or herdr)
        if !consent.isHidden { consent.scroll(by: e.scrollingDeltaY); return }   // f37: the consent sheet's list
        if let c = herdrCanvas, c.active { c.scroll(e, at: p); return }
        if !inspector.isHidden, inspector.frame.contains(p) {
            inspector.scroll.scrollWheel(with: e)
            return
        }
        sink?.mouse(RawMouse(window: windowId, x: Double(p.x), y: Double(p.y), kind: .scroll, dx: Double(e.scrollingDeltaX),
                             dy: Double(e.scrollingDeltaY), precise: e.hasPreciseScrollingDeltas, synthetic: synthetic,
                             element: element(at: p)))
    }

    func allChromeNeedsDisplay() {
        for v in allChrome { v.needsDisplay = true }
        for p in panes.values { p.needsDisplay = true }
    }
}


/// F7 approval wording for each ctl group (`[ctl] require_approval`): pointer, keys, type, send-keys,
/// run, shot, notify, read. Unknown groups fall back to the raw name.
public enum ApprovalText {
    public static let groups = ["pointer", "keys", "type", "send-keys", "run", "shot", "notify", "read"]
    public static func phrase(_ what: String) -> String {
        switch what {
        case "pointer": return "use the pointer (click, move, drag, scroll)"
        case "keys": return "press keys in mmux"
        case "type": return "type text"
        case "send-keys": return "send keys to a pane"
        case "run": return "run commands"
        case "shot": return "take screenshots"
        case "notify": return "post notifications"
        case "read": return "read panes and app state"
        default: return "use \(what)"
        }
    }
    public static func title(agent: String, what: String) -> String { "\(agent) wants to \(phrase(what))" }
    public static func info(what: String) -> String {
        "mmux ctl asks once per run the first time an agent uses \"\(what)\". Allow applies to this group until mmux restarts."
    }
}
