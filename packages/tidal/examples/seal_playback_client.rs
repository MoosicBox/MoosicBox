#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]
//! Seals a Tidal playback client into the sshenv vault `moosicbox_tidal` embeds with
//! its `embedded-client` feature (see `credentials/README.md`).
//!
//! The playback client's id and secret come from `TIDAL_PLAYBACK_CLIENT_ID` and
//! `TIDAL_PLAYBACK_CLIENT_SECRET`, and the optional client to sign in with Tidal's device
//! flow under from `TIDAL_SIGN_IN_CLIENT_ID` and `TIDAL_SIGN_IN_CLIENT_SECRET`, else it
//! asks for them. It seals them in memory with a new key, writes the vault and key to
//! `packages/tidal/credentials/`, and checks they open to the clients.
//!
//! ```sh
//! cargo run -p moosicbox_tidal --features embedded-client --example seal_playback_client
//! ```

use std::{
    io::{BufRead as _, Write as _},
    path::Path,
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use moosicbox_tidal::credentials::{
    CLIENT_ID_VAR, CLIENT_SECRET_VAR, SIGN_IN_CLIENT_ID_VAR, SIGN_IN_CLIENT_SECRET_VAR,
    VAULT_PROFILE, open_vault_clients,
};
use sshenv_vault::Vault;

type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// `var` from the environment, else asked for with `prompt`. Blank is `None`.
fn value(var: &str, prompt: &str) -> Result<Option<String>, BoxError> {
    let value = if let Ok(value) = std::env::var(var) {
        value
    } else {
        eprint!("{prompt}: ");
        std::io::stderr().flush()?;
        let mut line = String::new();
        std::io::stdin().lock().read_line(&mut line)?;
        line
    };
    let value = value.trim();

    Ok((!value.is_empty()).then(|| value.to_string()))
}

fn main() -> Result<(), BoxError> {
    let id = value(CLIENT_ID_VAR, "Playback client ID")?.ok_or("a client ID is required")?;
    let secret = value(CLIENT_SECRET_VAR, "Playback client secret (blank for none)")?;
    let sign_in_id = value(SIGN_IN_CLIENT_ID_VAR, "Sign-in client ID (blank for none)")?;
    let sign_in_secret = match &sign_in_id {
        Some(_) => value(SIGN_IN_CLIENT_SECRET_VAR, "Sign-in client secret")?,
        None => None,
    };

    // A new key each time: it only opens this vault
    let key =
        ssh_key::PrivateKey::random(&mut ssh_key::rand_core::OsRng, ssh_key::Algorithm::Ed25519)?;
    let key_base64 = STANDARD.encode(key.to_openssh(ssh_key::LineEnding::LF)?.as_bytes());

    let (mut vault, data_key) = Vault::create(&key.public_key().to_openssh()?)?;
    vault.profiles.set(VAULT_PROFILE, CLIENT_ID_VAR, id.clone());
    for (var, value) in [
        (CLIENT_SECRET_VAR, &secret),
        (SIGN_IN_CLIENT_ID_VAR, &sign_in_id),
        (SIGN_IN_CLIENT_SECRET_VAR, &sign_in_secret),
    ] {
        if let Some(value) = value {
            vault.profiles.set(VAULT_PROFILE, var, value.clone());
        }
    }
    let sealed = vault.encrypt(&data_key)?;

    // It opens to what was sealed
    let opened = open_vault_clients(&sealed, &key_base64)?;
    let playback = opened
        .playback
        .ok_or("the sealed vault has no playback client")?;
    if playback.id != id
        || playback.secret != secret
        || opened.sign_in.as_ref().map(|x| &x.id) != sign_in_id.as_ref()
        || opened.sign_in.as_ref().and_then(|x| x.secret.as_ref()) != sign_in_secret.as_ref()
    {
        return Err("the sealed vault doesn't open to the clients".into());
    }

    let credentials = Path::new(env!("CARGO_MANIFEST_DIR")).join("credentials");
    std::fs::create_dir_all(&credentials)?;
    let vault_path = credentials.join("playback-client.vault");
    let key_path = credentials.join("playback-client.key.b64");
    std::fs::write(&vault_path, sealed)?;
    std::fs::write(&key_path, format!("{key_base64}\n"))?;

    eprintln!(
        "Sealed the playback client into {} and {}.\nBuild with the `embedded-client` feature to embed it.",
        vault_path.display(),
        key_path.display()
    );

    Ok(())
}
