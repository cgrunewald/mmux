// h14: herdr display-list decoding, input JSON, CoreText measure and the painter (no engine, no window).
import AppKit
import XCTest
@testable import MmuxUI

final class HerdrTests: XCTestCase {
    let frameJSON = """
    {"layout":"pixel-hq","focus":7,"traffic_lights":[12,16],"next_wake_ms":33,"cursor":"pointer",
     "drag_regions":[{"x":0,"y":0,"w":100,"h":40}],
     "svgs":{"3":{"view_box":{"x":0,"y":0,"w":10,"h":10},"paths":[{"cmds":[{"move_to":[0,0]},{"line_to":[10,0]},{"line_to":[10,10]},"close"],"fill":[255,0,0,255],"even_odd":false,"stroke":null,"opacity":1}]}},
     "items":[
      {"t":"rect","rect":{"x":0,"y":0,"w":20,"h":20},"fill":{"solid":[0,0,255,255]},"radius":{"tl":4,"tr":4,"br":4,"bl":4},"border":[1,[255,255,255,255]],"shadow":null,"opacity":1},
      {"t":"push_clip","rect":{"x":0,"y":0,"w":50,"h":50},"radius":{"tl":0,"tr":0,"br":0,"bl":0}},
      {"t":"text","rect":{"x":0,"y":0,"w":80,"h":16},"text":"Hi","font":{"family":"system-ui","size":13,"weight":600,"italic":false},"color":[255,255,255,255],"align":"center","truncate":true,"line_height":16,"opacity":1},
      {"t":"svg","rect":{"x":0,"y":0,"w":10,"h":10},"svg_id":3,"tint":null,"rotate_deg":0,"opacity":1},
      {"t":"pop_clip"},
      {"t":"slot","rect":{"x":100,"y":0,"w":200,"h":100},"slot":{"kind":"pane","pane":"h/p","padding":[4,8],"opacity":1}},
      {"t":"slot","rect":{"x":0,"y":100,"w":200,"h":20},"slot":{"kind":"native","name":"mmux.status"}},
      {"t":"rect","rect":{"x":0,"y":0,"w":1,"h":1},"fill":{"linear":{"angle_deg":90,"stops":[[0,[0,0,0,255]],[1,[255,255,255,255]]]}},"radius":{"tl":0,"tr":0,"br":0,"bl":0},"border":null,"shadow":{"dx":0,"dy":2,"blur":4,"spread":0,"color":[0,0,0,128]},"opacity":0.5}
     ],
     "effects":[{"t":"clipboard","v":"x"},{"t":"maximize"},{"t":"focus_pane","v":"h/p"},{"t":"set_badge","v":null}],
     "diags":[{"file":"mods/a/main.js","line":3,"msg":"boom","level":"error"}]}
    """

    func testFrameDecodes() throws {
        let f = try XCTUnwrap(HerdrJSON.frame(frameJSON))
        XCTAssertEqual(f.layout, "pixel-hq")
        XCTAssertEqual(f.focus, 7)
        XCTAssertEqual(f.trafficLights, CGPoint(x: 12, y: 16))
        XCTAssertEqual(f.nextWakeMs, 33)
        XCTAssertEqual(f.items.count, 8)
        XCTAssertEqual(f.svgs[3]?.paths.count, 1)
        guard case .pane(let r, let id, let pad, _) = f.items[5] else { return XCTFail("pane slot") }
        XCTAssertEqual(r, CGRect(x: 100, y: 0, width: 200, height: 100))
        XCTAssertEqual(id, "h/p")
        XCTAssertEqual(pad, CGSize(width: 8, height: 4), "padding is [vertical, horizontal]")
        guard case .native(_, let name) = f.items[6] else { return XCTFail("native slot") }
        XCTAssertEqual(name, "mmux.status")
        guard case .text(_, _, let font, _, let align, let tr, _, _) = f.items[2] else { return XCTFail("text") }
        XCTAssertEqual(font.weight, 600); XCTAssertEqual(align, .center); XCTAssertTrue(tr)
        XCTAssertEqual(f.effects, [.clipboard("x"), .maximize, .focusPane("h/p"), .setBadge(nil)])
        XCTAssertEqual(f.diags.first?.text, "mods/a/main.js:3: error: boom")
    }

    func testInputJSON() throws {
        let o = try JSONSerialization.jsonObject(with: Data(HerdrInput.down(CGPoint(x: 3, y: 4), button: 0, clicks: 2, [.command]).utf8)) as! [String: Any]
        XCTAssertEqual(o["t"] as? String, "mouse_down")
        let v = o["v"] as! [String: Any]
        XCTAssertEqual(v["clicks"] as? Int, 2)
        XCTAssertEqual((v["mods"] as! [String: Bool])["cmd"], true)
        let p = try JSONSerialization.jsonObject(with: Data(HerdrInput.paste("hello").utf8)) as! [String: Any]
        XCTAssertEqual((p["v"] as! [String: Any])["key"] as? String, "paste")
        XCTAssertEqual((p["v"] as! [String: Any])["chars"] as? String, "hello")
    }

    func testMeasureWrapsAndFallsBack() {
        let one = HerdrText.measure(text: "hello world", family: "system-ui", size: 13, weight: 400, italic: false, maxW: nil)
        let wrapped = HerdrText.measure(text: "hello world", family: "system-ui", size: 13, weight: 400, italic: false, maxW: Float(one.0 / 2 + 4))
        XCTAssertGreaterThan(one.0, 30)
        XCTAssertEqual(wrapped.1, one.1 * 2, accuracy: 0.5, "two lines")
        XCTAssertLessThanOrEqual(wrapped.0, one.0 / 2 + 4)
        // an uninstalled mono family falls back to a monospaced font (CONTRACTS decision 9)
        let f = HerdrText.font(HerdrFont(family: "Not A Real Mono", size: 12, weight: 400, italic: false))
        XCTAssertTrue(CTFontGetSymbolicTraits(f).contains(.traitMonoSpace))
    }

    func testPainterFillsRoundedRect() throws {
        let f = try XCTUnwrap(HerdrJSON.frame(frameJSON))
        let ctx = CGContext(data: nil, width: 40, height: 40, bitsPerComponent: 8, bytesPerRow: 160,
                            space: CGColorSpace(name: CGColorSpace.sRGB)!, bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)!
        var p = HerdrPainter(ctx: ctx, svgs: f.svgs, images: HerdrImages(), time: 0)
        p.draw(f.items[0...0])
        let px = ctx.data!.assumingMemoryBound(to: UInt8.self)
        func at(_ x: Int, _ y: Int) -> (UInt8, UInt8, UInt8, UInt8) {
            let i = ((39 - y) * 40 + x) * 4   // CG bitmap rows are bottom-up
            return (px[i], px[i + 1], px[i + 2], px[i + 3])
        }
        XCTAssertEqual(at(10, 10).2, 255, "blue fill inside")
        XCTAssertEqual(at(0, 0).3, 0, "rounded corner stays clear")
        XCTAssertEqual(at(30, 30).3, 0, "nothing outside the rect")
    }

    // h16: frame `keys`, app effects, the chord name the engine binds, a slot's terminal area
    func testKeysAppEffectsChordsAndTermRect() throws {
        let j = #"{"layout":"x","items":[],"keys":["ctrl-shift-m","cmd-p"],"effects":[{"t":"app","v":"minimize"},{"t":"app","v":"paste"}]}"#
        let f = try XCTUnwrap(HerdrJSON.frame(j))
        XCTAssertEqual(f.keys, ["ctrl-shift-m", "cmd-p"])
        XCTAssertEqual(f.effects, [.app("minimize"), .app("paste")])
        XCTAssertNil(try XCTUnwrap(HerdrJSON.frame(#"{"layout":"x","items":[]}"#)).keys, "no keys = unchanged")
        func key(_ chars: String, _ code: UInt16, _ f: NSEvent.ModifierFlags) -> NSEvent {
            NSEvent.keyEvent(with: .keyDown, location: .zero, modifierFlags: f, timestamp: 0, windowNumber: 0, context: nil,
                             characters: chars, charactersIgnoringModifiers: chars, isARepeat: false, keyCode: code)!
        }
        XCTAssertEqual(HerdrInput.chordName(key("M", 46, [.control, .shift])), "ctrl-shift-m")
        XCTAssertEqual(HerdrInput.chordName(key("p", 35, [.command])), "cmd-p")
        XCTAssertEqual(HerdrInput.chordName(key("a", 0, [])), "a")
        XCTAssertEqual(HerdrInput.chordName(key("\u{1b}", 53, [.option])), "alt-escape")
        XCTAssertEqual(HerdrCanvasView.termRect(CGRect(x: 100, y: 50, width: 400, height: 300), padding: CGSize(width: 14, height: 16)),
                       CGRect(x: 114, y: 66, width: 372, height: 268), "slot minus padding [v, h]")
    }
}
