#if canImport(UIKit)
import notify
import UIKit

/// What scripts and CI can do to a HyperChad app on a simulator, which has no
/// tap command: every iOS toolkit's view implements it.
@MainActor
public protocol HyperChadAutomatable: AnyObject {
    /// Taps `point` (in the app's points below the safe area) as a finger would.
    func simulateTap(at point: CGPoint)
    /// Goes back a page.
    @discardableResult func back() -> Bool
    /// Presses the keyboard's return key in the focused field.
    func simulateReturn()
}

extension HyperChadAutomatable {
    public func simulateReturn() {
        HyperChadAutomation.pressReturn()
    }
}

/// Text entry for automation, the same for every toolkit: the focused field is
/// a UIKit text input either way.
@MainActor
public enum HyperChadAutomation {
    /// The focused text input in the key window.
    static var focusedInput: UIView? {
        UIApplication.shared.connectedScenes
            .compactMap { ($0 as? UIWindowScene)?.windows.first { $0.isKeyWindow } }
            .first?
            .firstResponderDescendant
    }

    /// Types `text` into the focused field as the keyboard would.
    public static func type(_ text: String) {
        (focusedInput as? UIKeyInput)?.insertText(text)
    }

    /// Presses the keyboard's return key in the focused field.
    public static func pressReturn() {
        if let field = focusedInput as? UITextField {
            _ = field.delegate?.textFieldShouldReturn?(field)
        } else {
            (focusedInput as? UIKeyInput)?.insertText("\n")
        }
    }

    /// Lets scripts and CI drive `target` with Darwin notifications
    /// (`xcrun simctl spawn booted notifyutil ...`; see the toolkit's
    /// `Example/drive.sh`), and returns the registrations to keep:
    ///
    /// - `<name>.tap`, whose state is `x << 32 | y` in the app's points below
    ///   the safe area, taps there as a finger would;
    /// - `<name>.back` goes back a page;
    /// - `<name>.type` types the text in the app's `Documents/type.txt` into the
    ///   focused field;
    /// - `<name>.return` presses the keyboard's return key in the focused field.
    ///
    /// Use the app's bundle identifier as `name`, and only in builds meant for
    /// testing.
    public static func listen(_ name: String, driving target: HyperChadAutomatable) -> [Int32] {
        var tokens: [Int32] = []
        var tap: Int32 = 0
        notify_register_dispatch("\(name).tap", &tap, .main) { [weak target] token in
            var state: UInt64 = 0
            notify_get_state(token, &state)
            target?.simulateTap(at: CGPoint(x: Double(state >> 32), y: Double(state & 0xffff_ffff)))
        }
        tokens.append(tap)
        var back: Int32 = 0
        notify_register_dispatch("\(name).back", &back, .main) { [weak target] _ in
            target?.back()
        }
        tokens.append(back)
        var typing: Int32 = 0
        notify_register_dispatch("\(name).type", &typing, .main) { _ in
            let file = FileManager.default.urls(for: .documentDirectory, in: .userDomainMask)[0]
                .appendingPathComponent("type.txt")
            if let text = try? String(contentsOf: file, encoding: .utf8) {
                type(text)
            }
        }
        tokens.append(typing)
        var enter: Int32 = 0
        notify_register_dispatch("\(name).return", &enter, .main) { [weak target] _ in
            target?.simulateReturn()
        }
        tokens.append(enter)
        return tokens
    }
}

extension HyperChadView: HyperChadAutomatable {
    /// See ``HyperChadAutomation/listen(_:driving:)``.
    public func listenForAutomation(_ name: String) {
        automationTokens = HyperChadAutomation.listen(name, driving: self)
    }
}
#endif
