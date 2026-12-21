#if canImport(UIKit)
import UIKit

/// A view controller showing a HyperChad app: it starts the app when its view
/// loads and keeps the status bar readable on the app's window color. Call
/// `hyperChad.stop()` before discarding one that the app outlives.
open class HyperChadViewController: UIViewController {
    /// The app's view.
    public let hyperChad = HyperChadView()

    override open func loadView() {
        view = hyperChad
    }

    override open func viewDidLoad() {
        super.viewDidLoad()
        hyperChad.onBackgroundChanged = { [weak self] in
            self?.setNeedsStatusBarAppearanceUpdate()
        }
        hyperChad.start()
    }

    override open var preferredStatusBarStyle: UIStatusBarStyle {
        switch hyperChad.hasDarkBackground {
        case true?: .lightContent
        case false?: .darkContent
        case nil: .default
        }
    }
}
#endif
