# hyperchad_media_session

The phone's media controls for a HyperChad app: Android's media notification
and lock screen (a Media3 session in a foreground service, which keeps
playback going in the background) and iOS's Now Playing.

```rust
hyperchad_media_session::update(&Update { playing: Some(true), ..Update::default() });
hyperchad_media_session::on_command(|command| match command { /* … */ });
```

The crate is a platform plugin (`hyperchad_platform`): its `android` and `ios`
folders hold the Kotlin and Swift, which `hyperchad-app` puts in the apps that
depend on it.
