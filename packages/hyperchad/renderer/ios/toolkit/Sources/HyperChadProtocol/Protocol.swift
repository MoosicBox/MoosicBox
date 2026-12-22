import Foundation

/// The HyperChad native protocol, mirroring the Rust crate
/// `hyperchad_renderer_native_protocol` field for field. See that crate's `codec`
/// module for the encoding; version 1 is the only one spoken here.
public enum NativeProtocol {
    public static let version = 1
    static let kindFrame: UInt8 = 1
    static let kindInput: UInt8 = 2

    public static func decodeFrame(_ bytes: [UInt8]) throws -> Frame {
        var reader = Reader(bytes)
        try reader.header(kindFrame)
        let base = try reader.varint()
        let revision = try reader.varint()
        let reset = try reader.bool()
        let count = try reader.len()
        var patches: [Patch] = []
        patches.reserveCapacity(count)
        for _ in 0..<count {
            patches.append(try reader.patch())
        }
        try reader.finish()
        return Frame(base: base, revision: revision, reset: reset, patches: patches)
    }

    public static func encodeInput(_ input: Input) -> [UInt8] {
        var writer = Writer()
        writer.header(kindInput)
        writer.input(input)
        return writer.bytes
    }
}

/// The protocol's color, by a name that doesn't clash with SwiftUI's.
public typealias HCColor = Color
/// The protocol's text, by a name that doesn't clash with SwiftUI's.
public typealias HCText = Text

public struct ProtocolError: Error, CustomStringConvertible {
    public let description: String
}

public struct Rect: Equatable {
    public var x: Float
    public var y: Float
    public var width: Float
    public var height: Float

    public init(x: Float, y: Float, width: Float, height: Float) {
        self.x = x
        self.y = y
        self.width = width
        self.height = height
    }
}

/// Straight-alpha RGBA.
public struct Color: Equatable {
    public var r: UInt8
    public var g: UInt8
    public var b: UInt8
    public var a: UInt8

    public init(r: UInt8, g: UInt8, b: UInt8, a: UInt8) {
        self.r = r
        self.g = g
        self.b = b
        self.a = a
    }
}

public struct BorderSide: Equatable {
    public var width: Float
    public var color: Color
}

public struct Style: Equatable {
    public var background: Color?
    /// Top, right, bottom, left.
    public var borders: [BorderSide]
    /// Top-left, top-right, bottom-right, bottom-left.
    public var radii: [Float]
    /// Top, right, bottom, left.
    public var padding: [Float]
    public var opacity: Float
    public var visible: Bool
    public var clip: Bool
}

public struct Scroll: Equatable {
    public var x: Bool
    public var y: Bool
    public var contentWidth: Float
    public var contentHeight: Float
}

public enum TextAlign: UInt8 { case start, center, end, justify }
public enum TextWrap: UInt8 { case wrap, noWrap, ellipsis }

public struct Text: Equatable {
    public var content: String
    public var families: [String]
    public var size: Float
    public var weight: Int
    public var italic: Bool
    public var color: Color
    public var lineHeight: Float?
    public var align: TextAlign
    public var wrap: TextWrap
    public var underline: Bool
    public var strikethrough: Bool
}

public enum ImageFit: UInt8 { case fill, contain, cover, none }

public enum TextFieldKind: UInt8 {
    case text, password, email, number, tel, url, search, multiline
}

public enum Control: Equatable {
    case button(enabled: Bool)
    case link(href: String)
    case textField(kind: TextFieldKind, value: String, placeholder: String?, enabled: Bool, text: Text)
    case checkbox(checked: Bool, enabled: Bool)
    case select(options: [String], selected: Int?, enabled: Bool, text: Text)
}

/// One step of drawing on a canvas, in the canvas's own points from its
/// top-left corner; a canvas's steps are replayed in order onto a transparent
/// layer over its background.
public enum CanvasOp: Equatable {
    /// Lines from now on are this wide.
    case strokeWidth(Float)
    /// Lines and filled rectangles from now on are this color.
    case strokeColor(Color)
    case line(x1: Float, y1: Float, x2: Float, y2: Float)
    case fillRect(x1: Float, y1: Float, x2: Float, y2: Float)
    /// Erases to transparent.
    case clearRect(x1: Float, y1: Float, x2: Float, y2: Float)
}

public enum Content: Equatable {
    case none
    case text(Text)
    case image(source: String, fit: ImageFit, alt: String?)
    case control(Control)
    /// What the app drew on a canvas.
    case canvas([CanvasOp])
}

public struct NodeData: Equatable {
    public var style: Style
    public var content: Content
    public var scroll: Scroll?
    public var interactive: Bool
}

public enum Patch: Equatable {
    case insert(id: UInt64, parent: UInt64?, index: Int, rect: Rect, data: NodeData)
    case remove(id: UInt64)
    case move(id: UInt64, parent: UInt64?, index: Int)
    case update(id: UInt64, data: NodeData)
    case setRect(id: UInt64, rect: Rect)
    case setScroll(id: UInt64, x: Float, y: Float)
    case setBackground(Color?)
    case setTitle(String?)
    case focus(UInt64?)
}

public struct Frame: Equatable {
    public var base: UInt64
    public var revision: UInt64
    public var reset: Bool
    public var patches: [Patch]
}

public struct Modifiers: Equatable {
    public var alt = false
    public var ctrl = false
    public var shift = false
    public var command = false

    public init(alt: Bool = false, ctrl: Bool = false, shift: Bool = false, command: Bool = false) {
        self.alt = alt
        self.ctrl = ctrl
        self.shift = shift
        self.command = command
    }
}

public enum PointerPhase: UInt8 { case down, move, up, cancel }
public enum PointerButton: UInt8 { case primary, secondary, middle }

public enum Input: Equatable {
    case resize(width: Float, height: Float, scale: Float)
    case pointer(
        gesture: UInt64, phase: PointerPhase, x: Float, y: Float,
        button: PointerButton = .primary, touch: Bool = true, modifiers: Modifiers = Modifiers()
    )
    case scrollTo(id: UInt64, x: Float, y: Float)
    case key(key: String, code: String?, pressed: Bool, repeating: Bool, modifiers: Modifiers)
    case textChanged(id: UInt64, value: String)
    case textCommitted(id: UInt64)
    case toggled(id: UInt64, checked: Bool)
    case selected(id: UInt64, index: Int)
    case activated(id: UInt64)
    case focused(id: UInt64?)
    case back
    case lifecycle(resumed: Bool)
    case resetRequested
    /// The keyboard's return (Go, Done) key in a text field: submits its form.
    case submit(id: UInt64)
    /// Go to `url`, one of the app's pages: the platform handed the app a link to it.
    case open(url: String)
}

private let magic: [UInt8] = Array("HCNP".utf8)

private struct Reader {
    let bytes: [UInt8]
    var at = 0

    init(_ bytes: [UInt8]) {
        self.bytes = bytes
    }

    mutating func header(_ kind: UInt8) throws {
        for byte in magic where try u8() != byte {
            throw ProtocolError(description: "not a HyperChad native protocol message")
        }
        let version = Int(try u8()) | Int(try u8()) << 8
        guard version == NativeProtocol.version else {
            throw ProtocolError(description: "unsupported protocol version \(version)")
        }
        let found = try u8()
        guard found == kind else {
            throw ProtocolError(description: "unexpected message kind \(found)")
        }
    }

    func finish() throws {
        guard at == bytes.count else {
            throw ProtocolError(description: "message continues after its end")
        }
    }

    mutating func u8() throws -> UInt8 {
        guard at < bytes.count else { throw ProtocolError(description: "message ended early") }
        defer { at += 1 }
        return bytes[at]
    }

    mutating func bool() throws -> Bool {
        switch try u8() {
        case 0: return false
        case 1: return true
        default: throw ProtocolError(description: "invalid boolean")
        }
    }

    mutating func varint() throws -> UInt64 {
        var value: UInt64 = 0
        var shift: UInt64 = 0
        while shift < 64 {
            let byte = try u8()
            value |= UInt64(byte & 0x7f) << shift
            if byte & 0x80 == 0 { return value }
            shift += 7
        }
        throw ProtocolError(description: "invalid varint")
    }

    mutating func int() throws -> Int {
        Int(truncatingIfNeeded: try varint())
    }

    mutating func len() throws -> Int {
        let len = try varint()
        guard len <= UInt64(bytes.count - at) else {
            throw ProtocolError(description: "message ended early")
        }
        return Int(len)
    }

    mutating func f32() throws -> Float {
        let bits = UInt32(try u8()) | UInt32(try u8()) << 8 | UInt32(try u8()) << 16 | UInt32(try u8()) << 24
        return Float(bitPattern: bits)
    }

    mutating func str() throws -> String {
        let len = try len()
        defer { at += len }
        return String(decoding: bytes[at..<at + len], as: UTF8.self)
    }

    mutating func option<T>(_ read: (inout Reader) throws -> T) throws -> T? {
        switch try u8() {
        case 0: return nil
        case 1: return try read(&self)
        default: throw ProtocolError(description: "invalid option")
        }
    }

    mutating func rect() throws -> Rect {
        Rect(x: try f32(), y: try f32(), width: try f32(), height: try f32())
    }

    mutating func color() throws -> Color {
        Color(r: try u8(), g: try u8(), b: try u8(), a: try u8())
    }

    mutating func style() throws -> Style {
        let background = try option { try $0.color() }
        var borders: [BorderSide] = []
        for _ in 0..<4 {
            borders.append(BorderSide(width: try f32(), color: try color()))
        }
        var radii: [Float] = []
        for _ in 0..<4 { radii.append(try f32()) }
        var padding: [Float] = []
        for _ in 0..<4 { padding.append(try f32()) }
        return Style(
            background: background, borders: borders, radii: radii, padding: padding,
            opacity: try f32(), visible: try bool(), clip: try bool()
        )
    }

    mutating func enumValue<T: RawRepresentable>(_: T.Type, _ name: String) throws -> T where T.RawValue == UInt8 {
        guard let value = T(rawValue: try u8()) else {
            throw ProtocolError(description: "invalid \(name)")
        }
        return value
    }

    mutating func text() throws -> Text {
        let content = try str()
        var families: [String] = []
        for _ in 0..<(try len()) { families.append(try str()) }
        return Text(
            content: content,
            families: families,
            size: try f32(),
            weight: try int(),
            italic: try bool(),
            color: try color(),
            lineHeight: try option { try $0.f32() },
            align: try enumValue(TextAlign.self, "text align"),
            wrap: try enumValue(TextWrap.self, "text wrap"),
            underline: try bool(),
            strikethrough: try bool()
        )
    }

    mutating func control() throws -> Control {
        switch try u8() {
        case 0:
            return .button(enabled: try bool())
        case 1:
            return .link(href: try str())
        case 2:
            return .textField(
                kind: try enumValue(TextFieldKind.self, "text field kind"),
                value: try str(),
                placeholder: try option { try $0.str() },
                enabled: try bool(),
                text: try text()
            )
        case 3:
            return .checkbox(checked: try bool(), enabled: try bool())
        case 4:
            var options: [String] = []
            for _ in 0..<(try len()) { options.append(try str()) }
            return .select(
                options: options,
                selected: try option { try $0.int() },
                enabled: try bool(),
                text: try text()
            )
        default:
            throw ProtocolError(description: "invalid control")
        }
    }

    mutating func canvasOp() throws -> CanvasOp {
        let tag = try u8()
        switch tag {
        case 0: return .strokeWidth(try f32())
        case 1: return .strokeColor(try color())
        case 2, 3, 4:
            let (x1, y1, x2, y2) = (try f32(), try f32(), try f32(), try f32())
            switch tag {
            case 2: return .line(x1: x1, y1: y1, x2: x2, y2: y2)
            case 3: return .fillRect(x1: x1, y1: y1, x2: x2, y2: y2)
            default: return .clearRect(x1: x1, y1: y1, x2: x2, y2: y2)
            }
        default: throw ProtocolError(description: "invalid canvas op")
        }
    }

    mutating func data() throws -> NodeData {
        let style = try style()
        let content: Content
        switch try u8() {
        case 0: content = .none
        case 1: content = .text(try text())
        case 2:
            content = .image(
                source: try str(),
                fit: try enumValue(ImageFit.self, "image fit"),
                alt: try option { try $0.str() }
            )
        case 3: content = .control(try control())
        case 4: content = .canvas(try (0..<len()).map { _ in try canvasOp() })
        default: throw ProtocolError(description: "invalid content")
        }
        let scroll = try option {
            Scroll(x: try $0.bool(), y: try $0.bool(), contentWidth: try $0.f32(), contentHeight: try $0.f32())
        }
        return NodeData(style: style, content: content, scroll: scroll, interactive: try bool())
    }

    mutating func patch() throws -> Patch {
        switch try u8() {
        case 0:
            return .insert(
                id: try varint(), parent: try option { try $0.varint() }, index: try int(),
                rect: try rect(), data: try data()
            )
        case 1: return .remove(id: try varint())
        case 2: return .move(id: try varint(), parent: try option { try $0.varint() }, index: try int())
        case 3: return .update(id: try varint(), data: try data())
        case 4: return .setRect(id: try varint(), rect: try rect())
        case 5: return .setScroll(id: try varint(), x: try f32(), y: try f32())
        case 6: return .setBackground(try option { try $0.color() })
        case 7: return .setTitle(try option { try $0.str() })
        case 8: return .focus(try option { try $0.varint() })
        default: throw ProtocolError(description: "invalid patch")
        }
    }
}

private struct Writer {
    var bytes: [UInt8] = []

    mutating func header(_ kind: UInt8) {
        bytes.append(contentsOf: magic)
        u8(UInt8(NativeProtocol.version & 0xff))
        u8(UInt8(NativeProtocol.version >> 8))
        u8(kind)
    }

    mutating func u8(_ value: UInt8) {
        bytes.append(value)
    }

    mutating func bool(_ value: Bool) {
        u8(value ? 1 : 0)
    }

    mutating func varint(_ value: UInt64) {
        var rest = value
        while true {
            let byte = UInt8(rest & 0x7f)
            rest >>= 7
            if rest == 0 {
                u8(byte)
                return
            }
            u8(byte | 0x80)
        }
    }

    mutating func f32(_ value: Float) {
        let bits = value.bitPattern
        u8(UInt8(bits & 0xff))
        u8(UInt8((bits >> 8) & 0xff))
        u8(UInt8((bits >> 16) & 0xff))
        u8(UInt8(bits >> 24))
    }

    mutating func str(_ value: String) {
        let utf8 = Array(value.utf8)
        varint(UInt64(utf8.count))
        bytes.append(contentsOf: utf8)
    }

    mutating func modifiers(_ m: Modifiers) {
        u8((m.alt ? 1 : 0) | (m.ctrl ? 2 : 0) | (m.shift ? 4 : 0) | (m.command ? 8 : 0))
    }

    mutating func input(_ input: Input) {
        switch input {
        case let .resize(width, height, scale):
            u8(0); f32(width); f32(height); f32(scale)
        case let .pointer(gesture, phase, x, y, button, touch, modifiers):
            u8(1)
            varint(gesture)
            u8(phase.rawValue)
            f32(x)
            f32(y)
            u8(button.rawValue)
            bool(touch)
            self.modifiers(modifiers)
        case let .scrollTo(id, x, y):
            u8(2); varint(id); f32(x); f32(y)
        case let .key(key, code, pressed, repeating, modifiers):
            u8(3)
            str(key)
            if let code {
                u8(1); str(code)
            } else {
                u8(0)
            }
            bool(pressed)
            bool(repeating)
            self.modifiers(modifiers)
        case let .textChanged(id, value):
            u8(4); varint(id); str(value)
        case let .textCommitted(id):
            u8(5); varint(id)
        case let .toggled(id, checked):
            u8(6); varint(id); bool(checked)
        case let .selected(id, index):
            u8(7); varint(id); varint(UInt64(index))
        case let .activated(id):
            u8(8); varint(id)
        case let .focused(id):
            u8(9)
            if let id {
                u8(1); varint(id)
            } else {
                u8(0)
            }
        case .back:
            u8(10)
        case let .lifecycle(resumed):
            u8(11); u8(resumed ? 0 : 1)
        case .resetRequested:
            u8(12)
        case let .submit(id):
            u8(13); varint(id)
        case let .open(url):
            u8(14); str(url)
        }
    }
}
