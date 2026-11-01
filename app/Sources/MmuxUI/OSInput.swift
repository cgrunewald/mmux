// Z10 `mmux ctl --os`: real, system-wide input. The ctl request (window points, top-left origin) is
// turned into CGEvents at the window's screen position and posted to the HID event tap, so it moves
// the real cursor and goes through the window server like a user's input (other windows on top
// get it instead). Needs the Accessibility permission; core gates it behind `[ctl] os_input`.
// The reply waits until this app has received the last event (local monitor), so core's
// `state_after` sees its effect.
import AppKit
import ApplicationServices

public enum OSInput {
    /// `eventSourceUserData` on events we post ("mmux").
    static let tag: Int64 = 0x6D6D_7578

    /// Accessibility permission (posting CGEvents needs it).
    public static var trusted: Bool { AXIsProcessTrusted() }

    /// Top-left window points → global display coordinates (top-left of the primary display).
    static func global(_ w: NSWindow, _ x: Double, _ y: Double) -> CGPoint {
        let s = w.convertPoint(toScreen: EventSynth.base(w, x, y))
        let primaryH = NSScreen.screens.first?.frame.height ?? 0
        return CGPoint(x: s.x, y: primaryH - s.y)
    }

    static func cgFlags(_ f: NSEvent.ModifierFlags) -> CGEventFlags {
        var c: CGEventFlags = []
        if f.contains(.command) { c.insert(.maskCommand) }
        if f.contains(.shift) { c.insert(.maskShift) }
        if f.contains(.control) { c.insert(.maskControl) }
        if f.contains(.option) { c.insert(.maskAlternate) }
        return c
    }

    /// CGEvents for a request, plus the NSEvent type whose arrival means "done" (nil: just settle).
    static func events(_ r: CtlUIRequest, in w: NSWindow) -> (events: [CGEvent], last: NSEvent.EventTypeMask?)? {
        let src = CGEventSource(stateID: .hidSystemState)
        func m(_ t: CGEventType, _ p: CGPoint, _ b: CGMouseButton = .left, _ f: CGEventFlags = [], click: Int64 = 1) -> CGEvent? {
            let e = CGEvent(mouseEventSource: src, mouseType: t, mouseCursorPosition: p, mouseButton: b)
            e?.flags = f
            e?.setIntegerValueField(.mouseEventClickState, value: click)
            return e
        }
        switch r {
        case .click(_, let x, let y, let button, let count, let mods):
            let p = global(w, x, y), f = cgFlags(EventSynth.flags(mods))
            let (b, down, up, mask): (CGMouseButton, CGEventType, CGEventType, NSEvent.EventTypeMask) =
                button == "right" ? (.right, .rightMouseDown, .rightMouseUp, .rightMouseUp)
                : button == "middle" ? (.center, .otherMouseDown, .otherMouseUp, .otherMouseUp)
                : (.left, .leftMouseDown, .leftMouseUp, .leftMouseUp)
            var ev = [m(.mouseMoved, p, b, f, click: 0)]
            for c in 1...max(1, count) { ev += [m(down, p, b, f, click: Int64(c)), m(up, p, b, f, click: Int64(c))] }
            return (ev.compactMap { $0 }, mask)
        case .move(_, let x, let y):
            return ([m(.mouseMoved, global(w, x, y), click: 0)].compactMap { $0 }, nil)
        case .drag(_, let x, let y, let tx, let ty, let mods):
            let f = cgFlags(EventSynth.flags(mods))
            var ev = [m(.mouseMoved, global(w, x, y), .left, f, click: 0), m(.leftMouseDown, global(w, x, y), .left, f)]
            for i in 1...8 {
                let t = Double(i) / 8
                ev.append(m(.leftMouseDragged, global(w, x + (tx - x) * t, y + (ty - y) * t), .left, f))
            }
            ev.append(m(.leftMouseUp, global(w, tx, ty), .left, f))
            return (ev.compactMap { $0 }, .leftMouseUp)
        case .scroll(_, let x, let y, let dx, let dy):
            guard let e = CGEvent(scrollWheelEvent2Source: src, units: .pixel, wheelCount: 2,
                                  wheel1: Int32(dy.rounded()), wheel2: Int32(dx.rounded()), wheel3: 0) else { return nil }
            e.location = global(w, x, y)
            return ([m(.mouseMoved, global(w, x, y), click: 0), e].compactMap { $0 }, .scrollWheel)
        case .keys(_, let keys):
            var ev: [CGEvent] = []
            for k in keys where k.is_release != true {
                let f = cgFlags(EventSynth.flags(k.mods ?? 0))
                let unicode = k.keycode == 0xFFFF
                for down in [true, false] {
                    guard let e = CGEvent(keyboardEventSource: src, virtualKey: unicode ? 0 : CGKeyCode(k.keycode), keyDown: down) else { continue }
                    e.flags = f
                    if unicode, let s = k.text ?? k.chars {
                        let u = Array(s.utf16)
                        e.keyboardSetUnicodeString(stringLength: u.count, unicodeString: u)
                    }
                    ev.append(e)
                }
            }
            return (ev, ev.isEmpty ? nil : .keyUp)
        case .shot, .approve, .os:
            return nil
        }
    }

    /// Post `r` as OS events; `done` runs on the main thread once the app has handled the last one.
    public static func perform(_ r: CtlUIRequest, in w: NSWindow, timeout: TimeInterval = 3,
                               done: @escaping (Result<Void, Error>) -> Void) {
        guard trusted else {
            done(.failure(CtlUIRequest.err("--os needs the Accessibility permission for mmux (System Settings › Privacy & Security › Accessibility)")))
            return
        }
        guard w.isVisible, w.screen != nil else {
            done(.failure(CtlUIRequest.err("--os needs the window on screen (not --offscreen)")))
            return
        }
        guard let (evs, last) = events(r, in: w) else {
            done(.failure(CtlUIRequest.err("--os: not an input request")))
            return
        }
        NSApp.activate(ignoringOtherApps: true)
        w.makeKeyAndOrderFront(nil)
        var finished = false
        var monitor: Any?
        func finish(_ res: Result<Void, Error>) {
            guard !finished else { return }
            finished = true
            if let m = monitor { NSEvent.removeMonitor(m) }
            // the monitor runs before dispatch: reply after the app has handled the event
            DispatchQueue.main.async { done(res) }
        }
        // events of the `last` kind (mouse-up / key-up / scroll) the app must see before we reply
        let lastTypes: Set<CGEventType> = [.leftMouseUp, .rightMouseUp, .otherMouseUp, .keyUp, .scrollWheel]
        var remaining = last == nil ? 0 : evs.filter { lastTypes.contains($0.type) }.count
        // One monitor over every input kind: our own posted events (tagged with `tag`) are marked
        // synthetic so the app treats them as the agent's input (a real user's input still stops the
        // agent), and arrivals of the `last` kind complete the request.
        let all: NSEvent.EventTypeMask = [.mouseMoved, .leftMouseDown, .leftMouseUp, .leftMouseDragged, .rightMouseDown,
                                          .rightMouseUp, .otherMouseDown, .otherMouseUp, .scrollWheel, .keyDown, .keyUp, .flagsChanged]
        monitor = NSEvent.addLocalMonitorForEvents(matching: all) { e in
            guard e.cgEvent?.getIntegerValueField(.eventSourceUserData) == OSInput.tag else { return e }
            RootView.synthesizing = true
            DispatchQueue.main.async { RootView.synthesizing = false }
            if let last, last.contains(NSEvent.EventTypeMask(rawValue: 1 << e.type.rawValue)) {
                remaining -= 1
                if remaining <= 0 { finish(.success(())) }
            }
            return e
        }
        for e in evs { e.setIntegerValueField(.eventSourceUserData, value: OSInput.tag) }
        // post off the main thread with small gaps (a real hand's pace; the main loop keeps running)
        DispatchQueue.global(qos: .userInitiated).async {
            for e in evs {
                e.post(tap: .cghidEventTap)
                usleep(12_000)
            }
            let settle: TimeInterval = last == nil ? 0.15 : timeout
            DispatchQueue.main.asyncAfter(deadline: .now() + settle) {
                if last == nil { finish(.success(())) }
                else { finish(.failure(CtlUIRequest.err("--os: the app did not receive the events (is another window on top?)"))) }
            }
        }
    }
}
