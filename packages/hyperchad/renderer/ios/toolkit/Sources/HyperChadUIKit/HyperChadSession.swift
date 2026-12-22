#if canImport(UIKit)
import UIKit

#if canImport(CHyperChad)
import CHyperChad
#endif
#if canImport(HyperChadProtocol)
import HyperChadProtocol
#endif

/// A running HyperChad app, for any toolkit to show: the app's native session,
/// the frame queue that produces and decodes its frames, its input and its
/// effects. The toolkit gets each frame on the main thread (``onFrame``) and
/// sends the user's input with ``send(_:)``.
///
/// Frames are produced (routing, layout, diffing) and decoded on the frame
/// queue; the main thread only applies them, so input stays responsive while a
/// large page lays out.
public final class HyperChadSession {
    private let lock = NSLock()
    private var session: OpaquePointer?
    private let frames = DispatchQueue(label: "HyperChad frames", qos: .userInteractive)
    private var wakeSource: DispatchSourceRead?
    private var deadline: DispatchWorkItem?

    /// Called on the main thread with each frame, to apply to the toolkit's tree.
    public var onFrame: ((Frame) -> Void)?

    /// Called for a custom action the app's host handles.
    public var onAction: ((String) -> Void)?

    /// Whether the app has a page to go back to.
    public private(set) var canGoBack = false

    /// Called when ``canGoBack`` changes.
    public var onCanGoBackChanged: ((Bool) -> Void)?

    public init() {}

    private var handle: OpaquePointer? {
        lock.lock()
        defer { lock.unlock() }
        return session
    }

    /// Whether the app is running.
    public var isStarted: Bool { handle != nil }

    /// Starts the app; its static library must be linked.
    public func start() {
        guard handle == nil else { return }
        let support = FileManager.default.urls(for: .applicationSupportDirectory, in: .userDomainMask)[0]
        try? FileManager.default.createDirectory(at: support, withIntermediateDirectories: true)
        guard let created = support.path.withCString({ hyperchad_create($0, HyperChadText.measure, nil) }) else {
            NSLog("HyperChad: the app could not start")
            return
        }
        lock.lock()
        session = created
        lock.unlock()
        let source = DispatchSource.makeReadSource(fileDescriptor: hyperchad_wake_fd(created), queue: frames)
        source.setEventHandler { [weak self] in self?.runFrame() }
        source.resume()
        wakeSource = source
        frames.async { [weak self] in self?.runFrame() }
    }

    /// Stops the app and releases its session.
    public func stop() {
        lock.lock()
        let stopped = session
        session = nil
        lock.unlock()
        guard let stopped else { return }
        wakeSource?.cancel()
        wakeSource = nil
        // A frame in progress finishes before the session goes away.
        frames.sync {
            deadline?.cancel()
            deadline = nil
        }
        hyperchad_destroy(stopped)
    }

    /// Queues `input`, from any thread; the session wakes the frame queue to
    /// apply it.
    public func send(_ input: Input) {
        guard let handle else { return }
        let bytes = NativeProtocol.encodeInput(input)
        _ = bytes.withUnsafeBufferPointer { hyperchad_input(handle, $0.baseAddress, $0.count) }
    }

    /// The app's own images, decoded, by source and pixel size.
    private static let appImages = NSCache<NSString, UIImage>()
    private static let imageQueue = DispatchQueue(label: "HyperChad images", qos: .userInitiated, attributes: .concurrent)

    /// One of the app's own images (built into it, as `source`), drawn `width`
    /// by `height` pixels when it is a vector image; `into` gets it on the main
    /// thread, or nil when the app has none.
    public func loadImage(_ source: String, width: Int, height: Int, into: @escaping (UIImage?) -> Void) {
        let key = "\(source)@\(width)x\(height)" as NSString
        if let image = Self.appImages.object(forKey: key) { return into(image) }
        Self.imageQueue.async { [weak self] in
            let image = self?.image(source, width: width, height: height)
                .flatMap { UIImage(data: $0, scale: UIScreen.main.scale) }
                ?? UIImage(named: source)
            if let image { Self.appImages.setObject(image, forKey: key) }
            DispatchQueue.main.async { into(image) }
        }
    }

    /// The encoded bytes of one of the app's own images, from any thread.
    private func image(_ source: String, width: Int, height: Int) -> Data? {
        guard let handle else { return nil }
        var out = HyperChadBytes(ptr: nil, len: 0, capacity: 0)
        let bytes = Array(source.utf8)
        let found = bytes.withUnsafeBufferPointer {
            hyperchad_image(handle, $0.baseAddress, $0.count, UInt32(max(0, width)), UInt32(max(0, height)), &out)
        }
        defer { hyperchad_bytes_free(out) }
        guard found, let pointer = out.ptr else { return nil }
        return Data(bytes: pointer, count: out.len)
    }

    /// Goes back a page and returns true, or returns false on the first page.
    @discardableResult
    public func back() -> Bool {
        guard canGoBack else { return false }
        send(.back)
        return true
    }

    /// On the frame queue: produces and decodes a frame, then hands it to the
    /// main thread.
    private func runFrame() {
        guard let session = handle else { return }
        deadline?.cancel()
        deadline = nil
        let now = DispatchTime.now().uptimeNanoseconds / 1_000_000
        var out = HyperChadBytes(ptr: nil, len: 0, capacity: 0)
        var frame: Frame?
        if hyperchad_frame(session, now, &out) {
            do {
                frame = try NativeProtocol.decodeFrame(Array(UnsafeBufferPointer(start: out.ptr, count: out.len)))
            } catch {
                NSLog("HyperChad: bad frame: %@", "\(error)")
                send(.resetRequested)
            }
        }
        hyperchad_bytes_free(out)
        var effectsOut = HyperChadBytes(ptr: nil, len: 0, capacity: 0)
        hyperchad_take_effects(session, &effectsOut)
        let effects = String(decoding: UnsafeBufferPointer(start: effectsOut.ptr, count: effectsOut.len), as: UTF8.self)
        hyperchad_bytes_free(effectsOut)
        let next = hyperchad_next_deadline(session)
        if frame != nil || !effects.isEmpty {
            DispatchQueue.main.async { [weak self] in
                guard let self, self.handle == session else { return }
                if let frame { self.onFrame?(frame) }
                self.effects(effects)
            }
        }
        if next >= 0 {
            let work = DispatchWorkItem { [weak self] in self?.runFrame() }
            deadline = work
            let delay = max(0, next - Int64(now))
            frames.asyncAfter(deadline: .now() + .milliseconds(Int(delay)), execute: work)
        }
    }

    private func effects(_ effects: String) {
        guard !effects.isEmpty else { return }
        for effect in effects.split(separator: "\n").map(String.init) {
            if effect.hasPrefix("open:"), let url = URL(string: String(effect.dropFirst(5))) {
                UIApplication.shared.open(url)
            } else if effect.hasPrefix("action:") {
                onAction?(String(effect.dropFirst(7)))
            } else if effect.hasPrefix("back:") {
                let can = effect == "back:1"
                if can != canGoBack {
                    canGoBack = can
                    onCanGoBackChanged?(can)
                }
            }
        }
    }

    /// Whether `color` is dark enough for light status bar content; `nil` when
    /// there is no color (the system's own shows).
    public static func isDark(_ color: Color?) -> Bool? {
        guard let color else { return nil }
        // In typed steps: as one expression, some Swift compilers give up on it.
        let red: Double = 0.2126 * Double(color.r)
        let green: Double = 0.7152 * Double(color.g)
        let blue: Double = 0.0722 * Double(color.b)
        let luminance: Double = (red + green + blue) / 255
        return color.a >= 128 && luminance <= 0.5
    }
}
#endif
