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

    /// fu-ui: the decorative-only grey (`faint`: " · " separators, the scroller knob). Never text a reader needs, never
    /// a control's only edge (it is ~2.5:1): text is `muted` (≥ 4.5:1), control outlines are `input` (≥ 3:1).
    public var decor: NSColor { tokens["faint"] ?? self["line2"] }

    /// fu-ui: a control's outline (fields, Cancel buttons, checkboxes, OTP boxes): ≥ 3:1. A theme file without it
    /// falls back to `muted`.
    public var input: NSColor { tokens["input"] ?? self["muted"] }

    /// fu-ui: a machine (or any accent) colour drawn as text on `bg`: mixed toward `fg` just enough for 4.5:1, so the
    /// hue stays recognisable and the words stay readable (paper's teal / rose / lilac are ~3:1 as they are).
    public func readable(_ c: NSColor, on bg: NSColor) -> NSColor {
        let fg = self["fg"]
        guard let a = c.usingColorSpace(.sRGB), let f = fg.usingColorSpace(.sRGB), let b = bg.usingColorSpace(.sRGB) else { return c }
        var k: CGFloat = 0
        while k < 1 {
            let m = NSColor(srgbRed: a.redComponent + (f.redComponent - a.redComponent) * k, green: a.greenComponent + (f.greenComponent - a.greenComponent) * k,
                            blue: a.blueComponent + (f.blueComponent - a.blueComponent) * k, alpha: 1)
            if UITheme.contrast(m, b) >= 4.5 { return m }
            k += 0.05
        }
        return fg
    }

    /// WCAG 2.x contrast ratio of two opaque colours (1…21).
    public static func contrast(_ x: NSColor, _ y: NSColor) -> CGFloat {
        func lum(_ c: NSColor) -> CGFloat {
            guard let s = c.usingColorSpace(.sRGB) else { return 0 }
            func ch(_ v: CGFloat) -> CGFloat { v <= 0.03928 ? v / 12.92 : pow((v + 0.055) / 1.055, 2.4) }
            return 0.2126 * ch(s.redComponent) + 0.7152 * ch(s.greenComponent) + 0.0722 * ch(s.blueComponent)
        }
        let (a, b) = (lum(x), lum(y))
        return (max(a, b) + 0.05) / (min(a, b) + 0.05)
    }

    /// `fg` over an opaque `bg` (the colour the screen shows).
    public static func over(_ fg: NSColor, _ bg: NSColor) -> NSColor {
        guard let f = fg.usingColorSpace(.sRGB), let b = bg.usingColorSpace(.sRGB) else { return fg }
        let a = f.alphaComponent
        return NSColor(srgbRed: f.redComponent * a + b.redComponent * (1 - a), green: f.greenComponent * a + b.greenComponent * (1 - a),
                       blue: f.blueComponent * a + b.blueComponent * (1 - a), alpha: 1)
    }

    /// A UI token (fg, muted, line, input, …) or a literal CSS colour.
    public func color(_ tokenOrCSS: String) -> NSColor {
        // fu-ui: `faint` named by core / an app (a span, a status colour) is text someone reads: draw it muted
        if tokenOrCSS == "faint" { return tokens["muted"] ?? .gray }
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
    // Mirrors crates/mmux-model/src/theme.rs (fu-ui contrast pass; crates/mmux-model/tests/theme_contrast.rs checks the
    // values): text tokens ≥ 4.5:1 on every surface, `input` (control outlines) ≥ 3:1; `faint`, `line`, `line2` are
    // decorative only — read `faint` through `UITheme.decor` (app/Tests/MmuxUITests/ContrastTests.swift).
    static let graphiteUI: [String: String] = [
        "term": "#191b24", "side": "rgba(30, 33, 45, .82)", "insp": "#1c1f29",
        "line": "rgba(255,255,255,.06)", "line2": "rgba(255,255,255,.1)",
        "fg": "#dfe2ea", "muted": "#9399a9", "faint": "#5c6274",
        "hover": "rgba(255,255,255,.04)", "sel": "rgba(255,255,255,.07)",
        "add": "rgba(127,214,180,.11)", "del": "rgba(240,120,130,.11)",
        "addfg": "#9fe0c4", "delfg": "#f3a0a8",
        "ok": "#9fe0c4", "err": "#f3a0a8", "warn": "#f5d06a", "kw": "#c7a6ff", "fn": "#8fb8ff", "text": "#c9cdd8",
        "pop": "rgba(36,39,52,.92)",
        "input": "rgba(255,255,255,.36)",
    ]
    static let overrides: [String: [String: String]] = [
        "dracula": [
            "term": "#282a36", "side": "rgba(33,34,44,.86)", "insp": "#21222c",
            "fg": "#f8f8f2", "muted": "#a9adc4", "faint": "#6272a4",
            "add": "rgba(80,250,123,.1)", "del": "rgba(255,85,85,.12)", "addfg": "#7dfb9f", "delfg": "#ff8a8a",
            "ok": "#50fa7b", "err": "#ff7c7c", "warn": "#f1fa8c", "kw": "#ff79c6", "fn": "#8be9fd", "text": "#e4e4de",
            "pop": "rgba(40,42,54,.94)",
        ],
        "paper": [
            "term": "#fbfbfa", "side": "rgba(238,238,235,.86)", "insp": "#f5f5f3",
            "line": "rgba(0,0,0,.07)", "line2": "rgba(0,0,0,.12)",
            "fg": "#24262d", "muted": "#5d6370", "faint": "#9ea2ad",
            "hover": "rgba(0,0,0,.035)", "sel": "rgba(0,0,0,.06)",
            "add": "rgba(34,149,108,.1)", "del": "rgba(205,60,75,.09)", "addfg": "#1b7051", "delfg": "#b13747",
            "ok": "#1a7051", "err": "#b0334c", "warn": "#6c6400", "kw": "#7b46be", "fn": "#345fbb", "text": "#3b3e47",
            "pop": "rgba(252,252,250,.94)", "input": "rgba(0,0,0,.43)",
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
