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
