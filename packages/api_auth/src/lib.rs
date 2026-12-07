//! Authentication for `MoosicBox` media sources, shared by music and video APIs.
//!
//! A source describes how it signs in with an [`Auth`] kind:
//!
//! * Poll-based device authorization (requires the `auth-poll` feature)
//! * Username and password (requires the `auth-username-password` feature)
//! * A form of labelled secret fields, such as pasted cookies or an API key
//!   (requires the `auth-secret` feature)
//!
//! [`ApiAuth`] tracks the source's sign-in state ([`AuthState`]) and runs its
//! credential, sign-out and account hooks.

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]
#![allow(clippy::type_complexity)]

use std::{
    future::Future,
    ops::{Deref, DerefMut},
    pin::Pin,
    sync::{Arc, RwLock, atomic::AtomicBool},
};

/// Errors from authentication.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// An auth kind was built without a handler it needs.
    #[error("Missing handler: {0}")]
    MissingHandler(&'static str),
    /// An auth kind was configured with something invalid.
    #[error("Invalid auth configuration: {0}")]
    InvalidConfiguration(String),
    /// Authentication failed or is required.
    #[error("Unauthorized")]
    Unauthorized,
    /// Other error occurred.
    #[error(transparent)]
    Other(#[from] Box<dyn std::error::Error + Send + Sync>),
}

/// Observable authentication lifecycle for a media source.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum AuthState {
    /// No stored source configuration exists.
    #[default]
    NotConfigured,
    /// User interaction is required to authenticate.
    AuthenticationRequired,
    /// The user is approving this device on a verification page.
    AwaitingAuthorization {
        /// The page where the user approves this device.
        url: String,
        /// Whether the user finishes by pasting the address of the page they
        /// land on after approving.
        needs_pasted_url: bool,
    },
    /// Stored or newly supplied credentials are being checked.
    Validating,
    /// Credentials are accepted.
    Authenticated,
    /// Previously accepted credentials have expired.
    Expired,
    /// Authentication failed for another actionable reason.
    Failed {
        /// User-presentable failure description.
        message: String,
    },
}

/// What a media service says about the signed-in account. Each part is
/// `None` where the service doesn't say.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Account {
    /// Who is signed in, such as a user name or email address
    pub name: Option<String>,
    /// The account's subscription, such as "Studio"
    pub subscription: Option<String>,
    /// The country the account belongs to, as an ISO 3166-1 two-letter code
    /// such as "US"
    pub country: Option<String>,
    /// The state of the account's subscription, such as "Active"
    pub status: Option<String>,
    /// The highest bit depth the account can stream
    pub max_bit_depth: Option<u8>,
    /// The highest sample rate the account can stream, in Hz
    pub max_sample_rate: Option<u32>,
}

/// Poll-based authentication implementation.
#[cfg(feature = "auth-poll")]
pub mod poll;

/// Username and password authentication implementation.
#[cfg(feature = "auth-username-password")]
pub mod username_password;

/// Secret form authentication implementation.
#[cfg(feature = "auth-secret")]
pub mod secret;

/// Authentication configuration for a media API.
#[derive(Debug, Clone)]
pub enum Auth {
    /// Poll-based authentication.
    #[cfg(feature = "auth-poll")]
    Poll(poll::PollAuth),
    /// Username and password authentication.
    #[cfg(feature = "auth-username-password")]
    UsernamePassword(username_password::UsernamePasswordAuth),
    /// A form of labelled secret fields.
    #[cfg(feature = "auth-secret")]
    Secret(secret::SecretAuth),
    /// No authentication.
    None,
}

impl<T> From<Option<T>> for Auth
where
    T: Into<Self>,
{
    /// Converts an `Option<T>` into `Auth`, using `Auth::None` if the option is `None`.
    fn from(value: Option<T>) -> Self {
        value.map_or(Self::None, Into::into)
    }
}

/// Extension trait for accessing specific authentication types.
pub trait AuthExt {
    /// Returns a reference to poll authentication if applicable.
    #[cfg(feature = "auth-poll")]
    fn as_poll(&self) -> Option<&poll::PollAuth>;
    /// Consumes self and returns poll authentication if applicable.
    #[cfg(feature = "auth-poll")]
    fn into_poll(self) -> Option<poll::PollAuth>;
    /// Returns a reference to username/password authentication if applicable.
    #[cfg(feature = "auth-username-password")]
    fn as_username_password(&self) -> Option<&username_password::UsernamePasswordAuth>;
    /// Consumes self and returns username/password authentication if applicable.
    #[cfg(feature = "auth-username-password")]
    fn into_username_password(self) -> Option<username_password::UsernamePasswordAuth>;
    /// Returns a reference to secret form authentication if applicable.
    #[cfg(feature = "auth-secret")]
    fn as_secret(&self) -> Option<&secret::SecretAuth>;
    /// Consumes self and returns secret form authentication if applicable.
    #[cfg(feature = "auth-secret")]
    fn into_secret(self) -> Option<secret::SecretAuth>;
}

impl Auth {
    /// Returns a reference to poll authentication if applicable.
    #[cfg(feature = "auth-poll")]
    #[must_use]
    pub fn as_poll(&self) -> Option<&poll::PollAuth> {
        <Self as AuthExt>::as_poll(self)
    }

    /// Consumes self and returns poll authentication if applicable.
    #[cfg(feature = "auth-poll")]
    #[must_use]
    pub fn into_poll(self) -> Option<poll::PollAuth> {
        <Self as AuthExt>::into_poll(self)
    }

    /// Returns a reference to username/password authentication if applicable.
    #[cfg(feature = "auth-username-password")]
    #[must_use]
    pub fn as_username_password(&self) -> Option<&username_password::UsernamePasswordAuth> {
        <Self as AuthExt>::as_username_password(self)
    }

    /// Consumes self and returns username/password authentication if applicable.
    #[cfg(feature = "auth-username-password")]
    #[must_use]
    pub fn into_username_password(self) -> Option<username_password::UsernamePasswordAuth> {
        <Self as AuthExt>::into_username_password(self)
    }

    /// Returns a reference to secret form authentication if applicable.
    #[cfg(feature = "auth-secret")]
    #[must_use]
    pub fn as_secret(&self) -> Option<&secret::SecretAuth> {
        <Self as AuthExt>::as_secret(self)
    }

    /// Consumes self and returns secret form authentication if applicable.
    #[cfg(feature = "auth-secret")]
    #[must_use]
    pub fn into_secret(self) -> Option<secret::SecretAuth> {
        <Self as AuthExt>::into_secret(self)
    }
}

impl AuthExt for Auth {
    #[cfg(feature = "auth-poll")]
    fn as_poll(&self) -> Option<&poll::PollAuth> {
        let Self::Poll(x) = self else {
            return None;
        };

        Some(x)
    }

    #[cfg(feature = "auth-poll")]
    fn into_poll(self) -> Option<poll::PollAuth> {
        let Self::Poll(x) = self else {
            return None;
        };

        Some(x)
    }

    #[cfg(feature = "auth-username-password")]
    fn as_username_password(&self) -> Option<&username_password::UsernamePasswordAuth> {
        let Self::UsernamePassword(x) = self else {
            return None;
        };

        Some(x)
    }

    #[cfg(feature = "auth-username-password")]
    fn into_username_password(self) -> Option<username_password::UsernamePasswordAuth> {
        let Self::UsernamePassword(x) = self else {
            return None;
        };

        Some(x)
    }
    #[cfg(feature = "auth-secret")]
    fn as_secret(&self) -> Option<&secret::SecretAuth> {
        let Self::Secret(x) = self else {
            return None;
        };

        Some(x)
    }

    #[cfg(feature = "auth-secret")]
    fn into_secret(self) -> Option<secret::SecretAuth> {
        let Self::Secret(x) = self else {
            return None;
        };

        Some(x)
    }
}

/// A source's hook that forgets its stored credentials when signing out.
type LogoutHook = Arc<
    dyn Fn() -> Pin<Box<dyn Future<Output = Result<(), Box<dyn std::error::Error + Send>>> + Send>>
        + Send
        + Sync,
>;

/// A source's hook that answers what it knows about the signed-in account.
type AccountHook = Arc<
    dyn Fn() -> Pin<
            Box<dyn Future<Output = Result<Account, Box<dyn std::error::Error + Send>>> + Send>,
        > + Send
        + Sync,
>;

/// Builder for constructing `ApiAuth` instances.
#[derive(Clone)]
pub struct ApiAuthBuilder {
    auth: Option<Auth>,
    logged_in: Option<bool>,
    configured: Option<bool>,
    validate_credentials: Option<
        Arc<
            dyn Fn() -> Pin<
                    Box<
                        dyn Future<Output = Result<bool, Box<dyn std::error::Error + Send>>> + Send,
                    >,
                > + Send
                + Sync,
        >,
    >,
    logout: Option<LogoutHook>,
    account: Option<AccountHook>,
}

impl std::fmt::Debug for ApiAuthBuilder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ApiAuthBuilder")
            .field("auth", &self.auth)
            .field("logged_in", &self.logged_in)
            .finish_non_exhaustive()
    }
}

impl Default for ApiAuthBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl ApiAuthBuilder {
    /// Creates a new builder.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            auth: None,
            logged_in: None,
            configured: None,
            validate_credentials: None,
            logout: None,
            account: None,
        }
    }

    /// Configures the builder to use no authentication.
    #[must_use]
    #[allow(clippy::missing_const_for_fn)]
    pub fn without_auth(mut self) -> Self {
        self.auth = Some(Auth::None);
        self
    }

    /// Sets the authentication configuration.
    #[must_use]
    pub fn with_auth(mut self, auth: impl Into<Auth>) -> Self {
        self.auth = Some(auth.into());
        self
    }

    /// Sets the authentication configuration (mutable version).
    pub fn auth(&mut self, auth: impl Into<Auth>) -> &mut Self {
        self.auth = Some(auth.into());
        self
    }

    /// Sets whether stored source configuration exists.
    #[must_use]
    pub const fn with_configured(mut self, configured: bool) -> Self {
        self.configured = Some(configured);
        self
    }

    /// Sets the initial logged-in state.
    #[must_use]
    pub const fn with_logged_in(mut self, logged_in: bool) -> Self {
        self.logged_in = Some(logged_in);
        self
    }

    /// Sets a function to validate credentials.
    #[must_use]
    pub fn with_validate_credentials<
        Fut: Future<Output = Result<bool, Box<dyn std::error::Error + Send>>> + Send + 'static,
        Func: Fn() -> Fut + Send + Sync + 'static,
    >(
        mut self,
        validate_credentials: Func,
    ) -> Self {
        self.validate_credentials = Some(Arc::new(move || Box::pin(validate_credentials())));
        self
    }

    /// Sets a function that forgets the stored credentials, for signing out.
    #[must_use]
    pub fn with_logout<
        Fut: Future<Output = Result<(), Box<dyn std::error::Error + Send>>> + Send + 'static,
        Func: Fn() -> Fut + Send + Sync + 'static,
    >(
        mut self,
        logout: Func,
    ) -> Self {
        self.logout = Some(Arc::new(move || Box::pin(logout())));
        self
    }

    /// Sets a function that answers what the source knows about the
    /// signed-in account, such as who it is and its subscription.
    #[must_use]
    pub fn with_account<
        Fut: Future<Output = Result<Account, Box<dyn std::error::Error + Send>>> + Send + 'static,
        Func: Fn() -> Fut + Send + Sync + 'static,
    >(
        mut self,
        account: Func,
    ) -> Self {
        self.account = Some(Arc::new(move || Box::pin(account())));
        self
    }

    /// Builds the `ApiAuth` instance.
    ///
    /// # Panics
    ///
    /// * If `auth` was not configured
    #[must_use]
    pub fn build(self) -> ApiAuth {
        let auth = self.auth.unwrap();
        let logged_in = self.logged_in.unwrap_or(false);
        let state = if logged_in {
            AuthState::Authenticated
        } else if self.configured.unwrap_or(false) {
            AuthState::AuthenticationRequired
        } else {
            AuthState::NotConfigured
        };
        let logged_in = Arc::new(AtomicBool::new(logged_in));

        ApiAuth {
            logged_in,
            state: Arc::new(RwLock::new(state)),
            auth,
            validate_credentials: self.validate_credentials,
            logout: self.logout,
            account: self.account,
            #[cfg(feature = "auth-poll")]
            pending_authorization: Arc::new(RwLock::new(None)),
        }
    }
}

/// Authentication handler for a media API.
#[derive(Clone)]
pub struct ApiAuth {
    logged_in: Arc<AtomicBool>,
    state: Arc<RwLock<AuthState>>,
    auth: Auth,
    validate_credentials: Option<
        Arc<
            dyn Fn() -> Pin<
                    Box<
                        dyn Future<Output = Result<bool, Box<dyn std::error::Error + Send>>> + Send,
                    >,
                > + Send
                + Sync,
        >,
    >,
    logout: Option<LogoutHook>,
    account: Option<AccountHook>,
    /// The device code of the poll login in progress.
    #[cfg(feature = "auth-poll")]
    pending_authorization: Arc<RwLock<Option<String>>>,
}

impl std::fmt::Debug for ApiAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ApiAuth")
            .field("logged_in", &self.logged_in)
            .field("state", &self.state)
            .field("auth", &self.auth)
            .finish_non_exhaustive()
    }
}

impl ApiAuth {
    /// Creates a new builder for `ApiAuth`.
    #[must_use]
    pub const fn builder() -> ApiAuthBuilder {
        ApiAuthBuilder::new()
    }

    /// Returns whether the user is currently logged in.
    ///
    /// # Errors
    ///
    /// * If the authentication status check fails
    #[allow(clippy::unused_async, clippy::unused_async_trait_impl)]
    pub async fn is_logged_in(&self) -> Result<bool, Error> {
        Ok(self.logged_in.load(std::sync::atomic::Ordering::SeqCst))
    }

    /// Returns the observable source authentication state.
    ///
    /// # Panics
    ///
    /// * If the authentication state lock is poisoned
    #[must_use]
    pub fn state(&self) -> AuthState {
        self.state.read().unwrap().clone()
    }

    /// Replaces the observable source authentication state.
    ///
    /// # Panics
    ///
    /// * If the authentication state lock is poisoned
    pub fn set_state(&self, state: AuthState) {
        self.set_logged_in(matches!(state, AuthState::Authenticated));
        *self.state.write().unwrap() = state;
    }

    /// Sets the logged-in state.
    ///
    /// # Panics
    ///
    /// * If the authentication state lock is poisoned
    pub fn set_logged_in(&self, logged_in: bool) {
        self.logged_in
            .store(logged_in, std::sync::atomic::Ordering::SeqCst);
        *self.state.write().unwrap() = if logged_in {
            AuthState::Authenticated
        } else {
            AuthState::AuthenticationRequired
        };
    }

    /// Validates the configured credentials.
    ///
    /// # Errors
    ///
    /// * If credential validation fails
    pub async fn validate_credentials(&self) -> Result<bool, Box<dyn std::error::Error + Send>> {
        if let Some(validate_credentials) = &self.validate_credentials {
            self.set_state(AuthState::Validating);
            match validate_credentials().await {
                Ok(valid) => self.set_logged_in(valid),
                Err(e) => {
                    self.set_state(AuthState::Failed {
                        message: e.to_string(),
                    });
                    return Err(e);
                }
            }
        }

        Ok(self.logged_in.load(std::sync::atomic::Ordering::SeqCst))
    }

    /// What the source knows about the signed-in account, such as who it is
    /// and its subscription. `None` when signed out, or when the source has
    /// no account hook.
    ///
    /// # Errors
    ///
    /// * If the source fails to look up the account
    pub async fn account(&self) -> Result<Option<Account>, Box<dyn std::error::Error + Send>> {
        if !self.logged_in.load(std::sync::atomic::Ordering::SeqCst) {
            return Ok(None);
        }
        match &self.account {
            Some(account) => account().await.map(Some),
            None => Ok(None),
        }
    }

    /// Whether the source can sign out.
    #[must_use]
    pub const fn can_logout(&self) -> bool {
        self.logout.is_some()
    }

    /// Signs out: forgets the stored credentials and leaves the source
    /// needing configuration again.
    ///
    /// # Errors
    ///
    /// * If the source can't sign out
    /// * If forgetting the credentials fails
    pub async fn logout(&self) -> Result<(), Box<dyn std::error::Error + Send>> {
        let Some(logout) = &self.logout else {
            return Err(Box::new(std::io::Error::other(
                "this service can't sign out",
            )));
        };
        logout().await?;
        self.logged_in
            .store(false, std::sync::atomic::Ordering::SeqCst);
        self.set_state(AuthState::NotConfigured);

        Ok(())
    }

    /// Attempts to log in using the provided function.
    ///
    /// # Errors
    ///
    /// * If the login attempt fails
    pub async fn attempt_login<
        Fut: Future<Output = Result<bool, Box<dyn std::error::Error + Send>>> + Send + 'static,
        Func: Fn(&Auth) -> Fut + Send + Sync + 'static,
    >(
        &self,
        func: Func,
    ) -> Result<bool, Box<dyn std::error::Error + Send>> {
        self.set_state(AuthState::Validating);
        match func(&self.auth).await {
            Ok(logged_in) => {
                self.set_logged_in(logged_in);
                Ok(logged_in)
            }
            Err(error) => {
                self.set_state(AuthState::Failed {
                    message: error.to_string(),
                });
                Err(error)
            }
        }
    }

    /// Starts a device authorization login asked for by `request`, and
    /// returns where the user approves this device. The state becomes
    /// [`AuthState::AwaitingAuthorization`] while the login waits in the
    /// background for approval, then [`AuthState::Authenticated`], or back to
    /// [`AuthState::AuthenticationRequired`] if the user doesn't approve in
    /// time. Starting another login replaces this one: the replaced login
    /// stops checking, and how it ends changes nothing.
    ///
    /// # Errors
    ///
    /// * If the source doesn't use poll authentication
    /// * If starting the authorization fails
    ///
    /// # Panics
    ///
    /// * If the pending authorization lock is poisoned
    #[cfg(feature = "auth-poll")]
    pub async fn begin_poll_login(
        &self,
        request: poll::AuthorizationRequest,
    ) -> Result<poll::DeviceAuthorization, Box<dyn std::error::Error + Send>> {
        let Some(poll_auth) = self.as_poll().cloned() else {
            return Err(Box::new(std::io::Error::other(
                "Source doesn't use poll authentication",
            )));
        };

        let authorization = poll_auth.start(request).await?;
        self.set_state(AuthState::AwaitingAuthorization {
            url: authorization.url.clone(),
            needs_pasted_url: authorization.needs_pasted_url,
        });
        *self.pending_authorization.write().unwrap() = Some(authorization.device_code.clone());

        let auth = self.clone();
        let device_code = authorization.device_code.clone();
        switchy_async::task::spawn(async move {
            // A newer login replacing this one stops it checking: an approval
            // or a refusal of its code no longer counts
            let result = poll_auth
                .wait_for_authorization_while(&device_code, || {
                    auth.pending_authorization.read().unwrap().as_deref()
                        == Some(device_code.as_str())
                })
                .await;
            {
                let mut pending = auth.pending_authorization.write().unwrap();
                if pending.as_deref() != Some(device_code.as_str()) {
                    // A newer login replaced this one: it decides the state
                    log::debug!("A poll login another one replaced ended");
                    return;
                }
                pending.take();
            }
            match result {
                Ok(logged_in) => auth.set_logged_in(logged_in),
                Err(e) => {
                    log::error!("Poll authentication failed: {e:?}");
                    auth.set_state(AuthState::Failed {
                        message: e.to_string(),
                    });
                }
            }
        });

        Ok(authorization)
    }

    /// Finishes the poll login in progress with the address the user pasted
    /// after approving, signing in once the source accepts it.
    ///
    /// # Errors
    ///
    /// * If the source doesn't use poll authentication
    /// * If no poll login is in progress
    /// * If finishing fails
    ///
    /// # Panics
    ///
    /// * If the pending authorization lock is poisoned
    #[cfg(feature = "auth-poll")]
    pub async fn complete_poll_login(
        &self,
        pasted_url: &str,
    ) -> Result<(), Box<dyn std::error::Error + Send>> {
        let Some(poll_auth) = self.as_poll().cloned() else {
            return Err(Box::new(std::io::Error::other(
                "Source doesn't use poll authentication",
            )));
        };
        let device_code = self
            .pending_authorization
            .read()
            .unwrap()
            .clone()
            .ok_or_else(|| {
                Box::new(std::io::Error::other(
                    "No sign-in is in progress. Start it again",
                )) as Box<dyn std::error::Error + Send>
            })?;

        poll_auth.complete(&device_code, pasted_url).await?;
        // The source accepted it: signed in, without waiting for the next check
        self.set_logged_in(true);

        Ok(())
    }

    /// Signs in with a filled-in secret form: checks the values against the
    /// source's form, then hands them to the source. While the source checks
    /// them the state is [`AuthState::Validating`]; then it's
    /// [`AuthState::Authenticated`] if they sign in,
    /// [`AuthState::AuthenticationRequired`] if not, or [`AuthState::Failed`]
    /// if the source fails to check them. Values that don't fit the form are
    /// refused without changing the state.
    ///
    /// # Errors
    ///
    /// * If the source doesn't use secret form authentication
    /// * If the values don't fit the form
    /// * If the source fails to check them
    #[cfg(feature = "auth-secret")]
    pub async fn submit_secret(
        &self,
        values: std::collections::BTreeMap<String, String>,
    ) -> Result<bool, Box<dyn std::error::Error + Send>> {
        let Some(secret) = self.as_secret().cloned() else {
            return Err(Box::new(std::io::Error::other(
                "Source doesn't use secret form authentication",
            )));
        };
        let values = secret
            .validate(values)
            .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send>)?;

        self.attempt_login(move |_| {
            let secret = secret.clone();
            let values = values.clone();
            async move { secret.submit(values).await }
        })
        .await
    }

    /// Returns a reference to poll authentication if applicable.
    #[cfg(feature = "auth-poll")]
    #[must_use]
    pub fn as_poll(&self) -> Option<&poll::PollAuth> {
        <Self as AuthExt>::as_poll(self)
    }

    /// Consumes self and returns poll authentication if applicable.
    #[cfg(feature = "auth-poll")]
    #[must_use]
    pub fn into_poll(self) -> Option<poll::PollAuth> {
        <Self as AuthExt>::into_poll(self)
    }

    /// Returns a reference to username/password authentication if applicable.
    #[cfg(feature = "auth-username-password")]
    #[must_use]
    pub fn as_username_password(&self) -> Option<&username_password::UsernamePasswordAuth> {
        <Self as AuthExt>::as_username_password(self)
    }

    /// Consumes self and returns username/password authentication if applicable.
    #[cfg(feature = "auth-username-password")]
    #[must_use]
    pub fn into_username_password(self) -> Option<username_password::UsernamePasswordAuth> {
        <Self as AuthExt>::into_username_password(self)
    }

    /// Returns a reference to secret form authentication if applicable.
    #[cfg(feature = "auth-secret")]
    #[must_use]
    pub fn as_secret(&self) -> Option<&secret::SecretAuth> {
        <Self as AuthExt>::as_secret(self)
    }

    /// Consumes self and returns secret form authentication if applicable.
    #[cfg(feature = "auth-secret")]
    #[must_use]
    pub fn into_secret(self) -> Option<secret::SecretAuth> {
        <Self as AuthExt>::into_secret(self)
    }
}

impl AuthExt for ApiAuth {
    #[cfg(feature = "auth-poll")]
    fn as_poll(&self) -> Option<&poll::PollAuth> {
        self.auth.as_poll()
    }

    #[cfg(feature = "auth-poll")]
    fn into_poll(self) -> Option<poll::PollAuth> {
        self.auth.into_poll()
    }

    #[cfg(feature = "auth-username-password")]
    fn as_username_password(&self) -> Option<&username_password::UsernamePasswordAuth> {
        self.auth.as_username_password()
    }

    #[cfg(feature = "auth-username-password")]
    fn into_username_password(self) -> Option<username_password::UsernamePasswordAuth> {
        self.auth.into_username_password()
    }
    #[cfg(feature = "auth-secret")]
    fn as_secret(&self) -> Option<&secret::SecretAuth> {
        self.auth.as_secret()
    }

    #[cfg(feature = "auth-secret")]
    fn into_secret(self) -> Option<secret::SecretAuth> {
        self.auth.into_secret()
    }
}

impl Deref for ApiAuth {
    type Target = Auth;

    /// Returns a reference to the inner `Auth`.
    fn deref(&self) -> &Self::Target {
        &self.auth
    }
}

impl DerefMut for ApiAuth {
    /// Returns a mutable reference to the inner `Auth`.
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.auth
    }
}

#[cfg(test)]
mod test {
    use std::sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    };

    use super::{Account, ApiAuth, Auth, AuthState};

    #[test_log::test(switchy_async::test)]
    async fn logout_forgets_credentials_through_the_source_hook() {
        let forgotten = Arc::new(AtomicBool::new(false));
        let auth = ApiAuth::builder()
            .without_auth()
            .with_logged_in(true)
            .with_logout({
                let forgotten = forgotten.clone();
                move || {
                    let forgotten = forgotten.clone();
                    async move {
                        forgotten.store(true, Ordering::SeqCst);
                        Ok(())
                    }
                }
            })
            .build();
        assert!(auth.can_logout());

        auth.logout().await.unwrap();

        assert!(forgotten.load(Ordering::SeqCst));
        assert!(!auth.is_logged_in().await.unwrap());
        assert_eq!(auth.state(), AuthState::NotConfigured);
    }

    #[test_log::test(switchy_async::test)]
    async fn the_signed_in_account_comes_from_the_source_hook_only_while_signed_in() {
        let auth = ApiAuth::builder()
            .without_auth()
            .with_logged_in(true)
            .with_account(|| async {
                Ok(Account {
                    name: Some("me@example.com".to_string()),
                    subscription: Some("Studio".to_string()),
                    ..Account::default()
                })
            })
            .build();

        let account = auth.account().await.unwrap().unwrap();
        assert_eq!(account.name.as_deref(), Some("me@example.com"));
        assert_eq!(account.subscription.as_deref(), Some("Studio"));

        auth.set_logged_in(false);
        assert_eq!(auth.account().await.unwrap(), None);
    }

    #[test_log::test(switchy_async::test)]
    async fn a_source_without_an_account_hook_has_no_account() {
        let auth = ApiAuth::builder()
            .without_auth()
            .with_logged_in(true)
            .build();

        assert_eq!(auth.account().await.unwrap(), None);
    }

    #[test_log::test(switchy_async::test)]
    async fn logout_without_a_hook_fails_and_stays_signed_in() {
        let auth = ApiAuth::builder()
            .without_auth()
            .with_logged_in(true)
            .build();
        assert!(!auth.can_logout());

        assert!(auth.logout().await.is_err());
        assert!(auth.is_logged_in().await.unwrap());
    }

    #[test_log::test]
    fn api_auth_exposes_configuration_states() {
        let unconfigured = ApiAuth::builder().without_auth().build();
        assert_eq!(unconfigured.state(), AuthState::NotConfigured);

        let required = ApiAuth::builder()
            .without_auth()
            .with_configured(true)
            .build();
        assert_eq!(required.state(), AuthState::AuthenticationRequired);

        let authenticated = ApiAuth::builder()
            .without_auth()
            .with_configured(true)
            .with_logged_in(true)
            .build();
        assert_eq!(authenticated.state(), AuthState::Authenticated);
    }

    #[test_log::test]
    fn api_auth_supports_expired_and_failed_states() {
        let auth = ApiAuth::builder()
            .without_auth()
            .with_configured(true)
            .build();

        auth.set_state(AuthState::Expired);
        assert_eq!(auth.state(), AuthState::Expired);

        auth.set_state(AuthState::Failed {
            message: "rejected credentials".to_string(),
        });
        assert_eq!(
            auth.state(),
            AuthState::Failed {
                message: "rejected credentials".to_string()
            }
        );
    }

    #[test_log::test(switchy_async::test)]
    async fn api_auth_validation_transitions_to_authenticated() {
        let auth = ApiAuth::builder()
            .without_auth()
            .with_configured(true)
            .with_validate_credentials(|| async { Ok(true) })
            .build();

        assert!(auth.validate_credentials().await.unwrap());
        assert_eq!(auth.state(), AuthState::Authenticated);
    }

    #[test_log::test(switchy_async::test)]
    async fn api_auth_validation_transitions_to_failed() {
        let auth = ApiAuth::builder()
            .without_auth()
            .with_configured(true)
            .with_validate_credentials(|| async {
                Err(Box::new(std::io::Error::other("rejected credentials"))
                    as Box<dyn std::error::Error + Send>)
            })
            .build();

        assert!(auth.validate_credentials().await.is_err());
        assert_eq!(
            auth.state(),
            AuthState::Failed {
                message: "rejected credentials".to_string()
            }
        );
    }

    #[test_log::test(switchy_async::test)]
    async fn api_auth_builder_builds_with_no_auth() {
        let auth = ApiAuth::builder().without_auth().build();

        assert!(matches!(*auth, Auth::None));
    }

    #[test_log::test(switchy_async::test)]
    async fn api_auth_builder_sets_logged_in_state() {
        let auth = ApiAuth::builder()
            .without_auth()
            .with_logged_in(true)
            .build();

        let is_logged_in = auth.is_logged_in().await.unwrap();
        assert!(is_logged_in);
    }

    #[test_log::test(switchy_async::test)]
    async fn api_auth_set_logged_in_updates_state() {
        let auth = ApiAuth::builder()
            .without_auth()
            .with_logged_in(false)
            .build();

        assert!(!auth.is_logged_in().await.unwrap());

        auth.set_logged_in(true);
        assert!(auth.is_logged_in().await.unwrap());

        auth.set_logged_in(false);
        assert!(!auth.is_logged_in().await.unwrap());
    }

    #[test_log::test(switchy_async::test)]
    async fn api_auth_validate_credentials_returns_false_when_no_validator() {
        let auth = ApiAuth::builder().without_auth().build();

        let result = auth.validate_credentials().await.unwrap();
        assert!(!result);
    }

    #[test_log::test(switchy_async::test)]
    async fn api_auth_validate_credentials_calls_validator_and_updates_state() {
        let auth = ApiAuth::builder()
            .without_auth()
            .with_validate_credentials(|| async { Ok(true) })
            .build();

        assert!(!auth.is_logged_in().await.unwrap());

        auth.validate_credentials().await.unwrap();

        assert!(auth.is_logged_in().await.unwrap());
    }

    #[test_log::test(switchy_async::test)]
    async fn api_auth_validate_credentials_sets_logged_out_on_error() {
        let auth = ApiAuth::builder()
            .without_auth()
            .with_logged_in(true)
            .with_validate_credentials(|| async {
                Err(Box::new(std::io::Error::other("validation failed"))
                    as Box<dyn std::error::Error + Send>)
            })
            .build();

        assert!(auth.is_logged_in().await.unwrap());

        let result = auth.validate_credentials().await;
        assert!(result.is_err());
        assert!(!auth.is_logged_in().await.unwrap());
    }

    #[test_log::test(switchy_async::test)]
    async fn api_auth_attempt_login_updates_logged_in_state_on_success() {
        let auth = ApiAuth::builder().without_auth().build();

        let result = auth.attempt_login(|_| async { Ok(true) }).await.unwrap();

        assert!(result);
        assert!(auth.is_logged_in().await.unwrap());
        assert_eq!(auth.state(), AuthState::Authenticated);
    }

    #[test_log::test(switchy_async::test)]
    async fn api_auth_attempt_login_sets_logged_out_on_failure() {
        let auth = ApiAuth::builder()
            .without_auth()
            .with_logged_in(true)
            .build();

        let result = auth.attempt_login(|_| async { Ok(false) }).await.unwrap();

        assert!(!result);
        assert!(!auth.is_logged_in().await.unwrap());
        assert_eq!(auth.state(), AuthState::AuthenticationRequired);
    }

    #[test_log::test(switchy_async::test)]
    async fn api_auth_attempt_login_propagates_error() {
        let auth = ApiAuth::builder().without_auth().build();

        let result = auth
            .attempt_login(|_| async {
                Err(Box::new(std::io::Error::other("login failed"))
                    as Box<dyn std::error::Error + Send>)
            })
            .await;

        assert!(result.is_err());
        assert!(matches!(auth.state(), AuthState::Failed { .. }));
    }

    #[test_log::test]
    fn auth_from_option_none_converts_to_auth_none() {
        let auth: Auth = None::<Auth>.into();
        assert!(matches!(auth, Auth::None));
    }

    #[test_log::test]
    fn api_auth_builder_auth_mutable_method_sets_auth() {
        let mut builder = super::ApiAuthBuilder::new();
        builder.auth(Auth::None);
        let api_auth = builder.build();

        assert!(matches!(*api_auth, Auth::None));
    }

    #[cfg(feature = "auth-poll")]
    #[test_log::test]
    fn auth_as_poll_returns_some_for_poll_variant() {
        {
            use super::poll::PollAuth;

            let poll = PollAuth::new();
            let auth = Auth::Poll(poll);

            assert!(auth.as_poll().is_some());
        }
    }

    #[cfg(feature = "auth-poll")]
    #[test_log::test]
    fn auth_as_poll_returns_none_for_other_variants() {
        let auth = Auth::None;
        assert!(auth.as_poll().is_none());
    }

    #[cfg(feature = "auth-username-password")]
    #[test_log::test]
    fn auth_as_username_password_returns_some_for_username_password_variant() {
        {
            use super::username_password::UsernamePasswordAuth;

            let up_auth = UsernamePasswordAuth::builder()
                .with_handler(|_u, _p| async { Ok(true) })
                .build()
                .unwrap();
            let auth = Auth::UsernamePassword(up_auth);

            assert!(auth.as_username_password().is_some());
        }
    }

    #[cfg(feature = "auth-username-password")]
    #[test_log::test]
    fn auth_as_username_password_returns_none_for_other_variants() {
        let auth = Auth::None;
        assert!(auth.as_username_password().is_none());
    }

    #[cfg(feature = "auth-poll")]
    #[test_log::test]
    fn auth_into_poll_returns_some_for_poll_variant() {
        {
            use super::poll::PollAuth;

            let poll = PollAuth::new();
            let auth = Auth::Poll(poll);

            assert!(auth.into_poll().is_some());
        }
    }

    #[cfg(feature = "auth-poll")]
    #[test_log::test]
    fn auth_into_poll_returns_none_for_other_variants() {
        let auth = Auth::None;
        assert!(auth.into_poll().is_none());
    }

    #[cfg(feature = "auth-username-password")]
    #[test_log::test]
    fn auth_into_username_password_returns_some_for_username_password_variant() {
        {
            use super::username_password::UsernamePasswordAuth;

            let up_auth = UsernamePasswordAuth::builder()
                .with_handler(|_u, _p| async { Ok(true) })
                .build()
                .unwrap();
            let auth = Auth::UsernamePassword(up_auth);

            assert!(auth.into_username_password().is_some());
        }
    }

    #[cfg(feature = "auth-username-password")]
    #[test_log::test]
    fn auth_into_username_password_returns_none_for_other_variants() {
        let auth = Auth::None;
        assert!(auth.into_username_password().is_none());
    }

    #[cfg(feature = "auth-poll")]
    #[test_log::test]
    fn api_auth_into_poll_returns_some_for_poll_variant() {
        {
            use super::poll::PollAuth;

            let poll = PollAuth::new();
            let api_auth = ApiAuth::builder().with_auth(poll).build();

            assert!(api_auth.into_poll().is_some());
        }
    }

    #[cfg(feature = "auth-poll")]
    #[test_log::test]
    fn api_auth_into_poll_returns_none_for_other_variants() {
        let api_auth = ApiAuth::builder().without_auth().build();
        assert!(api_auth.into_poll().is_none());
    }

    #[cfg(feature = "auth-username-password")]
    #[test_log::test]
    fn api_auth_into_username_password_returns_some_for_username_password_variant() {
        {
            use super::username_password::UsernamePasswordAuth;

            let up_auth = UsernamePasswordAuth::builder()
                .with_handler(|_u, _p| async { Ok(true) })
                .build()
                .unwrap();
            let api_auth = ApiAuth::builder().with_auth(up_auth).build();

            assert!(api_auth.into_username_password().is_some());
        }
    }

    #[cfg(feature = "auth-username-password")]
    #[test_log::test]
    fn api_auth_into_username_password_returns_none_for_other_variants() {
        let api_auth = ApiAuth::builder().without_auth().build();
        assert!(api_auth.into_username_password().is_none());
    }

    #[cfg(feature = "auth-poll")]
    #[test_log::test]
    fn api_auth_as_poll_returns_some_for_poll_variant() {
        {
            use super::poll::PollAuth;

            let poll = PollAuth::new();
            let api_auth = ApiAuth::builder().with_auth(poll).build();

            assert!(api_auth.as_poll().is_some());
        }
    }

    #[cfg(feature = "auth-poll")]
    #[test_log::test]
    fn api_auth_as_poll_returns_none_for_other_variants() {
        let api_auth = ApiAuth::builder().without_auth().build();
        assert!(api_auth.as_poll().is_none());
    }

    #[cfg(feature = "auth-username-password")]
    #[test_log::test]
    fn api_auth_as_username_password_returns_some_for_username_password_variant() {
        {
            use super::username_password::UsernamePasswordAuth;

            let up_auth = UsernamePasswordAuth::builder()
                .with_handler(|_u, _p| async { Ok(true) })
                .build()
                .unwrap();
            let api_auth = ApiAuth::builder().with_auth(up_auth).build();

            assert!(api_auth.as_username_password().is_some());
        }
    }

    #[cfg(feature = "auth-username-password")]
    #[test_log::test]
    fn api_auth_as_username_password_returns_none_for_other_variants() {
        let api_auth = ApiAuth::builder().without_auth().build();
        assert!(api_auth.as_username_password().is_none());
    }

    #[cfg(feature = "auth-poll")]
    #[test_log::test]
    fn auth_from_option_some_converts_to_wrapped_auth() {
        {
            use super::poll::PollAuth;

            let poll = PollAuth::new();
            let auth: Auth = Some(Auth::Poll(poll)).into();

            assert!(matches!(auth, Auth::Poll(_)));
        }
    }

    #[test_log::test]
    fn api_auth_deref_returns_inner_auth() {
        let api_auth = ApiAuth::builder().without_auth().build();

        let auth_ref: &Auth = &api_auth;
        assert!(matches!(auth_ref, Auth::None));
    }

    #[cfg(feature = "auth-poll")]
    #[test_log::test]
    fn api_auth_deref_mut_allows_modifying_inner_auth() {
        {
            use super::poll::PollAuth;

            let mut api_auth = ApiAuth::builder().without_auth().build();

            // Verify starts as None
            assert!(matches!(*api_auth, Auth::None));

            // Modify through DerefMut
            *api_auth = Auth::Poll(PollAuth::new());

            // Verify changed to Poll
            assert!(matches!(*api_auth, Auth::Poll(_)));
        }
    }

    #[test_log::test(switchy_async::test)]
    async fn api_auth_validate_credentials_sets_logged_in_to_false_when_validator_returns_false() {
        let auth = ApiAuth::builder()
            .without_auth()
            .with_logged_in(true)
            .with_validate_credentials(|| async { Ok(false) })
            .build();

        assert!(auth.is_logged_in().await.unwrap());

        auth.validate_credentials().await.unwrap();

        assert!(!auth.is_logged_in().await.unwrap());
    }

    #[cfg(feature = "auth-poll")]
    #[test_log::test(switchy_async::test(no_simulator))]
    async fn a_pasted_url_finishes_the_poll_login_in_progress() {
        let pasted = std::sync::Arc::new(std::sync::Mutex::new(None));
        let poll = super::poll::PollAuth::new()
            .with_start(|_| async {
                Ok(super::poll::DeviceAuthorization {
                    url: "https://example.com/sign-in".to_string(),
                    device_code: "attempt".to_string(),
                    needs_pasted_url: true,
                })
            })
            .with_complete({
                let pasted = std::sync::Arc::clone(&pasted);
                move |device_code, url| {
                    *pasted.lock().unwrap() = Some((device_code, url));
                    async { Ok(()) }
                }
            });
        let auth = ApiAuth::builder().with_auth(poll).build();

        // Nothing to finish before a login starts
        assert!(auth.complete_poll_login("https://x").await.is_err());

        auth.begin_poll_login(super::poll::AuthorizationRequest::default())
            .await
            .unwrap();
        assert_eq!(
            auth.state(),
            AuthState::AwaitingAuthorization {
                url: "https://example.com/sign-in".to_string(),
                needs_pasted_url: true,
            }
        );

        auth.complete_poll_login("https://example.com/done?code=1")
            .await
            .unwrap();

        assert_eq!(
            pasted.lock().unwrap().clone(),
            Some((
                "attempt".to_string(),
                "https://example.com/done?code=1".to_string()
            ))
        );
        assert!(auth.is_logged_in().await.unwrap());
        assert_eq!(auth.state(), AuthState::Authenticated);
    }

    #[cfg(feature = "auth-poll")]
    #[test_log::test(switchy_async::test(no_simulator))]
    async fn a_replaced_poll_login_stops_and_changes_nothing() {
        let starts = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
        let late_checks = std::sync::Arc::new(std::sync::atomic::AtomicU32::new(0));
        let poll = super::poll::PollAuth::new()
            .with_timeout(std::time::Duration::from_millis(50))
            .with_interval(std::time::Duration::from_millis(10))
            .with_start({
                let starts = std::sync::Arc::clone(&starts);
                move |_| {
                    let attempt = starts.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    async move {
                        Ok(super::poll::DeviceAuthorization {
                            url: format!("https://example.com/device?code={attempt}"),
                            device_code: format!("attempt-{attempt}"),
                            needs_pasted_url: false,
                        })
                    }
                }
            })
            // The second attempt never ends. The first one stops checking
            // once the second starts (but for a check under way then), and
            // how it ends no longer counts
            .with_check({
                let starts = std::sync::Arc::clone(&starts);
                let late_checks = std::sync::Arc::clone(&late_checks);
                move |device_code| {
                    let replaced = starts.load(std::sync::atomic::Ordering::SeqCst) > 1;
                    let late_checks = std::sync::Arc::clone(&late_checks);
                    async move {
                        if device_code == "attempt-1" {
                            switchy_async::time::sleep(std::time::Duration::from_secs(60)).await;
                        } else if replaced {
                            late_checks.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        }
                        Ok(false)
                    }
                }
            });
        let auth = ApiAuth::builder().with_auth(poll).build();

        auth.begin_poll_login(super::poll::AuthorizationRequest::default())
            .await
            .unwrap();
        auth.begin_poll_login(super::poll::AuthorizationRequest::default())
            .await
            .unwrap();
        // Well past the first attempt's timeout
        switchy_async::time::sleep(std::time::Duration::from_millis(200)).await;

        assert_eq!(
            auth.state(),
            AuthState::AwaitingAuthorization {
                url: "https://example.com/device?code=1".to_string(),
                needs_pasted_url: false,
            }
        );
        assert!(late_checks.load(std::sync::atomic::Ordering::SeqCst) <= 1);
    }

    #[cfg(feature = "auth-poll")]
    #[test_log::test(switchy_async::test)]
    async fn a_pasted_url_is_refused_without_a_complete_handler() {
        assert!(
            super::poll::PollAuth::new()
                .complete("attempt", "https://x")
                .await
                .is_err()
        );
    }

    #[cfg(feature = "auth-secret")]
    fn key_form(valid: &'static str) -> super::secret::SecretAuth {
        super::secret::SecretAuth::builder()
            .with_field(super::secret::SecretField::new("key", "Key"))
            .with_handler(move |values| async move {
                if values["key"] == "broken" {
                    return Err(Box::new(std::io::Error::other("source unreachable"))
                        as Box<dyn std::error::Error + Send>);
                }
                Ok(values["key"] == valid)
            })
            .build()
            .unwrap()
    }

    #[cfg(feature = "auth-secret")]
    #[test_log::test]
    fn secret_auth_is_reachable_through_the_auth_kind() {
        let api_auth = ApiAuth::builder().with_auth(key_form("right")).build();

        assert!(api_auth.as_secret().is_some());
        assert!(matches!(*api_auth, Auth::Secret(_)));
        assert!(api_auth.into_secret().is_some());
        assert!(Auth::None.as_secret().is_none());
        assert!(
            ApiAuth::builder()
                .without_auth()
                .build()
                .into_secret()
                .is_none()
        );
    }

    #[cfg(feature = "auth-secret")]
    #[test_log::test(switchy_async::test)]
    async fn submitting_the_right_secret_signs_in() {
        let auth = ApiAuth::builder()
            .with_auth(key_form("right"))
            .with_configured(true)
            .build();

        let values = std::iter::once(("key".to_string(), "right".to_string())).collect();
        assert!(auth.submit_secret(values).await.unwrap());

        assert!(auth.is_logged_in().await.unwrap());
        assert_eq!(auth.state(), AuthState::Authenticated);
    }

    #[cfg(feature = "auth-secret")]
    #[test_log::test(switchy_async::test)]
    async fn submitting_a_rejected_secret_leaves_sign_in_required() {
        let auth = ApiAuth::builder().with_auth(key_form("right")).build();

        let values = std::iter::once(("key".to_string(), "wrong".to_string())).collect();
        assert!(!auth.submit_secret(values).await.unwrap());

        assert_eq!(auth.state(), AuthState::AuthenticationRequired);
    }

    #[cfg(feature = "auth-secret")]
    #[test_log::test(switchy_async::test)]
    async fn a_source_failing_to_check_a_secret_fails_the_sign_in() {
        let auth = ApiAuth::builder().with_auth(key_form("right")).build();

        let values = std::iter::once(("key".to_string(), "broken".to_string())).collect();
        assert!(auth.submit_secret(values).await.is_err());

        assert_eq!(
            auth.state(),
            AuthState::Failed {
                message: "source unreachable".to_string()
            }
        );
    }

    #[cfg(feature = "auth-secret")]
    #[test_log::test(switchy_async::test)]
    async fn an_incomplete_secret_form_is_refused_without_changing_the_state() {
        let auth = ApiAuth::builder()
            .with_auth(key_form("right"))
            .with_logged_in(true)
            .build();

        let error = auth
            .submit_secret(std::collections::BTreeMap::new())
            .await
            .unwrap_err();

        assert_eq!(error.to_string(), "Key is required");
        assert_eq!(auth.state(), AuthState::Authenticated);
    }

    #[cfg(feature = "auth-secret")]
    #[test_log::test(switchy_async::test)]
    async fn submitting_a_secret_to_a_source_without_a_secret_form_fails() {
        let auth = ApiAuth::builder().without_auth().build();

        assert!(
            auth.submit_secret(std::collections::BTreeMap::new())
                .await
                .is_err()
        );
        assert_eq!(auth.state(), AuthState::NotConfigured);
    }

    #[cfg(feature = "auth-username-password")]
    #[test_log::test]
    fn username_password_auth_without_a_handler_fails_to_build() {
        assert!(matches!(
            super::username_password::UsernamePasswordAuth::builder().build(),
            Err(super::Error::MissingHandler("handle_login"))
        ));
    }
}
