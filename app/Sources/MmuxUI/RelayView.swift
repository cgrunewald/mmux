// Relay inspector tab (docs/relay.html "UI"): nodes, bridges, live feed, rules, config error.
// Core builds every row (crates/mmux-model/src/relay.rs `RelayView`); this file only draws.
// stub: bead 16 (16-swift-ui) draws the real tab; today it is a placeholder line.
import AppKit

/// Core `InspectorContentView::Relay` body (field names mirror core JSON). Every field is
/// optional so older and newer cores decode.
public struct RelayModel: Codable, Equatable, Sendable {
    /// `Relay · 3 nodes · 2 bridges`
    public var header: String?
    public var rules: [String]?
    public var config_error: String?
}

/// Draws a `RelayModel` into the inspector content view.
struct RelayView {
    let model: RelayModel

    /// One pass measures (draw: false) and draws; returns the bottom y.
    func layout(y: CGFloat, width: CGFloat, theme t: UITheme, draw: Bool, els: inout [(String, CGRect)]) -> CGFloat {
        let lh: CGFloat = 22
        if draw { Draw.text("Relay", x: 16, midY: y + lh / 2, font: UITheme.sans(12.5), color: t["muted"], maxWidth: max(0, width - 32)) } // stub: bead 16
        return y + lh + 8
    }
}
