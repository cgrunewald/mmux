// A2 PaneView: one pane at the rect core computed. One-line header (machine · cwd · branch),
// 2px focus line in the machine colour, unfocused panes dimmed to 62%, the cell grid drawn from
// PaneFrames, stale/dead/exited overlay (A6). No chrome inside the pane (§12).
import AppKit

public final class PaneView: ChromeView {
    public private(set) var model: PaneModel
    public let grid = GridBuffer()
    public var renderer: GridRenderer
    /// Resize/other non-main mode outline colour (nil = none).
    public var outline: NSColor? { didSet { if oldValue != outline { needsDisplay = true } } }
    public private(set) var framesApplied = 0
    /// Web panes: the panel follows the theme (CSS variables, light/dark).
    public override var theme: UITheme { didSet { webPanel?.theme = theme } }
    /// Set by RootView when this pane does not touch the pane area's left / top edge.
    public var hairlineLeft = false { didSet { if oldValue != hairlineLeft { needsDisplay = true } } }
    public var hairlineTop = false { didSet { if oldValue != hairlineTop { needsDisplay = true } } }
    private weak var source: FrameSource?

    public init(model: PaneModel, renderer: GridRenderer, source: FrameSource?) {
        self.model = model
        self.renderer = renderer
        super.init(frame: .zero)
        layerContentsRedrawPolicy = .onSetNeedsDisplay
        attach(source)
        registerForDraggedTypes([.fileURL, .png, .tiff])   // p08: drop files/images → this pane's machine
    }
    required init?(coder: NSCoder) { fatalError() }

    deinit { detach() }

    /// The view currently subscribed per pane. A replacement view (theme / terminal-settings rebuild)
    /// subscribes before the old one is freed; the old view must not drop the new view's sink.
    nonisolated(unsafe) private static var owners: [String: ObjectIdentifier] = [:]
    private var subscribedId: String?

    private func detach() {
        guard let id = subscribedId else { return }
        subscribedId = nil
        if PaneView.owners[id] == ObjectIdentifier(self) {
            PaneView.owners[id] = nil
            source?.unsubscribe(pane: id)
        }
    }

    public func attach(_ s: FrameSource?) {
        detach()
        source = s
        guard let s, model.web == nil else { return }   // a web pane has no terminal frames
        let id = model.pane.string
        subscribedId = id
        PaneView.owners[id] = ObjectIdentifier(self)
        s.subscribe(pane: id) { [weak self] f in self?.apply(f) }
    }

    public func update(_ m: PaneModel) {
        let old = model
        model = m
        if old.pane != m.pane { attach(source) }
        if old != m { needsDisplay = true; syncWeb() }
    }

    /// Web panes (WebPane.swift): the panel loads once the pane is in the window's view tree (offscreen
    /// runs host the page in a separate window, found through the RootView above).
    public override func viewDidMoveToSuperview() {
        super.viewDidMoveToSuperview()
        if superview != nil { syncWeb() }
    }

    public override func setFrameSize(_ s: NSSize) {
        super.setFrameSize(s)
        layoutWeb()
    }

    /// Feed a frame (from the FrameSource). Invalidates only the changed rows.
    /// Called when the frame's selection changes (Z8 → Intent selection{pane,text}).
    public var onSelection: ((PaneRefModel, String) -> Void)?

    static let debugFrames = ProcessInfo.processInfo.environment["MMUX_DEBUG_FRAMES"] != nil
    public func apply(_ f: PaneFrameModel) {
        framesApplied += 1
        let oldSel = grid.selection
        let oldMR = grid.mouseReporting
        let changed = grid.apply(f)
        if PaneView.debugFrames, f.selection != nil || !grid.selection.isEmpty {
            fputs("paneview \(model.pane.string) sel=\(grid.selection) changed=\(String(describing: changed)) main=\(Thread.isMainThread)\n", stderr)
        }
        if grid.mouseReporting != oldMR { window?.invalidateCursorRects(for: superview?.superview ?? self) }
        if grid.selection != oldSel { onSelection?(model.pane, grid.selectedText()) }
        guard let changed else { needsDisplay = true; return }
        let o = termOrigin
        for y in changed {
            setNeedsDisplay(CGRect(x: 0, y: o.y + CGFloat(y) * renderer.metrics.cellH - 1, width: bounds.width,
                                   height: renderer.metrics.cellH + 2))
        }
    }

    /// Mock padding (14pt sides, 6pt under the header). Applied only while core's term_rect has no
    /// padding of its own (term_rect.x == rect.x); see FFI request "pane padding in geometry".
    public static let pad = CGSize(width: 14, height: 6)
    var padding: CGSize { model.term_rect.x == model.rect.x ? PaneView.pad : .zero }
    /// Y3: Ghostty cursor-style, font-thicken, background-opacity (window-padding is in core's term_rect).
    public var cursorStyle: String? { didSet { if oldValue != cursorStyle { needsDisplay = true } } }
    public var thicken = false { didSet { if oldValue != thicken { needsDisplay = true } } }
    public var bgOpacity: CGFloat = 1 { didSet { if oldValue != bgOpacity { needsDisplay = true } } }
    /// herdr `terminal_opacity` of the layout hosting this pane (1 outside herdr). Like bgOpacity it fades only the
    /// background: text, cursor and selection stay opaque and the herdr canvas shows through.
    public var hostOpacity: CGFloat = 1 { didSet { if oldValue != hostOpacity { needsDisplay = true } } }
    /// The background's alpha multiplier: Ghostty background-opacity × herdr terminal_opacity.
    var backgroundAlpha: CGFloat { min(1, max(0, bgOpacity * hostOpacity)) }

    static let stateFont = UITheme.sans(11.5, .medium)
    /// a10: the header's agent chip (`pane.agent:<host>/<pane>`) as last drawn (AgentBadges.swift).
    var agentChip: (String, CGRect)?
    var appBadges: [(String, CGRect)] = []   // f37: pane.appbadge:<app>/<host>/<pane> (AppContrib.swift)
    var humanEls: [(String, CGRect)] = []   // f52: pane.agenthuman:<sid> + pane.agentrelease:<sid>
    /// A6 pane state (core's overlay line): plain text in its meaning colour in the header (no pill).
    var stateText: String? { model.overlay ?? (model.exited ? "exited" : nil) }

    /// GH #26: the header text line, in this pane's coordinates. Core decides it (`header_mid`, one
    /// rule for terminal and web panes: the window's top chrome line, the inspector tab labels', for
    /// panes in the top row; the same offset in every other header), so neighbours in a split line up.
    /// No `header_mid` (an old core / a hand-made model): the header's middle.
    static func headerCenter(_ rect: CGRect, paneY: Double, headerMid: Double?) -> CGFloat {
        headerMid.map { CGFloat($0 - paneY) } ?? rect.midY
    }

    /// What fits in the header, right to left: state (always), diagnostics, zoom, branch (dropped first),
    /// then the cwd/path gets the rest and is truncated only when nothing else can go.
    public struct HeaderFit: Equatable {
        public var showBranch: Bool
        public var cwdMax: CGFloat
    }
    public static func fitHeader(left: CGFloat, right: CGFloat, cwdW: CGFloat, branchW: CGFloat?, fixedRightW: CGFloat) -> HeaderFit {
        let avail = right - fixedRightW - left
        if let b = branchW, cwdW + 12 + b <= avail { return HeaderFit(showBranch: true, cwdMax: avail - 12 - b) }
        return HeaderFit(showBranch: false, cwdMax: max(0, avail))
    }

    var termOrigin: CGPoint {
        CGPoint(x: model.term_rect.x - model.rect.x + padding.width, y: model.term_rect.y - model.rect.y + padding.height)
    }

    public override func draw(_ dirtyRect: NSRect) {
        let dirty = dirtyRect.intersection(bounds)
        // a pane outside the visible area (tiny windows) has a null dirty rect: Int(NaN) would trap below
        guard !dirty.isNull, !dirty.isEmpty, let ctx = NSGraphicsContext.current?.cgContext else { return }
        let t = theme
        let bga = backgroundAlpha
        if bga < 1 { ctx.clear(dirty) }
        Draw.fill(bounds, t["term"].withAlphaComponent(t["term"].alphaComponent * bga))
        // header (one quiet line)
        let h = model.header
        let hr = CGRect(x: model.header_rect.x - model.rect.x, y: model.header_rect.y - model.rect.y,
                        width: model.header_rect.w, height: model.header_rect.h)
        if dirty.intersects(hr) {
            let mid = PaneView.headerCenter(hr, paneY: model.rect.y, headerMid: model.header_mid)
            let mc = CSSColor.parse(h.machine_color)
            var x = hr.minX + 14
            // core dims machine_color itself when the host isn't connected (one source, ffi-api §7.1 #1)
            Draw.dot(mc, center: CGPoint(x: x + 3.5, y: mid))
            x += 7 + 8
            if model.web == nil {
                x = Draw.text(h.machine, x: x, midY: mid, font: UITheme.sans(11.5), color: model.focused ? t["fg"] : t["muted"]) + 8
            }
            var right = hr.maxX - 14
            // state: dot + text in the meaning colour, far right
            if let st = stateText {
                let c = t.color(model.overlay_color ?? "muted")
                let s = Draw.textRight(st, right: right, midY: mid, font: PaneView.stateFont, color: c)
                Draw.dot(c, center: CGPoint(x: s - 6 - 3, y: mid), d: 6)
                right = s - 6 - 6 - 12
            }
            // diagnostics badge (mock: red 2 / amber 1), info/hint only when nothing worse
            if let d = h.diagnostics {
                var parts: [(String, NSColor)] = []
                if d.error > 0 { parts.append(("✕ \(d.error)", t["err"])) }
                if d.warn > 0 { parts.append(("▲ \(d.warn)", t["warn"])) }
                if parts.isEmpty, let i = d.info, i > 0 { parts.append(("● \(i)", t["fn"])) }
                if parts.isEmpty, let hn = d.hint, hn > 0 { parts.append(("· \(hn)", t["muted"])) }
                for (txt, c) in parts.reversed() {
                    right = Draw.textRight(txt, right: right, midY: mid, font: UITheme.mono(11, .medium), color: c) - 8
                }
                if !parts.isEmpty { right -= 4 }
            }
            agentChip = AgentBadges.drawPaneChip(h.agent, right: right, minX: x + 40, midY: mid, theme: t).map { right = $0.minX - 12; return ("pane.agent:" + (model.id.hasPrefix("pane:") ? String(model.id.dropFirst(5)) : model.id), $0) }
            humanEls = AgentsView.drawPaneHuman(h.agent_human, right: &right, minX: x + 40, midY: mid, theme: t)   // f52: you have control + Release, left of the agent chip
            appBadges = AppContrib.drawPaneBadges(h.app_badges, right: &right, minX: x + 120, midY: mid, theme: t)   // f37: left of the agent chip
            if model.zoomed {
                right = Draw.textRight("zoomed", right: right, midY: mid, font: UITheme.sans(11), color: t["muted"]) - 12
            }
            let mf = model.web == nil ? UITheme.mono(11) : UITheme.sans(11.5)
            let modified = model.web == nil && h.cwd.hasSuffix(" ●")
            let base = modified ? String(h.cwd.dropLast(2)) : h.cwd
            let cwdW = Draw.width(base, mf) + (modified ? 14 : 0)
            let b = h.branch.flatMap { $0.isEmpty ? nil : $0 }
            let fit = PaneView.fitHeader(left: x, right: right, cwdW: cwdW, branchW: b.map { Draw.width($0, mf) }, fixedRightW: 0)
            if fit.showBranch, let b { Draw.textRight(b, right: right, midY: mid, font: mf, color: t["muted"]) }
            // editor label "nvim · file ●": the trailing ● (modified) in the text colour
            if modified {
                let e = Draw.text(base, x: x, midY: mid, font: mf, color: t["muted"], maxWidth: max(0, fit.cwdMax - 14))
                Draw.text("●", x: e + 5, midY: mid, font: UITheme.sans(8), color: model.focused ? t["fg"] : t["muted"])
            } else {
                Draw.text(base, x: x, midY: mid, font: mf, color: model.web != nil && model.focused ? t["fg"] : t["muted"], maxWidth: max(0, fit.cwdMax))
            }
        }
        // grid (dimmed when unfocused, mocks: .pane:not(.focus) .scr { opacity: .62 })
        ctx.saveGState()
        ctx.clip(to: CGRect(x: termOrigin.x, y: hr.maxY, width: max(0, bounds.width - termOrigin.x - padding.width),
                            height: bounds.height - hr.maxY))
        let alpha = (model.dimmed ? 0.62 : 1) * CGFloat(model.content_alpha ?? 1)
        if alpha < 1 { ctx.setAlpha(alpha); ctx.beginTransparencyLayer(auxiliaryInfo: nil) }
        var o = GridRenderer.Options()
        o.cursorFocused = model.focused
        o.cursorStyle = cursorStyle
        o.thicken = thicken
        o.hideCursor = model.isDeadEnd
        o.hollowColor = t.decor
        o.selectionBG = t["fg"].withAlphaComponent(0.18)
        if let sel = t.model.selection_bg { o.selectionBG = CSSColor.parse(sel) }
        if let c = t.model.cursor { o.cursorColor = CSSColor.parse(c) }
        let first = max(0, Int(((dirty.minY - termOrigin.y) / renderer.metrics.cellH).rounded(.down)))
        let last = min(grid.rows, Int(((dirty.maxY - termOrigin.y) / renderer.metrics.cellH).rounded(.up)) + 1)
        if first < last { renderer.draw(grid, at: termOrigin, in: ctx, options: o, rows: first..<last) }
        if alpha < 1 { ctx.endTransparencyLayer() }
        ctx.restoreGState()
        // hairline dividers (mocks: 1px --line between panes)
        if hairlineLeft { Draw.fill(CGRect(x: 0, y: 0, width: 1, height: bounds.height), t["line2"]) }
        if hairlineTop { Draw.fill(CGRect(x: 0, y: 0, width: bounds.width, height: 1), t["line2"]) }
        // focus line: 2px in the machine colour across the top
        if let fl = model.focus_line { Draw.fill(CGRect(x: 0, y: 0, width: bounds.width, height: 2), CSSColor.parse(fl)) }
        // mode outline (resize mode etc.), dashed, machine colour at 50%; 8pt clear of the first glyph column
        if let oc = outline {
            Draw.stroke(CGRect(x: 6, y: hr.maxY + 2, width: bounds.width - 12, height: bounds.height - hr.maxY - 8),
                        oc.withAlphaComponent(0.5), radius: 6, width: 1, dash: [4, 3])
        }
        // exited / dead: the next step as one dim line at the bottom (ids are click targets, core runs them)
        var els: [(String, CGRect)] = (agentChip.map { [$0] } ?? []) + appBadges + humanEls   // f37: + appBadges; f52: + humanEls
        if let acts = model.actions, !acts.isEmpty {
            let mid = bounds.height - 16
            var x = termOrigin.x
            let f = UITheme.sans(11.5)
            for (i, a) in acts.enumerated() {
                if i > 0 { x = Draw.text(" · ", x: x, midY: mid, font: f, color: t.decor) }
                let x0 = x
                for (j, k) in a.key.split(separator: " ").enumerated() { x = Draw.kbd(String(k), x: x + (j > 0 ? 3 : 0), midY: mid, theme: t) }
                x = Draw.text(" " + a.title, x: x, midY: mid, font: f, color: t["muted"])
                if let id = a.id { els.append((id, CGRect(x: x0, y: mid - 10, width: x - x0, height: 20))) }
            }
        }
        elements = els
    }

    // MARK: drop (p08, CONTRACTS §11): files / images dropped on a pane upload to its machine, then its paths are typed

    public override func draggingEntered(_ s: NSDraggingInfo) -> NSDragOperation {
        PasteBridge.wantsFiles(s.draggingPasteboard.types ?? [], drop: true) ? .copy : []
    }
    public override func performDragOperation(_ s: NSDraggingInfo) -> Bool {
        PasteBridge.paste(s.draggingPasteboard, pane: model.pane.string, drop: true)
    }
}
