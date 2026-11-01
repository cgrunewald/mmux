import AppKit
import XCTest
@testable import MmuxUI

/// Wave 12: A6 pane state fields from core, Z10 `--os` request decoding (no events are posted here).
final class Wave12Tests: XCTestCase {
    func testPaneStateFieldsDecode() throws {
        let j = """
        {"id":"pane:forge/7","pane":{"host_id":"h","pane_id":"7"},"rect":{"x":0,"y":0,"w":300,"h":200},
         "header_rect":{"x":0,"y":0,"w":300,"h":26},"term_rect":{"x":0,"y":32,"w":272,"h":160},"cols":36,"rows":8,
         "focused":false,"dimmed":true,"zoomed":false,"focus_line":null,
         "header":{"machine":"forge","machine_color":"#9fe0c4","cwd":"~","branch":null,"title":""},
         "exited":false,"conn":"stale","overlay":"forge offline · last output","overlay_color":"muted","content_alpha":0.45}
        """
        let p = try JSONDecoder().decode(PaneModel.self, from: Data(j.utf8))
        XCTAssertEqual(p.conn, "stale")
        XCTAssertEqual(p.overlay, "forge offline · last output")
        XCTAssertEqual(p.content_alpha, 0.45)
        // older core JSON without the fields still decodes (live)
        let old = j.replacingOccurrences(of: ",\"conn\":\"stale\",\"overlay\":\"forge offline · last output\",\"overlay_color\":\"muted\",\"content_alpha\":0.45", with: "")
        let q = try JSONDecoder().decode(PaneModel.self, from: Data(old.utf8))
        XCTAssertNil(q.overlay); XCTAssertNil(q.content_alpha)
    }

    func testOsRequestDecodesWithInnerRequest() throws {
        let j = #"{"kind":"os","window":1,"request":{"kind":"click","window":1,"x":12,"y":34,"button":"left","count":2,"mods":["cmd"]}}"#
        let r = try CtlUIRequest.decode(Data(j.utf8))
        XCTAssertEqual(r, .os(window: 1, request: .click(window: 1, x: 12, y: 34, button: "left", count: 2, mods: ["cmd"])))
        XCTAssertEqual(r.window, 1)
        // the synthetic path refuses it (it must go through OSInput)
        let w = NSWindow(contentRect: .init(x: 0, y: 0, width: 10, height: 10), styleMask: [], backing: .buffered, defer: true)
        if case .success = EventSynth.perform(r, in: w) { XCTFail("synthetic path must not run --os requests") }
    }

    func testOsEventsForAClickAndKeys() throws {
        let w = NSWindow(contentRect: .init(x: 100, y: 100, width: 400, height: 300), styleMask: [], backing: .buffered, defer: true)
        let c = try XCTUnwrap(OSInput.events(.click(window: 1, x: 10, y: 20, button: "left", count: 2, mods: []), in: w))
        XCTAssertEqual(c.events.map(\.type), [.mouseMoved, .leftMouseDown, .leftMouseUp, .leftMouseDown, .leftMouseUp])
        XCTAssertEqual(c.events[3].getIntegerValueField(.mouseEventClickState), 2)
        XCTAssertEqual(c.last, .leftMouseUp)
        let k = try XCTUnwrap(OSInput.events(.keys(window: 1, events: [CtlKey(keycode: 40, chars: "k", text: "k", mods: 8, is_repeat: nil, is_release: nil),
                                                                       CtlKey(keycode: 0xFFFF, chars: "é", text: "é", mods: 0, is_repeat: nil, is_release: nil)]), in: w))
        XCTAssertEqual(k.events.map(\.type), [.keyDown, .keyUp, .keyDown, .keyUp])
        XCTAssertTrue(k.events[0].flags.contains(.maskCommand))
        XCTAssertEqual(k.events[0].getIntegerValueField(.keyboardEventKeycode), 40)
        XCTAssertNil(OSInput.events(.approve(window: 1, agent: "a", what: "pointer"), in: w))
    }
}
