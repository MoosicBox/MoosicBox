//! Data models for music API HTTP requests and responses.
//!
//! This module provides the API-layer representations of music service providers,
//! authentication methods, and conversion utilities from the core music API types
//! to their HTTP API equivalents.

pub use moosicbox_music_api::models::SourceSetting;
use moosicbox_music_api::{
    MusicApi,
    auth::{Account, Auth},
};
use serde::{Deserialize, Serialize};

/// Observable authentication lifecycle for a music source.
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

impl From<moosicbox_music_api::auth::AuthState> for AuthState {
    fn from(value: moosicbox_music_api::auth::AuthState) -> Self {
        match value {
            moosicbox_music_api::auth::AuthState::NotConfigured => Self::NotConfigured,
            moosicbox_music_api::auth::AuthState::AuthenticationRequired => {
                Self::AuthenticationRequired
            }
            moosicbox_music_api::auth::AuthState::AwaitingAuthorization {
                url,
                needs_pasted_url,
            } => Self::AwaitingAuthorization {
                url,
                needs_pasted_url,
            },
            moosicbox_music_api::auth::AuthState::Validating => Self::Validating,
            moosicbox_music_api::auth::AuthState::Authenticated => Self::Authenticated,
            moosicbox_music_api::auth::AuthState::Expired => Self::Expired,
            moosicbox_music_api::auth::AuthState::Failed { message } => Self::Failed { message },
        }
    }
}

/// What a music API says about the signed-in account besides who it is.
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

/// API representation of a music service provider.
///
/// Contains the current state and capabilities of a music API provider,
/// including authentication status, scanning capabilities, and configuration.
#[derive(Debug, Serialize, Deserialize, Clone, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[allow(clippy::struct_excessive_bools)]
pub struct ApiMusicApi {
    /// Unique identifier for the music API source
    pub id: String,
    /// Display name of the music API
    pub name: String,
    /// Whether the user is currently authenticated with this API
    pub logged_in: bool,
    /// Which account is signed in, such as its user name or email address,
    /// where the API says
    #[serde(default)]
    pub account: Option<String>,
    /// What the API says about the signed-in account besides who it is,
    /// such as its subscription
    #[serde(default)]
    pub account_details: AccountDetails,
    /// Observable authentication lifecycle state.
    pub auth_state: AuthState,
    /// Whether this API supports library scanning
    pub supports_scan: bool,
    /// Whether library scanning is currently enabled for this API
    pub scan_enabled: bool,
    /// Whether this API lists the service's new releases
    #[serde(default)]
    pub supports_new_releases: bool,
    /// The authentication method supported by this API, if any
    pub auth_method: Option<AuthMethod>,
    /// The settings the API offers
    #[serde(default)]
    pub settings: Vec<SourceSetting>,
}

/// Converts a `MusicApi` trait object into its API representation.
///
/// This function queries the music API's current state to build an `ApiMusicApi`
/// struct containing authentication status, scanning capabilities, and configuration.
///
/// # Errors
///
/// * Returns an error if checking the login status fails
/// * Returns an error if checking the scan enabled status fails
///
/// # Examples
///
/// ```rust,ignore
/// use moosicbox_music_api::MusicApi;
/// use moosicbox_music_api_api::models::convert_to_api_music_api;
///
/// async fn map_api(api: &dyn MusicApi) {
///     let mapped = convert_to_api_music_api(api).await;
///     assert!(mapped.is_ok());
/// }
/// ```
pub async fn convert_to_api_music_api(
    api: &dyn MusicApi,
) -> Result<ApiMusicApi, moosicbox_music_api::Error> {
    let auth = api.auth();
    let account = match auth {
        // Not knowing who's signed in only leaves the account unshown
        Some(auth) => auth.account().await.unwrap_or_else(|e| {
            log::warn!("Failed to get the {} account: {e}", api.source());
            None
        }),
        None => None,
    }
    .unwrap_or_default();
    let name = account.name.clone();
    Ok(ApiMusicApi {
        id: api.source().to_string(),
        name: api.source().to_string_display(),
        auth_method: auth.and_then(|x| auth_method(x)),
        auth_state: auth.map_or(AuthState::NotConfigured, |auth| auth.state().into()),
        logged_in: if let Some(auth) = auth {
            auth.is_logged_in().await?
        } else {
            false
        },
        account: name,
        account_details: account.into(),
        supports_scan: api.supports_scan(),
        scan_enabled: if api.supports_scan() {
            api.scan_enabled().await?
        } else {
            false
        },
        supports_new_releases: api.supports_new_releases(),
        settings: api.settings().await?,
    })
}

/// Determines the API authentication method from an `Auth` enum variant.
///
/// Maps the internal authentication representation to the API's public `AuthMethod` enum.
/// Returns `None` if the authentication type is not supported by the enabled features.
const fn auth_method(value: &Auth) -> Option<AuthMethod> {
    match value {
        #[cfg(feature = "auth-username-password")]
        Auth::UsernamePassword(..) => Some(AuthMethod::UsernamePassword),
        #[cfg(feature = "auth-poll")]
        Auth::Poll(..) => Some(AuthMethod::Poll),
        #[cfg(not(feature = "_auth"))]
        _ => None,
        #[cfg(feature = "_auth")]
        Auth::None => None,
    }
}

/// Authentication method supported by a music API provider.
///
/// Different music APIs may support different authentication mechanisms.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub enum AuthMethod {
    /// Traditional username and password authentication
    UsernamePassword,
    /// OAuth-style device polling authentication
    Poll,
}

/// Authentication credentials for authenticating with a music API.
///
/// Contains the actual credential values needed for the specified authentication method.
#[derive(Debug, Serialize, Deserialize)]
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_log::test]
    fn test_api_music_api_serialization() {
        let api = ApiMusicApi {
            id: "qobuz".to_string(),
            name: "Qobuz".to_string(),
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
            auth_method: Some(AuthMethod::UsernamePassword),
            settings: vec![SourceSetting {
                name: "client".to_string(),
                label: "Client".to_string(),
                description: None,
                value: None,
                secret: true,
                is_set: true,
            }],
        };

        let json = serde_json::to_string(&api).unwrap();
        let deserialized: ApiMusicApi = serde_json::from_str(&json).unwrap();

        assert_eq!(api, deserialized);
    }

    #[test_log::test]
    fn test_api_music_api_camel_case_serialization() {
        let api = ApiMusicApi {
            id: "tidal".to_string(),
            name: "Tidal".to_string(),
            logged_in: false,
            account: None,
            account_details: AccountDetails::default(),
            auth_state: AuthState::NotConfigured,
            supports_scan: true,
            scan_enabled: true,
            supports_new_releases: false,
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
    }

    #[test_log::test]
    fn a_listing_without_account_details_still_reads() {
        let json = r#"{"id":"tidal","name":"Tidal","loggedIn":true,"account":"me",
            "authState":{"type":"AUTHENTICATED"},"supportsScan":false,
            "scanEnabled":false,"authMethod":null}"#;

        let api: ApiMusicApi = serde_json::from_str(json).unwrap();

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
            AuthValues::Poll | AuthValues::PastedUrl { .. } => {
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
            AuthValues::UsernamePassword { .. } | AuthValues::PastedUrl { .. } => {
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
}
