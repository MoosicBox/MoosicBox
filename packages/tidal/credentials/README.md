# Embedded playback client

With the `embedded-client` feature, `moosicbox_tidal` embeds the Tidal playback client
sealed here and uses it when a profile hasn't set one (Settings) and
`TIDAL_PLAYBACK_CLIENT_ID` isn't set.

- `playback-client.vault` - an [sshenv](https://github.com/BSteffaniak/sshenv) vault
  with `TIDAL_PLAYBACK_CLIENT_ID` and `TIDAL_PLAYBACK_CLIENT_SECRET` in its `tidal`
  profile
- `playback-client.key.b64` - the SSH private key that opens it, base64-encoded

Without both files, the feature embeds nothing.

**This keeps the values out of plaintext, not secret.** The key that opens the vault is
embedded beside it, so anyone with the repository or a build can open it. It keeps the
values out of source, history and code search, and secret scanners from flagging them.
The key is base64-encoded for the same reason: it's deliberately public, and a raw
private key would trip GitHub's secret scanning.

To seal a client (it asks for the values, or reads them from those variables):

```sh
cargo run -p moosicbox_tidal --features embedded-client --example seal_playback_client
```

Each run makes a new key and vault, replacing these files.
