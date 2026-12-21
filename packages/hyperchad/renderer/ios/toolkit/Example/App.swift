import notify
import UIKit

#if canImport(HyperChadUIKit)
import HyperChadUIKit
#endif

/// The HyperChad mobile example (`packages/hyperchad/examples/mobile`) shown
/// with the UIKit toolkit.
@main
final class AppDelegate: UIResponder, UIApplicationDelegate {
    func application(
        _: UIApplication,
        configurationForConnecting session: UISceneSession,
        options _: UIScene.ConnectionOptions
    ) -> UISceneConfiguration {
        let configuration = UISceneConfiguration(name: nil, sessionRole: session.role)
        configuration.delegateClass = SceneDelegate.self
        return configuration
    }
}

final class SceneDelegate: UIResponder, UIWindowSceneDelegate {
    var window: UIWindow?
    private let controller = HyperChadViewController()
    private var tokens: [Int32] = []

    func scene(_ scene: UIScene, willConnectTo _: UISceneSession, options _: UIScene.ConnectionOptions) {
        guard let scene = scene as? UIWindowScene else { return }
        let window = UIWindow(windowScene: scene)
        window.rootViewController = controller
        window.makeKeyAndVisible()
        self.window = window
        controller.hyperChad.onTitle = { scene.title = $0 }
        automate()
    }

    /// Simulators have no tap command, so scripts and CI drive the app with
    /// Darwin notifications (`xcrun simctl spawn booted notifyutil ...`):
    /// `com.hyperchad.example.tap`, whose state is `x << 32 | y` in the app's
    /// points, taps there as a finger would, and `com.hyperchad.example.back`
    /// goes back, and `com.hyperchad.example.type` types the text in the app's
    /// `Documents/type.txt`. See `drive.sh`.
    private func automate() {
        var tap: Int32 = 0
        notify_register_dispatch("com.hyperchad.example.tap", &tap, .main) { [weak self] token in
            var state: UInt64 = 0
            notify_get_state(token, &state)
            let point = CGPoint(x: Double(state >> 32), y: Double(state & 0xffff_ffff))
            self?.controller.hyperChad.simulateTap(at: point)
        }
        var back: Int32 = 0
        notify_register_dispatch("com.hyperchad.example.back", &back, .main) { [weak self] _ in
            self?.controller.hyperChad.back()
        }
        var type: Int32 = 0
        notify_register_dispatch("com.hyperchad.example.type", &type, .main) { [weak self] _ in
            let file = FileManager.default.urls(for: .documentDirectory, in: .userDomainMask)[0]
                .appendingPathComponent("type.txt")
            if let text = try? String(contentsOf: file, encoding: .utf8) {
                self?.controller.hyperChad.simulateTyping(text)
            }
        }
        tokens = [tap, back, type]
    }
}

final class HyperChadViewController: UIViewController {
    let hyperChad = HyperChadView()

    override func loadView() {
        view = hyperChad
    }

    override func viewDidLoad() {
        super.viewDidLoad()
        hyperChad.start()
    }
}
