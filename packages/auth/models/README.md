# MoosicBox Auth Models

The types devices use to sign in to a `MoosicBox` server, without the
server-side implementation in `moosicbox_auth`.

* Pairing (RFC 8628 device authorization): `DeviceAuthorizationRequest`,
  `DeviceAuthorizationResponse`
* Tokens: `TokenRequest`, `TokenResponse`, `TokenErrorResponse`
* Device management: `Devices`, `Device`, `PendingDevice`, `AuthSettings`

## Installation

```toml
[dependencies]
moosicbox_auth_models = "0.5.0"
```

See `moosicbox_auth`'s README for how pairing and tokens work.
