#if canImport(UIKit)
import SwiftUI
import UIKit

#if canImport(HyperChadProtocol)
import HyperChadProtocol
#endif
#if canImport(HyperChadUIKit)
import HyperChadUIKit
#endif

/// The app's scene as SwiftUI state: the frames of a ``HyperChadSession``
/// keep it up to date.
@MainActor
public final class HyperChadModel: ObservableObject, HyperChadAutomatable {
    /// The running app.
    public let session: HyperChadSession
    @Published public private(set) var scene = HCScene()
    @Published public private(set) var canGoBack = false
    /// A text field automation or the app asked to focus.
    @Published var focusRequest: UInt64?
    /// The text field with the keyboard focus.
    var focusedField: UInt64?
    private var size: CGSize?
    /// Taps automation made on checkboxes, which their views turn into toggles.
    @Published var checkboxTaps: [UInt64: Int] = [:]
    private var automationTokens: [Int32] = []

    public init(session: HyperChadSession = HyperChadSession()) {
        self.session = session
        session.onFrame = { [weak self] frame in self?.apply(frame) }
        session.onCanGoBackChanged = { [weak self] can in self?.canGoBack = can }
    }

    private func apply(_ frame: Frame) {
        do {
            try scene.apply(frame)
            if let focus = scene.focus { focusRequest = focus }
        } catch {
            NSLog("HyperChad: %@: resetting", "\(error)")
            session.send(.resetRequested)
        }
    }

    func start() {
        session.start()
        if let size { resize(size) }
    }

    func resize(_ size: CGSize) {
        self.size = size
        guard size.width > 0 else { return }
        session.send(.resize(width: Float(size.width), height: Float(size.height), scale: Float(UIScreen.main.scale)))
    }

    /// Goes back a page and returns true, or returns false on the first page.
    @discardableResult
    public func back() -> Bool {
        session.back()
    }

    /// Taps `point` as a finger would: the topmost node there that takes taps
    /// gets it. For tests and automation.
    public func simulateTap(at point: CGPoint) {
        for id in scene.nodes(atX: Float(point.x), y: Float(point.y)) {
            guard let data = scene.nodes[id]?.data else { continue }
            switch data.content {
            case .control(.textField):
                focusRequest = id
                return
            case .control(.checkbox):
                checkboxTaps[id, default: 0] += 1
                return
            case .control(.select):
                return
            default:
                if Self.activatable(data) {
                    session.send(.activated(id: id))
                    return
                }
            }
        }
    }

    /// Presses return in the focused field, as its keyboard's Go key does.
    public func simulateReturn() {
        guard let id = focusedField else { return }
        session.send(.textCommitted(id: id))
        session.send(.submit(id: id))
    }

    /// See ``HyperChadAutomation/listen(_:driving:)``.
    public func listenForAutomation(_ name: String) {
        automationTokens = HyperChadAutomation.listen(name, driving: self)
    }

    static func activatable(_ data: NodeData) -> Bool {
        switch data.content {
        case .control(.button), .control(.link): true
        case .control: false
        default: data.interactive
        }
    }
}

/// A HyperChad app shown with SwiftUI: the SwiftUI toolkit.
///
/// The app's static library must be linked. The view starts the app when it
/// appears, keeps its scene as state and composes one view per node, drawing
/// text with the same Core Text lines Rust measured. A swipe from the leading
/// edge goes back a page.
public struct HyperChadSwiftUIView: View {
    @ObservedObject private var model: HyperChadModel
    private let onTitle: (String?) -> Void

    public init(model: HyperChadModel, onTitle: @escaping (String?) -> Void = { _ in }) {
        self.model = model
        self.onTitle = onTitle
    }

    public var body: some View {
        let background = model.scene.background
        GeometryReader { geometry in
            ZStack(alignment: .topLeading) {
                ForEach(model.scene.roots, id: \.self) { id in
                    NodeBox(id: id, model: model)
                }
            }
            .frame(width: geometry.size.width, height: geometry.size.height, alignment: .topLeading)
            .onAppear {
                model.resize(geometry.size)
                model.start()
            }
            .onChange(of: geometry.size) { model.resize($0) }
        }
        .background((background?.swiftUI ?? SwiftUI.Color(uiColor: .systemBackground)).ignoresSafeArea())
        .overlay(alignment: .leading) {
            // A swipe from the leading edge goes back, as in a navigation stack.
            SwiftUI.Color.clear
                .frame(width: 16)
                .contentShape(Rectangle())
                .gesture(DragGesture(minimumDistance: 20).onEnded { drag in
                    if drag.translation.width > 60 { model.back() }
                })
                .allowsHitTesting(model.canGoBack)
        }
        .preferredColorScheme(HyperChadSession.isDark(background).map { $0 ? .dark : .light })
        .onChange(of: model.scene.title) { onTitle($0) }
    }
}

extension HCColor {
    var swiftUI: SwiftUI.Color {
        SwiftUI.Color(
            .sRGB,
            red: Double(r) / 255,
            green: Double(g) / 255,
            blue: Double(b) / 255,
            opacity: Double(a) / 255
        )
    }
}

/// One node: its box, its content and its children, at its rect.
struct NodeBox: View {
    let id: UInt64
    @ObservedObject var model: HyperChadModel

    var body: some View {
        if let node = model.scene.nodes[id] {
            let style = node.data.style
            let rect = node.rect
            let width = CGFloat(rect.width)
            let height = CGFloat(rect.height)
            let shape = RadiiShape(radii: style.radii)
            ZStack(alignment: .topLeading) {
                Canvas { context, size in
                    drawBox(&context, size: size, style: style)
                }
                content(node)
                if node.data.scroll != nil {
                    ScrollBox(id: id, model: model)
                } else {
                    ForEach(node.children, id: \.self) { child in
                        AnyView(NodeBox(id: child, model: model))
                    }
                }
            }
            .frame(width: width, height: height, alignment: .topLeading)
            .clipShape(style.clip ? AnyShape(shape) : AnyShape(Rectangle().inset(by: -100_000)))
            .opacity(style.visible ? Double(style.opacity) : 0)
            .contentShape(Rectangle())
            .onTapGesture {
                if style.visible, HyperChadModel.activatable(node.data) {
                    model.session.send(.activated(id: id))
                }
            }
            .allowsHitTesting(style.visible)
            .offset(x: CGFloat(rect.x), y: CGFloat(rect.y))
        }
    }

    @ViewBuilder
    private func content(_ node: SceneNode) -> some View {
        switch node.data.content {
        case let .text(text):
            Canvas { context, size in
                let lines = HyperChadText.nodeLines(text, width: size.width)
                context.withCGContext { cg in
                    HyperChadText.draw(lines, text, in: CGRect(origin: .zero, size: size), context: cg)
                }
            }
        case let .image(source, fit, _):
            if let url = URL(string: source), source.hasPrefix("http") {
                AsyncImage(url: url) { image in
                    switch fit {
                    case .fill: image.resizable()
                    case .contain: image.resizable().aspectRatio(contentMode: .fit)
                    case .cover: image.resizable().aspectRatio(contentMode: .fill)
                    case .none: image
                    }
                } placeholder: {
                    SwiftUI.Color.clear
                }
                .clipped()
            } else {
                AppImage(source: source, fit: fit, size: CGSize(width: CGFloat(node.rect.width), height: CGFloat(node.rect.height)), session: model.session)
            }
        case let .control(control):
            ControlBox(id: id, control: control, style: node.data.style, model: model)
        case let .canvas(ops):
            Canvas { context, size in
                context.withCGContext { cg in
                    HyperChadCanvas.draw(ops, in: cg, bounds: CGRect(origin: .zero, size: size))
                }
            }
        case .none:
            EmptyView()
        }
    }

    /// Background and borders, clipped to the box's rounded corners so borders
    /// follow them.
    private func drawBox(_ context: inout GraphicsContext, size: CGSize, style: Style) {
        let rect = CGRect(origin: .zero, size: size)
        if style.radii.contains(where: { $0 > 0 }) {
            context.clip(to: Path(HyperChadText.roundedPath(rect, style.radii).cgPath))
        }
        if let background = style.background {
            context.fill(Path(rect), with: .color(background.swiftUI))
        }
        let sides = style.borders
        let (w, h) = (size.width, size.height)
        let (top, right, bottom, left) = (
            CGFloat(sides[0].width), CGFloat(sides[1].width), CGFloat(sides[2].width), CGFloat(sides[3].width)
        )
        if top > 0 { context.fill(Path(CGRect(x: 0, y: 0, width: w, height: top)), with: .color(sides[0].color.swiftUI)) }
        if right > 0 { context.fill(Path(CGRect(x: w - right, y: 0, width: right, height: h)), with: .color(sides[1].color.swiftUI)) }
        if bottom > 0 { context.fill(Path(CGRect(x: 0, y: h - bottom, width: w, height: bottom)), with: .color(sides[2].color.swiftUI)) }
        if left > 0 { context.fill(Path(CGRect(x: 0, y: 0, width: left, height: h)), with: .color(sides[3].color.swiftUI)) }
    }
}

/// A rectangle with each corner rounded by its own radius.
/// One of the app's own images, built into it, drawn at the box's size.
struct AppImage: View {
    let source: String
    let fit: ImageFit
    let size: CGSize
    let session: HyperChadSession
    @State private var image: UIImage?

    var body: some View {
        Group {
            if let image {
                let view = Image(uiImage: image)
                switch fit {
                case .fill: view.resizable()
                case .contain: view.resizable().aspectRatio(contentMode: .fit)
                case .cover: view.resizable().aspectRatio(contentMode: .fill)
                case .none: view
                }
            } else {
                SwiftUI.Color.clear
            }
        }
        .clipped()
        .task(id: "\(source)@\(size.width)x\(size.height)") {
            let scale = UIScreen.main.scale
            session.loadImage(
                source,
                width: Int((size.width * scale).rounded(.up)),
                height: Int((size.height * scale).rounded(.up))
            ) { image = $0 }
        }
    }
}

struct RadiiShape: Shape {
    let radii: [Float]

    func path(in rect: CGRect) -> Path {
        Path(HyperChadText.roundedPath(rect, radii).cgPath)
    }
}

private struct ScrollOffset: PreferenceKey {
    static var defaultValue: CGPoint = .zero
    static func reduce(value: inout CGPoint, nextValue: () -> CGPoint) {
        value = nextValue()
    }
}

/// A scroll container's scrolled content.
struct ScrollBox: View {
    let id: UInt64
    @ObservedObject var model: HyperChadModel

    var body: some View {
        if let node = model.scene.nodes[id], let scroll = node.data.scroll {
            let horizontal = scroll.x && !scroll.y
            let space = "hyperchad-scroll-\(id)"
            ScrollViewReader { proxy in
                ScrollView(horizontal ? .horizontal : .vertical) {
                    ZStack(alignment: .topLeading) {
                        // Where the app scrolled it (say, into view).
                        SwiftUI.Color.clear
                            .frame(width: 1, height: 1)
                            .padding(.leading, CGFloat(node.scroll.x))
                            .padding(.top, CGFloat(node.scroll.y))
                            .id(space)
                        ForEach(node.children, id: \.self) { child in
                            AnyView(NodeBox(id: child, model: model))
                        }
                    }
                    .frame(
                        width: CGFloat(scroll.contentWidth),
                        height: CGFloat(scroll.contentHeight),
                        alignment: .topLeading
                    )
                    .background(GeometryReader { geometry in
                        SwiftUI.Color.clear.preference(
                            key: ScrollOffset.self,
                            value: geometry.frame(in: .named(space)).origin
                        )
                    })
                }
                .coordinateSpace(name: space)
                .onPreferenceChange(ScrollOffset.self) { origin in
                    // The user scrolled it.
                    model.session.send(.scrollTo(id: id, x: Float(-origin.x), y: Float(-origin.y)))
                }
                .onChange(of: node.scroll.y + node.scroll.x) { _ in
                    proxy.scrollTo(space, anchor: .topLeading)
                }
            }
        }
    }
}

/// A form control's native SwiftUI view, inside the box's borders and padding.
struct ControlBox: View {
    let id: UInt64
    let control: Control
    let style: Style
    @ObservedObject var model: HyperChadModel

    var body: some View {
        let inset = EdgeInsets(
            top: CGFloat(style.borders[0].width + style.padding[0]),
            leading: CGFloat(style.borders[3].width + style.padding[3]),
            bottom: CGFloat(style.borders[2].width + style.padding[2]),
            trailing: CGFloat(style.borders[1].width + style.padding[1])
        )
        Group {
            switch control {
            case let .textField(kind, value, placeholder, enabled, text):
                FieldBox(
                    id: id, kind: kind, value: value, placeholder: placeholder ?? "",
                    enabled: enabled, text: text, model: model
                )
            case let .checkbox(checked, enabled):
                CheckBox(id: id, checked: checked, enabled: enabled, model: model)
            case let .select(options, selected, enabled, text):
                Menu {
                    ForEach(Array(options.enumerated()), id: \.offset) { index, option in
                        Button(option) { model.session.send(.selected(id: id, index: index)) }
                    }
                } label: {
                    SwiftUI.Text(selected.flatMap { options.indices.contains($0) ? options[$0] : nil } ?? "")
                        .font(SwiftUI.Font(HyperChadText.font(
                            families: text.families.joined(separator: ","), weight: text.weight,
                            italic: text.italic, size: CGFloat(text.size)
                        ) as CTFont))
                        .foregroundColor(text.color.swiftUI)
                        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .leading)
                }
                .disabled(!enabled)
            case .button, .link:
                EmptyView()
            }
        }
        .padding(inset)
    }
}

/// A checkbox: the user's toggles stand until the app itself changes it.
struct CheckBox: View {
    let id: UInt64
    let checked: Bool
    let enabled: Bool
    @ObservedObject var model: HyperChadModel
    @State private var on = false

    var body: some View {
        Toggle("", isOn: $on)
            .toggleStyle(CheckboxStyle())
            .disabled(!enabled)
            .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .leading)
            .onAppear { on = checked }
            .onChange(of: checked) { on = $0 }
            .onChange(of: on) { now in
                if now != checked { model.session.send(.toggled(id: id, checked: now)) }
            }
            .onChange(of: model.checkboxTaps[id]) { _ in on.toggle() }
    }
}

/// A checkbox, as the web and the UIKit toolkit show one.
struct CheckboxStyle: ToggleStyle {
    func makeBody(configuration: Configuration) -> some View {
        Button {
            configuration.isOn.toggle()
        } label: {
            Image(systemName: configuration.isOn ? "checkmark.square.fill" : "square")
                .resizable()
                .scaledToFit()
        }
        .buttonStyle(.plain)
        .foregroundColor(.accentColor)
    }
}

/// A text field: the user's edits stand until the app itself changes the value.
struct FieldBox: View {
    let id: UInt64
    let kind: TextFieldKind
    let value: String
    let placeholder: String
    let enabled: Bool
    let text: HCText
    @ObservedObject var model: HyperChadModel
    @State private var edited = ""
    @FocusState private var focused: Bool

    private var keyboard: UIKeyboardType {
        switch kind {
        case .email: .emailAddress
        case .number: .decimalPad
        case .tel: .phonePad
        case .url: .URL
        case .search: .webSearch
        default: .default
        }
    }

    var body: some View {
        let font = SwiftUI.Font(HyperChadText.font(
            families: text.families.joined(separator: ","), weight: text.weight,
            italic: text.italic, size: CGFloat(text.size)
        ) as CTFont)
        Group {
            if kind == .password {
                SecureField(placeholder, text: $edited)
            } else if kind == .multiline {
                TextEditor(text: $edited)
            } else {
                TextField(placeholder, text: $edited)
            }
        }
        .font(font)
        .foregroundColor(text.color.swiftUI)
        .textFieldStyle(.plain)
        .keyboardType(keyboard)
        .textInputAutocapitalization([.email, .url, .password].contains(kind) ? .never : .sentences)
        .autocorrectionDisabled([.email, .url, .password].contains(kind))
        .submitLabel(kind == .search ? .search : .go)
        .disabled(!enabled)
        .focused($focused)
        .frame(maxWidth: .infinity, maxHeight: .infinity, alignment: .leading)
        .onAppear { edited = value }
        .onChange(of: value) { edited = $0 }
        .onChange(of: edited) { next in
            if next != value { model.session.send(.textChanged(id: id, value: next)) }
        }
        .onChange(of: focused) { now in
            model.focusedField = now ? id : (model.focusedField == id ? nil : model.focusedField)
            if now {
                model.session.send(.focused(id: id))
            } else {
                model.session.send(.focused(id: nil))
                model.session.send(.textCommitted(id: id))
            }
        }
        .onChange(of: model.focusRequest) { request in
            if request == id { focused = true }
        }
        // Return submits the field's form, as Enter does in a browser.
        .onSubmit {
            model.session.send(.textCommitted(id: id))
            model.session.send(.submit(id: id))
        }
    }
}
#endif
