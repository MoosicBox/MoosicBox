//! Removing artists, albums and tracks from the library.
//!
//! The server removes them (`/library/items`) and keeps which music files
//! scans leave out (`/library/excluded-files`). These routes ask before
//! removing, remove, and let removed files back in.

use std::str::FromStr as _;

use hyperchad::{renderer::Content, router::RouteRequest};
use moosicbox_app_native_ui::{
    dialog_slot, hidden as hidden_ui,
    removal::{self as ui, RemovedItem},
    toast,
};
use moosicbox_library_models::{
    LibraryItemKind,
    api::{ApiItemRemoval, ApiRemovedItems},
};
use moosicbox_music_models::id::Id;
use switchy::http::models::Method;

use crate::{
    hidden,
    routes::{CLIENT, RouteError, server_host, server_json, server_ok},
};

/// Handles removing the library item named by `kind` and `id`.
///
/// * `GET` asks whether to remove it, titled by `title`, or with
///   `files=true` whether to delete its music files too.
/// * `DELETE` removes it, deleting its music files too with `files=true`,
///   closes the dialog and says what happened.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] for any other method
/// * [`RouteError::MissingQueryParam`] if `kind` or `id` is missing
/// * [`RouteError::StrumParse`] if `kind` isn't a kind of item
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::Reqwest`] if a request to the server fails
/// * [`RouteError::RouteFailed`] if the server returns an error response
pub async fn library_items_route(req: RouteRequest) -> Result<Content, RouteError> {
    let query = |name| {
        req.query
            .get(name)
            .ok_or(RouteError::MissingQueryParam(name))
    };
    let kind = LibraryItemKind::from_str(query("kind")?)?;
    let id = query("id")?;
    let delete_files = req.query.get("files").is_some_and(|x| x == "true");
    let host = server_host().await?;

    match req.method {
        Method::Get => {
            let removal: ApiItemRemoval = server_json(
                CLIENT
                    .get(&format!("{host}/library/items/removal"))
                    .query_param("kind", kind.as_ref())
                    .query_param("id", id),
            )
            .await?;
            let id = Id::from(id.as_str());
            let item = RemovedItem {
                kind,
                id: &id,
                title: req.query.get("title").map_or("", String::as_str),
            };
            let dialog = if delete_files {
                ui::confirm_file_deletion(&item, &removal)
            } else {
                ui::confirm_removal(&item, &removal)
            };
            Ok(Content::builder().with_fragments(dialog).build())
        }
        Method::Delete => {
            let removed: ApiRemovedItems = server_json(
                CLIENT
                    .delete(&format!("{host}/library/items"))
                    .query_param("kind", kind.as_ref())
                    .query_param("id", id)
                    .query_param("confirm", "true")
                    .query_param("deleteFiles", if delete_files { "true" } else { "false" }),
            )
            .await?;
            let message =
                ui::removed_message(removed.files_deleted, removed.files_not_deleted.len());
            Ok(Content::builder()
                .with_fragments(dialog_slot())
                .with_fragments(toast(&message))
                .build())
        }
        _ => Err(RouteError::UnsupportedMethod),
    }
}

/// Lets the removed music file at `path` back into scans with a `DELETE`,
/// answering with the hidden items page's content again.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] for any method but `DELETE`
/// * [`RouteError::MissingQueryParam`] if `path` is missing
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::Reqwest`] if a request to the server fails
/// * [`RouteError::RouteFailed`] if the server returns an error response
pub async fn excluded_files_route(req: RouteRequest) -> Result<Content, RouteError> {
    if !matches!(req.method, Method::Delete) {
        return Err(RouteError::UnsupportedMethod);
    }
    let path = req
        .query
        .get("path")
        .ok_or(RouteError::MissingQueryParam("path"))?;
    let host = server_host().await?;

    server_ok(
        CLIENT
            .delete(&format!("{host}/library/excluded-files"))
            .query_param("path", path),
    )
    .await?;

    let (items, excluded) = hidden::fetch(&host).await?;
    Ok(Content::builder()
        .with_fragments(hidden_ui::hidden_content(&host, &items, &excluded))
        .with_fragments(toast("Let back in. The next scan adds it again."))
        .build())
}
