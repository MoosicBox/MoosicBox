# HyperChad Android Host

Runs HyperChad apps on Android with real Android views.

## Overview

The app's routes, layout and actions run in Rust on the shared native runtime
(`hyperchad_renderer_native`). A toolkit mirrors the laid-out document with native
views, speaking the native protocol (`hyperchad_renderer_native_protocol`). The
toolkit is chosen by the app, not by this crate:

- **Views** (`toolkit/views`): one Android view per node, native `EditText`,
  `CheckBox`, `Spinner` and `ScrollView`s, text drawn with the same `StaticLayout`
  Rust measured with. The first toolkit, built for speed.
- Compose, Flutter and egui toolkits speak the same protocol.

## How it fits together

- An app's Rust library exports the JNI methods of
  `com.hyperchad.android.HyperChadNative` with `export_app!`, naming its router
  and first page. The app runs bundled: its routes answer in process.
- The toolkit watches the session's wake descriptor on its main `Looper`, so Rust
  never calls into Java to wake it; it then calls `frame` and applies the frame.
- Rust measures text by calling `com.hyperchad.android.HyperChadText.measure`, so
  lines wrap exactly where Android draws them.

## Building

The toolkit and an example app live in `toolkit/` (a Gradle project). Build them
in `nix develop .#android`; the example's Gradle build compiles its Rust library
for each ABI with the NDK. See `packages/hyperchad/examples/android`.

## Installation

```toml
[dependencies]
hyperchad_renderer_android = "0.1.0"
```
