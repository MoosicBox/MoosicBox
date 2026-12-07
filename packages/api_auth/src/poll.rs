//! Poll-based authentication implementation.
//!
//! This module provides `PollAuth`, which implements a device authorization
//! flow: the user approves this device on a verification page, usually in a
//! browser on another device, while the server checks until they have.

use std::{future::Future, pin::Pin, sync::Arc, time::Duration};

use super::Auth;

/// An error from a source's authorization handlers.
type BoxError = Box<dyn std::error::Error + Send>;

/// A boxed future returned by an authorization handler.
type BoxFuture<T> = Pin<Box<dyn Future<Output = Result<T, BoxError>> + Send>>;

/// A started device authorization: where the user approves this device, and
/// the code that identifies the attempt when checking on it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceAuthorization {
    /// The page where the user approves this device.
    pub url: String,
    /// The code that identifies this authorization attempt.
    pub device_code: String,
    /// Whether the user finishes by pasting the address of the page they land
    /// on after approving, for a source whose approval can't come back to this
    /// server on its own.
    pub needs_pasted_url: bool,
}

/// Where an authorization attempt was asked for from.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AuthorizationRequest {
    /// The address the asking client reached this server at, such as
    /// `http://localhost:8000`. A browser on the same device can reach it
    /// too, so a source whose authorization page redirects back to this
    /// server sends it here.
    pub server_url: Option<String>,
}

/// Poll-based authentication configuration.
#[derive(Clone)]
pub struct PollAuth {
    timeout: Duration,
    interval: Duration,
    start:
        Option<Arc<dyn Fn(AuthorizationRequest) -> BoxFuture<DeviceAuthorization> + Send + Sync>>,
    check: Option<Arc<dyn Fn(String) -> BoxFuture<bool> + Send + Sync>>,
    complete: Option<Arc<dyn Fn(String, String) -> BoxFuture<()> + Send + Sync>>,
}

impl std::fmt::Debug for PollAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PollAuth")
            .field("timeout", &self.timeout)
            .field("interval", &self.interval)
            .finish_non_exhaustive()
    }
}

impl From<PollAuth> for Auth {
    /// Converts `PollAuth` into `Auth::Poll`.
    fn from(value: PollAuth) -> Self {
        Self::Poll(value)
    }
}

impl Default for PollAuth {
    fn default() -> Self {
        Self::new()
    }
}

impl PollAuth {
    /// Creates a new poll authentication that gives the user a minute to
    /// approve, checking every two seconds.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            timeout: Duration::from_mins(1),
            interval: Duration::from_secs(2),
            start: None,
            check: None,
            complete: None,
        }
    }

    /// Sets how to start an authorization attempt, given where it was asked
    /// for from.
    #[must_use]
    pub fn with_start<
        Fut: Future<Output = Result<DeviceAuthorization, BoxError>> + Send + 'static,
        Func: Fn(AuthorizationRequest) -> Fut + Send + Sync + 'static,
    >(
        mut self,
        start: Func,
    ) -> Self {
        self.start = Some(Arc::new(move |request| Box::pin(start(request))));
        self
    }

    /// Sets how to check whether the user has approved an attempt, given its
    /// device code. The check answers `Ok(false)` while approval is pending.
    #[must_use]
    pub fn with_check<
        Fut: Future<Output = Result<bool, BoxError>> + Send + 'static,
        Func: Fn(String) -> Fut + Send + Sync + 'static,
    >(
        mut self,
        check: Func,
    ) -> Self {
        self.check = Some(Arc::new(move |device_code| Box::pin(check(device_code))));
        self
    }

    /// Sets how to finish an attempt with the address the user pasted, given
    /// its device code, for authorizations that need one.
    #[must_use]
    pub fn with_complete<
        Fut: Future<Output = Result<(), BoxError>> + Send + 'static,
        Func: Fn(String, String) -> Fut + Send + Sync + 'static,
    >(
        mut self,
        complete: Func,
    ) -> Self {
        self.complete = Some(Arc::new(move |device_code, pasted_url| {
            Box::pin(complete(device_code, pasted_url))
        }));
        self
    }

    /// Sets how long the user has to approve.
    #[must_use]
    pub fn with_timeout(mut self, timeout: impl Into<Duration>) -> Self {
        self.timeout = timeout.into();
        self
    }

    /// Sets how long the user has to approve, in seconds.
    #[must_use]
    pub const fn with_timeout_secs(mut self, timeout: u64) -> Self {
        self.timeout = Duration::from_secs(timeout);
        self
    }

    /// Sets how long the user has to approve, in milliseconds.
    #[must_use]
    pub const fn with_timeout_millis(mut self, timeout: u64) -> Self {
        self.timeout = Duration::from_millis(timeout);
        self
    }

    /// Sets how often to check for approval.
    #[must_use]
    pub fn with_interval(mut self, interval: impl Into<Duration>) -> Self {
        self.interval = interval.into();
        self
    }

    /// Sets how long the user has to approve.
    pub fn timeout(&mut self, timeout: impl Into<Duration>) -> &mut Self {
        self.timeout = timeout.into();
        self
    }

    /// Sets how long the user has to approve, in seconds.
    pub const fn timeout_secs(&mut self, timeout: u64) -> &mut Self {
        self.timeout = Duration::from_secs(timeout);
        self
    }

    /// Sets how long the user has to approve, in milliseconds.
    pub const fn timeout_millis(&mut self, timeout: u64) -> &mut Self {
        self.timeout = Duration::from_millis(timeout);
        self
    }

    /// Starts an authorization attempt asked for by `request`.
    ///
    /// # Errors
    ///
    /// * If the source has no way to start one
    /// * If starting it fails
    pub async fn start(
        &self,
        request: AuthorizationRequest,
    ) -> Result<DeviceAuthorization, BoxError> {
        let Some(start) = &self.start else {
            return Err(Box::new(std::io::Error::other(
                "Poll authentication has no start handler",
            )));
        };

        start(request).await
    }

    /// Finishes the attempt with `device_code` with the address the user
    /// pasted after approving.
    ///
    /// # Errors
    ///
    /// * If the source doesn't take a pasted address
    /// * If finishing fails
    pub async fn complete(&self, device_code: &str, pasted_url: &str) -> Result<(), BoxError> {
        let Some(complete) = &self.complete else {
            return Err(Box::new(std::io::Error::other(
                "This service doesn't take a pasted address",
            )));
        };

        complete(device_code.to_string(), pasted_url.to_string()).await
    }

    /// Checks once whether the user has approved the attempt with `device_code`.
    ///
    /// # Errors
    ///
    /// * If the check fails
    pub async fn check(&self, device_code: &str) -> Result<bool, BoxError> {
        let Some(check) = &self.check else {
            return Ok(false);
        };

        check(device_code.to_string()).await
    }

    /// Checks for approval of the attempt with `device_code` until the user
    /// approves or the timeout passes, answering whether they approved.
    ///
    /// # Errors
    ///
    /// * If a check fails
    pub async fn wait_for_authorization(&self, device_code: &str) -> Result<bool, BoxError> {
        self.wait_for_authorization_while(device_code, || true)
            .await
    }

    /// Checks for approval of the attempt with `device_code` like
    /// [`Self::wait_for_authorization`], but only while `wanted` says the
    /// attempt is still wanted (another attempt didn't replace it): once it
    /// isn't, it stops without checking again, answering `false`.
    ///
    /// # Errors
    ///
    /// * If a check fails
    pub async fn wait_for_authorization_while(
        &self,
        device_code: &str,
        wanted: impl Fn() -> bool + Send,
    ) -> Result<bool, BoxError> {
        let checks = self.timeout.as_millis() / self.interval.as_millis().max(1);

        for _ in 0..checks.max(1) {
            if !wanted() {
                return Ok(false);
            }
            if self.check(device_code).await? {
                return Ok(true);
            }
            switchy_async::time::sleep(self.interval).await;
        }

        Ok(false)
    }
}

#[cfg(test)]
mod test {
    use std::{
        sync::{
            Arc,
            atomic::{AtomicU32, Ordering},
        },
        time::Duration,
    };

    use pretty_assertions::assert_eq;

    use super::{AuthorizationRequest, DeviceAuthorization, PollAuth};

    #[test_log::test]
    fn poll_auth_new_has_default_timeout_and_interval() {
        let auth = PollAuth::new();
        assert_eq!(auth.timeout, Duration::from_mins(1));
        assert_eq!(auth.interval, Duration::from_secs(2));
    }

    #[test_log::test]
    fn poll_auth_timeout_builders_set_timeout() {
        assert_eq!(
            PollAuth::new().with_timeout(Duration::from_mins(2)).timeout,
            Duration::from_mins(2)
        );
        assert_eq!(
            PollAuth::new().with_timeout_secs(90).timeout,
            Duration::from_secs(90)
        );
        assert_eq!(
            PollAuth::new().with_timeout_millis(5000).timeout,
            Duration::from_secs(5)
        );

        let mut auth = PollAuth::new();
        let _ = auth.timeout_secs(45);
        assert_eq!(auth.timeout, Duration::from_secs(45));
    }

    #[test_log::test(switchy_async::test)]
    async fn start_fails_without_a_start_handler() {
        assert!(
            PollAuth::new()
                .start(AuthorizationRequest::default())
                .await
                .is_err()
        );
    }

    #[test_log::test(switchy_async::test)]
    async fn start_returns_the_verification_page() {
        let auth = PollAuth::new().with_start(|request: AuthorizationRequest| async move {
            Ok(DeviceAuthorization {
                url: format!(
                    "https://example.com/verify?back={}",
                    request.server_url.unwrap_or_default()
                ),
                device_code: "code".to_string(),
                needs_pasted_url: false,
            })
        });

        let authorization = auth
            .start(AuthorizationRequest {
                server_url: Some("http://localhost:8000".to_string()),
            })
            .await
            .unwrap();

        assert_eq!(
            authorization.url,
            "https://example.com/verify?back=http://localhost:8000"
        );
        assert_eq!(authorization.device_code, "code");
    }

    #[test_log::test(switchy_async::test)]
    async fn check_is_pending_without_a_check_handler() {
        assert!(!PollAuth::new().check("code").await.unwrap());
    }

    #[test_log::test(switchy_async::test(no_simulator))]
    async fn wait_for_authorization_returns_once_approved() {
        let checks = Arc::new(AtomicU32::new(0));
        let auth = PollAuth::new()
            .with_interval(Duration::from_millis(5))
            .with_check({
                let checks = checks.clone();
                move |device_code| {
                    let checks = checks.clone();
                    async move {
                        assert_eq!(device_code, "code");
                        Ok(checks.fetch_add(1, Ordering::SeqCst) == 2)
                    }
                }
            });

        assert!(auth.wait_for_authorization("code").await.unwrap());
        assert_eq!(checks.load(Ordering::SeqCst), 3);
    }

    #[test_log::test(switchy_async::test(no_simulator))]
    async fn wait_for_authorization_gives_up_at_the_timeout() {
        let auth = PollAuth::new()
            .with_timeout_millis(50)
            .with_interval(Duration::from_millis(10))
            .with_check(|_| async { Ok(false) });

        assert!(!auth.wait_for_authorization("code").await.unwrap());
    }

    #[test_log::test(switchy_async::test(no_simulator))]
    async fn wait_for_authorization_while_stops_once_unwanted() {
        let checks = Arc::new(AtomicU32::new(0));
        let auth = PollAuth::new()
            .with_timeout(Duration::from_secs(60))
            .with_interval(Duration::from_millis(5))
            .with_check({
                let checks = checks.clone();
                move |_| {
                    let checks = checks.clone();
                    async move {
                        checks.fetch_add(1, Ordering::SeqCst);
                        Ok(false)
                    }
                }
            });

        // Wanted for two checks, then replaced: no third check, not approved
        let approved = auth
            .wait_for_authorization_while("code", || checks.load(Ordering::SeqCst) < 2)
            .await
            .unwrap();
        assert!(!approved);
        assert_eq!(checks.load(Ordering::SeqCst), 2);

        // Never wanted: never checked
        let unchecked = PollAuth::new().with_check(|_| async {
            panic!("an unwanted attempt was checked");
        });
        assert!(
            !unchecked
                .wait_for_authorization_while("code", || false)
                .await
                .unwrap()
        );
    }
}
