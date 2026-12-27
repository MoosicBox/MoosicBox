//! Signing this app in to servers by pairing, and the settings section for
//! the devices signed in to the server.
//!
//! Pairing asks the server for a code (`/auth/device/code`), shows it, and
//! asks for tokens (`/auth/token`) when the page checks back, at most as
//! often as the server allows, until a signed-in device approves it. The
//! tokens are saved as the app's [`DeviceCredentials`] for that server, and
//! the active connection reconnects with them.

use std::{
    collections::BTreeMap,
    sync::{LazyLock, Mutex, PoisonError},
    time::Duration,
};

use hyperchad::{renderer::Content, router::RouteRequest, template::Containers};
use moosicbox_app_models::Connection;
use moosicbox_app_native_ui::{
    devices::{self as ui, DevicesView},
    dialog_slot,
    settings::{SignIn, connection_sign_in},
    setup, toast,
};
use moosicbox_app_state::DeviceCredentials;
use moosicbox_auth_models::{
    DEVICE_AUTHORIZATION_PATH, DEVICES_PATH, DeviceAuthorizationRequest,
    DeviceAuthorizationResponse, Devices, TOKEN_PATH, TokenErrorCode, TokenErrorResponse,
    TokenRequest, TokenResponse,
};
use switchy::http::models::{Method, StatusCode};

use crate::{
    DEFAULT_PROFILE, STATE,
    routes::{CLIENT, ForServer as _, RouteError},
};

/// A pairing this app started and is waiting on.
struct Pairing {
    device_code: String,
    user_code: String,
    interval: Duration,
    last_poll: Option<switchy::time::Instant>,
}

/// The pairings in progress, by server address.
static PAIRINGS: LazyLock<Mutex<BTreeMap<String, Pairing>>> =
    LazyLock::new(|| Mutex::new(BTreeMap::new()));

fn pairings() -> std::sync::MutexGuard<'static, BTreeMap<String, Pairing>> {
    PAIRINGS.lock().unwrap_or_else(PoisonError::into_inner)
}

fn server_key(api_url: &str) -> String {
    api_url.trim().trim_end_matches('/').to_string()
}

/// How pairing with a server is going.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PairingProgress {
    /// Waiting for a signed-in device to approve `user_code`.
    Waiting {
        /// The code to approve.
        user_code: String,
    },
    /// Approved: the app is signed in.
    SignedIn,
    /// It didn't work, for the reason given.
    Failed(String),
    /// The server can't pair, being older than pairing.
    Unsupported,
}

impl From<PairingProgress> for SignIn {
    fn from(value: PairingProgress) -> Self {
        match value {
            PairingProgress::Waiting { user_code } => Self::Pairing { user_code },
            PairingProgress::SignedIn => Self::SignedIn,
            PairingProgress::Failed(message) => Self::PairingFailed(message),
            PairingProgress::Unsupported => Self::PairingFailed(
                "This server can't pair. Update it, or sign in with an access token.".to_string(),
            ),
        }
    }
}

/// The name this app signs in as, which the server's list of devices shows.
#[must_use]
pub fn device_name() -> String {
    let os = match std::env::consts::OS {
        "linux" => "Linux",
        "macos" => "macOS",
        "windows" => "Windows",
        "android" => "Android",
        "ios" => "iOS",
        other => other,
    };
    format!("MoosicBox app on {os}")
}

/// Starts pairing with the server at `api_url`, replacing a pairing already
/// in progress. A server with no signed-in devices yet signs this app in
/// straight away when it's on the server's network.
///
/// # Errors
///
/// * [`RouteError::Reqwest`] if the server can't be reached
/// * [`RouteError::AppState`] if the new sign-in can't be saved
pub async fn start_pairing(api_url: &str) -> Result<PairingProgress, RouteError> {
    let key = server_key(api_url);
    pairings().remove(&key);

    let response = CLIENT
        .post(&format!("{key}{DEVICE_AUTHORIZATION_PATH}"))
        .json(&DeviceAuthorizationRequest {
            name: device_name(),
            setup_code: None,
        })
        .send()
        .await?;
    let status = response.status();

    if status == StatusCode::NotFound {
        return Ok(PairingProgress::Unsupported);
    }
    if !status.is_success() {
        let reason = response
            .json::<TokenErrorResponse>()
            .await
            .ok()
            .and_then(|body| body.error_description)
            .unwrap_or_else(|| format!("The server said {status:?}"));
        return Ok(PairingProgress::Failed(reason));
    }

    let pairing: DeviceAuthorizationResponse = response.json().await?;
    pairings().insert(
        key,
        Pairing {
            device_code: pairing.device_code,
            user_code: pairing.user_code,
            interval: Duration::from_secs(pairing.interval),
            last_poll: None,
        },
    );

    // The server's first device is approved at once
    Ok(check_pairing(api_url)
        .await?
        .unwrap_or_else(|| PairingProgress::Failed("Pairing was cancelled".to_string())))
}

/// Checks on the pairing with the server at `api_url`, or `None` when there
/// isn't one. Asks the server no more often than it allows. Once approved,
/// the tokens are saved and the active connection reconnects with them.
///
/// # Errors
///
/// * [`RouteError::Reqwest`] if the server can't be reached
/// * [`RouteError::AppState`] if the new sign-in can't be saved
pub async fn check_pairing(api_url: &str) -> Result<Option<PairingProgress>, RouteError> {
    let key = server_key(api_url);
    let (device_code, user_code) = {
        let mut pairings = pairings();
        let Some(pairing) = pairings.get_mut(&key) else {
            return Ok(None);
        };
        let now = switchy::time::Instant::now();
        if pairing
            .last_poll
            .is_some_and(|last| now.duration_since(last) < pairing.interval)
        {
            return Ok(Some(PairingProgress::Waiting {
                user_code: pairing.user_code.clone(),
            }));
        }
        pairing.last_poll = Some(now);
        let codes = (pairing.device_code.clone(), pairing.user_code.clone());
        drop(pairings);
        codes
    };

    let response = CLIENT
        .post(&format!("{key}{TOKEN_PATH}"))
        .json(&TokenRequest::device_code(device_code))
        .send()
        .await?;

    if response.status().is_success() {
        let tokens: TokenResponse = response.json().await?;
        pairings().remove(&key);
        signed_in(&key, Some(&DeviceCredentials::from(tokens))).await?;
        return Ok(Some(PairingProgress::SignedIn));
    }

    let error = response
        .json::<TokenErrorResponse>()
        .await
        .map_or(TokenErrorCode::InvalidGrant, |body| body.error);
    let progress = match error {
        TokenErrorCode::AuthorizationPending => PairingProgress::Waiting { user_code },
        TokenErrorCode::SlowDown => {
            if let Some(pairing) = pairings().get_mut(&key) {
                pairing.interval += Duration::from_secs(5);
            }
            PairingProgress::Waiting { user_code }
        }
        TokenErrorCode::AccessDenied => {
            PairingProgress::Failed("Pairing was turned down".to_string())
        }
        TokenErrorCode::ExpiredToken => {
            PairingProgress::Failed("The code expired before it was approved".to_string())
        }
        TokenErrorCode::InvalidGrant
        | TokenErrorCode::InvalidRequest
        | TokenErrorCode::UnsupportedGrantType => {
            PairingProgress::Failed("The server stopped waiting for this app".to_string())
        }
    };
    if matches!(progress, PairingProgress::Failed(_)) {
        pairings().remove(&key);
    }
    Ok(Some(progress))
}

/// Stops pairing with the server at `api_url`.
pub fn cancel_pairing(api_url: &str) {
    pairings().remove(&server_key(api_url));
}

/// Saves (or forgets) the app's sign-in to the server at `api_url`, and
/// reconnects when it's the active server so the change takes effect.
///
/// # Errors
///
/// * [`RouteError::AppState`] if the sign-in can't be saved, or reconnecting
///   fails
pub async fn signed_in(
    api_url: &str,
    credentials: Option<&DeviceCredentials>,
) -> Result<(), RouteError> {
    STATE.save_device_credentials(api_url, credentials).await?;

    if let Some(current) = STATE.get_selected_connection().await?
        && server_key(&current.api_url) == server_key(api_url)
    {
        STATE.reconnect(DEFAULT_PROFILE).await?;
    }
    Ok(())
}

/// Whether the app is signed in to `connection`'s server: paired, or with
/// an access token of its own.
///
/// # Errors
///
/// * [`RouteError::AppState`] if the saved sign-ins can't be read
pub async fn is_signed_in(connection: &Connection) -> Result<bool, RouteError> {
    Ok(connection.token.is_some()
        || STATE
            .device_credentials(&connection.api_url)
            .await?
            .is_some())
}

/// The pairing in progress with `connection`'s server, checked on, as a
/// sign-in state.
///
/// # Errors
///
/// * [`RouteError::Reqwest`] if the server can't be reached
/// * [`RouteError::AppState`] if the new sign-in can't be saved
pub async fn pairing_sign_in(connection: &Connection) -> Result<Option<SignIn>, RouteError> {
    Ok(check_pairing(&connection.api_url).await?.map(SignIn::from))
}

/// Signs the app out of `connection`'s server: it tells the server to sign
/// this device out, where it can, and forgets its tokens.
///
/// # Errors
///
/// * [`RouteError::AppState`] if the saved sign-in can't be forgotten
pub async fn sign_out(connection: &Connection) -> Result<(), RouteError> {
    cancel_pairing(&connection.api_url);
    let Some(credentials) = STATE.device_credentials(&connection.api_url).await? else {
        return Ok(());
    };

    let revoked = CLIENT
        .delete(&format!(
            "{}{DEVICES_PATH}/{}",
            server_key(&connection.api_url),
            credentials.device_id
        ))
        .header(
            "authorization",
            &format!("Bearer {}", credentials.access_token),
        )
        .send()
        .await;
    if let Err(e) = revoked {
        log::warn!("Couldn't tell the server this app signed out: {e:?}");
    }

    signed_in(&connection.api_url, None).await
}

/// Handles pairing with a connection's server, named by the `name` query
/// parameter: `POST` starts, `DELETE` cancels. Answers with the connection's
/// sign-in state.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] for any other method
/// * [`RouteError::MissingQueryParam`] if `name` is missing
/// * [`RouteError::RouteFailed`] if there's no connection by that name
/// * [`RouteError::Reqwest`] if the server can't be reached
/// * [`RouteError::AppState`] if the new sign-in can't be saved
pub async fn connection_pair_route(req: RouteRequest) -> Result<Content, RouteError> {
    let name = req
        .query
        .get("name")
        .ok_or(RouteError::MissingQueryParam("name"))?;
    let connection = STATE
        .get_connections()
        .await?
        .into_iter()
        .find(|connection| &connection.name == name)
        .ok_or_else(|| RouteError::RouteFailed(format!("No connection named {name}").into()))?;

    let state = match req.method {
        Method::Post => match start_pairing(&connection.api_url).await {
            Ok(progress) => SignIn::from(progress),
            Err(RouteError::Reqwest(e)) => {
                log::debug!("connection_pair_route: {e:?}");
                SignIn::PairingFailed("Couldn't reach the server".to_string())
            }
            Err(e) => return Err(e),
        },
        Method::Delete => {
            cancel_pairing(&connection.api_url);
            SignIn::NotNeeded
        }
        _ => return Err(RouteError::UnsupportedMethod),
    };

    Ok(Content::builder()
        .with_fragments(connection_sign_in(&connection, Some(state)))
        .build())
}

/// Handles setup's pairing step: `POST` pairs again, and `GET` checks
/// whether the app was approved, moving on to the music step once it is.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] for any other method
/// * [`RouteError::MissingConnection`] if setup hasn't chosen a server
/// * [`RouteError::AppState`] if the new sign-in can't be saved
pub async fn setup_pair_route(req: RouteRequest) -> Result<Content, RouteError> {
    let connection = STATE
        .get_current_connection()
        .await?
        .ok_or(RouteError::MissingConnection)?;

    let progress = match req.method {
        Method::Post => start_pairing(&connection.api_url).await,
        Method::Get => check_pairing(&connection.api_url)
            .await
            .map(|progress| progress.unwrap_or(PairingProgress::SignedIn)),
        _ => return Err(RouteError::UnsupportedMethod),
    };

    Ok(Content::builder()
        .with_fragments(setup_step(progress))
        .build())
}

/// The setup step for how pairing is going: the code to approve, why it
/// didn't work, or the music step once the app is signed in (or the server
/// can't pair, which needs nothing more).
#[must_use]
pub fn setup_step(progress: Result<PairingProgress, RouteError>) -> Containers {
    match progress {
        Ok(PairingProgress::Waiting { user_code }) => setup::pairing_step(&user_code),
        Ok(PairingProgress::Failed(message)) => setup::pairing_failed_step(&message),
        Ok(PairingProgress::SignedIn | PairingProgress::Unsupported) => setup::music_step(),
        Err(e) => {
            log::debug!("setup pairing: {e:?}");
            setup::pairing_failed_step("Couldn't reach the server")
        }
    }
}

/// The current server's address, for the devices section.
/// The server the settings sections talk to. Like the other server
/// sections, a missing or unavailable server is a
/// [`RouteError::BackendUnavailable`], which the section shows as a message
/// instead of failing the page.
async fn current_host() -> Result<String, RouteError> {
    let state = crate::convert_state(&STATE).await;
    Ok(crate::routes::require_ready_connection(&state)?
        .api_url
        .clone())
}

/// What the devices section shows for the server at `host`.
async fn fetch_devices(host: &str) -> Result<DevicesView, RouteError> {
    let response = CLIENT
        .get(&format!("{host}{DEVICES_PATH}"))
        .for_server()
        .send()
        .await?;

    let status = response.status();
    if status == StatusCode::NotFound {
        return Ok(DevicesView::Unsupported);
    }
    if status == StatusCode::Unauthorized {
        return Ok(DevicesView::SignedOut);
    }
    if !status.is_success() {
        let message = format!("Error: {status} {}", response.text().await?);
        log::error!("{message}");
        return Err(RouteError::RouteFailed(message.into()));
    }

    Ok(DevicesView::Devices(response.json::<Devices>().await?))
}

/// A toast saying what went wrong, starting with `what`, when `response`
/// failed, and nothing when it succeeded.
async fn failure(response: switchy::http::Response, what: &str) -> Result<Containers, RouteError> {
    let status = response.status();
    if status.is_success() {
        return Ok(vec![]);
    }
    let reason = response.text().await?;
    log::error!("{what}: {status:?} {reason}");
    Ok(toast(&format!("{what}: {reason}")))
}

/// The devices section for the server at `host`, with `fragments` to apply
/// along with it.
async fn section(host: &str, fragments: Containers) -> Result<Content, RouteError> {
    Ok(Content::builder()
        .with_fragments(ui::devices_content(&fetch_devices(host).await?))
        .with_fragments(fragments)
        .build())
}

/// Handles the devices section: `GET` shows it, and `POST` with
/// `requireSignIn` in the query turns requiring sign-in on or off.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not GET or POST
/// * [`RouteError::BackendUnavailable`] if no server connection is configured or ready
/// * [`RouteError::Reqwest`] if an HTTP request to the server fails
/// * [`RouteError::RouteFailed`] if the server can't list its devices
pub async fn devices_route(req: RouteRequest) -> Result<Content, RouteError> {
    let host = current_host().await?;

    let fragments = match req.method {
        Method::Get => vec![],
        Method::Post => {
            let require = req
                .query
                .get("requireSignIn")
                .is_some_and(|value| value == "true");
            let response = CLIENT
                .post(&format!("{host}/auth/settings"))
                .json(&moosicbox_auth_models::AuthSettings {
                    require_sign_in: require,
                })
                .for_server()
                .send()
                .await?;
            failure(response, "Couldn't change whether sign-in is required").await?
        }
        _ => return Err(RouteError::UnsupportedMethod),
    };

    section(&host, fragments).await
}

/// Handles checking for devices waiting to be approved (`GET`).
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not GET
/// * [`RouteError::BackendUnavailable`] if no server connection is configured or ready
/// * [`RouteError::Reqwest`] if an HTTP request to the server fails
/// * [`RouteError::RouteFailed`] if the server can't list its devices
pub async fn pending_devices_route(req: RouteRequest) -> Result<Content, RouteError> {
    if !matches!(req.method, Method::Get) {
        return Err(RouteError::UnsupportedMethod);
    }
    let host = current_host().await?;
    let pending = match fetch_devices(&host).await? {
        DevicesView::Devices(devices) => devices.pending,
        DevicesView::Unsupported | DevicesView::SignedOut => vec![],
    };
    Ok(Content::builder()
        .with_fragments(ui::pending_devices(&pending))
        .build())
}

/// Handles approving (`POST`) or turning down (`DELETE`) the device waiting
/// to pair with the `code` query parameter, answering with the devices
/// section.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not POST or DELETE
/// * [`RouteError::MissingQueryParam`] if there's no `code`
/// * [`RouteError::BackendUnavailable`] if no server connection is configured or ready
/// * [`RouteError::Reqwest`] if an HTTP request to the server fails
/// * [`RouteError::RouteFailed`] if the server can't list its devices
pub async fn pending_device_route(req: RouteRequest) -> Result<Content, RouteError> {
    let code = req
        .query
        .get("code")
        .ok_or(RouteError::MissingQueryParam("code"))?;
    let (action, what) = match req.method {
        Method::Post => ("approve", "Couldn't approve the device"),
        Method::Delete => ("deny", "Couldn't turn the device down"),
        _ => return Err(RouteError::UnsupportedMethod),
    };
    let host = current_host().await?;

    let response = CLIENT
        .post(&format!(
            "{host}{DEVICES_PATH}/pending/{}/{action}",
            moosicbox_app_native_ui::albums::encode_query_value(code)
        ))
        .for_server()
        .send()
        .await?;
    let fragments = failure(response, what).await?;

    section(&host, fragments).await
}

/// Handles signing out (`DELETE`) the device with the `id` query parameter,
/// answering with the devices section. Signing out this app forgets its
/// sign-in and reconnects.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not DELETE
/// * [`RouteError::MissingQueryParam`] if there's no `id`
/// * [`RouteError::BackendUnavailable`] if no server connection is configured or ready
/// * [`RouteError::Reqwest`] if an HTTP request to the server fails
/// * [`RouteError::AppState`] if this app's sign-in can't be forgotten
/// * [`RouteError::RouteFailed`] if the server can't list its devices
pub async fn device_route(req: RouteRequest) -> Result<Content, RouteError> {
    if !matches!(req.method, Method::Delete) {
        return Err(RouteError::UnsupportedMethod);
    }
    let id = req
        .query
        .get("id")
        .ok_or(RouteError::MissingQueryParam("id"))?;
    let host = current_host().await?;

    let response = CLIENT
        .delete(&format!(
            "{host}{DEVICES_PATH}/{}",
            moosicbox_app_native_ui::albums::encode_query_value(id)
        ))
        .for_server()
        .send()
        .await?;

    // Signing out is confirmed in a dialog, which closes as the list updates
    let mut fragments = dialog_slot();
    let failed = failure(response, "Couldn't sign the device out").await?;
    let this_app = STATE
        .device_credentials(&host)
        .await?
        .is_some_and(|credentials| &credentials.device_id == id);
    if failed.is_empty() && this_app {
        signed_in(&host, None).await?;
    }
    fragments.extend(failed);

    section(&host, fragments).await
}

#[cfg(test)]
mod tests {

    use super::*;

    #[test]
    fn pairing_progress_becomes_the_sign_in_state() {
        assert_eq!(
            SignIn::from(PairingProgress::Waiting {
                user_code: "BCDF-GHJK".to_string()
            }),
            SignIn::Pairing {
                user_code: "BCDF-GHJK".to_string()
            }
        );
        assert_eq!(SignIn::from(PairingProgress::SignedIn), SignIn::SignedIn);
    }

    #[test]
    fn the_app_pairs_under_a_name_that_says_what_it_is() {
        assert!(device_name().starts_with("MoosicBox app on "));
    }

    #[test]
    fn pairings_are_kept_per_server_address() {
        assert_eq!(server_key("http://server:8000/ "), "http://server:8000");
        pairings().insert(
            server_key("http://pairing-test:1/"),
            Pairing {
                device_code: "code".to_string(),
                user_code: "BCDF-GHJK".to_string(),
                interval: Duration::from_secs(3),
                last_poll: None,
            },
        );
        cancel_pairing("http://pairing-test:1");
        assert!(!pairings().contains_key("http://pairing-test:1"));
    }
}
