#if canImport(UIKit)
import notify
import UIKit

extension HyperChadView {
    /// Lets scripts and CI drive the app on a simulator, which has no tap
    /// command, with Darwin notifications (`xcrun simctl spawn booted
    /// notifyutil ...`; see the toolkit's `Example/drive.sh`):
    ///
    /// - `<name>.tap`, whose state is `x << 32 | y` in the app's points below
    ///   the safe area, taps there as a finger would (``simulateTap(at:)``);
    /// - `<name>.back` goes back a page;
    /// - `<name>.type` types the text in the app's `Documents/type.txt` into the
    ///   focused field;
    /// - `<name>.return` presses the keyboard's return key in the focused field.
    ///
    /// Use the app's bundle identifier as `name`, and only in builds meant for
    /// testing.
    public func listenForAutomation(_ name: String) {
        var tokens: [Int32] = []
        var tap: Int32 = 0
        notify_register_dispatch("\(name).tap", &tap, .main) { [weak self] token in
            var state: UInt64 = 0
            notify_get_state(token, &state)
            self?.simulateTap(at: CGPoint(x: Double(state >> 32), y: Double(state & 0xffff_ffff)))
        }
        tokens.append(tap)
        var back: Int32 = 0
        notify_register_dispatch("\(name).back", &back, .main) { [weak self] _ in
            self?.back()
        }
        tokens.append(back)
        var type: Int32 = 0
        notify_register_dispatch("\(name).type", &type, .main) { [weak self] _ in
            let file = FileManager.default.urls(for: .documentDirectory, in: .userDomainMask)[0]
                .appendingPathComponent("type.txt")
            if let text = try? String(contentsOf: file, encoding: .utf8) {
                self?.simulateTyping(text)
            }
        }
        tokens.append(type)
        var enter: Int32 = 0
        notify_register_dispatch("\(name).return", &enter, .main) { [weak self] _ in
            self?.simulateReturn()
        }
        tokens.append(enter)
        automationTokens = tokens
    }
}
#endif
