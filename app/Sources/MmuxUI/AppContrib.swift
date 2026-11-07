// App contributions on the Mac (harness/apps/CONTRACTS.md §0.6, §12): status-bar items
// (`status.app:<app>`, label = the `[ui] status` reply), pane badges
// (`pane.appbadge:<app>/<host>/<pane>`), palette commands (core's palette) and notifications.
// f01c: decode types and the notify entry point; drawing is f37's (`// stub: f37`).
import AppKit

/// Core `StatusView.apps` entry.
public struct AppStatusItemModel: Codable, Equatable, Sendable {
    public var id: String
    public var app: String?
    public var label: String?
    /// What a click runs.
    public var command: String?
}

/// Core `PaneHeader.app_badges` entry.
public struct AppBadgeModel: Codable, Equatable, Sendable {
    public var id: String
    public var app: String?
    public var label: String?
}

public enum AppContrib {
    /// `app_notify` callback kind (Effect::AppNotify JSON `{app, title, body}`).
    public static func notify(_ json: String) {
        _ = json // stub: f37
    }
}
