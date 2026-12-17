// Live settings in the Apps tab: core's `SettingsView` JSON (hand-written here, the shape of crates/mmux-model
// apps.rs) decodes into the row, and the form lays out its scope popup, one control per key and the resets as
// elements, so `ctl click --el` hits the drawn controls. The popups list core's commands.
import AppKit
import XCTest
@testable import MmuxUI

final class AppsSettingsTests: XCTestCase {
    static let json = #"""
    {"header": "Apps", "rows": [{
      "id": "insp.apps.row:agent-farm", "app": "agent-farm", "state": "running", "title": "agent-farm", "detail": "0.2.0",
      "instances": [], "collapsed": false,
      "actions": [{"id": "insp.apps.action:settings:agent-farm", "label": "Settings", "command": "apps settings agent-farm"},
                  {"id": "insp.apps.action:restart:agent-farm", "label": "Restart", "command": "apps restart agent-farm"}],
      "settings": {
        "id": "insp.apps.settings:agent-farm",
        "scope": {"id": "insp.apps.settings.scope:agent-farm", "label": "All machines", "value": "*", "options": [
          {"value": "*", "label": "All machines", "command": "apps scope agent-farm '*'", "selected": true},
          {"value": "forge", "label": "forge", "command": "apps scope agent-farm forge", "selected": false}]},
        "fields": [
          {"id": "insp.apps.setting:agent-farm/max_agents", "key": "max_agents", "kind": "int", "value": "3", "source": "all machines",
           "overridden": true, "reset_id": "insp.apps.setting.reset:agent-farm/max_agents", "help": "Agents this machine runs at once",
           "detail": "int 1–8 · set per machine on forge: 6", "per_machine": true},
          {"id": "insp.apps.setting:agent-farm/model", "key": "model", "kind": "enum", "value": "sonnet", "source": "default",
           "overridden": false, "detail": "one of sonnet, opus", "choices": ["sonnet", "opus"],
           "choice_commands": ["apps set agent-farm '*' model sonnet", "apps set agent-farm '*' model opus"], "per_machine": false},
          {"id": "insp.apps.setting:agent-farm/auto_merge", "key": "auto_merge", "kind": "bool", "value": "false", "source": "default",
           "overridden": false, "detail": "bool", "per_machine": false},
          {"id": "insp.apps.setting:agent-farm/repo", "key": "repo", "kind": "string", "value": "", "source": "default",
           "overridden": false, "detail": "string", "per_machine": false, "future_field": 1}
        ]}
    }]}
    """#

    func model() throws -> AppsViewModel { try JSONDecoder().decode(AppsViewModel.self, from: Data(Self.json.utf8)) }

    func testDecodesTheForm() throws {
        let row = try XCTUnwrap(try model().rows?.first)
        let st = try XCTUnwrap(row.settings)
        XCTAssertEqual(st.scope?.options?.map(\.value), ["*", "forge"])
        let f = try XCTUnwrap(st.fields)
        XCTAssertEqual(f.map(\.kind), ["int", "enum", "bool", "string"])
        XCTAssertEqual(f[0].reset_id, "insp.apps.setting.reset:agent-farm/max_agents")
        XCTAssertEqual(f[1].choice_commands?.last, "apps set agent-farm '*' model opus")
        // an older core's row (no settings) still decodes
        let old = try JSONDecoder().decode(AppsViewModel.Row.self, from: Data(#"{"id": "insp.apps.row:x"}"#.utf8))
        XCTAssertNil(old.settings)
    }

    func testFormLaysOutItsControlsAsElements() throws {
        let m = try model()
        var els: [(String, CGRect)] = []
        let theme = UITheme(BuiltinThemes.model("graphite"))
        let rep = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: 420, pixelsHigh: 600, bitsPerSample: 8, samplesPerPixel: 4,
                                   hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB, bytesPerRow: 0, bitsPerPixel: 0)!
        NSGraphicsContext.saveGraphicsState()
        NSGraphicsContext.current = NSGraphicsContext(bitmapImageRep: rep)
        _ = AppsView(model: m).layout(y: 0, width: 420, theme: theme, draw: true, els: &els)
        NSGraphicsContext.restoreGraphicsState()
        let rect = { (id: String) in els.first { $0.0 == id }?.1 }
        let form = try XCTUnwrap(rect("insp.apps.settings:agent-farm"))
        for id in ["insp.apps.settings.scope:agent-farm", "insp.apps.setting:agent-farm/max_agents", "insp.apps.setting:agent-farm/model",
                   "insp.apps.setting:agent-farm/auto_merge", "insp.apps.setting:agent-farm/repo", "insp.apps.setting.reset:agent-farm/max_agents"] {
            let r = try XCTUnwrap(rect(id), id)
            XCTAssertTrue(form.contains(CGPoint(x: r.midX, y: r.midY)), "\(id) inside the form")
            XCTAssertLessThanOrEqual(r.maxX, 420 - AppsView.pad + 1, "\(id) fits the width")
        }
        XCTAssertNil(rect("insp.apps.setting.reset:agent-farm/model"), "no reset where nothing is set")
        // one row per key, top to bottom
        let ys = ["max_agents", "model", "auto_merge", "repo"].compactMap { rect("insp.apps.setting:agent-farm/\($0)")?.minY }
        XCTAssertEqual(ys, ys.sorted())
        XCTAssertEqual(Set(ys).count, 4)
        // the popups: the scope's options and an enum's choices are core commands; a number field has none (core prompts)
        XCTAssertEqual(AppsView.menuItems("insp.apps.settings.scope:agent-farm", model: m)?.map(\.1), ["apps scope agent-farm '*'", "apps scope agent-farm forge"])
        XCTAssertEqual(AppsView.menuItems("insp.apps.setting:agent-farm/model", model: m)?.map(\.2), [true, false])
        XCTAssertNil(AppsView.menuItems("insp.apps.setting:agent-farm/max_agents", model: m))
    }
}
