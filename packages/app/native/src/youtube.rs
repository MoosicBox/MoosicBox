//! The `YouTube` settings section's routes.
//!
//! They pass the section's forms to the server's `/youtube` endpoints and
//! answer with the section again (or, when the sign-in changed, with every
//! music service's settings, whose `YouTube` sign-in form follows the auth
//! mode). Answers are fragments that replace the sections by their IDs.

use std::collections::BTreeMap;

use hyperchad::{renderer::Content, router::RouteRequest};
use moosicbox_app_native_ui::youtube::{
    self as ui, FormError, YoutubeSettings, auth_mode_from_form, browser_cookies_from_form,
    cookies_from_form, po_token_from_form, provisioning_from_form, sync_report_message,
    update_outcome_message,
};
use moosicbox_youtube_models::{
    status::{SetAuthModeRequest, SetBrowserCookiesRequest, SetPoTokenRequest, YoutubeStatus},
    sync::{SyncReport, SyncStatus},
    ytdlp::UpdateOutcome,
};
use switchy::http::{RequestBuilder, models::Method};

use crate::routes::{CLIENT, ForServer as _, RouteError, server_host};

/// What a change in the section did: a note on success, or why it failed.
enum Outcome {
    /// Nothing to say
    Quiet,
    /// What it did
    Done(String),
    /// Why it failed
    Failed(String),
}

/// Sends `request` to the server, answering with its body on success, or a
/// message saying why it failed (the server's own words where it says).
async fn send(request: RequestBuilder) -> Result<Result<String, String>, RouteError> {
    let response = request.for_server().send().await?;
    let status = response.status();
    let body = response.text().await?;
    if status.is_success() {
        return Ok(Ok(body));
    }
    log::error!("youtube settings: the server answered {status}: {body}");
    let body = body.trim();
    Ok(Err(if body.is_empty() {
        format!("The server couldn't do that ({status})")
    } else {
        body.to_string()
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
    let section = match markup(&Outcome::Quiet).await {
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

/// The section, freshly loaded from the server, with what a change did.
async fn markup(outcome: &Outcome) -> Result<hyperchad::template::Containers, RouteError> {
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
        Outcome::Quiet => (None, None),
        Outcome::Done(message) => (Some(message.as_str()), None),
        Outcome::Failed(error) => (None, Some(error.as_str())),
    };

    Ok(ui::youtube_settings(&YoutubeSettings {
        status: &status,
        sync: sync.as_ref(),
        can_upload_cookies: crate::host::can_pick_files(),
        message,
        error,
    }))
}

/// `markup` as fragments that replace the elements with their IDs.
fn fragments(markup: hyperchad::template::Containers) -> Content {
    Content::builder().with_fragments(markup).build()
}

/// The answer to a sign-in change: every music service's settings when it
/// worked (the source's sign-in form follows the auth mode), else the
/// section saying why it didn't.
async fn signed_in(result: Result<String, String>) -> Result<Content, RouteError> {
    match result {
        Ok(_) => crate::routes::music_api_settings_content().await,
        Err(error) => section(Outcome::Failed(error)).await,
    }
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
