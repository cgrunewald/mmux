// Static preview data that reproduces docs/mocks.html (used by view tests and `mmux --preview`).
// It is NOT a code path of the real app: live and fixture runs draw core's view model.
import AppKit

public enum PreviewScene {
    public static let states = ["default", "palette", "picker", "resize", "prefix", "focus", "connect", "agent"]
    public static let size = CGSize(width: 1480, height: 860)

    struct P { let id, host, cwd: String; let branch: String?; let rect: Rect; let lines: [[(String, String)]] }

    /// Builds the view model + pane frames for a mock state and theme.
    public static func make(state: String, theme: String = "graphite", metrics: CellMetrics) -> (ViewModelUI, [PaneFrameModel]) {
        let tm = BuiltinThemes.model(theme)
        let t = UITheme(tm)
        let mc = tm.machine
        let col = ["mbp": mc[0], "atlas": mc[1], "forge": mc[2], "prod-box": mc[3]]
        let W = size.width, H = size.height
        let noInsp = state == "focus"
        let side = Rect(x: 0, y: 0, w: 232, h: H)
        let inspW: Double = noInsp ? 0 : 400
        let insp = Rect(x: W - inspW, y: 0, w: inspW, h: H - 26)
        let stageW = W - 232 - inspW
        let stageH = H - 26
        let w1 = ((stageW - 1) * 1.15 / 2.15).rounded()
        let h2 = ((stageH - 1) * 1.25 / 2.25).rounded()
        let r1 = Rect(x: 232, y: 0, w: w1, h: stageH)
        let r2 = Rect(x: 232 + w1 + 1, y: 0, w: stageW - w1 - 1, h: h2)
        let r3 = Rect(x: r2.x, y: h2 + 1, w: r2.w, h: stageH - h2 - 1)

        func hex(_ token: String) -> String { (token == "faint" ? t.decor : t[token]).hexString }   // terminal dim text, not UI
        let mut = "faint", ok = "ok", err = "err", fg = "fg", fnc = "fn", kw = "kw"
        let atlasLines: [[(String, String)]] = [
            [("❯", mut), (" cargo test -p mmuxd pane::", "")],
            [("   Compiling", mut), (" mmux-vt v0.1.0", "")],
            [("   Compiling", mut), (" mmuxd v0.1.0", "")],
            [("    Finished", mut), (" test profile in 6.41s", "")],
            [("     Running", mut), (" unittests src/lib.rs", "")],
            [],
            [("running 7 tests", "")],
            [("test pane::spawn_sets_winsize ... ", ""), ("ok", ok)],
            [("test pane::sigint_reaches_child ... ", ""), ("ok", ok)],
            [("test pane::eio_on_exit_emits_exited ... ", ""), ("ok", ok)],
            [("test pane::fanout_two_subscribers ... ", ""), ("ok", ok)],
            [("test pane::lagging_client_gets_resync ... ", ""), ("FAILED", err)],
            [("test pane::resume_from_seq ... ", ""), ("ok", ok)],
            [("test pane::snapshot_roundtrip ... ", ""), ("ok", ok)],
            [],
            [("failures:", "")],
            [("---- pane::lagging_client_gets_resync ----", "")],
            [("thread panicked at crates/mmuxd/src/pty/fanout.rs:142", "")],
            [("  expected ", ""), ("Resync { seq: 1048576 }", fg)],
            [("       got ", ""), ("Data { seq: 1048576, len: 4096 }", fg)],
            [],
            [("test result: ", ""), ("FAILED", err), (". 6 passed; 1 failed", "")],
            [],
            [("❯", mut), (" ", "")],
        ]
        let nvim: [[(String, String)]] = [
            [("134", mut), ("   ", ""), ("fn", kw), (" ", ""), ("push", fnc), ("(&", ""), ("mut", kw), (" self, frame: Frame) {", "")],
            [("135", mut), ("       ", ""), ("if", kw), (" self.queued + frame.len() > self.cap {", "")],
            [("136", mut), ("           self.state = State::Lagging;", "")],
            [("137", mut), ("           self.queue.clear();", "")],
            [("138", mut), ("           ", ""), ("return", kw), (";", "")],
            [("139", mut), ("       }", "")],
            [("140", mut), ("       ", ""), ("if", kw), (" self.state == State::Lagging {", "")],
            [("141", mut), ("           ", ""), ("// TODO: emit resync once drained", mut)],
            [("142", mut), ("       }", "")],
            [("143", mut), ("       self.queued += frame.len();", "")],
            [("144", mut), ("       self.queue.push_back(frame);", "")],
            [("145", mut), ("   }", "")],
            [("  NORMAL  fanout.rs                     140:9", mut)],
        ]
        let bench: [[(String, String)]] = [
            [("❯", mut), (" cargo bench -p mmuxd fanout", "")],
            [("fanout/1_sub/64KiB    time: [", ""), ("38.2 µs", fg), (" 38.6 µs 39.1 µs]", "")],
            [("fanout/8_sub/64KiB    time: [", ""), ("71.9 µs", fg), (" 72.4 µs 73.0 µs]", "")],
            [("                      change: ", ""), ("−12.4%", ok), (" (p = 0.00 < 0.05)", "")],
            [("fanout/lagging/1MiB   time: [", ""), ("212 µs", fg), (" 215 µs 219 µs]", "")],
            [],
            [("❯", mut), (" ", "")],
        ]
        let ps = [
            P(id: "HATLAS/P1", host: "atlas", cwd: "~/src/mmux.worktrees/feat-fanout", branch: "feat/fanout", rect: r1, lines: atlasLines),
            P(id: "HMBP/P2", host: "mbp", cwd: "nvim · fanout.rs", branch: nil, rect: r2, lines: nvim),
            P(id: "HFORGE/P3", host: "forge", cwd: "~/src/mmux", branch: "bench", rect: r3, lines: bench),
        ]
        var panes: [PaneModel] = []
        var frames: [PaneFrameModel] = []
        for (i, p) in ps.enumerated() {
            let focused = i == 0
            let hr = Rect(x: p.rect.x, y: p.rect.y, w: p.rect.w, h: 33)
            let tr = Rect(x: p.rect.x + 14, y: p.rect.y + 37, w: p.rect.w - 28, h: p.rect.h - 37 - 12)
            let cols = Int(tr.w / Double(metrics.cellW)), rows = Int(tr.h / Double(metrics.cellH))
            let parts = p.id.split(separator: "/").map(String.init)
            panes.append(PaneModel(
                id: "pane:\(p.id)", pane: PaneRefModel(host_id: parts[0], pane_id: parts[1]), rect: p.rect, header_rect: hr,
                term_rect: tr, cols: cols, rows: rows, focused: focused, dimmed: !focused, zoomed: false,
                focus_line: focused ? col[p.host] : nil,
                header: PaneHeaderModel(machine: p.host, machine_color: col[p.host]!, cwd: p.cwd, branch: p.branch, title: ""),
                exited: false, conn: "live", overlay: nil, overlay_color: nil))
            // frame
            var styles: [FrameStyle] = [FrameStyle()]
            var sidx: [String: UInt32] = ["": 0]
            var rowsOut: [FrameRow] = []
            for y in 0..<rows {
                var runs: [FrameRun] = []
                var x = 0
                if y < p.lines.count {
                    for (text, tok) in p.lines[y] {
                        if sidx[tok] == nil { sidx[tok] = UInt32(styles.count); styles.append(FrameStyle(fg: hex(tok))) }
                        let n = text.count
                        runs.append(FrameRun(x: UInt16(x), w: UInt16(n), t: text, s: sidx[tok]!))
                        x += n
                    }
                }
                if x < cols { runs.append(FrameRun(x: UInt16(x), w: UInt16(cols - x), t: String(repeating: " ", count: cols - x), s: 0)) }
                rowsOut.append(FrameRow(y: UInt16(y), runs: runs))
            }
            let lastY = p.lines.count - 1
            let cx = p.lines.last.map { $0.reduce(0) { $0 + $1.0.count } } ?? 0
            let cursor = i == 1 ? FrameCursor(x: 0, y: 0, visible: false) : FrameCursor(x: UInt16(cx), y: UInt16(lastY))
            frames.append(PaneFrameModel(pane: p.id, seq: 1, cols: UInt16(cols), rows: UInt16(rows), full: true,
                                         default_fg: tm.foreground, default_bg: tm.background, cursor: cursor,
                                         styles: styles, lines: rowsOut))
        }
        let handles = [HandleModel(path: [], boundary: 0, axis: "h", rect: Rect(x: r1.x + r1.w - 2, y: 0, w: 5, h: stageH)),
                       HandleModel(path: [1], boundary: 0, axis: "v", rect: Rect(x: r2.x, y: r2.h - 2, w: r2.w, h: 5))]
        let win = WindowModel(id: 1, workspace: "1", tabs: [TabModel(id: "tab:1", name: "main", index: 0, active: true)],
                              panes: panes, handles: handles, sidebar_rect: side, inspector_rect: noInsp ? nil : insp,
                              status_rect: Rect(x: 232, y: H - 26, w: W - 232, h: 26),
                              tabs_rect: Rect(x: 232, y: 0, w: stageW, h: 0), pane_area: Rect(x: 232, y: 0, w: stageW, h: stageH))
        func dots(_ hs: [String]) -> [Dot] { hs.map { Dot(name: $0, color: col[$0]!) } }
        let warn = "warn"
        let sidebar = SidebarModel(visible: true, right: false, workspaces: [
            WorkspaceRowModel(id: "sidebar.ws:1", index: "1", name: "mmux", active: true, panes: 3, color: nil, binding: "⌃⌥1"),
            WorkspaceRowModel(id: "sidebar.ws:2", index: "2", name: "ledger-api", active: false, panes: 2, color: nil, binding: "⌃⌥2"),
            WorkspaceRowModel(id: "sidebar.ws:3", index: "3", name: "dotfiles", active: false, panes: 1, color: nil, binding: "⌃⌥3"),
        ], sessions: [
            SessionRowModel(id: "sidebar.session:S1", glyph: "●", status: "running", status_color: nil, pulse: true, name: "pty fan-out", branch: "feat/fanout", host_dots: dots(["atlas", "mbp"]), active: true, workspace: "sidebar.ws:1", detail: nil),
            SessionRowModel(id: "sidebar.session:S2", glyph: "◆", status: "waiting", status_color: warn, pulse: false, name: "keymap engine", branch: "feat/keymap", host_dots: dots(["mbp"]), active: false, workspace: "sidebar.ws:1", detail: "needs input"),
            SessionRowModel(id: "sidebar.session:S3", glyph: "✓", status: "done", status_color: nil, pulse: false, name: "proto codec", branch: "feat/proto", host_dots: dots(["forge"]), active: false, workspace: "sidebar.ws:1", detail: nil),
            SessionRowModel(id: "sidebar.session:S4", glyph: "●", status: "running", status_color: nil, pulse: true, name: "migrate invoices", branch: "chore/invoices-v2", host_dots: dots(["forge"]), active: false, workspace: "sidebar.ws:2", detail: nil),
            SessionRowModel(id: "sidebar.session:S5", glyph: "○", status: "idle", status_color: nil, pulse: false, name: "main", branch: "main", host_dots: dots(["atlas"]), active: false, workspace: "sidebar.ws:2", detail: nil),
            SessionRowModel(id: "sidebar.session:S6", glyph: "○", status: "idle", status_color: nil, pulse: false, name: "shell", branch: "~/.config", host_dots: dots(["mbp"]), active: false, workspace: "sidebar.ws:3", detail: nil),
        ], hosts: [
            HostRowModel(id: "sidebar.host:mbp", name: "mbp", color: col["mbp"]!, state: "connected", latency: "local", latency_color: nil, dim: nil),
            HostRowModel(id: "sidebar.host:atlas", name: "atlas", color: col["atlas"]!, state: "connected", latency: "18 ms", latency_color: nil, dim: nil),
            HostRowModel(id: "sidebar.host:forge", name: "forge", color: col["forge"]!, state: "connected", latency: "41 ms", latency_color: nil, dim: nil),
            HostRowModel(id: "sidebar.host:prod-box", name: "prod-box", color: col["prod-box"]!, state: state == "connect" ? "connecting" : "signed_out",
                         latency: state == "connect" ? "connecting…" : "corp · signed out", latency_color: state == "connect" ? col["prod-box"] : nil, dim: nil),
        ], tree: nil)
        var status = StatusModel(mode: nil, pending: nil, hints: [], keys_to: nil, driving: nil, say: nil,
                                 machine: Dot(name: "atlas", color: col["atlas"]!), branch: "feat/fanout", ahead: "↑2")
        if state == "resize" {
            status.mode = "resize"
            status.hints = [KeyHintModel(key: "h j k l", title: "resize"), KeyHintModel(key: "=", title: "balance"), KeyHintModel(key: "esc", title: "done")]
        }
        if state == "prefix" {
            status.pending = "⌃S"
            status.hints = [KeyHintModel(key: "h j k l", title: "focus"), KeyHintModel(key: "c", title: "tab"),
                            KeyHintModel(key: "\\", title: "split"), KeyHintModel(key: "o", title: "open"), KeyHintModel(key: "r", title: "resize")]
        }
        if state == "agent" { status.driving = "claude is driving · opening design.html from forge esc to stop" }

        let tabs = [
            InspectorTabModel(id: "insp.tab:diff", title: "Changes", kind: "diff", host: "atlas", color: col["atlas"]!, pinned: false, follow: true, active: state != "agent", uri: "diff:feat-fanout"),
            InspectorTabModel(id: "insp.tab:doc", title: "design.html", kind: "page", host: "forge", color: col["forge"]!, pinned: false, follow: false, active: state == "agent", uri: "~/src/mmux/docs/design.html"),
            InspectorTabModel(id: "insp.tab:pr", title: "PR #14", kind: "pr", host: "mbp", color: col["mbp"]!, pinned: false, follow: false, active: false, uri: "pr:14"),
            InspectorTabModel(id: "insp.tab:log", title: "log", kind: "log", host: "forge", color: col["forge"]!, pinned: false, follow: false, active: false, uri: "~/.local/state/mmux/mmuxd.log"),
        ]
        let diff = InspectorContent(kind: "diff",
            sub: .init(color: col["atlas"]!, text: "atlas · feat/fanout", summary: [Span("2 files · ", "muted"), Span("+14", "addfg"), Span(" −3", "delfg")], action: "Stage all", action_id: "insp.stage-all"),
            diff: [
                DiffFile(path: "crates/mmuxd/src/pty/fanout.rs", add: 11, del: 3, hunks: [
                    DiffHunk(id: "h1", header: "@@ -132,13 +132,21 @@ impl Subscriber", lines: [
                        DiffLine(k: " ", n: 134, t: "    fn push(&mut self, frame: Frame) {"),
                        DiffLine(k: "-", n: nil, t: "        if self.queued > self.cap {"),
                        DiffLine(k: "+", n: 135, t: "        if self.queued + frame.len() > self.cap {"),
                        DiffLine(k: " ", n: 136, t: "            self.state = State::Lagging;"),
                        DiffLine(k: " ", n: 137, t: "            self.queue.clear();"),
                        DiffLine(k: "-", n: nil, t: "            self.dropped += 1;"),
                        DiffLine(k: " ", n: 138, t: "            return;"),
                        DiffLine(k: " ", n: 139, t: "        }"),
                        DiffLine(k: "+", n: 140, t: "        if self.state == State::Lagging {"),
                        DiffLine(k: "+", n: 141, t: "            // TODO: emit resync once drained"),
                        DiffLine(k: "+", n: 142, t: "        }"),
                    ]),
                    DiffHunk(id: "h2", header: "@@ -201,6 +209,10 @@ fn drain", lines: [
                        DiffLine(k: " ", n: 209, t: "    let n = sub.queue.len();"),
                        DiffLine(k: "-", n: nil, t: "    sub.flush().await?;"),
                        DiffLine(k: "+", n: 210, t: "    if sub.state == State::Lagging && n == 0 {"),
                        DiffLine(k: "+", n: 211, t: "        sub.send_resync(self.vt.snapshot()).await?;"),
                        DiffLine(k: "+", n: 212, t: "        sub.state = State::Live;"),
                        DiffLine(k: "+", n: 213, t: "    }"),
                        DiffLine(k: "+", n: 214, t: "    sub.flush().await?;"),
                    ]),
                ]),
                DiffFile(path: "crates/mmuxd/tests/pane.rs", add: 3, del: 0, hunks: [
                    DiffHunk(id: "h3", header: "@@ -88,0 +88,3 @@", lines: [
                        DiffLine(k: "+", n: 88, t: "    // slow client: never grant credit"),
                        DiffLine(k: "+", n: 89, t: "    let slow = attach(&d, pane, Credit(0)).await;"),
                        DiffLine(k: "+", n: 90, t: "    flood(&d, pane, 2 * MIB).await;"),
                    ]),
                ]),
            ], url: nil, display_url: nil, live: nil, lines: nil, pr: nil, plugin: nil)
        let page = InspectorContent(kind: "page",
            sub: .init(color: col["forge"]!, text: "forge · ~/src/mmux/docs/design.html", summary: nil, action: "Open in browser", action_id: "insp.open-browser"),
            diff: nil, url: "mmux://forge/~/src/mmux/docs/design.html", display_url: "file://forge/~/src/mmux/docs/design.html", live: true,
            lines: nil, pr: nil, plugin: nil)
        let content = state == "agent" ? page : diff
        let inspector = InspectorModel(visible: !noInsp, tabs: tabs, content: content)

        var palette: PaletteModel?
        if state == "palette" {
            palette = PaletteModel(query: "spl", items: [
                PaletteRowModel(id: "palette.item:0", kind: "command", title: "Split right", subtitle: "on atlas", binding: "⌃S \\", host: "atlas", score: 90, color: nil, matches: [0, 1, 2], group: nil, icon: "⫿"),
                PaletteRowModel(id: "palette.item:1", kind: "command", title: "Split down", subtitle: "", binding: "⌃S -", host: nil, score: 80, color: nil, matches: [0, 1, 2], group: nil, icon: "⊟"),
                PaletteRowModel(id: "palette.item:2", kind: "command", title: "Split right on…", subtitle: "choose a machine", binding: nil, host: nil, score: 70, color: nil, matches: [0, 1, 2], group: nil, icon: "⫿"),
                PaletteRowModel(id: "palette.item:3", kind: "pane", title: "cargo bench", subtitle: "forge · mmux · splice-bench", binding: nil, host: "forge", score: 40, color: col["forge"], matches: nil, group: nil, icon: nil),
            ], selected: 0, placeholder: nil)
        }
        var picker: PickerModel?
        if state == "picker" {
            picker = PickerModel(query: "design", placeholder: nil, hosts: [
                .init(id: "mbp", name: "mbp", color: col["mbp"]!, active: false),
                .init(id: "atlas", name: "atlas", color: col["atlas"]!, active: false),
                .init(id: "forge", name: "forge", color: col["forge"]!, active: true),
            ], items: [
                .init(id: "r1", icon: "◧", title: "design.html", path: "~/src/mmux/docs", kind: "page"),
                .init(id: "r2", icon: "≡", title: "design.md", path: "~/src/ledger-api/docs", kind: "file"),
                .init(id: "r3", icon: "±", title: "Changes in design-review", path: "ledger-api · worktree", kind: "diff"),
                .init(id: "r4", icon: "↻", title: "localhost:5173/design", path: "dev server, port forwarded", kind: "url"),
            ], selected: 0)
        }
        var connect: ConnectModel?
        if state == "connect" {
            connect = ConnectModel(id: "sheet.connect", host: "prod-box", color: col["prod-box"]!, steps: [
                ConnectStepModel(name: "VPN connected", state: "done", detail: "corp-vpn"),
                ConnectStepModel(name: "Kerberos ticket", state: "done", detail: "valid 10h"),
                ConnectStepModel(name: "Okta verification code", state: "active", detail: "corp-ssh"),
                ConnectStepModel(name: "Check mmuxd on prod-box", state: "pending", detail: nil),
                ConnectStepModel(name: "Attach 2 panes", state: "pending", detail: nil),
            ], prompt: "Okta verification code", secret: false, via: "via corp connector · prod-box-17.internal", code_len: 6, error: nil)
        }
        var driving: DrivingModel?
        if state == "agent" { driving = DrivingModel(agent: "claude", pointer: [1080 + 112, 22], ripple: true) }
        let which: WhichKeyModel? = nil
        let vm = ViewModelUI(windows: [win], sidebar: sidebar, status: status, which_key: which, palette: palette,
                             inspector: inspector, toasts: [], driving: driving, connect: connect, theme: tm,
                             host_colors: col, focus: state == "palette" ? "palette" : "pane", mode: state == "resize" ? "resize" : "main",
                             picker: picker)
        return (vm, frames)
    }
}
