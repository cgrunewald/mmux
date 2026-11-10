// The hook sheet (docs/hooks.md): a lifecycle hook running (`Touch your security key` + live output), finished,
// or failed (Retry / Skip); also a JS snippet's `mmux.ui.sheet`. View only: core sends `ViewModel.hook`
// (mmux_model::hooks::HookSheetView) and routes every button (`sheet.hook.button:<key>` → `hooks press <key>`).
//
//   core ViewModel.hook ──► HookOverlay.draw ──► element frames (sheet.hook, sheet.hook.output, sheet.hook.button:*)
//   click a button ──► RootView.mouseDown (element hint) ──► core route ──► `hooks press <key>`
//   Esc ──► `hooks press esc` (core: cancel | skip | done | close) · Return ──► `hooks press return` (the primary)
//
// Modal like the consent sheet: clicks outside it and plain keys are swallowed; ⌘-keys pass.
import AppKit

/// Core `ViewModel.hook` (`mmux_model::hooks::HookSheetView`).
public struct HookSheetModel: Codable, Equatable, Sendable {
    public struct Button: Codable, Equatable, Sendable {
        public var id: String
        public var label: String
        public var primary: Bool? = nil
    }
    public var id: String
    public var hook: String? = nil
    public var title: String
    public var message: String? = nil
    /// running | ok | failed | cancelled
    public var state: String
    public var status: String? = nil
    public var output: [String]? = nil
    public var buttons: [Button]? = nil
    /// More sheets waiting behind this one.
    public var queued: Int? = nil
}

public enum HookSheet {
    /// The command a key sends while the sheet is up (nil: the key passes / is swallowed).
    /// Esc = `hooks press esc`, Return / keypad Enter = `hooks press return`.
    public static func command(keyCode: UInt16, cmd: Bool) -> String? {
        if cmd { return nil }
        switch keyCode {
        case 53: return "hooks press esc"
        case 36, 76: return "hooks press return"
        default: return nil
        }
    }

    /// Keys while the sheet is open. True = taken (⌘-keys pass, everything else is swallowed).
    @MainActor
    public static func key(_ e: NSEvent, overlay: HookOverlay, sink: CoreSink?) -> Bool {
        guard overlay.model != nil, !overlay.isHidden else { return false }
        let cmd = e.modifierFlags.contains(.command)
        if cmd { return false }
        if e.type == .keyDown, let c = command(keyCode: e.keyCode, cmd: cmd) { sink?.dispatch(Intents.command(c)) }
        return true
    }
}

/// The sheet, drawn over the window (top-anchored like the connect sheet).
public final class HookOverlay: ChromeView {
    public var model: HookSheetModel? { didSet { if oldValue != model { if model == nil { elements = [] }; stale = model != nil; needsDisplay = true; logFailure(oldValue) } } }

    /// docs/logging.md: a sheet that turned `failed` is recorded once (app.jsonl), with its status line.
    private func logFailure(_ old: HookSheetModel?) {
        guard let m = model, m.state == "failed", old?.state != "failed" || old?.id != m.id else { return }
        Log.warn("sheet", "hook sheet \(m.hook ?? m.id) failed: \(m.status ?? m.message ?? m.title)", echo: false)
    }
    /// The element rects predate the model (they come from draw). `needsDisplay` doesn't stick without a window
    /// (offscreen, or before the display pass), so frame reports / hit tests check this and draw first.
    public private(set) var stale = false
    public var pulse: CGFloat = 0 { didSet { if oldValue != pulse, model?.state == "running" { needsDisplay = true } } }

    static let width: CGFloat = 460
    static let lines = 8
    static let lineH: CGFloat = 16

    /// Whether a click on `id` may reach core: this sheet's buttons only.
    public func allows(_ id: String?) -> Bool {
        guard model != nil, !isHidden else { return true }
        return id?.hasPrefix("sheet.hook.button:") ?? false
    }

    public override func draw(_ dirty: NSRect) {
        stale = false
        guard let m = model else { elements = []; return }
        let t = theme
        Draw.fill(bounds, CSSColor.parse("rgba(10,11,16,.28)"))
        let w = HookOverlay.width
        let pad: CGFloat = 20
        let message = (m.message ?? "").isEmpty ? nil : m.message
        let out = Array((m.output ?? []).suffix(HookOverlay.lines))
        let boxLines = max(out.count, 1)
        let boxH = CGFloat(boxLines) * HookOverlay.lineH + 16
        let statusH: CGFloat = (m.status ?? "").isEmpty ? 0 : 22
        let buttons = m.buttons ?? []
        let buttonsH: CGFloat = buttons.isEmpty ? 0 : 28 + 16
        let h: CGFloat = 18 + 22 + (message != nil ? 20 : 0) + 12 + boxH + 8 + statusH + buttonsH + 16
        let r = CGRect(x: ((bounds.width - w) / 2).rounded(), y: min(110, max(12, bounds.height - h - 12)), width: w, height: h)
        Draw.popover(r, theme: t, radius: 12)
        var els: [(String, CGRect)] = [(m.id, r)]
        var y = r.minY + 18
        // header: state glyph + title
        let (g, gc): (String, NSColor) = {
            switch m.state {
            case "ok": return ("✓", t["ok"])
            case "failed": return ("✕", t["err"])
            case "cancelled": return ("–", t["muted"])
            default: return ("●", t["fn"].withAlphaComponent(1 - 0.65 * pulse))
            }
        }()
        let gf = UITheme.sans(13, .semibold)
        let gw = Draw.width(g, gf)
        Draw.text(g, x: r.minX + pad + (14 - gw) / 2, midY: y + 10, font: gf, color: gc)
        var titleMax = w - 2 * pad - 22
        if let q = m.queued, q > 0 {
            // more sheets wait behind this one
            let chip = "+\(q) more"
            let cf = UITheme.sans(11, .medium)
            let cw = Draw.width(chip, cf) + 14
            let cr = CGRect(x: r.maxX - pad - cw, y: y + 1, width: cw, height: 19)
            Draw.fill(cr, t["hover"], radius: 9.5)
            Draw.text(chip, x: cr.minX + 7, midY: cr.midY, font: cf, color: t["muted"])
            titleMax -= cw + 8
        }
        Draw.text(m.title, x: r.minX + pad + 22, midY: y + 10, font: UITheme.sans(14, .semibold), color: t["fg"], maxWidth: titleMax)
        y += 22
        if let msg = message {
            Draw.text(msg, x: r.minX + pad + 22, midY: y + 9, font: UITheme.sans(12), color: t["muted"], maxWidth: w - 2 * pad - 22)
            y += 20
        }
        y += 12
        // output: the last lines, mono, on the terminal colour
        let box = CGRect(x: r.minX + pad, y: y, width: w - 2 * pad, height: boxH)
        Draw.fill(box, t["term"], radius: 6)
        Draw.stroke(box, t.input, radius: 6)
        let mf = UITheme.mono(11)
        if out.isEmpty {
            Draw.text(m.state == "running" ? "Waiting for output…" : "No output", x: box.minX + 10, midY: box.minY + 8 + HookOverlay.lineH / 2, font: mf, color: t["muted"])
        } else {
            for (k, l) in out.enumerated() {
                Draw.text(l, x: box.minX + 10, midY: box.minY + 8 + CGFloat(k) * HookOverlay.lineH + HookOverlay.lineH / 2, font: mf, color: t["text"], maxWidth: box.width - 20)
            }
        }
        els.append(("sheet.hook.output", box))
        y = box.maxY + 8
        if let s = m.status, !s.isEmpty {
            Draw.text(s, x: r.minX + pad, midY: y + 9, font: mf, color: m.state == "failed" ? t["err"] : t["muted"], maxWidth: w - 2 * pad)
            y += statusH
        }
        // buttons, right-aligned in order (the last one right-most)
        let bf = UITheme.sans(12.5, .medium)
        var x = r.maxX - pad
        let by = r.maxY - 16 - 28
        for b in buttons.reversed() {
            let bw = Draw.width(b.label, bf) + 28
            let br = CGRect(x: x - bw, y: by, width: bw, height: 28)
            if b.primary == true {
                let fill = t["fn"]
                Draw.fill(br, fill, radius: 7)
                Draw.text(b.label, x: br.minX + 14, midY: br.midY, font: bf, color: CSSColor.bestInk(on: fill))
            } else {
                Draw.stroke(br, t.input, radius: 7)
                Draw.text(b.label, x: br.minX + 14, midY: br.midY, font: bf, color: t["muted"])
            }
            els.append((b.id, br))
            x = br.minX - 8
        }
        elements = els
    }
}
