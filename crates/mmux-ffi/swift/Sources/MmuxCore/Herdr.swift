// herdr engine (docs/ffi-api.md §8): typed wrapper over mmux_herdr_* in include/mmux_core.h.
import Foundation
import MmuxCoreFFI

/// Text measurement for herdr layout: (text, family, size, weight, italic, maxWidth or nil) → (w, h).
/// Called on the herdr thread (never main): must be thread-safe.
public typealias HerdrMeasure = (String, String, Float, UInt16, Bool, Float?) -> (Float, Float)

private final class MeasureBox {
    let f: HerdrMeasure
    init(_ f: @escaping HerdrMeasure) { self.f = f }
}

private let cMeasure: @convention(c) (UnsafeMutableRawPointer?, UnsafePointer<CChar>?, UnsafePointer<CChar>?, Float, UInt16,
                                      Bool, Float, UnsafeMutablePointer<Float>?, UnsafeMutablePointer<Float>?) -> Void = {
    ctx, text, family, size, weight, italic, maxW, outW, outH in
    guard let ctx else { return }
    let b = Unmanaged<MeasureBox>.fromOpaque(ctx).takeUnretainedValue()
    let (w, h) = b.f(text.map { String(cString: $0) } ?? "", family.map { String(cString: $0) } ?? "", size, weight, italic,
                     maxW < 0 ? nil : maxW)
    outW?.pointee = w
    outH?.pointee = h
}

private func herdrString(_ p: UnsafeMutablePointer<CChar>?) -> String? {
    guard let p else { return nil }
    defer { mmux_string_free(p) }
    return String(cString: p)
}

extension MmuxCore {
    /// The measure box lives as long as the process (the engine may call it until it stops; restarts replace it).
    nonisolated(unsafe) private static var measureBoxes: [MeasureBox] = []

    /// Starts (or restarts) the herdr engine. `options`: {home, layout, theme, clock_ms, seed}.
    public func herdrStart(options: [String: Any], measure: HerdrMeasure?) throws {
        let j = String(decoding: (try? JSONSerialization.data(withJSONObject: options)) ?? Data("{}".utf8), as: UTF8.self)
        var ctx: UnsafeMutableRawPointer?
        if let measure {
            let b = MeasureBox(measure)
            MmuxCore.measureBoxes.append(b)
            ctx = Unmanaged.passUnretained(b).toOpaque()
        }
        var err: UnsafeMutablePointer<CChar>?
        let rc = mmux_herdr_start(raw, j, measure == nil ? nil : cMeasure, ctx, &err)
        if rc != MMUX_OK { throw MmuxError(code: rc, message: herdrString(err) ?? "mmux_herdr_start failed") }
    }

    public func herdrStop() { _ = mmux_herdr_stop(raw) }

    /// nil / "off" = mmux's own UI.
    public func herdrSetLayout(_ name: String?) throws {
        var err: UnsafeMutablePointer<CChar>?
        let rc = name.map { mmux_herdr_set_layout(raw, $0, &err) } ?? mmux_herdr_set_layout(raw, nil, &err)
        if rc != MMUX_OK { throw MmuxError(code: rc, message: herdrString(err) ?? "set_layout failed") }
    }

    public func herdrSetTheme(_ name: String) throws {
        var err: UnsafeMutablePointer<CChar>?
        let rc = mmux_herdr_set_theme(raw, name, &err)
        if rc != MMUX_OK { throw MmuxError(code: rc, message: herdrString(err) ?? "set_theme failed") }
    }

    public func herdrReload() throws {
        var err: UnsafeMutablePointer<CChar>?
        let rc = mmux_herdr_reload(raw, &err)
        if rc != MMUX_OK { throw MmuxError(code: rc, message: herdrString(err) ?? "reload failed") }
    }

    /// One `Input` JSON (`{"t":…,"v":…}`) → effects JSON array; nil = bad input / not running. Blocks until the
    /// engine ran it: call off the main thread.
    public func herdrInput(_ json: String) -> String? { herdrString(mmux_herdr_input(raw, json)) }

    /// One frame JSON; nil = not running or no frame within 50 ms. Call off the main thread.
    public func herdrFrame(nowMs: UInt64) -> String? { herdrString(mmux_herdr_frame(raw, nowMs)) }

    /// {running, home, layout, theme, diags}
    public func herdrState() -> String { herdrString(mmux_herdr_state(raw)) ?? "{\"running\":false}" }

    public func herdrResendSvgs() { mmux_herdr_resend_svgs(raw) }
}
