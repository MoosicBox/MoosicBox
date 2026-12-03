//! The Tidal app credentials `MoosicBox` signs in to Tidal with.

use std::sync::LazyLock;

use base64::{Engine as _, engine::general_purpose};

static C1: &str = "elU0WEhWVms=";
static C2: &str = "YzJ0RFBvNHQ=";
static SP1: &str = "VkpLaERGcUpQcXZzUFZOQlY2dWtYVA==";
static SP2: &str = "Sm13bHZidHRQN3dsTWxyYzcyc2U0PQ==";

static CLIENT_ID: LazyLock<String> = LazyLock::new(|| decode(&[C1, C2]));
static CLIENT_SECRET: LazyLock<String> = LazyLock::new(|| decode(&[SP1, SP2]));

/// Joins the decoded parts of a credential.
fn decode(parts: &[&str]) -> String {
    parts
        .iter()
        .map(|part| {
            let bytes = general_purpose::STANDARD
                .decode(part)
                .expect("Tidal credentials are valid base64");
            String::from_utf8(bytes).expect("Tidal credentials are valid UTF-8")
        })
        .collect()
}

/// The Tidal client id `MoosicBox` signs in with.
#[must_use]
pub fn client_id() -> String {
    CLIENT_ID.clone()
}

/// The Tidal client secret `MoosicBox` signs in with.
#[must_use]
pub fn client_secret() -> String {
    CLIENT_SECRET.clone()
}

/// A Tidal client a sign-in's tokens can belong to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Client {
    /// The client id.
    pub id: String,
    /// The client secret, for a client that authenticates.
    pub secret: Option<String>,
}

/// The sshenv profile a client vault keeps its clients in.
pub const VAULT_PROFILE: &str = "tidal";
/// The variable holding the playback client's id, in the environment and in a vault.
pub const CLIENT_ID_VAR: &str = "TIDAL_PLAYBACK_CLIENT_ID";
/// The variable holding the playback client's secret, in the environment and in a vault.
pub const CLIENT_SECRET_VAR: &str = "TIDAL_PLAYBACK_CLIENT_SECRET";
/// The variable holding the sign-in client's id, in the environment and in a vault.
pub const SIGN_IN_CLIENT_ID_VAR: &str = "TIDAL_SIGN_IN_CLIENT_ID";
/// The variable holding the sign-in client's secret, in the environment and in a vault.
pub const SIGN_IN_CLIENT_SECRET_VAR: &str = "TIDAL_SIGN_IN_CLIENT_SECRET";

/// The clients a vault holds.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct VaultClients {
    /// The client to play under ([`CLIENT_ID_VAR`], [`CLIENT_SECRET_VAR`]).
    pub playback: Option<Client>,
    /// The client to sign in with Tidal's device flow under
    /// ([`SIGN_IN_CLIENT_ID_VAR`], [`SIGN_IN_CLIENT_SECRET_VAR`]).
    pub sign_in: Option<Client>,
}

/// Opens an sshenv vault of clients with the SSH private key `key_base64`
/// (base64-encoded), reading them from its [`VAULT_PROFILE`] profile. A
/// client without an id isn't there.
///
/// # Errors
///
/// * If the key isn't base64 text, or the vault can't be read or opened with it
#[cfg(feature = "embedded-client")]
pub fn open_vault_clients(
    vault: &[u8],
    key_base64: &str,
) -> Result<VaultClients, Box<dyn std::error::Error + Send + Sync>> {
    let key = String::from_utf8(general_purpose::STANDARD.decode(key_base64.trim())?)?;
    let ciphertext = sshenv_vault::Vault::decode_ciphertext(vault)?;
    let (vault, _) =
        sshenv_vault::Vault::unlock_with_identity_strings(ciphertext, &[key.as_str()], None)?;

    let value = |name| {
        vault
            .profiles
            .get(VAULT_PROFILE)
            .and_then(|vars| vars.get(name))
            .map(|x| x.trim().to_string())
            .filter(|x| !x.is_empty())
    };
    let client = |id, secret| {
        value(id).map(|id| Client {
            id,
            secret: value(secret),
        })
    };

    Ok(VaultClients {
        playback: client(CLIENT_ID_VAR, CLIENT_SECRET_VAR),
        sign_in: client(SIGN_IN_CLIENT_ID_VAR, SIGN_IN_CLIENT_SECRET_VAR),
    })
}

/// The clients in the vault embedded at build time, if any.
#[cfg(feature = "embedded-client")]
#[cfg_attr(not(embedded_playback_client), allow(clippy::missing_const_for_fn))]
fn embedded_clients() -> VaultClients {
    #[cfg(embedded_playback_client)]
    {
        static EMBEDDED: LazyLock<VaultClients> = LazyLock::new(|| {
            open_vault_clients(
                include_bytes!("../credentials/playback-client.vault"),
                include_str!("../credentials/playback-client.key.b64"),
            )
            .inspect_err(|e| log::error!("Couldn't open the embedded Tidal clients: {e}"))
            .unwrap_or_default()
        });

        EMBEDDED.clone()
    }

    #[cfg(not(embedded_playback_client))]
    VaultClients::default()
}

/// The client `id_var` and `secret_var` set in the environment, if any.
fn env_client(id_var: &str, secret_var: &str) -> Option<Client> {
    let var = |name| {
        switchy_env::var(name)
            .ok()
            .map(|x: String| x.trim().to_string())
            .filter(|x| !x.is_empty())
    };

    var(id_var).map(|id| Client {
        id,
        secret: var(secret_var),
    })
}

/// The client `MoosicBox` signs in with on its own.
fn own_client() -> Client {
    Client {
        id: client_id(),
        secret: Some(client_secret()),
    }
}

/// The client to sign in with Tidal's device flow under.
///
/// It's `TIDAL_SIGN_IN_CLIENT_ID`, with `TIDAL_SIGN_IN_CLIENT_SECRET`; else, with the
/// `embedded-client` feature, the sign-in client in the vault embedded at build time;
/// else the client `MoosicBox` signs in with on its own.
#[must_use]
pub fn sign_in_client() -> Client {
    static SIGN_IN_CLIENT: LazyLock<Client> = LazyLock::new(|| {
        if let Some(client) = env_client(SIGN_IN_CLIENT_ID_VAR, SIGN_IN_CLIENT_SECRET_VAR) {
            return client;
        }

        #[cfg(feature = "embedded-client")]
        if let Some(client) = embedded_clients().sign_in {
            return client;
        }

        own_client()
    });

    SIGN_IN_CLIENT.clone()
}

/// The client to play under when a profile hasn't set one.
///
/// It's `TIDAL_PLAYBACK_CLIENT_ID`, with `TIDAL_PLAYBACK_CLIENT_SECRET` when that client
/// authenticates; else, with the `embedded-client` feature, the client in the vault
/// embedded at build time; else the client `MoosicBox` signs in with.
#[must_use]
pub fn default_playback_client() -> Client {
    static PLAYBACK_CLIENT: LazyLock<Client> = LazyLock::new(|| {
        if let Some(client) = env_client(CLIENT_ID_VAR, CLIENT_SECRET_VAR) {
            return client;
        }

        #[cfg(feature = "embedded-client")]
        if let Some(client) = embedded_clients().playback {
            return client;
        }

        own_client()
    });

    PLAYBACK_CLIENT.clone()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credentials_decode() {
        assert_eq!(client_id().len(), 16);
        assert_eq!(client_secret().len(), 44);
    }

    /// A vault sealing `vars` in the `tidal` profile, and its key, base64-encoded.
    #[cfg(feature = "embedded-client")]
    fn sealed(vars: &[(&str, &str)]) -> (Vec<u8>, String) {
        let key = ssh_key::PrivateKey::random(
            &mut ssh_key::rand_core::OsRng,
            ssh_key::Algorithm::Ed25519,
        )
        .unwrap();
        let (mut vault, data_key) =
            sshenv_vault::Vault::create(&key.public_key().to_openssh().unwrap()).unwrap();
        for (name, value) in vars {
            vault
                .profiles
                .set(VAULT_PROFILE, name, (*value).to_string());
        }

        (
            vault.encrypt(&data_key).unwrap(),
            general_purpose::STANDARD
                .encode(key.to_openssh(ssh_key::LineEnding::LF).unwrap().as_bytes()),
        )
    }

    #[cfg(feature = "embedded-client")]
    #[test]
    fn a_vault_opens_to_the_client_it_seals() {
        let (vault, key) = sealed(&[(CLIENT_ID_VAR, "client"), (CLIENT_SECRET_VAR, "secret")]);

        assert_eq!(
            open_vault_clients(&vault, &key).unwrap().playback,
            Some(Client {
                id: "client".to_string(),
                secret: Some("secret".to_string()),
            })
        );

        let (vault, key) = sealed(&[(CLIENT_ID_VAR, "public-client")]);
        assert_eq!(
            open_vault_clients(&vault, &key).unwrap().playback,
            Some(Client {
                id: "public-client".to_string(),
                secret: None,
            })
        );
    }

    #[cfg(feature = "embedded-client")]
    #[test]
    fn a_vault_holds_a_sign_in_client_beside_the_playback_client() {
        let (vault, key) = sealed(&[
            (CLIENT_ID_VAR, "playback"),
            (SIGN_IN_CLIENT_ID_VAR, "sign-in"),
            (SIGN_IN_CLIENT_SECRET_VAR, "sign-in-secret"),
        ]);

        assert_eq!(
            open_vault_clients(&vault, &key).unwrap(),
            VaultClients {
                playback: Some(Client {
                    id: "playback".to_string(),
                    secret: None,
                }),
                sign_in: Some(Client {
                    id: "sign-in".to_string(),
                    secret: Some("sign-in-secret".to_string()),
                }),
            }
        );
    }

    #[cfg(feature = "embedded-client")]
    #[test]
    fn a_vault_only_opens_with_its_key_and_needs_a_client() {
        let (vault, _) = sealed(&[(CLIENT_ID_VAR, "client")]);
        let (_, other_key) = sealed(&[(CLIENT_ID_VAR, "other")]);
        assert!(open_vault_clients(&vault, &other_key).is_err());
        assert!(open_vault_clients(&vault, "not base64!").is_err());

        let (vault, key) = sealed(&[(CLIENT_SECRET_VAR, "secret")]);
        assert_eq!(open_vault_clients(&vault, &key).unwrap().playback, None);
    }
}
