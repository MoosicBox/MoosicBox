# hyperchad_notifications_fcm

Firebase Cloud Messaging as a push provider for `hyperchad_notifications`,
on Android. Add the crate to the app; `hyperchad-app` puts its Kotlin in the
app, and `hyperchad_notifications::register_push()` registers the device with
Firebase (provider `fcm`). The server sends to the token with `hyperchad_push`
(feature `fcm`).

Firebase's project comes from the app's manifest, as Firebase's own Gradle
plugin would write it from `google-services.json`:

```toml
[package.metadata.hyperchad.app.android.strings]
google_app_id       = "1:1234567890:android:0123456789abcdef"
gcm_defaultSenderId = "1234567890"
google_api_key      = "AIza…"
project_id          = "my-project"
```

These identify the app to Firebase and ship in every APK; they aren't
secrets. The server's service account key is.
