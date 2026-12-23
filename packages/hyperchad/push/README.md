# hyperchad_push

Push notifications for a HyperChad app's server. A phone registers with a push
provider through `hyperchad_notifications` and hands the server a
`Registration` (provider and token); the server sends a `Message` with `Push`,
which picks the `Backend` for the registration's provider.

```rust
let push = Push::new().with_backend(hyperchad_push::fcm::Fcm::from_service_account(&key_json)?);
let gone = push.send_all(&registrations, &Message {
    title: Some("Your turn".into()),
    page: Some("/games/42".into()),
    ..Message::default()
}).await;
// forget `gone`: those phones uninstalled the app or got new tokens
```

Backends:

- `fcm` (default feature): Firebase Cloud Messaging, as a Firebase project's
  service account (its JSON key).
- Anything else: implement `Backend` for the provider's name (`apns`,
  `unifiedpush`, …) and add it with `Push::with_backend`.

A message's fields travel in its data, where the phone's
`hyperchad_notifications` reads them: with a `title`, it shows a notification
even when the app isn't running, in its `channel`, its tap opening its `page`.
