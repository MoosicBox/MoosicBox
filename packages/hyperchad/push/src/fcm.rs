//! Firebase Cloud Messaging: [`Fcm`] sends to the provider `fcm`'s
//! registrations (`hyperchad_notifications_fcm` on the phone) with the FCM
//! HTTP v1 API, as a Firebase project's service account.
//!
//! Messages go as data, which the phone's `hyperchad_notifications` shows
//! itself (in the message's channel, its tap opening the message's page),
//! with an alert for Apple's push service too, for apps that use FCM on iOS.

use std::{
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use async_trait::async_trait;
use base64::Engine as _;
use ring::{
    rand::SystemRandom,
    signature::{RSA_PKCS1_SHA256, RsaKeyPair},
};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{Backend, Error, Message, Outcome};

/// The provider registrations name it by.
pub const PROVIDER: &str = "fcm";

const SCOPE: &str = "https://www.googleapis.com/auth/firebase.messaging";
const DEFAULT_TOKEN_URI: &str = "https://oauth2.googleapis.com/token";
/// How long before its expiry an access token is replaced.
const TOKEN_MARGIN: Duration = Duration::from_secs(300);

/// What FCM needs of a service account's JSON key (the Firebase console's
/// "Generate new private key").
#[derive(Clone, Deserialize)]
pub struct ServiceAccount {
    pub project_id: String,
    pub client_email: String,
    /// PKCS #8, PEM.
    pub private_key: String,
    #[serde(default = "default_token_uri")]
    pub token_uri: String,
}

impl std::fmt::Debug for ServiceAccount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ServiceAccount")
            .field("project_id", &self.project_id)
            .field("client_email", &self.client_email)
            .finish_non_exhaustive()
    }
}

fn default_token_uri() -> String {
    DEFAULT_TOKEN_URI.to_owned()
}

/// Sends to FCM registrations as a Firebase project's service account.
pub struct Fcm {
    account: ServiceAccount,
    key: Arc<RsaKeyPair>,
    client: switchy_http::Client,
    /// The access token and when it expires.
    token: Mutex<Option<(String, SystemTime)>>,
}

impl std::fmt::Debug for Fcm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Fcm")
            .field("account", &self.account)
            .finish_non_exhaustive()
    }
}

impl Fcm {
    /// The backend for the service account whose JSON key is `json`.
    ///
    /// # Errors
    ///
    /// * If `json` isn't a service account key with a usable RSA key
    pub fn from_service_account(json: &str) -> Result<Self, Error> {
        let account: ServiceAccount = serde_json::from_str(json)
            .map_err(|e| Error::Config(format!("service account key: {e}")))?;
        Self::new(account)
    }

    /// The backend for `account`.
    ///
    /// # Errors
    ///
    /// * If the account's private key isn't a usable RSA key
    pub fn new(account: ServiceAccount) -> Result<Self, Error> {
        let key = rsa_key(&account.private_key)?;
        Ok(Self {
            account,
            key: Arc::new(key),
            client: switchy_http::Client::new(),
            token: Mutex::new(None),
        })
    }

    /// The Firebase project it sends for.
    #[must_use]
    pub fn project_id(&self) -> &str {
        &self.account.project_id
    }

    fn cached_token(&self, now: SystemTime) -> Option<String> {
        let token = self.token.lock().unwrap_or_else(PoisonError::into_inner);
        token
            .as_ref()
            .filter(|(_, expires)| now + TOKEN_MARGIN < *expires)
            .map(|(token, _)| token.clone())
    }

    fn forget_token(&self) {
        *self.token.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }

    /// An OAuth access token for FCM, from the cache or Google.
    async fn access_token(&self) -> Result<String, Error> {
        #[derive(Deserialize)]
        struct Token {
            access_token: String,
            expires_in: u64,
        }

        let now = switchy_time::now();
        if let Some(token) = self.cached_token(now) {
            return Ok(token);
        }
        let assertion = assertion(&self.account, &self.key, now)?;
        let response = self
            .client
            .post(&self.account.token_uri)
            .form(&json!({
                "grant_type": "urn:ietf:params:oauth:grant-type:jwt-bearer",
                "assertion": assertion,
            }))
            .send()
            .await
            .map_err(|e| Error::Http(e.to_string()))?;
        let status = response.status().as_u16();
        let body = response
            .text()
            .await
            .map_err(|e| Error::Http(e.to_string()))?;
        if !(200..300).contains(&status) {
            return Err(Error::Unauthorized(format!(
                "token exchange ({status}): {body}"
            )));
        }
        let token: Token = serde_json::from_str(&body)
            .map_err(|e| Error::Unauthorized(format!("token exchange answer: {e}")))?;
        let expires = now + Duration::from_secs(token.expires_in);
        *self.token.lock().unwrap_or_else(PoisonError::into_inner) =
            Some((token.access_token.clone(), expires));
        Ok(token.access_token)
    }
}

#[async_trait]
impl Backend for Fcm {
    fn provider(&self) -> &'static str {
        PROVIDER
    }

    async fn send(&self, token: &str, message: &Message) -> Result<Outcome, Error> {
        let access = self.access_token().await?;
        let url = format!(
            "https://fcm.googleapis.com/v1/projects/{}/messages:send",
            self.account.project_id
        );
        let response = self
            .client
            .post(&url)
            .header("authorization", &format!("Bearer {access}"))
            .json(&request(token, message))
            .send()
            .await
            .map_err(|e| Error::Http(e.to_string()))?;
        let status = response.status().as_u16();
        let body = response
            .text()
            .await
            .map_err(|e| Error::Http(e.to_string()))?;
        let outcome = outcome(status, &body);
        if matches!(outcome, Err(Error::Unauthorized(_))) {
            self.forget_token();
        }
        outcome
    }
}

fn rsa_key(pem: &str) -> Result<RsaKeyPair, Error> {
    let base64: String = pem
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with("-----"))
        .collect();
    let der = base64::engine::general_purpose::STANDARD
        .decode(base64)
        .map_err(|e| Error::Config(format!("service account private key: {e}")))?;
    RsaKeyPair::from_pkcs8(&der)
        .map_err(|e| Error::Config(format!("service account private key: {e}")))
}

fn base64url(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

/// The signed JWT the service account trades for an access token.
fn assertion(account: &ServiceAccount, key: &RsaKeyPair, now: SystemTime) -> Result<String, Error> {
    let iat = now
        .duration_since(UNIX_EPOCH)
        .map_err(|e| Error::Config(format!("clock: {e}")))?
        .as_secs();
    let header = base64url(br#"{"alg":"RS256","typ":"JWT"}"#);
    let claims = base64url(
        json!({
            "iss": account.client_email,
            "scope": SCOPE,
            "aud": account.token_uri,
            "iat": iat,
            "exp": iat + 3600,
        })
        .to_string()
        .as_bytes(),
    );
    let signed = format!("{header}.{claims}");
    let mut signature = vec![0; key.public().modulus_len()];
    key.sign(
        &RSA_PKCS1_SHA256,
        &SystemRandom::new(),
        signed.as_bytes(),
        &mut signature,
    )
    .map_err(|e| Error::Config(format!("signing: {e}")))?;
    Ok(format!("{signed}.{}", base64url(&signature)))
}

/// The FCM v1 request sending `message` to `token`.
fn request(token: &str, message: &Message) -> Value {
    let data = message.to_data();
    let mut alert = serde_json::Map::new();
    if let Some(title) = &message.title {
        alert.insert("title".to_owned(), json!(title));
    }
    if let Some(body) = &message.body {
        alert.insert("body".to_owned(), json!(body));
    }
    let mut aps = serde_json::Map::new();
    let silent = alert.is_empty();
    if silent {
        aps.insert("content-available".to_owned(), json!(1));
    } else {
        aps.insert("alert".to_owned(), Value::Object(alert));
        aps.insert("sound".to_owned(), json!("default"));
    }
    if let Some(group) = &message.group {
        aps.insert("thread-id".to_owned(), json!(group));
    }
    let mut payload = data
        .iter()
        .map(|(key, value)| (key.clone(), json!(value)))
        .collect::<serde_json::Map<_, _>>();
    payload.insert("aps".to_owned(), Value::Object(aps));
    let mut headers = serde_json::Map::new();
    if let Some(id) = &message.id {
        headers.insert("apns-collapse-id".to_owned(), json!(id));
    }
    if silent {
        // Apple only delivers a silent message as a background push.
        headers.insert("apns-push-type".to_owned(), json!("background"));
        headers.insert("apns-priority".to_owned(), json!("5"));
    }
    let mut apple = json!({ "payload": payload });
    if !headers.is_empty() {
        apple["headers"] = Value::Object(headers);
    }
    json!({
        "message": {
            "token": token,
            "data": data,
            // Data, so the app shows it; high priority, so it shows now.
            "android": { "priority": "high" },
            "apns": apple,
        }
    })
}

/// What an FCM answer means.
fn outcome(status: u16, body: &str) -> Result<Outcome, Error> {
    if (200..300).contains(&status) {
        return Ok(Outcome::Delivered);
    }
    let error = serde_json::from_str::<Value>(body).unwrap_or(Value::Null);
    let message = error["error"]["message"]
        .as_str()
        .unwrap_or(body)
        .to_owned();
    let codes = error["error"]["details"]
        .as_array()
        .map_or_default(|details| {
            details
                .iter()
                .filter_map(|detail| detail["errorCode"].as_str())
                .collect::<Vec<_>>()
        });
    let gone = status == 404
        || codes.contains(&"UNREGISTERED")
        // The token is another Firebase project's.
        || codes.contains(&"SENDER_ID_MISMATCH")
        || (codes.contains(&"INVALID_ARGUMENT") && message.contains("registration token"));
    if gone {
        return Ok(Outcome::Gone);
    }
    match status {
        401 => Err(Error::Unauthorized(message)),
        _ => Err(Error::Rejected { status, message }),
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, UNIX_EPOCH};

    use base64::Engine as _;
    use ring::signature::{KeyPair as _, RSA_PKCS1_2048_8192_SHA256, UnparsedPublicKey};
    use serde_json::{Value, json};

    use super::{Fcm, ServiceAccount, assertion, outcome, request, rsa_key};
    use crate::{Error, Message, Outcome};

    const KEY: &str = include_str!("../tests/fixtures/test-service-account.key");

    fn account() -> ServiceAccount {
        serde_json::from_value(json!({
            "type": "service_account",
            "project_id": "test-project",
            "client_email": "push@test-project.iam.gserviceaccount.com",
            "private_key": KEY,
        }))
        .unwrap()
    }

    fn decode(part: &str) -> Value {
        serde_json::from_slice(
            &base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(part)
                .unwrap(),
        )
        .unwrap()
    }

    #[test]
    fn the_assertion_is_a_jwt_the_service_accounts_key_signed() {
        let account = account();
        let key = rsa_key(&account.private_key).unwrap();
        let now = UNIX_EPOCH + Duration::from_secs(1_700_000_000);
        let jwt = assertion(&account, &key, now).unwrap();
        let parts = jwt.split('.').collect::<Vec<_>>();
        assert_eq!(parts.len(), 3);
        assert_eq!(decode(parts[0]), json!({ "alg": "RS256", "typ": "JWT" }));
        let claims = decode(parts[1]);
        assert_eq!(claims["iss"], "push@test-project.iam.gserviceaccount.com");
        assert_eq!(claims["aud"], "https://oauth2.googleapis.com/token");
        assert_eq!(
            claims["scope"],
            "https://www.googleapis.com/auth/firebase.messaging"
        );
        assert_eq!(claims["iat"], 1_700_000_000);
        assert_eq!(claims["exp"], 1_700_003_600);

        let signature = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(parts[2])
            .unwrap();
        UnparsedPublicKey::new(&RSA_PKCS1_2048_8192_SHA256, key.public_key().as_ref())
            .verify(format!("{}.{}", parts[0], parts[1]).as_bytes(), &signature)
            .unwrap();
    }

    #[test]
    fn a_service_account_key_without_a_usable_key_is_a_configuration_error() {
        let fcm = Fcm::from_service_account(
            r#"{"project_id":"p","client_email":"e","private_key":"-----BEGIN PRIVATE KEY-----\nAAAA\n-----END PRIVATE KEY-----\n"}"#,
        );
        assert!(matches!(fcm, Err(Error::Config(_))));
        assert!(matches!(
            Fcm::from_service_account("{}"),
            Err(Error::Config(_))
        ));
        let fcm = Fcm::new(account()).unwrap();
        assert_eq!(fcm.project_id(), "test-project");
        assert!(!format!("{fcm:?}").contains("PRIVATE"));
    }

    #[test]
    fn messages_go_as_data_with_an_alert_for_apple() {
        let message = Message {
            id: Some("game-42".to_owned()),
            title: Some("Your turn".to_owned()),
            body: Some("Ada played QUIZ".to_owned()),
            page: Some("/games/42".to_owned()),
            channel: Some("turns".to_owned()),
            group: Some("games".to_owned()),
            ..Message::default()
        };
        let sent = request("device", &message);
        let sent = &sent["message"];
        assert_eq!(sent["token"], "device");
        assert_eq!(sent["data"]["title"], "Your turn");
        assert_eq!(sent["data"]["page"], "/games/42");
        assert_eq!(sent["data"]["channel"], "turns");
        assert!(sent.get("notification").is_none());
        assert_eq!(sent["android"]["priority"], "high");
        let apns = &sent["apns"];
        assert_eq!(apns["payload"]["aps"]["alert"]["title"], "Your turn");
        assert_eq!(apns["payload"]["aps"]["thread-id"], "games");
        assert_eq!(apns["payload"]["page"], "/games/42");
        assert_eq!(apns["headers"]["apns-collapse-id"], "game-42");

        let silent = request("device", &Message::default());
        assert_eq!(
            silent["message"]["apns"]["payload"]["aps"]["content-available"],
            1
        );
        assert!(silent["message"]["apns"]["headers"]["apns-collapse-id"].is_null());
    }

    #[test]
    fn a_clear_goes_silently_as_a_background_push() {
        let sent = request("device", &Message::clear("game-42"));
        let sent = &sent["message"];
        assert_eq!(sent["data"], json!({ "clear": "game-42" }));
        assert_eq!(sent["android"]["priority"], "high");
        let apns = &sent["apns"];
        assert_eq!(apns["payload"]["clear"], "game-42");
        assert_eq!(apns["payload"]["aps"], json!({ "content-available": 1 }));
        assert_eq!(apns["headers"]["apns-push-type"], "background");
        assert_eq!(apns["headers"]["apns-priority"], "5");
    }

    #[test]
    fn dead_registrations_are_gone_and_other_refusals_errors() {
        assert_eq!(outcome(200, "{}").unwrap(), Outcome::Delivered);
        let unregistered = r#"{"error":{"code":404,"message":"Requested entity was not found.","status":"NOT_FOUND","details":[{"@type":"type.googleapis.com/google.firebase.fcm.v1.FcmError","errorCode":"UNREGISTERED"}]}}"#;
        assert_eq!(outcome(404, unregistered).unwrap(), Outcome::Gone);
        let invalid = r#"{"error":{"code":400,"message":"The registration token is not a valid FCM registration token","status":"INVALID_ARGUMENT","details":[{"@type":"type.googleapis.com/google.firebase.fcm.v1.FcmError","errorCode":"INVALID_ARGUMENT"}]}}"#;
        assert_eq!(outcome(400, invalid).unwrap(), Outcome::Gone);
        let mismatch = r#"{"error":{"code":403,"message":"SenderId mismatch","details":[{"errorCode":"SENDER_ID_MISMATCH"}]}}"#;
        assert_eq!(outcome(403, mismatch).unwrap(), Outcome::Gone);

        let bad_message = r#"{"error":{"code":400,"message":"Invalid value at 'message.data'","details":[{"errorCode":"INVALID_ARGUMENT"}]}}"#;
        assert!(matches!(
            outcome(400, bad_message),
            Err(Error::Rejected { status: 400, message }) if message.contains("message.data")
        ));
        assert!(matches!(outcome(401, "{}"), Err(Error::Unauthorized(_))));
        assert!(matches!(
            outcome(503, "unavailable"),
            Err(Error::Rejected { status: 503, message }) if message == "unavailable"
        ));
    }
}
