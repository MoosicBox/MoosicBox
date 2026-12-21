# HyperChad Android Example

A HyperChad app shown with Android views: styled text and boxes, links between
pages, a natively scrolling list and a form with every native control.

The app's routes run in process (a bundled app); the Views toolkit in
`packages/hyperchad/renderer/android/toolkit` mirrors the laid-out document with
real Android views.

## Running it

From the repository root, in `nix develop .#android-emulator`:

```sh
cd packages/hyperchad/renderer/android/toolkit
./gradlew :example:installDebug   # builds the Rust library for x86_64 too
adb shell am start -n com.hyperchad.example/.MainActivity
```

Add `-Phyperchad.abis=arm64-v8a` for a phone.
