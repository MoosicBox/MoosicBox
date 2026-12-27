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
sent a request, and doesn't need to: the token says so. So a device has the same
rights over a direct connection as over the network. As there, whoever sends no
token may do everything on a server that doesn't require sign-in.

Signing a device out ends both. The server revokes its tokens, removes its key
from the devices it knows, and closes its link, which ends the streams on it.
The link must be closed because a key is only checked when a link connects. See
[The end of a sign-in](#the-end-of-a-sign-in).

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

## Pairing

A device exchanges keys with the server **after** it signed in, not as part of
it. It sends its public key with its access token, and gets the server's public
key and port:

```text
PUT /direct-connection/device-key
{"publicKey": "<64 hex digits>", "signature": "<128 hex digits>"}

{"publicKey": "<64 hex digits>", "port": 8000}
```

So every way to sign in works for it, now and later, and devices that signed in
before needn't do so again.

- **It must reach the server itself**, such as on the home network. It doesn't
  work through the tunnel: the server takes those requests for its own
  (`Internal`), since the tunnel server already checked them, and doesn't learn
  which device sent them. Passing on the device's identity is a change of the
  tunnel for later.
- The server's key can be trusted as much as the connection it came over. Over
  plain HTTP, someone on the same network who can change traffic could put their
  own key there, as they could take the access token.
- Every signed-in device can send its key, whatever its rights. Other
  credentials, such as the static token, can't: they name no device that could
  be signed out.
- **The device proves that the key is its own**: the signature is its ID on the
  server, signed with the secret key
  (`moosicbox_direct_connection::pairing::DeviceKey`). So no device can take
  another one's key.
- **The app makes a separate key for each server.** The signature doesn't say
  which server it's for. If the app used one key everywhere, the operator of one
  server could give a device the ID that they have on a second one, and use the
  signature to register the app's key there as their own device. Separate keys
  also keep servers from finding out that they have the same app.
- A device has one key, and sending another one replaces it, which the server
  logs as a warning. If an earlier sign-in has the key, it moves to the new one,
  since both are the same app. So an app can keep its key for a server when it
  signs in there again.
- When the server answers `UnknownDevice` to a device that is still signed in,
  the device sends its key again. That also undoes a replacement by someone who
  got hold of its access token.
- The server makes its own key the first time, and keeps it in its config
  database, with the devices' keys.

### The end of a sign-in

A device can't connect anymore, and its links are closed, once

- someone removes it from the list of devices, or it signs itself out;
- its refresh token is used twice, which means it was copied;
- its sign-in expires, 90 days after it last asked for new tokens. Every server
  looks for those when it starts, and every hour, whether it takes direct
  connections or not. They stay in the list of devices, marked as expired, until
  someone removes them, and count as devices there, so that a server nobody used
  for long doesn't take the next device on its network for its owner. If only
  the server's clock was wrong, they're signed in again once it's right, and
  send their keys again.

New links are refused at once. The ones it has are closed half a second later,
so that a device that signs itself out over a direct connection gets the answer.
On a slow connection that may not be enough: an app that asked for this takes
`UnknownDevice` for a yes.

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

The same goes for `ConnectionConfig::server_scope`, which tells whether the app
moved to another server. It goes by the address now, so a move between the
tunnel and a direct connection would count as one: the app would stop its
players and show itself full rights until the server answers. With the key it's
the same server, so the players go on and the rights stay. The app asks for its
rights again over the new connection, and the server checks each request itself
either way.

## What doesn't work

**Casting from the app to UPnP players.** The app gives them its server's URL to
load music from. The local address of a direct connection means the player
itself to them, and only programs on the app's device can reach it. It won't
work until the server gives such players an address of its own.

## Settings

The server reads this from its environment:

| Variable             | Description                        | Default |
| -------------------- | ---------------------------------- | ------- |
| `DIRECT_CONNECTIONS` | `true` turns direct connections on | off     |

Only servers built with the `direct-connections` feature have it, which isn't a
default. Without the setting, the endpoint for pairing answers with a 503.
Devices reach the server on the UDP port with the number of its HTTP port, so
whoever knows the server's address knows this one too.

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
3. **Pairing.** Done: the server and its signed-in devices exchange keys, and
   the end of a device's sign-in removes its key and closes its link.
4. **In the app.** Exchanging keys with the servers it's signed in to,
   connections and sign-ins stored by the server's public key, a setting, and a
   connection that tries the home network, a direct route and the relay, and
   moves between them without a break.
5. **Our own relay** (`switchy_relay`), on the host of the tunnel server.

Browsers can't take part directly, so the web app keeps the tunnel.

## Open

- Restoring a backup of the config database brings back the keys it had. As with
  sign-ins, they count once the server starts again.
- After a server stops without telling its devices, the app takes a while to
  notice: up to 15 seconds, or 30 in the simulator.
- The simulated server doesn't take WebSockets. The test with the real server
  covers them.
- A server that runs with TLS isn't affected: devices use the listener of their
  own, without it, inside the encrypted link.
