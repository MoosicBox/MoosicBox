import Foundation

/// A node as a toolkit holds it: where it is, what it shows, its children.
public struct SceneNode: Equatable {
    public var parent: UInt64?
    public var children: [UInt64]
    public var rect: Rect
    public var data: NodeData
    /// The content offset the app last scrolled it to.
    public var scroll: (x: Float, y: Float)

    public static func == (lhs: SceneNode, rhs: SceneNode) -> Bool {
        lhs.parent == rhs.parent && lhs.children == rhs.children && lhs.rect == rhs.rect
            && lhs.data == rhs.data && lhs.scroll == rhs.scroll
    }
}

/// The scene model, by a name that doesn't clash with SwiftUI's `Scene`.
public typealias HCScene = Scene

/// Why a frame could not be applied.
public enum SceneError: Error, Equatable {
    case base(current: UInt64, base: UInt64)
    case unknown(UInt64)
    case duplicate(UInt64)
    case index(id: UInt64, index: Int)
    case cycle(UInt64)
}

/// The tree a toolkit shows, kept up to date by frames: the Swift twin of the
/// Rust reference `hyperchad_renderer_native_protocol::scene::Scene`. A
/// declarative toolkit (SwiftUI) renders from it; the parity corpus checks
/// that it reaches the same `dump` as the reference for the same frames.
public struct Scene: Equatable {
    public private(set) var revision: UInt64 = 0
    public private(set) var roots: [UInt64] = []
    public private(set) var nodes: [UInt64: SceneNode] = [:]
    public private(set) var background: Color?
    public private(set) var title: String?
    public private(set) var focus: UInt64?

    public init() {}

    /// Applies `frame`, all of it or none of it.
    public mutating func apply(_ frame: Frame) throws {
        if !frame.reset && frame.base != revision {
            throw SceneError.base(current: revision, base: frame.base)
        }
        var next = frame.reset ? Scene() : self
        for patch in frame.patches {
            try next.patch(patch)
        }
        next.revision = frame.revision
        self = next
    }

    private mutating func withSiblings<T>(_ parent: UInt64?, _ body: (inout [UInt64]) throws -> T) throws -> T {
        guard let parent else { return try body(&roots) }
        guard nodes[parent] != nil else { throw SceneError.unknown(parent) }
        return try body(&nodes[parent]!.children)
    }

    private mutating func place(_ id: UInt64, _ parent: UInt64?, _ index: Int) throws {
        try withSiblings(parent) { siblings in
            guard index >= 0, index <= siblings.count else { throw SceneError.index(id: id, index: index) }
            siblings.insert(id, at: index)
        }
    }

    private mutating func detach(_ id: UInt64) throws {
        guard let node = nodes[id] else { throw SceneError.unknown(id) }
        try withSiblings(node.parent) { $0.removeAll { $0 == id } }
    }

    private mutating func removeSubtree(_ id: UInt64) {
        guard let node = nodes.removeValue(forKey: id) else { return }
        if focus == id { focus = nil }
        for child in node.children { removeSubtree(child) }
    }

    private mutating func patch(_ patch: Patch) throws {
        switch patch {
        case let .insert(id, parent, index, rect, data):
            if nodes[id] != nil { throw SceneError.duplicate(id) }
            try place(id, parent, index)
            nodes[id] = SceneNode(parent: parent, children: [], rect: rect, data: data, scroll: (0, 0))
        case let .remove(id):
            try detach(id)
            removeSubtree(id)
        case let .move(id, parent, index):
            guard nodes[id] != nil else { throw SceneError.unknown(id) }
            var ancestor = parent
            while let current = ancestor {
                if current == id { throw SceneError.cycle(id) }
                guard let node = nodes[current] else { throw SceneError.unknown(current) }
                ancestor = node.parent
            }
            try detach(id)
            try place(id, parent, index)
            nodes[id]!.parent = parent
        case let .update(id, data):
            guard nodes[id] != nil else { throw SceneError.unknown(id) }
            nodes[id]!.data = data
        case let .setRect(id, rect):
            guard nodes[id] != nil else { throw SceneError.unknown(id) }
            nodes[id]!.rect = rect
        case let .setScroll(id, x, y):
            guard nodes[id] != nil else { throw SceneError.unknown(id) }
            nodes[id]!.scroll = (x, y)
        case let .setBackground(color):
            background = color
        case let .setTitle(title):
            self.title = title
        case let .focus(id):
            if let id, nodes[id] == nil { throw SceneError.unknown(id) }
            focus = id
        }
    }

    /// A node's rect in window coordinates: its own rect offset by its
    /// ancestors' positions and scroll offsets.
    public func windowRect(_ id: UInt64) -> Rect? {
        guard let node = nodes[id] else { return nil }
        var rect = node.rect
        var parent = node.parent
        while let ancestor = parent.flatMap({ nodes[$0] }) {
            rect.x += ancestor.rect.x - ancestor.scroll.x
            rect.y += ancestor.rect.y - ancestor.scroll.y
            parent = ancestor.parent
        }
        return rect
    }

    /// The visible nodes containing a window point, from the topmost (the last
    /// painted, deepest) down to its root.
    public func nodes(atX x: Float, y: Float) -> [UInt64] {
        func visit(_ id: UInt64) -> [UInt64]? {
            guard let node = nodes[id], node.data.style.visible, let rect = windowRect(id),
                  x >= rect.x, y >= rect.y, x < rect.x + rect.width, y < rect.y + rect.height
            else { return nil }
            for child in node.children.reversed() {
                if let path = visit(child) { return path + [id] }
            }
            return [id]
        }
        for root in roots.reversed() {
            if let path = visit(root) { return path }
        }
        return []
    }

    /// The canonical text form the Rust reference scene's `dump` writes, line
    /// for line (see its documentation).
    public func dump() -> String {
        var out = "revision \(revision)\n"
        out += "background \(background.map(Self.color) ?? "-")\n"
        out += "title \(title.map(Self.quote) ?? "-")\n"
        out += "focus \(focus.map(String.init) ?? "-")\n"
        for root in roots { dumpNode(root, depth: 0, into: &out) }
        return out
    }

    private static func float(_ value: Float) -> String {
        let hex = String(value.bitPattern, radix: 16)
        return String(repeating: "0", count: max(0, 8 - hex.count)) + hex
    }

    private static func color(_ color: Color) -> String {
        [color.r, color.g, color.b, color.a].map { byte in
            let hex = String(byte, radix: 16)
            return hex.count == 1 ? "0" + hex : hex
        }.joined()
    }

    private static func quote(_ text: String) -> String {
        var quoted = "\""
        for character in text {
            switch character {
            case "\\": quoted += "\\\\"
            case "\"": quoted += "\\\""
            case "\n": quoted += "\\n"
            default: quoted.append(character)
            }
        }
        return quoted + "\""
    }

    private static func content(_ content: Content) -> String {
        switch content {
        case .none:
            return "none"
        case let .text(text):
            return "text \(quote(text.content)) \(float(text.size)) \(text.weight) \(color(text.color))"
        case let .image(source, _, _):
            return "image \(quote(source))"
        case let .canvas(ops):
            return "canvas \(ops.count)"
        case let .control(.button(enabled)):
            return "button \(enabled)"
        case let .control(.link(href)):
            return "link \(quote(href))"
        case let .control(.textField(kind, value, _, _, _)):
            return "field \(kind.rawValue) \(quote(value))"
        case let .control(.checkbox(checked, _)):
            return "checkbox \(checked)"
        case let .control(.select(options, selected, _, _)):
            return (["select \(selected.map(String.init) ?? "-")"] + options.map(quote)).joined(separator: " ")
        }
    }

    private func dumpNode(_ id: UInt64, depth: Int, into out: inout String) {
        guard let node = nodes[id] else { return }
        let style = node.data.style
        let rect = node.rect
        out += String(repeating: " ", count: depth * 2)
        out += "node \(id) rect \(Self.float(rect.x)) \(Self.float(rect.y)) \(Self.float(rect.width)) \(Self.float(rect.height))"
        out += " scroll \(Self.float(node.scroll.x)) \(Self.float(node.scroll.y))"
        if let background = style.background { out += " bg \(Self.color(background))" }
        if abs(style.opacity - 1) > Float.ulpOfOne { out += " opacity \(Self.float(style.opacity))" }
        if !style.visible { out += " hidden" }
        if style.clip { out += " clip" }
        if node.data.interactive { out += " interactive" }
        if let scroll = node.data.scroll {
            let axes = switch (scroll.x, scroll.y) {
            case (true, true): "xy"
            case (true, false): "x"
            case (false, true): "y"
            case (false, false): "-"
            }
            out += " scrolls \(axes) \(Self.float(scroll.contentWidth)) \(Self.float(scroll.contentHeight))"
        }
        out += " \(Self.content(node.data.content))\n"
        for child in node.children { dumpNode(child, depth: depth + 1, into: &out) }
    }
}

extension NativeProtocol {
    /// The frames of a parity corpus file: each a little-endian `u32` length
    /// and its bytes.
    public static func decodeFrames(_ bytes: [UInt8]) throws -> [Frame] {
        var frames: [Frame] = []
        var at = 0
        while at < bytes.count {
            guard at + 4 <= bytes.count else { throw ProtocolError(description: "corpus ended early") }
            let len = Int(bytes[at]) | Int(bytes[at + 1]) << 8 | Int(bytes[at + 2]) << 16 | Int(bytes[at + 3]) << 24
            at += 4
            guard at + len <= bytes.count else { throw ProtocolError(description: "corpus ended early") }
            frames.append(try decodeFrame(Array(bytes[at..<at + len])))
            at += len
        }
        return frames
    }
}
