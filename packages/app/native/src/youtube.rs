//! The `YouTube` settings section's routes, and the banner asking to sign
//! in again.
//!
//! The routes pass the section's forms to the server's `/youtube` endpoints
//! and answer with the section again, and the banner: fragments that replace
//! them by their IDs. While a phone sign-in waits, its checks answer with
//! its part alone.
//!
//! The banner follows the sign-in's health: the server's
//! `YOUTUBE_AUTH_HEALTH` websocket events for the profile in use, its auth
//! state when the connection is ready, and every section the routes load.

use std::{collections::BTreeMap, sync::RwLock};

use hyperchad::{
    renderer::{Content, View},
    router::RouteRequest,
};
use moosicbox_app_native_ui::youtube::{
    self as ui, BrowserLocation, DetectedBrowsers, FormError, YoutubeSettings, auth_mode_from_form,
    browser_cookies_from_form, cookies_from_form, po_token_from_form, provisioning_from_form,
    sync_report_message, update_outcome_message, use_browser_from_form,
};
use moosicbox_auth_models::DeviceRights;
use moosicbox_youtube_models::{
    auth::AuthMode,
    detect::DetectedBrowser,
    health::{AuthHealth, AuthHealthEvent, ReconnectReason},
    status::{
        AuthStatus, DeviceSignIn, SetAuthModeRequest, SetBrowserCookiesRequest, SetPoTokenRequest,
        YoutubeStatus,
    },
    sync::{SyncReport, SyncStatus},
    ytdlp::UpdateOutcome,
};
use switchy::http::{
    RequestBuilder,
    models::{Method, StatusCode},
};

use crate::{
    RENDERER, STATE, convert_state,
    routes::{CLIENT, ForServer as _, RouteError, server_host, titled},
};

/// Why the profile in use's `YouTube` sign-in stopped working, when it did.
static RECONNECT: RwLock<Option<ReconnectReason>> = RwLock::new(None);

/// Why the `YouTube` sign-in stopped working, when it did (what the banner
/// shows).
pub fn reconnect_reason() -> Option<ReconnectReason> {
    // Others can't sign in again
    if moosicbox_app_native_ui::rights::current() != DeviceRights::Full {
        return None;
    }
    *RECONNECT
        .read()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Notes the sign-in's `health`, answering whether what the banner shows
/// changed.
fn note_health(health: AuthHealth) -> bool {
    let reason = health.reason();
    let mut known = RECONNECT
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let changed = *known != reason;
    *known = reason;
    changed
}

/// Notes the sign-in's `health`, and shows the banner (or takes it away)
/// when that changed.
async fn show_health(health: AuthHealth) {
    if !note_health(health) {
        return;
    }
    let Some(renderer) = RENDERER.get() else {
        return;
    };
    let view = View::builder()
        .with_fragments(ui::youtube_reconnect_banners(reconnect_reason()))
        .build();
    if let Err(e) = crate::rights::render(renderer.as_ref(), view).await {
        log::error!("youtube: failed to render the reconnect banner: {e:?}");
    }
}

/// Reads the sign-in's health from the server (when the connection becomes
/// ready, or the profile changes) and shows it. A server without `YouTube`
/// has nothing to reconnect.
pub async fn refresh_health() {
    let Ok(host) = server_host().await else {
        return;
    };
    let Some(health) = read_health(&host).await else {
        return;
    };
    show_health(health).await;
}

/// The sign-in's health as the server at `host` says, `None` when it can't
/// be asked.
async fn read_health(host: &str) -> Option<AuthHealth> {
    match exchange(CLIENT.get(&format!("{host}/youtube/auth"))).await {
        Ok(Ok(body)) => {
            Some(serde_json::from_str::<AuthStatus>(&body).map_or_default(|status| status.health))
        }
        // A server without YouTube has nothing to reconnect
        Ok(Err(_)) => Some(AuthHealth::Ok),
        Err(e) => {
            log::debug!("youtube: couldn't read the sign-in's health: {e:?}");
            None
        }
    }
}

/// Handles a message from the server: a change of the profile in use's
/// sign-in health shows (or takes away) the banner.
pub async fn handle_ws_message(message: moosicbox_ws::models::OutboundPayload) {
    let moosicbox_ws::models::OutboundPayload::YoutubeAuthHealth(event) = message else {
        return;
    };
    let event: AuthHealthEvent = match serde_json::from_value(event.payload) {
        Ok(event) => event,
        Err(e) => {
            log::warn!("youtube: unreadable sign-in health event: {e:?}");
            return;
        }
    };
    if event.profile != crate::profile().await {
        return;
    }
    show_health(event.health).await;
}

/// What a change in the section did: a note on success, or why it failed.
enum Outcome {
    /// Nothing to say
    Quiet,
    /// What it did
    Done(String),
    /// Why it failed
    Failed(String),
    /// The browsers a search for signed-in browsers found
    Browsers(BrowserLocation, Vec<DetectedBrowser>),
}

/// A server's answer that wasn't a success: its status and body.
struct Refusal {
    status: StatusCode,
    body: String,
}

impl Refusal {
    /// Why it failed: the server's own words where it says.
    fn message(&self) -> String {
        let body = self.body.trim();
        if body.is_empty() {
            format!("The server couldn't do that ({})", self.status)
        } else {
            body.to_string()
        }
    }
}

/// Sends `request` to the server, answering with its body on success, or
/// its status and body.
async fn exchange(request: RequestBuilder) -> Result<Result<String, Refusal>, RouteError> {
    let response = request.for_server().send().await?;
    let status = response.status();
    let body = response.text().await?;
    if status.is_success() {
        return Ok(Ok(body));
    }
    Ok(Err(Refusal { status, body }))
}

/// Sends `request` to the server, answering with its body on success, or a
/// message saying why it failed (the server's own words where it says).
async fn send(request: RequestBuilder) -> Result<Result<String, String>, RouteError> {
    Ok(exchange(request).await?.map_err(|refusal| {
        log::error!(
            "youtube settings: the server answered {}: {}",
            refusal.status,
            refusal.body
        );
        refusal.message()
    }))
}

/// The section's answer: the section, freshly loaded from the server, with
/// what the change did.
async fn section(outcome: Outcome) -> Result<Content, RouteError> {
    Ok(fragments(markup(&outcome).await?))
}

/// The settings only `YouTube` has, by its source id, to show under its
/// common ones in `settings` (none when the server has no `YouTube`). A
/// section that can't be loaded says why.
///
/// # Errors
///
/// * [`RouteError::BackendUnavailable`] or [`RouteError::MissingConnection`]
///   without a server
/// * [`RouteError::Reqwest`] if a request to the server fails
pub async fn settings_extras(
    settings: &[moosicbox_app_models::MusicApiSettings],
) -> Result<BTreeMap<String, hyperchad::template::Containers>, RouteError> {
    if !settings.iter().any(|x| x.id == ui::YOUTUBE_SOURCE_ID) {
        return Ok(BTreeMap::new());
    }
    let section = match section_markup(&Outcome::Quiet).await {
        Err(RouteError::RouteFailed(e)) => {
            ui::youtube_settings_unavailable(&format!("Couldn't load YouTube's settings: {e}"))
        }
        other => other?,
    };
    Ok(BTreeMap::from([(
        ui::YOUTUBE_SOURCE_ID.to_string(),
        section,
    )]))
}

/// The section, freshly loaded from the server, with what a change did, and
/// the banner.
async fn markup(outcome: &Outcome) -> Result<hyperchad::template::Containers, RouteError> {
    let mut markup = section_markup(outcome).await?;
    markup.extend(ui::youtube_reconnect_banners(reconnect_reason()));
    Ok(markup)
}

/// The section, freshly loaded from the server, with what a change did.
async fn section_markup(outcome: &Outcome) -> Result<hyperchad::template::Containers, RouteError> {
    let host = server_host().await?;
    let status = match send(CLIENT.get(&format!("{host}/youtube/status"))).await? {
        Ok(body) => serde_json::from_str::<YoutubeStatus>(&body)
            .map_err(|e| RouteError::RouteFailed(e.into()))?,
        Err(message) => {
            return Ok(ui::youtube_settings_unavailable(&format!(
                "Couldn't load YouTube's settings: {message}"
            )));
        }
    };
    // A profile without a provider has no sync
    let sync = send(CLIENT.get(&format!("{host}/youtube/sync")))
        .await?
        .ok()
        .and_then(|body| serde_json::from_str::<SyncStatus>(&body).ok());
    let (message, error) = match outcome {
        Outcome::Quiet | Outcome::Browsers(..) => (None, None),
        Outcome::Done(message) => (Some(message.as_str()), None),
        Outcome::Failed(error) => (None, Some(error.as_str())),
    };
    let browsers = match outcome {
        Outcome::Browsers(location, browsers) => Some(DetectedBrowsers {
            location: *location,
            browsers,
        }),
        Outcome::Quiet | Outcome::Done(_) | Outcome::Failed(_) => None,
    };

    note_health(status.auth.health);
    Ok(ui::youtube_settings(&YoutubeSettings {
        host: &host,
        status: &status,
        sync: sync.as_ref(),
        can_upload_cookies: crate::host::can_pick_files(),
        browsers,
        message,
        error,
    }))
}

/// `markup` as fragments that replace the elements with their IDs.
fn fragments(markup: hyperchad::template::Containers) -> Content {
    Content::builder().with_fragments(markup).build()
}

/// The answer to a sign-in change: the section, showing the sign-in when it
/// worked, else saying why it didn't.
async fn signed_in(result: Result<String, String>) -> Result<Content, RouteError> {
    section(match result {
        Ok(_) => Outcome::Quiet,
        Err(error) => Outcome::Failed(error),
    })
    .await
}

/// The form a section form posted, by field name.
fn form(req: &RouteRequest) -> Result<BTreeMap<String, String>, RouteError> {
    Ok(req.parse_form::<BTreeMap<String, String>>()?)
}

/// Fails unless `req` is a `method` request.
fn require(req: &RouteRequest, method: Method) -> Result<(), RouteError> {
    if req.method == method {
        Ok(())
    } else {
        Err(RouteError::UnsupportedMethod)
    }
}

/// Handles loading the `YouTube` settings section.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not GET
/// * [`RouteError::BackendUnavailable`] or [`RouteError::MissingConnection`]
///   without a server
/// * [`RouteError::Reqwest`] if a request to the server fails
/// * [`RouteError::RouteFailed`] if the server's status isn't what's expected
pub async fn settings_route(req: RouteRequest) -> Result<Content, RouteError> {
    require(&req, Method::Get)?;
    section(Outcome::Quiet).await
}

/// Handles setting (or, with "Default", clearing) the auth mode.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not POST
/// * [`RouteError::ParseBody`] if the form is invalid
/// * [`RouteError::BackendUnavailable`] or [`RouteError::MissingConnection`]
///   without a server
/// * [`RouteError::Reqwest`] if a request to the server fails
pub async fn auth_mode_route(req: RouteRequest) -> Result<Content, RouteError> {
    require(&req, Method::Post)?;
    let form = form(&req)?;
    let parsed = auth_mode_from_form(&form);
    let mode = match parsed {
        Ok(mode) => mode,
        Err(e) => return section(Outcome::Failed(e.to_string())).await,
    };
    let host = server_host().await?;
    let result = send(
        CLIENT
            .put(&format!("{host}/youtube/auth/mode"))
            .json(&SetAuthModeRequest { mode }),
    )
    .await?;
    signed_in(result).await
}

/// Handles signing in with a pasted `cookies.txt`: the server checks that
/// it signs in.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not POST
/// * [`RouteError::ParseBody`] if the form is invalid
/// * [`RouteError::BackendUnavailable`] or [`RouteError::MissingConnection`]
///   without a server
/// * [`RouteError::Reqwest`] if a request to the server fails
pub async fn cookies_route(req: RouteRequest) -> Result<Content, RouteError> {
    require(&req, Method::Post)?;
    let form = form(&req)?;
    let contents = match cookies_from_form(&form) {
        Ok(contents) => contents,
        Err(e) => return invalid(&e).await,
    };
    upload_cookies(contents.into_bytes()).await
}

/// Signs in with the `cookies.txt` `contents` (the server checks that it
/// signs in), answering every music service's settings, or the section
/// saying why it didn't.
async fn upload_cookies(contents: Vec<u8>) -> Result<Content, RouteError> {
    let host = server_host().await?;
    let result = send(
        CLIENT
            .post(&format!("{host}/youtube/auth/cookies"))
            .header("content-type", "text/plain")
            .body(bytes::Bytes::from(contents)),
    )
    .await?;
    signed_in(result).await
}

/// Handles signing in with a `cookies.txt` the user picks: the host's file
/// picker chooses it, and the server checks that it signs in. Cancelling
/// leaves the section as it is.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not POST
/// * [`RouteError::BackendUnavailable`] or [`RouteError::MissingConnection`]
///   without a server
/// * [`RouteError::Reqwest`] if a request to the server fails
pub async fn cookies_file_route(req: RouteRequest) -> Result<Content, RouteError> {
    require(&req, Method::Post)?;
    let Some(path) = crate::host::pick_file("Choose a cookies.txt", &["txt"]).await else {
        return section(Outcome::Quiet).await;
    };
    let contents = match switchy::fs::unsync::read(&path).await {
        Ok(contents) => contents,
        Err(e) => {
            return section(Outcome::Failed(format!("Couldn't read {path}: {e}"))).await;
        }
    };
    upload_cookies(contents).await
}

/// Handles signing in with the cookies of a browser on the server's
/// machine.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not POST
/// * [`RouteError::ParseBody`] if the form is invalid
/// * [`RouteError::BackendUnavailable`] or [`RouteError::MissingConnection`]
///   without a server
/// * [`RouteError::Reqwest`] if a request to the server fails
pub async fn browser_cookies_route(req: RouteRequest) -> Result<Content, RouteError> {
    require(&req, Method::Post)?;
    let form = form(&req)?;
    let parsed = browser_cookies_from_form(&form);
    let browser = match parsed {
        Ok(browser) => browser,
        Err(e) => return section(Outcome::Failed(e.to_string())).await,
    };
    let host = server_host().await?;
    let result = send(
        CLIENT
            .put(&format!("{host}/youtube/auth/browser-cookies"))
            .json(&SetBrowserCookiesRequest { browser }),
    )
    .await?;
    signed_in(result).await
}

/// Handles finding the browsers signed in to `YouTube`: the server's, when
/// it's on this computer (it answers requests from its own machine only),
/// else this computer's, which the app reads itself.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not POST
/// * [`RouteError::BackendUnavailable`] or [`RouteError::MissingConnection`]
///   without a server
/// * [`RouteError::Reqwest`] if a request to the server fails
pub async fn detect_browsers_route(req: RouteRequest) -> Result<Content, RouteError> {
    require(&req, Method::Post)?;
    let host = server_host().await?;
    let answer = exchange(CLIENT.get(&format!("{host}/youtube/auth/detected-browsers"))).await?;
    let outcome = match answer {
        Ok(body) => serde_json::from_str::<Vec<DetectedBrowser>>(&body).map_or_else(
            |e| Outcome::Failed(format!("The server's browsers didn't parse: {e}")),
            |browsers| Outcome::Browsers(BrowserLocation::Server, browsers),
        ),
        // The server is elsewhere (or doesn't detect browsers): this
        // computer's browsers can sign it in instead
        Err(refusal) if is_elsewhere(&refusal) => {
            log::debug!(
                "youtube settings: the server can't list its browsers here ({}); reading this computer's",
                refusal.status
            );
            match local_browsers().await {
                Ok(browsers) => Outcome::Browsers(BrowserLocation::ThisComputer, browsers),
                Err(error) => Outcome::Failed(error),
            }
        }
        Err(refusal) => {
            log::error!(
                "youtube settings: the server answered {}: {}",
                refusal.status,
                refusal.body
            );
            Outcome::Failed(refusal.message())
        }
    };
    section(outcome).await
}

/// Whether the server refused to list its browsers because it isn't on
/// this computer (`403`), or can't list them (`404`: a server from before
/// browser detection).
const fn is_elsewhere(refusal: &Refusal) -> bool {
    matches!(refusal.status, StatusCode::Forbidden | StatusCode::NotFound)
}

/// The browsers on this computer and whether each is signed in to `YouTube`
/// (without `youtube-detect`, this app can't read them).
#[cfg_attr(not(feature = "youtube-detect"), allow(clippy::unused_async))]
async fn local_browsers() -> Result<Vec<DetectedBrowser>, String> {
    #[cfg(feature = "youtube-detect")]
    {
        crate::youtube_browsers::detect().await
    }
    #[cfg(not(feature = "youtube-detect"))]
    {
        Err(NO_LOCAL_BROWSERS.to_string())
    }
}

/// The youtube.com cookies of `browser` on this computer, to upload
/// (without `youtube-detect`, this app can't read them).
#[cfg_attr(not(feature = "youtube-detect"), allow(clippy::unused_async))]
async fn local_youtube_cookies(
    browser: &moosicbox_youtube_models::auth::BrowserCookies,
) -> Result<String, String> {
    #[cfg(feature = "youtube-detect")]
    {
        crate::youtube_browsers::youtube_cookies(browser).await
    }
    #[cfg(not(feature = "youtube-detect"))]
    {
        let _ = browser;
        Err(NO_LOCAL_BROWSERS.to_string())
    }
}

/// Why this app can't sign a server elsewhere in with a browser here.
#[cfg(not(feature = "youtube-detect"))]
const NO_LOCAL_BROWSERS: &str = "The server is on another computer, and this app can't read \
     browsers: sign in with your phone, or paste cookies instead";

/// Handles signing in with a detected browser: the server reads one on its
/// computer itself; one on this computer has its youtube.com cookies
/// uploaded.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not POST
/// * [`RouteError::ParseBody`] if the form is invalid
/// * [`RouteError::BackendUnavailable`] or [`RouteError::MissingConnection`]
///   without a server
/// * [`RouteError::Reqwest`] if a request to the server fails
pub async fn use_browser_route(req: RouteRequest) -> Result<Content, RouteError> {
    require(&req, Method::Post)?;
    let form = form(&req)?;
    let (browser, location) = match use_browser_from_form(&form) {
        Ok(parsed) => parsed,
        Err(e) => return invalid(&e).await,
    };
    match location {
        BrowserLocation::Server => {
            let host = server_host().await?;
            let result = send(
                CLIENT
                    .post(&format!("{host}/youtube/auth/use-browser"))
                    .json(&SetBrowserCookiesRequest { browser }),
            )
            .await?;
            signed_in(result).await
        }
        BrowserLocation::ThisComputer => match local_youtube_cookies(&browser).await {
            Ok(jar) => upload_cookies(jar.into_bytes()).await,
            Err(error) => section(Outcome::Failed(error)).await,
        },
    }
}

/// Handles the phone sign-in: `POST` starts it (or gets a new code), and
/// `GET` checks on it.
///
/// While it waits, a check answers with its part alone (so what's typed
/// elsewhere in the section stays); once it ends, with the section: signed
/// in, why it failed, or that the code expired.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not GET or
///   POST
/// * [`RouteError::BackendUnavailable`] or [`RouteError::MissingConnection`]
///   without a server
/// * [`RouteError::Reqwest`] if a request to the server fails
/// * [`RouteError::RouteFailed`] if the server's auth state isn't what's
///   expected
pub async fn phone_sign_in_route(req: RouteRequest) -> Result<Content, RouteError> {
    let host = server_host().await?;
    match req.method {
        Method::Post => {
            let result = send(CLIENT.post(&format!("{host}/youtube/auth/device"))).await?;
            signed_in(result).await
        }
        Method::Get => {
            let result = send(CLIENT.get(&format!("{host}/youtube/auth"))).await?;
            let body = match result {
                Ok(body) => body,
                Err(error) => return section(Outcome::Failed(error)).await,
            };
            let auth = parse_auth(&body)?;
            section(match phone_outcome(&auth) {
                Some(outcome) => outcome,
                // Still waiting: its part alone
                None => return Ok(fragments(ui::phone_sign_in(&auth))),
            })
            .await
        }
        _ => Err(RouteError::UnsupportedMethod),
    }
}

/// The server's auth state in `body`.
fn parse_auth(body: &str) -> Result<AuthStatus, RouteError> {
    serde_json::from_str(body).map_err(|e| RouteError::RouteFailed(e.into()))
}

/// What a phone sign-in that was waiting came to, by the auth state `auth`:
/// `None` while it still waits.
fn phone_outcome(auth: &AuthStatus) -> Option<Outcome> {
    match &auth.device_sign_in {
        Some(DeviceSignIn::Waiting { .. }) => None,
        // The section says why
        Some(DeviceSignIn::Failed { .. }) => Some(Outcome::Quiet),
        None if auth.mode == AuthMode::OAuth && auth.is_signed_in() => {
            Some(Outcome::Done("Signed in with your phone".to_string()))
        }
        None => Some(Outcome::Failed(
            "The code expired before it was approved: get a new one".to_string(),
        )),
    }
}

/// Handles drawing a QR code of the query's `text` as an SVG image.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not GET
/// * [`RouteError::MissingQueryParam`] without `text`
/// * [`RouteError::RouteFailed`] if `text` is too long for a QR code
pub fn qr_code_route(req: &RouteRequest) -> Result<Content, RouteError> {
    require(req, Method::Get)?;
    let text = req
        .query
        .get("text")
        .filter(|text| !text.is_empty())
        .ok_or(RouteError::MissingQueryParam("text"))?;
    let svg = ui::qr_code_svg(text)
        .ok_or_else(|| RouteError::RouteFailed("The text is too long for a QR code".into()))?;
    Ok(Content::Raw {
        data: svg.into_bytes().into(),
        content_type: "image/svg+xml".to_string(),
    })
}

/// Handles signing out of `YouTube`: the profile's auth mode, cookies, and
/// tokens are cleared (what the account synced stays in the library).
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not POST
/// * [`RouteError::BackendUnavailable`] or [`RouteError::MissingConnection`]
///   without a server
/// * [`RouteError::Reqwest`] if a request to the server fails
pub async fn sign_out_route(req: RouteRequest) -> Result<Content, RouteError> {
    require(&req, Method::Post)?;
    let host = server_host().await?;
    let result = send(CLIENT.delete(&format!("{host}/youtube/auth"))).await?;
    changed(result, "Signed out of YouTube").await
}

/// Handles the page with the `YouTube` section alone, where the banner
/// asking to sign in again leads.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not GET
pub async fn sign_in_page_route(req: RouteRequest) -> Result<Content, RouteError> {
    require(&req, Method::Get)?;
    let state = convert_state(&STATE).await;
    Ok(titled(
        moosicbox_app_native_ui::page(&state, &ui::youtube_sign_in_page_content()),
        "YouTube",
    )
    .into())
}

/// The section after a change `result`, saying `done` when it worked.
async fn changed(result: Result<String, String>, done: &str) -> Result<Content, RouteError> {
    section(match result {
        Ok(_) => Outcome::Done(done.to_string()),
        Err(error) => Outcome::Failed(error),
    })
    .await
}

/// The section saying why a form couldn't be saved.
async fn invalid(error: &FormError) -> Result<Content, RouteError> {
    section(Outcome::Failed(error.to_string())).await
}

/// Handles setting (or, with "Default", clearing) the PO token.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not POST
/// * [`RouteError::ParseBody`] if the form is invalid
/// * [`RouteError::BackendUnavailable`] or [`RouteError::MissingConnection`]
///   without a server
/// * [`RouteError::Reqwest`] if a request to the server fails
pub async fn po_token_route(req: RouteRequest) -> Result<Content, RouteError> {
    require(&req, Method::Post)?;
    let form = form(&req)?;
    let parsed = po_token_from_form(&form);
    let po_token = match parsed {
        Ok(po_token) => po_token,
        Err(e) => return invalid(&e).await,
    };
    let host = server_host().await?;
    let result = send(
        CLIENT
            .put(&format!("{host}/youtube/auth/po-token"))
            .json(&SetPoTokenRequest { po_token }),
    )
    .await?;
    changed(result, "Saved the PO token setting").await
}

/// Handles setting (or, with "Default", clearing) where yt-dlp comes from.
/// A download is installed before it's saved, so this can take a while.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not POST
/// * [`RouteError::ParseBody`] if the form is invalid
/// * [`RouteError::BackendUnavailable`] or [`RouteError::MissingConnection`]
///   without a server
/// * [`RouteError::Reqwest`] if a request to the server fails
pub async fn provisioning_route(req: RouteRequest) -> Result<Content, RouteError> {
    require(&req, Method::Post)?;
    let form = form(&req)?;
    let parsed = provisioning_from_form(&form);
    let provisioning = match parsed {
        Ok(provisioning) => provisioning,
        Err(e) => return invalid(&e).await,
    };
    let host = server_host().await?;
    let url = format!("{host}/youtube/provisioning");
    let result = match &provisioning {
        Some(provisioning) => send(CLIENT.put(&url).json(provisioning)).await?,
        None => send(CLIENT.delete(&url)).await?,
    };
    changed(result, "Saved where yt-dlp comes from").await
}

/// Handles checking for a new managed yt-dlp now, installing it if there's
/// one.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not POST
/// * [`RouteError::BackendUnavailable`] or [`RouteError::MissingConnection`]
///   without a server
/// * [`RouteError::Reqwest`] if a request to the server fails
pub async fn update_route(req: RouteRequest) -> Result<Content, RouteError> {
    require(&req, Method::Post)?;
    let host = server_host().await?;
    let result = send(CLIENT.post(&format!("{host}/youtube/provisioning/update"))).await?;
    section(match result {
        Ok(body) => Outcome::Done(serde_json::from_str::<UpdateOutcome>(&body).map_or_else(
            |_| "Checked for a new yt-dlp".to_string(),
            |outcome| update_outcome_message(&outcome),
        )),
        Err(error) => Outcome::Failed(error),
    })
    .await
}

/// Handles syncing the signed-in account's library now.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not POST
/// * [`RouteError::BackendUnavailable`] or [`RouteError::MissingConnection`]
///   without a server
/// * [`RouteError::Reqwest`] if a request to the server fails
pub async fn sync_route(req: RouteRequest) -> Result<Content, RouteError> {
    require(&req, Method::Post)?;
    let host = server_host().await?;
    let result = send(CLIENT.post(&format!("{host}/youtube/sync"))).await?;
    section(match result {
        Ok(body) => Outcome::Done(serde_json::from_str::<SyncReport>(&body).map_or_else(
            |_| "Synced".to_string(),
            |report| sync_report_message(&report),
        )),
        Err(error) => Outcome::Failed(error),
    })
    .await
}
