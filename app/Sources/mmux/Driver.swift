// --drive: read ctl commands from stdin, one per line (like stet --drive), print one JSON reply per line.
// A line that is a JSON object is sent to the ctl socket as-is. Any other line is a `mmux ctl` command
// line; it is run through the Rust ctl client (`mmux-ctl`) so argument parsing stays in Rust.
// "quit" exits the app.
import Foundation

final class Driver {
    let socket: String
    /// `@intent <json>` lines: dispatch an Intent directly (test setup, e.g. closing the fixture's connect sheet
    /// without moving the ghost pointer).
    var dispatch: ((String) -> Void)?
    /// `@vm <json>` lines: test overlay merged over core's view model (states the fixture can't produce).
    var patch: ((String) -> Bool)?
    init(socket: String) { self.socket = socket }

    func start() {
        Thread.detachNewThread { [socket, self] in
            while let line = readLine() {
                let l = line.trimmingCharacters(in: .whitespaces)
                if l.isEmpty || l.hasPrefix("#") { continue }
                if l == "quit" || l == "exit" { DispatchQueue.main.async { exit(0) } ; return }
                if l.hasPrefix("@intent ") {
                    let j = String(l.dropFirst(8))
                    DispatchQueue.main.sync { self.dispatch?(j) }
                    print("{\"ok\":true,\"result\":{\"intent\":\(j)}}"); fflush(stdout); continue
                }
                if l.hasPrefix("@vm ") {
                    let j = String(l.dropFirst(4))
                    var ok = false
                    DispatchQueue.main.sync { ok = self.patch?(j) ?? false }
                    print(ok ? "{\"ok\":true}" : "{\"ok\":false,\"error\":\"bad @vm json\"}"); fflush(stdout); continue
                }
                let out: String
                if l.hasPrefix("{") { out = CtlSocket.call(socket, line: l) ?? "{\"ok\":false,\"error\":\"socket\"}" }
                else { out = Driver.runCtl(socket: socket, line: l) }
                print(out); fflush(stdout)
            }
            DispatchQueue.main.async { exit(0) }
        }
    }

    static func ctlBinary() -> String? {
        if let e = ProcessInfo.processInfo.environment["MMUX_CTL_BIN"] { return e }
        let exe = URL(fileURLWithPath: CommandLine.arguments[0]).resolvingSymlinksInPath().deletingLastPathComponent()
        let c = exe.appendingPathComponent("mmux-ctl").path
        return FileManager.default.isExecutableFile(atPath: c) ? c : nil
    }

    static func runCtl(socket: String, line: String) -> String {
        guard let bin = ctlBinary() else { return "{\"ok\":false,\"error\":\"mmux-ctl not found (set MMUX_CTL_BIN)\"}" }
        let p = Process()
        p.executableURL = URL(fileURLWithPath: bin)
        p.arguments = shellSplit(line)
        var env = ProcessInfo.processInfo.environment
        env["MMUX_CTL"] = socket
        p.environment = env
        let pipe = Pipe()
        p.standardOutput = pipe
        p.standardError = pipe
        do { try p.run() } catch { return "{\"ok\":false,\"error\":\"\(error)\"}" }
        let d = pipe.fileHandleForReading.readDataToEndOfFile()
        p.waitUntilExit()
        return String(decoding: d, as: UTF8.self).trimmingCharacters(in: .whitespacesAndNewlines)
    }

    /// Minimal POSIX-ish word splitting ('…', "…", backslash).
    static func shellSplit(_ s: String) -> [String] {
        var out: [String] = [], cur = "", q: Character? = nil, esc = false, has = false
        for ch in s {
            if esc { cur.append(ch); esc = false; continue }
            if ch == "\\" && q != "'" { esc = true; has = true; continue }
            if let qq = q { if ch == qq { q = nil } else { cur.append(ch) }; continue }
            if ch == "'" || ch == "\"" { q = ch; has = true; continue }
            if ch == " " || ch == "\t" { if has || !cur.isEmpty { out.append(cur) }; cur = ""; has = false; continue }
            cur.append(ch)
        }
        if has || !cur.isEmpty { out.append(cur) }
        return out
    }
}

enum CtlSocket {
    /// One request line → one reply line.
    static func call(_ path: String, line: String) -> String? {
        let fd = socket(AF_UNIX, SOCK_STREAM, 0)
        guard fd >= 0 else { return nil }
        defer { close(fd) }
        var addr = sockaddr_un()
        addr.sun_family = sa_family_t(AF_UNIX)
        let bytes = Array(path.utf8)
        guard bytes.count < MemoryLayout.size(ofValue: addr.sun_path) else { return nil }
        withUnsafeMutableBytes(of: &addr.sun_path) { p in for (i, b) in bytes.enumerated() { p[i] = b }; p[bytes.count] = 0 }
        let ok = withUnsafePointer(to: &addr) {
            $0.withMemoryRebound(to: sockaddr.self, capacity: 1) { connect(fd, $0, socklen_t(MemoryLayout<sockaddr_un>.size)) }
        }
        guard ok == 0 else { return nil }
        let data = Array((line + "\n").utf8)
        _ = data.withUnsafeBytes { write(fd, $0.baseAddress, data.count) }
        var buf = [UInt8](repeating: 0, count: 65536), out = [UInt8]()
        while true {
            let n = read(fd, &buf, buf.count)
            if n <= 0 { break }
            out += buf[0..<n]
            if out.last == 10 { break }
        }
        return String(decoding: out, as: UTF8.self).trimmingCharacters(in: .newlines)
    }
}
