// App web panels (harness/apps/CONTRACTS.md §12.2): a sandboxed WKWebView per
// `InspectorContentView::AppPanel{app, panel}`, loaded from `mmux-app://<app>/<entry>` (non-persistent
// data store, content rule list blocking every other origin, CSP, no network), with
// app/Resources/mmux-app-bridge.js injected at document start. Bridge messages go to core
// (mmux-ffi webpanel.rs, the enforcement point); replies come back as the `app_panel_reply`
// callback kind → `window.__mmuxAppReply(id, ok, value)`.
// f01c: an empty view and the decode types; the web view is f36's (`// stub: f36`).
import AppKit

/// Core `InspectorContentView::AppPanel` (`{"type": "app_panel", "app", "panel"}`).
public struct AppPanelModel: Codable, Equatable, Sendable {
    public var app: String
    public var panel: String
    /// Element id `apppanel:<app>/<panel>`.
    public var id: String { "apppanel:\(app)/\(panel)" }
}

/// The panel's host view (empty until f36).
public final class WebPanelView: NSView {
    public private(set) var panel: AppPanelModel?

    public func show(_ p: AppPanelModel?) {
        panel = p // stub: f36
    }

    /// `app_panel_reply` callback kind (Effect::AppPanelReply JSON `{panel, id, json}`).
    public static func reply(_ json: String) {
        _ = json // stub: f36
    }
}
