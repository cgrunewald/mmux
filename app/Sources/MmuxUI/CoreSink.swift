// Everything views send to core. Raw events and intents only — core decides what they mean.
import Foundation

public struct ModsMask: OptionSet, Hashable, Sendable {
    public let rawValue: UInt8
    public init(rawValue: UInt8) { self.rawValue = rawValue }
    public static let ctrl = ModsMask(rawValue: 1)
    public static let alt = ModsMask(rawValue: 2)
    public static let shift = ModsMask(rawValue: 4)
    public static let cmd = ModsMask(rawValue: 8)
}

public struct RawKey: Equatable, Sendable {
    public var keycode: UInt16
    public var chars: String
    public var text: String?
    public var mods: ModsMask
    public var isRepeat: Bool
    public var isRelease: Bool
    public var synthetic: Bool
    public init(keycode: UInt16, chars: String, text: String?, mods: ModsMask, isRepeat: Bool = false,
                isRelease: Bool = false, synthetic: Bool = false) {
        self.keycode = keycode; self.chars = chars; self.text = text; self.mods = mods
        self.isRepeat = isRepeat; self.isRelease = isRelease; self.synthetic = synthetic
    }
}

public enum RawMouseKind: Int32, Sendable { case down = 0, up, move, drag, scroll }

public struct RawMouse: Equatable, Sendable {
    public var window: UInt64
    public var x: Double, y: Double
    public var kind: RawMouseKind
    /// 0 none, 1 left, 2 right, 3 middle
    public var button: Int32
    public var mods: ModsMask
    public var clickCount: UInt8
    public var dx: Double, dy: Double
    public var precise: Bool
    public var synthetic: Bool
    /// Element under the pointer as Swift laid it out (a hint; core hit-tests anyway).
    public var element: String?
    public init(window: UInt64, x: Double, y: Double, kind: RawMouseKind, button: Int32 = 0, mods: ModsMask = [],
                clickCount: UInt8 = 1, dx: Double = 0, dy: Double = 0, precise: Bool = false,
                synthetic: Bool = false, element: String? = nil) {
        self.window = window; self.x = x; self.y = y; self.kind = kind; self.button = button; self.mods = mods
        self.clickCount = clickCount; self.dx = dx; self.dy = dy; self.precise = precise
        self.synthetic = synthetic; self.element = element
    }
}

/// Result of core.key_event.
public enum KeyOutcome: Int32, Sendable { case consumed = 0, passthrough = 1, pending = 2, ignored = 3 }

public protocol CoreSink: AnyObject {
    @discardableResult func key(_ k: RawKey) -> KeyOutcome
    func mouse(_ m: RawMouse)
    /// Intent JSON (mmux_model::Intent), e.g. {"intent":"palette_query","query":"spl"}.
    func dispatch(_ intentJSON: String)
    func paste(_ text: String)
    func viewport(window: UInt64, w: Double, h: Double, cellW: Double, cellH: Double, scale: Double)
    func frames(window: UInt64, _ frames: [(String, Rect)])
}

public enum Intents {
    static func enc(_ o: [String: Any]) -> String {
        String(decoding: (try? JSONSerialization.data(withJSONObject: o, options: [.sortedKeys])) ?? Data(), as: UTF8.self)
    }
    public static func paletteQuery(_ q: String) -> String { enc(["intent": "palette_query", "query": q]) }
    /// f62 (CONTRACTS §19): user actions are typed commands (`{"cmd": name, "args": …}`, mmux-model
    /// `Command` serde); `commands` runs them in order without recording history.
    public static func commands(_ cmds: [[String: Any]]) -> String { enc(["intent": "commands", "commands": cmds]) }
    /// One command-language line (`"focus panel pane"`), recorded like a typed command.
    public static func command(_ text: String) -> String { enc(["intent": "command", "text": text]) }
    static func cmd(_ name: String, _ args: Any? = nil) -> [String: Any] {
        var o: [String: Any] = ["cmd": name]
        if let args { o["args"] = args }
        return o
    }
    public static func connectSubmit(_ t: String) -> String { commands([cmd("connect", ["submit": t])]) } // f62: `connect submit`
    public static let connectCancel = commands([cmd("connect", "cancel")]) // f62: `connect cancel`
    public static func connectRemember(_ on: Bool) -> String { commands([cmd("connect", ["remember": on])]) } // f62: `connect remember on|off`
    public static func appearance(dark: Bool) -> String { enc(["intent": "appearance", "appearance": dark ? "dark" : "light"]) }
    public static let userInput = enc(["intent": "user_input"])
    public static let paletteClose = commands([cmd("palette_op", "close")]) // f62: `palette close`
    public static let pickerClose = commands([cmd("picker", "close")]) // f62: `picker close`
    /// f62: `agents focus <key>` (an Agents row / an agent notification).
    public static func agentsFocus(_ key: String) -> String { commands([cmd("agents", ["focus": key])]) }
    /// f62: `apps consent approve|cancel`.
    public static func appsConsent(approved: Bool) -> String { commands([cmd("apps", ["consent": approved ? "approve" : "cancel"])]) }
    /// f62: `about` / `quit` (app menu).
    public static let about = commands([cmd("about")])
    public static let quit = commands([cmd("quit")])
    public static func pickerQuery(_ q: String) -> String { enc(["intent": "picker_query", "query": q]) }
    /// X4: form submit / plugin action n (`plugin.act:<n>`).
    /// f62: the `plugin action <n> [--values <json>]` command.
    public static func pluginAction(_ n: Int, values: [String: Any]?) -> String {
        var a: [String: Any] = ["index": n]
        if let values { a["values"] = enc(values) }
        return commands([cmd("plugin_view", ["action": a])])
    }
    /// A native text field gained (id) / lost (nil) keyboard focus; core then routes plain keys to Swift.
    public static func textFieldFocus(_ id: String?) -> String {
        enc(["intent": "text_field_focus", "id": id.map { $0 as Any } ?? NSNull()])
    }
    /// Z8: the user's current terminal selection (nil/empty text clears).
    public static func selection(pane: PaneRefModel?, text: String?) -> String {
        var o: [String: Any] = ["intent": "selection"]
        o["pane"] = pane.map { ["host_id": $0.host_id, "pane_id": $0.pane_id] } ?? NSNull()
        o["text"] = text.flatMap { $0.isEmpty ? nil : $0 } ?? NSNull()
        return enc(o)
    }
}

/// Records everything (tests, previews).
public final class RecordingSink: CoreSink {
    public var keys: [RawKey] = []
    public var mice: [RawMouse] = []
    public var intents: [String] = []
    public var pastes: [String] = []
    public var viewports: [(UInt64, Double, Double, Double, Double, Double)] = []
    public var lastFrames: [String: Rect] = [:]
    public var keyResult: KeyOutcome = .passthrough
    public init() {}
    public func key(_ k: RawKey) -> KeyOutcome { keys.append(k); return keyResult }
    public func mouse(_ m: RawMouse) { mice.append(m) }
    public func dispatch(_ j: String) { intents.append(j) }
    public func paste(_ t: String) { pastes.append(t) }
    public func viewport(window: UInt64, w: Double, h: Double, cellW: Double, cellH: Double, scale: Double) {
        viewports.append((window, w, h, cellW, cellH, scale))
    }
    public func frames(window: UInt64, _ f: [(String, Rect)]) {
        lastFrames = Dictionary(f, uniquingKeysWith: { a, _ in a })
    }
}
