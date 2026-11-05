// herdr display list (docs/ffi-api.md §8): the frame JSON mmux_herdr_frame returns, decoded into plain Swift
// values the canvas draws, plus the Input JSON the canvas sends back. Shapes = crates/mmux-herdr/src/types.rs
// serde (DisplayItem tagged `t`, Slot tagged `kind`, Input/Effect `{t, v}`, Rgba = [r,g,b,a]).
import AppKit

/// What the app hands the canvas: the engine behind the C ABI (CoreBridge in the app, a fake in tests).
public protocol HerdrHost: AnyObject {
    /// One Input JSON → effects JSON array. Called on the canvas's background queue (it blocks on the engine).
    func herdrInput(_ json: String) -> String?
    /// One frame JSON (nil = engine not running / missed). Called on the canvas's background queue.
    func herdrFrame(nowMs: UInt64) -> String?
    /// The next frame re-sends every svg (the canvas met an svg id it has no paths for).
    func herdrResendSvgs()
}

public struct HerdrCorners: Equatable {
    public var tl: CGFloat = 0, tr: CGFloat = 0, br: CGFloat = 0, bl: CGFloat = 0
    public var isZero: Bool { tl <= 0 && tr <= 0 && br <= 0 && bl <= 0 }
}

public struct HerdrShadow: Equatable {
    public var dx: CGFloat, dy: CGFloat, blur: CGFloat, spread: CGFloat
    public var color: CGColor
}

public enum HerdrPaint: Equatable {
    case solid(CGColor)
    /// CSS angle (0 = to top, 90 = to right); stops (offset 0…1, color).
    case linear(angle: CGFloat, stops: [(CGFloat, CGColor)])

    public static func == (a: HerdrPaint, b: HerdrPaint) -> Bool {
        switch (a, b) {
        case (.solid(let x), .solid(let y)): return x == y
        case (.linear(let a1, let s1), .linear(let a2, let s2)):
            return a1 == a2 && s1.count == s2.count && zip(s1, s2).allSatisfy { $0.0 == $1.0 && $0.1 == $1.1 }
        default: return false
        }
    }
}

public struct HerdrFont: Hashable {
    public var family: String
    public var size: CGFloat
    public var weight: Int
    public var italic: Bool
}

public enum HerdrAlign: String { case left, center, right }
public enum HerdrFit: String { case contain, cover, fill, scale_down, none }

public enum HerdrItem {
    case rect(rect: CGRect, fill: HerdrPaint?, radius: HerdrCorners, border: (CGFloat, CGColor)?, shadow: HerdrShadow?, opacity: CGFloat)
    case text(rect: CGRect, text: String, font: HerdrFont, color: CGColor, align: HerdrAlign, truncate: Bool, lineHeight: CGFloat, opacity: CGFloat)
    case image(rect: CGRect, path: String, fit: HerdrFit, radius: HerdrCorners, opacity: CGFloat, grayscale: Bool)
    case svg(rect: CGRect, id: Int, tint: CGColor?, rotate: CGFloat, opacity: CGFloat)
    case pushClip(rect: CGRect, radius: HerdrCorners)
    case popClip
    /// A live terminal pane (`pane` = "<host>/<pane>"); `padding` = grid inset (vertical, horizontal).
    case pane(rect: CGRect, pane: String, padding: CGSize, opacity: CGFloat)
    /// `mmux.sidebar` / `mmux.inspector` / `mmux.status` / `mmux.palette`.
    case native(rect: CGRect, name: String)

    public var isSlot: Bool {
        switch self { case .pane, .native: return true; default: return false }
    }
}

/// One parsed svg (paths in viewBox space).
public struct HerdrSvg {
    public struct Path {
        public var path: CGPath
        public var fill: CGColor?
        public var evenOdd: Bool
        public var stroke: (CGFloat, CGColor)?
        public var opacity: CGFloat
    }
    public var viewBox: CGRect
    public var paths: [Path]
}

public enum HerdrEffect: Equatable {
    case playSound(String)
    case setBadge(String?)
    case setTitle(String?)
    case openURL(String)
    case focusPane(String)
    case pickFolder(req: UInt64, prompt: String?)
    case pickFiles(req: UInt64, multiple: Bool)
    case startWindowDrag
    case log(level: Int, msg: String)
    case clipboard(String)
    case maximize
    /// h16: an app action from a mapped herdr command (minimize, close_window, quit, hide, hide_others,
    /// zoom_in, zoom_out, zoom_reset, paste).
    case app(String)
}

public struct HerdrDiag: Equatable {
    public var file: String, line: Int?, msg: String, level: String
    public var text: String { "\(file)\(line.map { ":\($0)" } ?? ""): \(level): \(msg)" }
}

public struct HerdrFrame {
    public var layout: String?
    public var items: [HerdrItem] = []
    public var svgs: [Int: HerdrSvg] = [:]
    public var dragRegions: [CGRect] = []
    public var cursor: String = "arrow"
    public var trafficLights: CGPoint?
    /// The layout left the window buttons no room (no `traffic_lights`): hidden until the pointer is over them.
    public var trafficLightsHidden = false
    public var nextWakeMs: Int?
    public var effects: [HerdrEffect] = []
    public var diags: [HerdrDiag] = []
    /// The herdr focus handle holding the keyboard (nil = none).
    public var focus: UInt64?
    /// h16: chords herdr takes while a terminal has the keyboard (`ctrl-alt-shift-cmd-fn-key`); nil = unchanged.
    public var keys: [String]?
}

// MARK: decoding

public enum HerdrJSON {
    typealias J = [String: Any]

    static func num(_ v: Any?) -> CGFloat { (v as? NSNumber).map { CGFloat($0.doubleValue) } ?? 0 }

    static func rect(_ v: Any?) -> CGRect {
        guard let o = v as? J else { return .zero }
        return CGRect(x: num(o["x"]), y: num(o["y"]), width: num(o["w"]), height: num(o["h"]))
    }

    /// `[r, g, b, a]` (0…255) → sRGB CGColor.
    static func color(_ v: Any?) -> CGColor? {
        guard let a = v as? [Any], a.count == 4 else { return nil }
        let c = a.map { num($0) / 255 }
        return CGColor(srgbRed: c[0], green: c[1], blue: c[2], alpha: c[3])
    }

    static func corners(_ v: Any?) -> HerdrCorners {
        guard let o = v as? J else { return HerdrCorners() }
        return HerdrCorners(tl: num(o["tl"]), tr: num(o["tr"]), br: num(o["br"]), bl: num(o["bl"]))
    }

    static func paint(_ v: Any?) -> HerdrPaint? {
        guard let o = v as? J else { return nil }
        if let c = color(o["solid"]) { return .solid(c) }
        if let l = o["linear"] as? J {
            let stops: [(CGFloat, CGColor)] = (l["stops"] as? [Any] ?? []).compactMap { s in
                guard let p = s as? [Any], p.count == 2, let c = color(p[1]) else { return nil }
                return (num(p[0]), c)
            }
            return .linear(angle: num(l["angle_deg"]), stops: stops)
        }
        return nil
    }

    static func font(_ v: Any?) -> HerdrFont {
        let o = v as? J ?? [:]
        return HerdrFont(family: o["family"] as? String ?? "system-ui", size: max(1, num(o["size"])),
                         weight: (o["weight"] as? NSNumber)?.intValue ?? 400, italic: o["italic"] as? Bool ?? false)
    }

    static func item(_ o: J) -> HerdrItem? {
        let r = rect(o["rect"])
        let op = o["opacity"] == nil ? 1 : num(o["opacity"])
        switch o["t"] as? String ?? "" {
        case "rect":
            var border: (CGFloat, CGColor)?
            if let b = o["border"] as? [Any], b.count == 2, let c = color(b[1]) { border = (num(b[0]), c) }
            var shadow: HerdrShadow?
            if let s = o["shadow"] as? J, let c = color(s["color"]) {
                shadow = HerdrShadow(dx: num(s["dx"]), dy: num(s["dy"]), blur: num(s["blur"]), spread: num(s["spread"]), color: c)
            }
            return .rect(rect: r, fill: paint(o["fill"]), radius: corners(o["radius"]), border: border, shadow: shadow, opacity: op)
        case "text":
            let f = font(o["font"])
            return .text(rect: r, text: o["text"] as? String ?? "", font: f, color: color(o["color"]) ?? CGColor(gray: 1, alpha: 1),
                         align: HerdrAlign(rawValue: o["align"] as? String ?? "") ?? .left, truncate: o["truncate"] as? Bool ?? false,
                         lineHeight: o["line_height"] == nil ? f.size * 1.25 : num(o["line_height"]), opacity: op)
        case "image":
            return .image(rect: r, path: o["path"] as? String ?? "", fit: HerdrFit(rawValue: o["fit"] as? String ?? "") ?? .contain,
                          radius: corners(o["radius"]), opacity: op, grayscale: o["grayscale"] as? Bool ?? false)
        case "svg":
            return .svg(rect: r, id: (o["svg_id"] as? NSNumber)?.intValue ?? -1, tint: color(o["tint"]), rotate: num(o["rotate_deg"]), opacity: op)
        case "push_clip": return .pushClip(rect: r, radius: corners(o["radius"]))
        case "pop_clip": return .popClip
        case "slot":
            guard let s = o["slot"] as? J else { return nil }
            switch s["kind"] as? String ?? "" {
            case "pane":
                let p = s["padding"] as? [Any] ?? []
                let pad = CGSize(width: p.count > 1 ? num(p[1]) : 0, height: p.count > 0 ? num(p[0]) : 0)
                return .pane(rect: r, pane: s["pane"] as? String ?? "", padding: pad, opacity: s["opacity"] == nil ? 1 : num(s["opacity"]))
            case "native": return .native(rect: r, name: s["name"] as? String ?? "")
            default: return nil
            }
        default: return nil
        }
    }

    /// SvgPaths JSON → CGPaths (`cmds`: {"move_to":[x,y]}, {"line_to":…}, {"quad_to":[4]}, {"cubic_to":[6]}, "close").
    static func svg(_ v: Any?) -> HerdrSvg? {
        guard let o = v as? J else { return nil }
        let paths: [HerdrSvg.Path] = (o["paths"] as? [J] ?? []).map { p in
            let path = CGMutablePath()
            for c in p["cmds"] as? [Any] ?? [] {
                if let s = c as? String { if s == "close" { path.closeSubpath() }; continue }
                guard let d = c as? J, let (k, val) = d.first, let a = val as? [Any] else { continue }
                let n = a.map { num($0) }
                switch k {
                case "move_to" where n.count == 2: path.move(to: CGPoint(x: n[0], y: n[1]))
                case "line_to" where n.count == 2: if path.isEmpty { path.move(to: CGPoint(x: n[0], y: n[1])) } else { path.addLine(to: CGPoint(x: n[0], y: n[1])) }
                case "quad_to" where n.count == 4:
                    if path.isEmpty { path.move(to: .zero) }
                    path.addQuadCurve(to: CGPoint(x: n[2], y: n[3]), control: CGPoint(x: n[0], y: n[1]))
                case "cubic_to" where n.count == 6:
                    if path.isEmpty { path.move(to: .zero) }
                    path.addCurve(to: CGPoint(x: n[4], y: n[5]), control1: CGPoint(x: n[0], y: n[1]), control2: CGPoint(x: n[2], y: n[3]))
                default: break
                }
            }
            var stroke: (CGFloat, CGColor)?
            if let s = p["stroke"] as? [Any], s.count == 2, let c = color(s[1]) { stroke = (num(s[0]), c) }
            return HerdrSvg.Path(path: path, fill: color(p["fill"]), evenOdd: p["even_odd"] as? Bool ?? false, stroke: stroke,
                                 opacity: p["opacity"] == nil ? 1 : num(p["opacity"]))
        }
        return HerdrSvg(viewBox: rect(o["view_box"]), paths: paths)
    }

    static func effect(_ o: J) -> HerdrEffect? {
        let v = o["v"]
        switch o["t"] as? String ?? "" {
        case "play_sound": return (v as? String).map { .playSound($0) }
        case "set_badge": return .setBadge(v as? String)
        case "set_title": return .setTitle(v as? String)
        case "open_url": return (v as? String).map { .openURL($0) }
        case "focus_pane": return (v as? String).map { .focusPane($0) }
        case "pick_folder":
            let d = v as? J ?? [:]
            return .pickFolder(req: (d["req"] as? NSNumber)?.uint64Value ?? 0, prompt: d["prompt"] as? String)
        case "pick_files":
            let d = v as? J ?? [:]
            return .pickFiles(req: (d["req"] as? NSNumber)?.uint64Value ?? 0, multiple: d["multiple"] as? Bool ?? false)
        case "start_window_drag": return .startWindowDrag
        case "log":
            let d = v as? J ?? [:]
            return .log(level: (d["level"] as? NSNumber)?.intValue ?? 0, msg: d["msg"] as? String ?? "")
        case "clipboard": return (v as? String).map { .clipboard($0) }
        case "maximize": return .maximize
        case "app": return (v as? String).map { .app($0) }
        default: return nil
        }
    }

    public static func effects(_ json: String) -> [HerdrEffect] {
        guard let a = try? JSONSerialization.jsonObject(with: Data(json.utf8)) as? [J] else { return [] }
        return a.compactMap(effect)
    }

    public static func frame(_ json: String) -> HerdrFrame? {
        guard let o = try? JSONSerialization.jsonObject(with: Data(json.utf8)) as? J else { return nil }
        var f = HerdrFrame()
        f.layout = o["layout"] as? String
        f.items = (o["items"] as? [J] ?? []).compactMap(item)
        for (k, v) in o["svgs"] as? J ?? [:] { if let id = Int(k), let s = svg(v) { f.svgs[id] = s } }
        f.dragRegions = (o["drag_regions"] as? [Any] ?? []).map(rect)
        f.cursor = o["cursor"] as? String ?? "arrow"
        if let t = o["traffic_lights"] as? [Any], t.count == 2 { f.trafficLights = CGPoint(x: num(t[0]), y: num(t[1])) }
        f.trafficLightsHidden = o["traffic_lights_hidden"] as? Bool ?? false
        f.nextWakeMs = (o["next_wake_ms"] as? NSNumber)?.intValue
        f.effects = (o["effects"] as? [J] ?? []).compactMap(effect)
        f.diags = (o["diags"] as? [J] ?? []).map {
            HerdrDiag(file: $0["file"] as? String ?? "", line: ($0["line"] as? NSNumber)?.intValue, msg: $0["msg"] as? String ?? "",
                      level: $0["level"] as? String ?? "info")
        }
        f.focus = (o["focus"] as? NSNumber)?.uint64Value
        f.keys = o["keys"] as? [String]
        return f
    }
}

// MARK: input JSON

public enum HerdrInput {
    static func enc(_ t: String, _ v: Any?) -> String {
        var o: [String: Any] = ["t": t]
        if let v { o["v"] = v }
        return String(decoding: (try? JSONSerialization.data(withJSONObject: o, options: [.sortedKeys])) ?? Data(), as: UTF8.self)
    }

    public static func mods(_ f: NSEvent.ModifierFlags) -> [String: Bool] {
        ["shift": f.contains(.shift), "ctrl": f.contains(.control), "alt": f.contains(.option), "cmd": f.contains(.command),
         "function": f.contains(.function) && !f.contains(.numericPad)]
    }

    public static func resize(w: CGFloat, h: CGFloat, scale: CGFloat) -> String { enc("resize", ["w": w, "h": h, "scale": scale]) }
    public static func move(_ p: CGPoint, _ f: NSEvent.ModifierFlags) -> String { enc("mouse_move", ["x": p.x, "y": p.y, "mods": mods(f)]) }
    public static func down(_ p: CGPoint, button: Int, clicks: Int, _ f: NSEvent.ModifierFlags) -> String {
        enc("mouse_down", ["x": p.x, "y": p.y, "button": button, "clicks": max(1, min(255, clicks)), "mods": mods(f)])
    }
    public static func up(_ p: CGPoint, button: Int, _ f: NSEvent.ModifierFlags) -> String {
        enc("mouse_up", ["x": p.x, "y": p.y, "button": button, "mods": mods(f)])
    }
    /// `lines`: wheel deltas in lines; `phase` 0 none, 1 began, 2 changed, 3 ended.
    public static func scroll(_ p: CGPoint, dx: CGFloat, dy: CGFloat, lines: Bool, phase: Int) -> String {
        enc("scroll", ["x": p.x, "y": p.y, "dx": dx, "dy": dy, "lines": lines, "phase": phase])
    }
    public static func key(_ key: String, chars: String?, mods f: NSEvent.ModifierFlags, held: Bool) -> String {
        enc("key", ["key": key, "chars": chars.map { $0 as Any } ?? NSNull(), "mods": mods(f), "held": held])
    }
    /// ⌘V: the synthetic "paste" key carries the clipboard text in `chars` (events.rs convention).
    public static func paste(_ text: String) -> String {
        enc("key", ["key": "paste", "chars": text, "mods": mods([]), "held": false])
    }
    public static func drop(_ p: CGPoint, paths: [String]) -> String { enc("drop", ["x": p.x, "y": p.y, "paths": paths]) }
    public static func windowActive(_ on: Bool) -> String { enc("window_active", on) }

    /// GPUI key name for an NSEvent ("a", "enter", "escape", "left", "f5", …).
    /// h16: the chord of a key event the way the engine names bindings (`ctrl-alt-shift-cmd-fn-key`).
    public static func chordName(_ e: NSEvent) -> String {
        let m = mods(e.modifierFlags)
        var s = ""
        for (k, n) in [("ctrl", "ctrl-"), ("alt", "alt-"), ("shift", "shift-"), ("cmd", "cmd-"), ("function", "fn-")] where m[k] == true {
            s += n
        }
        return s + keyName(e)
    }

    public static func keyName(_ e: NSEvent) -> String {
        switch e.keyCode {
        case 36, 76: return "enter"
        case 48: return "tab"
        case 49: return "space"
        case 51: return "backspace"
        case 53: return "escape"
        case 117: return "delete"
        case 123: return "left"
        case 124: return "right"
        case 125: return "down"
        case 126: return "up"
        case 115: return "home"
        case 119: return "end"
        case 116: return "pageup"
        case 121: return "pagedown"
        case 114: return "insert"
        default: break
        }
        let fkeys: [UInt16: Int] = [122: 1, 120: 2, 99: 3, 118: 4, 96: 5, 97: 6, 98: 7, 100: 8, 101: 9, 109: 10, 103: 11, 111: 12]
        if let n = fkeys[e.keyCode] { return "f\(n)" }
        let c = (e.charactersIgnoringModifiers ?? "").lowercased()
        return c.isEmpty ? "unidentified" : c
    }
}
