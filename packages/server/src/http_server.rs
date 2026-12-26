//! The running HTTP server, on the operating system's network or the simulated one.

use std::pin::Pin;

#[cfg(feature = "simulator")]
pub mod simulated;

/// Stops a running HTTP server.
#[derive(Clone)]
pub struct ServerHandle(Transport);

#[derive(Clone)]
enum Transport {
    Actix(actix_web::dev::ServerHandle),
    #[cfg(feature = "simulator")]
    Simulated(simulated::StopHandle),
}

impl ServerHandle {
    /// Stops the server at once, whether or not the returned future is awaited. The future waits
    /// for it to have stopped.
    ///
    /// If `graceful`, requests that are being answered are finished first.
    #[must_use = "the future waits for the server to have stopped"]
    pub fn stop(&self, graceful: bool) -> Pin<Box<dyn Future<Output = ()> + Send>> {
        match &self.0 {
            Transport::Actix(handle) => Box::pin(handle.stop(graceful)),
            #[cfg(feature = "simulator")]
            Transport::Simulated(handle) => handle.stop(graceful),
        }
    }
}

impl From<actix_web::dev::ServerHandle> for ServerHandle {
    fn from(handle: actix_web::dev::ServerHandle) -> Self {
        Self(Transport::Actix(handle))
    }
}

#[cfg(feature = "simulator")]
impl From<simulated::StopHandle> for ServerHandle {
    fn from(handle: simulated::StopHandle) -> Self {
        Self(Transport::Simulated(handle))
    }
}
