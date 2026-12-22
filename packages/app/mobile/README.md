# MoosicBox Mobile

MoosicBox on Android and iOS, shown with HyperChad's native toolkits.

The app is the same HyperChad app the desktop and Tauri builds run
(`moosicbox_app_native`): its routes, actions and player run in the app's own
process, and the platform's own views show its pages (HyperChad's Android Views
toolkit; the other toolkits work the same way). With the `bundled` feature (the
default) the MoosicBox server runs in the app too, as the server it uses until
another is selected.

## Android

`android/` is a Gradle project; build it in `nix develop .#android`:

```sh
cd packages/app/mobile/android
./gradlew :app:installDebug   # -Phyperchad.abis=x86_64 for an x86_64 emulator
```

## iOS

`ios/` holds the iOS app: the same library with HyperChad's UIKit toolkit. In
`nix develop .#ios`, `packages/app/mobile/ios/build.sh --run` builds it for the
iOS Simulator and launches it. Playback goes on in the background (the `audio`
background mode).

## Releases

The `MoosicBox Mobile` workflow (`.github/workflows/moosicbox-mobile.yml`)
builds the signed APK on every push to `master` that can change it and
publishes it as the rolling `mobile-android-latest` prerelease, with a QR code
that installs it on a phone. Each build's version code is the commit count, so
installs update in place.

The release key isn't in the repository: the workflow reads it from the
`MOOSICBOX_ANDROID_KEYSTORE_BASE64` and `MOOSICBOX_ANDROID_KEYSTORE_PASSWORD`
secrets. To sign a release build locally, point `MOOSICBOX_ANDROID_KEYSTORE`
at the keystore and set `MOOSICBOX_ANDROID_KEYSTORE_PASSWORD`, then run
`./gradlew :app:assembleRelease -Phyperchad.rustProfile=release`.
