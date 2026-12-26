# MoosicBox Tunnel Sender

Basic WebSocket tunnel communication library for the MoosicBox ecosystem, providing simple message passing and data streaming capabilities over WebSocket connections.

## Features

- **WebSocket Communication**: Basic WebSocket-based messaging
- **Message Types**: Support for text, binary, ping/pong, and frame messages
- **Error Handling**: Basic error types for tunnel operations
- **Tunnel Request Processing**: Handling of tunnel-based HTTP-like requests
- **Audio Streaming Support**: Backend support for streaming audio through tunnels

## Installation

Add this to your `Cargo.toml`:

```toml
[dependencies]
moosicbox_tunnel_sender = "0.1.4"
```

## Usage

### Basic Message Types

```rust
use moosicbox_tunnel_sender::TunnelMessage;
use bytes::Bytes;

// Different message types supported
let text_msg = TunnelMessage::Text("Hello".to_string());
let binary_msg = TunnelMessage::Binary(Bytes::from(b"data".to_vec()));
let ping_msg = TunnelMessage::Ping(vec![1, 2, 3]);
let pong_msg = TunnelMessage::Pong(vec![4, 5, 6]);
let close_msg = TunnelMessage::Close;
// Frame messages are also supported for low-level WebSocket operations
// let frame_msg = TunnelMessage::Frame(frame);
```

### Error Handling

```rust
use moosicbox_tunnel_sender::{SendBytesError, SendMessageError, TunnelRequestError};

// Handle different error types
match send_result {
    Err(TunnelRequestError::BadRequest(msg)) => {
        eprintln!("Bad request: {}", msg);
    }
    Err(TunnelRequestError::NotFound(msg)) => {
        eprintln!("Not found: {}", msg);
    }
    Err(TunnelRequestError::InternalServerError(err)) => {
        eprintln!("Server error: {}", err);
    }
    Ok(response) => {
        println!("Success!");
    }
}
```

### Tunnel Sender

The `TunnelSender` is the main component for establishing and managing tunnel connections. It returns a handle for controlling the connection.

```rust
use moosicbox_tunnel_sender::sender::TunnelSender;
use switchy_database::config::ConfigDatabase;

// ConfigDatabase is typically obtained from dependency injection
// or created from an Arc<Box<dyn Database>>
fn setup_tunnel(config_db: ConfigDatabase) {
    // Create a tunnel sender and get a handle for control
    let (sender, handle) = TunnelSender::new(
        "https://example.com".to_string(),
        "wss://example.com/tunnel".to_string(),
        "client-id".to_string(),
        "access-token".to_string(),
        config_db,
    );

    // Connect, and receive messages from the tunnel server
    let messages = sender.start();

    // Answer them (in an async context); see below
    // sender.serve(8000, messages, ...).await;

    // Close the tunnel when done
    handle.close();
}
```

The handle turns the tunnel on and off with `enable()` and `disable()`, and
points it at another tunnel server with `set_target(...)`: a connected tunnel
disconnects and connects to the new one. `TunnelSender::with_target(None, ...)`
makes a tunnel that waits for a tunnel server to be set.

The `settings` module keeps those choices in the config database, in the
`tunnel_settings` table, with `get_tunnel_settings` and `set_tunnel_settings`.

### Answering What Comes In

`TunnelSender::serve(...)` answers everything `start()` receives, until the
tunnel is closed:

```rust
let messages = sender.start();

// Requests the tunnel can't answer itself go to the server on port 8000.
// Commands reach the clients that aren't connected through the tunnel through
// the `WebsocketSender` that the closure returns.
sender
    .serve(8000, messages, move || {
        let local = local.clone();
        async move { Some(local) }
    })
    .await;
```

- HTTP requests are answered at the same time, and each one gets an answer: its
  response, an error status, or the end of a response that is cut short
- The commands of one WebSocket client run one after the other, in the order
  they were sent. Other clients don't wait for them. One that takes over 2
  minutes is given up, so the ones after it get their turn

It is made of `TunnelSender::tunnel_request(...)`, `TunnelSender::ws_request(...)`
and `TunnelSender::abort_request(request_id)`, which can also be used alone.
`TunnelSenderHandle::add_player_action(id, action)` registers the player actions
that WebSocket commands use.

### Staying Connected

The tunnel connects again by itself:

- A connection without any sign of life for 20 seconds is closed. One that is
  lost is opened again at once, and then every 5 seconds until it works
- The signature token is replaced after 7 days, half of its life, and at once if
  the tunnel server refuses it
- Requests that were being answered are stopped, since the tunnel server has
  told their clients already

`TunnelSender::with_timing(TunnelTiming { .. })` changes these times.

The WebSocket trusts the certificate authorities the operating system trusts,
and those in the PEM file that `TUNNEL_CA_FILE` names, except on Android, where
the file has no effect on it.

### Which Messages Go First

Everything the tunnel sends shares one WebSocket connection. While it's busy,
waiting messages queue up, and a `PriorityPolicy` picks which goes next. Each
message has a `TrafficClass`:

- `control`: pings that keep the connection alive
- `ws`: WebSocket events, such as playback updates, and replies to WebSocket requests
- `api`: HTTP responses that aren't pictures or audio
- `image`: album and artist pictures
- `audio`: tracks being played or downloaded

The default policy sends them in that order, so a large file transfer doesn't
hold up live updates. Within a class, smaller messages go first, except for
pings and WebSocket events, which keep their order. HTTP responses are split
into numbered packets that the tunnel server puts back in order, so sending them
out of order is safe.

Of each HTTP response, up to 256 KiB wait at a time. Large downloads then share
the connection instead of waiting for each other, and aren't read into memory
faster than they are sent.

```rust
use moosicbox_tunnel_sender::priority::PriorityPolicy;

// Audio first, then WebSocket events, then the rest in the default order
let policy: PriorityPolicy = "audio,ws".parse()?;
// Or only by size, smallest first, whatever the class
let policy = PriorityPolicy::size_only();

let sender = sender.with_priority_policy(policy);
```

The library also provides:

- `TunnelSenderHandle`: Handle for controlling active tunnel connections
- `TunnelWebsocketSender`: Routes WebSocket messages through tunnel connections

## Error Types

The library provides several error types for different failure scenarios:

- `SendBytesError`: Errors when sending binary data
- `SendMessageError`: Errors when sending messages
- `TunnelRequestError`: Comprehensive error type for tunnel requests including:
    - Bad requests
    - Not found errors
    - Invalid queries
    - Timeouts
    - WebSocket message errors
    - I/O errors
    - JSON serialization errors

## Dependencies

This library integrates with other MoosicBox components:

- `moosicbox_music_api`: For music API integration
- `moosicbox_music_models`: For audio format and source types
- `moosicbox_ws`: For WebSocket message handling
- `tokio-tungstenite`: For WebSocket frame support
