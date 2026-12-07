# Switchy Connect

Connect to hosts by identity over whatever reaches them: hole-punched
peer-to-peer paths, relays, LAN sockets, or any other transport a backend
provides. A `Link` to a peer carries independent streams and moves to a
better route (by a configurable `RoutePolicy`) without breaking the streams
already open.
