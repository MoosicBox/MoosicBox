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
