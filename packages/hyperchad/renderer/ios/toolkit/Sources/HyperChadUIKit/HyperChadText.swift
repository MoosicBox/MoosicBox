#if canImport(UIKit)
import CoreText
import UIKit

#if canImport(CHyperChad)
import CHyperChad
#endif
#if canImport(HyperChadProtocol)
import HyperChadProtocol
#endif

/// Text measurement and layout shared by Rust's layout and the views that draw.
///
/// Rust lays out with ``measure``; text views draw the lines ``lines`` breaks.
/// Both break the same attributed string with the same Core Text typesetter, so
/// the lines Rust measured are the lines UIKit draws.
public enum HyperChadText {
    private static let lock = NSLock()
    private static var fonts: [String: UIFont] = [:]

    /// The font for `families` (comma-separated CSS families, possibly empty) at
    /// `weight` (CSS 100-900) and `size` points.
    public static func font(families: String, weight: Int, italic: Bool, size: CGFloat) -> UIFont {
        let key = "\(families)|\(weight)|\(italic)|\(size)"
        lock.lock()
        defer { lock.unlock() }
        if let font = fonts[key] { return font }
        let uiWeight = fontWeight(weight)
        let family = families.split(separator: ",")
            .map { $0.trimmingCharacters(in: CharacterSet(charactersIn: " \"'")) }
            .first { !$0.isEmpty }
        var font: UIFont
        switch family?.lowercased() {
        case nil, "sans-serif", "system-ui", "-apple-system", "inter", "roboto", "helvetica", "arial":
            font = UIFont.systemFont(ofSize: size, weight: uiWeight)
        case "serif":
            let base = UIFont.systemFont(ofSize: size, weight: uiWeight)
            font = base.fontDescriptor.withDesign(.serif).map { UIFont(descriptor: $0, size: size) } ?? base
        case "monospace", "ui-monospace":
            font = UIFont.monospacedSystemFont(ofSize: size, weight: uiWeight)
        default:
            let descriptor = UIFontDescriptor(fontAttributes: [
                .family: family ?? "",
                .traits: [UIFontDescriptor.TraitKey.weight: uiWeight],
            ])
            let named = UIFont(descriptor: descriptor, size: size)
            // An unknown family resolves to a fallback; prefer the system font then.
            font = named.familyName == family ? named : UIFont.systemFont(ofSize: size, weight: uiWeight)
        }
        if italic, let descriptor = font.fontDescriptor.withSymbolicTraits(.traitItalic) {
            font = UIFont(descriptor: descriptor, size: size)
        }
        fonts[key] = font
        return font
    }

    private static func fontWeight(_ weight: Int) -> UIFont.Weight {
        switch weight {
        case ..<150: return .ultraLight
        case ..<250: return .thin
        case ..<350: return .light
        case ..<450: return .regular
        case ..<550: return .medium
        case ..<650: return .semibold
        case ..<750: return .bold
        case ..<850: return .heavy
        default: return .black
        }
    }

    /// One laid-out line: Core Text's line and its metrics in points.
    public struct Line {
        public let line: CTLine
        public let width: CGFloat
        public let ascent: CGFloat
        public let height: CGFloat
    }

    /// Breaks `text` into lines at most `width` points wide (infinite: never),
    /// at authored line breaks when `preserve`.
    public static func lines(_ text: String, attributes: [NSAttributedString.Key: Any], width: CGFloat, preserve: Bool) -> [Line] {
        let content = preserve ? text : text.replacingOccurrences(of: "\n", with: " ")
        let font = attributes[.font] as? UIFont ?? UIFont.systemFont(ofSize: 16)
        var lines: [Line] = []
        for paragraph in content.components(separatedBy: "\n") {
            let string = NSAttributedString(string: paragraph, attributes: attributes)
            let typesetter = CTTypesetterCreateWithAttributedString(string)
            let length = string.length
            if length == 0 {
                lines.append(Line(
                    line: CTLineCreateWithAttributedString(string),
                    width: 0,
                    ascent: font.ascender,
                    height: font.lineHeight
                ))
                continue
            }
            var start = 0
            while start < length {
                let count = width.isFinite
                    ? max(1, CTTypesetterSuggestLineBreak(typesetter, start, Double(width)))
                    : length - start
                let line = CTTypesetterCreateLine(typesetter, CFRange(location: start, length: count))
                var ascent: CGFloat = 0
                var descent: CGFloat = 0
                var leading: CGFloat = 0
                let lineWidth = CTLineGetTypographicBounds(line, &ascent, &descent, &leading)
                // Spaces where a line wraps take no room; at the end of the text
                // they do, as the run may continue inline ("Hey " + "alice").
                let wraps = start + count < length
                let trailing = wraps ? CTLineGetTrailingWhitespaceWidth(line) : 0
                lines.append(Line(
                    line: line,
                    width: CGFloat(lineWidth - trailing),
                    ascent: max(ascent, font.ascender),
                    height: max(ascent + descent + leading, font.lineHeight)
                ))
                start += count
            }
        }
        return lines
    }

    /// A rectangle with each corner rounded by its radius (top-left, top-right,
    /// bottom-right, bottom-left), as boxes clip and draw.
    public static func roundedPath(_ rect: CGRect, _ radii: [Float]) -> UIBezierPath {
        let r = radii.map { min(CGFloat($0), rect.width / 2, rect.height / 2) }
        let path = UIBezierPath()
        path.move(to: CGPoint(x: rect.minX + r[0], y: rect.minY))
        path.addLine(to: CGPoint(x: rect.maxX - r[1], y: rect.minY))
        path.addArc(withCenter: CGPoint(x: rect.maxX - r[1], y: rect.minY + r[1]), radius: r[1], startAngle: -.pi / 2, endAngle: 0, clockwise: true)
        path.addLine(to: CGPoint(x: rect.maxX, y: rect.maxY - r[2]))
        path.addArc(withCenter: CGPoint(x: rect.maxX - r[2], y: rect.maxY - r[2]), radius: r[2], startAngle: 0, endAngle: .pi / 2, clockwise: true)
        path.addLine(to: CGPoint(x: rect.minX + r[3], y: rect.maxY))
        path.addArc(withCenter: CGPoint(x: rect.minX + r[3], y: rect.maxY - r[3]), radius: r[3], startAngle: .pi / 2, endAngle: .pi, clockwise: true)
        path.addLine(to: CGPoint(x: rect.minX, y: rect.minY + r[0]))
        path.addArc(withCenter: CGPoint(x: rect.minX + r[0], y: rect.minY + r[0]), radius: r[0], startAngle: .pi, endAngle: 3 * .pi / 2, clockwise: true)
        path.close()
        return path
    }

    /// The lines a text node draws in a box `width` points wide: the lines Rust
    /// measured, truncated with an ellipsis when the node asks.
    public static func nodeLines(_ text: Text, width: CGFloat) -> [Line] {
        // Rust measured these lines at this width; a hair of slack keeps a line
        // that exactly fits from breaking on rounding.
        let wrapWidth: CGFloat = text.wrap == .wrap ? width + 0.5 : .infinity
        var laidOut = lines(text.content, attributes: attributes(text), width: wrapWidth, preserve: true)
        if text.wrap == .ellipsis, let first = laidOut.first, first.width > width {
            let ellipsis = CTLineCreateWithAttributedString(
                NSAttributedString(string: "…", attributes: attributes(text))
            )
            if let truncated = CTLineCreateTruncatedLine(first.line, Double(width), .end, ellipsis) {
                laidOut = [Line(line: truncated, width: width, ascent: first.ascent, height: first.height)]
            }
        }
        return laidOut
    }

    /// Draws a text node's `lines` in `bounds` of a top-down `context`.
    public static func draw(_ lines: [Line], _ text: Text, in bounds: CGRect, context: CGContext) {
        context.saveGState()
        if text.wrap != .wrap { context.clip(to: bounds) }
        // Core Text draws upward; UIKit's context points down.
        context.textMatrix = CGAffineTransform(scaleX: 1, y: -1)
        var top: CGFloat = 0
        for line in lines {
            let x: CGFloat = switch text.align {
            case .center: (bounds.width - line.width) / 2
            case .end: bounds.width - line.width
            default: 0
            }
            context.textPosition = CGPoint(x: x, y: top + line.ascent)
            CTLineDraw(line.line, context)
            top += line.height
        }
        context.restoreGState()
    }

    static func attributes(_ text: Text) -> [NSAttributedString.Key: Any] {
        let font = font(
            families: text.families.joined(separator: ","),
            weight: text.weight,
            italic: text.italic,
            size: CGFloat(text.size)
        )
        var attributes: [NSAttributedString.Key: Any] = [
            .font: font,
            .foregroundColor: text.color.uiColor,
        ]
        if text.underline { attributes[.underlineStyle] = NSUnderlineStyle.single.rawValue }
        if text.strikethrough { attributes[.strikethroughStyle] = NSUnderlineStyle.single.rawValue }
        return attributes
    }

    /// The measuring function Rust calls (`HyperChadMeasure` in `hyperchad.h`).
    static let measure: HyperChadMeasure = { _, text, textLen, families, familiesLen, weight, size, wrapWidth, preserve, rows, capacity in
        let string = text.map { String(decoding: UnsafeBufferPointer(start: $0, count: textLen), as: UTF8.self) } ?? ""
        let names = families.map { String(decoding: UnsafeBufferPointer(start: $0, count: familiesLen), as: UTF8.self) } ?? ""
        let font = HyperChadText.font(families: names, weight: Int(weight), italic: false, size: CGFloat(size))
        let width = wrapWidth.isFinite && wrapWidth < 1_000_000 ? CGFloat(wrapWidth) : .infinity
        let lines = HyperChadText.lines(string, attributes: [.font: font], width: width, preserve: preserve)
        if let rows, lines.count * 2 <= capacity {
            for (index, line) in lines.enumerated() {
                rows[index * 2] = Float(line.width)
                rows[index * 2 + 1] = Float(line.height)
            }
        }
        return lines.count * 2
    }
}

extension Color {
    var uiColor: UIColor {
        UIColor(red: CGFloat(r) / 255, green: CGFloat(g) / 255, blue: CGFloat(b) / 255, alpha: CGFloat(a) / 255)
    }
}
#endif
