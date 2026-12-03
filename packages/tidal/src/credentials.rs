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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credentials_decode() {
        assert_eq!(client_id().len(), 16);
        assert_eq!(client_secret().len(), 44);
    }
}
