// Agent badges (harness/agents/CONTRACTS.md §6, §8; a10 fills them): the sidebar session badge
// (`sidebar.agents:<host>/<session>`, `◆1 ●2`), the pane header chip (`pane.agent:<host>/<pane>`)
// and the status item (`status.agents`). Core computes the counts and text; these helpers only pick
// colours and measure.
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
    public init() {}
}

enum AgentBadges {
    /// The badge text to draw; nil = draw nothing.
    static func text(_ b: AgentBadgeModel?) -> String? {
        // stub: a10
        b?.text.flatMap { $0.isEmpty ? nil : $0 }
    }

    /// Colour for the badge's top state.
    static func color(_ b: AgentBadgeModel?, theme t: UITheme) -> NSColor {
        // stub: a10 (blocked = warn, working = accent, done = ok)
        t["muted"]
    }
}
