# HyperChad iOS Host

Runs HyperChad apps on iOS with real UIKit views.

## Overview

The app's routes, layout and actions run in Rust on the shared native runtime
(`hyperchad_renderer_native`, its `session` in particular). A toolkit mirrors the
laid-out document with native views, speaking the native protocol
(`hyperchad_renderer_native_protocol`). The toolkit is chosen by the app, not by
this crate:

- **UIKit** (`toolkit/`, `HyperChadUIKit`): one `UIView` per node, native
  `UITextField`, `UITextView`, buttons and menus for form controls,
  `UIScrollView`s, and text drawn with the same Core Text typesetter Rust
  measured with.
- **SwiftUI** (`toolkit/`, `HyperChadSwiftUI`): `HyperChadSwiftUIView` keeps the
  app's `Scene` as state (`HyperChadModel`) and composes one view per node, with
  SwiftUI text fields, toggles, menus and scroll views, and the same text.

Both run the app in a `HyperChadSession` (the native session, its frame queue,
input and effects); the example picks SwiftUI when launched with `-swiftui`.
Flutter (`hyperchad_flutter`, in `../flutter`) loads the same C interface from
the app's executable.
The Swift scene model replays the native protocol's parity corpus
(`hyperchad_renderer_native_protocol`'s `fixtures/corpus`) to the scene the Rust
reference reaches.

## How it fits together

- An app's Rust static library exports the C interface in
  `toolkit/Sources/CHyperChad/include/hyperchad.h` (the native runtime's `ffi`
  module, which this crate re-exports) with `export_app!`, naming
  where its routes are answered and its first page:
  - `AppRoutes::Bundled(router)`: in process, with no network or server.
  - `AppRoutes::Remote(origin)`: by a server, as a thin client (enable the
    `remote` feature; HTTPS is verified with the system's trust store).
- The toolkit watches the session's wake descriptor with a dispatch source on its
  frame queue, so Rust never calls into Swift to wake it; it runs frames there
  and applies them on the main thread. Input goes into a queue from any thread.
- Rust measures text through a callback the toolkit passes to
  `hyperchad_create`, so lines wrap exactly where UIKit draws them.

## Building

In `nix develop .#ios` (Rust with the iOS targets, plus the system's Xcode):

```sh
# The toolkit's protocol tests, on macOS
(cd packages/hyperchad/renderer/ios/toolkit && swift test)

# The mobile example (packages/hyperchad/examples/mobile) on a simulator
packages/hyperchad/renderer/ios/toolkit/Example/build.sh --run

# Drive it, for scripts and CI (simulators have no tap command)
packages/hyperchad/renderer/ios/toolkit/Example/drive.sh tap 200 340
packages/hyperchad/renderer/ios/toolkit/Example/drive.sh shot screen.png
```

An app links its static library and the `HyperChadUIKit` package, adds a
`HyperChadView` to a view controller and calls `start()`. Without an Xcode
project, `toolkit/build-app.sh` builds a simulator app from the app's crate and a
folder of Swift sources with its `Info.plist`, as the example's `build.sh` does.
An app built for testing calls `listenForAutomation(bundleIdentifier)` so
`drive.sh` (with `APP=<bundle identifier>`) can drive it.

## Installation

```toml
[dependencies]
hyperchad_renderer_ios = "0.1.0"
```
