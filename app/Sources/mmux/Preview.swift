// `mmux --preview <state> [--theme T] --out file.png`: renders the static mock scene (no core).
// For visual work on the views only; real runs (live / --fixture) draw core's view model.
import AppKit
import MmuxUI

enum PreviewRunner {
    static func render(state: String, theme: String, out: String, scale: CGFloat = 2) -> Bool {
        let root = makeRoot(state: state, theme: theme)
        guard let rep = Snapshot.render(root, scale: scale, theme: root.theme) else { return false }
        do { try Snapshot.write(rep, to: out); return true } catch { fputs("\(error)\n", stderr); return false }
    }

    static func makeRoot(state: String, theme: String) -> RootView {
        let root = RootView(windowId: 1, frame: CGRect(origin: .zero, size: PreviewScene.size))
        root.offscreen = true
        let src = FakeFrameSource()
        root.frameSource = src
        let (vm, frames) = PreviewScene.make(state: state, theme: theme, metrics: root.renderer.metrics)
        for f in frames { src.push(f) }
        root.apply(vm)
        if state == "connect" { root.connect.input = "482" }
        root.layoutSubtreeIfNeeded()
        return root
    }
}
