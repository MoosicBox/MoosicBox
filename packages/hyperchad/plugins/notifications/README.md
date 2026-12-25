# hyperchad_notifications

Notifications for a HyperChad app on Android and iOS, shown by the app or
pushed to the phone by its server.

```rust
use hyperchad_notifications::{Channel, Event, Importance, Notification};

hyperchad_notifications::define_channel(&Channel {
    id: "messages".into(),
    name: "Messages".into(),
    importance: Importance::High,
    ..Channel::default()
});
hyperchad_notifications::on_event(|event| match event {
    // Hand the registration to the app's server, which pushes to it with
    // `hyperchad_push`.
    Event::Registered(registration) => { /* … */ }
    _ => {}
});
hyperchad_notifications::request_permission();
hyperchad_notifications::register_push();

hyperchad_notifications::show(&Notification {
    id: "chat-7".into(),
    title: "New message".into(),
    page: Some("/chats/7".into()), // its tap opens this page
    channel: Some("messages".into()),
    ..Notification::default()
});
```

## Push providers

Push reaches the phone through a provider. On iOS that's Apple's push service,
built in (`apns`). On Android, the app depends on a provider plugin, such as
`hyperchad_notifications_fcm` (Firebase Cloud Messaging); a provider is a
plugin whose Kotlin implements `com.hyperchad.notifications.PushProvider` and
names this plugin in its `plugins`.

A pushed message's data says what to show: `title` (without one, nothing
shows, and the app just gets the message), `body`, `page`, `channel`, `id`
and `group`, the fields of a `Notification`. A message whose data has `clear`
instead clears the notification with that id, without showing anything.

## Clearing notifications

A notification goes away once it has done its job:

- when the user taps it;
- when the app shows the page it opens, however the user got there (turn this
  off with `clear_on_page_shown(false)`);
- when the server pushes a `clear` message for it (`hyperchad_push`'s
  `Message::clear`), for when the user acted on it somewhere else, such as on
  the web.

## On the phone

The crate is a platform plugin (`hyperchad_platform`): its `android` and `ios`
folders hold the Kotlin and Swift, which `hyperchad-app` puts in the apps that
depend on it. An Android app gives notifications their status bar icon with
`notification-icon` (an SVG or PNG, white on transparent) under
`[package.metadata.hyperchad.app.android]`; otherwise they use its launcher
icon.
