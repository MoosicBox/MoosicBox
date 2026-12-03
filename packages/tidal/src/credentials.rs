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

/// The client to refresh sign-ins under for playback.
///
/// Tidal decides what each client may stream, so a sign-in's tokens are moved to this
/// client before playing. It's `TIDAL_PLAYBACK_CLIENT_ID`, with
/// `TIDAL_PLAYBACK_CLIENT_SECRET` when that client authenticates, else the client
/// `MoosicBox` signs in with.
#[must_use]
pub fn playback_client() -> Client {
    static PLAYBACK_CLIENT: LazyLock<Client> = LazyLock::new(|| {
        let var = |name| {
            switchy_env::var(name)
                .ok()
                .map(|x| x.trim().to_string())
                .filter(|x| !x.is_empty())
        };
        var("TIDAL_PLAYBACK_CLIENT_ID").map_or_else(
            || Client {
                id: client_id(),
                secret: Some(client_secret()),
            },
            |id| Client {
                id,
                secret: var("TIDAL_PLAYBACK_CLIENT_SECRET"),
            },
        )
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
}
