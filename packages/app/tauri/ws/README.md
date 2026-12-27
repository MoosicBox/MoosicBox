# MoosicBox Tauri WebSocket

WebSocket client implementation for MoosicBox Tauri applications.

## Overview

The MoosicBox Tauri WebSocket package provides:

- **WebSocket Client**: Tauri-specific async WebSocket client with message handling
- **Real-time Communication**: Live updates and messaging for Tauri applications
- **Connection Management**: Automatic reconnection, also when the server stops answering,
  the computer slept or the network changed
- **One Outbox**: What is sent while there is no connection goes out over the next one,
  unless it waited for more than 30 seconds or two connections ended on it. The server
  confirms what it has; through a tunnel, that's the tunnel's server
- **Private CAs**: Trusts the operating system's certificate store and extra certificates
- **Cancellation Support**: Graceful shutdown via cancellation tokens

## Installation

Add this to your `Cargo.toml`:

```toml
[dependencies]
moosicbox_app_ws = { path = "../app/tauri/ws" }
```

## Usage

### Creating a WebSocket Client

```rust
use moosicbox_app_ws::{WsClient, WsMessage};
use switchy_async::sync::mpsc;

let (client, handle) = WsClient::new("ws://localhost:8080".to_string());
let (tx, mut rx) = mpsc::unbounded();

// Start the WebSocket connection
client.start(
    None,                    // client_id
    None,                    // signature_token
    "default".to_string(),   // profile
    || println!("Connected"),
    tx,
).await?;
```

### Sending Messages

```rust
use moosicbox_app_ws::WebsocketSender;

// Send text message
handle.send("Hello, server!").await?;

// Send ping
handle.ping().await?;
```

### Closing the Connection

```rust
handle.close();
```

## API

### `WsClient`

- `new(url: String) -> (Self, WsHandle)`: Creates a new WebSocket client and handle
- `with_outbox(url: String, outbox: Outbox) -> (Self, WsHandle)`: The same, sending what is in `outbox`
- `with_root_certificates(certificates: Vec<Vec<u8>>) -> Self`: Trusts these CAs (DER) as well
- `with_cancellation_token(token: CancellationToken) -> Self`: Sets a custom cancellation token
- `start(...)`: Starts the WebSocket connection with automatic reconnection

### `open(request: Request, extra_roots: &[Vec<u8>]) -> Result<WebSocket, Error>`

Opens another WebSocket of the server, with the same trust in certificates.

### `WsHandle`

- `close()`: Closes the WebSocket connection
- `queue(message: OutgoingMessage)`: Sends a message, which may replace others that wait
- Implements `WebsocketSender` trait

### `WebsocketSender` trait

- `async fn send(&self, data: &str) -> Result<(), WebsocketSendError>`: Sends a text message
- `async fn ping(&self) -> Result<(), WebsocketSendError>`: Sends a ping message

### `WebsocketSendError` enum

- `TooLarge(usize)`: Returned for a message over `MAX_MESSAGE_SIZE` (8 MiB)
- `Unknown(String)`: Returned when a send or ping operation fails

### `ConnectWsError` enum

- `Unauthorized`: Returned by `WsClient::start` when the server rejects the WebSocket handshake with HTTP 401
- `MessageTooLarge`: Returned by `WsClient::start` when the server sends more than 64 MiB at once

### `WsMessage` enum

- `TextMessage(String)`: Text message
- `Message(Bytes)`: Binary message
- `Ping`: Ping message
