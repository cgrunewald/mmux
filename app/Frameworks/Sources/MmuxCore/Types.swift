// Swift-facing records of MmuxCore (docs/ffi-api.md). Mirrors crates/mmux-ffi/src/types.rs.
import Foundation

// MARK: - JSON value (for untyped sections)

public enum JSONValue: Codable, Equatable, Sendable {
    case null, bool(Bool), number(Double), string(String), array([JSONValue]), object([String: JSONValue])

    public init(from d: Decoder) throws {
        let c = try d.singleValueContainer()
        if c.decodeNil() { self = .null }
        else if let b = try? c.decode(Bool.self) { self = .bool(b) }
        else if let n = try? c.decode(Double.self) { self = .number(n) }
        else if let s = try? c.decode(String.self) { self = .string(s) }
        else if let a = try? c.decode([JSONValue].self) { self = .array(a) }
        else { self = .object(try c.decode([String: JSONValue].self)) }
    }
    public func encode(to e: Encoder) throws {
        var c = e.singleValueContainer()
        switch self {
        case .null: try c.encodeNil()
        case .bool(let b): try c.encode(b)
        case .number(let n): try c.encode(n)
        case .string(let s): try c.encode(s)
        case .array(let a): try c.encode(a)
        case .object(let o): try c.encode(o)
        }
    }
    /// Re-decode this value as a typed record.
    public func decode<T: Decodable>(_ t: T.Type) throws -> T {
        try JSONDecoder().decode(T.self, from: JSONEncoder().encode(self))
    }
}

// MARK: - Mode, keys, mouse

public enum CoreMode: Sendable {
    /// Real hosts: the local daemon + `[hosts.*]` from config.
    case live
    /// Live state/journal/config/ctl but no host connections (UI development, tests).
    case offline
    /// Fake in-process hosts from a fixture JSON (offscreen tests, screenshots).
    case fixture(path: String)

    func json(ctlSocket: String?, ctl: Bool) -> String {
        var o: [String: Any] = ["ctl": ctl]
        switch self {
        case .live: o["mode"] = "live"
        case .offline: o["mode"] = "live"; o["connect"] = false
        case .fixture(let p): o["mode"] = "fixture"; o["path"] = p
        }
        if let s = ctlSocket { o["ctl_socket"] = s }
        let d = try! JSONSerialization.data(withJSONObject: o)
        return String(decoding: d, as: UTF8.self)
    }
}

public struct Mods: OptionSet, Codable, Hashable, Sendable {
    public let rawValue: UInt8
    public init(rawValue: UInt8) { self.rawValue = rawValue }
    public static let ctrl = Mods(rawValue: 1)
    public static let alt = Mods(rawValue: 2)
    public static let shift = Mods(rawValue: 4)
    public static let cmd = Mods(rawValue: 8)
}

public struct KeyEvent: Sendable, Equatable {
    public var keycode: UInt16
    public var chars: String
    public var text: String?
    public var mods: Mods
    public var isRepeat: Bool
    public var isRelease: Bool
    public var synthetic: Bool
    public init(keycode: UInt16, chars: String, text: String? = nil, mods: Mods = [], isRepeat: Bool = false,
                isRelease: Bool = false, synthetic: Bool = false) {
        self.keycode = keycode; self.chars = chars; self.text = text; self.mods = mods
        self.isRepeat = isRepeat; self.isRelease = isRelease; self.synthetic = synthetic
    }
}

extension KeyEvent: Codable {
    enum K: String, CodingKey { case keycode, chars, text, mods, is_repeat, is_release, synthetic }
    public init(from d: Decoder) throws {
        let c = try d.container(keyedBy: K.self)
        keycode = try c.decode(UInt16.self, forKey: .keycode)
        chars = try c.decodeIfPresent(String.self, forKey: .chars) ?? ""
        text = try c.decodeIfPresent(String.self, forKey: .text)
        mods = Mods(rawValue: try c.decodeIfPresent(UInt8.self, forKey: .mods) ?? 0)
        isRepeat = try c.decodeIfPresent(Bool.self, forKey: .is_repeat) ?? false
        isRelease = try c.decodeIfPresent(Bool.self, forKey: .is_release) ?? false
        synthetic = try c.decodeIfPresent(Bool.self, forKey: .synthetic) ?? false
    }
    public func encode(to e: Encoder) throws {
        var c = e.container(keyedBy: K.self)
        try c.encode(keycode, forKey: .keycode); try c.encode(chars, forKey: .chars)
        try c.encodeIfPresent(text, forKey: .text); try c.encode(mods.rawValue, forKey: .mods)
        try c.encode(isRepeat, forKey: .is_repeat); try c.encode(isRelease, forKey: .is_release)
        try c.encode(synthetic, forKey: .synthetic)
    }
}

public enum KeyResult: Int32, Sendable {
    /// mmux ran a binding (or cancelled a sequence).
    case consumed = 0
    /// Encoded in Rust and sent to the focused pane. Swift does nothing else.
    case passthrough = 1
    /// A prefix is pending; which-key appears after the delay (via onState).
    case pending = 2
    /// Nothing to do (no focused pane).
    case ignored = 3
}

public enum MouseKind: Int32, Sendable { case down = 0, up, move, drag, scroll }
public enum MouseButton: Int32, Codable, Sendable { case none = 0, left, right, middle }

public struct MouseEvent: Sendable {
    public var window: UInt64
    public var x: Double, y: Double
    public var kind: MouseKind
    public var button: MouseButton
    public var mods: Mods
    public var clickCount: UInt8
    public var dx: Double, dy: Double
    public var precise: Bool
    public var synthetic: Bool
    /// Optional element id hint (nil = core hit-tests from frames).
    public var element: String?
    public init(window: UInt64, x: Double, y: Double, kind: MouseKind, button: MouseButton = .none, mods: Mods = [],
                clickCount: UInt8 = 1, dx: Double = 0, dy: Double = 0, precise: Bool = false, synthetic: Bool = false,
                element: String? = nil) {
        self.window = window; self.x = x; self.y = y; self.kind = kind; self.button = button; self.mods = mods
        self.clickCount = clickCount; self.dx = dx; self.dy = dy; self.precise = precise
        self.synthetic = synthetic; self.element = element
    }
}

public struct RectF: Codable, Equatable, Hashable, Sendable {
    public var x: Double, y: Double, w: Double, h: Double
    public init(x: Double, y: Double, w: Double, h: Double) { self.x = x; self.y = y; self.w = w; self.h = h }
}

public struct ElementFrame: Codable, Equatable, Sendable {
    public var id: String
    public var rect: RectF
    public init(id: String, rect: RectF) { self.id = id; self.rect = rect }
}

public struct SchemeResponse: Sendable {
    public var status: Int32
    public var mime: String
    public var body: Data
}

// MARK: - Intents (typed helpers over mmux_model::Intent JSON)

public enum Intent: Sendable {
    case command(String)
    case focusPane(PaneRef)
    case focusArea(String)                 // "pane" | "sidebar" | "palette" | "inspector" | "inspector:diff" | ...
    case dragSplit(window: UInt64, path: [Int], boundary: Int, x: Double, y: Double)
    case paletteOpen, paletteQuery(String), paletteMove(Int32), paletteAccept, paletteClose
    case toastDismiss(UInt64)
    case inspectorSelect(Int), inspectorClose(Int)
    case connectSubmit(String), connectCancel
    case appearance(dark: Bool)
    case userInput
    case raw(String)                        // any Intent JSON

    public var json: String {
        func enc(_ o: [String: Any]) -> String {
            String(decoding: try! JSONSerialization.data(withJSONObject: o, options: [.sortedKeys]), as: UTF8.self)
        }
        switch self {
        case .command(let t): return enc(["intent": "command", "text": t])
        case .focusPane(let p): return enc(["intent": "focus", "pane": ["host_id": p.hostId, "pane_id": p.paneId]])
        case .focusArea(let a):
            if let r = a.range(of: ":") {
                let k = String(a[..<r.lowerBound]).replacingOccurrences(of: "-", with: "_")
                return enc(["intent": "focus_area", "area": ["area": k, "id": String(a[r.upperBound...])]])
            }
            if a == "inspector" { return enc(["intent": "focus_area", "area": ["area": "inspector", "id": ""]]) }
            return enc(["intent": "focus_area", "area": ["area": a.replacingOccurrences(of: "-", with: "_")]])
        case .dragSplit(let w, let p, let b, let x, let y):
            return enc(["intent": "drag_split", "window": w, "path": p, "boundary": b, "x": x, "y": y])
        case .paletteOpen: return enc(["intent": "palette_open"])
        case .paletteQuery(let q): return enc(["intent": "palette_query", "query": q])
        case .paletteMove(let d): return enc(["intent": "palette_move", "delta": d])
        case .paletteAccept: return enc(["intent": "palette_accept"])
        case .paletteClose: return enc(["intent": "palette_close"])
        case .toastDismiss(let id): return enc(["intent": "toast_dismiss", "id": id])
        case .inspectorSelect(let i): return enc(["intent": "inspector_select", "index": i])
        case .inspectorClose(let i): return enc(["intent": "inspector_close", "index": i])
        case .connectSubmit(let t): return enc(["intent": "connect_submit", "text": t])
        case .connectCancel: return enc(["intent": "connect_cancel"])
        case .appearance(let dark): return enc(["intent": "appearance", "appearance": dark ? "dark" : "light"])
        case .userInput: return enc(["intent": "user_input"])
        case .raw(let j): return j
        }
    }
}

// MARK: - Pane frames (D16)

/// `<HOST_ULID>/<PANE_ULID>` (as in PaneFrame.pane and element ids after `pane:`).
public struct PaneRef: Codable, Hashable, Sendable {
    public var hostId: String
    public var paneId: String
    enum CodingKeys: String, CodingKey { case hostId = "host_id", paneId = "pane_id" }
    public init(hostId: String, paneId: String) { self.hostId = hostId; self.paneId = paneId }
    public init?(_ s: String) {
        let p = s.split(separator: "/", maxSplits: 1)
        guard p.count == 2 else { return nil }
        hostId = String(p[0]); paneId = String(p[1])
    }
    public var string: String { "\(hostId)/\(paneId)" }
}

public struct CellStyle: Codable, Hashable, Sendable {
    public var fg: String?
    public var bg: String?
    public var ul: String?
    /// bold=1 faint=2 italic=4 strike=8 overline=16 inverse=32 invisible=64 blink=128
    public var flags: UInt16
    /// underline 0 none, 1 single, 2 double, 3 curly, 4 dotted, 5 dashed
    public var u: UInt8
    public var bold: Bool { flags & 1 != 0 }
    public var faint: Bool { flags & 2 != 0 }
    public var italic: Bool { flags & 4 != 0 }
    public var strike: Bool { flags & 8 != 0 }
    public var overline: Bool { flags & 16 != 0 }
    public var inverse: Bool { flags & 32 != 0 }
    public var invisible: Bool { flags & 64 != 0 }
    public var blink: Bool { flags & 128 != 0 }
}

public struct Run: Codable, Equatable, Sendable {
    public var x: UInt16
    public var w: UInt16
    public var t: String
    public var s: UInt32
    public var wide: Bool?
}

public struct RowView: Codable, Equatable, Sendable {
    public var y: UInt16
    public var runs: [Run]
}

public struct CursorView: Codable, Equatable, Sendable {
    public var x: UInt16, y: UInt16
    public var visible: Bool, blinking: Bool
    public var style: String
    public var color: String?
    public var wide: Bool
}

public struct PaneFrame: Codable, Equatable, Sendable {
    public var pane: String
    public var seq: UInt64
    public var cols: UInt16, rows: UInt16
    public var full: Bool
    public var default_fg: String, default_bg: String
    public var cursor: CursorView
    public var styles: [CellStyle]
    public var lines: [RowView]
    public var title: String?
    public var bells: UInt32
    /// Core-owned text selection (viewport cells, reading order, inclusive); nil = none.
    public var selection: SelectionView?
    /// The pane's program has mouse tracking on (drags go to it; shift+drag selects).
    public var mouse_reporting: Bool?
}

public struct SelectionView: Codable, Equatable, Sendable {
    public var start: [UInt16]
    public var end: [UInt16]
}

// MARK: - ctl (core → Swift)

public struct Mark: Codable, Equatable, Sendable {
    public var label: String
    public var id: String
    public var rect: RectF
}

public indirect enum CtlUiRequest: Equatable, Sendable {
    case click(window: UInt64, x: Double, y: Double, button: MouseButton, count: UInt8, mods: [String])
    case move(window: UInt64, x: Double, y: Double)
    case drag(window: UInt64, x: Double, y: Double, toX: Double, toY: Double, mods: [String])
    case scroll(window: UInt64, x: Double, y: Double, dx: Double, dy: Double)
    case keys(window: UInt64, events: [KeyEvent])
    case shot(window: UInt64, out: String, scale: Double, crop: RectF?, marks: [Mark])
    /// `[ctl] require_approval`: ask the user once ("claude wants to use pointer"). Reply .success to allow.
    case approve(window: UInt64, agent: String, what: String)
    /// Z10 `mmux ctl --os`: perform `request` as real system-wide CGEvents (Accessibility permission).
    case os(window: UInt64, request: CtlUiRequest)
}

extension CtlUiRequest: Decodable {
    enum K: String, CodingKey { case kind, window, x, y, button, count, mods, to_x, to_y, dx, dy, events, out, scale, crop, marks, agent, what, request }
    public init(from d: Decoder) throws {
        let c = try d.container(keyedBy: K.self)
        let w = try c.decode(UInt64.self, forKey: .window)
        func f(_ k: K) throws -> Double { try c.decode(Double.self, forKey: k) }
        switch try c.decode(String.self, forKey: .kind) {
        case "click":
            let b: MouseButton
            switch try c.decode(String.self, forKey: .button) {
            case "right": b = .right
            case "middle": b = .middle
            case "none": b = .none
            default: b = .left
            }
            self = .click(window: w, x: try f(.x), y: try f(.y), button: b, count: try c.decode(UInt8.self, forKey: .count),
                          mods: try c.decode([String].self, forKey: .mods))
        case "move": self = .move(window: w, x: try f(.x), y: try f(.y))
        case "drag": self = .drag(window: w, x: try f(.x), y: try f(.y), toX: try f(.to_x), toY: try f(.to_y),
                                  mods: try c.decode([String].self, forKey: .mods))
        case "scroll": self = .scroll(window: w, x: try f(.x), y: try f(.y), dx: try f(.dx), dy: try f(.dy))
        case "keys": self = .keys(window: w, events: try c.decode([KeyEvent].self, forKey: .events))
        case "shot": self = .shot(window: w, out: try c.decode(String.self, forKey: .out), scale: try f(.scale),
                                  crop: try c.decodeIfPresent(RectF.self, forKey: .crop),
                                  marks: try c.decode([Mark].self, forKey: .marks))
        case "approve": self = .approve(window: w, agent: try c.decode(String.self, forKey: .agent),
                                        what: try c.decode(String.self, forKey: .what))
        case "os": self = .os(window: w, request: try c.decode(CtlUiRequest.self, forKey: .request))
        case let k: throw DecodingError.dataCorruptedError(forKey: .kind, in: c, debugDescription: "unknown kind \(k)")
        }
    }
}

public struct CtlUiResult: Codable, Equatable, Sendable {
    public var ok: Bool
    public var error: String?
    public var path: String?
    public var w: UInt32?
    public var h: UInt32?
    public init(ok: Bool, error: String? = nil, path: String? = nil, w: UInt32? = nil, h: UInt32? = nil) {
        self.ok = ok; self.error = error; self.path = path; self.w = w; self.h = h
    }
    public static let success = CtlUiResult(ok: true)
    public static func failure(_ e: String) -> CtlUiResult { CtlUiResult(ok: false, error: e) }
}
