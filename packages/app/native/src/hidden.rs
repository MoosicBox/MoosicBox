//! Hidden artists, albums and tracks.
//!
//! The server keeps which library items are hidden (`/library/hidden`). This
//! route renders the hidden items page, and hides and unhides items for it
//! and for the menus.

use std::str::FromStr as _;

use hyperchad::{renderer::Content, router::RouteRequest};
use moosicbox_app_native_ui::{hidden as ui, toast};
use moosicbox_library_models::{HiddenKind, api::ApiHiddenItems};
use switchy::http::models::Method;

use crate::{
    STATE, convert_state,
    routes::{CLIENT, RouteError, server_host, server_json, server_ok, titled},
};

/// Handles the hidden items.
///
/// * `GET` shows the hidden items page.
/// * `POST` hides the item named by `kind` and `id`.
/// * `DELETE` unhides it.
///
/// Hiding and unhiding answer with a message, or with the hidden items when
/// `from=hidden`.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] for any other method
/// * [`RouteError::MissingQueryParam`] if `kind` or `id` is missing
/// * [`RouteError::StrumParse`] if `kind` isn't a kind of item
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::Reqwest`] if a request to the server fails
/// * [`RouteError::RouteFailed`] if the server returns an error response
pub async fn hidden_route(req: RouteRequest) -> Result<Content, RouteError> {
    let host = server_host().await?;
    let url = format!("{host}/library/hidden");

    let request = match req.method {
        Method::Get => {
            let state = convert_state(&STATE).await;
            let items = fetch(&host).await?;
            return Ok(titled(ui::hidden_page(&state, &host, &items), "Hidden").into());
        }
        Method::Post => CLIENT.post(&url),
        Method::Delete => CLIENT.delete(&url),
        _ => return Err(RouteError::UnsupportedMethod),
    };

    let query = |name| {
        req.query
            .get(name)
            .ok_or(RouteError::MissingQueryParam(name))
    };
    let kind = HiddenKind::from_str(query("kind")?)?;
    let request = request
        .query_param("kind", kind.as_ref())
        .query_param("id", query("id")?);
    server_ok(request).await?;

    if req.query.get("from").is_some_and(|from| from == "hidden") {
        let items = fetch(&host).await?;
        return Ok(Content::builder()
            .with_fragments(ui::hidden_content(&host, &items))
            .build());
    }

    let message = if matches!(req.method, Method::Post) {
        "Hidden. Unhide it from Settings."
    } else {
        "Unhidden."
    };

    Ok(Content::builder().with_fragments(toast(message)).build())
}

/// Fetches which library items are hidden, for the menus.
///
/// # Errors
///
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::Reqwest`] if the request to the server fails
/// * [`RouteError::RouteFailed`] if the server returns an error response
pub async fn fetch_hidden_items() -> Result<ui::HiddenItems, RouteError> {
    let host = server_host().await?;
    Ok(ui::HiddenItems::new(&fetch(&host).await?))
}

async fn fetch(host: &str) -> Result<ApiHiddenItems, RouteError> {
    server_json(CLIENT.get(&format!("{host}/library/hidden"))).await
}
