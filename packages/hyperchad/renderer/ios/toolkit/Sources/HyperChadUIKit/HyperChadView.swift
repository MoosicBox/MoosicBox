#if canImport(UIKit)
import UIKit
import UIKit.UIGestureRecognizerSubclass

#if canImport(CHyperChad)
import CHyperChad
#endif
#if canImport(HyperChadProtocol)
import HyperChadProtocol
#endif

/// A HyperChad app shown with UIKit views.
///
/// Link the app's Rust static library (it exports `hyperchad.h` with
/// `hyperchad_renderer_ios::export_app!`), add this view to a view controller and
/// call ``start()``; call ``stop()`` when it goes away.
///
/// The app runs in a ``HyperChadSession``; this view applies its frames to one
/// `UIView` per node.
public final class HyperChadView: UIView, NodeHost {
    /// The running app.
    public let session = HyperChadSession()
    private var nodes: [UInt64: NodeView] = [:]
    private var revision: UInt64 = 0
    private var gesture: UInt64 = 0
    private var pressStart: CGPoint?
    private var pressCancelled = false
    private var sentSize: CGSize?
    private var keyboardInset: CGFloat = 0
    /// Where root nodes live: the view minus the safe area and the keyboard.
    private let root = UIView()
    /// Registrations ``listenForAutomation(_:)`` keeps.
    var automationTokens: [Int32] = []

    /// Called when the app names a window title.
    public var onTitle: ((String?) -> Void)?

    /// Called for a custom action the app's host handles.
    public var onAction: ((String) -> Void)? {
        get { session.onAction }
        set { session.onAction = newValue }
    }

    /// Whether the app has a page to go back to.
    public var canGoBack: Bool { session.canGoBack }

    /// Called when ``canGoBack`` changes.
    public var onCanGoBackChanged: ((Bool) -> Void)? {
        get { session.onCanGoBackChanged }
        set { session.onCanGoBackChanged = newValue }
    }

    /// Whether a swipe from the leading edge goes back a page, as in a
    /// navigation controller.
    public var backGestureEnabled = true

    /// Whether the window's color (the app's, or its page's) is dark, so light
    /// status bar content reads on it; `nil` when it shows the system's own.
    public private(set) var hasDarkBackground: Bool?

    /// Called when ``hasDarkBackground`` changes.
    public var onBackgroundChanged: (() -> Void)?

    override public init(frame: CGRect) {
        super.init(frame: frame)
        backgroundColor = .systemBackground
        session.onFrame = { [weak self] frame in self?.apply(frame) }
        root.clipsToBounds = false
        addSubview(root)
        let touches = TouchObserver { [weak self] touch, phase in self?.touch(touch.location(in: self?.root), phase, direct: touch.type == .direct) }
        addGestureRecognizer(touches)
        let edge = UIScreenEdgePanGestureRecognizer(target: self, action: #selector(edgeSwipe(_:)))
        edge.edges = .left
        addGestureRecognizer(edge)
        let center = NotificationCenter.default
        center.addObserver(self, selector: #selector(keyboardChanged(_:)), name: UIResponder.keyboardWillChangeFrameNotification, object: nil)
        center.addObserver(self, selector: #selector(keyboardChanged(_:)), name: UIResponder.keyboardWillHideNotification, object: nil)
        center.addObserver(self, selector: #selector(resumed), name: UIApplication.didBecomeActiveNotification, object: nil)
        center.addObserver(self, selector: #selector(paused), name: UIApplication.didEnterBackgroundNotification, object: nil)
    }

    @available(*, unavailable)
    required init?(coder: NSCoder) {
        fatalError("not used")
    }

    /// Starts the app; its static library must be linked.
    public func start() {
        guard !session.isStarted else { return }
        session.start()
        sentSize = nil
        setNeedsLayout()
    }

    /// Stops the app and releases its session.
    public func stop() {
        session.stop()
    }

    deinit {
        NotificationCenter.default.removeObserver(self)
    }

    /// Goes back a page and returns true, or returns false on the first page.
    @discardableResult
    public func back() -> Bool {
        session.back()
    }

    /// Queues `input`; the session wakes the frame queue to apply it.
    public func send(_ input: Input) {
        session.send(input)
    }

    func loadImage(_ source: String, into: @escaping (UIImage?) -> Void) {
        if source.hasPrefix("http://") || source.hasPrefix("https://") {
            NodeView.loadWebImage(source, into: into)
        } else if let image = UIImage(named: source) {
            into(image)
        } else {
            NSLog("HyperChad: app images are not loaded yet: %@", source)
            into(nil)
        }
    }

    // MARK: Frames

    private func container(_ parent: UInt64?) -> UIView {
        parent.flatMap { nodes[$0]?.children } ?? root
    }

    private func forget(_ view: NodeView) {
        nodes[view.nodeId] = nil
        for child in view.children.subviews {
            if let child = child as? NodeView { forget(child) }
        }
    }

    /// The subview position of node child `index`; a widget or scroller may
    /// come first.
    private func viewIndex(_ parent: UIView, _ index: Int) -> Int {
        var seen = 0
        for (position, child) in parent.subviews.enumerated() where child is NodeView {
            if seen == index { return position }
            seen += 1
        }
        return parent.subviews.count
    }

    private func apply(_ frame: Frame) {
        if !frame.reset && frame.base != revision {
            NSLog("HyperChad: frame for revision %llu, views at %llu: resetting", frame.base, revision)
            send(.resetRequested)
            return
        }
        if frame.reset {
            for view in root.subviews { view.removeFromSuperview() }
            nodes.removeAll()
        }
        for patch in frame.patches {
            switch patch {
            case let .insert(id, parent, index, rect, data):
                let view = NodeView(nodeId: id, host: self)
                view.rect = rect
                view.bind(data)
                nodes[id] = view
                let container = container(parent)
                container.insertSubview(view, at: viewIndex(container, index))
            case let .remove(id):
                if let view = nodes[id] {
                    view.removeFromSuperview()
                    forget(view)
                }
            case let .move(id, parent, index):
                if let view = nodes[id] {
                    view.removeFromSuperview()
                    let container = container(parent)
                    container.insertSubview(view, at: viewIndex(container, index))
                }
            case let .update(id, data):
                nodes[id]?.bind(data)
            case let .setRect(id, rect):
                nodes[id]?.rect = rect
            case let .setScroll(id, x, y):
                nodes[id]?.scrollContent(to: x, y)
            case let .setBackground(color):
                backgroundColor = color?.uiColor ?? .systemBackground
                // Relative luminance, roughly: no color shows the system's.
                let dark = HyperChadSession.isDark(color)
                if dark != hasDarkBackground {
                    hasDarkBackground = dark
                    onBackgroundChanged?()
                }
            case let .setTitle(title):
                onTitle?(title)
            case let .focus(id):
                if let id { nodes[id]?.focusField(true) } else { endEditing(true) }
            }
        }
        revision = frame.revision
    }

    // MARK: Size

    override public func layoutSubviews() {
        super.layoutSubviews()
        var insets = safeAreaInsets
        insets.bottom = max(insets.bottom, keyboardInset)
        root.frame = bounds.inset(by: insets)
        let size = root.bounds.size
        if session.isStarted, size.width > 0, size != sentSize {
            sentSize = size
            send(.resize(width: Float(size.width), height: Float(size.height), scale: Float(window?.screen.scale ?? UIScreen.main.scale)))
        }
    }

    override public func safeAreaInsetsDidChange() {
        super.safeAreaInsetsDidChange()
        setNeedsLayout()
    }

    @objc private func keyboardChanged(_ notification: Notification) {
        var overlap: CGFloat = 0
        if notification.name != UIResponder.keyboardWillHideNotification,
           let end = notification.userInfo?[UIResponder.keyboardFrameEndUserInfoKey] as? CGRect,
           let window
        {
            let frame = convert(window.convert(end, from: nil), from: window)
            overlap = max(0, bounds.maxY - frame.minY)
        }
        if overlap != keyboardInset {
            keyboardInset = overlap
            setNeedsLayout()
        }
    }

    @objc private func resumed() {
        send(.lifecycle(resumed: true))
    }

    @objc private func paused() {
        send(.lifecycle(resumed: false))
    }

    // MARK: Touch

    @objc private func edgeSwipe(_ recognizer: UIScreenEdgePanGestureRecognizer) {
        if recognizer.state == .ended, backGestureEnabled {
            back()
        }
    }

    /// Reports one touch's phase at `point` (in root coordinates). A press that
    /// moves past the slop is a scroll or a swipe: it is cancelled, so it never
    /// clicks. A release activates the node under the finger.
    private func touch(_ point: CGPoint, _ phase: PointerPhase, direct: Bool) {
        switch phase {
        case .down:
            gesture += 1
            pressStart = point
            pressCancelled = false
        case .move:
            if pressCancelled { return }
            if let start = pressStart, hypot(point.x - start.x, point.y - start.y) > Self.slop {
                pressCancelled = true
                send(.pointer(gesture: gesture, phase: .cancel, x: Float(point.x), y: Float(point.y), touch: direct))
                return
            }
        case .up, .cancel:
            pressStart = nil
            if pressCancelled { return }
        }
        send(.pointer(gesture: gesture, phase: phase, x: Float(point.x), y: Float(point.y), touch: direct))
        // The release reached the session first, so its click actions run once.
        if phase == .up, let node = activatableNode(at: point) {
            send(.activated(id: node.nodeId))
        }
    }

    /// How far a finger moves before a press becomes a scroll, in points.
    private static let slop: CGFloat = 10

    private func activatableNode(at point: CGPoint) -> NodeView? {
        var view = root.hitTest(point, with: nil)
        while let current = view, current !== root {
            if let node = current as? NodeView {
                if node.activatable { return node }
                // A form control takes its own taps.
                if case .control = node.data?.content { return nil }
            }
            view = current.superview
        }
        return nil
    }

    /// Taps `point` (in root coordinates) as a finger would: a press, a release
    /// and the activation of what is under it, and a form control there gets
    /// the tap too. For tests and automation.
    public func simulateTap(at point: CGPoint) {
        touch(point, .down, direct: true)
        touch(point, .up, direct: true)
        var view = root.hitTest(point, with: nil)
        while let current = view, current !== root {
            if let field = current as? UITextField ?? current as? UITextView {
                field.becomeFirstResponder()
                return
            }
            if let control = current as? UIControl {
                control.sendActions(for: .touchUpInside)
                return
            }
            view = current.superview
        }
    }

    /// Types `text` into the focused field as the keyboard would. For tests and
    /// automation.
    public func simulateTyping(_ text: String) {
        HyperChadAutomation.type(text)
    }
}

extension UIView {
    var firstResponderDescendant: UIView? {
        if isFirstResponder { return self }
        for child in subviews {
            if let found = child.firstResponderDescendant { return found }
        }
        return nil
    }
}

/// Reports every touch to the view without taking any from its subviews.
private final class TouchObserver: UIGestureRecognizer, UIGestureRecognizerDelegate {
    private let onTouch: (UITouch, PointerPhase) -> Void
    private var tracked: UITouch?

    init(onTouch: @escaping (UITouch, PointerPhase) -> Void) {
        self.onTouch = onTouch
        super.init(target: nil, action: nil)
        cancelsTouchesInView = false
        delaysTouchesBegan = false
        delaysTouchesEnded = false
        delegate = self
    }

    func gestureRecognizer(_: UIGestureRecognizer, shouldRecognizeSimultaneouslyWith _: UIGestureRecognizer) -> Bool {
        true
    }

    override func touchesBegan(_ touches: Set<UITouch>, with event: UIEvent) {
        super.touchesBegan(touches, with: event)
        guard tracked == nil, let touch = touches.first else { return }
        tracked = touch
        onTouch(touch, .down)
    }

    override func touchesMoved(_ touches: Set<UITouch>, with event: UIEvent) {
        super.touchesMoved(touches, with: event)
        if let tracked, touches.contains(tracked) { onTouch(tracked, .move) }
    }

    override func touchesEnded(_ touches: Set<UITouch>, with event: UIEvent) {
        super.touchesEnded(touches, with: event)
        if let tracked, touches.contains(tracked) {
            onTouch(tracked, .up)
            self.tracked = nil
            state = .failed
        }
    }

    override func touchesCancelled(_ touches: Set<UITouch>, with event: UIEvent) {
        super.touchesCancelled(touches, with: event)
        if let tracked, touches.contains(tracked) {
            onTouch(tracked, .cancel)
            self.tracked = nil
            state = .failed
        }
    }

    override func reset() {
        super.reset()
        tracked = nil
    }
}
#endif
