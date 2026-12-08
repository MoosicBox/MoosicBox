//! Who a sign-in is, and the phone sign-in in progress.
//!
//! * The account ([`YoutubeAuth::account`]): asked of `YouTube` (the account
//!   menu) once per sign-in, so the settings can show whose it is. A lookup
//!   that fails is tried again after [`ACCOUNT_RETRY_AFTER`].
//! * The phone sign-in ([`YoutubeAuth::start_device_sign_in`]): the OAuth
//!   device flow, started in any auth mode (an approved code switches the
//!   profile to OAuth). While it waits, the status carries the
//!   verification URL and the code ([`DeviceSignIn::Waiting`]); when the
//!   user denies it or Google refuses it, why ([`DeviceSignIn::Failed`]),
//!   until the next sign-in.

use std::{future::Future, sync::PoisonError, time::Duration};

use moosicbox_api_auth::{AuthState, poll::AuthorizationRequest};
use moosicbox_youtube_models::{innertube::YoutubeAccount, status::DeviceSignIn};

use super::{YoutubeAuth, YoutubeAuthError, unix_now};

/// How long after a failed account lookup it is tried again.
pub const ACCOUNT_RETRY_AFTER: Duration = Duration::from_mins(1);

/// What a lookup found about a sign-in's account.
#[derive(Debug, Clone)]
pub(super) struct KnownAccount {
    /// The sign-in it is about ([`YoutubeAuth::session_epoch`])
    epoch: u64,
    /// The account, when `YouTube` named it
    account: Option<YoutubeAccount>,
    /// When the lookup failed, if it did (it is tried again later)
    failed_at: Option<u64>,
}

impl YoutubeAuth {
    /// The account requests are signed in as, asking `lookup` (the account
    /// menu, with the sign-in's credentials) once per sign-in. `None` when
    /// `YouTube` didn't name one, and while a failed lookup waits
    /// [`ACCOUNT_RETRY_AFTER`] to be tried again.
    ///
    /// Only ask while signed in: the lookup's answer also says whether the
    /// session still works.
    pub async fn account<E: std::fmt::Display>(
        &self,
        lookup: impl Future<Output = Result<Option<YoutubeAccount>, E>> + Send,
    ) -> Option<YoutubeAccount> {
        let epoch = self.session_epoch();
        let now = unix_now();
        if let Some(known) = self.known_account()
            && known.epoch == epoch
            && known.failed_at.is_none_or(|failed_at| {
                now.saturating_sub(failed_at) < ACCOUNT_RETRY_AFTER.as_secs()
            })
        {
            return known.account;
        }

        let (account, failed_at) = match lookup.await {
            Ok(account) => (account.filter(|x| *x != YoutubeAccount::default()), None),
            Err(e) => {
                log::warn!("Couldn't ask YouTube whose account the sign-in is: {e}");
                (None, Some(now))
            }
        };
        // A new sign-in meanwhile makes the answer someone else's
        if self.session_epoch() == epoch {
            *self
                .inner
                .account
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = Some(KnownAccount {
                epoch,
                account: account.clone(),
                failed_at,
            });
        }
        account
    }

    /// The account of the current sign-in, when a lookup
    /// ([`Self::account`]) has found it already. Never asks `YouTube`.
    #[must_use]
    pub fn current_account(&self) -> Option<YoutubeAccount> {
        self.known_account()
            .filter(|known| known.epoch == self.session_epoch())
            .and_then(|known| known.account)
    }

    fn known_account(&self) -> Option<KnownAccount> {
        self.inner
            .account
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Starts a phone sign-in (the OAuth device flow) whatever the auth
    /// mode: the status then carries the verification URL and the code,
    /// and an approval stores the tokens and switches the profile to OAuth.
    /// Starting again replaces the code.
    ///
    /// # Errors
    ///
    /// * [`YoutubeAuthError::DeviceSignIn`] if Google doesn't hand out a
    ///   code
    /// * If the status can't be read afterwards
    pub async fn start_device_sign_in(
        &self,
    ) -> Result<moosicbox_youtube_models::status::AuthStatus, YoutubeAuthError> {
        self.set_device_failure(None);
        self.inner
            .poll
            .begin_poll_login(AuthorizationRequest { server_url: None })
            .await
            .map_err(|e| YoutubeAuthError::DeviceSignIn(e.to_string()))?;
        log::debug!("Started a YouTube phone sign-in");
        self.status().await
    }

    /// The phone sign-in waiting for approval, or why the last one failed.
    #[must_use]
    pub fn device_sign_in(&self) -> Option<DeviceSignIn> {
        if let AuthState::AwaitingAuthorization { url, .. } = self.inner.poll.state() {
            return Some(DeviceSignIn::waiting(url));
        }
        self.inner
            .device_failure
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
            .map(|message| DeviceSignIn::Failed { message })
    }

    /// Remembers why the phone sign-in failed, or forgets it with `None`.
    pub(super) fn set_device_failure(&self, message: Option<String>) {
        *self
            .inner
            .device_failure
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = message;
    }
}
