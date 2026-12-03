#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]
//! Seals a Tidal playback client into the sshenv vault `moosicbox_tidal` embeds with
//! its `embedded-client` feature (see `credentials/README.md`).
//!
//! The client's id and secret come from `TIDAL_PLAYBACK_CLIENT_ID` and
//! `TIDAL_PLAYBACK_CLIENT_SECRET`, else it asks for them. It writes a new key and vault
//! to `packages/tidal/credentials/` and checks they open to the client.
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
    CLIENT_ID_VAR, CLIENT_SECRET_VAR, VAULT_PROFILE, open_vault_client,
};
use sshenv_vault::{SshenvStore, SshenvStoreConfig};
use zeroize::Zeroizing;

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

    let credentials = Path::new(env!("CARGO_MANIFEST_DIR")).join("credentials");
    std::fs::create_dir_all(&credentials)?;
    let vault_path = credentials.join("playback-client.vault");
    let key_path = credentials.join("playback-client.key.b64");

    // A new key each time: it only opens this vault
    let key =
        ssh_key::PrivateKey::random(&mut ssh_key::rand_core::OsRng, ssh_key::Algorithm::Ed25519)?;
    let key_text = key.to_openssh(ssh_key::LineEnding::LF)?;

    // The store reads its key from a file: a private one, removed after
    let scratch = std::env::temp_dir().join(format!("moosicbox-seal-{}", std::process::id()));
    std::fs::create_dir_all(&scratch)?;
    let identity = scratch.join("identity");
    std::fs::write(&identity, key_text.as_bytes())?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        std::fs::set_permissions(&identity, std::fs::Permissions::from_mode(0o600))?;
    }

    let _ = std::fs::remove_file(&vault_path);
    let store = SshenvStore::new(
        SshenvStoreConfig::new(&vault_path).with_private_key_paths(vec![identity]),
    );
    let sealed = (|| -> Result<(), BoxError> {
        store.init(&key.public_key().to_openssh()?)?;
        store.set_secret(VAULT_PROFILE, CLIENT_ID_VAR, Zeroizing::new(id.clone()))?;
        if let Some(secret) = &secret {
            store.set_secret(
                VAULT_PROFILE,
                CLIENT_SECRET_VAR,
                Zeroizing::new(secret.clone()),
            )?;
        }
        Ok(())
    })();
    std::fs::remove_dir_all(&scratch)?;
    // The store's write lock, which isn't part of the vault
    let _ = std::fs::remove_file(credentials.join("playback-client.vault.lock"));
    sealed?;

    let key_base64 = STANDARD.encode(key_text.as_bytes());
    std::fs::write(&key_path, format!("{key_base64}\n"))?;

    // It opens to what was sealed
    let opened = open_vault_client(&std::fs::read(&vault_path)?, &key_base64)?
        .ok_or("the sealed vault has no client")?;
    if opened.id != id || opened.secret != secret {
        return Err("the sealed vault doesn't open to the client".into());
    }

    eprintln!(
        "Sealed the playback client into {} and {}.\nBuild with the `embedded-client` feature to embed it.",
        vault_path.display(),
        key_path.display()
    );

    Ok(())
}
