// The Apps inspector tab (harness/apps/CONTRACTS.md §12): one row per fleet app, its instances
// (`<app>/<role>@<node>`), actions (restart, logs, rollback, rm, panel) and instance logs.
// Core builds `InspectorContentView::Apps` (crates/mmux-model/src/apps.rs); element ids are core's
// (`insp.apps.row:<app>`, `insp.apps.instance:<key>`, `insp.apps.action:<a>:<target>`,
// `insp.apps.logs:<key>`, `insp.apps.empty`).
// f01c: decoding only; drawing is f35's (`// stub: f35`).
import AppKit

/// Core `AppsView` (field names mirror core JSON). Every field is optional so older and newer
/// cores decode.
public struct AppsViewModel: Codable, Equatable, Sendable {
    public struct Action: Codable, Equatable, Sendable {
        public var id: String
        public var label: String?
        /// The command a click runs.
        public var command: String?
    }
    public struct Logs: Codable, Equatable, Sendable {
        public var id: String
        public var lines: [String]?
    }
    public struct Instance: Codable, Equatable, Sendable {
        public var id: String
        /// `<app>/<role>@<node>`
        public var key: String?
        public var state: String?
        public var label: String?
        public var old_daemon: Bool?
        public var actions: [Action]?
        public var logs: Logs?
    }
    public struct Row: Codable, Equatable, Sendable {
        public var id: String
        public var app: String?
        /// running | degraded | failed | consent
        public var state: String?
        public var title: String?
        public var detail: String?
        public var instances: [Instance]?
        public var actions: [Action]?
    }
    public struct Empty: Codable, Equatable, Sendable {
        public var title: String?
        public var detail: String?
    }
    public var header: String?
    public var rows: [Row]?
    public var empty: Empty?
    public init() {}
}

/// Draws an `AppsViewModel` into the inspector content view.
struct AppsView {
    let model: AppsViewModel

    /// One pass measures (draw: false) and draws; returns the bottom y.
    func layout(y y0: CGFloat, width w: CGFloat, theme t: UITheme, draw: Bool, els: inout [(String, CGRect)]) -> CGFloat {
        _ = (w, t, draw, els)
        return y0 // stub: f35
    }

    /// A click on an Apps element (`insp.apps.*`). Returns true when it took the click.
    @discardableResult
    static func click(_ id: String?, model: AppsViewModel?, sink: CoreSink?) -> Bool {
        _ = (id, model, sink)
        return false // stub: f35 (core's click_element routes insp.apps.* today)
    }
}
