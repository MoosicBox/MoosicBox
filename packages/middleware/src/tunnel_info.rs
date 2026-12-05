//! Tunnel configuration information accessible via Actix-web request extraction.
//!
//! This module provides [`TunnelInfo`] which can be extracted in request handlers
//! to access tunnel configuration such as the tunnel host.
//!
//! The configuration must be initialized once using [`init`] before the server starts.
//! The tunnel host can change later with [`TunnelInfo::set_host`], which every
//! clone of the [`TunnelInfo`] sees.
//!
//! # Example
//!
//! ```rust
//! use actix_web::{web, App, HttpResponse, HttpServer};
//! use moosicbox_middleware::tunnel_info::TunnelInfo;
//!
//! async fn handler(info: TunnelInfo) -> HttpResponse {
//!     match info.host() {
//!         Some(host) => HttpResponse::Ok().body(format!("Tunnel host: {}", host)),
//!         None => HttpResponse::Ok().body("No tunnel configured"),
//!     }
//! }
//!
//! # #[cfg(feature = "tunnel")]
//! # async fn example() -> std::io::Result<()> {
//! // Initialize before starting server
//! moosicbox_middleware::tunnel_info::init(TunnelInfo::new(Some(
//!     "tunnel.example.com".to_string(),
//! )))
//! .expect("Failed to initialize tunnel info");
//!
//! HttpServer::new(|| {
//!     App::new()
//!         .route("/", web::get().to(handler))
//! })
//! .bind(("127.0.0.1", 8080))?
//! .run()
//! # ;
//! # Ok(())
//! # }
//! ```

use std::sync::{Arc, OnceLock, RwLock};

use actix_web::{FromRequest, HttpRequest, dev::Payload, error::ErrorInternalServerError};
use futures::future::{Ready, err, ok};

static TUNNEL_INFO: OnceLock<TunnelInfo> = OnceLock::new();

/// Initializes the global tunnel configuration.
///
/// This must be called once before starting the server, and before any request handlers
/// attempt to extract [`TunnelInfo`].
///
/// # Errors
///
/// * Returns `Err(TunnelInfo)` if `TUNNEL_INFO` has already been initialized
pub fn init(tunnel_info: TunnelInfo) -> Result<(), TunnelInfo> {
    TUNNEL_INFO.set(tunnel_info)
}

/// Tunnel configuration information accessible via Actix-web request extraction.
///
/// Clones share the tunnel host, so a change through one is seen by all.
#[allow(clippy::module_name_repetitions)]
#[derive(Debug, Clone, Default)]
pub struct TunnelInfo {
    host: Arc<RwLock<Option<String>>>,
}

impl TunnelInfo {
    /// Creates tunnel info with the tunnel `host`, if there is one.
    #[must_use]
    pub fn new(host: Option<String>) -> Self {
        Self {
            host: Arc::new(RwLock::new(host)),
        }
    }

    /// The tunnel host, if one is configured.
    ///
    /// # Panics
    ///
    /// * If the host's `RwLock` is poisoned
    #[must_use]
    pub fn host(&self) -> Option<String> {
        self.host.read().unwrap().clone()
    }

    /// Changes the tunnel host for this and every clone of it.
    ///
    /// # Panics
    ///
    /// * If the host's `RwLock` is poisoned
    pub fn set_host(&self, host: Option<String>) {
        *self.host.write().unwrap() = host;
    }
}

impl FromRequest for TunnelInfo {
    type Error = actix_web::Error;
    type Future = Ready<Result<Self, actix_web::Error>>;

    /// Extracts tunnel info from the request context.
    ///
    /// # Errors
    ///
    /// * Returns `ErrorInternalServerError` if tunnel info has not been initialized via [`init`]
    fn from_request(_req: &HttpRequest, _: &mut Payload) -> Self::Future {
        let Some(tunnel_info) = TUNNEL_INFO.get().cloned() else {
            return err(ErrorInternalServerError(
                "Config tunnel_info not initialized",
            ));
        };

        ok(tunnel_info)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use actix_web::{dev::Payload, test::TestRequest};

    #[test_log::test]
    fn test_tunnel_info_with_host() {
        let info = TunnelInfo::new(Some("tunnel.example.com".to_string()));

        assert_eq!(info.host().as_deref(), Some("tunnel.example.com"));
    }

    #[test_log::test]
    fn test_tunnel_info_without_host() {
        let info = TunnelInfo::new(None);

        assert!(info.host().is_none());
        assert!(TunnelInfo::default().host().is_none());
    }

    #[test_log::test]
    fn test_tunnel_info_init_returns_error_on_double_init() {
        // Create two TunnelInfo instances
        let info1 = TunnelInfo::new(Some("first.example.com".to_string()));
        let info2 = TunnelInfo::new(Some("second.example.com".to_string()));

        // First init should succeed (or fail if already initialized from another test)
        let first_result = init(info1);

        // Second init should always fail
        let second_result = init(info2);
        assert!(
            second_result.is_err(),
            "Second initialization should return an error"
        );

        // The error contains the rejected TunnelInfo
        if let Err(rejected_info) = second_result {
            assert_eq!(rejected_info.host().as_deref(), Some("second.example.com"));
        }

        // If first init succeeded, verify it's still the original value
        if first_result.is_ok()
            && let Some(info) = TUNNEL_INFO.get()
        {
            assert_eq!(info.host().as_deref(), Some("first.example.com"));
        }
    }

    #[test_log::test]
    fn test_tunnel_info_clones_share_the_host() {
        let info = TunnelInfo::new(Some("tunnel.example.com".to_string()));
        let cloned = info.clone();

        info.set_host(Some("other.example.com".to_string()));
        assert_eq!(cloned.host().as_deref(), Some("other.example.com"));

        cloned.set_host(None);
        assert!(info.host().is_none());
    }

    #[test_log::test]
    fn test_tunnel_info_debug() {
        let info = TunnelInfo::new(Some("tunnel.example.com".to_string()));
        let debug_str = format!("{info:?}");
        assert!(debug_str.contains("TunnelInfo"));
        assert!(debug_str.contains("tunnel.example.com"));
    }

    #[test_log::test]
    fn test_from_request_returns_initialized_tunnel_info() {
        // Ensure TUNNEL_INFO is initialized first
        // This may fail if already initialized by another test, which is fine
        let _ = init(TunnelInfo::new(Some("first.example.com".to_string())));

        let req = TestRequest::default().to_http_request();
        let mut payload = Payload::None;
        let result = TunnelInfo::from_request(&req, &mut payload).into_inner();

        // Since TUNNEL_INFO is initialized (either by this test or a previous one),
        // from_request should succeed
        assert!(
            result.is_ok(),
            "from_request should succeed when TUNNEL_INFO is initialized"
        );
    }

    #[test_log::test]
    fn test_from_request_returns_same_info_on_multiple_requests() {
        // Ensure TUNNEL_INFO is initialized
        let _ = init(TunnelInfo::new(Some("first.example.com".to_string())));

        let req1 = TestRequest::default().uri("/test1").to_http_request();
        let req2 = TestRequest::default().uri("/test2").to_http_request();

        let mut payload1 = Payload::None;
        let mut payload2 = Payload::None;

        let result1 = TunnelInfo::from_request(&req1, &mut payload1).into_inner();
        let result2 = TunnelInfo::from_request(&req2, &mut payload2).into_inner();

        // Both requests share the one TunnelInfo
        let (info1, info2) = (result1.unwrap(), result2.unwrap());
        assert!(Arc::ptr_eq(&info1.host, &info2.host));
        assert_eq!(info1.host(), info2.host());
    }
}
