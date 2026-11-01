// Box drawing and block elements drawn in code so lines join across cells (D16).
import CoreGraphics

public enum BoxDrawing {
    // (up, right, down, left): 0 none, 1 light, 2 heavy, 3 double
    static let lines: [UInt32: (UInt8, UInt8, UInt8, UInt8)] = {
        var t: [UInt32: (UInt8, UInt8, UInt8, UInt8)] = [
            0x2500: (0, 1, 0, 1), 0x2501: (0, 2, 0, 2), 0x2502: (1, 0, 1, 0), 0x2503: (2, 0, 2, 0),
            0x250C: (0, 1, 1, 0), 0x250D: (0, 2, 1, 0), 0x250E: (0, 1, 2, 0), 0x250F: (0, 2, 2, 0),
            0x2510: (0, 0, 1, 1), 0x2511: (0, 0, 1, 2), 0x2512: (0, 0, 2, 1), 0x2513: (0, 0, 2, 2),
            0x2514: (1, 1, 0, 0), 0x2515: (1, 2, 0, 0), 0x2516: (2, 1, 0, 0), 0x2517: (2, 2, 0, 0),
            0x2518: (1, 0, 0, 1), 0x2519: (1, 0, 0, 2), 0x251A: (2, 0, 0, 1), 0x251B: (2, 0, 0, 2),
            0x251C: (1, 1, 1, 0), 0x251D: (1, 2, 1, 0), 0x2520: (2, 1, 2, 0), 0x2523: (2, 2, 2, 0),
            0x2524: (1, 0, 1, 1), 0x2525: (1, 0, 1, 2), 0x2528: (2, 0, 2, 1), 0x252B: (2, 0, 2, 2),
            0x252C: (0, 1, 1, 1), 0x252F: (0, 2, 1, 2), 0x2530: (0, 1, 2, 1), 0x2533: (0, 2, 2, 2),
            0x2534: (1, 1, 0, 1), 0x2537: (1, 2, 0, 2), 0x2538: (2, 1, 0, 1), 0x253B: (2, 2, 0, 2),
            0x253C: (1, 1, 1, 1), 0x253F: (1, 2, 1, 2), 0x2542: (2, 1, 2, 1), 0x254B: (2, 2, 2, 2),
            0x2550: (0, 3, 0, 3), 0x2551: (3, 0, 3, 0),
            0x2552: (0, 3, 1, 0), 0x2553: (0, 1, 3, 0), 0x2554: (0, 3, 3, 0),
            0x2555: (0, 0, 1, 3), 0x2556: (0, 0, 3, 1), 0x2557: (0, 0, 3, 3),
            0x2558: (1, 3, 0, 0), 0x2559: (3, 1, 0, 0), 0x255A: (3, 3, 0, 0),
            0x255B: (1, 0, 0, 3), 0x255C: (3, 0, 0, 1), 0x255D: (3, 0, 0, 3),
            0x255E: (1, 3, 1, 0), 0x255F: (3, 1, 3, 0), 0x2560: (3, 3, 3, 0),
            0x2561: (1, 0, 1, 3), 0x2562: (3, 0, 3, 1), 0x2563: (3, 0, 3, 3),
            0x2564: (0, 3, 1, 3), 0x2565: (0, 1, 3, 1), 0x2566: (0, 3, 3, 3),
            0x2567: (1, 3, 0, 3), 0x2568: (3, 1, 0, 1), 0x2569: (3, 3, 0, 3),
            0x256A: (1, 3, 1, 3), 0x256B: (3, 1, 3, 1), 0x256C: (3, 3, 3, 3),
            0x2574: (0, 0, 0, 1), 0x2575: (1, 0, 0, 0), 0x2576: (0, 1, 0, 0), 0x2577: (0, 0, 1, 0),
            0x2578: (0, 0, 0, 2), 0x2579: (2, 0, 0, 0), 0x257A: (0, 2, 0, 0), 0x257B: (0, 0, 2, 0),
            0x257C: (0, 2, 0, 1), 0x257D: (1, 0, 2, 0), 0x257E: (0, 1, 0, 2), 0x257F: (2, 0, 1, 0),
        ]
        // dashed variants draw as solid lines of the same weight
        for (c, v) in [(0x2504, (0, 1, 0, 1)), (0x2505, (0, 2, 0, 2)), (0x2508, (0, 1, 0, 1)), (0x2509, (0, 2, 0, 2)),
                       (0x254C, (0, 1, 0, 1)), (0x254D, (0, 2, 0, 2)), (0x2506, (1, 0, 1, 0)), (0x2507, (2, 0, 2, 0)),
                       (0x250A, (1, 0, 1, 0)), (0x250B, (2, 0, 2, 0)), (0x254E, (1, 0, 1, 0)), (0x254F, (2, 0, 2, 0))]
            as [(UInt32, (UInt8, UInt8, UInt8, UInt8))] { t[c] = v }
        return t
    }()
    static let arcs: Set<UInt32> = [0x256D, 0x256E, 0x256F, 0x2570]

    public static func handles(_ u: Unicode.Scalar) -> Bool {
        let v = u.value
        return lines[v] != nil || arcs.contains(v) || (0x2580...0x259F).contains(v) || (0x2571...0x2573).contains(v)
    }

    /// Draws `u` filling `cell` (flipped coordinates: y grows down) with the current fill colour.
    public static func draw(_ u: Unicode.Scalar, in cell: CGRect, ctx: CGContext, light: CGFloat, color: CGColor) {
        let v = u.value
        ctx.saveGState(); defer { ctx.restoreGState() }
        ctx.setFillColor(color); ctx.setStrokeColor(color)
        let x0 = cell.minX, y0 = cell.minY, w = cell.width, h = cell.height
        let cx = (x0 + w / 2).rounded(.down), cy = (y0 + h / 2).rounded(.down)
        if let (up, rt, dn, lf) = lines[v] {
            func thick(_ wgt: UInt8) -> CGFloat { wgt == 2 ? light * 2 : light }
            func hseg(_ from: CGFloat, _ to: CGFloat, _ wgt: UInt8) {
                guard wgt != 0 else { return }
                if wgt == 3 {
                    ctx.fill(CGRect(x: from, y: cy - light * 1.5, width: to - from, height: light))
                    ctx.fill(CGRect(x: from, y: cy + light * 0.5, width: to - from, height: light))
                } else {
                    let t = thick(wgt); ctx.fill(CGRect(x: from, y: cy - t / 2 + light / 2, width: to - from, height: t))
                }
            }
            func vseg(_ from: CGFloat, _ to: CGFloat, _ wgt: UInt8) {
                guard wgt != 0 else { return }
                if wgt == 3 {
                    ctx.fill(CGRect(x: cx - light * 1.5, y: from, width: light, height: to - from))
                    ctx.fill(CGRect(x: cx + light * 0.5, y: from, width: light, height: to - from))
                } else {
                    let t = thick(wgt); ctx.fill(CGRect(x: cx - t / 2 + light / 2, y: from, width: t, height: to - from))
                }
            }
            // extend each half past the centre so corners close
            let ext = light * 2
            hseg(x0, cx + (lf != 0 && rt == 0 ? ext : 0), lf)
            hseg(cx - (rt != 0 && lf == 0 ? ext : 0) + (lf != 0 ? 0 : 0), x0 + w, rt)
            vseg(y0, cy + (up != 0 && dn == 0 ? ext : 0), up)
            vseg(cy - (dn != 0 && up == 0 ? ext : 0), y0 + h, dn)
            return
        }
        if arcs.contains(v) {
            ctx.setLineWidth(light)
            let px = cx + light / 2, py = cy + light / 2
            let r = min(w, h) / 2
            let p = CGMutablePath()
            switch v {
            case 0x256D: p.move(to: CGPoint(x: px, y: y0 + h)); p.addArc(tangent1End: CGPoint(x: px, y: py), tangent2End: CGPoint(x: x0 + w, y: py), radius: r)
                p.addLine(to: CGPoint(x: x0 + w, y: py))
            case 0x256E: p.move(to: CGPoint(x: px, y: y0 + h)); p.addArc(tangent1End: CGPoint(x: px, y: py), tangent2End: CGPoint(x: x0, y: py), radius: r)
                p.addLine(to: CGPoint(x: x0, y: py))
            case 0x256F: p.move(to: CGPoint(x: px, y: y0)); p.addArc(tangent1End: CGPoint(x: px, y: py), tangent2End: CGPoint(x: x0, y: py), radius: r)
                p.addLine(to: CGPoint(x: x0, y: py))
            default: p.move(to: CGPoint(x: px, y: y0)); p.addArc(tangent1End: CGPoint(x: px, y: py), tangent2End: CGPoint(x: x0 + w, y: py), radius: r)
                p.addLine(to: CGPoint(x: x0 + w, y: py))
            }
            ctx.addPath(p); ctx.strokePath()
            return
        }
        if (0x2571...0x2573).contains(v) {
            ctx.setLineWidth(light)
            if v != 0x2572 { ctx.move(to: CGPoint(x: x0, y: y0 + h)); ctx.addLine(to: CGPoint(x: x0 + w, y: y0)) }
            if v != 0x2571 { ctx.move(to: CGPoint(x: x0, y: y0)); ctx.addLine(to: CGPoint(x: x0 + w, y: y0 + h)) }
            ctx.strokePath()
            return
        }
        // Block elements U+2580–U+259F
        func frac(_ fx: CGFloat, _ fy: CGFloat, _ fw: CGFloat, _ fh: CGFloat) {
            ctx.fill(CGRect(x: x0 + w * fx, y: y0 + h * fy, width: w * fw, height: h * fh))
        }
        switch v {
        case 0x2580: frac(0, 0, 1, 0.5)
        case 0x2581...0x2588: let n = CGFloat(v - 0x2580) / 8; frac(0, 1 - n, 1, n)
        case 0x2589...0x258F: let n = CGFloat(0x2590 - v) / 8; frac(0, 0, n, 1)
        case 0x2590: frac(0.5, 0, 0.5, 1)
        case 0x2591, 0x2592, 0x2593:
            ctx.setFillColor(color.copy(alpha: (color.alpha) * [0.25, 0.5, 0.75][Int(v - 0x2591)]) ?? color)
            frac(0, 0, 1, 1)
        case 0x2594: frac(0, 0, 1, 1.0 / 8)
        case 0x2595: frac(7.0 / 8, 0, 1.0 / 8, 1)
        default:
            // quadrants: bits UL=1 UR=2 LL=4 LR=8
            let q: [UInt32: Int] = [0x2596: 4, 0x2597: 8, 0x2598: 1, 0x2599: 1 | 4 | 8, 0x259A: 1 | 8, 0x259B: 1 | 2 | 4,
                                    0x259C: 1 | 2 | 8, 0x259D: 2, 0x259E: 2 | 4, 0x259F: 2 | 4 | 8]
            let m = q[v] ?? 0
            if m & 1 != 0 { frac(0, 0, 0.5, 0.5) }
            if m & 2 != 0 { frac(0.5, 0, 0.5, 0.5) }
            if m & 4 != 0 { frac(0, 0.5, 0.5, 0.5) }
            if m & 8 != 0 { frac(0.5, 0.5, 0.5, 0.5) }
        }
    }
}
