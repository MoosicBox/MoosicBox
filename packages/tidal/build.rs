//! Embeds the built-in playback client's sshenv vault when it's there: with the
//! `embedded-client` feature, `credentials/playback-client.vault` and the
//! base64-encoded key that opens it, `credentials/playback-client.key.b64`, are
//! compiled in (see `credentials/README.md`).

use std::path::Path;

fn main() {
    println!("cargo::rustc-check-cfg=cfg(embedded_playback_client)");
    println!("cargo:rerun-if-changed=credentials");

    let credentials = Path::new("credentials");
    if credentials.join("playback-client.vault").is_file()
        && credentials.join("playback-client.key.b64").is_file()
    {
        println!("cargo:rustc-cfg=embedded_playback_client");
    }
}
