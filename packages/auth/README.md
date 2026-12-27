# MoosicBox Authentication

Signing devices in to a MoosicBox server: pairing, access and refresh tokens,
and the middleware that checks them, alongside the older client registration
and magic tokens.

## Overview

The MoosicBox Auth package provides:

- **Device Sign-in**: Pair devices, hand out and refresh tokens, sign devices out
- **Client Registration**: Register clients and manage access tokens
- **Signature Token Fetching**: Retrieve signature tokens for secure operations
- **Request Authorization**: Basic request authorization middleware
- **Database Integration**: Store and retrieve client credentials
- **API Endpoints**: Optional REST API for magic token management (requires `api` feature)

## Device sign-in

Devices sign in to a server by pairing, and get short-lived access tokens
plus refresh tokens. It's built for the fewest steps: a new device shows a
code, and you approve it with one tap from a device that's already signed in.

### Pairing

Pairing follows the OAuth 2.0 Device Authorization Grant (RFC 8628):

1. The new device sends `POST /auth/device/code` with its `name` (form or
   JSON). The server answers with a secret `device_code`, a short `user_code`
   such as `BCDF-GHJK`, `expires_in` (10 minutes) and `interval` (3 seconds).
2. The device shows the `user_code` and sends `POST /auth/token` with
   `grant_type=urn:ietf:params:oauth:grant-type:device_code` and the
   `device_code` every `interval` seconds. Until it's approved the answer is
   `400 {"error": "authorization_pending"}`; asking sooner than the interval
   gets `slow_down` and adds 5 seconds to it.
3. On a signed-in device, `GET /auth/devices` lists the waiting devices with
   their codes, and `POST /auth/devices/pending/{user_code}/approve` (or
   `/deny`) answers one. You check the code matches what the new device
   shows, so a stranger's request can't be approved by mistake.
4. The new device's next token request gets its tokens.

A pairing request is approved at once, without a signed-in device, when:

* no device is signed in, and it comes straight from the server's own network
  (a loopback, private or link-local address, with no `Forwarded`,
  `X-Forwarded-For` or `X-Real-IP` header and not through the tunnel), or
* it gives the one-time setup code the server logs at startup as
  `setup_code`. Five wrong codes make the server log a new one.

The first device becomes the server's owner, and only one does, even if two ask
at once. That applies again if every device is signed out.

The server doesn't take a new device for its owner until every other one is
signed out on the server, even if their apps forgot their tokens or these
expired. So when all of them are lost, nobody can approve a new one. The setup
code still works then, as does a link from `moosicbox-server sign-in-link`:
whoever reads the server's log or files can't be locked out. The server logs the
code whenever it requires sign-in. When wrong codes of others keep the setup
code blocked, `moosicbox-server sign-in-link` still works.

### Tokens

Access tokens are PASETO `v4.public` tokens: an Ed25519 signature over
`{"sub": <device id>, "iat": ..., "exp": ...}`, with the signing key's ID in
the footer and `moosicbox:device-access-token` as the implicit assertion.
They last an hour.

PASETO was picked over JWT because the token can't name its own algorithm.
`v4.public` always means Ed25519, so there's no `alg` header to downgrade to
`none` or switch to HMAC with the public key, and nothing to pin or get
wrong. JWT can be made safe by pinning `EdDSA`, but that's one more rule
every verifier has to remember.

Refresh tokens are 256 random bits from the operating system and are stored
only as SHA-256 hashes. Each works once: `POST /auth/token` with
`grant_type=refresh_token` marks it used and hands out a new access token and
refresh token. A used refresh token coming back means someone has a copy, so
the server signs that device out and both copies stop working (reuse
detection). Refresh tokens expire after 90 days without use, which ends the
device's sign-in. The server looks for that when it starts and every hour. The
device stays in the list, marked as `expired`, until it's signed out.

A device whose connection dropped before the answer to a refresh arrived
would otherwise be signed out when it tries again. So for 2 minutes after a
refresh, the refresh token used for it works once more, as long as nothing
was refreshed since. The tokens from the lost answer are marked used rather
than dropped: if they turn up later, the retry was a copy, and the device is
signed out.

Signing a device out (`DELETE /auth/devices/{id}`) takes effect at once: the
server keeps its signed-in devices in memory and checks every access token
against them, and deletes the device's refresh tokens. The device's row
stays, marked as signed out, so you can see who had access.

The list also has the server's access tokens for the tunnel (`shared`), which
everyone who used a magic link through the tunnel, or before links gave each
device its own tokens, has a copy of. Signing one out deletes it, and the
tunnel connects again with a new one, which needs `TUNNEL_ACCESS_TOKEN`.

### Rights

A device has one of three levels, which whoever approves it chooses
(`POST /auth/devices/pending/{code}/approve?rights=PLAYER`):

* `FULL`: everything. The first device, the setup code and sign-in links give
  this, devices from before there were levels have it, and so does an approval
  without a level.
* `PLAYER`: playback, queues and playlists. No settings, scans, sources,
  downloads or devices.
* `LISTEN_ONLY`: see what plays, the queues, the zones and the library, and
  change nothing.

A device with full rights changes the level with `PATCH /auth/devices/{id}`. The
last one with full rights can't be reduced or signed out (`409`). Its sign-in
can still expire. Then the other devices keep their level, and only the setup
code or a link from `moosicbox-server sign-in-link` gives full rights again.
`GET /auth/rights` tells a device its own level. Everyone who uses the server's
access token for the tunnel shares that token's level.

The middleware's `with_rights` says what each route needs. The server's list
(`rights` in `packages/server`) opens routes to limited devices one by one, so a
new route needs full rights. A refused request gets a `403` that says why, and a
refused WebSocket message a `REFUSED` message. An open WebSocket ends within a
second of its device's level changing and of a sign-out. Where sign-in isn't
required, a request without credentials may do everything, as before, but a
limited device that signs in stays limited.

When a device with full rights is reduced or signed out, magic tokens that
nobody used stop working, since it may have made them.

### Requiring sign-in

`DeviceAuthMiddleware` works out who each request is from and puts a
`Principal` in its extensions. Requests sign in with
`Authorization: Bearer <token>`, or an `authorization` query parameter for
images and WebSockets. The token can be:

* a device's access token
* the server's static token (the `static-token-auth` server feature)
* the server's access token for the tunnel (`client_access_tokens`), which magic
  links hand out through the tunnel, and used to hand out everywhere

The server's own requests to itself, such as the tunnel passing on a request
the tunnel server already checked, carry the `moosicbox-internal-auth` header
with a secret made at startup that never leaves the process, and say with
`moosicbox-internal-rights` what they may do. One that doesn't say may only
listen. `internal_headers` makes both.

Whether requests without credentials are turned away is the server's
"Require sign-in" setting (`GET`/`POST /auth/settings`). It's on for new
servers. A server that ran before that was the default stays as it was, and it,
like every open server, says in its log and in the app's settings that everyone
on its network can use it. The server built into the app doesn't require
sign-in by default, since only programs on the same device reach it. Only a
signed-in request can change the setting. A server built with a static token
always requires sign-in. Pairing,
`/auth/token`, exchanging a magic link, `/health`, `/favicon.ico` and the API
documentation (`/openapi/`) never need it.

Handlers that would let others in for good take `SignedInOrBuiltIn`, which needs
a signed-in request even when the server doesn't require sign-in: creating
magic links, and changing the tunnel. A request from the server's own machine
isn't enough, since a proxy there makes every request look like that. Only a
server built into an app takes them from programs on the same machine.

Whoever can use the server's files signs a device in with a link from
`moosicbox-server sign-in-link`, which writes it to the config database.

Until a server has a signed-in device, the first app on its network becomes the
owner, so pair your own first.

### UPnP renderers

A renderer can only fetch the address it's given, so it can't sign in. The
player that uses it has the server sign the addresses of the track and its
cover first (`POST /auth/media-urls`, signed in only). Whoever has a signed
address can read that one file for 12 hours: the renderer fetches it again when
it seeks or plays on after a pause. The token in it covers the whole address, so
it opens no other file, and it only counts for `GET` and `HEAD` requests below
`/files/`, never for controlling the server.

### Migrating

Nothing changes for existing installs until you turn on "Require sign-in":
static tokens, magic links and access tokens pasted into the app keep
working, before and after.

To move to device sign-in:

1. Update the server and the app. The app pairs when it connects during
   setup, or from "Pair this app" next to the connection in Settings. On a
   server with no signed-in devices, the first app on its network becomes the
   owner without any code.
2. Pair your other apps, approving each from Settings, then Devices, on one
   that's signed in.
3. Turn on "Require sign-in" in Settings, under Devices.

A magic link signs one device in with tokens of its own, like pairing does.
Through the tunnel it hands out the server's access token for the tunnel
instead: the tunnel server checks that itself and doesn't pass `Authorization`
headers on.

### Security notes

* Secrets are compared in constant time: the setup code, user codes, the
  static token, the tunnel's access tokens and the internal secret. Device codes and
  refresh tokens are looked up by their SHA-256 hash, so their value is never
  compared directly.
* Tokens, device codes and setup codes come from the operating system's
  random number source, and token answers carry `Cache-Control: no-store`.
* Credentials only travel in headers or the URL, never in cookies, so a page
  on another site can't make a browser send them: there's nothing for
  cross-site request forgery to use.
* Any device with full rights can approve new devices, change what others may do,
  sign devices out and change whether sign-in is required: the owner is the
  first device, not an admin.
* Pairing is limited to 20 waiting requests, 3 from one address, each for 10
  minutes. Polling faster than the interval is slowed down. After 5 wrong
  setup codes the server makes a new one and takes none for a minute.
* The signing key is kept in the config database, like the server's other
  secrets: anyone who can read that database can sign tokens.
* Access tokens in query parameters can end up in logs, so they last only an
  hour.

### Not done yet

* Passkeys (WebAuthn) for signing in from a browser without a device to
  approve from.
* Showing a QR code for the pairing code.
* Device sign-in through the tunnel: the tunnel server would need to pass on
  `Authorization` headers and accept the server's tokens.

## Features

### Core Authentication Functions

- **Client ID Generation**: Generate unique client identifiers as UUIDs
- **Token Management**: Store and retrieve client access tokens from database
- **Signature Token Access**: Fetch signature tokens for secure operations

### Request Authorization

- **Non-Tunnel Authorization**: Validate that requests are not from tunnel services
- **Header-Based Auth**: Check user agent headers for authorization

### API Endpoints (requires `api` feature, enabled by default)

- **GET /magic-token**: Sign a device in with a magic token
- **POST /magic-token**: Create a new magic token
- Magic tokens expire after 1 day and are single-use (deleted when used)

## Installation

Add this to your `Cargo.toml`:

```toml
[dependencies]
moosicbox_auth = "0.5.0"
```

### Available Features

- `api` (default): Enables API endpoints for magic token management
- `openapi` (default): Enables OpenAPI/utoipa documentation support
- `fail-on-warnings`: Enables strict compilation warnings

To use without API endpoints:

```toml
[dependencies]
moosicbox_auth = { version = "0.5.0", default-features = false }
```

## Usage

### Client Registration and Token Management

```rust
use moosicbox_auth::{get_client_id_and_access_token, AuthError};
use switchy_database::config::ConfigDatabase;

async fn register_client(db: &ConfigDatabase) -> Result<(), AuthError> {
    let host = "https://api.example.com";

    // Get or create client credentials
    let (client_id, access_token) = get_client_id_and_access_token(db, host).await?;

    println!("Client ID: {}", client_id);
    println!("Access Token: {}", access_token);

    Ok(())
}
```

### Using API Endpoints

The package provides REST API endpoints when the `api` feature is enabled (default). To use these endpoints in your Actix Web application:

```rust
use actix_web::{App, HttpServer, web};
use moosicbox_auth::api::bind_services;

#[actix_web::main]
async fn main() -> std::io::Result<()> {
    HttpServer::new(|| {
        App::new()
            .service(
                bind_services(web::scope("/auth"))
            )
    })
    .bind(("127.0.0.1", 8080))?
    .run()
    .await
}
```

This enables:

- `GET /auth/magic-token?magicToken=<token>&name=<name>` - Sign a device in with a magic token
- `POST /auth/magic-token?host=<host>` - Create a new magic token (signed in)

### Signature Token Retrieval

```rust
use moosicbox_auth::fetch_signature_token;

async fn get_signature_token() -> Result<(), Box<dyn std::error::Error>> {
    let host = "https://api.example.com";
    let client_id = "your-client-id";
    let access_token = "your-access-token";

    // Fetch signature token for secure operations
    match fetch_signature_token(host, client_id, access_token).await? {
        Some(signature_token) => {
            println!("Signature token: {}", signature_token);
        }
        None => {
            println!("No signature token available");
        }
    }

    Ok(())
}
```

### Request Authorization Middleware

```rust
use moosicbox_auth::NonTunnelRequestAuthorized;
use actix_web::{web, HttpResponse, Result};

// Handler that requires non-tunnel authorization
async fn protected_handler(_auth: NonTunnelRequestAuthorized) -> Result<HttpResponse> {
    Ok(HttpResponse::Ok().json("Access granted"))
}

// The middleware automatically checks the User-Agent header
// and rejects requests from "MOOSICBOX_TUNNEL"
```

## Database Schema

The package uses the following database tables:

### Device sign-in

- `auth_signing_keys`: the Ed25519 keys access tokens are signed with
- `auth_devices`: paired devices, with `owner`, `created`, `last_used` and
  `revoked` (set when a device is signed out)
- `auth_refresh_tokens`: SHA-256 hashes of refresh tokens, their device,
  `expires`, and `used` once exchanged
- `auth_settings`: whether the server requires sign-in

### `client_access_tokens`

- `client_id`: String - The unique client identifier
- `token`: String - The access token for the client
- `expires`: Optional timestamp - Token expiration time
- `updated`: Timestamp - Last update time

### `magic_tokens` (requires `api` feature)

- `magic_token`: String - The magic token UUID
- `expires`: Timestamp - Expiration time (1 day from creation)

## HTTP Integration

- Actix Web request extractor for authorization
- User-Agent based request filtering
- Header validation and parsing

## Error Handling

The package provides comprehensive error handling through the `AuthError` enum:

- `DatabaseFetch`: Database operation errors
- `Parse`: JSON parsing errors
- `Http`: HTTP request errors
- `RegisterClient`: Client registration failures
- `Unauthorized`: Authorization failures

## Environment Variables

- `TUNNEL_ACCESS_TOKEN`: Required for client registration with tunnel services

## Security Considerations

- Client IDs are generated as UUIDs for uniqueness
- Magic tokens are UUIDs for temporary authentication (when using API endpoints)
- Magic tokens expire after 1 day and are single-use (deleted when used)
- Access tokens are managed securely in the database
- Request filtering prevents tunnel service abuse via User-Agent checking
- The `NonTunnelRequestAuthorized` extractor blocks requests with User-Agent "MOOSICBOX_TUNNEL"
