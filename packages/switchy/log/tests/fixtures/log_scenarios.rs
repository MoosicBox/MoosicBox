//! Records from the `log` crate, as third-party crates write them.

use super::api;

pub fn log_records() {
    log::info!("log info {}", 1);
    log::debug!(target: "custom.log", "log with target");
    log::trace!("log trace");
    log::warn!("log warn \x1b escape");
    api::info_span!("around_log", n = 1).in_scope(|| log::error!("log inside span"));
}
