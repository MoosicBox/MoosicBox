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

/// The sshenv profile a playback client vault keeps its client in.
pub const VAULT_PROFILE: &str = "tidal";
/// The variable holding the playback client's id, in the environment and in a vault.
pub const CLIENT_ID_VAR: &str = "TIDAL_PLAYBACK_CLIENT_ID";
/// The variable holding the playback client's secret, in the environment and in a vault.
pub const CLIENT_SECRET_VAR: &str = "TIDAL_PLAYBACK_CLIENT_SECRET";

/// Opens an sshenv vault holding a playback client with the SSH private key
/// `key_base64` (base64-encoded), reading [`CLIENT_ID_VAR`] and
/// [`CLIENT_SECRET_VAR`] from its [`VAULT_PROFILE`] profile.
///
/// Returns `None` for a vault without a client id.
///
/// # Errors
///
/// * If the key isn't base64 text, or the vault can't be read or opened with it
#[cfg(feature = "embedded-client")]
pub fn open_vault_client(
    vault: &[u8],
    key_base64: &str,
) -> Result<Option<Client>, Box<dyn std::error::Error + Send + Sync>> {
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

    Ok(value(CLIENT_ID_VAR).map(|id| Client {
        id,
        secret: value(CLIENT_SECRET_VAR),
    }))
}

/// The playback client in the vault embedded at build time, if any.
#[cfg(feature = "embedded-client")]
#[cfg_attr(not(embedded_playback_client), allow(clippy::missing_const_for_fn))]
fn embedded_playback_client() -> Option<Client> {
    #[cfg(embedded_playback_client)]
    {
        static EMBEDDED: LazyLock<Option<Client>> = LazyLock::new(|| {
            open_vault_client(
                include_bytes!("../credentials/playback-client.vault"),
                include_str!("../credentials/playback-client.key.b64"),
            )
            .inspect_err(|e| log::error!("Couldn't open the embedded Tidal playback client: {e}"))
            .ok()
            .flatten()
        });

        EMBEDDED.clone()
    }

    #[cfg(not(embedded_playback_client))]
    None
}

/// The client to play under when a profile hasn't set one.
///
/// It's `TIDAL_PLAYBACK_CLIENT_ID`, with `TIDAL_PLAYBACK_CLIENT_SECRET` when that client
/// authenticates; else, with the `embedded-client` feature, the client in the vault
/// embedded at build time; else the client `MoosicBox` signs in with.
#[must_use]
pub fn default_playback_client() -> Client {
    static PLAYBACK_CLIENT: LazyLock<Client> = LazyLock::new(|| {
        let var = |name| {
            switchy_env::var(name)
                .ok()
                .map(|x| x.trim().to_string())
                .filter(|x| !x.is_empty())
        };
        if let Some(id) = var(CLIENT_ID_VAR) {
            return Client {
                id,
                secret: var(CLIENT_SECRET_VAR),
            };
        }

        #[cfg(feature = "embedded-client")]
        if let Some(client) = embedded_playback_client() {
            return client;
        }

        Client {
            id: client_id(),
            secret: Some(client_secret()),
        }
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
        let key_text = key.to_openssh(ssh_key::LineEnding::LF).unwrap();
        let dir = std::env::temp_dir().join(format!("moosicbox-tidal-vault-{}", nanoid::nanoid!()));
        std::fs::create_dir_all(&dir).unwrap();
        let identity = dir.join("identity");
        std::fs::write(&identity, key_text.as_bytes()).unwrap();
        let vault_path = dir.join("vault");

        let store = sshenv_vault::SshenvStore::new(
            sshenv_vault::SshenvStoreConfig::new(&vault_path)
                .with_private_key_paths(vec![identity]),
        );
        store.init(&key.public_key().to_openssh().unwrap()).unwrap();
        for (name, value) in vars {
            store
                .set_secret(
                    VAULT_PROFILE,
                    name,
                    zeroize::Zeroizing::new((*value).to_string()),
                )
                .unwrap();
        }
        let vault = std::fs::read(&vault_path).unwrap();
        std::fs::remove_dir_all(&dir).unwrap();

        (vault, general_purpose::STANDARD.encode(key_text.as_bytes()))
    }

    #[cfg(feature = "embedded-client")]
    #[test]
    fn a_vault_opens_to_the_client_it_seals() {
        let (vault, key) = sealed(&[(CLIENT_ID_VAR, "client"), (CLIENT_SECRET_VAR, "secret")]);

        assert_eq!(
            open_vault_client(&vault, &key).unwrap(),
            Some(Client {
                id: "client".to_string(),
                secret: Some("secret".to_string()),
            })
        );

        let (vault, key) = sealed(&[(CLIENT_ID_VAR, "public-client")]);
        assert_eq!(
            open_vault_client(&vault, &key).unwrap(),
            Some(Client {
                id: "public-client".to_string(),
                secret: None,
            })
        );
    }

    #[cfg(feature = "embedded-client")]
    #[test]
    fn a_vault_only_opens_with_its_key_and_needs_a_client() {
        let (vault, _) = sealed(&[(CLIENT_ID_VAR, "client")]);
        let (_, other_key) = sealed(&[(CLIENT_ID_VAR, "other")]);
        assert!(open_vault_client(&vault, &other_key).is_err());
        assert!(open_vault_client(&vault, "not base64!").is_err());

        let (vault, key) = sealed(&[(CLIENT_SECRET_VAR, "secret")]);
        assert_eq!(open_vault_client(&vault, &key).unwrap(), None);
    }
}
