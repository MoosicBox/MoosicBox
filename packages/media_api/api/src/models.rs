//! Data models for the media API HTTP endpoints.
//!
//! These are the wire forms of a source's state: its kinds, sign-in state and
//! method, settings, and capabilities ([`ApiMediaApi`]), and of what a client
//! sends to sign in ([`AuthValues`]).

use std::collections::BTreeMap;

use moosicbox_api_auth::{Account, Auth};
use moosicbox_media_api::MediaSource;
use moosicbox_music_api::models::MediaKind;
pub use moosicbox_music_api::models::SourceSetting;
use serde::{Deserialize, Serialize};

/// Observable authentication lifecycle for a media source.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "SCREAMING_SNAKE_CASE")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum AuthState {
    /// No stored source configuration exists.
    #[default]
    NotConfigured,
    /// User interaction is required to authenticate.
    AuthenticationRequired,
    /// The user is approving this device on a verification page.
    AwaitingAuthorization {
        /// The page where the user approves this device.
        url: String,
        /// Whether the user finishes by pasting the address of the page they
        /// land on after approving.
        #[serde(default, rename = "needsPastedUrl")]
        needs_pasted_url: bool,
    },
    /// Credentials are being checked.
    Validating,
    /// Credentials are accepted.
    Authenticated,
    /// Previously accepted credentials have expired.
    Expired,
    /// Authentication failed for another actionable reason.
    Failed {
        /// User-presentable failure description.
        message: String,
    },
}

impl From<moosicbox_api_auth::AuthState> for AuthState {
    fn from(value: moosicbox_api_auth::AuthState) -> Self {
        match value {
            moosicbox_api_auth::AuthState::NotConfigured => Self::NotConfigured,
            moosicbox_api_auth::AuthState::AuthenticationRequired => Self::AuthenticationRequired,
            moosicbox_api_auth::AuthState::AwaitingAuthorization {
                url,
                needs_pasted_url,
            } => Self::AwaitingAuthorization {
                url,
                needs_pasted_url,
            },
            moosicbox_api_auth::AuthState::Validating => Self::Validating,
            moosicbox_api_auth::AuthState::Authenticated => Self::Authenticated,
            moosicbox_api_auth::AuthState::Expired => Self::Expired,
            moosicbox_api_auth::AuthState::Failed { message } => Self::Failed { message },
        }
    }
}

/// What a media API says about the signed-in account besides who it is.
/// Each part is `None` where the API doesn't say.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct AccountDetails {
    /// The account's subscription, such as "Studio"
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subscription: Option<String>,
    /// The country the account belongs to, as an ISO 3166-1 two-letter code
    /// such as "US"
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub country: Option<String>,
    /// The state of the account's subscription, such as "Active"
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// The highest bit depth the account can stream
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_bit_depth: Option<u8>,
    /// The highest sample rate the account can stream, in Hz
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_sample_rate: Option<u32>,
}

impl AccountDetails {
    /// Whether the API said nothing about the account.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.subscription.is_none()
            && self.country.is_none()
            && self.status.is_none()
            && self.max_bit_depth.is_none()
            && self.max_sample_rate.is_none()
    }
}

impl From<Account> for AccountDetails {
    fn from(value: Account) -> Self {
        Self {
            subscription: value.subscription,
            country: value.country,
            status: value.status,
            max_bit_depth: value.max_bit_depth,
            max_sample_rate: value.max_sample_rate,
        }
    }
}

/// A media source as the HTTP API lists it: what it offers, how it signs in
/// and whether it is signed in, its settings, and what it supports.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[allow(clippy::struct_excessive_bools)]
pub struct ApiMediaApi {
    /// Unique identifier for the source
    pub id: String,
    /// Display name of the source
    pub name: String,
    /// The kinds of media the source offers
    #[serde(default)]
    pub kinds: Vec<MediaKind>,
    /// Whether the user is currently authenticated with this source
    pub logged_in: bool,
    /// Which account is signed in, such as its user name or email address,
    /// where the source says
    #[serde(default)]
    pub account: Option<String>,
    /// What the source says about the signed-in account besides who it is,
    /// such as its subscription
    #[serde(default)]
    pub account_details: AccountDetails,
    /// Observable authentication lifecycle state.
    pub auth_state: AuthState,
    /// Whether the source's music supports library scanning
    pub supports_scan: bool,
    /// Whether library scanning is currently enabled for the source
    pub scan_enabled: bool,
    /// Whether the source lists the service's new releases
    #[serde(default)]
    pub supports_new_releases: bool,
    /// Whether the source searches, music or video
    #[serde(default)]
    pub supports_search: bool,
    /// Whether the source keeps the user's videos, channels, and playlists
    #[serde(default)]
    pub supports_video_library: bool,
    /// The authentication method supported by the source, if any
    pub auth_method: Option<AuthMethod>,
    /// The settings the source offers
    #[serde(default)]
    pub settings: Vec<SourceSetting>,
}

/// Converts a source's APIs into how the HTTP API lists the source.
///
/// # Errors
///
/// * If checking the login status fails
/// * If checking whether scanning is enabled fails
/// * If reading the settings fails
pub async fn convert_to_api_media_api(
    source: &MediaSource,
) -> Result<ApiMediaApi, moosicbox_media_api::Error> {
    let auth = source.auth();
    let account = match auth {
        // Not knowing who's signed in only leaves the account unshown
        Some(auth) => auth.account().await.unwrap_or_else(|e| {
            log::warn!("Failed to get the {} account: {e}", source.source());
            None
        }),
        None => None,
    }
    .unwrap_or_default();
    let music = source.music();
    let supports_scan = music.is_some_and(|music| music.supports_scan());

    Ok(ApiMediaApi {
        id: source.source().to_string(),
        name: source.source().to_string_display(),
        kinds: source.kinds().into_iter().collect(),
        auth_method: auth.and_then(|x| auth_method(x)),
        auth_state: auth.map_or(AuthState::NotConfigured, |auth| auth.state().into()),
        logged_in: match auth {
            Some(auth) => auth
                .is_logged_in()
                .await
                .map_err(moosicbox_music_api::Error::from)?,
            None => false,
        },
        account: account.name.clone(),
        account_details: account.into(),
        supports_scan,
        scan_enabled: match music {
            Some(music) if supports_scan => music.scan_enabled().await?,
            _ => false,
        },
        supports_new_releases: music.is_some_and(|music| music.supports_new_releases()),
        supports_search: source.supports_search(),
        supports_video_library: source.video().is_some_and(|video| video.supports_library()),
        settings: source.settings().await?,
    })
}

/// Determines the API authentication method from an `Auth` enum variant.
///
/// Returns `None` if the authentication type is not supported by the enabled features.
#[cfg_attr(not(feature = "auth-secret"), allow(clippy::missing_const_for_fn))]
fn auth_method(value: &Auth) -> Option<AuthMethod> {
    match value {
        #[cfg(feature = "auth-username-password")]
        Auth::UsernamePassword(..) => Some(AuthMethod::UsernamePassword),
        #[cfg(feature = "auth-poll")]
        Auth::Poll(..) => Some(AuthMethod::Poll),
        #[cfg(feature = "auth-secret")]
        Auth::Secret(secret) => Some(AuthMethod::Secret {
            instructions: secret.instructions().map(ToString::to_string),
            fields: secret.fields().iter().cloned().map(Into::into).collect(),
        }),
        #[allow(unreachable_patterns)]
        _ => None,
    }
}

/// One labelled field of a secret sign-in form.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ApiSecretField {
    /// What the value is sent as
    pub name: String,
    /// What the field is called
    pub label: String,
    /// What to put in it
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// A hint shown in the empty field
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub placeholder: Option<String>,
    /// Whether the value spans lines, such as a pasted file
    #[serde(default)]
    pub multiline: bool,
    /// Whether the value is hidden while typed
    #[serde(default)]
    pub secret: bool,
    /// Whether the form can't be sent without it
    #[serde(default)]
    pub required: bool,
}

#[cfg(feature = "auth-secret")]
impl From<moosicbox_api_auth::secret::SecretField> for ApiSecretField {
    fn from(value: moosicbox_api_auth::secret::SecretField) -> Self {
        Self {
            name: value.name,
            label: value.label,
            description: value.description,
            placeholder: value.placeholder,
            multiline: value.multiline,
            secret: value.secret,
            required: value.required,
        }
    }
}

/// Authentication method supported by a media source.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum AuthMethod {
    /// Traditional username and password authentication
    UsernamePassword,
    /// OAuth-style device polling authentication
    Poll,
    /// A form of labelled secret fields, such as pasted cookies
    Secret {
        /// What the form is for, shown above its fields
        #[serde(default, skip_serializing_if = "Option::is_none")]
        instructions: Option<String>,
        /// The form's fields, in order
        fields: Vec<ApiSecretField>,
    },
}

/// Authentication credentials for authenticating with a media source.
///
/// Contains the actual credential values needed for the specified authentication method.
/// Sent as a form, with `type` naming the method.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
#[serde(tag = "type")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum AuthValues {
    /// Username and password credentials
    UsernamePassword {
        /// Username for authentication
        username: String,
        /// Password for authentication
        password: String,
    },
    /// No credentials needed - OAuth polling will be initiated
    Poll,
    /// The address of the page the user landed on after approving a poll
    /// login that needs it pasted
    PastedUrl {
        /// The address
        url: String,
    },
    /// A filled-in secret form: each field's value by field name
    Secret {
        /// The values, by field name
        #[serde(flatten)]
        values: BTreeMap<String, String>,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_log::test]
    fn test_api_media_api_serialization() {
        let api = ApiMediaApi {
            id: "qobuz".to_string(),
            name: "Qobuz".to_string(),
            kinds: vec![MediaKind::Track],
            logged_in: true,
            account: Some("me@example.com".to_string()),
            account_details: AccountDetails {
                subscription: Some("Studio".to_string()),
                max_bit_depth: Some(24),
                max_sample_rate: Some(192_000),
                ..AccountDetails::default()
            },
            auth_state: AuthState::Authenticated,
            supports_scan: true,
            scan_enabled: false,
            supports_new_releases: true,
            supports_search: true,
            supports_video_library: false,
            auth_method: Some(AuthMethod::UsernamePassword),
            settings: vec![SourceSetting {
                name: "client".to_string(),
                label: "Client".to_string(),
                description: None,
                value: None,
                secret: true,
                is_set: true,
                choices: vec![],
            }],
        };

        let json = serde_json::to_string(&api).unwrap();
        let deserialized: ApiMediaApi = serde_json::from_str(&json).unwrap();

        assert_eq!(api, deserialized);
    }

    #[test_log::test]
    fn test_api_media_api_camel_case_serialization() {
        let api = ApiMediaApi {
            id: "tidal".to_string(),
            name: "Tidal".to_string(),
            kinds: vec![MediaKind::Track, MediaKind::Video],
            logged_in: false,
            account: None,
            account_details: AccountDetails::default(),
            auth_state: AuthState::NotConfigured,
            supports_scan: true,
            scan_enabled: true,
            supports_new_releases: false,
            supports_search: false,
            supports_video_library: true,
            auth_method: None,
            settings: vec![],
        };

        let json = serde_json::to_string(&api).unwrap();

        assert!(json.contains("\"supportsNewReleases\":false"));
        assert!(json.contains("\"loggedIn\":false"));
        assert!(json.contains("\"authState\":{\"type\":\"NOT_CONFIGURED\"}"));
        assert!(json.contains("\"supportsScan\":true"));
        assert!(json.contains("\"scanEnabled\":true"));
        assert!(json.contains("\"authMethod\":null"));
        assert!(json.contains("\"kinds\":[\"TRACK\",\"VIDEO\"]"));
        assert!(json.contains("\"supportsVideoLibrary\":true"));
    }

    #[test_log::test]
    fn a_listing_without_account_details_still_reads() {
        let json = r#"{"id":"tidal","name":"Tidal","loggedIn":true,"account":"me",
            "authState":{"type":"AUTHENTICATED"},"supportsScan":false,
            "scanEnabled":false,"authMethod":null}"#;

        let api: ApiMediaApi = serde_json::from_str(json).unwrap();

        assert_eq!(api.account.as_deref(), Some("me"));
        assert!(api.account_details.is_empty());
    }

    #[test_log::test]
    fn account_details_leave_out_what_the_api_does_not_say() {
        let details = AccountDetails::from(Account {
            name: Some("me@example.com".to_string()),
            country: Some("US".to_string()),
            ..Account::default()
        });

        assert_eq!(
            serde_json::to_string(&details).unwrap(),
            r#"{"country":"US"}"#
        );
        assert!(!details.is_empty());
    }

    #[test_log::test]
    fn test_auth_method_serialization() {
        let username_password = AuthMethod::UsernamePassword;
        let poll = AuthMethod::Poll;

        let json_up = serde_json::to_string(&username_password).unwrap();
        let json_poll = serde_json::to_string(&poll).unwrap();

        assert_eq!(json_up, "\"UsernamePassword\"");
        assert_eq!(json_poll, "\"Poll\"");

        let deserialized_up: AuthMethod = serde_json::from_str(&json_up).unwrap();
        let deserialized_poll: AuthMethod = serde_json::from_str(&json_poll).unwrap();

        assert_eq!(deserialized_up, AuthMethod::UsernamePassword);
        assert_eq!(deserialized_poll, AuthMethod::Poll);
    }

    #[test_log::test]
    fn test_auth_values_username_password_serialization() {
        let auth = AuthValues::UsernamePassword {
            username: "test_user".to_string(),
            password: "secret123".to_string(),
        };

        let json = serde_json::to_string(&auth).unwrap();
        let deserialized: AuthValues = serde_json::from_str(&json).unwrap();

        match deserialized {
            AuthValues::UsernamePassword { username, password } => {
                assert_eq!(username, "test_user");
                assert_eq!(password, "secret123");
            }
            AuthValues::Poll | AuthValues::PastedUrl { .. } | AuthValues::Secret { .. } => {
                panic!("Expected UsernamePassword variant")
            }
        }

        assert!(json.contains("\"type\":\"username-password\""));
    }

    #[test_log::test]
    fn test_auth_values_poll_serialization() {
        let auth = AuthValues::Poll;

        let json = serde_json::to_string(&auth).unwrap();
        let deserialized: AuthValues = serde_json::from_str(&json).unwrap();

        match deserialized {
            AuthValues::Poll => {}
            AuthValues::UsernamePassword { .. }
            | AuthValues::PastedUrl { .. }
            | AuthValues::Secret { .. } => {
                panic!("Expected Poll variant")
            }
        }

        assert!(json.contains("\"type\":\"poll\""));
    }

    #[test_log::test]
    fn test_auth_values_pasted_url_form() {
        // As the app's sign-in form posts it
        let auth: AuthValues = serde_json::from_value(serde_json::json!({
            "type": "pasted-url",
            "url": "https://example.com/done?code=abc",
        }))
        .unwrap();

        assert!(matches!(
            auth,
            AuthValues::PastedUrl { url } if url == "https://example.com/done?code=abc"
        ));
    }

    #[test_log::test]
    fn test_awaiting_authorization_says_whether_to_paste() {
        let state = AuthState::AwaitingAuthorization {
            url: "https://example.com/sign-in".to_string(),
            needs_pasted_url: true,
        };
        let json = serde_json::to_value(&state).unwrap();

        assert_eq!(json["type"], "AWAITING_AUTHORIZATION");
        assert_eq!(json["needsPastedUrl"], true);
        // Older servers don't say: no paste
        let older: AuthState = serde_json::from_value(serde_json::json!({
            "type": "AWAITING_AUTHORIZATION",
            "url": "https://example.com/sign-in",
        }))
        .unwrap();
        assert!(matches!(
            older,
            AuthState::AwaitingAuthorization {
                needs_pasted_url: false,
                ..
            }
        ));
    }

    #[test_log::test]
    fn test_auth_values_kebab_case_tag() {
        let auth = AuthValues::UsernamePassword {
            username: "user".to_string(),
            password: "pass".to_string(),
        };

        let json = serde_json::to_string(&auth).unwrap();

        // Verify kebab-case for both type tag and field names
        assert!(json.contains("\"type\":\"username-password\""));
        assert!(json.contains("\"username\":\"user\""));
        assert!(json.contains("\"password\":\"pass\""));
    }

    #[test_log::test]
    fn a_listing_without_kinds_or_newer_flags_still_reads() {
        let json = r#"{"id":"tidal","name":"Tidal","loggedIn":false,
            "authState":{"type":"NOT_CONFIGURED"},"supportsScan":false,
            "scanEnabled":false,"authMethod":"Poll"}"#;

        let api: ApiMediaApi = serde_json::from_str(json).unwrap();

        assert_eq!(api.kinds, vec![]);
        assert!(!api.supports_search);
        assert!(!api.supports_video_library);
        assert_eq!(api.auth_method, Some(AuthMethod::Poll));
    }

    fn cookies_method() -> AuthMethod {
        AuthMethod::Secret {
            instructions: Some("Paste a cookies.txt".to_string()),
            fields: vec![ApiSecretField {
                name: "cookies".to_string(),
                label: "Cookies".to_string(),
                description: None,
                placeholder: Some("# Netscape HTTP Cookie File".to_string()),
                multiline: true,
                secret: true,
                required: true,
            }],
        }
    }

    #[test_log::test]
    fn a_secret_auth_method_lists_its_fields() {
        let json = serde_json::to_value(cookies_method()).unwrap();

        assert_eq!(
            json,
            serde_json::json!({
                "Secret": {
                    "instructions": "Paste a cookies.txt",
                    "fields": [{
                        "name": "cookies",
                        "label": "Cookies",
                        "placeholder": "# Netscape HTTP Cookie File",
                        "multiline": true,
                        "secret": true,
                        "required": true,
                    }],
                }
            })
        );
        assert_eq!(
            serde_json::from_value::<AuthMethod>(json).unwrap(),
            cookies_method()
        );
    }

    #[test_log::test]
    fn secret_values_round_trip_through_a_form() {
        let cookies = "# Netscape HTTP Cookie File\n.youtube.com\tTRUE\t/\tTRUE\t0\tSID\tabc\n";
        let values = AuthValues::Secret {
            values: BTreeMap::from([
                ("cookies".to_string(), cookies.to_string()),
                ("po_token".to_string(), "token".to_string()),
            ]),
        };

        let form = serde_urlencoded::to_string(&values).unwrap();
        assert!(form.starts_with("type=secret&"), "{form}");

        let parsed: AuthValues = serde_urlencoded::from_str(&form).unwrap();
        assert_eq!(parsed, values);
    }

    #[test_log::test]
    fn a_secret_form_without_values_reads_as_empty() {
        let parsed: AuthValues = serde_urlencoded::from_str("type=secret").unwrap();

        assert_eq!(
            parsed,
            AuthValues::Secret {
                values: BTreeMap::new()
            }
        );
    }

    #[test_log::test]
    fn other_auth_values_still_read_from_forms() {
        assert_eq!(
            serde_urlencoded::from_str::<AuthValues>(
                "type=username-password&username=a&password=b"
            )
            .unwrap(),
            AuthValues::UsernamePassword {
                username: "a".to_string(),
                password: "b".to_string(),
            }
        );
        assert_eq!(
            serde_urlencoded::from_str::<AuthValues>("type=poll").unwrap(),
            AuthValues::Poll
        );
        assert!(serde_urlencoded::from_str::<AuthValues>("type=telepathy").is_err());
    }
}
