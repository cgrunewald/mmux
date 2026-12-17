// Typed mirror of mmux_model::view::ViewModel (crates/mmux-model/src/view.rs).
// Colors are CSS-ish strings: "#rrggbb" or "#rrggbbaa".
import Foundation

public typealias Color = String

public struct MachineDot: Codable, Equatable, Sendable { public var name: String; public var color: Color }

public struct PaneHeader: Codable, Equatable, Sendable {
    public var machine: String
    public var machine_color: Color
    public var cwd: String
    public var branch: String?
    public var title: String
}

public struct PaneView: Codable, Equatable, Sendable {
    /// Element id `pane:<host>/<pane-id>`.
    public var id: String
    public var pane: PaneRef
    public var rect: RectF
    public var header_rect: RectF
    /// GH #26: the header text line's y (window points), the same rule for terminal and web panes.
    public var header_mid: Double?
    public var term_rect: RectF
    public var cols: UInt16, rows: UInt16
    public var focused: Bool
    public var dimmed: Bool
    public var zoomed: Bool
    public var focus_line: Color?
    public var header: PaneHeader
    public var exited: Bool
}

public struct HandleView: Codable, Equatable, Sendable {
    public var path: [Int]
    public var boundary: Int
    /// "h" | "v"
    public var axis: String
    public var rect: RectF
}

public struct TabView: Codable, Equatable, Sendable {
    public var id: String, name: String
    public var index: Int
    public var active: Bool
}

public struct WindowView: Codable, Equatable, Sendable {
    public var id: UInt64
    public var workspace: String
    public var tabs: [TabView]
    public var panes: [PaneView]
    public var handles: [HandleView]
    public var sidebar_rect: RectF?
    public var inspector_rect: RectF?
    public var status_rect: RectF
    public var tabs_rect: RectF
    public var pane_area: RectF
}

public struct WorkspaceRow: Codable, Equatable, Sendable {
    public var id: String, index: String, name: String
    public var active: Bool
    public var panes: Int
    public var color: Color?
}

public struct SessionRow: Codable, Equatable, Sendable {
    public var id: String
    public var glyph: String
    /// running | waiting | done | idle
    public var status: String
    public var status_color: Color?
    public var pulse: Bool
    public var name: String
    public var branch: String?
    public var host_dots: [MachineDot]
    public var active: Bool
    /// GH #27: app panels nested under a session row (web rows, `sidebar.session:web/<pane>`); absent = none.
    public var panels: [SessionRow]? = nil
}

public struct HostRow: Codable, Equatable, Sendable {
    public var id: String, name: String
    public var color: Color
    public var state: String
    public var latency: String?
}

public struct SidebarView: Codable, Equatable, Sendable {
    public var visible: Bool, right: Bool
    public var workspaces: [WorkspaceRow]
    public var sessions: [SessionRow]
    public var hosts: [HostRow]
}

public struct KeyHint: Codable, Equatable, Sendable { public var key: String; public var title: String }

public struct StatusView: Codable, Equatable, Sendable {
    public var mode: String?
    public var pending: String?
    public var hints: [KeyHint]
    public var keys_to: String?
    public var driving: String?
    public var say: String?
    public var machine: MachineDot?
    public var branch: String?
}

public struct WhichKeyGroup: Codable, Equatable, Sendable { public var title: String; public var entries: [KeyHint] }
public struct WhichKeyView: Codable, Equatable, Sendable { public var sequence: String; public var groups: [WhichKeyGroup] }

public struct PaletteRowView: Codable, Equatable, Sendable {
    public var id: String
    /// key_lookup | command | pane | worktree
    public var kind: String
    public var title: String
    public var subtitle: String
    public var binding: String?
    public var host: String?
    public var score: Int64
    public var color: Color?
}

public struct PaletteView: Codable, Equatable, Sendable {
    public var query: String
    public var items: [PaletteRowView]
    public var selected: Int
}

public struct InspectorTabView: Codable, Equatable, Sendable {
    public var id: String, title: String, kind: String, host: String
    public var color: Color
    public var pinned: Bool, follow: Bool, active: Bool
    public var uri: String
}

public struct InspectorView: Codable, Equatable, Sendable { public var visible: Bool; public var tabs: [InspectorTabView] }

public struct ToastView: Codable, Equatable, Sendable {
    public var id: UInt64
    public var text: String
    /// info | warn | error
    public var level: String
}

public struct DrivingView: Codable, Equatable, Sendable {
    public var agent: String
    /// [x, y] in window points
    public var pointer: [Double]?
    public var ripple: Bool
}

public struct ConnectStepView: Codable, Equatable, Sendable {
    public var name: String
    /// done | active | pending | failed
    public var state: String
}

public struct ConnectView: Codable, Equatable, Sendable {
    public var id: String, host: String
    public var color: Color
    public var steps: [ConnectStepView]
    public var prompt: String?
    public var secret: Bool
}

public struct Theme: Codable, Equatable, Sendable {
    public var name: String
    /// light | dark
    public var appearance: String
    /// Interface tokens (CSS variables of docs/mocks.html): term, side, fg, ...
    public var ui: [String: Color]
    public var machine: [Color]
    public var ansi: [Color]
    public var background: Color
    public var foreground: Color
    public var cursor: Color?
    public var selection_bg: Color?
    public var selection_fg: Color?
}

/// Everything Swift draws. Kept up to date from `StateDiff`s by `ViewModelStore`.
public struct ViewModel: Codable, Equatable, Sendable {
    public var windows: [WindowView]
    public var sidebar: SidebarView
    public var status: StatusView
    public var which_key: WhichKeyView?
    public var palette: PaletteView?
    public var inspector: InspectorView
    public var toasts: [ToastView]
    public var driving: DrivingView?
    public var connect: ConnectView?
    public var theme: Theme
    public var host_colors: [String: Color]
    /// `focus` in when-expressions: pane | sidebar | palette | inspector:<kind> | sheet | ...
    public var focus: String
    public var mode: String
}

/// `on_state` payload.
public struct StateDiff: Codable, Sendable {
    public var seq: UInt64
    public var full: Bool
    /// Changed top-level ViewModel sections (keys are ViewModel field names).
    public var changed: [String: JSONValue]
}

/// Merges StateDiffs into a full ViewModel.
public final class ViewModelStore {
    public private(set) var sections: [String: JSONValue] = [:]
    public private(set) var model: ViewModel?
    public init() {}
    /// Apply a diff; returns the changed section names.
    @discardableResult
    public func apply(_ d: StateDiff) throws -> Set<String> {
        if d.full { sections = [:] }
        for (k, v) in d.changed { sections[k] = v }
        model = try JSONValue.object(sections).decode(ViewModel.self)
        return Set(d.changed.keys)
    }
}
