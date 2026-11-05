// p08 (harness/agents/CONTRACTS.md §11): what ⌘V / a drop collect, TIFF → PNG, downscale, the provider.
import AppKit
import ImageIO
import UniformTypeIdentifiers
import XCTest
@testable import MmuxUI

final class PasteBridgeTests: XCTestCase {
    var tmp: URL!

    override func setUp() {
        tmp = FileManager.default.temporaryDirectory.appendingPathComponent("pb-test-\(UUID().uuidString)", isDirectory: true)
        try? FileManager.default.createDirectory(at: tmp, withIntermediateDirectories: true)
        PasteBridge.tempRoot = tmp.appendingPathComponent("paste", isDirectory: true)
    }
    override func tearDown() { try? FileManager.default.removeItem(at: tmp) }

    /// A w×h RGBA image encoded as `type`.
    func image(_ w: Int, _ h: Int, _ type: UTType) -> Data {
        let ctx = CGContext(data: nil, width: w, height: h, bitsPerComponent: 8, bytesPerRow: 0, space: CGColorSpaceCreateDeviceRGB(),
                            bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)!
        ctx.setFillColor(CGColor(red: 0.2, green: 0.5, blue: 0.9, alpha: 1)); ctx.fill(CGRect(x: 0, y: 0, width: w, height: h))
        let out = NSMutableData()
        let dst = CGImageDestinationCreateWithData(out, type.identifier as CFString, 1, nil)!
        CGImageDestinationAddImage(dst, ctx.makeImage()!, nil)
        XCTAssertTrue(CGImageDestinationFinalize(dst))
        return out as Data
    }
    func isPNG(_ d: Data) -> Bool { d.starts(with: [0x89, 0x50, 0x4E, 0x47]) }

    func testTextOnlyStaysTextPaste() {
        XCTAssertFalse(PasteBridge.wantsFiles([.string]), "text-only ⌘V is today's paste")
        XCTAssertFalse(PasteBridge.wantsFiles([.string, .rtf, .tiff]), "rich text with a TIFF rendering stays text")
        XCTAssertTrue(PasteBridge.wantsFiles([.png]), "a screenshot")
        XCTAssertTrue(PasteBridge.wantsFiles([.tiff]))
        XCTAssertTrue(PasteBridge.wantsFiles([.fileURL, .string]), "Finder copy: files win over the name string")
        XCTAssertTrue(PasteBridge.wantsFiles([.string, .tiff], drop: true), "a dropped browser image")
        XCTAssertFalse(PasteBridge.wantsFiles([.string], drop: true))
    }

    func testTiffBecomesPNGAndFilesKeepOrder() throws {
        let f = tmp.appendingPathComponent("notes v2.txt")
        try Data("hi".utf8).write(to: f)
        let items = PasteBridge.collect([.tiff(image(40, 20, .tiff)), .file(f), .png(image(8, 8, .png)), .file(tmp)], maxEdge: 0)
        XCTAssertEqual(items.map(\.name), ["pasted.png", "notes v2.txt", "pasted-2.png"], "in order; the directory is skipped")
        XCTAssertEqual(items.map(\.mime), ["image/png", "text/plain", "image/png"])
        XCTAssertEqual(items[1].path, f.path, "a plain file is pasted from where it is")
        let png = try Data(contentsOf: URL(fileURLWithPath: items[0].path))
        XCTAssertTrue(isPNG(png), "TIFF → PNG")
        XCTAssertEqual(PasteBridge.pixelSize(png), CGSize(width: 40, height: 20))
        XCTAssertTrue(items[0].path.hasPrefix(PasteBridge.tempRoot.path), "image data goes to the app's temp dir")
        let attrs = try FileManager.default.attributesOfItem(atPath: items[0].path)
        XCTAssertEqual((attrs[.posixPermissions] as? NSNumber)?.intValue, 0o600)
    }

    func testMaxEdgeDownscalesLongEdge() throws {
        let retina = image(3024, 1964, .png)
        let small = image(800, 400, .png)
        let items = PasteBridge.collect([.png(retina), .png(small)], maxEdge: 1512)
        let a = try Data(contentsOf: URL(fileURLWithPath: items[0].path))
        let b = try Data(contentsOf: URL(fileURLWithPath: items[1].path))
        XCTAssertEqual(PasteBridge.pixelSize(a).map { max($0.width, $0.height) }, 1512, "long edge = max_edge")
        XCTAssertEqual(PasteBridge.pixelSize(a)?.height ?? 0, 982, accuracy: 1, "aspect kept")
        XCTAssertEqual(b, small, "already small: the PNG passes through untouched")
        // an image file over max_edge becomes a temp PNG; max_edge 0 keeps it
        let f = tmp.appendingPathComponent("shot.jpg")
        try image(2000, 1000, .jpeg).write(to: f)
        let down = PasteBridge.collect([.file(f)], maxEdge: 500)
        XCTAssertEqual(down.first?.name, "shot.png")
        XCTAssertEqual(PasteBridge.pixelSize(try Data(contentsOf: URL(fileURLWithPath: down[0].path))), CGSize(width: 500, height: 250))
        XCTAssertEqual(PasteBridge.collect([.file(f)], maxEdge: 0).first, PasteBridge.Item(path: f.path, name: "shot.jpg", mime: "image/jpeg"))
    }

    func testConfigMaxEdge() {
        XCTAssertEqual(PasteBridge.maxEdge(config: "[theme]\nname = \"paper\"\n\n[paste]\nenabled = true\nmax_edge = 1600 # px\n[ui]\nmax_edge = 9\n"), 1600)
        XCTAssertEqual(PasteBridge.maxEdge(config: "paste.max_edge = 1200\n"), 1200)
        XCTAssertEqual(PasteBridge.maxEdge(config: "[ui]\nmax_edge = 9\n"), 0, "only [paste]")
        XCTAssertEqual(PasteBridge.maxEdge(config: "[paste]\nmax_edge = -3\n"), 0)
    }

    func testProviderServesFirstImageAsPNG() {
        let tiff = image(30, 10, .tiff)
        let types = PasteBridge.provide("types", entries: [.tiff(tiff)], hasText: true, maxEdge: 0)
        XCTAssertEqual(types.map { String(decoding: $0, as: UTF8.self) }, "image/png\ntext/plain")
        let png = PasteBridge.provide("image/png", entries: [.tiff(tiff)], hasText: false, maxEdge: 0)
        XCTAssertTrue(png.map(isPNG) ?? false, "TIFF converted for the bridge")
        XCTAssertEqual(png.flatMap(PasteBridge.pixelSize), CGSize(width: 30, height: 10))
        XCTAssertNil(PasteBridge.provide("image/png", entries: [], hasText: true, maxEdge: 0), "text only: no image")
        XCTAssertNil(PasteBridge.provide("types", entries: [], hasText: false, maxEdge: 0))
    }

    func testRequestJSON() throws {
        let j = PasteBridge.request(pane: "atlas/7", items: [.init(path: "/t/a b.png", name: "a b.png", mime: "image/png")])
        let o = try JSONSerialization.jsonObject(with: Data(j.utf8)) as? [String: Any]
        XCTAssertEqual(o?["pane"] as? String, "atlas/7")
        XCTAssertEqual(o?["input"] as? Bool, true)
        XCTAssertEqual((o?["files"] as? [[String: String]])?.first?["path"], "/t/a b.png")
    }
}
