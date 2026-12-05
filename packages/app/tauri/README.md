# MoosicBox Tauri Desktop Application

![MoosicBox](https://github.com/MoosicBox/Files/blob/master/animation.gif?raw=true)

## Android

The Android app runs on Android 14 (API level 34) and newer and targets
Android 16 (API level 36). It builds against compile SDK 36, build tools
35.0.0 and NDK r30 (`30.0.16248370`), which are set in
`src-tauri/gen/android/app/build.gradle.kts`.

`nix develop .#android` provides that SDK and NDK, Rust with the Android
targets, Node and pnpm, and sets `ANDROID_HOME` and `NDK_HOME`. Build an APK
the way the release workflow does:

```sh
nix develop .#android
cd packages/app/tauri
pnpm install
pnpm tauri android build --features android,bundled
```

Add `--debug` for a debug build, and `--apk --target x86_64` to build only
the APK for an emulator. Release builds are signed only when
`src-tauri/gen/android/key.properties` exists.

To try a debug APK without a phone, `nix develop .#android-emulator` adds the
emulator and an x86_64 Android 16 system image (it needs `/dev/kvm`):

```sh
avdmanager create avd -n moosicbox -k "system-images;android-36;default;x86_64"
emulator -avd moosicbox -no-window -no-snapshot &
adb install src-tauri/gen/android/app/build/outputs/apk/universal/debug/app-universal-debug.apk
```

A debug APK keeps its debug symbols and is about 2 GB, so on the emulator
uninstall the previous build before installing the next.
