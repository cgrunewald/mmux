// Wave-7 view-model structs (docs/ffi-api.md): plugin view model (X4), terminal settings (Y3).
// Field names mirror core JSON; CoreAdapter moves `inspector.content.model` to `InspectorContent.pmodel`.
import AppKit

/// A JSON scalar (form values: string / number / bool / null).
public enum JSONScalar: Codable, Equatable, Sendable {
    case string(String), number(Double), bool(Bool), null

    public init(from d: Decoder) throws {
        let c = try d.singleValueContainer()
        if c.decodeNil() { self = .null }
        else if let b = try? c.decode(Bool.self) { self = .bool(b) }
        else if let n = try? c.decode(Double.self) { self = .number(n) }
        else if let s = try? c.decode(String.self) { self = .string(s) }
        else { self = .null }  // arrays / objects are not form values
    }
    public func encode(to e: Encoder) throws {
        var c = e.singleValueContainer()
        switch self {
        case .string(let s): try c.encode(s)
        case .number(let n): try c.encode(n)
        case .bool(let b): try c.encode(b)
        case .null: try c.encodeNil()
        }
    }
    public var display: String {
        switch self {
        case .string(let s): return s
        case .number(let n): return n == n.rounded() && abs(n) < 1e15 ? String(Int64(n)) : String(n)
        case .bool(let b): return b ? "true" : "false"
        case .null: return ""
        }
    }
    public var any: Any {
        switch self {
        case .string(let s): return s
        case .number(let n): return n
        case .bool(let b): return b
        case .null: return NSNull()
        }
    }
}

/// X4 PluginViewModel (core: crates/mmux-model/src/pluginview.rs).
public struct PluginVM: Codable, Equatable, Sendable {
    public var plugin: String
    public var view: String
    public var title: String?
    public var toolbar: [String]
    public var body: PluginBodyModel
    public var actions: [ActionRef]

    public struct ActionRef: Codable, Equatable, Sendable {
        public var id: String
        public var command: String
        public var title: String
    }
    public func action(_ id: String?) -> ActionRef? { id.flatMap { i in actions.first { $0.id == i } } }
    /// `plugin.act:<n>` → n
    public static func actionIndex(_ id: String) -> Int? {
        id.hasPrefix("plugin.act:") ? Int(id.dropFirst("plugin.act:".count)) : nil
    }
}

/// Tagged by `kind`: tree | list | table | markdown | form | invalid. Optional fields per kind.
public struct PluginBodyModel: Codable, Equatable, Sendable {
    public var kind: String
    public var rows: [Row]?
    public var columns: [Column]?
    public var text: String?
    public var fields: [Field]?
    public var submit: String?
    public var message: String?

    /// Tree/list rows (label…) and table rows (cells) share one shape.
    public struct Row: Codable, Equatable, Sendable {
        public var id: String
        public var label: String?
        public var description: String?
        public var icon: String?
        public var badge: String?
        public var depth: Int?
        public var expanded: Bool?
        public var has_children: Bool?
        public var action: String?
        public var cells: [String]?
    }
    public struct Column: Codable, Equatable, Sendable {
        public var id: String
        public var title: String
        public var align: String?
    }
    public struct Field: Codable, Equatable, Sendable {
        public var id: String
        public var key: String
        public var label: String
        public var input: String
        public var value: JSONScalar?
        public var placeholder: String?
        public var multiline: Bool?
        public var min: Double?
        public var max: Double?
        public var options: [Option]?
        public var required: Bool?
        public struct Option: Codable, Equatable, Sendable {
            public var value: JSONScalar?
            public var label: String?
        }
    }
}

/// Y3 Ghostty-derived terminal settings (core: crates/mmux-model/src/ghostty.rs).
public struct TerminalSettingsModel: Codable, Equatable, Sendable {
    public var font_family: [String]?
    public var font_size: Double?
    /// block | bar | underline | block_hollow
    public var cursor_style: String?
    public var cursor_blink: Bool?
    public var window_padding_x: Double?
    public var window_padding_y: Double?
    public var background_opacity: Double?
    public var font_thicken: Bool?
    /// Ghostty syntax: "10%", "-2", "3" (points).
    public var adjust_cell_height: String?
    public var options: [String: String]?
    public var ghostty_config: String?

    /// Line height multiplier after `adjust-cell-height` (base 1.5 = the mock's line-height).
    public func lineHeight(base: CGFloat = 1.5, fontSize: CGFloat) -> CGFloat {
        guard let a = adjust_cell_height?.trimmingCharacters(in: .whitespaces), !a.isEmpty else { return base }
        if a.hasSuffix("%"), let p = Double(a.dropLast()) { return base * CGFloat(1 + p / 100) }
        if let pts = Double(a), fontSize > 0 { return max(1, base + CGFloat(pts) / fontSize) }
        return base
    }

    /// First installed family in fallback order (nil = system monospace).
    public func resolvedFont(size: CGFloat) -> NSFont? {
        for fam in font_family ?? [] {
            if let f = NSFont(name: fam, size: size) { return f }
            if let f = NSFontManager.shared.font(withFamily: fam, traits: [], weight: 5, size: size) { return f }
        }
        return nil
    }
}
