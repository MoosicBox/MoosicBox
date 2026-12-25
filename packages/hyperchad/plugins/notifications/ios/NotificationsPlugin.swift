import UIKit
import UserNotifications

/// Notifications for a HyperChad app (`hyperchad_notifications`): notifications
/// whose taps open the app's pages, the permission to show them, and Apple's
/// push service, whose registration goes to the app as the provider `apns`.
///
/// Events go to the app's Rust once it listens (the tap that started the app
/// waits for it): `permission`, `registered`, `registrationFailed`, `message`
/// and `opened`. iOS has no notification channels; the app's are ignored.
///
/// Showing a page clears the notifications that open it, and a pushed message
/// whose data has `clear` clears the notification with that id.
final class NotificationsPlugin: NSObject, HyperChadPlugin, UNUserNotificationCenterDelegate {
    let name = "notifications"

    private struct Shown: Decodable {
        var id: String
        var title: String
        var body: String?
        var page: String?
        var group: String?
        var data: [String: String]?
    }

    private var listening = false
    private var waiting: [(String, String)] = []
    private var showWhileOpen = true
    private var clearOnPageShown = true

    override init() {}

    func attach() {
        UNUserNotificationCenter.current().delegate = self
    }

    func onMessage(method: String, payload: String) {
        let center = UNUserNotificationCenter.current()
        switch method {
        case "listen":
            listening = true
            for (event, payload) in waiting { HyperChadPlugins.shared.emit(name, event, payload) }
            waiting.removeAll()
        case "defineChannel":
            break
        case "show":
            guard let shown = decode(Shown.self, payload) else { return }
            show(shown)
        case "cancel":
            guard let id = decode(String.self, payload) else { return }
            center.removeDeliveredNotifications(withIdentifiers: [id])
            center.removePendingNotificationRequests(withIdentifiers: [id])
        case "cancelAll":
            center.removeAllDeliveredNotifications()
            center.removeAllPendingNotificationRequests()
        case "requestPermission":
            center.requestAuthorization(options: [.alert, .sound, .badge]) { [weak self] granted, _ in
                DispatchQueue.main.async { self?.emit("permission", ["granted": granted]) }
            }
        case "showWhileOpen":
            showWhileOpen = payload.trimmingCharacters(in: .whitespaces) == "true"
        case "clearOnPageShown":
            clearOnPageShown = payload.trimmingCharacters(in: .whitespaces) == "true"
        case "registerPush":
            UIApplication.shared.registerForRemoteNotifications()
        case "unregisterPush":
            UIApplication.shared.unregisterForRemoteNotifications()
        default:
            NSLog("notifications: unknown message %@", method)
        }
    }

    func didRegisterForRemoteNotifications(deviceToken: Data) {
        let token = deviceToken.map { String(format: "%02x", $0) }.joined()
        emit("registered", ["provider": "apns", "token": token])
    }

    func didFailToRegisterForRemoteNotifications(error: Error) {
        emit("registrationFailed", ["provider": "apns", "error": error.localizedDescription])
    }

    func pageShown(_ page: String) {
        guard clearOnPageShown else { return }
        let shown = Self.path(page)
        let center = UNUserNotificationCenter.current()
        center.getDeliveredNotifications { notifications in
            let ids = notifications
                .filter { ($0.request.content.userInfo["page"] as? String).map(Self.path) == shown }
                .map(\.request.identifier)
            if !ids.isEmpty { center.removeDeliveredNotifications(withIdentifiers: ids) }
        }
    }

    // A pushed message, perhaps silent: one whose data has `clear` clears
    // that notification.
    func didReceiveRemoteNotification(_ userInfo: [AnyHashable: Any]) {
        if let id = userInfo["clear"] as? String {
            UNUserNotificationCenter.current().removeDeliveredNotifications(withIdentifiers: [id])
        }
        emit("message", ["provider": "apns", "data": Self.data(userInfo)])
    }

    // A notification arriving while the app is open: pushed ones go to the
    // app too.
    func userNotificationCenter(
        _: UNUserNotificationCenter,
        willPresent notification: UNNotification,
        withCompletionHandler completionHandler: @escaping (UNNotificationPresentationOptions) -> Void
    ) {
        if notification.request.trigger is UNPushNotificationTrigger {
            emit("message", ["provider": "apns", "data": Self.data(notification.request.content.userInfo)])
        }
        completionHandler(showWhileOpen ? [.banner, .list, .sound] : [])
    }

    func userNotificationCenter(
        _: UNUserNotificationCenter,
        didReceive response: UNNotificationResponse,
        withCompletionHandler completionHandler: @escaping () -> Void
    ) {
        let request = response.notification.request
        let data = Self.data(request.content.userInfo)
        let page = request.content.userInfo["page"] as? String
        if let page { HyperChadPlugins.shared.openPage(page) }
        var opened: [String: Any] = ["id": request.identifier, "data": data]
        if let page { opened["page"] = page }
        emit("opened", opened)
        completionHandler()
    }

    private func show(_ shown: Shown) {
        let content = UNMutableNotificationContent()
        content.title = shown.title
        if let body = shown.body { content.body = body }
        if let group = shown.group { content.threadIdentifier = group }
        content.sound = .default
        var info: [String: Any] = [:]
        for (key, value) in shown.data ?? [:] { info[key] = value }
        if let page = shown.page { info["page"] = page }
        content.userInfo = info
        let request = UNNotificationRequest(identifier: shown.id, content: content, trigger: nil)
        UNUserNotificationCenter.current().add(request) { error in
            if let error { NSLog("notifications: %@", error.localizedDescription) }
        }
    }

    /// A page's path, for comparing pages: without its query, fragment or a
    /// trailing slash.
    private static func path(_ page: String) -> String {
        var path = Substring(page)
        if let end = path.firstIndex(where: { $0 == "?" || $0 == "#" }) { path = path[..<end] }
        while path.count > 1, path.hasSuffix("/") { path = path.dropLast() }
        return path.isEmpty ? "/" : String(path)
    }

    /// A notification's string fields, but Apple's own (`aps`).
    private static func data(_ info: [AnyHashable: Any]) -> [String: String] {
        var data: [String: String] = [:]
        for (key, value) in info {
            guard let key = key as? String, key != "aps", key != "page" else { continue }
            if let value = value as? String { data[key] = value }
        }
        return data
    }

    private func decode<T: Decodable>(_: T.Type, _ payload: String) -> T? {
        do {
            return try JSONDecoder().decode(T.self, from: Data(payload.utf8))
        } catch {
            NSLog("notifications: %@", error.localizedDescription)
            return nil
        }
    }

    private func emit(_ event: String, _ payload: [String: Any]) {
        guard let json = try? JSONSerialization.data(withJSONObject: payload),
              let text = String(data: json, encoding: .utf8) else { return }
        if listening {
            HyperChadPlugins.shared.emit(name, event, text)
        } else {
            waiting.append((event, text))
        }
    }
}
