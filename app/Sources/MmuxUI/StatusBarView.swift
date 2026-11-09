// A4 status bar: keyboard state on the left (pending prefix pill, mode, next keys) or the
// "driving" line (Z4); focused pane's machine + branch on the right (§12).
import AppKit

public final class StatusBarView: ChromeView {
    public var model: StatusModel? { didSet { if oldValue != model { needsDisplay = true } } }
    /// vm.mode (shown when status.mode is nil, e.g. "main").
    public var modeName: String = "main" { didSet { if oldValue != modeName { needsDisplay = true } } }
    /// Driving agent colour (theme `fn`).
    public override func draw(_ dirty: NSRect) {
        let t = theme
        Draw.fill(bounds, t["term"])
        Draw.fill(CGRect(x: 0, y: 0, width: bounds.width, height: 1), t["line"])
        guard let s = model else { elements = [("status", bounds)]; return }
        var hintEls: [(String, CGRect)] = []
        let mid = bounds.midY + 0.5
        var x: CGFloat = 12
        let small = UITheme.sans(11.5)
        // right side first so the left side can stop before it
        var ctxParts: [String] = []
        if let m = s.machine { ctxParts.append(m.name) }
        if let b = s.branch { ctxParts.append(b) }
        if let a = s.ahead { ctxParts.append(a) }
        let ctxText = s.context ?? ctxParts.joined(separator: " · ")
        // relay item (docs/relay.html): left of the context, same mono/muted styling; a config error ends in `!` (err)
        let relayText = s.relay.flatMap { $0.isEmpty ? nil : $0 }
        let ctxW = ctxText.isEmpty ? 0 : Draw.width(ctxText, UITheme.mono(11)) + 13
        let relayW = relayText.map { Draw.width($0, UITheme.mono(11)) + 18 } ?? 0
        // agents item (harness/agents/CONTRACTS.md §8 `status.agents`, click = `agents open`): left of relay + context
        let agentsText = s.agents.flatMap { $0.isEmpty ? nil : $0 }
        let agentsW = agentsText.map { Draw.width($0, UITheme.mono(11)) + 18 } ?? 0
        let appsW = AppContrib.statusWidth(s.apps)   // f37: app status items (status.app:<app>)
        let leftLimit = bounds.width - 12 - ctxW - relayW - agentsW - appsW - 24   // f37: - appsW
        if let d = s.driving {
            let fnc = t.agent
            Draw.dot(fnc, center: CGPoint(x: x + 3.5, y: mid))
            x += 7 + 8
            // render the literal "esc" as a key cap
            let parts = d.components(separatedBy: " esc ")
            x = Draw.text(parts[0], x: x, midY: mid, font: small, color: fnc)
            if parts.count > 1 {
                x = Draw.kbd("esc", x: x + 4, midY: mid, theme: t)
                x = Draw.text(" " + parts[1...].joined(separator: " esc "), x: x, midY: mid, font: small, color: fnc)
            }
            x += 14
        } else {
            if let p = s.pending {
                let f = UITheme.mono(11)
                let w = Draw.width(p, f) + 12
                let r = CGRect(x: x, y: mid - 8, width: w, height: 16)
                Draw.fill(r, t["sel"], radius: 4)
                Draw.text(p, x: x + 6, midY: mid, font: f, color: t["fg"])
                x += w + 8
            }
            let modeColor = s.mode != nil ? (s.machine.map { t.readable(CSSColor.parse($0.color), on: t["term"]) } ?? t["muted"]) : t["muted"]   // fu-ui: machine colour as text ≥ 4.5:1
            x = Draw.text(s.mode ?? s.mode_label.flatMap { $0.isEmpty ? nil : $0 } ?? modeName, x: x, midY: mid, font: small, color: modeColor)
            if !s.hints.isEmpty {
                x += 8
                for (i, h) in s.hints.enumerated() {
                    let need = h.key.split(separator: " ").reduce(CGFloat(0)) { $0 + Draw.width(String($1), UITheme.mono(10.5)) + 11 }
                        + Draw.width(" " + h.title, small) + Draw.width(" · ", small)
                    if x + need > leftLimit { x = Draw.text(" · …", x: x, midY: mid, font: small, color: t.decor); break }
                    if i > 0 { x = Draw.text(" · ", x: x, midY: mid, font: small, color: t.decor) }
                    let hintX = x
                    let keys = h.key.split(separator: " ").map(String.init)
                    for (j, k) in keys.enumerated() {
                        x = Draw.kbd(k, x: x + (j > 0 ? 3 : 0), midY: mid, theme: t)
                    }
                    x = Draw.text(" " + h.title, x: x, midY: mid, font: small, color: t["muted"])
                    if h.command != nil {
                        hintEls.append(("status.hint:\(i)", CGRect(x: hintX - 3, y: 0, width: x - hintX + 6, height: bounds.height)))
                    }
                }
            }
            if let k = s.keys_to { x = Draw.text(k, x: x + 14, midY: mid, font: small, color: t["muted"]) }
            x += 14
        }
        if let say = s.say { Draw.text(say, x: x, midY: mid, font: small, color: t["muted"], maxWidth: bounds.width / 2 - x) }
        // right: machine · branch · ahead
        var ctxStart = bounds.width - 12
        if !ctxText.isEmpty {
            let start = Draw.textRight(ctxText, right: bounds.width - 12, midY: mid,
                                       font: UITheme.mono(11), color: t["muted"])
            if let m = s.machine { Draw.dot(CSSColor.parse(m.color), center: CGPoint(x: start - 6 - 3.5, y: mid)) }
            ctxStart = start - (s.machine != nil ? 13 : 0)
        }
        var agentsEnd = ctxStart - (ctxText.isEmpty ? 0 : 18)
        if let rt = relayText {
            let f = UITheme.mono(11)
            let bang = rt.hasSuffix(" !")
            let body = bang ? String(rt.dropLast(2)) : rt
            let end = ctxStart - (ctxText.isEmpty ? 0 : 18)
            var r = end
            if bang { r = Draw.textRight(" !", right: r, midY: mid, font: f, color: t["err"]) }
            let start = Draw.textRight(body, right: r, midY: mid, font: f, color: t["muted"])
            hintEls.append(("status.relay", CGRect(x: start - 4, y: 0, width: end - start + 8, height: bounds.height)))
            agentsEnd = start - 18
        }
        var appsRight = agentsEnd   // f37
        if let start = AgentBadges.drawStatus(agentsText, right: agentsEnd, midY: mid, theme: t) {
            let end = agentsEnd
            hintEls.append(("status.agents", CGRect(x: start - 4, y: 0, width: end - start + 8, height: bounds.height)))
            appsRight = start - 18   // f37
        }
        hintEls += AppContrib.drawStatus(s.apps, right: appsRight, minX: x + 12, height: bounds.height, midY: mid, theme: t).els   // f37
        elements = [("status", bounds)] + hintEls
    }
}
