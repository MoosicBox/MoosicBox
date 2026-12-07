# MoosicBox API Auth

Authentication for MoosicBox media sources, shared by music APIs
(`moosicbox_music_api`) and video APIs (`moosicbox_video_api`).

## Auth kinds

- **Poll** (`auth-poll`): a device authorization the user approves on a
  verification page, optionally finished by pasting the page they land on
- **Username and password** (`auth-username-password`)
- **Secret form** (`auth-secret`): labelled fields the user pastes or types,
  such as a cookies file (multiline) or an API key. Secret values are never
  given back out.

`ApiAuth` tracks a source's sign-in state (`AuthState`) and runs its credential
validation, sign-out, and account hooks.

## Installation

```toml
[dependencies]
moosicbox_api_auth = { version = "0.5.0", features = ["auth-secret"] }
```

## Usage

```rust
use moosicbox_api_auth::{
    ApiAuth,
    secret::{SecretAuth, SecretField},
};

let cookies = SecretAuth::builder()
    .with_instructions("Paste a cookies.txt exported from a signed-in browser")
    .with_field(SecretField::new("cookies", "Cookies").multiline())
    .with_handler(|values| async move { Ok(values.contains_key("cookies")) })
    .build()
    .unwrap();

let auth = ApiAuth::builder().with_auth(cookies).build();
assert!(auth.as_secret().is_some());
```

## Features

- `all-auth` (default): every auth kind
- `auth-poll`, `auth-username-password`, `auth-secret`: one auth kind each
- `fail-on-warnings`: deny warnings
