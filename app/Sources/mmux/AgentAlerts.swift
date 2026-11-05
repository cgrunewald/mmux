// Agent notifications and the dock badge (harness/agents/CONTRACTS.md §7; a12 fills it): core decides
// (Effect::AgentAlert / Effect::DockBadge), this posts. `MMUX_ALERTS=log` + `MMUX_ALERT_LOG=<file>`:
// one JSON line per alert instead of a notification (ui-test).
import AppKit

enum AgentAlerts {
    /// `json` = core's `Effect::AgentAlert` (`{id, key, pane, title, body, state, sound}`).
    static func post(_ json: String) {
        // stub: a12 (UNUserNotificationCenter, thread id = key, sound; MMUX_ALERTS=log)
        if ProcessInfo.processInfo.environment["MMUX_DEBUG_AGENTS"] != nil {
            fputs("mmux: agent alert \(json)\n", stderr)
        }
    }

    /// Set (non-nil) or clear (nil) the dock badge.
    static func dockBadge(_ text: String?) {
        // stub: a12 (NSApp.dockTile.badgeLabel)
        if ProcessInfo.processInfo.environment["MMUX_DEBUG_AGENTS"] != nil {
            fputs("mmux: dock badge \(text ?? "-")\n", stderr)
        }
    }
}
