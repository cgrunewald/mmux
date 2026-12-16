// App contributions on the Mac (harness/apps/CONTRACTS.md §0.6, §12; bead f37): status-bar items
// (`status.app:<app>`, label = the `[ui] status` reply), pane badges (`pane.appbadge:<app>/<host>/<pane>`),
// notifications (`app_notify` → the agent-alert path, so `MMUX_ALERTS=log` and the permission handling
// are shared) and the Keychain behind core's secret provider. Palette commands are core's palette rows.
//
//   StatusView.apps ──► drawStatus ──► `status.app:<app>` (click → core: the app's first panel, else the Apps tab)
//   PaneHeader.app_badges ──► drawPaneBadges (left of the agent chip)
//   Effect::AppNotify {app,title,body} ──► alertJSON ──► AgentAlerts.post (key `app:<app>`)
//   core mmux_set_secret_provider(keychainGet, keychainSet) ──► Keychain (generic passwords; service from core)
import AppKit
import Security

/// Core `StatusView.apps` entry (`mmux_model::apps::StatusItem`).
public struct AppStatusItemModel: Codable, Equatable, Sendable {
    public var id: String
    public var app: String?
    public var label: String?
    /// What a click runs.
    public var command: String?
    public var tooltip: String?
    /// running | degraded | failed | consent
    public var state: String?
    /// The app's status reply said something needs the user (`{text, attention: true}`); omitted when false.
    public var attention: Bool? = nil
}

/// Core `PaneHeader.app_badges` entry (`mmux_model::apps::AppBadge`).
public struct AppBadgeModel: Codable, Equatable, Sendable {
    public var id: String
    public var app: String?
    public var label: String?
    /// info | ok | warn | error
    public var tone: String?
}

public enum AppContrib {
    // MARK: status items

    static let font = UITheme.mono(11)
    static let nameFont = UITheme.sans(11.5)
    static let gap: CGFloat = 18

    static func token(state: String?) -> String {
        switch state {
        case "running": return "ok"
        case "degraded", "consent": return "warn"
        case "failed": return "err"
        default: return "muted"
        }
    }

    /// fu-ui (Diptych: no colour-only status): the word drawn next to the health dot when an app is not running well.
    static func healthWord(_ state: String?) -> String? {
        switch state {
        case "failed": return "failed"
        case "degraded": return "degraded"
        case "consent": return "needs consent"
        default: return nil
        }
    }
    static let wordFont = UITheme.mono(11, .medium)

    static func items(_ items: [AppStatusItemModel]?) -> [AppStatusItemModel] {
        (items ?? []).filter { !($0.label ?? "").isEmpty }
    }

    static func itemWidth(_ it: AppStatusItemModel, name: Bool) -> CGFloat {
        13 + (name ? Draw.width(it.app ?? "", nameFont) + 6 : 0) + Draw.width(it.label ?? "", font)
            + (healthWord(it.state).map { Draw.width($0, wordFont) + 6 } ?? 0)   // fu-ui
    }

    /// Width the app items want (0 = none).
    public static func statusWidth(_ its: [AppStatusItemModel]?) -> CGFloat {
        let v = items(its)
        return v.reduce(0) { $0 + itemWidth($1, name: true) + gap }
    }

    /// Draw the items right-aligned ending at `right`, never left of `minX` (the name goes first, then whole
    /// items, leftmost first). Each: health dot, app name, the health word when it isn't running well (fu-ui: `failed`,
    /// `degraded`, `needs consent` in the state colour, so it never rests on the dot's colour alone), status text.
    /// Returns the element frames
    /// (full bar height) and where the drawing starts.
    public static func drawStatus(_ its: [AppStatusItemModel]?, right: CGFloat, minX: CGFloat, height: CGFloat, midY: CGFloat,
                                  theme t: UITheme) -> (els: [(String, CGRect)], start: CGFloat) {
        var v = items(its)
        guard !v.isEmpty else { return ([], right) }
        let total = { (name: Bool) in v.reduce(CGFloat(0)) { $0 + itemWidth($1, name: name) } + CGFloat(v.count - 1) * gap }
        var names = true
        if right - total(true) < minX { names = false }
        while !v.isEmpty, right - total(false) < minX { v.removeFirst() }
        var els: [(String, CGRect)] = []
        var r = right
        for (i, it) in v.enumerated().reversed() {
            let end = r
            r = Draw.textRight(it.label ?? "", right: r, midY: midY, font: font, color: t[it.attention == true ? "warn" : "muted"])   // GH #3
            if let w = healthWord(it.state) { r = Draw.textRight(w, right: r - 6, midY: midY, font: wordFont, color: t[token(state: it.state)]) }   // fu-ui
            if names { r = Draw.textRight(it.app ?? "", right: r - 6, midY: midY, font: nameFont, color: t["muted"]) }
            Draw.dot(t[token(state: it.state)], center: CGPoint(x: r - 6 - 3, y: midY), d: 6)
            r -= 13
            els.append((it.id, CGRect(x: r - 4, y: 0, width: end - r + 8, height: height)))
            if i > 0 { r -= gap }
        }
        return (els.reversed(), r)
    }

    // MARK: pane badges

    static let badgeFont = UITheme.sans(11, .medium)   // fu-ui: sans (the agent chip is mono)

    static func toneToken(_ tone: String?) -> String {
        switch tone {
        case "ok": return "ok"
        case "warn": return "warn"
        case "error": return "err"
        default: return "fn"
        }
    }

    /// Pane header badges, right-aligned at `right` (moved left past what was drawn), skipped when one
    /// would cross `minX`. Returns their element frames.
    ///
    /// fu-ui: shaped as a tag (square-ish corners, an outline, sans text), never the agent chip's filled mono pill, and
    /// core already strips the chip's glyphs (`mmux_model::apps::unreserved_badge_text`): a badge can't pass for
    /// "◆ needs you".
    public static func drawPaneBadges(_ badges: [AppBadgeModel]?, right: inout CGFloat, minX: CGFloat, midY: CGFloat,
                                      theme t: UITheme) -> [(String, CGRect)] {
        let f = AppContrib.badgeFont
        var els: [(String, CGRect)] = []
        for b in (badges ?? []).reversed() {
            guard let label = b.label, !label.isEmpty else { continue }
            let w = Draw.width(label, f) + 14
            guard right - w >= minX else { break }
            let r = CGRect(x: right - w, y: (midY - 8).rounded(), width: w, height: 16)
            let c = t[toneToken(b.tone)]
            Draw.stroke(r, c.withAlphaComponent(0.7), radius: 3)   // fu-ui: outlined tag, not a filled pill
            Draw.text(label, x: r.minX + 7, midY: midY, font: f, color: t.readable(c, on: t["term"]))
            els.append((b.id, r))
            right = r.minX - 8
        }
        return els.reversed()
    }

    // MARK: notifications

    private static var seq = 0

    /// `app_notify` JSON (`{app, title, body}`) → an agent-alert JSON (`{id, key, title, body, app}`) for
    /// AgentAlerts.post: one notification path, `MMUX_ALERTS=log` included.
    public static func alertJSON(_ json: String) -> String {
        let o = (try? JSONSerialization.jsonObject(with: Data(json.utf8))) as? [String: Any] ?? [:]
        let app = o["app"] as? String ?? ""
        seq += 1
        var title = o["title"] as? String ?? app
        if !app.isEmpty && title != app && !title.hasPrefix(app) { title = "\(app): \(title)" }
        let out: [String: Any] = ["id": seq, "key": "app:\(app)", "kind": "app", "app": app, "title": title,
                                  "body": o["body"] as? String ?? "", "sound": false]
        return Intents.enc(out)
    }

    // MARK: Keychain

    /// core `MmuxSecretGetFn`: a malloc'ed copy (core frees it) + its length, or NULL when there is no item.
    public typealias SecretGetFn = @convention(c) (UnsafePointer<CChar>?, UnsafePointer<CChar>?, UnsafeMutablePointer<Int>?) -> UnsafeMutablePointer<UInt8>?
    /// core `MmuxSecretSetFn`: 0 = stored.
    public typealias SecretSetFn = @convention(c) (UnsafePointer<CChar>?, UnsafePointer<CChar>?, UnsafePointer<UInt8>?, Int) -> Int32

    public static let keychainGet: SecretGetFn = { service, account, outLen in
        guard let service, let account,
              let d = Keychain.get(service: String(cString: service), account: String(cString: account)),
              let p = malloc(max(1, d.count))?.assumingMemoryBound(to: UInt8.self) else { return nil }
        d.copyBytes(to: p, count: d.count)
        outLen?.pointee = d.count
        return p
    }

    public static let keychainSet: SecretSetFn = { service, account, value, len in
        guard let service, let account else { return -1 }
        let d = value.map { Data(bytes: $0, count: len) } ?? Data()
        let st = Keychain.set(service: String(cString: service), account: String(cString: account), value: d)
        return st   // errSecSuccess == 0
    }

    /// `mmux --keychain-selftest` (with `MMUX_KEYCHAIN_TEST=1`): set, read back, overwrite, delete one item under
    /// a test service (never `mmux.fleet`), through the same C callbacks core calls. Prints one line per step.
    public static func keychainSelfTest() -> Int32 {
        guard ProcessInfo.processInfo.environment["MMUX_KEYCHAIN_TEST"] == "1" else {
            print("keychain-selftest: set MMUX_KEYCHAIN_TEST=1 (writes one item under \(Keychain.testService))"); return 2
        }
        let service = Keychain.testService, account = "selftest/\(getpid())"
        func get() -> Data? {
            var n = 0
            guard let p = keychainGet(service, account, &n) else { return nil }
            defer { free(p) }
            return Data(bytes: p, count: n)
        }
        func set(_ s: String) -> Int32 { Array(s.utf8).withUnsafeBufferPointer { keychainSet(service, account, $0.baseAddress, $0.count) } }
        var ok = true
        func step(_ name: String, _ pass: Bool) { print("keychain-selftest: \(name) \(pass ? "ok" : "FAILED")"); ok = ok && pass }
        _ = Keychain.delete(service: service, account: account)
        step("absent before", get() == nil)
        step("set", set("v1-\u{1F511}") == 0)
        step("get", get() == Data("v1-\u{1F511}".utf8))
        step("overwrite", set("v2") == 0 && get() == Data("v2".utf8))
        step("delete", Keychain.delete(service: service, account: account) == errSecSuccess)
        step("absent after", get() == nil)
        print("keychain-selftest: \(ok ? "PASS" : "FAIL") (service \(service))")
        return ok ? 0 : 1
    }
}

/// Generic-password items, `kSecAttrService` + `kSecAttrAccount` (callable from any thread).
enum Keychain {
    static let testService = "dev.mmux.keychain-selftest"

    static func base(_ service: String, _ account: String) -> [String: Any] {
        [kSecClass as String: kSecClassGenericPassword, kSecAttrService as String: service, kSecAttrAccount as String: account]
    }

    static func get(service: String, account: String) -> Data? {
        var q = base(service, account)
        q[kSecReturnData as String] = true
        q[kSecMatchLimit as String] = kSecMatchLimitOne
        var out: CFTypeRef?
        let st = SecItemCopyMatching(q as CFDictionary, &out)
        if st != errSecSuccess && st != errSecItemNotFound { Log.error("keychain", "keychain read \(service) failed (\(st))") }
        return st == errSecSuccess ? out as? Data : nil
    }

    static func set(service: String, account: String, value: Data) -> OSStatus {
        let q = base(service, account)
        var st = SecItemUpdate(q as CFDictionary, [kSecValueData as String: value] as CFDictionary)
        if st == errSecItemNotFound {
            var add = q
            add[kSecValueData as String] = value
            add[kSecAttrLabel as String] = "mmux \(service)"
            st = SecItemAdd(add as CFDictionary, nil)
        }
        if st != errSecSuccess { Log.error("keychain", "keychain write \(service) failed (\(st))") }
        return st
    }

    @discardableResult
    static func delete(service: String, account: String) -> OSStatus {
        SecItemDelete(base(service, account) as CFDictionary)
    }
}
