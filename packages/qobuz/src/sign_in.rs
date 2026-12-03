//! Signing in to Qobuz in a browser.
//!
//! Qobuz signs users in on its own site rather than taking a password over
//! its API. Signing in:
//!
//! 1. Sends the user to Qobuz's sign-in page, which sends their browser back
//!    to this server's [`CALLBACK_PATH`] with a code once they sign in. The
//!    attempt is identified by a random `state` in that address.
//! 2. The callback exchanges the code for an access token, signs in with it,
//!    and saves the credentials, through [`complete_sign_in`].
//! 3. Meanwhile the music API checks on the attempt until it finishes.

use std::{
    collections::BTreeMap,
    sync::{LazyLock, Mutex, MutexGuard, PoisonError},
    time::{Duration, Instant},
};

use moosicbox_music_api::auth::poll::{AuthorizationRequest, DeviceAuthorization, PollAuth};
use switchy::database::profiles::LibraryDatabase;

use crate::Error;

/// Where Qobuz sends the browser back to on this server.
pub const CALLBACK_PATH: &str = "/qobuz/auth/oauth-callback";

/// How long the user has to sign in.
const TIMEOUT: Duration = Duration::from_mins(10);

/// How far a sign-in attempt has got.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Progress {
    /// Waiting for the browser to come back.
    Waiting,
    /// Signed in, and the credentials are saved.
    SignedIn,
    /// Signing in failed.
    Failed(String),
}

/// A sign-in attempt waiting for the browser to come back.
struct Attempt {
    db: LibraryDatabase,
    app_id: String,
    private_key: String,
    started: Instant,
    progress: Progress,
}

/// The sign-in attempts in progress, by `state`.
static ATTEMPTS: LazyLock<Mutex<BTreeMap<String, Attempt>>> =
    LazyLock::new(|| Mutex::new(BTreeMap::new()));

/// The sign-in attempts in progress. Each change to them is whole, so they
/// stay usable after a panic elsewhere.
fn attempts() -> MutexGuard<'static, BTreeMap<String, Attempt>> {
    ATTEMPTS.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Signs in to Qobuz in a browser, saving the credentials to `db`.
pub(crate) fn poll_auth(db: LibraryDatabase) -> PollAuth {
    PollAuth::new()
        .with_timeout(TIMEOUT)
        .with_start(move |request| {
            let db = db.clone();
            async move {
                start(db, request)
                    .await
                    .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send>)
            }
        })
        .with_check(|state| async move {
            check(&state).map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send>)
        })
}

/// Starts a sign-in attempt: where the user signs in, and its `state`.
async fn start(
    db: LibraryDatabase,
    request: AuthorizationRequest,
) -> Result<DeviceAuthorization, Error> {
    let server_url = request.server_url.ok_or(Error::NoSignInRedirect)?;
    let app_config = crate::app_config(&db).await?;
    let private_key = crate::fetch_oauth_private_key(&app_config.bundle_version).await?;

    let state = nanoid::nanoid!();
    let redirect_url = format!(
        "{}{CALLBACK_PATH}?state={state}",
        server_url.trim_end_matches('/')
    );
    let url = crate::sign_in_url(&app_config.app_id, &redirect_url);

    let mut attempts = attempts();
    attempts.retain(|_, attempt| attempt.started.elapsed() < TIMEOUT);
    attempts.insert(
        state.clone(),
        Attempt {
            db,
            app_id: app_config.app_id,
            private_key,
            started: Instant::now(),
            progress: Progress::Waiting,
        },
    );
    drop(attempts);

    Ok(DeviceAuthorization {
        url,
        device_code: state,
        // Qobuz sends the browser back to this server
        needs_pasted_url: false,
    })
}

/// Whether the attempt `state` has signed in, forgetting it once it's done.
fn check(state: &str) -> Result<bool, Error> {
    let progress = attempts()
        .get(state)
        .map(|attempt| attempt.progress.clone())
        .ok_or(Error::UnknownSignIn)?;

    match progress {
        Progress::Waiting => Ok(false),
        Progress::SignedIn => {
            attempts().remove(state);
            Ok(true)
        }
        Progress::Failed(message) => {
            attempts().remove(state);
            Err(Error::SignInFailed(message))
        }
    }
}

/// Finishes the sign-in attempt `state` with the `code` Qobuz sent back.
///
/// Exchanges the code for an access token, signs in with it, and saves the
/// credentials. Without a `code`, the user didn't sign in.
///
/// # Errors
///
/// * [`Error::UnknownSignIn`] if no attempt `state` is waiting
/// * [`Error::SignInCancelled`] without a `code`
/// * If exchanging the code, signing in, or saving the credentials fails
pub async fn complete_sign_in(state: &str, code: Option<&str>) -> Result<(), Error> {
    let (db, app_id, private_key) = attempts()
        .get(state)
        .filter(|attempt| attempt.progress == Progress::Waiting)
        .map(|attempt| {
            (
                attempt.db.clone(),
                attempt.app_id.clone(),
                attempt.private_key.clone(),
            )
        })
        .ok_or(Error::UnknownSignIn)?;

    let result: Result<(), Error> = async {
        let code = code
            .filter(|x| !x.is_empty())
            .ok_or(Error::SignInCancelled)?;
        let token = crate::exchange_sign_in_code(&app_id, &private_key, code).await?;
        crate::token_login(&db, &app_id, &token).await?;
        Ok(())
    }
    .await;

    if let Some(attempt) = attempts().get_mut(state) {
        attempt.progress = match &result {
            Ok(()) => Progress::SignedIn,
            Err(e) => Progress::Failed(e.to_string()),
        };
    }

    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test_log::test]
    fn check_fails_for_an_unknown_attempt() {
        assert!(matches!(check("unknown"), Err(Error::UnknownSignIn)));
    }

    #[test_log::test(switchy_async::test)]
    async fn completing_an_unknown_attempt_fails() {
        assert!(matches!(
            complete_sign_in("unknown", Some("code")).await,
            Err(Error::UnknownSignIn)
        ));
    }
}
