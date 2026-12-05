//! Database backup routes.
//!
//! The server keeps backups of its databases (`/backup/...`). These routes
//! render the backups section of the settings, and make, restore and delete
//! backups for it. A failure is shown in a toast, with the section as it is
//! after.

use hyperchad::{
    renderer::Content,
    router::RouteRequest,
    template::{Containers, container},
};
use moosicbox_app_native_ui::{
    backups as ui, dialog_slot, settings::reload_server_sections, toast,
};
use moosicbox_backup_models::ApiBackups;
use switchy::http::models::{Method, StatusCode};

use crate::{
    STATE, convert_state,
    routes::{CLIENT, ForServer as _, RouteError, require_ready_connection},
};

/// Handles the backups section: `GET` shows it, and `POST` backs up every
/// database on the server first.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not GET or POST
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::Reqwest`] if an HTTP request to the server fails
/// * [`RouteError::RouteFailed`] if the server can't list its backups
pub async fn backups_route(req: RouteRequest) -> Result<Content, RouteError> {
    let state = convert_state(&STATE).await;
    let connection = require_ready_connection(&state)?;
    let host = &connection.api_url;

    let fragments = match req.method {
        Method::Get => vec![],
        Method::Post => {
            let response = CLIENT
                .post(&format!("{host}/backup/backups"))
                .for_server()
                .send()
                .await?;
            failure(response, "Couldn't back up").await?
        }
        _ => return Err(RouteError::UnsupportedMethod),
    };

    section(host, fragments).await
}

/// Handles restoring the backup named by the `id` query parameter. Until
/// it's `confirmed`, the answer is a dialog asking whether to restore it,
/// which posts it again confirmed. A restore answers with the server's
/// settings sections reloaded, since what they show may have changed.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not POST
/// * [`RouteError::MissingQueryParam`] if there's no `id`
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::Reqwest`] if an HTTP request to the server fails
/// * [`RouteError::RouteFailed`] if the server can't list its backups
pub async fn restore_route(req: RouteRequest) -> Result<Content, RouteError> {
    if !matches!(req.method, Method::Post) {
        return Err(RouteError::UnsupportedMethod);
    }
    let id = req
        .query
        .get("id")
        .ok_or(RouteError::MissingQueryParam("id"))?;
    let confirmed = req.query.contains_key("confirmed");

    let state = convert_state(&STATE).await;
    let connection = require_ready_connection(&state)?;
    let host = &connection.api_url;

    if !confirmed {
        let backup = fetch(host)
            .await?
            .and_then(|x| x.backups.into_iter().find(|backup| &backup.id == id));
        return match backup {
            Some(backup) => Ok(Content::builder()
                .with_fragments(ui::confirm_restore(&backup))
                .build()),
            None => section(host, toast("That backup isn't on the server anymore")).await,
        };
    }

    let response = CLIENT
        .post(&format!("{host}/backup/restore"))
        .query_param("id", id)
        .for_server()
        .send()
        .await?;
    let failed = failure(response, "Couldn't restore the backup").await?;
    let outcome = if failed.is_empty() {
        toast("Restored. The server backed up how things were first, so you can undo it.")
    } else {
        failed
    };

    Ok(Content::builder()
        .with_fragments(dialog_slot())
        .with_fragments(reload_server_sections())
        .with_fragments(outcome)
        .build())
}

/// Handles deleting (`DELETE`) the backup named by the `id` query
/// parameter, answering with the backups section.
///
/// # Errors
///
/// * [`RouteError::UnsupportedMethod`] if the request method is not DELETE
/// * [`RouteError::MissingQueryParam`] if there's no `id`
/// * [`RouteError::MissingConnection`] if no server connection is configured
/// * [`RouteError::Reqwest`] if an HTTP request to the server fails
/// * [`RouteError::RouteFailed`] if the server can't list its backups
pub async fn backup_route(req: RouteRequest) -> Result<Content, RouteError> {
    if !matches!(req.method, Method::Delete) {
        return Err(RouteError::UnsupportedMethod);
    }
    let id = req
        .query
        .get("id")
        .ok_or(RouteError::MissingQueryParam("id"))?;

    let state = convert_state(&STATE).await;
    let connection = require_ready_connection(&state)?;
    let host = &connection.api_url;

    let response = CLIENT
        .delete(&format!("{host}/backup/backups"))
        .query_param("id", id)
        .for_server()
        .send()
        .await?;

    // Deleting is confirmed in a dialog, which closes as the list updates
    let mut fragments = dialog_slot();
    fragments.extend(failure(response, "Couldn't delete the backup").await?);

    section(host, fragments).await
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

/// The server's backups, or `None` from a server too old to make them.
async fn fetch(host: &str) -> Result<Option<ApiBackups>, RouteError> {
    let response = CLIENT
        .get(&format!("{host}/backup/backups"))
        .for_server()
        .send()
        .await?;

    let status = response.status();
    if status == StatusCode::NotFound {
        return Ok(None);
    }
    if !status.is_success() {
        let message = format!("Error: {status} {}", response.text().await?);
        log::error!("{message}");
        return Err(RouteError::RouteFailed(message.into()));
    }

    Ok(Some(response.json().await?))
}

/// Renders the backups section from the server's backups, with `fragments`
/// to apply along with it. A server too old to make backups gets an empty
/// section.
async fn section(host: &str, fragments: Containers) -> Result<Content, RouteError> {
    let section = fetch(host).await?.map_or_else(
        || container! { div id=(ui::BACKUPS_ID) {} },
        |backups| ui::backups_content(&backups),
    );

    Ok(Content::builder()
        .with_fragments(section)
        .with_fragments(fragments)
        .build())
}
