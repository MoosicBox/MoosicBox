import SwiftUI
import UIKit

#if canImport(HyperChadUIKit)
import HyperChadUIKit
#endif
#if canImport(HyperChadSwiftUI)
import HyperChadSwiftUI
#endif

/// The HyperChad mobile example (`packages/hyperchad/examples/mobile`) with the
/// toolkit the launch picks: UIKit, or with the `-swiftui` argument SwiftUI.
/// The app, its Rust library, is the same.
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
    private var model: HyperChadModel?

    func scene(_ scene: UIScene, willConnectTo _: UISceneSession, options _: UIScene.ConnectionOptions) {
        guard let scene = scene as? UIWindowScene else { return }
        let window = UIWindow(windowScene: scene)
        if ProcessInfo.processInfo.arguments.contains("-swiftui") {
            let model = HyperChadModel()
            self.model = model
            // Scripts and CI drive the example with `drive.sh`.
            model.listenForAutomation("com.hyperchad.example")
            window.rootViewController = UIHostingController(
                rootView: HyperChadSwiftUIView(model: model, onTitle: { scene.title = $0 })
            )
        } else {
            let controller = HyperChadViewController()
            controller.hyperChad.onTitle = { scene.title = $0 }
            // Scripts and CI drive the example with `drive.sh`.
            controller.hyperChad.listenForAutomation("com.hyperchad.example")
            window.rootViewController = controller
        }
        window.makeKeyAndVisible()
        self.window = window
    }
}
