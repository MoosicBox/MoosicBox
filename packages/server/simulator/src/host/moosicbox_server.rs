//! `MoosicBox` server host simulation.
//!
//! Runs the `MoosicBox` server as a host of the simulation: on its network, its clock and its
//! runtime.

use std::sync::{Mutex, PoisonError};

use moosicbox_config::AppType;
use moosicbox_server::ServerHandle;
use simvar::Sim;

/// Host identifier for the `MoosicBox` server.
pub const HOST: &str = "moosicbox_server";
/// Port of the `MoosicBox` server on the simulated network.
pub const PORT: u16 = 1234;

/// The run's server. Runs execute next to each other in one process.
#[derive(Default)]
struct Running(Mutex<Option<ServerHandle>>);

/// Takes the current run's server, if one started that nobody took yet, to stop it. Another is there
/// once the host's next server started.
#[must_use]
pub fn take_running_server() -> Option<ServerHandle> {
    switchy_simulation::state::<Running>()
        .0
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .take()
}

/// Starts the `MoosicBox` server in the simulation.
pub fn start(sim: &mut impl Sim) {
    #[cfg(feature = "telemetry")]
    let metrics_handler = std::sync::Arc::new(switchy_telemetry::get_http_metrics_handler());

    sim.host(HOST, move || {
        #[cfg(feature = "telemetry")]
        let metrics_handler = metrics_handler.clone();
        async move {
            log::info!("starting 'moosicbox' server");

            // Boxed because it is large: all of the server's startup
            Box::pin(moosicbox_server::run(
                AppType::Server,
                "0.0.0.0",
                PORT,
                None,
                None,
                #[cfg(feature = "player")]
                true,
                #[cfg(feature = "upnp")]
                true,
                #[cfg(feature = "telemetry")]
                metrics_handler,
                false,
                |handle| {
                    log::info!("moosicbox server started");
                    switchy_simulation::state::<Running>()
                        .0
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .replace(handle);
                },
            ))
            .await
            .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send>)?;

            log::info!("moosicbox server closed");

            // Stays down until it is bounced: a host that finished can't be restarted
            std::future::pending().await
        }
    });
}
