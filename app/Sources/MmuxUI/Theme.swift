// Drawing palette. Live colors come from core (ViewModel.theme). The four built-ins below are the
// CSS variables of docs/mocks.html, used for previews / view tests when no core is attached.
import AppKit

public final class UITheme {
    public let model: ThemeModel
    private var tokens: [String: NSColor] = [:]
    public init(_ m: ThemeModel) {
        model = m
        for (k, v) in m.ui { tokens[k] = CSSColor.parse(v) }
    }

    /// V-r2 N7: the agent's tint is neutral text, never a machine colour (§12: the machine is the only accent).
    public var agent: NSColor { self["fg"] }

    public subscript(_ token: String) -> NSColor { color(token) }

    /// A UI token (fg, muted, faint, line, …) or a literal CSS colour.
    public func color(_ tokenOrCSS: String) -> NSColor {
        if let c = tokens[tokenOrCSS] { return c }
        if tokenOrCSS.hasPrefix("#") || tokenOrCSS.hasPrefix("rgb") { return CSSColor.parse(tokenOrCSS) }
        return tokens["fg"] ?? .white
    }

    public var isLight: Bool { model.appearance == "light" }
    public var background: NSColor { CSSColor.parse(model.background) }
    public var foreground: NSColor { CSSColor.parse(model.foreground) }

    // Type (§12 Native type: SF Pro for UI, SF Mono for terminals and code).
    public static func sans(_ size: CGFloat, _ weight: NSFont.Weight = .regular) -> NSFont {
        NSFont.systemFont(ofSize: size, weight: weight)
    }
    public static func mono(_ size: CGFloat, _ weight: NSFont.Weight = .regular) -> NSFont {
        NSFont.monospacedSystemFont(ofSize: size, weight: weight)
    }
    public var termFontSize: CGFloat { CGFloat(model.font_size ?? 12.5) }
    public var termFont: NSFont {
        if let fam = model.font_family, let f = NSFont(name: fam, size: termFontSize) { return f }
        return UITheme.mono(termFontSize)
    }
}

public enum BuiltinThemes {
    static let graphiteUI: [String: String] = [
        "term": "#191b24", "side": "rgba(30, 33, 45, .82)", "insp": "#1c1f29",
        "line": "rgba(255,255,255,.06)", "line2": "rgba(255,255,255,.1)",
        "fg": "#dfe2ea", "muted": "#8a90a2", "faint": "#5c6274",
        "hover": "rgba(255,255,255,.04)", "sel": "rgba(255,255,255,.07)",
        "add": "rgba(127,214,180,.11)", "del": "rgba(240,120,130,.11)",
        "addfg": "#9fe0c4", "delfg": "#f3a0a8",
        "ok": "#9fe0c4", "err": "#f3a0a8", "warn": "#f5d06a", "kw": "#c7a6ff", "fn": "#8fb8ff", "text": "#c9cdd8",
        "pop": "rgba(36,39,52,.92)",
    ]
    static let overrides: [String: [String: String]] = [
        "dracula": [
            "term": "#282a36", "side": "rgba(33,34,44,.86)", "insp": "#21222c",
            "fg": "#f8f8f2", "muted": "#a9adc4", "faint": "#6272a4",
            "add": "rgba(80,250,123,.1)", "del": "rgba(255,85,85,.12)", "addfg": "#7dfb9f", "delfg": "#ff8a8a",
            "ok": "#50fa7b", "err": "#ff5555", "warn": "#f1fa8c", "kw": "#ff79c6", "fn": "#8be9fd", "text": "#e4e4de",
            "pop": "rgba(40,42,54,.94)",
        ],
        "paper": [
            "term": "#fbfbfa", "side": "rgba(238,238,235,.86)", "insp": "#f5f5f3",
            "line": "rgba(0,0,0,.07)", "line2": "rgba(0,0,0,.12)",
            "fg": "#24262d", "muted": "#646a78", "faint": "#9ea2ad",
            "hover": "rgba(0,0,0,.035)", "sel": "rgba(0,0,0,.06)",
            "add": "rgba(34,149,108,.1)", "del": "rgba(205,60,75,.09)", "addfg": "#1d7a58", "delfg": "#b8394a",
            "ok": "#22956c", "err": "#c63b4c", "warn": "#7f6b00", "kw": "#8a4fd6", "fn": "#3d6fd9", "text": "#3b3e47",
            "pop": "rgba(252,252,250,.94)",
        ],
        "nightfall": [
            "term": "#0f1a1c", "side": "rgba(18,32,34,.86)", "insp": "#122023",
            "fg": "#dfe9e6", "muted": "#86a19c", "faint": "#4f6965",
            "add": "rgba(138,208,255,.1)", "del": "rgba(255,158,138,.11)", "addfg": "#a9dcff", "delfg": "#ffb3a3",
            "ok": "#8fe3b8", "err": "#ff9e8a", "warn": "#e9d36a", "kw": "#d6a8ff", "fn": "#8ad0ff", "text": "#c6d4d1",
            "pop": "rgba(20,36,38,.94)",
        ],
    ]
    /// Machine palettes (mbp, atlas, forge, prod, then the mock's cycle colours).
    static let machine: [String: [String]] = [
        // round 3 (core theme.rs, ffi-api §7.3): 0 blue · 1 amber · 2 green (paper: teal) · 3 rose · 4 violet · 5 teal
        "graphite": ["#14abeb", "#b87750", "#73a440", "#cd5ea9", "#9c95f9", "#12968c"],
        "dracula": ["#26aaf1", "#da892b", "#7ba22f", "#e448a5", "#a396e8", "#01aea1"],
        "paper": ["#055987", "#9b4004", "#0594a3", "#d95ba7", "#6c4776", "#897cdb"],
        "nightfall": ["#1a8bdd", "#aa7e46", "#74972f", "#dd5885", "#b091e9", "#009690"],
    ]
    public static let names = ["graphite", "dracula", "nightfall", "paper"]

    public static func model(_ name: String) -> ThemeModel {
        var ui = graphiteUI
        for (k, v) in overrides[name] ?? [:] { ui[k] = v }
        return ThemeModel(name: name, appearance: name == "paper" ? "light" : "dark", ui: ui,
                          machine: machine[name] ?? machine["graphite"]!, ansi: nil,
                          background: ui["term"]!, foreground: ui["text"]!, cursor: ui["fg"],
                          selection_bg: nil, selection_fg: nil, font_family: nil, font_size: nil)
    }
}
