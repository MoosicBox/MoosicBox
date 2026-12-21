# HyperChad Flutter Toolkit

Shows HyperChad apps with Flutter widgets, on Android and iOS.

## Overview

The app's routes, layout and actions run in Rust on the shared native runtime
(`hyperchad_renderer_native`). This Dart package mirrors the laid-out document
with Flutter widgets, speaking the native protocol
(`hyperchad_renderer_native_protocol`) through the runtime's C interface
(`hyperchad_renderer_native::ffi`, the `hyperchad.h` the iOS toolkits use too):

- `HyperChadSession` loads the app's library, runs its frames and sends its
  input. Frames run on the UI isolate, so Rust's layout measures text with
  Flutter's own `TextPainter` as it runs (an isolate-local FFI callback) and the
  lines it lays out are the lines Flutter draws. A helper isolate watches the
  session's wake descriptor for work the app finishes on its own (a route's
  response, a timer).
- `HyperChadView` keeps the app's `Scene` and shows one widget per node at the
  rect Rust laid it out at, with Flutter text fields, checkboxes, dropdowns and
  scroll views. Android's back gesture goes back a page while the app has one.

The Dart scene model replays the native protocol's parity corpus
(`hyperchad_renderer_native_protocol`'s `fixtures/corpus`) to the scene the Rust
reference reaches (`flutter test`).

## Using it

The app's Rust library exports the C interface:

- On Android, a `cdylib` with `hyperchad_renderer_native::export_ffi_app!`,
  packaged as the app's JNI library and opened with
  `openAppLibrary('<crate>')`.
- On iOS, a `staticlib` with `hyperchad_renderer_ios::export_app!` (the same
  interface), force-loaded into the app's executable.

```dart
final session = HyperChadSession(openAppLibrary('my_app'), dataDir: dir);
runApp(MaterialApp(home: HyperChadView(session: session)));
```

## The example

`example/` shows the HyperChad mobile example
(`packages/hyperchad/examples/mobile`, with its `flutter` feature):

```sh
# Android, in `nix develop .#android-emulator` (Gradle builds the Rust library):
cd packages/hyperchad/renderer/flutter/example
flutter run

# iOS simulator, in `nix develop .#ios`:
packages/hyperchad/renderer/flutter/example/ios/build-rust.sh
cd packages/hyperchad/renderer/flutter/example && flutter run
```

With Nix's Flutter SDK, iOS builds need its iOS engine artifacts writable
(Flutter thins the framework it copies from them in place).
