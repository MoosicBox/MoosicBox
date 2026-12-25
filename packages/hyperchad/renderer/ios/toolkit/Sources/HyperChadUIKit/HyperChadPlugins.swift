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

    /// The app now shows `page` (a path, with any query), whichever way the
    /// user got there.
    func pageShown(_ page: String)

    /// The device's token for Apple's push service, once the app registered
    /// for remote notifications (`registerForRemoteNotifications`).
    func didRegisterForRemoteNotifications(deviceToken: Data)

    /// Registering for remote notifications failed.
    func didFailToRegisterForRemoteNotifications(error: Error)

    /// A remote notification reached the app, which may be in the background:
    /// a silent one (`content-available`), say.
    func didReceiveRemoteNotification(_ userInfo: [AnyHashable: Any])
}

public extension HyperChadPlugin {
    func attach() {}
    func onMessage(method _: String, payload _: String) {}
    func open(url _: URL) -> Bool { false }
    func pageShown(_: String) {}
    func didRegisterForRemoteNotifications(deviceToken _: Data) {}
    func didFailToRegisterForRemoteNotifications(error _: Error) {}
    func didReceiveRemoteNotification(_: [AnyHashable: Any]) {}
}

/// The plugin host: the app's ``HyperChadPlugin``s and the channel to its Rust.
public final class HyperChadPlugins {
    public static let shared = HyperChadPlugins()

    private var plugins: [String: HyperChadPlugin] = [:]
    private var order: [String] = []
    private var attached = false
    private var pageOpener: ((String) -> Void)?
    private var pendingPage: String?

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
                if name == "hyperchad" {
                    HyperChadPlugins.shared.host(method: message, payload: json)
                    return
                }
                guard let target = HyperChadPlugins.shared.plugins[name] else {
                    NSLog("HyperChadPlugins: no plugin %@ for %@", name, message)
                    return
                }
                target.onMessage(method: message, payload: json)
            }
        }
    }

    /// A message about the whole app (`hyperchad_platform::HOST`), for every
    /// plugin.
    private func host(method: String, payload: String) {
        switch method {
        case "pageShown":
            guard let data = "[\(payload)]".data(using: .utf8),
                  let page = (try? JSONSerialization.jsonObject(with: data) as? [String])?.first
            else { return }
            for name in order { plugins[name]?.pageShown(page) }
        default:
            NSLog("HyperChadPlugins: unknown host message %@", method)
        }
    }

    /// Offers `url` to the plugins; true if one handled it.
    @discardableResult
    public func open(url: URL) -> Bool {
        order.contains { plugins[$0]?.open(url: url) == true }
    }

    /// Opens the app at `page` (a path, such as `/games/42`): for a
    /// notification's tap, say. Until the app's window shows the app, the page
    /// waits for it.
    public func openPage(_ page: String) {
        if let pageOpener { pageOpener(page) } else { pendingPage = page }
    }

    /// How the app's window opens a page (see ``openPage(_:)``); the generated
    /// app sets it once it shows the app, and gets any page that was waiting.
    public func setPageOpener(_ opener: @escaping (String) -> Void) {
        pageOpener = opener
        if let page = pendingPage {
            pendingPage = nil
            opener(page)
        }
    }

    /// Hands the plugins the device's token for Apple's push service, from the
    /// app delegate.
    public func didRegisterForRemoteNotifications(deviceToken: Data) {
        for name in order { plugins[name]?.didRegisterForRemoteNotifications(deviceToken: deviceToken) }
    }

    /// Tells the plugins registering for remote notifications failed, from the
    /// app delegate.
    public func didFailToRegisterForRemoteNotifications(error: Error) {
        for name in order { plugins[name]?.didFailToRegisterForRemoteNotifications(error: error) }
    }

    /// Hands the plugins a remote notification, from the app delegate.
    public func didReceiveRemoteNotification(_ userInfo: [AnyHashable: Any]) {
        for name in order { plugins[name]?.didReceiveRemoteNotification(userInfo) }
    }

    /// Sends the app's Rust an event from `plugin`; `payload` is JSON.
    public func emit(_ plugin: String, _ event: String, _ payload: String = "null") {
        hyperchad_plugins_emit(plugin, event, payload)
    }
}
#endif
