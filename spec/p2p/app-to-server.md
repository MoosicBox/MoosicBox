# Direct Connections Between App and Server

The app reaches its server directly, encrypted between the two devices, over
`switchy_connect`. This stands beside the tunnel, as an experiment that is off
until it's turned on.

## How it works

```text
app's device                                  server's machine
┌──────────────────────────┐                  ┌───────────────────────────┐
│ requests, WebSocket,     │                  │ HTTP service, on a        │
│ players                  │                  │ listener for devices only │
│   │ http://127.0.0.1:<p> │                  │   ▲ 127.0.0.1:<q>         │
│ DirectConnection         │                  │ DirectServer              │
│   └── switchy_connect ───┼── direct, or ────┼───┘                       │
│                          │   through relay  │                           │
└──────────────────────────┘                  └───────────────────────────┘
```

- **One link, many streams.** App and server keep one link. Each connection
  the app makes to the local address is a stream of its own on it
  (`switchy_connect`'s forwards). Streams go on when the link moves to another
  route, so music doesn't break off.
- **Bytes, not messages.** The link carries HTTP and WebSockets as they are.
  There is no second protocol to keep in step with the API, as the tunnel has.
- **A local address in the app.** Everything in the app takes a URL: requests,
  the WebSocket, and the players. With an address that stands for the server,
  they work as they are. The address stays the same while the server restarts,
  but each opened connection gets another one, so it can't name the server (see
  [What the app stores](#what-the-app-stores)).
- **Versions.** The protocol of a link names its version (`moosicbox/1`). A
  server refuses versions it doesn't take, and the app then asks for an update
  rather than call the server offline. A server can take several versions while
  devices are updated.
- **Limits.** A device has up to 64 connections at once. Further ones wait until
  one ends.
- **Any network.** `moosicbox_direct_connection` takes a `switchy_connect`
  backend: the simulated one in tests, iroh's in the app and server.

## Who may connect

Each device has a key pair, and is known by its public key. The link proves
both keys, and only the two ends can read it. A relay sees encrypted data. This
is what issue 24 asks for.

A server refuses devices it doesn't know when they connect. The key only admits
a device. Being connected is not being signed in: access tokens stay the
sign-in, the app sends its own as it does now, and the server's "Require
sign-in" applies. The HTTP service can't tell by the connection which device
sent a request, and doesn't need to: the token says so.

Signing a device out ends both. The server revokes its tokens, removes its key
from the devices it knows, and closes its link, which ends the streams on it.
The link must be closed because a key is only checked when a link connects.

Requests from devices reach the HTTP service from the server's own machine.
The server trusts programs there: one may become the owner, create magic links
and change the tunnel. So these requests have a listener of their own, where
each is marked as passed on (`Forwarded`). A mark per listener can't be missed,
while one per connection could be, for a request read after its connection
ended.

### Who can reach the server

A server listens on the address it's set to, as for HTTP. It doesn't ask the
router to open a port to the internet, which iroh does by default: whoever
turns direct connections on for the home network would open the server to
everyone, without being told. To be reached from outside, its owner has to
forward the UDP port at the router. A later setting of its own, off by default
and documented, may let the server ask the router itself.

A device that is refused can still learn the server's own addresses, such as
the ones on the home network. The two ends exchange them as soon as the link is
encrypted, which is before the server looks at who it is.

### Programs on the app's device

Programs on the app's device can use the local address too, as they can use a
server on the home network. They get no sign-in with it.

## What the app stores

The app stores a connection and its sign-in by the server's **public key**, not
by its address. The app keeps sign-ins by address now, which only works for
servers whose address stays the same. A direct connection has another local
address each time it's opened, so by address:

- the app would lose its sign-in when it restarts, or moves between the home
  network and the direct connection, and pair as a new device each time;
- another program that gets an old port could be sent the app's refresh token.

With the key, all ways to a server share one sign-in, as the server built into
the app has one whatever its address (`BUILT_IN_SERVER_SCOPE`). A local address
is never stored.

## What doesn't work

**Casting from the app to UPnP players.** The app gives them its server's URL to
load music from. The local address of a direct connection means the player
itself to them, and only programs on the app's device can reach it. It won't
work until the server gives such players an address of its own.

## Settings

Until pairing exchanges the keys, the server reads them from its environment:

| Variable                     | Description                                           | Default |
| ---------------------------- | ----------------------------------------------------- | ------- |
| `DIRECT_CONNECTIONS`         | `true` turns direct connections on                    | off     |
| `DIRECT_CONNECTIONS_KEY`     | The server's secret key, 64 hex digits                | -       |
| `DIRECT_CONNECTIONS_DEVICES` | Public keys of the devices, separated by commas       | none    |

Only servers built with the `direct-connections` feature have them, which isn't
a default. Devices reach the server on the UDP port with the number of its HTTP
port, so whoever knows the server's address knows this one too.

## Steps

1. **App to server in the simulator.** Done: `moosicbox_direct_connection`, the
   server's setting, and a simulation in which the app's requests reach the
   real server.
2. **Real networks.** Done: iroh on both ends
   (`moosicbox_direct_connection::iroh`). A test starts the real server as a
   process of its own, and reaches it over the machine's network. So far a
   device must know the server's address, and be able to reach it: iroh's public
   relays and address lookup are off, since they would tell others about the
   server. It isn't asked for a port at the router either (see
   [Who can reach the server](#who-can-reach-the-server)).
3. **Pairing.** Exchanges the keys along with the tokens. The server stores the
   device's key, which replaces the environment variables, and signing out
   removes it and closes the device's link.
4. **In the app.** Connections and sign-ins stored by the server's public key, a
   setting, and a connection that tries the home network, a direct route and the
   relay, and moves between them without a break.
5. **Our own relay** (`switchy_relay`), on the host of the tunnel server.

Browsers can't take part directly, so the web app keeps the tunnel.

## Open

- After a server stops without telling its devices, the app takes a while to
  notice: up to 15 seconds, or 30 in the simulator.
- The simulated server doesn't take WebSockets. The test with the real server
  covers them.
- A server that runs with TLS isn't affected: devices use the listener of their
  own, without it, inside the encrypted link.
