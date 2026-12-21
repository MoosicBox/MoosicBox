#if canImport(UIKit)
import CoreText
import UIKit

#if canImport(HyperChadProtocol)
import HyperChadProtocol
#endif

/// How a node talks back to the session.
protocol NodeHost: AnyObject {
    func send(_ input: Input)
    func loadImage(_ source: String, into: @escaping (UIImage?) -> Void)
}

extension Rect {
    var cgRect: CGRect {
        CGRect(x: CGFloat(x), y: CGFloat(y), width: CGFloat(width), height: CGFloat(height))
    }
}

/// The scrolled content of a scroll container: as large as its children reach.
final class ScrollContent: UIView {
    override init(frame: CGRect) {
        super.init(frame: frame)
        clipsToBounds = false
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("not used")
    }
}

/// One protocol node: its style, its content and its children, positioned at
/// their protocol rects in points.
final class NodeView: UIView, UIScrollViewDelegate, UITextFieldDelegate, UITextViewDelegate {
    let nodeId: UInt64
    private weak var host: NodeHost?

    var rect = Rect(x: 0, y: 0, width: 0, height: 0) {
        didSet { frame = rect.cgRect }
    }

    private(set) var data: NodeData?

    /// Where this node's children live: itself, or its scrolled content.
    private(set) var children: UIView!

    private var scroller: UIScrollView?
    private var widget: UIView?
    private var binding = false
    private var image: UIImage?
    private var imageSource: String?
    private var textLines: (key: String, lines: [HyperChadText.Line])?
    private var options: [String] = []

    init(nodeId: UInt64, host: NodeHost) {
        self.nodeId = nodeId
        self.host = host
        super.init(frame: .zero)
        children = self
        isOpaque = false
        backgroundColor = .clear
        contentMode = .redraw
        clipsToBounds = false
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("not used")
    }

    /// Whether a tap here activates the node: interactive boxes, buttons and
    /// links, not form fields (which take their own touches).
    var activatable: Bool {
        guard let data else { return false }
        switch data.content {
        case .control(.button), .control(.link): return true
        case .control: return false
        default: return data.interactive
        }
    }

    func bind(_ next: NodeData) {
        let previous = data
        data = next
        binding = true
        defer { binding = false }
        bindStyle(next.style)
        bindScroll(next.scroll)
        bindContent(previous?.content, next.content)
        bindAccessibility(next)
        setNeedsDisplay()
        setNeedsLayout()
    }

    private func bindStyle(_ style: Style) {
        alpha = CGFloat(style.opacity)
        isHidden = !style.visible
        clipsToBounds = style.clip
    }

    private func bindAccessibility(_ data: NodeData) {
        switch data.content {
        case let .text(text):
            isAccessibilityElement = true
            accessibilityLabel = text.content
            accessibilityTraits = .staticText
        case let .image(_, _, alt):
            isAccessibilityElement = alt != nil
            accessibilityLabel = alt
            accessibilityTraits = .image
        case .control(.link):
            isAccessibilityElement = true
            accessibilityTraits = .link
        case let .control(.button(enabled)):
            isAccessibilityElement = true
            accessibilityTraits = enabled ? .button : [.button, .notEnabled]
        default:
            isAccessibilityElement = false
        }
    }

    /// An activation without a pointer: VoiceOver's double tap.
    override func accessibilityActivate() -> Bool {
        guard activatable else { return false }
        host?.send(.activated(id: nodeId))
        return true
    }

    // MARK: Scrolling

    private func bindScroll(_ scroll: Scroll?) {
        guard let scroll else {
            if let scroller, let content = children as? ScrollContent {
                for child in content.subviews { addSubview(child) }
                scroller.removeFromSuperview()
                self.scroller = nil
                children = self
            }
            return
        }
        let content = (children as? ScrollContent) ?? ScrollContent()
        if scroller == nil {
            let view = UIScrollView()
            view.delegate = self
            view.contentInsetAdjustmentBehavior = .never
            view.clipsToBounds = true
            // Move the children the node already has into the scrolled content.
            for child in subviews where child is NodeView {
                content.addSubview(child)
            }
            view.addSubview(content)
            insertSubview(view, at: 0)
            scroller = view
        }
        children = content
        let size = CGSize(width: CGFloat(scroll.contentWidth), height: CGFloat(scroll.contentHeight))
        content.frame = CGRect(origin: .zero, size: size)
        scroller?.contentSize = size
        scroller?.alwaysBounceVertical = scroll.y
        scroller?.alwaysBounceHorizontal = scroll.x && !scroll.y
        scroller?.showsHorizontalScrollIndicator = scroll.x
        scroller?.showsVerticalScrollIndicator = scroll.y
    }

    func scrollContent(to x: Float, _ y: Float) {
        binding = true
        defer { binding = false }
        scroller?.contentOffset = CGPoint(x: CGFloat(x), y: CGFloat(y))
    }

    func scrollViewDidScroll(_ scrollView: UIScrollView) {
        if binding { return }
        let offset = scrollView.contentOffset
        host?.send(.scrollTo(id: nodeId, x: Float(offset.x), y: Float(offset.y)))
    }

    // MARK: Content

    private func bindContent(_ previous: Content?, _ content: Content) {
        switch content {
        case let .image(source, _, _):
            setWidget(nil)
            if source != imageSource {
                imageSource = source
                image = nil
                host?.loadImage(source) { [weak self] loaded in
                    guard let self, self.imageSource == source else { return }
                    self.image = loaded
                    self.setNeedsDisplay()
                }
            }
        case let .control(control):
            imageSource = nil
            image = nil
            bindControl(previous, control)
        default:
            setWidget(nil)
            imageSource = nil
            image = nil
        }
    }

    private func setWidget(_ view: UIView?) {
        if widget === view { return }
        widget?.removeFromSuperview()
        widget = view
        if let view { insertSubview(view, at: 0) }
    }

    private func previousControl(_ previous: Content?) -> Control? {
        if case let .control(control) = previous { return control }
        return nil
    }

    private func bindControl(_ previous: Content?, _ control: Control) {
        switch control {
        case let .textField(kind, value, placeholder, enabled, text):
            bindTextField(previous, kind: kind, value: value, placeholder: placeholder, enabled: enabled, text: text)
        case let .checkbox(checked, enabled):
            let box = (widget as? UIButton) ?? makeCheckbox()
            box.isSelected = checked
            box.isEnabled = enabled
        case let .select(options, selected, enabled, text):
            let button = (widget as? UIButton) ?? makeSelect()
            self.options = options
            button.isEnabled = enabled
            let title = selected.flatMap { options.indices.contains($0) ? options[$0] : nil } ?? ""
            var configuration = UIButton.Configuration.plain()
            configuration.title = title
            configuration.contentInsets = .zero
            configuration.titleTextAttributesTransformer = UIConfigurationTextAttributesTransformer { attributes in
                var attributes = attributes
                attributes.font = HyperChadText.font(
                    families: text.families.joined(separator: ","), weight: text.weight,
                    italic: text.italic, size: CGFloat(text.size)
                )
                attributes.foregroundColor = text.color.uiColor
                return attributes
            }
            configuration.image = UIImage(systemName: "chevron.up.chevron.down")
            configuration.imagePlacement = .trailing
            configuration.imagePadding = 4
            button.configuration = configuration
            button.contentHorizontalAlignment = .fill
            button.menu = UIMenu(children: options.enumerated().map { index, option in
                UIAction(title: option, state: index == selected ? .on : .off) { [weak self] _ in
                    guard let self else { return }
                    self.host?.send(.selected(id: self.nodeId, index: index))
                }
            })
        case .button, .link:
            setWidget(nil)
        }
    }

    private func makeCheckbox() -> UIButton {
        let box = UIButton(type: .custom)
        box.setImage(UIImage(systemName: "square"), for: .normal)
        box.setImage(UIImage(systemName: "checkmark.square.fill"), for: .selected)
        box.addAction(UIAction { [weak self, weak box] _ in
            guard let self, let box else { return }
            box.isSelected.toggle()
            self.host?.send(.toggled(id: self.nodeId, checked: box.isSelected))
        }, for: .touchUpInside)
        setWidget(box)
        return box
    }

    private func makeSelect() -> UIButton {
        let button = UIButton(type: .system)
        button.showsMenuAsPrimaryAction = true
        setWidget(button)
        return button
    }

    private func bindTextField(
        _ previous: Content?, kind: TextFieldKind, value: String, placeholder: String?, enabled: Bool, text: Text
    ) {
        let font = HyperChadText.font(
            families: text.families.joined(separator: ","), weight: text.weight,
            italic: text.italic, size: CGFloat(text.size)
        )
        var before: String?
        if case let .textField(_, previousValue, _, _, _) = previousControl(previous) {
            before = previousValue
        }
        if kind == .multiline {
            let view = (widget as? UITextView) ?? {
                let view = UITextView()
                view.backgroundColor = .clear
                view.textContainerInset = .zero
                view.textContainer.lineFragmentPadding = 0
                view.delegate = self
                setWidget(view)
                return view
            }()
            view.font = font
            view.textColor = text.color.uiColor
            view.isEditable = enabled
            // The user's edits stand until the app itself changes the value.
            if (before == nil || before != value) && view.text != value { view.text = value }
            return
        }
        let field = (widget as? UITextField) ?? {
            let field = UITextField()
            field.borderStyle = .none
            field.delegate = self
            field.addAction(UIAction { [weak self, weak field] _ in
                guard let self, let field, !self.binding else { return }
                self.host?.send(.textChanged(id: self.nodeId, value: field.text ?? ""))
            }, for: .editingChanged)
            setWidget(field)
            return field
        }()
        field.font = font
        field.textColor = text.color.uiColor
        field.textAlignment = switch text.align {
        case .center: .center
        case .end: .right
        default: .natural
        }
        field.placeholder = placeholder
        field.isEnabled = enabled
        field.isSecureTextEntry = kind == .password
        field.keyboardType = switch kind {
        case .email: .emailAddress
        case .number: .decimalPad
        case .tel: .phonePad
        case .url: .URL
        case .search: .webSearch
        default: .default
        }
        field.autocapitalizationType = [.email, .url, .password].contains(kind) ? .none : .sentences
        field.autocorrectionType = [.email, .url, .password].contains(kind) ? .no : .default
        field.returnKeyType = kind == .search ? .search : .go
        if (before == nil || before != value) && field.text != value { field.text = value }
    }

    func focusField(_ focused: Bool) {
        guard let field = widget as? UITextField ?? widget as? UITextView else { return }
        if focused { field.becomeFirstResponder() } else { field.resignFirstResponder() }
    }

    func textFieldDidBeginEditing(_: UITextField) {
        host?.send(.focused(id: nodeId))
    }

    func textFieldDidEndEditing(_: UITextField) {
        host?.send(.focused(id: nil))
        host?.send(.textCommitted(id: nodeId))
    }

    func textFieldShouldReturn(_ field: UITextField) -> Bool {
        // Return submits the field's form, as Enter does in a browser.
        host?.send(.textCommitted(id: nodeId))
        host?.send(.submit(id: nodeId))
        field.resignFirstResponder()
        return true
    }

    func textViewDidBeginEditing(_: UITextView) {
        host?.send(.focused(id: nodeId))
    }

    func textViewDidChange(_ view: UITextView) {
        if !binding { host?.send(.textChanged(id: nodeId, value: view.text ?? "")) }
    }

    func textViewDidEndEditing(_: UITextView) {
        host?.send(.focused(id: nil))
        host?.send(.textCommitted(id: nodeId))
    }

    // MARK: Layout and drawing

    override func layoutSubviews() {
        super.layoutSubviews()
        guard let style = data?.style else { return }
        // A control's content sits inside the borders and padding.
        let inset = (0..<4).map { CGFloat(style.borders[$0].width + style.padding[$0]) }
        widget?.frame = bounds.inset(by: UIEdgeInsets(top: inset[0], left: inset[3], bottom: inset[2], right: inset[1]))
        scroller?.frame = bounds
        if style.clip && style.radii.contains(where: { $0 > 0 }) {
            let mask = (layer.mask as? CAShapeLayer) ?? CAShapeLayer()
            mask.path = roundedPath(bounds, style.radii).cgPath
            layer.mask = mask
        } else {
            layer.mask = nil
        }
    }

    private func roundedPath(_ rect: CGRect, _ radii: [Float]) -> UIBezierPath {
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

    override func draw(_: CGRect) {
        guard let data, let context = UIGraphicsGetCurrentContext() else { return }
        let style = data.style
        let rounded = style.radii.contains { $0 > 0 }
        // A rounded box clips its background and borders to its outer shape, so
        // borders of any widths and colors follow the corners.
        context.saveGState()
        if rounded {
            roundedPath(bounds, style.radii).addClip()
        }
        if let background = style.background {
            context.setFillColor(background.uiColor.cgColor)
            context.fill(bounds)
        }
        drawBorders(context, style)
        context.restoreGState()
        switch data.content {
        case let .text(text): drawText(context, text)
        case let .image(_, fit, _): drawImage(fit)
        default: break
        }
    }

    private func drawBorders(_ context: CGContext, _ style: Style) {
        let sides = style.borders
        let (w, h) = (bounds.width, bounds.height)
        let (top, right, bottom, left) = (
            CGFloat(sides[0].width), CGFloat(sides[1].width), CGFloat(sides[2].width), CGFloat(sides[3].width)
        )
        if top > 0 { context.setFillColor(sides[0].color.uiColor.cgColor); context.fill(CGRect(x: 0, y: 0, width: w, height: top)) }
        if right > 0 { context.setFillColor(sides[1].color.uiColor.cgColor); context.fill(CGRect(x: w - right, y: 0, width: right, height: h)) }
        if bottom > 0 { context.setFillColor(sides[2].color.uiColor.cgColor); context.fill(CGRect(x: 0, y: h - bottom, width: w, height: bottom)) }
        if left > 0 { context.setFillColor(sides[3].color.uiColor.cgColor); context.fill(CGRect(x: 0, y: 0, width: left, height: h)) }
    }

    private func drawText(_ context: CGContext, _ text: Text) {
        let width = bounds.width
        let key = "\(text.content)|\(text.families)|\(text.weight)|\(text.italic)|\(text.size)|\(text.wrap)|\(text.underline)|\(text.strikethrough)|\(text.color)|\(width)"
        let lines: [HyperChadText.Line]
        if let cached = textLines, cached.key == key {
            lines = cached.lines
        } else {
            // Rust measured these lines at this width; a hair of slack keeps a
            // line that exactly fits from breaking on rounding.
            let wrapWidth: CGFloat = text.wrap == .wrap ? width + 0.5 : .infinity
            var laidOut = HyperChadText.lines(
                text.content, attributes: HyperChadText.attributes(text), width: wrapWidth, preserve: true
            )
            if text.wrap == .ellipsis, let first = laidOut.first, first.width > width {
                let ellipsis = CTLineCreateWithAttributedString(
                    NSAttributedString(string: "…", attributes: HyperChadText.attributes(text))
                )
                if let truncated = CTLineCreateTruncatedLine(first.line, Double(width), .end, ellipsis) {
                    laidOut = [HyperChadText.Line(line: truncated, width: width, ascent: first.ascent, height: first.height)]
                }
            }
            lines = laidOut
            textLines = (key, lines)

        }
        context.saveGState()
        if text.wrap != .wrap { context.clip(to: bounds) }
        // Core Text draws upward; UIKit's context points down.
        context.textMatrix = CGAffineTransform(scaleX: 1, y: -1)
        var top: CGFloat = 0
        for line in lines {
            let x: CGFloat = switch text.align {
            case .center: (width - line.width) / 2
            case .end: width - line.width
            default: 0
            }
            context.textPosition = CGPoint(x: x, y: top + line.ascent)
            CTLineDraw(line.line, context)
            top += line.height
        }
        context.restoreGState()
    }

    private func drawImage(_ fit: ImageFit) {
        guard let image else { return }
        let (w, h) = (bounds.width, bounds.height)
        let (iw, ih) = (image.size.width, image.size.height)
        guard iw > 0, ih > 0 else { return }
        let target: CGRect
        switch fit {
        case .fill:
            target = bounds
        case .contain, .cover:
            let scale = fit == .contain ? min(w / iw, h / ih) : max(w / iw, h / ih)
            target = CGRect(x: (w - iw * scale) / 2, y: (h - ih * scale) / 2, width: iw * scale, height: ih * scale)
        case .none:
            target = CGRect(x: (w - iw) / 2, y: (h - ih) / 2, width: iw, height: ih)
        }
        UIGraphicsGetCurrentContext()?.saveGState()
        UIRectClip(bounds)
        image.draw(in: target)
        UIGraphicsGetCurrentContext()?.restoreGState()
    }

    /// Loads web images off the main thread, caching decoded images.
    static let images = NSCache<NSString, UIImage>()

    static func loadWebImage(_ source: String, into: @escaping (UIImage?) -> Void) {
        if let image = images.object(forKey: source as NSString) { return into(image) }
        guard let url = URL(string: source) else { return into(nil) }
        URLSession.shared.dataTask(with: url) { data, _, _ in
            let image = data.flatMap(UIImage.init(data:))
            if let image { images.setObject(image, forKey: source as NSString) }
            DispatchQueue.main.async { into(image) }
        }.resume()
    }
}
#endif
