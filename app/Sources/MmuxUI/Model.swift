// Plain Swift structs the views draw. Field names mirror core's view-model JSON
// (crates/mmux-model/src/view.rs) so the adapter is a JSON decode, not a translation.
// Fields marked "(ext)" are not (yet) produced by core; they decode as nil/empty when absent
// and are listed as FFI requests in docs/proof/A1.txt.
import Foundation

public typealias CSS = String

public struct Rect: Codable, Equatable, Hashable, Sendable {
    public var x: Double, y: Double, w: Double, h: Double
    public init(x: Double, y: Double, w: Double, h: Double) { self.x = x; self.y = y; self.w = w; self.h = h }
    public static let zero = Rect(x: 0, y: 0, w: 0, h: 0)
    public var cg: CGRect { CGRect(x: x, y: y, width: w, height: h) }
    public init(_ r: CGRect) { x = r.origin.x; y = r.origin.y; w = r.size.width; h = r.size.height }
}

public struct Dot: Codable, Equatable, Sendable {
    public var name: String
    public var color: CSS
    public init(name: String, color: CSS) { self.name = name; self.color = color }
}

public struct PaneRefModel: Codable, Equatable, Hashable, Sendable {
    public var host_id: String
    public var pane_id: String
    public var string: String { "\(host_id)/\(pane_id)" }
}

public struct PaneHeaderModel: Codable, Equatable, Sendable {
    public var machine: String
    public var machine_color: CSS
    public var cwd: String
    public var branch: String?
    public var title: String
    /// nvim diagnostics badge for the open buffer (absent when clean).
    public var diagnostics: DiagBadge?
    /// Agent chip (`pane.agent:<host>/<pane>`); absent = no agent (AgentBadges.swift).
    public var agent: AgentBadgeModel? = nil
    /// App badges (`pane.appbadge:<app>/<host>/<pane>`; AppContrib.swift); absent = none.
    public var app_badges: [AppBadgeModel]? = nil
    /// f52: a human has control of this pane's agent session (`pane.agenthuman:<sid>`, Release `pane.agentrelease:<sid>`).
    public var agent_human: AgentsViewModel.Human? = nil   // f52
}

public struct DiagBadge: Codable, Equatable, Sendable {
    public var error: Int
    public var warn: Int
    public var info: Int?
    public var hint: Int?
}

public struct PaneModel: Codable, Equatable, Sendable {
    public var id: String
    public var pane: PaneRefModel
    public var rect: Rect
    public var header_rect: Rect
    /// GH #26: the header text line's y in window points (core's one rule for every pane kind).
    public var header_mid: Double? = nil
    public var term_rect: Rect
    public var cols: Int, rows: Int
    public var focused: Bool
    public var dimmed: Bool
    public var zoomed: Bool
    public var focus_line: CSS?
    public var header: PaneHeaderModel
    public var exited: Bool
    /// (ext) "live" | "stale" | "reconnecting" | "dead" — connection state of the pane's host (A6).
    public var conn: String?
    /// (ext) One line shown over a stale/dead/exited pane, e.g. "atlas unreachable · retrying in 4s".
    public var overlay: String?
    /// (ext) colour token / CSS for the overlay text (meaning colour: warn for stale, err for dead).
    public var overlay_color: String?
    /// A6: opacity of the terminal contents (core fades stale / reconnecting / dead screens).
    public var content_alpha: Double? = nil
    /// Final fix (ffi-api §7 S→R4): next steps for an exited/dead pane, e.g. ⏎ restart · ⌃S x close.
    public var actions: [PaneActionModel]? = nil
    /// A web pane (docs/apps.md §8): the app panel shown in the pane instead of a terminal (WebPane.swift).
    public var web: AppPanelModel? = nil
    /// GH #29: while pane hints are up (⌃S q), the number that focuses this pane (drawn big over it).
    public var hint: String? = nil
    /// The pane's program is gone (exited, or its host is dead): no live cursor.
    public var isDeadEnd: Bool { exited || conn == "dead" }
}

public struct PaneActionModel: Codable, Equatable, Sendable {
    /// Optional click target (core's KeyHint has none: the keys are live, ⏎ restarts).
    public var id: String?
    public var key: String
    public var title: String
    public init(id: String? = nil, key: String, title: String) { self.id = id; self.key = key; self.title = title }
}

public struct HandleModel: Codable, Equatable, Sendable {
    public var path: [Int]
    public var boundary: Int
    public var axis: String
    public var rect: Rect
    public var elementId: String { "handle:\(path.map(String.init).joined(separator: "."))-\(boundary)" }
}

public struct TabModel: Codable, Equatable, Sendable {
    public var id: String, name: String
    public var index: Int
    public var active: Bool
}

public struct SidebarScrollModel: Codable, Equatable, Sendable {
    public var offset: CGFloat
    public var footer_top: CGFloat
    public var host_offset: CGFloat
}

public struct WindowModel: Codable, Equatable, Sendable {
    public var id: UInt64
    public var workspace: String
    public var tabs: [TabModel]
    public var panes: [PaneModel]
    public var handles: [HandleModel]
    public var sidebar_rect: Rect?
    public var sidebar_scroll: SidebarScrollModel? = nil
    public var inspector_rect: Rect?
    public var status_rect: Rect
    public var tabs_rect: Rect
    public var pane_area: Rect
    /// M11: the workspace has no panes — draw centred in pane_area.
    public var empty: EmptyStateModel? = nil
}

public struct EmptyStateModel: Codable, Equatable, Sendable {
    public var title: String
    public var detail: String?
    public var hints: [KeyHintModel]?
}

public struct WorkspaceRowModel: Codable, Equatable, Sendable {
    public var id: String, index: String, name: String
    public var active: Bool
    public var panes: Int
    public var color: CSS?
    /// (ext) binding shown on hover, e.g. "⌃⌥1".
    public var binding: String?
}

public struct SessionRowModel: Codable, Equatable, Sendable {
    public var id: String
    public var glyph: String
    public var status: String
    public var status_color: CSS?
    public var pulse: Bool
    public var name: String
    public var branch: String?
    public var host_dots: [Dot]
    public var active: Bool
    /// (ext) owning workspace row id; rows without it are listed under the active workspace.
    public var workspace: String?
    /// (ext) extra detail after the branch, e.g. "needs input".
    /// "needs input" (waiting sessions): shown first on the second line, in the status colour (V-r2 N1).
    public var attention: String? = nil
    public var detail: String?
    /// Agents badge (`sidebar.agents:<host>/<session>`, `◆1 ●2`); absent = no agents.
    public var agents: AgentBadgeModel? = nil
    /// GH #27: session rows: the app panels mounted in the session's tabs (`kind: web` rows, ids
    /// `sidebar.session:web/<pane>`), drawn as one quiet line each under the row; absent = none.
    public var panels: [SessionRowModel]? = nil
    /// GH #29: while the prefix is pending, the key that selects this row (`1` for ⌃S 1): a chip over the glyph.
    public var key_hint: String? = nil
}

public struct HostRowModel: Codable, Equatable, Sendable {
    public var id: String, name: String
    public var color: CSS
    public var state: String
    public var latency: String?
    /// (ext) latency text colour (meaning colour for errors / connecting).
    public var latency_color: CSS?
    /// (ext) dimmed row (offline).
    public var dim: Bool?
}

public struct SidebarModel: Codable, Equatable, Sendable {
    public var visible: Bool, right: Bool
    public var workspaces: [WorkspaceRowModel]
    public var sessions: [SessionRowModel]
    public var hosts: [HostRowModel]
    /// (ext) G5 tree rows (Hosts › Repos › Worktrees › Sessions); drawn instead of sessions when present.
    public var tree: [TreeRowModel]?
    /// GH #28: the tabbed footer (Agents, Hosts); nil = an older core: the hosts list alone.
    public var foot: SidebarFootModel? = nil
}

/// GH #28: core `SidebarFoot` (crates/mmux-model/src/view.rs): a tab strip over every agent session (rows are the
/// inspector Agents tab's `AgentsViewModel.Row`, ids `sidebar.foot.agent:<host>/<pane>`) or the hosts (`hosts` above).
public struct SidebarFootModel: Codable, Equatable, Sendable {
    public struct Tab: Codable, Equatable, Sendable {
        public var id: String
        /// agents | hosts
        public var tab: String
        public var label: String
        /// `◆1 ●3` / `11`
        public var count: String? = nil
        /// The top agent state (the count's colour).
        public var count_state: String? = nil
        public var active: Bool
    }
    /// agents | hosts
    public var tab: String
    public var tabs: [Tab]
    public var agents: [AgentsViewModel.Row]? = nil
    /// `No agents running`
    public var empty: String? = nil
    public var selected: String? = nil
    public var focused: Bool? = nil
    public var height: CGFloat? = nil
}

public struct TreeRowModel: Codable, Equatable, Sendable {
    public var id: String
    public var depth: Int
    public var title: String
    public var subtitle: String?
    public var glyph: String?
    public var color: CSS?
    public var badge: String?
    public var active: Bool?
}

public struct KeyHintModel: Codable, Equatable, Sendable {
    public var key: String
    public var title: String
    /// What a click runs (status bar); nil: not clickable.
    public var command: String? = nil
    public init(key: String, title: String, command: String? = nil) { self.key = key; self.title = title; self.command = command }
}

public struct StatusModel: Codable, Equatable, Sendable {
    public var mode: String?
    public var pending: String?
    public var hints: [KeyHintModel]
    public var keys_to: String?
    public var driving: String?
    public var say: String?
    public var machine: Dot?
    public var branch: String?
    /// (ext) e.g. "↑2"
    public var ahead: String?
    /// Ready-made right side from core: `atlas · feat/fanout · ↑2`.
    public var context: String?
    /// Left side mode name, always set by core (`main`, `resize`).
    public var mode_label: String?
    /// Relay status item (`⇄ 2 bridges · 14 msgs`); nil when the relay is idle (docs/relay.html).
    public var relay: String? = nil
    /// Agents status item (`status.agents`, `◆ 1 needs you · ● 3 working`); nil = no agents.
    public var agents: String? = nil
    /// App status items (`status.app:<app>`; AppContrib.swift); nil = none.
    public var apps: [AppStatusItemModel]? = nil
}

public struct WhichKeyGroupModel: Codable, Equatable, Sendable {
    public var title: String
    public var entries: [KeyHintModel]
}

public struct WhichKeyModel: Codable, Equatable, Sendable {
    public var sequence: String
    public var groups: [WhichKeyGroupModel]
}

public struct PaletteRowModel: Codable, Equatable, Sendable {
    public var id: String
    public var kind: String
    public var title: String
    public var subtitle: String
    public var binding: String?
    public var host: String?
    public var score: Int64?
    public var color: CSS?
    /// (ext) indices (in characters) of `title` that matched the query → drawn bold.
    public var matches: [Int]?
    /// (ext) group heading ("Commands", "Panes", "Worktrees").
    public var group: String?
    /// (ext) icon glyph.
    public var icon: String?
    /// Key chips, one per chord (core `key_chips`, e.g. ["⌃S", "\\"]).
    public var chips: [String]?
    /// GH #29: session / panel rows (`kind` session | web): the workspace chip (index, colour) and the agents badge.
    public var workspace: String? = nil
    public var workspace_color: CSS? = nil
    public var agents: AgentBadgeModel? = nil
}

public struct PaletteModel: Codable, Equatable, Sendable {
    public var query: String
    public var items: [PaletteRowModel]
    public var selected: Int
    /// (ext) placeholder
    public var placeholder: String?
}

/// (ext) Resource picker popover (I4). Not yet in core's view model.
public struct PickerModel: Codable, Equatable, Sendable {
    public var query: String
    public var placeholder: String?
    public var hosts: [PickerHost]
    public var items: [PickerItem]
    public var selected: Int
    public struct PickerHost: Codable, Equatable, Sendable {
        public var id: String, name: String
        public var color: CSS
        public var active: Bool
    }
    public struct PickerItem: Codable, Equatable, Sendable {
        public var id: String
        public var icon: String
        public var title: String
        public var path: String
        public var kind: String
    }
}

public struct InspectorTabModel: Codable, Equatable, Sendable {
    public var id: String, title: String, kind: String, host: String
    public var color: CSS
    public var pinned: Bool, follow: Bool, active: Bool
    public var uri: String
}

public struct InspectorModel: Codable, Equatable, Sendable {
    /// Shown at all: the workspace has inspector tabs.
    public var visible: Bool
    /// Collapsed to a rail (expand button + tab count).
    public var collapsed: Bool? = nil
    public var tabs: [InspectorTabModel]
    /// (ext) Content of the active tab.
    public var content: InspectorContent?
    /// m9: no tab open.
    public var empty: EmptyStateModel? = nil
}

/// (ext) Active inspector tab content (I4, G6, X4). Rows are computed by core.
public struct InspectorContent: Codable, Equatable, Sendable {
    /// diff | page | file | log | pr | url | plugin | relay | agents | apps | app_panel
    public var kind: String
    /// Sub-header: dot colour + text, right-side summary and an action button.
    public var sub: SubHeader?
    public var diff: [DiffFile]?
    /// page / url: mmux://host/path (WKWebView via scheme handler).
    public var url: String?
    /// page: display URL above the frame, e.g. file://forge/~/src/mmux/docs/design.html
    public var display_url: String?
    /// page / url: live-reload counter (R-OPEN); a change reloads the web view.
    public var rev: Int? = nil
    public var live: Bool?
    /// log / file: lines (already highlighted spans).
    public var lines: [[Span]]?
    /// markdown (text/markdown bodies, e.g. a PR description): raw source, rendered as blocks.
    public var markdown: String? = nil
    public var pr: PRModel?
    /// plugin declared UI (X4).
    public var plugin: PluginNode?
    /// X4 normalized plugin view model (core `model`); preferred over `plugin`.
    public var pmodel: PluginVM?
    /// Relay tab (docs/relay.html): core `RelayView`, drawn by RelayView.swift.
    public var relay: RelayModel? = nil
    /// Agents tab: core `AgentsView`, drawn by AgentsView.swift.
    public var agents: AgentsViewModel? = nil
    /// Apps tab: core `AppsView`, drawn by AppsView.swift.
    public var apps: AppsViewModel? = nil
    /// App web panel: core `AppPanel{app, panel}`, shown by WebPanel.swift.
    public var app_panel: AppPanelModel? = nil
    /// diff (G8): "unified" | "split", cursor "hunk:<id>" | "file:<path>", staged
    public var layout: String?
    public var cursor: String?
    public var staged: Bool?

    public struct SubHeader: Codable, Equatable, Sendable {
        public var color: CSS
        public var text: String
        public var summary: [Span]?
        public var action: String?
        public var action_id: String?
    }
}

public struct Span: Codable, Equatable, Sendable {
    public var t: String
    /// ui token name (fg, muted, ok, err, warn, kw, fn, addfg, delfg, text; `faint` reads as muted) or a CSS colour.
    public var c: String?
    public var bold: Bool?
    public init(_ t: String, _ c: String? = nil, bold: Bool? = nil) { self.t = t; self.c = c; self.bold = bold }
}

public struct DiffFile: Codable, Equatable, Sendable {
    /// core element id (`insp.diff.file:<path>`)
    public var id: String?
    public var path: String
    /// wave 7 (G8): rename source, selection, per-file action ids
    public var old_path: String?
    public var selected: Bool?
    public var stage_id: String?
    public var discard_id: String?
    public var add: Int
    public var del: Int
    public var hunks: [DiffHunk]
}

public struct DiffHunk: Codable, Equatable, Sendable {
    public var id: String
    public var header: String
    /// core element id of the hunk's "Stage hunk" button (`insp.diff.stage:<hunk>`)
    public var stage_id: String?
    /// wave 7 (G8)
    public var selected: Bool?
    public var discard_id: String?
    public var unstage_id: String?
    /// split layout: aligned old | new rows
    public var rows: [SplitRow]?
    public var lines: [DiffLine]
}

public struct DiffLine: Codable, Equatable, Sendable {
    /// " " context, "+" add, "-" del
    public var k: String
    public var n: Int?
    public var t: String
    /// old-side number (wave 7)
    public var o: Int?
}

/// Split diff row (wave 7): nil side = blank filler cell.
public struct SplitRow: Codable, Equatable, Sendable {
    public var left: DiffLine?
    public var right: DiffLine?
}

public struct PRModel: Codable, Equatable, Sendable {
    public var title: String
    public var by: String
    public var checks: [Check]
    public var body: String
    public struct Check: Codable, Equatable, Sendable {
        /// pass | fail | pending
        public var state: String
        public var name: String
        public var time: String
    }
}

/// (ext) Plugin declared UI node (X4): tree | list | table | markdown | form | text | button.
public struct PluginNode: Codable, Equatable, Sendable {
    public var kind: String
    public var id: String?
    public var text: String?
    public var color: CSS?
    public var children: [PluginNode]?
    public var columns: [String]?
    public var rows: [[String]]?
    public var action: String?
}

public struct ToastModel: Codable, Equatable, Sendable {
    public var id: UInt64
    public var text: String
    public var level: String
    /// fu-ui: a button on the toast (`Undo`): label + the element id a click sends to core.
    public var action: ToastActionModel? = nil
}

public struct ToastActionModel: Codable, Equatable, Sendable {
    public var label: String
    public var id: String
}

public struct DrivingModel: Codable, Equatable, Sendable {
    public var agent: String
    public var pointer: [Double]?
    public var ripple: Bool
}

public struct ConnectStepModel: Codable, Equatable, Sendable {
    public var name: String
    public var state: String
    /// (ext) right-aligned detail, e.g. "valid 10h"
    public var detail: String?
}

public struct ConnectModel: Codable, Equatable, Sendable {
    public var id: String, host: String
    public var color: CSS
    /// V-r2 N2: core's label colour on `color` (≥ 4.5:1).
    public var on_color: CSS? = nil
    public var steps: [ConnectStepModel]
    public var prompt: String?
    public var secret: Bool
    /// (ext) "via corp connector · prod-box-17.internal"
    public var via: String?
    /// (ext) code length → OTP boxes; nil = a single text field.
    public var code_len: Int?
    /// m3: core's "accept exactly N digits".
    public var digits: Int? = nil
    /// (ext) failure stderr tail.
    public var error: String?
    /// R-SSHPASS: "Remember password" checkbox (nil = not offered).
    public var remember: Bool? = nil
}

public struct ThemeModel: Codable, Equatable, Sendable {
    public var name: String
    public var appearance: String
    public var ui: [String: CSS]
    public var machine: [CSS]
    public var ansi: [CSS]?
    public var background: CSS
    public var foreground: CSS
    public var cursor: CSS?
    public var selection_bg: CSS?
    public var selection_fg: CSS?
    /// (ext) font settings from [font] config.
    public var font_family: String?
    public var font_size: Double?
}

public struct ViewModelUI: Codable, Equatable, Sendable {
    public var windows: [WindowModel]
    public var sidebar: SidebarModel
    public var status: StatusModel
    public var which_key: WhichKeyModel?
    public var palette: PaletteModel?
    public var inspector: InspectorModel
    public var toasts: [ToastModel]
    public var driving: DrivingModel?
    public var connect: ConnectModel?
    public var theme: ThemeModel
    public var host_colors: [String: CSS]
    public var focus: String
    public var mode: String
    /// (ext) resource picker
    public var picker: PickerModel?
    /// wave 7 (Y3): Ghostty-derived terminal settings
    public var terminal: TerminalSettingsModel?
    /// Apps consent sheet (ConsentSheet.swift); nil = none.
    public var consent: ConsentSheetModel? = nil
    /// The hook sheet (HookSheet.swift; docs/hooks.md); nil = none.
    public var hook: HookSheetModel? = nil
    /// The "Pair a phone…" sheet (PairSheet.swift; docs/mobile.md); nil = none.
    public var pair: PairSheetModel? = nil

    public static func decode(_ data: Data) throws -> ViewModelUI {
        try JSONDecoder().decode(ViewModelUI.self, from: data)
    }
}

/// Merges core `on_state` diffs ({"seq","full","changed":{section: json}}) into a ViewModelUI.
/// Pure bookkeeping of JSON sections — no interpretation.
public final class ViewModelMerger {
    public private(set) var sections: [String: Any] = [:]
    public private(set) var model: ViewModelUI?
    public private(set) var seq: UInt64 = 0
    /// Test overlay (ui-test `@vm <json>` drive lines): deep-merged over core's sections on every
    /// rebuild, for states the fixture cannot produce yet (e.g. a plugin view). Never set in normal runs.
    public var overlay: [String: Any] = [:]
    public init() {}

    public static func deepMerge(_ a: [String: Any], _ b: [String: Any]) -> [String: Any] {
        var o = a
        for (k, v) in b {
            if let bv = v as? [String: Any], let av = o[k] as? [String: Any] { o[k] = deepMerge(av, bv) } else { o[k] = v }
        }
        return o
    }

    /// Re-decode the merged sections (after changing `overlay`).
    @discardableResult
    public func rebuild() throws -> ViewModelUI? {
        let data = try JSONSerialization.data(withJSONObject: CoreAdapter.normalize(ViewModelMerger.deepMerge(sections, overlay)))
        model = try ViewModelUI.decode(data)
        return model
    }

    @discardableResult
    public func apply(diffJSON: Data) throws -> Set<String> {
        guard let o = try JSONSerialization.jsonObject(with: diffJSON) as? [String: Any] else {
            throw NSError(domain: "mmux", code: 1, userInfo: [NSLocalizedDescriptionKey: "diff is not an object"])
        }
        if (o["full"] as? Bool) == true { sections = [:] }
        let changed = o["changed"] as? [String: Any] ?? [:]
        for (k, v) in changed { sections[k] = v }
        seq = (o["seq"] as? NSNumber)?.uint64Value ?? seq
        try rebuild()
        return Set(changed.keys)
    }
}
