// Agent badges (harness/agents/CONTRACTS.md §6, §8): the sidebar session badge
// (`sidebar.agents:<host>/<session>`, `◆1 ●2`), the pane header chip (`pane.agent:<host>/<pane>`)
// and the status item (`status.agents`). Core computes the counts and text; these helpers pick theme
// colours per state, measure, draw, and return the frames the views report (ctl find / click by id).
import AppKit

/// Core `AgentBadge` (field names mirror core JSON; all optional).
public struct AgentBadgeModel: Codable, Equatable, Sendable {
    public var working: Int?
    public var blocked: Int?
    public var done: Int?
    public var idle: Int?
    /// working | blocked | idle | done: the state that wins.
    public var top: String?
    /// `◆1 ●2` / `claude · needs you · 1m`
    public var text: String?
    /// (ext) pane chip: the state's source (`osc` | `hook` | `screen` | `process`); `screen` = heuristic.
    public var source: String? = nil
    /// (ext) pane chip: the state is a guess from the screen (drawn dimmer, `~` prefix).
    public var heuristic: Bool? = nil
    public init() {}
}

enum AgentBadges {
    static let font = UITheme.mono(11, .medium)

    /// The badge text to draw; nil = draw nothing.
    static func text(_ b: AgentBadgeModel?) -> String? {
        b?.text.flatMap { $0.isEmpty ? nil : $0 }
    }

    /// Theme token for a state: blocked = warn, working = fn (the accent), done = ok, idle = faint.
    static func token(_ state: String?) -> String {
        switch state {
        case "blocked": return "warn"
        case "working": return "fn"
        case "done": return "ok"
        default: return "faint"
        }
    }

    /// State for a badge glyph (`◆` blocked, `●` working, `✓` done, `○` idle).
    static func state(glyph: Character?) -> String? {
        switch glyph {
        case "◆": return "blocked"
        case "●": return "working"
        case "✓": return "done"
        case "○": return "idle"
        default: return nil
        }
    }

    /// Colour for the badge's top state.
    static func color(_ b: AgentBadgeModel?, theme t: UITheme) -> NSColor {
        t[token(b?.top)]
    }

    static func isHeuristic(_ b: AgentBadgeModel) -> Bool {
        b.heuristic == true || b.source == "screen"
    }

    /// `◆1 ●2 ✓1` → one coloured segment per state; `●` pulses (alpha from the sidebar's pulse phase).
    static func segments(_ text: String, theme t: UITheme, pulse: CGFloat) -> [(String, NSColor)] {
        text.split(separator: " ").map { part in
            let st = state(glyph: part.first)
            var c = t[token(st)]
            if st == "working" { c = c.withAlphaComponent(1 - 0.65 * pulse) }
            return (String(part), c)
        }
    }

    static func width(_ segs: [(String, NSColor)]) -> CGFloat {
        guard !segs.isEmpty else { return 0 }
        return segs.reduce(0) { $0 + Draw.width($1.0, font) } + CGFloat(segs.count - 1) * 6
    }

    /// Sidebar session badge, right-aligned at `right`. Returns its rect (nil = nothing to draw).
    @discardableResult
    static func drawSession(_ b: AgentBadgeModel?, right: CGFloat, midY: CGFloat, theme t: UITheme, pulse: CGFloat) -> CGRect? {
        guard let s = text(b) else { return nil }
        let segs = segments(s, theme: t, pulse: pulse)
        let w = width(segs)
        var x = right - w
        for (i, (txt, c)) in segs.enumerated() {
            x = Draw.text(txt, x: x, midY: midY, font: font, color: c) + (i < segs.count - 1 ? 6 : 0)
        }
        return CGRect(x: right - w - 3, y: midY - 8, width: w + 6, height: 16)
    }

    /// Width the session badge needs (0 = none).
    static func sessionWidth(_ b: AgentBadgeModel?, theme t: UITheme) -> CGFloat {
        text(b).map { width(segments($0, theme: t, pulse: 0)) } ?? 0
    }

    /// Pane header chip `claude · needs you · 1m`, right-aligned at `right` in the state colour on a quiet pill.
    /// A heuristic (screen) state is drawn dimmer with a `~`. Skipped (nil) when it can't fit right of `minX`.
    static func drawPaneChip(_ b: AgentBadgeModel?, right: CGFloat, minX: CGFloat, midY: CGFloat, theme t: UITheme) -> CGRect? {
        guard let b, let s = text(b) else { return nil }
        let guess = isHeuristic(b)
        let label = guess ? "~" + s : s
        let f = UITheme.mono(11)
        let w = Draw.width(label, f) + 14
        guard right - w >= minX else { return nil }
        let r = CGRect(x: right - w, y: midY - 9, width: w, height: 18)
        var c = color(b, theme: t)
        if guess { c = c.withAlphaComponent(0.6) }
        Draw.fill(r, c.withAlphaComponent(guess ? 0.08 : 0.14), radius: 9)
        Draw.text(label, x: r.minX + 7, midY: midY, font: f, color: c)
        return r
    }

    /// Status item `◆ 1 needs you · ● 3 working`, right-aligned at `right`; each part in its state colour.
    /// Returns where it starts (nil = nothing drawn).
    static func drawStatus(_ text: String?, right: CGFloat, midY: CGFloat, theme t: UITheme) -> CGFloat? {
        guard let text, !text.isEmpty else { return nil }
        let f = UITheme.mono(11)
        let parts = text.components(separatedBy: " · ")
        var r = right
        for (i, p) in parts.enumerated().reversed() {
            r = Draw.textRight(p, right: r, midY: midY, font: f, color: t[token(state(glyph: p.first))])
            if i > 0 { r = Draw.textRight(" · ", right: r, midY: midY, font: f, color: t["faint"]) }
        }
        return r
    }
}
