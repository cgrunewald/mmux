// h14: the herdr engine behind MmuxUI's HerdrCanvasView (HerdrHost), started with the app's core.
import Foundation
import MmuxCore
import MmuxUI

extension CoreBridge: HerdrHost {
    func herdrInput(_ json: String) -> String? { core?.herdrInput(json) }
    func herdrFrame(nowMs: UInt64) -> String? { core?.herdrFrame(nowMs: nowMs) }
    func herdrResendSvgs() { core?.herdrResendSvgs() }

    /// Starts the engine and installs the canvas on `root`. Home: $MMUX_HERDR_HOME, else `<config>/herdr`.
    /// UI tests: $MMUX_HERDR_LAYOUT picks the first layout, $MMUX_HERDR_CLOCK_MS fixes the engine clock.
    func startHerdr(root: RootView, configDir: String) {
        let env = ProcessInfo.processInfo.environment
        var opts: [String: Any] = ["home": env["MMUX_HERDR_HOME"] ?? "\(configDir)/herdr"]
        if let l = env["MMUX_HERDR_LAYOUT"], !l.isEmpty { opts["layout"] = l }
        let clock = env["MMUX_HERDR_CLOCK_MS"].flatMap { UInt64($0) }
        if let clock { opts["clock_ms"] = clock }
        do {
            try core.herdrStart(options: opts, measure: HerdrText.measure)
        } catch {
            fputs("mmux: herdr engine did not start: \(error)\n", stderr)
            return
        }
        HerdrCanvasView.install(in: root, host: self, fixedClock: clock != nil)
    }
}
