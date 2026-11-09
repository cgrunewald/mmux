// Lifecycle hooks (docs/hooks.md §3): what the Mac reports so the core can tell a return to the
// desk. View-only bookkeeping: durations in, `system …` words out; thresholds, `resume` and its
// debounce live in Rust (mmux-model hooks.rs Presence).
//
//   willSleep ─ didWake      ──► "wake <slept s>"
//   screenIsLocked           ──► "lock"
//   screenIsUnlocked         ──► "unlock <locked s>"
//   HID idle ≥ 60 s, then input ──► "active <idle s>"   (polled; the longest idle seen)
import Foundation

public struct PresenceReports {
    /// An idle stretch shorter than this is ordinary reading, not "away".
    public static let minIdle: Double = 60
    private var sleptAt: Date?
    private var lockedAt: Date?
    private var idlePeak: Double = 0

    public init() {}

    public mutating func willSleep(at t: Date) { sleptAt = t }

    public mutating func didWake(at t: Date) -> String {
        defer { sleptAt = nil }
        guard let s = sleptAt else { return "wake" }
        return "wake \(Int(max(0, t.timeIntervalSince(s))))"
    }

    public mutating func locked(at t: Date) -> String {
        lockedAt = t
        return "lock"
    }

    public mutating func unlocked(at t: Date) -> String {
        defer { lockedAt = nil }
        guard let l = lockedAt else { return "unlock" }
        return "unlock \(Int(max(0, t.timeIntervalSince(l))))"
    }

    /// One poll of the seconds since the last key / mouse event. Returns `active <s>` when a long
    /// idle stretch just ended (the idle time dropped below what it was).
    public mutating func idle(_ seconds: Double) -> String? {
        if seconds >= idlePeak {
            idlePeak = seconds
            return nil
        }
        defer { idlePeak = seconds }
        return idlePeak >= Self.minIdle ? "active \(Int(idlePeak))" : nil
    }
}
