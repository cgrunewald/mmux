// os-e2e drag source (scripts/os-e2e.sh part 6, VM only): a Finder-like drag from ANOTHER app. It shows a small
// window, presses on it with real CGEvents, starts an NSDraggingSession carrying file URLs (or PNG data with
// --png, like a browser image) and moves to the target in steps, then releases. Prints `ended operation=<n>`
// (1 = copy accepted) and exits 0, or 3 when the drop was refused, 4 when the session never ended.
//   os-e2e-dragsrc.app --args [--png file] file...     target = the current cursor position (ctl --os move first)
// Built by scripts/build-app.sh into app/build/os-e2e-dragsrc.app; launched with `open` so it is its own
// TCC-responsible process (os-e2e grants it Accessibility in the guest's TCC.db).
import AppKit
setvbuf(stdout, nil, _IONBF, 0)
var png: String?
var files: [String] = []
var args = Array(CommandLine.arguments.dropFirst())
while !args.isEmpty {
    let a = args.removeFirst()
    if a == "--png", !args.isEmpty { png = args.removeFirst() } else { files.append(a) }
}
let target = CGEvent(source: nil)?.location ?? .zero
let primaryH = NSScreen.screens.first?.frame.height ?? 0
let srcRect = NSRect(x: 20, y: 20, width: 80, height: 80)   // bottom-left corner of the screen
let srcPoint = CGPoint(x: srcRect.midX, y: primaryH - srcRect.midY)
print("target \(target) trusted=\(AXIsProcessTrusted())")

final class Source: NSView, NSDraggingSource {
    func draggingSession(_ s: NSDraggingSession, sourceOperationMaskFor c: NSDraggingContext) -> NSDragOperation { .copy }
    override func acceptsFirstMouse(for e: NSEvent?) -> Bool { true }
    override func draw(_ r: NSRect) { NSColor.systemBlue.setFill(); r.fill() }
    override func mouseDown(with e: NSEvent) {
        var items: [NSDraggingItem] = []
        if let p = png, let d = FileManager.default.contents(atPath: p) {
            let pi = NSPasteboardItem()
            pi.setData(d, forType: .png)
            let it = NSDraggingItem(pasteboardWriter: pi)
            it.setDraggingFrame(bounds, contents: NSImage(data: d))
            items.append(it)
        }
        for f in files {
            let it = NSDraggingItem(pasteboardWriter: URL(fileURLWithPath: f) as NSURL)
            it.setDraggingFrame(bounds, contents: NSWorkspace.shared.icon(forFile: f))
            items.append(it)
        }
        beginDraggingSession(with: items, event: e, source: self)
    }
    func draggingSession(_ s: NSDraggingSession, endedAt p: NSPoint, operation: NSDragOperation) {
        print("ended operation=\(operation.rawValue)")
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.3) { exit(operation.isEmpty ? 3 : 0) }
    }
}

let app = NSApplication.shared
app.setActivationPolicy(.regular)
let w = NSWindow(contentRect: srcRect, styleMask: [.borderless], backing: .buffered, defer: false)
w.level = .floating
w.contentView = Source(frame: NSRect(origin: .zero, size: srcRect.size))
w.makeKeyAndOrderFront(nil)
app.activate(ignoringOtherApps: true)
DispatchQueue.global().asyncAfter(deadline: .now() + 1) {
    let src = CGEventSource(stateID: .hidSystemState)
    func post(_ t: CGEventType, _ p: CGPoint) {
        CGEvent(mouseEventSource: src, mouseType: t, mouseCursorPosition: p, mouseButton: .left)?.post(tap: .cghidEventTap)
    }
    post(.mouseMoved, srcPoint); usleep(150_000)
    post(.leftMouseDown, srcPoint); usleep(150_000)
    let steps = 24
    for k in 1...steps {
        let t = Double(k) / Double(steps)
        post(.leftMouseDragged, CGPoint(x: srcPoint.x + (target.x - srcPoint.x) * t, y: srcPoint.y + (target.y - srcPoint.y) * t))
        usleep(40_000)
    }
    for _ in 0..<5 { post(.leftMouseDragged, target); usleep(60_000) }   // hover: the destination sees draggingUpdated
    post(.leftMouseUp, target)
    DispatchQueue.main.asyncAfter(deadline: .now() + 4) { print("no drag end"); exit(4) }
}
app.run()
