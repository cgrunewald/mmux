// Z5: render the window's content to PNG in-process (no Screen Recording permission), optionally
// cropped to an element and with --marks labels drawn over each visible element.
import AppKit

public struct MarkLabel: Equatable {
    public var label: String
    public var id: String
    public var rect: Rect
    public init(label: String, id: String, rect: Rect) { self.label = label; self.id = id; self.rect = rect }
}

public enum Snapshot {
    /// Renders `view` at `scale` into a bitmap. `crop` is in view coordinates (flipped, points).
    public static func render(_ view: NSView, scale: CGFloat = 2, crop: CGRect? = nil, marks: [MarkLabel] = [],
                              theme: UITheme? = nil) -> NSBitmapImageRep? {
        view.layoutSubtreeIfNeeded()
        let full = view.bounds
        let size = full.size
        guard size.width > 0, size.height > 0, scale.isFinite, scale > 0,
              let width = Int(exactly: (size.width * scale).rounded(.down)), width > 0,
              let height = Int(exactly: (size.height * scale).rounded(.down)), height > 0,
              width <= Int.max / 4 / height,
              let rep = NSBitmapImageRep(bitmapDataPlanes: nil, pixelsWide: width,
                                         pixelsHigh: height, bitsPerSample: 8, samplesPerPixel: 4,
                                         hasAlpha: true, isPlanar: false, colorSpaceName: .deviceRGB,
                                         bytesPerRow: 0, bitsPerPixel: 0)
        else { return nil }
        rep.size = size
        view.cacheDisplay(in: full, to: rep)
        if !marks.isEmpty, let ctx = NSGraphicsContext(bitmapImageRep: rep) {
            NSGraphicsContext.saveGraphicsState()
            // flip to top-left coordinates; a flipped context so text isn't drawn upside down
            NSGraphicsContext.current = NSGraphicsContext(cgContext: ctx.cgContext, flipped: true)
            let xf = NSAffineTransform()
            xf.translateX(by: 0, yBy: size.height)
            xf.scaleX(by: 1, yBy: -1)
            xf.concat()
            drawMarks(marks, theme: theme)
            NSGraphicsContext.restoreGraphicsState()
        }
        // Only an explicit full-window request may return the uncropped bitmap.
        guard let crop else { return rep }
        guard !crop.isEmpty, !crop.isInfinite, crop.intersects(full),
              crop.origin.x.isFinite, crop.origin.y.isFinite,
              crop.size.width.isFinite, crop.size.height.isFinite else { return nil }
        let region = crop.intersection(full)
        let px = CGRect(x: region.minX * scale, y: region.minY * scale, width: region.width * scale, height: region.height * scale)
            .integral.intersection(CGRect(x: 0, y: 0, width: CGFloat(rep.pixelsWide), height: CGFloat(rep.pixelsHigh)))
        guard !px.isEmpty, let cg = rep.cgImage?.cropping(to: px) else { return nil }
        let out = NSBitmapImageRep(cgImage: cg)
        out.size = CGSize(width: px.width / scale, height: px.height / scale)
        return out
    }

    static func drawMarks(_ marks: [MarkLabel], theme: UITheme?) {
        let accent = theme?["fn"] ?? NSColor.systemBlue
        let f = NSFont.monospacedSystemFont(ofSize: 10, weight: .semibold)
        for m in marks {
            let r = m.rect.cg
            Draw.stroke(r, accent.withAlphaComponent(0.7), radius: 3, width: 1)
            let text = "[\(m.label)] \(m.id)"
            let w = Draw.width(text, f) + 8
            let lr = CGRect(x: r.minX, y: max(0, r.minY - 1), width: w, height: 14)
            Draw.fill(lr, accent, radius: 3)
            Draw.text(text, x: lr.minX + 4, midY: lr.midY, font: f, color: NSColor.black)
        }
    }

    public static func png(_ rep: NSBitmapImageRep) -> Data? { rep.representation(using: .png, properties: [:]) }

    public static func write(_ rep: NSBitmapImageRep, to path: String) throws {
        guard let d = png(rep) else { throw NSError(domain: "mmux", code: 2, userInfo: [NSLocalizedDescriptionKey: "png encode failed"]) }
        let url = URL(fileURLWithPath: path)
        let dir = url.deletingLastPathComponent()
        var isDir: ObjCBool = false
        if !FileManager.default.fileExists(atPath: dir.path, isDirectory: &isDir) {
            do { try FileManager.default.createDirectory(at: dir, withIntermediateDirectories: true) } catch {
                // QA-r3 N15: say which directory is missing, not the OS's "volume is read only"
                throw NSError(domain: "mmux", code: 3, userInfo: [NSLocalizedDescriptionKey:
                    "no such directory `\(dir.path)` and it can't be created (\((error as NSError).localizedFailureReason ?? error.localizedDescription))"])
            }
        } else if !isDir.boolValue {
            throw NSError(domain: "mmux", code: 3, userInfo: [NSLocalizedDescriptionKey: "`\(dir.path)` is a file, not a directory"])
        }
        do { try d.write(to: url) } catch {
            throw NSError(domain: "mmux", code: 4, userInfo: [NSLocalizedDescriptionKey: "can't write `\(url.path)`: \(error.localizedDescription)"])
        }
    }

    /// Mean absolute per-channel difference (0…255) between two PNGs, and the fraction of pixels that
    /// differ by more than `tolerance`. Different sizes → (255, 1).
    public static func compare(_ a: NSBitmapImageRep, _ b: NSBitmapImageRep, tolerance: Int = 24) -> (mean: Double, frac: Double) {
        guard a.pixelsWide == b.pixelsWide, a.pixelsHigh == b.pixelsHigh,
              let ca = a.cgImage, let cb = b.cgImage else { return (255, 1) }
        let w = a.pixelsWide, h = a.pixelsHigh
        func raw(_ img: CGImage) -> [UInt8] {
            var buf = [UInt8](repeating: 0, count: w * h * 4)
            let ctx = CGContext(data: &buf, width: w, height: h, bitsPerComponent: 8, bytesPerRow: w * 4,
                                space: CGColorSpace(name: CGColorSpace.sRGB)!, bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)!
            ctx.draw(img, in: CGRect(x: 0, y: 0, width: w, height: h))
            return buf
        }
        let pa = raw(ca), pb = raw(cb)
        var sum = 0, bad = 0
        for i in stride(from: 0, to: pa.count, by: 4) {
            var mx = 0
            for c in 0..<3 { let d = abs(Int(pa[i + c]) - Int(pb[i + c])); sum += d; mx = max(mx, d) }
            if mx > tolerance { bad += 1 }
        }
        return (Double(sum) / Double(w * h * 3), Double(bad) / Double(w * h))
    }
}
