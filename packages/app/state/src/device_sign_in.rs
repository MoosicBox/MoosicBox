//! This app's sign-in to servers it paired with.
//!
//! Pairing (see `moosicbox_auth_models`) gives the app a device ID, a
//! short-lived access token and a refresh token for a server. They're kept
//! per server address, so every connection to that server (such as one per
//! profile) shares them, and they're used instead of a connection's own
//! access token. The server built into the app keeps its own whatever
//! address it runs on.
//!
//! The access token is refreshed when a connection starts, every
//! [`REFRESH_EVERY`] while it's active, and when the server turns the app
//! away. A refresh token works once, so refreshes never overlap and the new
//! one is saved before it's used.

use std::{collections::BTreeMap, sync::LazyLock, time::Duration};

use hyperchad::state::StatePersistence as _;
use moosicbox_app_models::Connection;
use moosicbox_auth_models::{
    TOKEN_PATH, TokenErrorCode, TokenErrorResponse, TokenRequest, TokenResponse,
};
use serde::{Deserialize, Serialize};

use crate::{
    AppState, AppStateError, BUILT_IN_SERVER_SCOPE, PROXY_CLIENT, persistence::PersistenceKey,
};

/// How often an active connection's access token is refreshed. Access tokens
/// last an hour, so this leaves plenty of room.
pub const REFRESH_EVERY: Duration = Duration::from_mins(30);

/// Refreshes one at a time: a refresh token used twice signs the app out.
static REFRESH_LOCK: LazyLock<switchy_async::sync::Mutex<()>> =
    LazyLock::new(|| switchy_async::sync::Mutex::new(()));

/// What this app signs in to a server with, once it's paired.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DeviceCredentials {
    /// This app's device ID on the server.
    pub device_id: String,
    /// The access token sent with requests.
    pub access_token: String,
    /// The token the next tokens are got with.
    pub refresh_token: String,
}

impl From<TokenResponse> for DeviceCredentials {
    fn from(value: TokenResponse) -> Self {
        Self {
            device_id: value.device_id,
            access_token: value.access_token,
            refresh_token: value.refresh_token,
        }
    }
}

/// The key credentials are kept under: the server's address without a
/// trailing slash.
fn server_key(api_url: &str) -> String {
    api_url.trim().trim_end_matches('/').to_string()
}

impl AppState {
    /// The key the sign-in to the server at `api_url` is kept under: its
    /// [`server_key`], or [`BUILT_IN_SERVER_SCOPE`] for the server built into
    /// the app, whose address changes from run to run.
    fn credentials_key(&self, api_url: &str) -> String {
        let key = server_key(api_url);
        if self
            .built_in_endpoint()
            .is_some_and(|endpoint| server_key(&endpoint) == key)
        {
            return BUILT_IN_SERVER_SCOPE.to_string();
        }
        key
    }

    async fn all_device_credentials(
        &self,
    ) -> Result<BTreeMap<String, DeviceCredentials>, AppStateError> {
        let persistence = self.persistence().await;
        Ok(persistence
            .get(PersistenceKey::DeviceCredentials)
            .await?
            .unwrap_or_default())
    }

    /// This app's sign-in to the server at `api_url`, if it paired with it.
    ///
    /// # Errors
    ///
    /// * If the persistence fails
    pub async fn device_credentials(
        &self,
        api_url: &str,
    ) -> Result<Option<DeviceCredentials>, AppStateError> {
        Ok(self
            .all_device_credentials()
            .await?
            .remove(&self.credentials_key(api_url)))
    }

    /// Saves (or, with `None`, forgets) this app's sign-in to the server at
    /// `api_url`. Players streaming from it use the new access token straight
    /// away, and so do requests when it's the active server.
    ///
    /// # Errors
    ///
    /// * If the persistence fails
    pub async fn save_device_credentials(
        &self,
        api_url: &str,
        credentials: Option<&DeviceCredentials>,
    ) -> Result<(), AppStateError> {
        let key = server_key(api_url);
        let mut all = self.all_device_credentials().await?;
        match credentials {
            Some(credentials) => {
                all.insert(self.credentials_key(api_url), credentials.clone());
            }
            None => {
                all.remove(&self.credentials_key(api_url));
            }
        }
        self.persistence()
            .await
            .set(PersistenceKey::DeviceCredentials, &all)
            .await?;

        // Players keep the headers they were made with, so they're told
        // about the new access token too
        moosicbox_player::set_remote_request_headers(
            &key,
            credentials.map(|credentials| {
                BTreeMap::from([(
                    "Authorization".to_string(),
                    credentials.access_token.clone(),
                )])
            }),
        );

        let active = self
            .api_url
            .read()
            .await
            .as_deref()
            .is_some_and(|active| server_key(active) == key);
        if active && let Some(credentials) = credentials {
            self.set_api_token(Some(credentials.access_token.clone()))
                .await;
        }

        Ok(())
    }

    /// Replaces the access token requests are sent with.
    async fn set_api_token(&self, token: Option<String>) {
        let _publication = self.resource_publication.lock().await;
        self.resource_epoch
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        *self.api_token.write().await = token;
    }

    /// Gets new tokens for the server at `api_url` and saves them.
    ///
    /// Returns `None` when the app isn't paired with it, or the server
    /// signed it out (and the credentials are forgotten).
    ///
    /// # Errors
    ///
    /// * If the server can't be reached or answers with an error other than
    ///   turning the refresh token down. The saved credentials stay.
    /// * If the persistence fails
    pub async fn refresh_device_credentials(
        &self,
        api_url: &str,
    ) -> Result<Option<DeviceCredentials>, AppStateError> {
        let _refreshing = REFRESH_LOCK.lock().await;

        // Read after taking the lock, so a refresh that just finished is seen
        let Some(credentials) = self.device_credentials(api_url).await? else {
            return Ok(None);
        };

        let response = PROXY_CLIENT
            .post(&format!("{}{TOKEN_PATH}", server_key(api_url)))
            .json(&TokenRequest::refresh_token(credentials.refresh_token))
            .send()
            .await
            .map_err(|e| AppStateError::unknown(format!("Couldn't refresh sign-in: {e}")))?;
        let status = response.status();

        if status.is_success() {
            let tokens: TokenResponse = response
                .json()
                .await
                .map_err(|e| AppStateError::unknown(format!("Invalid tokens: {e}")))?;
            let credentials = DeviceCredentials::from(tokens);
            self.save_device_credentials(api_url, Some(&credentials))
                .await?;
            return Ok(Some(credentials));
        }

        let rejected = status.as_u16() == 400
            && response
                .json::<TokenErrorResponse>()
                .await
                .is_ok_and(|body| body.error == TokenErrorCode::InvalidGrant);
        if rejected {
            log::warn!("The server at {api_url} signed this app out");
            self.save_device_credentials(api_url, None).await?;
            return Ok(None);
        }

        Err(AppStateError::unknown(format!(
            "Couldn't refresh sign-in: {status:?}"
        )))
    }

    /// The access token to connect to `connection` with: a fresh one from
    /// pairing when the app paired with its server, or else the connection's
    /// own. A server that can't be reached keeps the saved one, for when it
    /// comes back.
    pub(crate) async fn connection_access_token(&self, connection: &Connection) -> Option<String> {
        match self.refresh_device_credentials(&connection.api_url).await {
            Ok(Some(credentials)) => return Some(credentials.access_token),
            Ok(None) => {}
            Err(e) => {
                log::debug!("connection_access_token: {e:?}");
                if let Ok(Some(credentials)) = self.device_credentials(&connection.api_url).await {
                    return Some(credentials.access_token);
                }
            }
        }
        connection.token.clone()
    }

    /// Keeps the active connection's access token fresh while `generation`
    /// is the active connection, checking the wall clock every minute so a
    /// device waking from sleep refreshes straight away.
    pub(crate) async fn spawn_token_refresher(&self, generation: u64) {
        let state = self.clone();
        let task = switchy_async::runtime::Handle::current().spawn_with_name(
            "moosicbox_app_state: refresh sign-in",
            async move {
                let mut refreshed = switchy_time::now();
                while state.is_active_connection_generation(generation) {
                    switchy_async::time::sleep(Duration::from_mins(1)).await;
                    let due = switchy_time::now()
                        .duration_since(refreshed)
                        .is_ok_and(|elapsed| elapsed >= REFRESH_EVERY);
                    if !due || !state.is_active_connection_generation(generation) {
                        continue;
                    }
                    let Some(api_url) = state.api_url.read().await.clone() else {
                        break;
                    };
                    match state.refresh_device_credentials(&api_url).await {
                        Ok(Some(_)) => refreshed = switchy_time::now(),
                        // Not paired, or signed out: the server says so on
                        // the next request
                        Ok(None) => break,
                        Err(e) => log::debug!("Couldn't refresh sign-in, trying again: {e:?}"),
                    }
                }
                Ok::<_, AppStateError>(())
            },
        );
        self.connection_task_handles.write().await.push(task);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn credentials(device_id: &str) -> DeviceCredentials {
        DeviceCredentials {
            device_id: device_id.to_string(),
            access_token: format!("access-{device_id}"),
            refresh_token: format!("refresh-{device_id}"),
        }
    }

    fn connection(api_url: &str, token: Option<&str>) -> Connection {
        Connection {
            name: "Server".to_string(),
            api_url: api_url.to_string(),
            profile: None,
            token: token.map(ToString::to_string),
        }
    }

    #[test_log::test(switchy_async::test)]
    async fn sign_ins_are_kept_per_server_address() {
        let state = AppState::new().with_persistence_in_memory().await.unwrap();

        state
            .save_device_credentials("http://server:8000/", Some(&credentials("a")))
            .await
            .unwrap();
        state
            .save_device_credentials("http://other:8000", Some(&credentials("b")))
            .await
            .unwrap();

        assert_eq!(
            state
                .device_credentials("http://server:8000")
                .await
                .unwrap(),
            Some(credentials("a"))
        );
        assert_eq!(
            state
                .device_credentials("http://other:8000/")
                .await
                .unwrap(),
            Some(credentials("b"))
        );

        state
            .save_device_credentials("http://server:8000", None)
            .await
            .unwrap();
        assert_eq!(
            state
                .device_credentials("http://server:8000")
                .await
                .unwrap(),
            None
        );
        assert_eq!(
            state.device_credentials("http://other:8000").await.unwrap(),
            Some(credentials("b"))
        );
    }

    #[test_log::test(switchy_async::test)]
    async fn a_server_the_app_never_paired_with_uses_the_connections_own_token() {
        let state = AppState::new().with_persistence_in_memory().await.unwrap();

        assert_eq!(
            state
                .refresh_device_credentials("http://server:8000")
                .await
                .unwrap(),
            None
        );
        assert_eq!(
            state
                .connection_access_token(&connection("http://server:8000", Some("static")))
                .await
                .as_deref(),
            Some("static")
        );
    }

    #[test_log::test(switchy_async::test)]
    async fn an_unreachable_server_keeps_the_saved_sign_in() {
        let state = AppState::new().with_persistence_in_memory().await.unwrap();
        // Nothing listens on the discard port of the loopback address
        let api_url = "http://127.0.0.1:9";
        state
            .save_device_credentials(api_url, Some(&credentials("a")))
            .await
            .unwrap();

        assert!(state.refresh_device_credentials(api_url).await.is_err());
        assert_eq!(
            state
                .connection_access_token(&connection(api_url, None))
                .await
                .as_deref(),
            Some("access-a")
        );
        assert_eq!(
            state.device_credentials(api_url).await.unwrap(),
            Some(credentials("a"))
        );
    }
}
