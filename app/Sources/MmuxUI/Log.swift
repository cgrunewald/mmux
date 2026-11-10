// App logging (docs/logging.md). Swift records go to the core's `app.jsonl` (JSON lines, redacted,
// rotated) once the app wires `Log.sink` to MmuxCore's `CoreLog` at launch; warnings and errors are
// also echoed to stderr as `mmux: <message>` (what the app printed before).
import Foundation

public enum Log {
    public enum Level: Int32 { case trace = 0, debug, info, warn, error }

    private static let lock = NSLock()
    nonisolated(unsafe) private static var _sink: ((Level, String, String) -> Void)?

    /// Where records go (set once at launch: `CoreLog.log`). Unset: stderr echo only.
    public static var sink: ((Level, String, String) -> Void)? {
        get { lock.lock(); defer { lock.unlock() }; return _sink }
        set { lock.lock(); _sink = newValue; lock.unlock() }
    }

    public static func write(_ level: Level, _ category: String, _ message: String, echo: Bool) {
        sink?(level, category, message)
        if echo { fputs("mmux: \(message)\n", stderr) }
    }

    public static func debug(_ category: String, _ message: String) { write(.debug, category, message, echo: false) }
    public static func info(_ category: String, _ message: String) { write(.info, category, message, echo: false) }
    public static func warn(_ category: String, _ message: String, echo: Bool = true) { write(.warn, category, message, echo: echo) }
    public static func error(_ category: String, _ message: String, echo: Bool = true) { write(.error, category, message, echo: echo) }
}
