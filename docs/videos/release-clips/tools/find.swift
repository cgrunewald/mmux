// find <png> [needle]: OCR lines as JSON [{text,x,y,w,h}] in image pixels (top-left origin); with needle, only matches.
import Vision; import AppKit; import Foundation
let a = CommandLine.arguments
guard let img = NSImage(contentsOfFile: a[1]), let cg = img.cgImage(forProposedRect: nil, context: nil, hints: nil) else { print("[]"); exit(1) }
let W = Double(cg.width), H = Double(cg.height)
let r = VNRecognizeTextRequest(); r.recognitionLevel = .accurate; r.usesLanguageCorrection = false
try VNImageRequestHandler(cgImage: cg).perform([r])
var out: [[String: Any]] = []
for o in r.results ?? [] {
  guard let c = o.topCandidates(1).first else { continue }
  if a.count > 2 && !c.string.lowercased().contains(a[2].lowercased()) { continue }
  var box = o.boundingBox
  if a.count > 2, let rr = c.string.lowercased().range(of: a[2].lowercased()) {
    let s = c.string.lowercased(); let lo = s.distance(from: s.startIndex, to: rr.lowerBound)
    let ns = NSRange(location: lo, length: a[2].count)
    if let sub = Range(ns, in: c.string), let b = try? c.boundingBox(for: sub) { box = b.boundingBox }
  }
  out.append(["text": c.string, "x": box.minX * W, "y": (1 - box.maxY) * H, "w": box.width * W, "h": box.height * H])
}
print(String(data: try JSONSerialization.data(withJSONObject: out), encoding: .utf8)!)
