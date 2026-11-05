// Paste images and files onto any machine (harness/agents/CONTRACTS.md §11, §12):
// ⌘V / drop / `paste image` collect the pasteboard's PNG / TIFF / file URLs into temp files, and
// core (`mmux_paste`) puts them on the pane's machine and types their paths. Text-only ⌘V never
// comes here. Also the pasteboard provider core asks for the clipboard bridge.
import AppKit
import ImageIO
import UniformTypeIdentifiers

public enum PasteBridge {
    /// One file for `mmux_paste` (field names mirror core `PasteFile`).
    public struct Item: Codable, Equatable, Sendable {
        public var path: String
        public var name: String
        public var mime: String
        public init(path: String, name: String, mime: String) { self.path = path; self.name = name; self.mime = mime }
    }

    /// One pasteboard entry, in pasteboard order.
    public enum Entry: Equatable {
        case file(URL)
        case png(Data)
        case tiff(Data)
    }

    /// `mmux_paste` (CoreBridge sets it): pane ref ("<host>/<pane>", nil = focused), items, type the paths.
    nonisolated(unsafe) public static var send: ((_ pane: String?, _ items: [Item], _ input: Bool) -> Void)?
    /// Where pasted image data is written (the app's temp dir); tests point it elsewhere.
    nonisolated(unsafe) public static var tempRoot = FileManager.default.temporaryDirectory.appendingPathComponent("mmux-paste", isDirectory: true)
    /// CONTRACTS §10 `MAX_FILE`.
    public static let maxBytes = 64 << 20

    // MARK: decisions

    /// Does this pasteboard go the file path? ⌘V: file URLs, or image data with no text (rich text copied from
    /// Numbers/Excel/Pages carries a TIFF rendering too: that stays a text paste). A drop: any file or image.
    public static func wantsFiles(_ types: [NSPasteboard.PasteboardType], drop: Bool = false) -> Bool {
        if types.contains(.fileURL) { return true }
        let image = types.contains(.png) || types.contains(.tiff)
        return image && (drop || !types.contains(.string))
    }

    /// ⌘V / a drop: collect the pasteboard and hand it to core. False (and nothing sent) when it isn't a
    /// file/image paste, so the caller keeps the normal (text) path.
    @discardableResult
    public static func paste(_ pb: NSPasteboard, pane: String?, drop: Bool = false) -> Bool {
        guard wantsFiles(pb.types ?? [], drop: drop) else { return false }
        let items = collect(pb, maxEdge: configMaxEdge())
        guard !items.isEmpty else { return false }
        if debug { fputs("paste: \(items.count) item(s) → \(pane ?? "focused") (\(items.map(\.mime).joined(separator: ",")))\n", stderr) }
        send?(pane, items, true)
        return true
    }

    // MARK: collect

    /// The pasteboard's entries in order: per pasteboard item a file URL, else PNG, else TIFF data.
    public static func entries(_ pb: NSPasteboard) -> [Entry] {
        var out: [Entry] = []
        for it in pb.pasteboardItems ?? [] {
            if let s = it.string(forType: .fileURL), let u = URL(string: s), u.isFileURL { out.append(.file(u.standardizedFileURL)) }
            else if let d = it.data(forType: .png) { out.append(.png(d)) }
            else if let d = it.data(forType: .tiff) { out.append(.tiff(d)) }
        }
        return out
    }

    /// The pasteboard's images and files as temp files, in order; `maxEdge > 0` downscales images.
    /// Empty = nothing to paste this way (text-only stays the normal paste).
    public static func collect(_ pb: NSPasteboard, maxEdge: Int = configMaxEdge()) -> [Item] {
        collect(entries(pb), maxEdge: maxEdge)
    }

    /// Entries → items. Image data → `pasted.png` (TIFF → PNG); files keep their path unless an image
    /// is downscaled (then a temp PNG). Directories and unreadable entries are skipped.
    public static func collect(_ entries: [Entry], maxEdge: Int) -> [Item] {
        sweep()
        var out: [Item] = []
        var images = 0
        for e in entries {
            switch e {
            case .file(let u):
                var dir: ObjCBool = false
                guard FileManager.default.fileExists(atPath: u.path, isDirectory: &dir), !dir.boolValue else { continue }
                let name = u.lastPathComponent
                let type = UTType(filenameExtension: u.pathExtension)
                if maxEdge > 0, type?.conforms(to: .image) == true, let src = CGImageSourceCreateWithURL(u as CFURL, nil),
                   needsDownscale(src, maxEdge), let png = pngData(src, maxEdge: maxEdge),
                   let p = write(png, name: (name as NSString).deletingPathExtension + ".png") {
                    out.append(Item(path: p, name: (name as NSString).deletingPathExtension + ".png", mime: "image/png"))
                } else {
                    out.append(Item(path: u.path, name: name, mime: type?.preferredMIMEType ?? "application/octet-stream"))
                }
            case .png, .tiff:
                let png: Data?
                switch e {
                case .png(let d): png = toPNG(d, isPNG: true, maxEdge: maxEdge)
                case .tiff(let d): png = toPNG(d, isPNG: false, maxEdge: maxEdge)
                case .file: png = nil
                }
                guard let png else { continue }
                images += 1
                let name = images == 1 ? "pasted.png" : "pasted-\(images).png"
                if let p = write(png, name: name) { out.append(Item(path: p, name: name, mime: "image/png")) }
            }
        }
        return out
    }

    /// Image data → PNG: PNG passes through unless it needs downscaling; TIFF (and anything ImageIO reads) converts.
    public static func toPNG(_ d: Data, isPNG: Bool, maxEdge: Int) -> Data? {
        guard let src = CGImageSourceCreateWithData(d as CFData, nil), CGImageSourceGetCount(src) > 0 else { return nil }
        if isPNG && !(maxEdge > 0 && needsDownscale(src, maxEdge)) { return d }
        return pngData(src, maxEdge: maxEdge)
    }

    /// Pixel size of the first image.
    public static func pixelSize(_ d: Data) -> CGSize? {
        guard let src = CGImageSourceCreateWithData(d as CFData, nil),
              let p = CGImageSourceCopyPropertiesAtIndex(src, 0, nil) as? [CFString: Any],
              let w = p[kCGImagePropertyPixelWidth] as? Int, let h = p[kCGImagePropertyPixelHeight] as? Int else { return nil }
        return CGSize(width: w, height: h)
    }

    static func needsDownscale(_ src: CGImageSource, _ maxEdge: Int) -> Bool {
        guard maxEdge > 0, let p = CGImageSourceCopyPropertiesAtIndex(src, 0, nil) as? [CFString: Any],
              let w = p[kCGImagePropertyPixelWidth] as? Int, let h = p[kCGImagePropertyPixelHeight] as? Int else { return false }
        return max(w, h) > maxEdge
    }

    /// First image as PNG; long edge ≤ `maxEdge` when > 0 (ImageIO thumbnailing keeps the aspect, applies EXIF orientation).
    static func pngData(_ src: CGImageSource, maxEdge: Int) -> Data? {
        let img: CGImage?
        if maxEdge > 0 && needsDownscale(src, maxEdge) {
            let o: [CFString: Any] = [kCGImageSourceCreateThumbnailFromImageAlways: true, kCGImageSourceCreateThumbnailWithTransform: true,
                                      kCGImageSourceThumbnailMaxPixelSize: maxEdge, kCGImageSourceShouldCacheImmediately: true]
            img = CGImageSourceCreateThumbnailAtIndex(src, 0, o as CFDictionary)
        } else {
            img = CGImageSourceCreateImageAtIndex(src, 0, nil)
        }
        guard let img else { return nil }
        let out = NSMutableData()
        guard let dst = CGImageDestinationCreateWithData(out, UTType.png.identifier as CFString, 1, nil) else { return nil }
        CGImageDestinationAddImage(dst, img, nil)
        return CGImageDestinationFinalize(dst) ? out as Data : nil
    }

    /// Write into a fresh per-paste dir under `tempRoot` (0700 dir, 0600 file). Core reads it asynchronously,
    /// so files stay until [`sweep`] (older than 10 min).
    static func write(_ d: Data, name: String) -> String? {
        let fm = FileManager.default
        let dir = tempRoot.appendingPathComponent(UUID().uuidString, isDirectory: true)
        do {
            try fm.createDirectory(at: dir, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
            let f = dir.appendingPathComponent(name)
            guard fm.createFile(atPath: f.path, contents: d, attributes: [.posixPermissions: 0o600]) else { return nil }
            return f.path
        } catch { return nil }
    }

    /// Drop per-paste temp dirs older than `age` seconds.
    static func sweep(age: TimeInterval = 600) {
        let fm = FileManager.default
        guard let ds = try? fm.contentsOfDirectory(at: tempRoot, includingPropertiesForKeys: [.contentModificationDateKey]) else { return }
        let cut = Date().addingTimeInterval(-age)
        for d in ds where ((try? d.resourceValues(forKeys: [.contentModificationDateKey]))?.contentModificationDate ?? .distantFuture) < cut {
            try? fm.removeItem(at: d)
        }
    }

    // MARK: config

    /// `[paste] max_edge` from the app's config.toml (`--config <dir>`, else `$MMUX_CONFIG`, else ~/.config/mmux).
    /// Read per paste (rare); 0 when unset or unreadable.
    public static func configMaxEdge() -> Int {
        let a = CommandLine.arguments
        let path: String
        if let i = a.firstIndex(of: "--config"), i + 1 < a.count {
            path = ((a[i + 1] as NSString).expandingTildeInPath as NSString).appendingPathComponent("config.toml")
        } else if let e = ProcessInfo.processInfo.environment["MMUX_CONFIG"], !e.isEmpty {
            path = (e as NSString).expandingTildeInPath
        } else {
            path = (NSHomeDirectory() as NSString).appendingPathComponent(".config/mmux/config.toml")
        }
        guard let t = try? String(contentsOfFile: path, encoding: .utf8) else { return 0 }
        return maxEdge(config: t)
    }

    /// `max_edge = N` in the `[paste]` table (or `paste.max_edge = N` at the top level). Core validates and
    /// reports the config; this reads the one number Swift needs.
    public static func maxEdge(config t: String) -> Int {
        var table = ""
        for raw in t.split(whereSeparator: \.isNewline) {
            let l = (raw.split(separator: "#", maxSplits: 1, omittingEmptySubsequences: false).first ?? "").trimmingCharacters(in: .whitespaces)
            if l.hasPrefix("[") { table = l.trimmingCharacters(in: CharacterSet(charactersIn: "[] ")); continue }
            let kv = l.split(separator: "=", maxSplits: 1).map { $0.trimmingCharacters(in: .whitespaces) }
            guard kv.count == 2 else { continue }
            if (table == "paste" && kv[0] == "max_edge") || (table.isEmpty && kv[0] == "paste.max_edge") {
                return max(0, Int(kv[1]) ?? 0)
            }
        }
        return 0
    }

    // MARK: core

    /// `mmux_paste` JSON: `{"pane": ref|null, "files": [...], "input": true}`.
    public static func request(pane: String?, items: [Item], input: Bool = true) -> String {
        struct Req: Encodable { let pane: String?; let files: [Item]; let input: Bool }
        let d = (try? JSONEncoder().encode(Req(pane: pane, files: items, input: input))) ?? Data("{}".utf8)
        return String(decoding: d, as: UTF8.self)
    }

    /// Clipboard-bridge provider answer: `"types"` → MIME types joined by "\n", `"image/png"` → PNG.
    /// Core calls it off the main thread (a blocking-pool thread, holding no core lock); the pasteboard is
    /// read on the main thread. p10: never `main.sync`: if the main thread is itself waiting (on core, a
    /// modal, a long frame), the wait ends after `providerTimeout` with nil ("no image" to the shim, which
    /// gives up after CLIP_TIMEOUT_MS = 5 s anyway) instead of the two threads waiting on each other forever.
    public static func provide(_ query: String) -> Data? {
        provide(query, timeout: providerTimeout) { provide(query, pb: .general, maxEdge: configMaxEdge()) }
    }

    /// Below the bridge's 5 s CLIP_TIMEOUT_MS, so a late answer is never needed.
    public static let providerTimeout: TimeInterval = 3

    /// Run `read` on the main thread and wait at most `timeout` for it (inline when already on main).
    public static func provide(_ query: String, timeout: TimeInterval, read: @escaping () -> Data?) -> Data? {
        if Thread.isMainThread { return read() }
        final class Box: @unchecked Sendable { var v: Data? }
        let box = Box(), done = DispatchSemaphore(value: 0)
        DispatchQueue.main.async { box.v = read(); done.signal() }
        guard done.wait(timeout: .now() + timeout) == .success else {
            if debug { fputs("paste: provider \(query) timed out (main thread busy)\n", stderr) }
            return nil
        }
        return box.v
    }

    static func provide(_ query: String, pb: NSPasteboard, maxEdge: Int) -> Data? {
        provide(query, entries: entries(pb), hasText: pb.types?.contains(.string) == true, maxEdge: maxEdge)
    }

    /// The provider over pasteboard entries: the first image (PNG/TIFF data, or an image file) as PNG, ≤ 64 MiB.
    public static func provide(_ query: String, entries: [Entry], hasText: Bool, maxEdge: Int) -> Data? {
        func firstPNG() -> Data? {
            for e in entries {
                switch e {
                case .png(let d): if let p = toPNG(d, isPNG: true, maxEdge: maxEdge) { return p }
                case .tiff(let d): if let p = toPNG(d, isPNG: false, maxEdge: maxEdge) { return p }
                case .file(let u):
                    guard UTType(filenameExtension: u.pathExtension)?.conforms(to: .image) == true,
                          let src = CGImageSourceCreateWithURL(u as CFURL, nil), CGImageSourceGetCount(src) > 0 else { continue }
                    if u.pathExtension.lowercased() == "png", !(maxEdge > 0 && needsDownscale(src, maxEdge)),
                       let d = try? Data(contentsOf: u, options: .mappedIfSafe) { return d }
                    if let p = pngData(src, maxEdge: maxEdge) { return p }
                }
            }
            return nil
        }
        switch query {
        case "types":
            let image = entries.contains { e in
                if case .file(let u) = e { return UTType(filenameExtension: u.pathExtension)?.conforms(to: .image) == true }
                return true
            }
            let t = (image ? ["image/png"] : []) + (hasText ? ["text/plain"] : [])
            return t.isEmpty ? nil : Data(t.joined(separator: "\n").utf8)
        case "image/png":
            guard let d = firstPNG(), d.count <= maxBytes else { return nil }
            return d
        default: return nil
        }
    }

    static let debug = ProcessInfo.processInfo.environment["MMUX_DEBUG_PASTE"] != nil
}
