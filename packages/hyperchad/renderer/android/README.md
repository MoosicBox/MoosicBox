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
- **Compose** (`toolkit/compose`): the `HyperChad` composable holds the app's
  `Scene` as state and composes one box per node, with Compose text fields,
  checkboxes, menus and scrolling, and the same text layout.

Both run the app in a `HyperChadSession` (the native session, its frame thread,
input and effects), so an app can offer either; the example picks Compose when
launched with `--es toolkit compose`. Their scene models replay the native
protocol's parity corpus (`hyperchad_renderer_native_protocol`'s
`fixtures/corpus`) to the scene the Rust reference reaches. The iOS host
(`hyperchad_renderer_ios`) runs the same session with UIKit.

## How it fits together

- An app's Rust library exports the JNI methods of
  `com.hyperchad.android.HyperChadNative` with `export_app!`, naming where its
  routes are answered and its first page:
  - `AppRoutes::Bundled(router)`: in process, with no network or server.
  - `AppRoutes::Remote(origin)`: by a server, as a thin client, for example a
    `hyperchad_router::remote::RemoteOrigin` pointed at a server built with
    `renderer-html-native-views`.
- The toolkit watches the session's wake descriptor on its main `Looper`, so Rust
  never calls into Java to wake it; it then calls `frame` and applies the frame.
- Rust measures text by calling `com.hyperchad.android.HyperChadText.measure`, so
  lines wrap exactly where Android draws them.

## Remote apps and HTTPS

A remote app enables the `remote` feature. Its HTTPS connections are then
verified by Android's own trust store through `rustls-platform-verifier`, whose
Kotlin half the APK must carry at the version Cargo resolved for the
`rustls-platform-verifier-android` crate. In the app's Gradle settings:

```kotlin
dependencyResolutionManagement {
    repositories {
        maven { url = uri("https://github.com/rustls/rustls-platform-verifier/raw/maven-archive/android-release-support/maven/") }
    }
}
// `version` comes from `cargo metadata` (package `rustls-platform-verifier-android`).
gradle.beforeProject { extensions.extraProperties["hyperchad.rustlsPlatformVerifier"] = version }
```

The Views toolkit then depends on `org.rustls:rustls-platform-verifier` at that
version.

## Building

The toolkit and an example app live in `toolkit/` (a Gradle project). Build them
in `nix develop .#android`; the example's Gradle build compiles its Rust library
for each ABI with the NDK. See `packages/hyperchad/examples/mobile`.

## Installation

```toml
[dependencies]
hyperchad_renderer_android = "0.1.0"
```
