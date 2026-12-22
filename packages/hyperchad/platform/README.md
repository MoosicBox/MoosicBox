# hyperchad_platform

The channel between a HyperChad app's Rust and its platform plugins, the
Kotlin and Swift that do what only the platform can: a media session and the
lock screen's controls, say.

```rust
// Rust → platform: a message to the plugin `media_session`.
hyperchad_platform::send("media_session", "update", &state);

// Platform → Rust: the plugin's events.
hyperchad_platform::on_event("media_session", |event, payload| { /* … */ });
```

On Android the plugins are Kotlin classes implementing
`com.hyperchad.platform.HyperChadPlugin` (the toolkit's `platform` module); on
iOS, Swift classes implementing `HyperChadPlugin`. `hyperchad-app` (the app
builder, `packages/hyperchad/app_cli`) finds the plugins in an app's
dependencies and puts them in the app it builds.
