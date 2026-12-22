#if canImport(UIKit)
import UIKit

#if canImport(CHyperChad)
import CHyperChad
#endif

/// A platform plugin: Swift that does what only the platform can for a
/// HyperChad app (Now Playing, the lock screen's controls). The app's Rust sends
/// it messages with `hyperchad_platform::send`, and it sends events back with
/// ``HyperChadPlugins/emit(_:_:_:)``; both carry a JSON payload.
///
/// Every callback runs on the main thread.
public protocol HyperChadPlugin: AnyObject {
    /// The plugin's name, which the app's Rust addresses it by.
    var name: String { get }

    /// Once, when the app launches.
    func attach()

    /// A message from the app's Rust.
    func onMessage(method: String, payload: String)

    /// A link the app was opened with; true if the plugin handled it.
    func open(url: URL) -> Bool
}

public extension HyperChadPlugin {
    func attach() {}
    func onMessage(method _: String, payload _: String) {}
    func open(url _: URL) -> Bool { false }
}

/// The plugin host: the app's ``HyperChadPlugin``s and the channel to its Rust.
public final class HyperChadPlugins {
    public static let shared = HyperChadPlugins()

    private var plugins: [String: HyperChadPlugin] = [:]
    private var order: [String] = []
    private var attached = false

    /// Adds `plugin`; call before ``attach()``.
    public func register(_ plugin: HyperChadPlugin) {
        if plugins[plugin.name] == nil { order.append(plugin.name) }
        plugins[plugin.name] = plugin
    }

    /// The plugin named `name`, if registered.
    public func plugin(_ name: String) -> HyperChadPlugin? { plugins[name] }

    /// Connects the plugins to the app's Rust, at launch. Only the first call
    /// does anything.
    public func attach() {
        guard !attached else { return }
        attached = true
        for name in order { plugins[name]?.attach() }
        hyperchad_plugins_attach { plugin, method, payload in
            guard let plugin, let method else { return }
            let name = String(cString: plugin)
            let message = String(cString: method)
            let json = payload.map { String(cString: $0) } ?? "null"
            DispatchQueue.main.async {
                guard let target = HyperChadPlugins.shared.plugins[name] else {
                    NSLog("HyperChadPlugins: no plugin %@ for %@", name, message)
                    return
                }
                target.onMessage(method: message, payload: json)
            }
        }
    }

    /// Offers `url` to the plugins; true if one handled it.
    @discardableResult
    public func open(url: URL) -> Bool {
        order.contains { plugins[$0]?.open(url: url) == true }
    }

    /// Sends the app's Rust an event from `plugin`; `payload` is JSON.
    public func emit(_ plugin: String, _ event: String, _ payload: String = "null") {
        hyperchad_plugins_emit(plugin, event, payload)
    }
}
#endif
