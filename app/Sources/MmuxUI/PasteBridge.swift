// Paste images and files onto any machine (harness/agents/CONTRACTS.md §11, §12; p08 fills it):
// ⌘V / drop / `paste image` collect the pasteboard's PNG / TIFF / file URLs into temp files, and
// core (`mmux_paste`) puts them on the pane's machine and types their paths. Text-only ⌘V never
// comes here. Also the pasteboard provider core asks for the clipboard bridge.
import AppKit

public enum PasteBridge {
    /// One file for `mmux_paste` (field names mirror core `PasteFile`).
    public struct Item: Codable, Equatable, Sendable {
        public var path: String
        public var name: String
        public var mime: String
        public init(path: String, name: String, mime: String) { self.path = path; self.name = name; self.mime = mime }
    }

    /// The pasteboard's images and files as temp files, in order; `maxEdge > 0` downscales images.
    /// Empty = nothing to paste this way (text-only stays the normal paste).
    public static func collect(_ pb: NSPasteboard, maxEdge: Int = 0) -> [Item] {
        _ = (pb, maxEdge)
        return []  // stub: p08
    }

    /// `mmux_paste` JSON: `{"pane": ref|null, "files": [...], "input": true}`.
    public static func request(pane: String?, items: [Item], input: Bool = true) -> String {
        struct Req: Encodable { let pane: String?; let files: [Item]; let input: Bool }
        let d = (try? JSONEncoder().encode(Req(pane: pane, files: items, input: input))) ?? Data("{}".utf8)
        return String(decoding: d, as: UTF8.self)
    }

    /// Clipboard-bridge provider answer: `"types"` → MIME types joined by "\n", `"image/png"` → PNG.
    /// Runs the pasteboard read on the main thread.
    public static func provide(_ query: String) -> Data? {
        _ = query
        return nil  // stub: p08
    }
}
