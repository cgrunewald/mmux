// Normalizes core's view-model JSON (crates/mmux-model/src/view.rs) into the shapes MmuxUI's
// structs decode (Model.swift). Pure re-shaping — no decisions: every value drawn comes from core.
// Covers fields core added after Model.swift was written: inspector `content` (tagged by `type`),
// sidebar `groups`, host `label`/`off`, pane header `path`/`right`, status `ahead`/`behind`,
// palette `section`/`key_chips`.
import Foundation

public enum CoreAdapter {
    public typealias J = [String: Any]

    public static func normalize(_ sections: J) -> J {
        var s = sections
        if var w = s["windows"] as? [J] {
            for i in w.indices { w[i] = window(w[i]) }
            s["windows"] = w
        }
        if let v = s["sidebar"] as? J { s["sidebar"] = sidebar(v) }
        if let v = s["status"] as? J { s["status"] = status(v) }
        if let v = s["palette"] as? J { s["palette"] = palette(v) }
        if let v = s["inspector"] as? J { s["inspector"] = inspector(v) }
        return s
    }

    static func window(_ w: J) -> J {
        var w = w
        if var ps = w["panes"] as? [J] {
            // Disambiguate only the panel titles that collide in this window.
            let titles = ps.compactMap { ($0["web"] as? J)?["title"] as? String }
            let counts = Dictionary(grouping: titles, by: { $0.lowercased() })
            for i in ps.indices {
                guard var h = ps[i]["header"] as? J else { continue }
                if let p = h["path"] as? String, !p.isEmpty { h["cwd"] = p }
                if let web = ps[i]["web"] as? J, let title = web["title"] as? String {
                    let app = web["app"] as? String ?? ""
                    let panel = web["panel"] as? String ?? ""
                    let duplicate = (counts[title.lowercased()]?.count ?? 0) > 1
                    h["cwd"] = duplicate ? "\(title) · \(app)/\(panel)" : title
                }
                // `right` present (even null) → it replaces the branch label (editors have none)
                if h.keys.contains("right") { h["branch"] = h["right"] is NSNull ? nil : h["right"] }
                ps[i]["header"] = h
            }
            w["panes"] = ps
        }
        return w
    }

    static func sidebar(_ v: J) -> J {
        var v = v
        if let groups = v["groups"] as? [J], !groups.isEmpty {
            var rows: [J] = []
            for g in groups {
                for var r in g["sessions"] as? [J] ?? [] {
                    r["workspace"] = g["id"]
                    rows.append(session(r))
                }
            }
            v["sessions"] = rows
        } else if let rows = v["sessions"] as? [J] {
            v["sessions"] = rows.map(session)
        }
        if let hosts = v["hosts"] as? [J] {
            v["hosts"] = hosts.map { h -> J in
                var h = h
                if let l = h["label"] as? String, !l.isEmpty { h["latency"] = l }
                if let off = h["off"] as? Bool { h["dim"] = off }
                return h
            }
        }
        return v
    }

    /// Core's `detail` is the whole second line (`branch · attention`, or the cwd).
    static func session(_ r: J) -> J {
        var r = r
        if let d = r["detail"] as? String, !d.isEmpty {
            r["branch"] = d
            r["detail"] = nil
        } else if r["detail"] is String {
            r["detail"] = nil
        }
        return r
    }

    static func status(_ v: J) -> J {
        var v = v
        var parts: [String] = []
        if let a = (v["ahead"] as? NSNumber)?.intValue, a > 0 { parts.append("↑\(a)") }
        if let b = (v["behind"] as? NSNumber)?.intValue, b > 0 { parts.append("↓\(b)") }
        if v["ahead"] is NSNumber || v["ahead"] is NSNull { v["ahead"] = parts.isEmpty ? nil : parts.joined(separator: " ") }
        v["behind"] = nil
        return v
    }

    static func palette(_ v: J) -> J {
        var v = v
        if let items = v["items"] as? [J] {
            v["items"] = items.map { r -> J in
                var r = r
                if let sec = r["section"] as? String, !sec.isEmpty { r["group"] = sec }
                if let chips = r["key_chips"] as? [String], !chips.isEmpty { r["chips"] = chips; r["binding"] = chips.joined(separator: " ") }
                return r
            }
        }
        return v
    }

    static func inspector(_ v: J) -> J {
        var v = v
        guard let c = v["content"] as? J, let type = c["type"] as? String else { return v }
        let activeTab = (v["tabs"] as? [J])?.first { ($0["active"] as? Bool) == true }
        let tabColor = activeTab?["color"] as? String ?? "muted"
        let tabHost = activeTab?["host"] as? String ?? ""
        func sub(_ header: Any?) -> J { ["color": tabColor, "text": header as? String ?? ""] }
        var out: J = [:]
        switch type {
        case "diff":
            out["kind"] = "diff"
            let added = (c["added"] as? NSNumber)?.intValue ?? 0
            let deleted = (c["deleted"] as? NSNumber)?.intValue ?? 0
            let n = (c["files_count"] as? NSNumber)?.intValue ?? (c["files"] as? [J])?.count ?? 0
            let staged = c["staged"] as? Bool ?? false
            out["sub"] = [
                "color": ((c["machine"] as? J)?["color"] as? String) ?? tabColor,
                "text": c["header"] as? String ?? "",
                "summary": [
                    ["t": "\(n) file\(n == 1 ? "" : "s")  ", "c": "muted"],
                    ["t": "+\(added)", "c": "addfg"],
                    ["t": " −\(deleted)", "c": "delfg"],
                ],
                "action": staged ? "Staged" : "Stage all",
                "action_id": c["stage_all_id"] as? String ?? "insp.diff.stage_all",
            ] as J
            if (c["stage_all_id"] as? String) == "" || (n == 0 && ((c["files"] as? [J]) ?? []).isEmpty) {
                // clean worktree (QA-r2 m2/N11): core's summary ("No changes"), no live Stage all
                var sb = out["sub"] as! J
                let core = (c["summary"] as? String).flatMap { $0.isEmpty ? nil : $0 } ?? "No changes"
                sb["summary"] = [["t": core, "c": "muted"]]
                sb["action"] = nil; sb["action_id"] = nil
                out["sub"] = sb
            }
            out["layout"] = c["layout"] as? String ?? "unified"
            out["cursor"] = c["cursor"]
            out["staged"] = staged
            if staged, n > 0, let u = c["unstage_all_id"] as? String, !u.isEmpty {
                var sb = out["sub"] as! J
                sb["action"] = "Unstage all"; sb["action_id"] = u
                out["sub"] = sb
            }
            out["diff"] = (c["files"] as? [J] ?? []).map(diffFile)
        case "text":
            let mime = c["mime"] as? String ?? ""
            out["kind"] = mime.contains("log") ? "log" : mime.contains("markdown") ? "markdown" : "file"
            if mime.contains("markdown") { out["markdown"] = c["text"] as? String ?? "" }   // QA-r2 N6: render, not raw
            out["sub"] = sub(c["header"])
            out["lines"] = (c["text"] as? String ?? "").components(separatedBy: "\n").map { [["t": $0]] }
        case "page":
            out["kind"] = "page"
            out["url"] = c["url"]
            out["display_url"] = c["header"]
            out["rev"] = c["rev"] ?? 0
            // same sub-header row as every other tab (● forge · ~/src/…/design.html), outside the web view
            out["sub"] = sub(c["header"] ?? c["url"])
        case "plugin":
            out["kind"] = "plugin"
            out["sub"] = sub(c["header"])
            // every inspector tab says which machine it came from: `● forge · todo` (machine first, like built-ins)
            if let m = c["model"] as? J {
                out["pmodel"] = m
                if let pl = m["plugin"] as? String, !tabHost.isEmpty { out["sub"] = sub("\(tabHost) · \(pl)") }
                else if let t = m["title"] as? String { out["sub"] = sub(t) }
            }
            else if let p = c["view"] as? J, p["kind"] is String { out["plugin"] = p }
        case "relay":
            // docs/relay.html: core's RelayView as-is (RelayView.swift decodes and draws it)
            out["kind"] = "relay"
            out["sub"] = sub(c["header"])
            out["relay"] = c
        case "agents":
            // core's AgentsView as-is (AgentsView.swift decodes and draws it)
            out["kind"] = "agents"
            out["sub"] = sub(c["header"])
            out["agents"] = c
        case "apps":
            // harness/apps/CONTRACTS.md §12: core's AppsView as-is (AppsView.swift decodes and draws it)
            out["kind"] = "apps"
            out["sub"] = sub(c["header"])
            out["apps"] = c
        case "app_panel":
            // `{app, panel}`: WebPanel.swift loads mmux-app://<app>/<entry>
            out["kind"] = "app_panel"
            out["sub"] = sub("\(c["app"] as? String ?? "") · \(c["panel"] as? String ?? "")")
            out["app_panel"] = c
        case "error":
            // quiet state: a small red glyph, the message in muted text (no raw red developer error)
            out["kind"] = "error"
            out["sub"] = sub(c["header"])
            out["lines"] = [[["t": c["message"] as? String ?? "", "c": "muted"]]]
        default: // loading
            out["kind"] = "loading"
            out["sub"] = sub(c["header"])
        }
        v["content"] = out
        return v
    }

    /// Callback kinds core sends over `on_open_url` (mmux-ffi capi.rs `event_url`):
    /// `mmux-event:<kind>?<percent-encoded JSON>` → (kind, JSON); nil for a real URL.
    /// Kinds: `agent_alert` (Effect::AgentAlert), `dock_badge` (`{"text": "3" | null}`), `paste_image`,
    /// `app_consent` / `app_panel_reply` / `app_notify` (harness/apps/CONTRACTS.md §12).
    public static func coreEvent(_ url: URL) -> (kind: String, json: String)? {
        guard url.scheme == "mmux-event" else { return nil }
        let s = url.absoluteString.dropFirst("mmux-event:".count)
        guard let q = s.firstIndex(of: "?") else { return (String(s), "{}") }
        let json = String(s[s.index(after: q)...]).removingPercentEncoding ?? "{}"
        return (String(s[..<q]), json)
    }

    static func diffLine(_ l: J) -> J {
        var o: J = ["t": l["text"] as? String ?? ""]
        switch l["kind"] as? String {
        case "add": o["k"] = "+"
        case "del": o["k"] = "-"
        default: o["k"] = " "
        }
        if let no = l["no"] as? NSNumber { o["n"] = no }
        if let old = l["old_no"] as? NSNumber { o["o"] = old }
        return o
    }

    static func diffFile(_ f: J) -> J {
        var o: J = [
            "id": f["id"] as? String ?? "",
            "path": f["path"] as? String ?? "",
            "add": f["added"] ?? 0,
            "del": f["deleted"] ?? 0,
            "hunks": (f["hunks"] as? [J] ?? []).map { h -> J in
                var hh: J = [
                    "id": h["id"] as? String ?? "",
                    "header": h["header"] as? String ?? "",
                    "stage_id": h["stage_id"] as? String ?? "",
                    "lines": (h["lines"] as? [J] ?? []).map(diffLine),
                ]
                for k in ["selected", "discard_id", "unstage_id"] { if let x = h[k], !(x is NSNull) { hh[k] = x } }
                if let rows = h["rows"] as? [J] {
                    hh["rows"] = rows.map { r -> J in
                        var o: J = [:]
                        if let l = r["left"] as? J { o["left"] = diffLine(l) }
                        if let rt = r["right"] as? J { o["right"] = diffLine(rt) }
                        return o
                    }
                }
                return hh
            },
        ]
        for k in ["old_path", "selected", "stage_id", "discard_id"] { if let x = f[k], !(x is NSNull) { o[k] = x } }
        return o
    }
}
