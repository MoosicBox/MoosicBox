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

    func scene(_ scene: UIScene, willConnectTo _: UISceneSession, options _: UIScene.ConnectionOptions) {
        guard let scene = scene as? UIWindowScene else { return }
        let window = UIWindow(windowScene: scene)
        window.rootViewController = controller
        window.makeKeyAndVisible()
        self.window = window
        controller.hyperChad.onTitle = { scene.title = $0 }
        // Scripts and CI drive the example with `drive.sh`.
        controller.hyperChad.listenForAutomation("com.hyperchad.example")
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
