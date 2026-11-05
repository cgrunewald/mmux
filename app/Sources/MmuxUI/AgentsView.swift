// Agents inspector tab (harness/agents/CONTRACTS.md §6, §8; a11 fills it): filters, one row per agent,
// legacy banners, the empty state. Core builds every row (crates/mmux-model/src/agents.rs `AgentsView`);
// this file only draws it and reports each element's rect under the model's id
// (`insp.agents.filter:<f>`, `insp.agents.row:<host>/<pane>`, `insp.agents.legacy:<host>`, `insp.agents.empty`).
import AppKit

/// Core `InspectorContentView::Agents` body (field names mirror core JSON). Every field is
/// optional so older and newer cores decode.
public struct AgentsViewModel: Codable, Equatable, Sendable {
    public struct Filter: Codable, Equatable, Sendable {
        public var id: String
        /// all | needs | working | done | idle
        public var filter: String?
        public var label: String?
        public var count: Int?
        public var active: Bool?
    }
    public struct Row: Codable, Equatable, Sendable {
        public var id: String
        public var key: String?
        public var host: String?
        public var label: String?
        /// working | blocked | idle | done
        public var state: String?
        public var status: String?
        public var detail: String?
        public var seen: Bool?
        public var heuristic: Bool?
        public var legacy: Bool?
    }
    public struct Legacy: Codable, Equatable, Sendable {
        public var id: String
        public var host: String?
        public var text: String?
    }
    public var header: String?
    public var filter: String?
    public var filters: [Filter]?
    public var rows: [Row]?
    public var legacy: [Legacy]?
    public var empty: EmptyStateModel?
    public init() {}
}

/// Draws an `AgentsViewModel` into the inspector content view.
struct AgentsView {
    let model: AgentsViewModel

    static let pad: CGFloat = 16

    /// One pass measures (draw: false) and draws; returns the bottom y.
    func layout(y y0: CGFloat, width w: CGFloat, theme t: UITheme, draw: Bool, els: inout [(String, CGRect)]) -> CGFloat {
        // stub: a11 (filters, rows, legacy banners)
        let title = model.empty?.title ?? model.header ?? "Agents"
        let r = CGRect(x: AgentsView.pad, y: y0 + 8, width: max(0, w - 2 * AgentsView.pad), height: 24)
        if draw { Draw.text(title, x: r.minX, midY: r.midY, font: UITheme.sans(12), color: t["muted"]) }
        if model.empty != nil { els.append(("insp.agents.empty", r)) }
        return r.maxY + 8
    }
}
