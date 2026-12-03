//! Signing in to Tidal under the playback client with PKCE.
//!
//! Tidal's sign-in page for its own apps' clients ends on a page of Tidal's, not back
//! at `MoosicBox`, so the user finishes by pasting that page's address:
//!
//! 1. [`start`] makes a verifier and its challenge, and returns the sign-in page for the
//!    client with [`DeviceAuthorization::needs_pasted_url`].
//! 2. [`complete`] reads the `code` from the pasted address, exchanges it (with the
//!    verifier) for tokens, and saves the sign-in under the client.
//! 3. [`check`] answers the music API's checks on the attempt.
//!
//! The sign-in's tokens belong to the playback client from the start, so playback needs
//! no move to it.

use std::{
    collections::BTreeMap,
    sync::{LazyLock, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use moosicbox_json_utils::serde_json::{ToNestedValue as _, ToValue as _};
use moosicbox_music_api::auth::poll::DeviceAuthorization;
use serde_json::Value;
use sha2::{Digest as _, Sha256};
use switchy::database::profiles::LibraryDatabase;
use url::Url;

use crate::{CLIENT, Error, credentials, db};

/// Tidal's sign-in page.
const AUTHORIZE_URL: &str = "https://login.tidal.com/authorize";
/// Where Tidal's sign-in ends: a page of Tidal's whose address has the code.
const REDIRECT_URI: &str = "https://tidal.com/android/login/auth";
/// Exchanges a sign-in's code for tokens.
const TOKEN_URL: &str = "https://auth.tidal.com/v1/oauth2/token";
/// The signed-in session.
const SESSIONS_URL: &str = "https://api.tidal.com/v1/sessions";
/// What the sign-in may do, as Tidal's own clients ask.
const SCOPE: &str = "r_usr+w_usr+w_sub";
/// How long the user has to sign in.
pub const TIMEOUT: Duration = Duration::from_mins(10);

/// How far a sign-in attempt has got.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Progress {
    Waiting,
    SignedIn,
    Failed(String),
}

/// A sign-in attempt waiting for the pasted address.
struct Attempt {
    db: LibraryDatabase,
    client: credentials::Client,
    verifier: String,
    unique_key: String,
    started: Instant,
    progress: Progress,
}

static ATTEMPTS: LazyLock<Mutex<BTreeMap<String, Attempt>>> =
    LazyLock::new(|| Mutex::new(BTreeMap::new()));

/// The sign-in attempts in progress. Each change to them is whole, so they stay usable
/// after a panic elsewhere.
fn attempts() -> MutexGuard<'static, BTreeMap<String, Attempt>> {
    ATTEMPTS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The challenge for `verifier`: its SHA-256, base64url-encoded without padding.
fn challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

/// Tidal's sign-in page for `client_id`.
fn sign_in_url(client_id: &str, unique_key: &str, challenge: &str) -> String {
    let mut url = Url::parse(AUTHORIZE_URL).expect("the sign-in page is a valid URL");
    url.query_pairs_mut()
        .append_pair("response_type", "code")
        .append_pair("redirect_uri", REDIRECT_URI)
        .append_pair("client_id", client_id)
        .append_pair("lang", "EN")
        .append_pair("appMode", "android")
        .append_pair("client_unique_key", unique_key)
        .append_pair("code_challenge", challenge)
        .append_pair("code_challenge_method", "S256")
        .append_pair("restrict_signup", "true");
    url.into()
}

/// The `code` in the address the user pasted after signing in.
fn code_from(pasted_url: &str) -> Result<String, Error> {
    let url = Url::parse(pasted_url.trim()).map_err(|_| {
        Error::RequestFailed("That isn't the address of the page Tidal's sign-in ended on".into())
    })?;
    url.query_pairs()
        .find(|(name, _)| name == "code")
        .map(|(_, code)| code.into_owned())
        .filter(|x| !x.is_empty())
        .ok_or_else(|| {
            Error::RequestFailed(
                "That address has no sign-in code: paste the address of the page Tidal's \
                 sign-in ended on"
                    .into(),
            )
        })
}

/// Starts signing in under `client`, saving the sign-in to `db`.
pub fn start(db: LibraryDatabase, client: credentials::Client) -> DeviceAuthorization {
    const HEX: [char; 16] = [
        '0', '1', '2', '3', '4', '5', '6', '7', '8', '9', 'a', 'b', 'c', 'd', 'e', 'f',
    ];

    // Unreserved characters, as PKCE requires, from a secure source
    let verifier = nanoid::nanoid!(64);
    let unique_key = nanoid::nanoid!(16, &HEX);
    let attempt = nanoid::nanoid!();
    let url = sign_in_url(&client.id, &unique_key, &challenge(&verifier));

    let mut attempts = attempts();
    attempts.retain(|_, attempt| attempt.started.elapsed() < TIMEOUT);
    attempts.insert(
        attempt.clone(),
        Attempt {
            db,
            client,
            verifier,
            unique_key,
            started: Instant::now(),
            progress: Progress::Waiting,
        },
    );
    drop(attempts);

    DeviceAuthorization {
        url,
        device_code: attempt,
        needs_pasted_url: true,
    }
}

/// Whether `attempt` is a PKCE sign-in attempt.
pub fn is_attempt(attempt: &str) -> bool {
    attempts().contains_key(attempt)
}

/// Whether the sign-in `attempt` has finished, forgetting it once it has.
///
/// # Errors
///
/// * If the attempt failed, or isn't in progress
pub fn check(attempt: &str) -> Result<bool, Error> {
    let progress = attempts()
        .get(attempt)
        .map(|x| x.progress.clone())
        .ok_or_else(|| Error::RequestFailed("The Tidal sign-in isn't in progress".into()))?;

    match progress {
        Progress::Waiting => Ok(false),
        Progress::SignedIn => {
            attempts().remove(attempt);
            Ok(true)
        }
        Progress::Failed(message) => {
            attempts().remove(attempt);
            Err(Error::RequestFailed(message))
        }
    }
}

/// Finishes the sign-in `attempt` with the address the user pasted: exchanges its code
/// for tokens and saves the sign-in under the attempt's client.
///
/// # Errors
///
/// * If the attempt isn't in progress
/// * If the address has no code, or Tidal refuses it
/// * If saving the sign-in fails
pub async fn complete(attempt: &str, pasted_url: &str) -> Result<(), Error> {
    let (db, client, verifier, unique_key) = attempts()
        .get(attempt)
        .filter(|x| x.progress == Progress::Waiting)
        .map(|x| {
            (
                x.db.clone(),
                x.client.clone(),
                x.verifier.clone(),
                x.unique_key.clone(),
            )
        })
        .ok_or_else(|| {
            Error::RequestFailed("The Tidal sign-in isn't in progress. Start it again".into())
        })?;

    // A wrong address can be pasted again; Tidal refusing the code ends the attempt
    let code = code_from(pasted_url)?;
    let result = sign_in(&db, &client, &code, &verifier, &unique_key).await;

    if let Some(x) = attempts().get_mut(attempt) {
        x.progress = match &result {
            Ok(()) => Progress::SignedIn,
            Err(e) => Progress::Failed(e.to_string()),
        };
    }

    result
}

/// Exchanges the sign-in's `code` for tokens and saves them under `client`.
async fn sign_in(
    db: &LibraryDatabase,
    client: &credentials::Client,
    code: &str,
    verifier: &str,
    unique_key: &str,
) -> Result<(), Error> {
    let form = [
        ("code", code),
        ("client_id", client.id.as_str()),
        ("grant_type", "authorization_code"),
        ("redirect_uri", REDIRECT_URI),
        ("scope", SCOPE),
        ("code_verifier", verifier),
        ("client_unique_key", unique_key),
    ];
    let form = serde_json::json!(form.into_iter().collect::<BTreeMap<_, _>>());

    let response = CLIENT.post(TOKEN_URL).form(&form).send().await?;
    let status = response.status();
    if !status.is_success() {
        let message = response.text().await.unwrap_or_default();
        log::error!("Tidal refused the sign-in code ({status:?}): {message}");
        return Err(Error::HttpRequestFailed(status.into(), message));
    }
    let token: Value = response.json().await?;

    let access_token: &str = token.to_value("access_token")?;
    let refresh_token: &str = token.to_value("refresh_token")?;
    let expires_in: u32 = token.to_value("expires_in")?;
    let token_type: String = token
        .to_value::<Option<String>>("token_type")?
        .unwrap_or_else(|| "Bearer".to_string());
    let scope: String = token
        .to_value::<Option<String>>("scope")?
        .unwrap_or_else(|| SCOPE.replace('+', " "));
    let client_name: String = token
        .to_value::<Option<String>>("clientName")?
        .unwrap_or_else(|| "MoosicBox".to_string());

    let (user_id, user) = match token.to_value::<Option<u32>>("user_id")? {
        Some(user_id) => (
            user_id,
            token
                .get("user")
                .map_or_else(|| "{}".to_string(), Value::to_string),
        ),
        None => (session_user_id(access_token).await?, "{}".to_string()),
    };

    db::create_tidal_config(
        db,
        &client.id,
        access_token,
        refresh_token,
        &client_name,
        expires_in,
        &scope,
        &token_type,
        &user,
        user_id,
    )
    .await?;

    Ok(())
}

/// The signed-in user's id, from their session.
async fn session_user_id(access_token: &str) -> Result<u32, Error> {
    let response = CLIENT
        .get(SESSIONS_URL)
        .header(
            switchy::http::Header::Authorization.as_ref(),
            &format!("Bearer {access_token}"),
        )
        .send()
        .await?;
    let status = response.status();
    if !status.is_success() {
        let message = response.text().await.unwrap_or_default();
        return Err(Error::HttpRequestFailed(status.into(), message));
    }
    let session: Value = response.json().await?;

    Ok(session.to_nested_value(&["userId"])?)
}

#[cfg(test)]
mod tests {
    use pretty_assertions::assert_eq;

    use super::*;

    #[test]
    fn the_challenge_is_the_verifier_s_sha256_in_base64url() {
        // RFC 7636, appendix B
        assert_eq!(
            challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[test]
    fn the_sign_in_page_asks_for_a_code_for_the_client() {
        let url = Url::parse(&sign_in_url("the-client", "abc123", "challenge")).unwrap();
        let query: BTreeMap<_, _> = url.query_pairs().into_owned().collect();

        assert_eq!(url.host_str(), Some("login.tidal.com"));
        assert_eq!(query["response_type"], "code");
        assert_eq!(query["client_id"], "the-client");
        assert_eq!(query["redirect_uri"], REDIRECT_URI);
        assert_eq!(query["client_unique_key"], "abc123");
        assert_eq!(query["code_challenge"], "challenge");
        assert_eq!(query["code_challenge_method"], "S256");
    }

    #[test]
    fn the_code_comes_from_the_pasted_address() {
        assert_eq!(
            code_from(" https://tidal.com/android/login/auth?code=the-code&state=x ").unwrap(),
            "the-code"
        );
        assert!(code_from("https://tidal.com/android/login/auth?state=x").is_err());
        assert!(code_from("not an address").is_err());
    }

    #[test]
    fn an_unknown_attempt_is_not_in_progress() {
        assert!(!is_attempt("unknown"));
        assert!(check("unknown").is_err());
    }
}
