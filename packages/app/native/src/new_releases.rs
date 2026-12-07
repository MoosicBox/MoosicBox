//! New releases routes.
//!
//! The server lists a music service's new releases
//! (`/music-api/new-releases`), and which services list them and are signed
//! in (`/media-api`). These routes render the new releases page and its
//! pages of albums.

use hyperchad::renderer::View;
use hyperchad::router::RouteRequest;
use moosicbox_app_native_ui::new_releases::{
    self as ui, NEW_RELEASES_PAGE_SIZE, NewReleaseSources,
};
use moosicbox_media_api_api::models::ApiMediaApi;
use moosicbox_music_models::{ApiSource, api::ApiAlbum};
use moosicbox_paging::Page;
use switchy::http::models::Method;

use crate::{
    STATE, convert_state,
    routes::{CLIENT, ForServer as _, RouteError, require_ready_connection, titled},
};

/// Handles the new releases page, showing the service named by `source`, or
/// the first signed-in one.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not GET
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::Reqwest`] if the request to the server fails
/// * [`RouteError::RouteFailed`] if the server returns an error response
pub async fn new_releases_route(req: RouteRequest) -> Result<View, RouteError> {
    if !matches!(req.method, Method::Get) {
        return Err(RouteError::UnsupportedMethod);
    }

    // An unknown source shows the first signed-in one instead
    let selected = req
        .query
        .get("source")
        .and_then(|source| ApiSource::try_from(source.as_str()).ok());

    let state = convert_state(&STATE).await;
    let host = &require_ready_connection(&state)?.api_url;
    let sources = fetch_sources(host).await?;

    Ok(titled(
        ui::new_releases(&state, &sources, selected.as_ref()),
        "New Releases",
    ))
}

/// Handles a page of a service's new release albums, named by `source`, at
/// `offset`, of at most `limit` albums, with covers `size` wide.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not GET
/// * [`RouteError::MissingQueryParam`] if `source` or `size` is missing
/// * [`RouteError::ParseInt`] if a number is invalid
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::Reqwest`] if the request to the server fails
pub async fn new_releases_albums_route(req: RouteRequest) -> Result<View, RouteError> {
    if !matches!(req.method, Method::Get) {
        return Err(RouteError::UnsupportedMethod);
    }

    let source = ApiSource::try_from(
        req.query
            .get("source")
            .ok_or(RouteError::MissingQueryParam("source"))?
            .as_str(),
    )?;
    let number = |name| req.query.get(name).map(|x| x.parse::<u32>()).transpose();
    let offset = number("offset")?.unwrap_or(0);
    let limit = number("limit")?
        .unwrap_or(NEW_RELEASES_PAGE_SIZE)
        .clamp(1, 100);
    let size = req
        .query
        .get("size")
        .ok_or(RouteError::MissingQueryParam("size"))?
        .parse::<u16>()?;

    let state = convert_state(&STATE).await;
    let host = &require_ready_connection(&state)?.api_url;

    let response = CLIENT
        .get(&format!("{host}/music-api/new-releases"))
        .query_param("apiSource", source.as_ref())
        .query_param("offset", &offset.to_string())
        .query_param("limit", &limit.to_string())
        .for_server()
        .send()
        .await?;

    let status = response.status();
    if !status.is_success() {
        let body = response.text().await?;
        log::error!("new_releases_albums_route: {status} {body}");
        // The server says plainly when the service needs signing in
        let message = if status.is_client_error() && !body.trim().is_empty() {
            body
        } else {
            format!(
                "Couldn't load {}'s new releases. Try again later.",
                source.to_string_display()
            )
        };
        return Ok(ui::new_releases_message(&message).into());
    }

    let albums: Page<ApiAlbum> = response.json().await?;

    Ok(ui::new_releases_albums(host, &source, &albums, size).into())
}

/// Fetches which music services list new releases, split by whether they're
/// signed in.
async fn fetch_sources(host: &str) -> Result<NewReleaseSources, RouteError> {
    let response = CLIENT
        .get(&format!("{host}/media-api"))
        .for_server()
        .send()
        .await?;

    if !response.status().is_success() {
        let message = format!("Error: {} {}", response.status(), response.text().await?);
        log::error!("{message}");
        return Err(RouteError::RouteFailed(message.into()));
    }

    let music_apis: Page<ApiMediaApi> = response.json().await?;

    Ok(new_release_sources(music_apis.into_items()))
}

/// Splits the music services that list new releases by whether they're
/// signed in, skipping services the app doesn't know.
fn new_release_sources(music_apis: impl IntoIterator<Item = ApiMediaApi>) -> NewReleaseSources {
    let mut sources = NewReleaseSources::default();

    for api in music_apis {
        if !api.supports_new_releases {
            continue;
        }
        let Ok(source) = ApiSource::try_from(api.id.as_str()) else {
            continue;
        };
        if api.logged_in {
            sources.signed_in.push(source);
        } else {
            sources.signed_out.push(source);
        }
    }

    sources
}

#[cfg(test)]
mod tests {
    use moosicbox_media_api_api::models::{AccountDetails, AuthState};

    use super::*;

    fn music_api(source: &ApiSource, logged_in: bool, supports_new_releases: bool) -> ApiMediaApi {
        ApiMediaApi {
            id: source.to_string(),
            name: source.to_string_display(),
            kinds: vec![],
            logged_in,
            account: None,
            account_details: AccountDetails::default(),
            auth_state: AuthState::NotConfigured,
            supports_scan: false,
            scan_enabled: false,
            supports_new_releases,
            supports_search: false,
            supports_video_library: false,
            auth_method: None,
            settings: vec![],
        }
    }

    #[test]
    fn only_services_that_list_new_releases_are_offered_split_by_sign_in() {
        let tidal = ApiSource::register("Tidal", "Tidal");
        let qobuz = ApiSource::register("Qobuz", "Qobuz");
        let other = ApiSource::register("Other", "Other Service");

        let sources = new_release_sources([
            music_api(&tidal, true, true),
            music_api(&qobuz, false, true),
            music_api(&other, true, false),
        ]);

        assert_eq!(
            sources,
            NewReleaseSources {
                signed_in: vec![tidal],
                signed_out: vec![qobuz],
            }
        );
    }
}
