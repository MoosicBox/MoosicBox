# HyperChad Mobile Example

A HyperChad app shown with native Android and iOS views (or drawn with egui on
Android): styled text and boxes,
links between pages, a natively scrolling list and a form with native controls.

The app's routes run in process (a bundled app). Built for Android, the library
exports the app to the Android toolkits; built for iOS, to the iOS toolkits. The
pages are the same.

## Android

From the repository root, in `nix develop .#android-emulator`:

```sh
cd packages/hyperchad/renderer/android/toolkit
./gradlew :example:installDebug   # builds the Rust library for the emulator
adb shell am start -n com.hyperchad.example/.MainActivity
```

Add `-Phyperchad.abis=arm64-v8a` for a phone (or an Apple Silicon emulator).
Launch with `--es toolkit compose` for the Jetpack Compose toolkit.

The `egui` feature builds the same app drawn with the egui renderer instead of
native views, in the egui toolkit's activity:

```sh
./gradlew :example-egui:installDebug
adb shell am start -n com.hyperchad.example.egui/com.hyperchad.egui.HyperChadEguiActivity
```

## iOS

From the repository root, in `nix develop .#ios`:

```sh
packages/hyperchad/renderer/ios/toolkit/Example/build.sh --run
```

This builds the static library for the simulator, the UIKit toolkit and a small
app around it, then installs and launches it on a booted simulator.

## Flutter

The `flutter` feature exports the app to the Flutter toolkit instead (the C
interface on Android; iOS always exports it). The Flutter example app is
`packages/hyperchad/renderer/flutter/example`; see that toolkit's README.
