# MoosicBox Direct Connection

Connects the MoosicBox app to a server directly, encrypted end to end, over
[`switchy_connect`](../switchy/connect). It carries whatever the app speaks
with its server (HTTP and WebSockets) as plain byte streams.

It's experimental, and stands beside the tunnel. See
[the design](../../spec/p2p/app-to-server.md) for what works so far.

## Usage

The server lets the devices it knows reach its HTTP service:

```rust,ignore
let server = DirectServer::start(server_key, network, devices, http_service_addr);
```

The app opens a connection, and uses its address as the server's:

```rust,ignore
let client = DirectClient::new(app_key, network);
let connection = client.open(server_addr).await?;
let api_url = connection.url(); // http://127.0.0.1:<port>
```

`network` is any `switchy_connect` backend, such as a simulated or an iroh
endpoint. It must have the same key as the server or client it's given to.

## Security

- Both ends prove their keys, and only the two of them can read the traffic. A
  relay between them sees encrypted data.
- A server refuses devices it doesn't know before they can send anything.
- Requests reach the HTTP service from the server's own machine. The service
  must not take them for requests of a program there: give them a listener of
  their own, as `moosicbox_server` does.
- Every program on the app's device can use the connection's local address, as
  it could use the server on a home network. It gets no sign-in with it.
