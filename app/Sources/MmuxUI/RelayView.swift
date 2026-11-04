// Relay inspector tab (docs/relay.html "UI"): config error, nodes, bridges, live feed, rules.
// Core builds every row (crates/mmux-model/src/relay.rs `RelayView`); this file only draws it and reports
// each row's rect under the model's element id, so `ctl click --el insp.relay.kill:<id>` hits the drawn ×.
//
//   ● mbp · Relay · 3 nodes · 2 bridges                 (sub-header row, InspectorContentView.draw)
//   ┌ ⚠ relay.toml  line 3: expected `->` ┐            config error banner (err tint)
//   NODES                               3
//   ● atlas                  attached · 2 queued
//   BRIDGES                             2
//   ● atlas:5432 → forge:5432  [up]          ×        insp.relay.bridge:<id> ⊃ insp.relay.kill:<id>
//     2 open · 18 total · ↑1.2 MB ↓4.0 MB
//   ACTIVITY                           12
//   14:02:11  ● forge → atlas  deploy.done   12 ms     insp.relay.feed:<n> (mono, newest first)
//   14:02:09  ● atlas → forge  port 5432    denied     warn; click copies the allow hint
//             mmux relay allow 'atlas -> forge port:5432'                 Copy
//   RULES                               3
//   forge -> atlas topic:deploy.**
//
// One pass measures (draw: false) and draws, like InspectorBodies, so element rects always match the pixels.
import AppKit

/// Core `InspectorContentView::Relay` body (field names mirror core JSON). Every field is
/// optional so older and newer cores decode.
public struct RelayModel: Codable, Equatable, Sendable {
    public struct Node: Codable, Equatable, Sendable {
        public var name: String
        public var color: CSS?
        public var attached: Bool?
        public var queued: Int?
        public var local: Bool?
        /// `attached · 2 queued` | `off`
        public var detail: String?
    }
    public struct Bridge: Codable, Equatable, Sendable {
        /// Element id `insp.relay.bridge:<id>`.
        public var id: String
        public var bridge: String?
        /// `atlas:5432 → forge:5432`
        public var title: String
        public var color: CSS?
        public var up: Bool?
        /// `2 open · 18 total · ↑1.2 MB ↓4.0 MB`
        public var stats: String?
        public var error: String?
        /// Element id of the × (`insp.relay.kill:<id>`); empty when the bridge is down.
        public var kill_id: String?
        public var kill_command: String?
    }
    public struct Feed: Codable, Equatable, Sendable {
        /// Element id `insp.relay.feed:<n>`.
        public var id: String
        public var time: String?
        public var edge: String?
        public var color: CSS?
        public var topic: String?
        public var detail: String?
        /// ok | denied | failed | info
        public var level: String?
        public var allow_hint: String?
    }
    /// `Relay · 3 nodes · 2 bridges`
    public var header: String?
    public var nodes: [Node]?
    public var bridges: [Bridge]?
    /// Newest first.
    public var feed: [Feed]?
    public var rules: [String]?
    public var config_error: String?
    public var empty: EmptyStateModel?

    /// The allow command a click on feed row `id` copies (denied rows only).
    public func allowHint(_ id: String) -> String? {
        feed?.first { $0.id == id }?.allow_hint.flatMap { $0.isEmpty ? nil : $0 }
    }
}

/// Draws a `RelayModel` into the inspector content view.
struct RelayView {
    let model: RelayModel

    static let rowH: CGFloat = 24
    static let feedH: CGFloat = 22
    static let pad: CGFloat = 16

    /// Swift-side half of a click (core runs the rest): a denied feed row puts its allow command on the
    /// pasteboard. Returns true when it copied.
    @discardableResult
    static func click(_ id: String?, model: RelayModel?) -> Bool {
        guard let id, id.hasPrefix("insp.relay.feed:"), let hint = model?.allowHint(id) else { return false }
        NSPasteboard.general.clearContents()
        NSPasteboard.general.setString(hint, forType: .string)
        copied = id
        return true
    }
    /// The feed row whose hint was copied last ("Copied" instead of "Copy").
    nonisolated(unsafe) static var copied: String?

    /// One pass measures (draw: false) and draws; returns the bottom y.
    func layout(y y0: CGFloat, width w: CGFloat, theme t: UITheme, draw: Bool, els: inout [(String, CGRect)]) -> CGFloat {
        let p = RelayView.pad
        var y = y0 + 4
        let right = w - p

        // config error banner: the previous config stays active (docs/relay.html); red only on the glyph + border
        if let err = model.config_error, !err.isEmpty {
            let para = NSMutableParagraphStyle(); para.lineBreakMode = .byWordWrapping
            let at = NSAttributedString(string: err, attributes: [.font: UITheme.mono(11), .foregroundColor: t["text"], .paragraphStyle: para])
            let tw = right - p - 34
            let th = ceil(at.boundingRect(with: CGSize(width: tw, height: 400), options: [.usesLineFragmentOrigin]).height)
            let box = CGRect(x: p, y: y, width: right - p, height: 26 + th + 10)
            if draw {
                Draw.fill(box, t["err"].withAlphaComponent(t.isLight ? 0.07 : 0.1), radius: 7)
                Draw.stroke(box, t["err"].withAlphaComponent(0.45), radius: 7)
                Draw.text("⚠", x: box.minX + 10, midY: box.minY + 14, font: UITheme.sans(11), color: t["err"])
                let e = Draw.text("relay.toml", x: box.minX + 28, midY: box.minY + 14, font: UITheme.sans(12, .semibold), color: t["fg"])
                Draw.text(" · not applied, the previous rules stay active", x: e, midY: box.minY + 14, font: UITheme.sans(11.5),
                          color: t["muted"], maxWidth: max(0, box.maxX - 10 - e))
                at.draw(with: CGRect(x: box.minX + 28, y: box.minY + 24, width: tw, height: th + 2), options: [.usesLineFragmentOrigin])
            }
            els.append(("insp.relay.config_error", box))
            y = box.maxY + 12
        }

        // nothing configured: the quiet empty state, then whatever nodes are known
        if let e = model.empty {
            let r = CGRect(x: 0, y: y, width: w, height: 150)
            if draw { Draw.emptyState(e, in: r, theme: t) }
            els.append(("insp.relay.empty", r))
            y = r.maxY + 8
        }

        func section(_ title: String, _ count: Int?) {
            if draw {
                Draw.text(title, x: p, midY: y + 13, font: UITheme.sans(11.5, .semibold), color: t["faint"])
                if let n = count { Draw.textRight("\(n)", right: right, midY: y + 13, font: UITheme.mono(11), color: t["faint"]) }
                Draw.hline(y + 25, x0: p, x1: right, t["line"])
            }
            y += 30
        }

        // Nodes
        let nodes = model.nodes ?? []
        if !nodes.isEmpty {
            section("Nodes", nodes.count)
            for n in nodes {
                let r = CGRect(x: p, y: y, width: right - p, height: RelayView.rowH)
                if draw {
                    let on = n.attached ?? false
                    let c = t.color(n.color ?? "muted")
                    if on { Draw.dot(c, center: CGPoint(x: p + 3.5, y: r.midY)) }
                    else { Draw.stroke(CGRect(x: p, y: r.midY - 3.5, width: 7, height: 7), c, radius: 3.5) }
                    let d = n.detail ?? ""
                    let dx = Draw.textRight(d, right: right, midY: r.midY, font: UITheme.mono(11),
                                            color: (n.queued ?? 0) > 0 ? t["warn"] : t["faint"])
                    let e = Draw.text(n.name, x: p + 15, midY: r.midY, font: UITheme.sans(12.5), color: on ? t["fg"] : t["muted"],
                                      maxWidth: max(0, dx - 12 - p - 15))
                    if n.local == true { Draw.text("local", x: e + 7, midY: r.midY, font: UITheme.sans(11.5), color: t["faint"], maxWidth: max(0, dx - 12 - e - 7)) }
                }
                y += RelayView.rowH
            }
            y += 12
        }

        // Bridges: title + state pill + ×, stats line, error line
        let bridges = model.bridges ?? []
        if !bridges.isEmpty {
            section("Bridges", bridges.count)
            for b in bridges {
                let top = y
                let mid = y + 12
                let up = b.up ?? false
                var xr = right
                if let k = b.kill_id, !k.isEmpty {
                    let kr = CGRect(x: right - 20, y: mid - 10, width: 20, height: 20)
                    if draw { Draw.text("×", x: kr.minX + 5, midY: mid - 1, font: UITheme.sans(15), color: t["muted"]) }
                    els.append((k, kr))
                    xr = kr.minX - 8
                }
                // state pill: `up` in the ok colour, `down` quiet
                let pf = UITheme.sans(10.5, .medium)
                let label = up ? "up" : "down"
                let pw = Draw.width(label, pf) + 12
                let pill = CGRect(x: xr - pw, y: mid - 8, width: pw, height: 16)
                if draw {
                    let pc = up ? t["ok"] : t["faint"]
                    Draw.fill(pill, pc.withAlphaComponent(t.isLight ? 0.12 : 0.14), radius: 8)
                    Draw.text(label, x: pill.minX + 6, midY: mid, font: pf, color: up ? t["ok"] : t["muted"])
                    Draw.dot(t.color(b.color ?? "muted"), center: CGPoint(x: p + 3.5, y: mid))
                    Draw.text(b.title, x: p + 15, midY: mid, font: UITheme.mono(11.5), color: up ? t["fg"] : t["muted"],
                              maxWidth: max(0, pill.minX - 10 - p - 15))
                }
                y += RelayView.rowH
                if let s = b.stats, !s.isEmpty {
                    if draw { Draw.text(s, x: p + 15, midY: y + 8, font: UITheme.mono(11), color: t["faint"], maxWidth: max(0, right - p - 15)) }
                    y += 18
                }
                if let e = b.error, !e.isEmpty {
                    if draw { Draw.text(e, x: p + 15, midY: y + 8, font: UITheme.sans(11.5), color: t["err"], maxWidth: max(0, right - p - 15)) }
                    y += 18
                }
                y += 6
                if draw { Draw.hline(y - 1, x0: p + 15, x1: right, t["line"]) }
                els.append((b.id, CGRect(x: p, y: top, width: right - p, height: y - top)))
            }
            y += 10
        }

        // Activity: a compact monospaced table, newest first
        let feed = model.feed ?? []
        if !feed.isEmpty {
            section("Activity", feed.count)
            let f = UITheme.mono(11)
            let timeW = max(Draw.width("00:00:00", f), feed.map { Draw.width($0.time ?? "", f) }.max() ?? 0) + 12
            let edgeW = min(150, (feed.map { Draw.width($0.edge ?? "", f) }.max() ?? 0) + 14 + 12)
            for r in feed {
                let top = y
                let mid = y + RelayView.feedH / 2
                let level = r.level ?? "info"
                let denied = level == "denied"
                let col: (String) -> NSColor = { base in denied ? t["warn"] : t[base] }
                if draw {
                    var x = p
                    Draw.text(r.time ?? "", x: x, midY: mid, font: f, color: col("faint"))
                    x += timeW
                    // core colours rows with no node (bridge / relay.toml) in the theme foreground: no dot for those
                    if let c = r.color, !c.isEmpty, c.lowercased() != t.model.foreground.lowercased() { Draw.dot(t.color(c), center: CGPoint(x: x + 3, y: mid), d: 6) }
                    Draw.text(r.edge ?? "", x: x + 12, midY: mid, font: f, color: col("muted"), maxWidth: edgeW - 12 - 8)
                    x += edgeW
                    let detail = r.detail ?? ""
                    let dcol: NSColor = denied ? t["warn"] : level == "failed" ? t["err"] : t["faint"]
                    let room = right - x
                    let dw = min(Draw.width(detail, f), room * 0.45)
                    if dw > 0 { Draw.text(detail, x: right - dw, midY: mid, font: f, color: dcol, maxWidth: dw) }
                    Draw.text(r.topic ?? "", x: x, midY: mid, font: f, color: denied ? t["warn"] : level == "info" ? t["muted"] : t["fg"],
                              maxWidth: max(0, right - dw - 10 - x))
                }
                y += RelayView.feedH
                // a denial: the exact allow command, ready to copy (click the row)
                // the whole command is shown (wrapped at spaces, never ellipsized): it is meant to be copied
                if let h = r.allow_hint, !h.isEmpty {
                    let cf = UITheme.sans(11, .medium)
                    let copy = RelayView.copied == r.id ? "Copied" : "Copy"
                    let x0 = p + timeW - 4
                    let tw = right - x0 - 16 - Draw.width("Copied", cf) - 10
                    let para = NSMutableParagraphStyle(); para.lineBreakMode = .byWordWrapping; para.lineSpacing = 2
                    let at = NSAttributedString(string: h, attributes: [.font: f, .foregroundColor: t["text"], .paragraphStyle: para])
                    let th = ceil(at.boundingRect(with: CGSize(width: tw, height: 200), options: [.usesLineFragmentOrigin]).height)
                    let box = CGRect(x: x0, y: y, width: right - x0, height: th + 8)
                    if draw {
                        Draw.fill(box, t["hover"], radius: 5)
                        Draw.stroke(box, t["warn"].withAlphaComponent(0.35), radius: 5)
                        Draw.textRight(copy, right: box.maxX - 8, midY: box.minY + 10, font: cf, color: t["muted"])
                        at.draw(with: CGRect(x: box.minX + 8, y: box.minY + 4, width: tw, height: th + 2), options: [.usesLineFragmentOrigin])
                    }
                    y = box.maxY + 4
                }
                els.append((r.id, CGRect(x: p, y: top, width: right - p, height: y - top)))
            }
            y += 12
        }

        // Rules (deny by default: none → say so)
        let rules = model.rules ?? []
        if model.empty == nil || !rules.isEmpty {
            section("Rules", rules.count)
            if rules.isEmpty {
                if draw { Draw.text("No rules · every message is denied", x: p, midY: y + 11, font: UITheme.sans(12), color: t["faint"]) }
                y += 22
            }
            for r in rules {
                if draw { Draw.text(r, x: p, midY: y + 11, font: UITheme.mono(11.5), color: t["text"], maxWidth: max(0, right - p)) }
                y += 22
            }
            y += 12
        }
        return y
    }
}
