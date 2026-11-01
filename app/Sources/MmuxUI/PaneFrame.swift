// PaneFrame (D16): the compact render state core sends per pane. Swift only stores rows and draws them.
import Foundation

public struct FrameStyle: Codable, Hashable, Sendable {
    public var fg: String?
    public var bg: String?
    public var ul: String?
    /// bold=1 faint=2 italic=4 strike=8 overline=16 inverse=32 invisible=64 blink=128
    public var flags: UInt16
    /// underline 0 none, 1 single, 2 double, 3 curly, 4 dotted, 5 dashed
    public var u: UInt8
    public init(fg: String? = nil, bg: String? = nil, ul: String? = nil, flags: UInt16 = 0, u: UInt8 = 0) {
        self.fg = fg; self.bg = bg; self.ul = ul; self.flags = flags; self.u = u
    }
    public var bold: Bool { flags & 1 != 0 }
    public var faint: Bool { flags & 2 != 0 }
    public var italic: Bool { flags & 4 != 0 }
    public var strike: Bool { flags & 8 != 0 }
    public var overline: Bool { flags & 16 != 0 }
    public var inverse: Bool { flags & 32 != 0 }
    public var invisible: Bool { flags & 64 != 0 }
    public static let plain = FrameStyle()
}

public struct FrameRun: Codable, Equatable, Sendable {
    /// First column.
    public var x: UInt16
    /// Width in cells.
    public var w: UInt16
    /// Text (grapheme clusters, one per cell or per 2 cells when wide).
    public var t: String
    /// Index into PaneFrame.styles.
    public var s: UInt32
    /// Every cluster in the run is double width.
    public var wide: Bool?
    public init(x: UInt16, w: UInt16, t: String, s: UInt32, wide: Bool? = nil) {
        self.x = x; self.w = w; self.t = t; self.s = s; self.wide = wide
    }
}

public struct FrameRow: Codable, Equatable, Sendable {
    public var y: UInt16
    public var runs: [FrameRun]
    public init(y: UInt16, runs: [FrameRun]) { self.y = y; self.runs = runs }
}

public struct FrameCursor: Codable, Equatable, Sendable {
    public var x: UInt16, y: UInt16
    public var visible: Bool, blinking: Bool
    /// block | bar | underline | block_hollow
    public var style: String
    public var color: String?
    public var wide: Bool
    public init(x: UInt16, y: UInt16, visible: Bool = true, blinking: Bool = false, style: String = "block",
                color: String? = nil, wide: Bool = false) {
        self.x = x; self.y = y; self.visible = visible; self.blinking = blinking; self.style = style
        self.color = color; self.wide = wide
    }
}

/// Selection span on one row (inclusive start, exclusive end column).
public struct FrameSelection: Codable, Equatable, Sendable {
    public var y: UInt16, x0: UInt16, x1: UInt16
    public init(y: UInt16, x0: UInt16, x1: UInt16) { self.y = y; self.x0 = x0; self.x1 = x1 }
}

public struct PaneFrameModel: Codable, Equatable, Sendable {
    public var pane: String
    public var seq: UInt64
    public var cols: UInt16, rows: UInt16
    public var full: Bool
    public var default_fg: String, default_bg: String
    public var cursor: FrameCursor
    public var styles: [FrameStyle]
    public var lines: [FrameRow]
    public var title: String?
    public var bells: UInt32?
    /// Core-owned selection (ffi-api.md: `{"start":[x,y],"end":[x,y]}`, inclusive, reading order); nil = none.
    public var selection: FrameSelectionRange?
    /// The pane's program has mouse tracking on: plain drags go to it, shift+drag selects (core decides).
    public var mouse_reporting: Bool?

    public init(pane: String, seq: UInt64, cols: UInt16, rows: UInt16, full: Bool, default_fg: String,
                default_bg: String, cursor: FrameCursor, styles: [FrameStyle], lines: [FrameRow],
                title: String? = nil, bells: UInt32? = 0, selection: FrameSelectionRange? = nil, mouse_reporting: Bool? = nil) {
        self.pane = pane; self.seq = seq; self.cols = cols; self.rows = rows; self.full = full
        self.default_fg = default_fg; self.default_bg = default_bg; self.cursor = cursor; self.styles = styles
        self.lines = lines; self.title = title; self.bells = bells; self.selection = selection
        self.mouse_reporting = mouse_reporting
    }
}

/// `selection` of a PaneFrame: start/end cells `[x, y]`, inclusive.
public struct FrameSelectionRange: Codable, Equatable, Sendable {
    public var start: [Int]
    public var end: [Int]
    public init(start: (Int, Int), end: (Int, Int)) { self.start = [start.0, start.1]; self.end = [end.0, end.1] }
}

/// The rows Swift currently shows for one pane. A full frame replaces everything; a partial frame
/// replaces only the rows it carries. Styles are per-frame, so each stored row keeps its resolved styles.
public final class GridBuffer {
    public struct StoredRow: Equatable {
        public var runs: [FrameRun]
        public var styles: [FrameStyle]
    }
    public private(set) var cols: Int = 0
    public private(set) var rows: Int = 0
    public private(set) var lines: [StoredRow] = []
    public private(set) var cursor = FrameCursor(x: 0, y: 0, visible: false)
    public private(set) var defaultFG = "#c9cdd8"
    public private(set) var defaultBG = "#191b24"
    public private(set) var selection: [FrameSelection] = []
    public private(set) var mouseReporting = false
    public private(set) var seq: UInt64 = 0
    public private(set) var title: String?
    public init() {}

    /// Applies a frame. Returns the row indices that changed (for partial invalidation),
    /// or nil when everything changed.
    @discardableResult
    public func apply(_ f: PaneFrameModel) -> IndexSet? {
        let all = f.full || Int(f.cols) != cols || Int(f.rows) != rows
            || f.default_bg != defaultBG || f.default_fg != defaultFG
        if all {
            cols = Int(f.cols); rows = Int(f.rows)
            lines = Array(repeating: StoredRow(runs: [], styles: []), count: rows)
        }
        defaultFG = f.default_fg; defaultBG = f.default_bg
        var changed = IndexSet()
        for r in f.lines where Int(r.y) < rows {
            // keep only the styles this row references, re-indexed
            var map: [UInt32: UInt32] = [:]
            var st: [FrameStyle] = []
            let runs = r.runs.map { run -> FrameRun in
                var run = run
                if let m = map[run.s] { run.s = m } else {
                    let s = Int(run.s) < f.styles.count ? f.styles[Int(run.s)] : .plain
                    map[run.s] = UInt32(st.count); st.append(s); run.s = UInt32(st.count - 1)
                }
                return run
            }
            lines[Int(r.y)] = StoredRow(runs: runs, styles: st)
            changed.insert(Int(r.y))
        }
        if cursor != f.cursor {
            changed.insert(Int(cursor.y)); changed.insert(Int(f.cursor.y))
            cursor = f.cursor
        }
        mouseReporting = f.mouse_reporting ?? false
        // absent selection = none (core owns it; every frame carries the current one)
        let sel = f.selection.map { r -> [FrameSelection] in
            guard r.start.count == 2, r.end.count == 2 else { return [] }
            return spans(from: (r.start[0], r.start[1]), to: (r.end[0], r.end[1]), inclusiveSingle: true)
        } ?? []
        if sel != selection {
            for s in selection { changed.insert(Int(s.y)) }
            for s in sel { changed.insert(Int(s.y)) }
            selection = sel
        }
        title = f.title ?? title
        seq = f.seq
        return all ? nil : changed
    }

    /// Row spans for a selection from cell a to cell b (inclusive), reading order, clamped to the grid.
    public func spans(from a: (x: Int, y: Int), to b: (x: Int, y: Int), inclusiveSingle: Bool = false) -> [FrameSelection] {
        guard cols > 0, rows > 0 else { return [] }
        var (s, e) = (a.y, a.x) <= (b.y, b.x) ? (a, b) : (b, a)
        s = (min(max(s.x, 0), cols - 1), min(max(s.y, 0), rows - 1))
        e = (min(max(e.x, 0), cols - 1), min(max(e.y, 0), rows - 1))
        if s.y == e.y { return s.x == e.x && a == b && !inclusiveSingle ? [] : [FrameSelection(y: UInt16(s.y), x0: UInt16(s.x), x1: UInt16(e.x + 1))] }
        var out = [FrameSelection(y: UInt16(s.y), x0: UInt16(s.x), x1: UInt16(cols))]
        if e.y - s.y > 1 { for y in (s.y + 1)..<e.y { out.append(FrameSelection(y: UInt16(y), x0: 0, x1: UInt16(cols))) } }
        out.append(FrameSelection(y: UInt16(e.y), x0: 0, x1: UInt16(e.x + 1)))
        return out
    }

    /// Text under the current selection (rows joined by \n, trailing blanks trimmed); "" when none.
    public func selectedText() -> String {
        selection.sorted { ($0.y, $0.x0) < ($1.y, $1.x0) }.map { s -> String in
            let row = Array(text(row: Int(s.y)))
            let a = min(Int(s.x0), row.count), b = min(max(Int(s.x1), a), row.count)
            var t = String(row[a..<b])
            while t.last == " " { t.removeLast() }
            return t
        }.joined(separator: "\n")
    }

    /// Plain text of a row (tests / debugging).
    public func text(row: Int) -> String {
        guard row < lines.count else { return "" }
        var out = Array(repeating: Character(" "), count: cols)
        for run in lines[row].runs {
            var x = Int(run.x)
            let step = run.wide == true ? 2 : 1
            for ch in run.t where x < cols {
                out[x] = ch
                if step == 2 && x + 1 < cols { out[x + 1] = " " }
                x += step
            }
        }
        var s = String(out)
        while s.hasSuffix(" ") { s.removeLast() }
        return s
    }
}

/// Where PaneViews get frames from. The FFI adapter implements it over `on_pane_frame`;
/// tests use `FakeFrameSource`.
public protocol FrameSource: AnyObject {
    /// Register a sink for a pane ("<host>/<pane>"). Replaces any previous sink for that pane.
    func subscribe(pane: String, _ sink: @escaping (PaneFrameModel) -> Void)
    func unsubscribe(pane: String)
    /// Ask for a full frame (e.g. after the view was recreated).
    func requestFullFrame(pane: String)
}

/// In-memory frame source for tests and previews.
public final class FakeFrameSource: FrameSource {
    public private(set) var sinks: [String: (PaneFrameModel) -> Void] = [:]
    public private(set) var fullRequests: [String] = []
    public var lastFull: [String: PaneFrameModel] = [:]
    public init() {}
    public func subscribe(pane: String, _ sink: @escaping (PaneFrameModel) -> Void) {
        sinks[pane] = sink
        if let f = lastFull[pane] { sink(f) }
    }
    public func unsubscribe(pane: String) { sinks[pane] = nil }
    public func requestFullFrame(pane: String) {
        fullRequests.append(pane)
        if let f = lastFull[pane] { sinks[pane]?(f) }
    }
    public func push(_ f: PaneFrameModel) {
        if f.full { lastFull[f.pane] = f }
        sinks[f.pane]?(f)
    }
}
