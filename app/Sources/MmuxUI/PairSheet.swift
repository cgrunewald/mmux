// The "Pair a phone…" sheet (docs/mobile.md): a QR the mmux phone app scans, the machines it pairs with,
// the phone's name, a countdown to the tokens' expiry. View only: core sends `ViewModel.pair`
// (mmux_model::pair::PairSheetView) and routes every control (`sheet.pair.host:<h>` → `pair-phone toggle <h>`,
// `sheet.pair.label` → `pair-phone label` (palette prompt), `sheet.pair.regenerate`, `sheet.pair.close`).
//
//   core ViewModel.pair ──► PairOverlay.draw ──► element frames (sheet.pair, sheet.pair.qr, sheet.pair.host:*, …)
//   uri ──► CIQRCodeGenerator (M) ──► CGImage (cached per uri) ──► drawn unsmoothed, whole points per module
//   expires_ms − now ──► "Expires in 9:42" (1 s timer; $MMUX_PAIR_CLOCK_MS pins "now" for the golden)
//   Esc ──► `pair-phone close`
//
// Modal like the hook sheet, except while the palette is up over it (the phone name prompt).
import AppKit
import CoreImage

/// Core `ViewModel.pair` (`mmux_model::pair::PairSheetView`).
public struct PairSheetModel: Codable, Equatable, Sendable {
    public struct Host: Codable, Equatable, Sendable {
        public var id: String
        public var name: String
        public var checked: Bool
        public var online: Bool
    }
    public struct Failed: Codable, Equatable, Sendable {
        public var id: String
        public var host: String
        public var reason: String
    }
    public var id: String
    public var title: String
    public var label: String
    public var hosts: [Host]
    public var busy: Bool? = nil
    public var uri: String? = nil
    public var expires_ms: UInt64? = nil
    public var failed: [Failed]? = nil
    public var error: String? = nil
}

public enum PairSheet {
    /// Keys while the sheet is open. True = taken (Esc closes; ⌘-keys pass; the rest is swallowed).
    /// While the palette is up over the sheet (the name prompt) every key is the palette's.
    @MainActor
    public static func key(_ e: NSEvent, overlay: PairOverlay, paletteOpen: Bool, sink: CoreSink?) -> Bool {
        guard overlay.model != nil, !overlay.isHidden, !paletteOpen else { return false }
        if e.modifierFlags.contains(.command) { return false }
        if e.type == .keyDown, e.keyCode == 53 { sink?.dispatch(Intents.command("pair-phone close")) }
        return true
    }

    /// "Now" for the countdown: $MMUX_PAIR_CLOCK_MS (ui-test golden) or the wall clock.
    static let pinnedClock: UInt64? = ProcessInfo.processInfo.environment["MMUX_PAIR_CLOCK_MS"].flatMap { UInt64($0) }
    static func nowMs() -> UInt64 { pinnedClock ?? UInt64(Date().timeIntervalSince1970 * 1000) }

    /// "Expires in 9:42" / nil when expired.
    public static func countdown(expires: UInt64, now: UInt64) -> String? {
        guard expires > now else { return nil }
        let s = (expires - now + 999) / 1000
        return String(format: "Expires in %d:%02d", s / 60, s % 60)
    }

    /// The QR of `uri`: one pixel per module, quiet zone included (CoreImage, error correction M).
    @MainActor private static var cache: (String, CGImage)?
    @MainActor static func qr(_ uri: String) -> CGImage? {
        if let c = cache, c.0 == uri { return c.1 }
        guard let f = CIFilter(name: "CIQRCodeGenerator") else { return nil }
        f.setValue(Data(uri.utf8), forKey: "inputMessage")
        f.setValue("M", forKey: "inputCorrectionLevel")
        guard let out = f.outputImage,
              let cg = CIContext(options: [.useSoftwareRenderer: true]).createCGImage(out, from: out.extent) else { return nil }
        cache = (uri, cg)
        return cg
    }
}

/// The sheet, drawn over the window (top-anchored like the hook sheet).
public final class PairOverlay: ChromeView {
    public var model: PairSheetModel? {
        didSet {
            guard oldValue != model else { return }
            if model == nil { elements = [] }
            stale = model != nil
            needsDisplay = true
            tick()
        }
    }
    /// The element rects predate the model (see HookOverlay.stale).
    public private(set) var stale = false
    private var timer: Timer?

    static let width: CGFloat = 520
    static let pad: CGFloat = 22
    static let qrSide: CGFloat = 240
    static let rowH: CGFloat = 26

    /// Whether a click on `id` may reach core: this sheet's controls only.
    public func allows(_ id: String?) -> Bool {
        guard model != nil, !isHidden, let id else { return model == nil || isHidden }
        return id.hasPrefix("sheet.pair.host:") || ["sheet.pair.label", "sheet.pair.regenerate", "sheet.pair.close"].contains(id)
    }

    /// The countdown redraws each second (not with a pinned clock: the golden never moves).
    private func tick() {
        let wants = model?.expires_ms != nil && PairSheet.pinnedClock == nil
        if wants, timer == nil {
            timer = Timer.scheduledTimer(withTimeInterval: 1, repeats: true) { [weak self] _ in
                MainActor.assumeIsolated { self?.needsDisplay = true }
            }
        } else if !wants {
            timer?.invalidate(); timer = nil
        }
    }

    public override func draw(_ dirty: NSRect) {
        stale = false
        guard let m = model else { elements = []; return }
        let t = theme
        Draw.fill(bounds, CSSColor.parse(t.isLight ? "rgba(20,22,30,.22)" : "rgba(10,11,16,.42)"))
        let pad = Self.pad
        let w = min(Self.width, bounds.width - 32)
        let failed = m.failed ?? []
        let errors = failed.count + (m.error != nil ? 1 : 0)
        let rightH = 18 + CGFloat(m.hosts.count) * Self.rowH + 14 + 18 + 32
        let bodyH = max(Self.qrSide + 30, rightH)
        let h: CGFloat = 20 + 22 + 22 + 16 + bodyH + (errors > 0 ? 8 + CGFloat(errors) * 18 : 0) + 18 + 30 + 18
        let r = CGRect(x: ((bounds.width - w) / 2).rounded(), y: min(80, max(12, bounds.height - h - 12)).rounded(), width: w, height: h)
        Draw.popover(r, theme: t, radius: 12)
        var els: [(String, CGRect)] = [(m.id, r)]
        var y = r.minY + 20
        Draw.text(m.title, x: r.minX + pad, midY: y + 10, font: UITheme.sans(15, .semibold), color: t["fg"])
        y += 22
        let hint = "Scan with the mmux app on your phone. Needs Tailscale on the phone."
        let hf = UITheme.sans(12.5)
        Draw.text(hint, x: r.minX + pad, midY: y + 10, font: hf, color: t["muted"], maxWidth: w - 2 * pad)
        els.append(("sheet.pair.hint", CGRect(x: r.minX + pad, y: y, width: min(Draw.width(hint, hf), w - 2 * pad), height: 20)))
        y += 22 + 16

        // left: the QR on white (scanners want dark on light whatever the theme), the countdown under it
        let box = CGRect(x: r.minX + pad, y: y, width: Self.qrSide, height: Self.qrSide)
        if let uri = m.uri, m.busy != true, let img = PairSheet.qr(uri) {
            Draw.fill(box, .white, radius: 8)
            let n = CGFloat(img.width)
            let px = max(1, window?.backingScaleFactor ?? 2)   // offscreen shots render at 2x
            let k = max(1, ((box.width - 8) * px / n).rounded(.down)) / px   // whole device pixels per module: crisp edges
            let side = n * k
            let q = CGRect(x: (box.midX - side / 2).rounded(), y: (box.midY - side / 2).rounded(), width: side, height: side)
            if let ctx = NSGraphicsContext.current?.cgContext {
                ctx.saveGState()
                ctx.interpolationQuality = .none
                ctx.setShouldAntialias(false)
                ctx.translateBy(x: q.minX, y: q.maxY)   // the view is flipped; CGImage rows go up
                ctx.scaleBy(x: 1, y: -1)
                ctx.draw(img, in: CGRect(origin: .zero, size: q.size))
                ctx.restoreGState()
            }
        } else {
            Draw.fill(box, t["hover"], radius: 8)
            Draw.stroke(box, t.input, radius: 8, dash: [4, 3])
            let s = m.busy == true ? "Making a code…" : "No code"
            let f = UITheme.sans(12.5)
            Draw.text(s, x: box.midX - Draw.width(s, f) / 2, midY: box.midY, font: f, color: t["muted"])
        }
        els.append(("sheet.pair.qr", box))
        let cf = UITheme.sans(12.5, .medium)
        if let exp = m.expires_ms, m.busy != true, m.uri != nil {
            let (s, c) = PairSheet.countdown(expires: exp, now: PairSheet.nowMs()).map { ($0, t["muted"]) } ?? ("Expired — Regenerate", t["err"])
            let sw = Draw.width(s, cf)
            let er = CGRect(x: (box.midX - sw / 2).rounded(), y: box.maxY + 8, width: sw, height: 18)
            Draw.text(s, x: er.minX, midY: er.midY, font: cf, color: c)
            els.append(("sheet.pair.expiry", er))
        }

        // right: machines (checkable rows), then the phone's name
        let rx = box.maxX + 26, rw = r.maxX - pad - rx
        var ry = y
        let lf = UITheme.sans(11.5, .medium)
        Draw.text("Machines", x: rx, midY: ry + 7, font: lf, color: t["muted"])
        ry += 18
        let nf = UITheme.sans(13)
        for hst in m.hosts {
            let row = CGRect(x: rx - 6, y: ry, width: rw + 6, height: Self.rowH)
            let cb = CGRect(x: rx, y: (row.midY - 7).rounded(), width: 14, height: 14)
            if hst.checked {
                Draw.fill(cb, t["fn"], radius: 3.5)
                let ck = "✓", f = UITheme.sans(10.5, .bold)
                Draw.text(ck, x: cb.midX - Draw.width(ck, f) / 2, midY: cb.midY, font: f, color: CSSColor.bestInk(on: t["fn"]))
            } else {
                Draw.stroke(cb, t["muted"], radius: 3.5, width: 1)
            }
            let nx = Draw.text(hst.name, x: cb.maxX + 10, midY: row.midY, font: nf, color: hst.checked ? t["fg"] : t["muted"], maxWidth: rw - 90)
            if !hst.online {
                Draw.text("offline", x: nx + 8, midY: row.midY + 0.5, font: UITheme.sans(11), color: t["muted"])
            }
            els.append((hst.id, row))
            ry += Self.rowH
        }
        ry += 14
        Draw.text("Phone name", x: rx, midY: ry + 7, font: lf, color: t["muted"])
        ry += 18
        let field = CGRect(x: rx, y: ry, width: rw, height: 30)
        Draw.fill(field, t["term"], radius: 7)
        Draw.stroke(field, t.input, radius: 7)
        let ef = UITheme.sans(11.5)
        let edit = "Rename"
        let ew = Draw.width(edit, ef)
        Draw.text(m.label, x: field.minX + 10, midY: field.midY, font: UITheme.sans(13), color: t["fg"], maxWidth: field.width - ew - 30)
        Draw.text(edit, x: field.maxX - 10 - ew, midY: field.midY, font: ef, color: t["fn"])
        els.append(("sheet.pair.label", field))
        y += bodyH

        // what went wrong, in red: no code at all, or machines that issued no token
        if errors > 0 {
            y += 8
            let xf = UITheme.sans(12)
            if let e = m.error {
                Draw.text(e, x: r.minX + pad, midY: y + 9, font: xf, color: t["err"], maxWidth: w - 2 * pad)
                els.append(("sheet.pair.error", CGRect(x: r.minX + pad, y: y, width: w - 2 * pad, height: 18)))
                y += 18
            }
            for f in failed {
                Draw.text("✕ \(f.host): \(f.reason)", x: r.minX + pad, midY: y + 9, font: xf, color: t["err"], maxWidth: w - 2 * pad)
                els.append((f.id, CGRect(x: r.minX + pad, y: y, width: w - 2 * pad, height: 18)))
                y += 18
            }
        }

        // buttons, right-aligned: Regenerate, Close (primary)
        let bf = UITheme.sans(12.5, .medium)
        let by = r.maxY - 18 - 30
        let close = "Close", regen = "Regenerate"
        let cw = Draw.width(close, bf) + 30
        let cr = CGRect(x: r.maxX - pad - cw, y: by, width: cw, height: 30)
        Draw.fill(cr, t["fn"], radius: 7)
        Draw.text(close, x: cr.minX + 15, midY: cr.midY, font: bf, color: CSSColor.bestInk(on: t["fn"]))
        let gw = Draw.width(regen, bf) + 30
        let gr = CGRect(x: cr.minX - 10 - gw, y: by, width: gw, height: 30)
        Draw.stroke(gr, t.input, radius: 7)
        Draw.text(regen, x: gr.minX + 15, midY: gr.midY, font: bf, color: m.busy == true ? t["muted"] : t["fg"])
        els.append(("sheet.pair.regenerate", gr))
        els.append(("sheet.pair.close", cr))
        elements = els
    }
}
