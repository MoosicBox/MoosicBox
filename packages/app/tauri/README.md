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

### Running it on an emulator

`scripts/android.sh` runs a debug build on a local headless emulator and lets a
person or an agent see and drive it. It enters `nix develop .#android-emulator`
by itself (the emulator and an x86_64 Android 16 system image on top of the
Android shell; it needs `/dev/kvm`):

```sh
scripts/android.sh start        # boot the emulator (target/android/avd)
scripts/android.sh install      # debug x86_64 APK (--features android,bundled), installed
scripts/android.sh launch
scripts/android.sh screenshot   # prints the PNG path
scripts/android.sh ui           # visible elements and their tap coordinates
scripts/android.sh tap --text "Settings"
scripts/android.sh logcat       # the app's lines and crashes
scripts/android.sh devtools     # the WebView's devtools on localhost:9222
scripts/android.sh stop
```

`install` takes other build arguments in place of the default features, for
example `scripts/android.sh install --features android`. A MoosicBox server on
this machine is `10.0.2.2` from inside the emulator.

A debug APK keeps its debug symbols and is about 2 GB, so `install` removes the
previous build before installing the next.
