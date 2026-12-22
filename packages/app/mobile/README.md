# MoosicBox Mobile

MoosicBox on Android and iOS, shown with HyperChad's native toolkits.

The app is the same HyperChad app the desktop and Tauri builds run
(`moosicbox_app_native`): its routes, actions and player run in the app's own
process, and the platform's own views show its pages (HyperChad's Android Views
toolkit; the other toolkits work the same way). With the `bundled` feature (the
default) the MoosicBox server runs in the app too, as the server it uses until
another is selected.

## Building

There's no Android or iOS project to maintain: `hyperchad-app`
(`packages/hyperchad/app_cli`) generates one for each build from the app's
`[package.metadata.hyperchad.app]` and its plugins (the media controls come
from `hyperchad_media_session`), with any of HyperChad's toolkits:

```sh
# Android, in `nix develop .#android` (an emulator: `.#android-emulator`):
cargo run -p hyperchad_app_cli -- run -p moosicbox_app_mobile --toolkit android-views
cargo run -p hyperchad_app_cli -- build -p moosicbox_app_mobile --toolkit android-compose
cargo run -p hyperchad_app_cli -- build -p moosicbox_app_mobile --toolkit android-flutter

# iOS Simulator, in `nix develop .#ios`:
cargo run -p hyperchad_app_cli -- run -p moosicbox_app_mobile --toolkit ios-uikit
cargo run -p hyperchad_app_cli -- build -p moosicbox_app_mobile --toolkit ios-swiftui
```

The apps land in `target/hyperchad/moosicbox_app_mobile/out/`. Playback goes on
in the background, with the media notification, lock screen and Now Playing.

## The same app as the Tauri app

On Android this is the Tauri app (`com.moosicbox`), rebuilt: the same
application id, activity and playback service, signed with the same key, and
keeping its library, downloads and settings where the Tauri app keeps them (the
app's data directory). Installed over the Tauri app, it updates it and keeps
everything. On iOS it has the Tauri app's bundle id and folder too.

## Releases

The `MoosicBox Mobile` workflow (`.github/workflows/moosicbox-mobile.yml`)
builds the signed APK on every push to `master` that can change it and
publishes it as the rolling `mobile-android-latest` prerelease, with a QR code
that installs it on a phone. Each build's version code is 100000000 plus the
commit count, so installs update in place, over earlier builds and over the
Tauri app (whose version codes come from its version, such as 16001).

The workflow builds one APK per Android toolkit (`moosicbox-android-views.apk`,
`-compose`, `-flutter`, ...). They're all the same app (`com.moosicbox`), so
installing one replaces another and keeps the library and settings.

The release key, the Tauri app's, isn't in the repository: the workflow reads
it from the `ANDROID_SIGNING_KEY_KEYSTORE` and `ANDROID_SIGNING_KEY_PASSWORD`
secrets and checks every APK carries the Tauri app's certificate. To sign a
release build locally, point `HYPERCHAD_ANDROID_KEYSTORE` at the keystore and
set `HYPERCHAD_ANDROID_KEYSTORE_PASSWORD` (the key is `upload`), then build
with `--release`.
