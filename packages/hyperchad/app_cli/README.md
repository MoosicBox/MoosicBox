# hyperchad_app_cli

`hyperchad-app` builds a HyperChad app for Android or iOS with any of
HyperChad's toolkits, from the app's Rust crate and config alone:

```sh
hyperchad-app build --toolkit android-views --release
hyperchad-app run --toolkit ios-swiftui
hyperchad-app generate --toolkit android-compose   # to open in Android Studio
```

Toolkits: `android-views`, `android-compose`, `android-egui`,
`android-flutter`, `ios-uikit`, `ios-swiftui`, `ios-flutter`.

The platform project is generated into `target/hyperchad/<crate>/<toolkit>/`
for each build and never committed. It comes from templates here and the
toolkits in the HyperChad checkout the app's lock file pins, so the Kotlin,
Swift and Dart always match the Rust.

## The app

```toml
[package.metadata.hyperchad.app]
name        = "MoosicBox"
id          = "com.moosicbox"          # application id / bundle id
icon        = "icon.png"               # SVG or PNG, square, full-bleed
url-schemes = ["moosicbox"]            # moosicbox://host/path → the page /host/path

[package.metadata.hyperchad.app.features]
android-egui    = ["egui"]             # Cargo features per toolkit
android-flutter = ["flutter"]

[package.metadata.hyperchad.app.android]
id            = "com.example.android"  # if not `id`
min-sdk       = 29
permissions   = ["android.permission.ACCESS_NETWORK_STATE"]
cleartext     = true                   # or "debug"
adaptive-icon = { foreground = "icon-foreground.svg", background = "#251a4f" }

[package.metadata.hyperchad.app.ios]
id               = "com.example.ios"   # if not `id`
display-name     = "Short"             # under the home screen icon, if not `name`
background-modes = ["audio"]
frameworks       = ["AudioToolbox"]
```

## Plugins

Platform code lives in plugins (see `hyperchad_platform`): crates whose
`[package.metadata.hyperchad.plugin]` points at their Kotlin (an Android
library's `src/main`) and Swift. `hyperchad-app` finds them among the app's
dependencies. An app's own platform code is a plugin in its own crate.

```toml
[package.metadata.hyperchad.plugin]
name = "media_session"

[package.metadata.hyperchad.plugin.android]
source       = "android"
classes      = ["com.hyperchad.mediasession.MediaSessionPlugin"]
dependencies = ["androidx.media3:media3-session:1.4.0"]

[package.metadata.hyperchad.plugin.ios]
source           = "ios"
classes          = ["MediaSessionPlugin"]
frameworks       = ["MediaPlayer"]
background-modes = ["audio"]
```

## Signing and versions

Release APKs are signed with `HYPERCHAD_ANDROID_KEYSTORE`,
`HYPERCHAD_ANDROID_KEYSTORE_PASSWORD` and `HYPERCHAD_ANDROID_KEY_ALIAS`
(default `upload`). `--version-code` (`HYPERCHAD_APP_VERSION_CODE`) and
`--version-name` set the version.

## Running it

From the app's workspace, with the toolchains the platform needs (the Android
SDK and NDK; Xcode; Flutter for the Flutter toolkits): `cargo run -p
hyperchad_app_cli --` in MoosicBox, or install it from the HyperChad revision
the app's lock file pins.
