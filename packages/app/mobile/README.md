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

The release key, the Tauri app's, isn't in the repository: the workflow reads
it from the `ANDROID_SIGNING_KEY_KEYSTORE` and `ANDROID_SIGNING_KEY_PASSWORD`
secrets and checks the APK carries the Tauri app's certificate. To sign a
release build locally, point `MOOSICBOX_ANDROID_KEYSTORE` at the keystore and
set `MOOSICBOX_ANDROID_KEYSTORE_PASSWORD` (and `MOOSICBOX_ANDROID_KEY_ALIAS` if
the key isn't `upload`), then run
`./gradlew :app:assembleRelease -Phyperchad.rustProfile=release`.
