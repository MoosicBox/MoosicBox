import UIKit

/// MoosicBox on iOS: the MoosicBox app, with its server bundled in, shown with
/// HyperChad's UIKit toolkit (the Rust side is `packages/app/mobile`).
@main
final class AppDelegate: UIResponder, UIApplicationDelegate {
    func application(
        _: UIApplication,
        didFinishLaunchingWithOptions _: [UIApplication.LaunchOptionsKey: Any]? = nil
    ) -> Bool {
        // Before the app starts, so Now Playing gets its first playback state.
        NowPlaying.shared.start()
        return true
    }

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
        controller.hyperChad.onTitle = { scene.title = $0 ?? "MoosicBox" }
        #if DEBUG
        // Scripts drive debug builds on a simulator (HyperChad's `drive.sh`).
        controller.hyperChad.listenForAutomation("com.moosicbox.mobile")
        #endif
    }
}
