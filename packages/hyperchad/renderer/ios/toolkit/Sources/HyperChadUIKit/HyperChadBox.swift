import CoreGraphics

#if canImport(HyperChadProtocol)
import HyperChadProtocol
#endif

/// A box's background and borders, shaped as a browser shapes them. The borders
/// fill the band between the box's rounded outline and its inner edge, whose
/// corners shrink by the borders' widths; each side reaches the lines joining
/// the outer corners to the inner ones. So a round button's thick bottom border
/// is a crescent, and a thin border on a circle is a ring.
public enum HyperChadBox {
    /// The box's rounded outline (its background's shape), in points.
    public static func outline(_ size: CGSize, _ radii: [Float]) -> CGPath {
        let r = scaled(radii, size)
        return rounded(CGRect(origin: .zero, size: size), r.map { ($0, $0) })
    }

    /// Each side's border to fill, with the index of the side (top, right,
    /// bottom, left) whose color fills it.
    public static func borders(_ size: CGSize, _ style: Style) -> [(path: CGPath, side: Int)] {
        let (w, h) = (size.width, size.height)
        let widths = style.borders.map { CGFloat(max(0, $0.width)) }
        let sides = (0..<4).filter { widths[$0] > 0 }
        guard w > 0, h > 0, !sides.isEmpty else { return [] }
        let (t, rt, b, l) = (widths[0], widths[1], widths[2], widths[3])
        let r = scaled(style.radii, size)
        let outer = rounded(CGRect(origin: .zero, size: size), r.map { ($0, $0) })
        var ring = outer
        if w - l - rt > 0, h - t - b > 0 {
            let inner = rounded(
                CGRect(x: l, y: t, width: w - l - rt, height: h - t - b),
                [
                    (max(0, r[0] - l), max(0, r[0] - t)),
                    (max(0, r[1] - rt), max(0, r[1] - t)),
                    (max(0, r[2] - rt), max(0, r[2] - b)),
                    (max(0, r[3] - l), max(0, r[3] - b)),
                ]
            )
            ring = outer.subtracting(inner)
        }
        let colors = sides.map { style.borders[$0].color }
        if colors.allSatisfy({ $0 == colors[0] }) {
            return [(ring, sides[0])]
        }
        return sides.map { side in
            let piece: CGPath
            switch side {
            case 0: piece = wedge(w, h, t, l, rt) { CGPoint(x: $0, y: $1) }
            case 1: piece = wedge(h, w, rt, t, b) { CGPoint(x: w - $1, y: $0) }
            case 2: piece = wedge(w, h, b, l, rt) { CGPoint(x: $0, y: h - $1) }
            default: piece = wedge(h, w, l, t, b) { CGPoint(x: $1, y: $0) }
            }
            return (ring.intersection(piece), side)
        }
    }

    /// The corners' radii, scaled down together where they'd overlap.
    private static func scaled(_ radii: [Float], _ size: CGSize) -> [CGFloat] {
        let r = radii.map { CGFloat(max(0, $0)) }
        var scale: CGFloat = 1
        for (sum, side) in [(r[0] + r[1], size.width), (r[3] + r[2], size.width), (r[0] + r[3], size.height), (r[1] + r[2], size.height)]
            where sum > side
        {
            scale = min(scale, side / sum)
        }
        return r.map { $0 * scale }
    }

    /// A rectangle whose corners (top-left, top-right, bottom-right,
    /// bottom-left) are quarter ellipses of the given radii.
    private static func rounded(_ rect: CGRect, _ radii: [(CGFloat, CGFloat)]) -> CGPath {
        // The control points' distance that makes a cubic a quarter ellipse.
        let k: CGFloat = 0.5522847498
        let (x0, y0, x1, y1) = (rect.minX, rect.minY, rect.maxX, rect.maxY)
        let path = CGMutablePath()
        let (tl, tr, br, bl) = (radii[0], radii[1], radii[2], radii[3])
        path.move(to: CGPoint(x: x0 + tl.0, y: y0))
        path.addLine(to: CGPoint(x: x1 - tr.0, y: y0))
        path.addCurve(
            to: CGPoint(x: x1, y: y0 + tr.1),
            control1: CGPoint(x: x1 - tr.0 * (1 - k), y: y0),
            control2: CGPoint(x: x1, y: y0 + tr.1 * (1 - k))
        )
        path.addLine(to: CGPoint(x: x1, y: y1 - br.1))
        path.addCurve(
            to: CGPoint(x: x1 - br.0, y: y1),
            control1: CGPoint(x: x1, y: y1 - br.1 * (1 - k)),
            control2: CGPoint(x: x1 - br.0 * (1 - k), y: y1)
        )
        path.addLine(to: CGPoint(x: x0 + bl.0, y: y1))
        path.addCurve(
            to: CGPoint(x: x0, y: y1 - bl.1),
            control1: CGPoint(x: x0 + bl.0 * (1 - k), y: y1),
            control2: CGPoint(x: x0, y: y1 - bl.1 * (1 - k))
        )
        path.addLine(to: CGPoint(x: x0, y: y0 + tl.1))
        path.addCurve(
            to: CGPoint(x: x0 + tl.0, y: y0),
            control1: CGPoint(x: x0, y: y0 + tl.1 * (1 - k)),
            control2: CGPoint(x: x0 + tl.0 * (1 - k), y: y0)
        )
        path.closeSubpath()
        return path
    }

    /// One side's part of the box: along a side `length` long, of width `own`,
    /// toward the box's middle (`depth` away is the far side), bounded by the
    /// lines from its outer corners through the inner ones (where the
    /// neighboring sides are `start` and `end` wide). `at` maps the side's own
    /// coordinates (along it, into the box) to the box's.
    private static func wedge(
        _ length: CGFloat,
        _ depth: CGFloat,
        _ own: CGFloat,
        _ start: CGFloat,
        _ end: CGFloat,
        _ at: (CGFloat, CGFloat) -> CGPoint
    ) -> CGPath {
        let middle = depth / 2
        let first = start * middle / own
        let last = length - end * middle / own
        let points: [(CGFloat, CGFloat)]
        if first <= last {
            points = [(0, 0), (length, 0), (last, middle), (first, middle)]
        } else {
            // The joins meet before the middle.
            let reach = length / (start + end)
            points = [(0, 0), (length, 0), (start * reach, own * reach)]
        }
        let path = CGMutablePath()
        path.addLines(between: points.map { at($0.0, $0.1) })
        path.closeSubpath()
        return path
    }
}
