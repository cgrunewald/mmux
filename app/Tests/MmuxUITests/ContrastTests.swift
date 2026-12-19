// fu-ui: WCAG 2.2 AA for the Swift theme mirror (Theme.swift BuiltinThemes, all 4 themes) and the rules that keep
// `faint` decorative. The Rust tables are checked by crates/mmux-model/tests/theme_contrast.rs; this catches the
// mirror drifting and a view drawing text in the decorative grey again.
import AppKit
import XCTest
@testable import MmuxUI

final class ContrastTests: XCTestCase {
    static let textTokens = ["fg", "text", "muted", "ok", "err", "warn", "kw", "fn", "addfg", "delfg"]

    /// The opaque surfaces text sits on (as crates/mmux-model/src/theme.rs `text_surfaces`).
    static func surfaces(_ t: UITheme) -> [(String, NSColor)] {
        let term = t["term"], insp = UITheme.over(t["insp"], term), side = UITheme.over(t["side"], term)
        let scrim = UITheme.over(CSSColor.parse("rgba(10,11,16,.28)"), term)
        return [("term", term), ("insp", insp), ("side/term", side), ("pop/term", UITheme.over(t["pop"], term)),
                ("pop/scrim", UITheme.over(t["pop"], scrim)), ("pop/insp", UITheme.over(t["pop"], insp)),
                ("sel/insp", UITheme.over(t["sel"], insp)), ("sel/side", UITheme.over(t["sel"], side)),
                ("sel/term", UITheme.over(t["sel"], term)), ("hover/insp", UITheme.over(t["hover"], insp))]
    }

    func testEveryTextTokenIsAAOnEverySurfaceInEveryTheme() {
        var fails: [String] = []
        for name in BuiltinThemes.names {
            let t = UITheme(BuiltinThemes.model(name))
            for k in Self.textTokens {
                for (s, bg) in Self.surfaces(t) {
                    let r = UITheme.contrast(t[k], bg)
                    if r < 4.5 { fails.append("\(name): \(k) on \(s): \(String(format: "%.2f", r)):1") }
                }
            }
            let insp = Self.surfaces(t)[1].1
            for (k, tint) in [("addfg", "add"), ("delfg", "del")] {
                let r = UITheme.contrast(t[k], UITheme.over(t[tint], insp))
                if r < 4.5 { fails.append("\(name): \(k) on \(tint): \(String(format: "%.2f", r)):1") }
            }
        }
        XCTAssert(fails.isEmpty, "text below 4.5:1:\n" + fails.joined(separator: "\n"))
    }

    func testControlOutlinesAre3To1() {
        var fails: [String] = []
        for name in BuiltinThemes.names {
            let t = UITheme(BuiltinThemes.model(name))
            for (s, bg) in Self.surfaces(t).prefix(6) {
                let r = UITheme.contrast(UITheme.over(t.input, bg), bg)
                if r < 3 { fails.append("\(name): input on \(s): \(String(format: "%.2f", r)):1") }
            }
            // the old outline (line2) is a hairline: the reason `input` exists
            XCTAssertLessThan(UITheme.contrast(UITheme.over(t["line2"], t["term"]), t["term"]), 3, name)
        }
        XCTAssert(fails.isEmpty, fails.joined(separator: "\n"))
    }

    /// Machine colours drawn as words (the status bar's mode label, an inspector's links) go through `readable`.
    func testMachineColoursAsTextAreReadable() {
        for name in BuiltinThemes.names {
            let m = BuiltinThemes.model(name), t = UITheme(m)
            for (s, bg) in Self.surfaces(t) {
                for hex in m.machine {
                    let c = t.readable(CSSColor.parse(hex), on: bg)
                    XCTAssertGreaterThanOrEqual(UITheme.contrast(c, bg), 4.5, "\(name) \(hex) on \(s)")
                }
            }
        }
        // a colour that already reads is left alone
        let g = UITheme(BuiltinThemes.model("graphite"))
        XCTAssertEqual(g.readable(g["fg"], on: g["term"]).hexString, g["fg"].hexString)
        // and paper's teal really needed it (3.2:1 on the sidebar)
        let p = UITheme(BuiltinThemes.model("paper"))
        XCTAssertLessThan(UITheme.contrast(CSSColor.parse("#0594a3"), Self.surfaces(p)[2].1), 4.5)
    }

    /// GH #34: a sidebar workspace header: its index on the chip tinted with the workspace colour (any machine colour,
    /// or none; always `fg`) and its name on the sidebar (`fg` active, `muted` not) are AA in every theme.
    func testWorkspaceHeaderChipAndLabelAreAA() {
        var fails: [String] = []
        for name in BuiltinThemes.names {
            let m = BuiltinThemes.model(name), t = UITheme(m)
            let side = Self.surfaces(t)[2].1
            let chips: [(String, NSColor)] = [("none", UITheme.over(t["muted"].withAlphaComponent(SidebarView.chipAlpha(nil)), side))]
                + m.machine.map { hex in (hex, UITheme.over(CSSColor.parse(hex).withAlphaComponent(SidebarView.chipAlpha(hex)), side)) }
            for ink in ["fg", "muted"] {
                if UITheme.contrast(t[ink], side) < 4.5 { fails.append("\(name): \(ink) label on side") }
                for (c, bg) in chips where ink == "fg" && UITheme.contrast(t[ink], bg) < 4.5 {
                    fails.append("\(name): \(ink) index on \(c) chip: \(String(format: "%.2f", UITheme.contrast(t[ink], bg))):1")
                }
            }
        }
        XCTAssert(fails.isEmpty, fails.joined(separator: "\n"))
    }

    /// `faint` named by core or an app is text: it draws as `muted`. `decor` is the only way to the grey.
    func testFaintTokenDrawsMuted() {
        for name in BuiltinThemes.names {
            let t = UITheme(BuiltinThemes.model(name))
            XCTAssertEqual(t.color("faint").hexString, t["muted"].hexString, name)
            XCTAssertNotEqual(t.decor.hexString, t["muted"].hexString, name)
        }
    }

    /// No view reads the decorative grey by name: text is `muted`, separators / the scroller knob use `t.decor`.
    /// (Theme.swift defines it; WebPanel.swift hands `--mmux-faint` to panels; PreviewScene.swift paints a
    /// terminal's dim text with it, which is program output, not UI.)
    func testNoViewDrawsTextInFaint() throws {
        let dir = URL(fileURLWithPath: #filePath).deletingLastPathComponent().deletingLastPathComponent()
            .deletingLastPathComponent().appendingPathComponent("Sources/MmuxUI")
        let allowed: Set<String> = ["Theme.swift", "WebPanel.swift", "PreviewScene.swift"]
        var hits: [String] = []
        for f in try FileManager.default.contentsOfDirectory(atPath: dir.path) where f.hasSuffix(".swift") && !allowed.contains(f) {
            let src = try String(contentsOf: dir.appendingPathComponent(f), encoding: .utf8)
            for (i, line) in src.components(separatedBy: "\n").enumerated() {
                let code = line.components(separatedBy: "//").first ?? line
                if code.contains("\"faint\"") { hits.append("\(f):\(i + 1): \(line.trimmingCharacters(in: .whitespaces))") }
            }
        }
        XCTAssert(hits.isEmpty, "use t[\"muted\"] for text, t.decor for separators:\n" + hits.joined(separator: "\n"))
    }
}
