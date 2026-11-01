// Command-line flags (§14 headless and test modes).
//   --offscreen            no visible window; render offscreen (ctl shot works the same)
//   --fixture <path>       fake in-memory hosts from a fixture file (core Fixture mode)
//   --drive                read ctl commands from stdin, one per line
//   --config <dir>         config dir (default ~/.config/mmux)
//   --data <dir>           data dir (default ~/Library/Application Support/mmux)
//   --ctl-socket <path>    ctl socket override
//   --size WxH             window content size in points (default 1480x860)
//   --preview <state> [--theme T] --out <png>   render the static mock scene (no core)
import Foundation

struct Args {
    var offscreen = false
    var fixture: String?
    var drive = false
    var config: String?
    var data: String?
    var ctlSocket: String?
    var size = CGSize(width: 1480, height: 860)
    var preview: String?
    var theme: String?
    var out: String?
    var compare: (String, String)?

    static func parse(_ argv: [String]) -> Args {
        var a = Args()
        var i = 1
        func next() -> String? { i += 1; return i < argv.count ? argv[i] : nil }
        while i < argv.count {
            switch argv[i] {
            case "--offscreen": a.offscreen = true
            case "--fixture": a.fixture = next().map { ($0 as NSString).expandingTildeInPath }
            case "--drive": a.drive = true
            case "--config": a.config = next().map { ($0 as NSString).expandingTildeInPath }
            case "--data": a.data = next().map { ($0 as NSString).expandingTildeInPath }
            case "--ctl-socket": a.ctlSocket = next()
            case "--size":
                if let s = next() {
                    let p = s.lowercased().split(separator: "x").compactMap { Double($0) }
                    if p.count == 2 { a.size = CGSize(width: p[0], height: p[1]) }
                }
            case "--preview": a.preview = next()
            case "--theme": a.theme = next()
            case "--out": a.out = next()
            case "--compare": if let x = next(), let y = next() { a.compare = (x, y) }
            default: break // -NSDocumentRevisionsDebugMode etc.
            }
            i += 1
        }
        return a
    }
}
