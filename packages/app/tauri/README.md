# MoosicBox Tauri Desktop Application

![MoosicBox](https://github.com/MoosicBox/Files/blob/master/animation.gif?raw=true)

## Android

The Android app runs on Android 14 (API level 34) and newer and targets
Android 16 (API level 36). It builds against compile SDK 36, build tools
35.0.0 and NDK r30 (`30.0.16248370`), which are set in
`src-tauri/gen/android/app/build.gradle.kts`.

`nix develop .#android` provides that SDK and NDK and sets `ANDROID_HOME`
and `NDK_HOME` for `tauri android build`.
