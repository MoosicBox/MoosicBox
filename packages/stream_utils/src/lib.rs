//! Stream utilities for `MoosicBox`:
//!
//! * [`http_range_source::HttpRangeSource`] - an HTTP resource as an audio pipeline source,
//!   fetched by ranged requests and seekable (requires `http-range-source`)
//! * [`segmented_http_source::SegmentedHttpSource`] - a stream split across several HTTP
//!   resources (DASH, HLS) as one seekable audio pipeline source (requires
//!   `http-range-source`)
//! * [`http_fetcher::HttpFetcher`] - how they fetch ranges (requires `http-range-source`)
//! * [`stalled_monitor::StalledReadMonitor`] - timeout and throttling for streams (requires
//!   `stalled-monitor`)
//! * [`new_byte_writer_id`] - unique ids for byte streams

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use std::sync::atomic::{AtomicUsize, Ordering};

#[cfg(feature = "http-range-source")]
pub mod http_fetcher;
#[cfg(feature = "http-range-source")]
pub mod http_range_source;
#[cfg(feature = "http-range-source")]
pub mod segmented_http_source;
#[cfg(feature = "stalled-monitor")]
pub mod stalled_monitor;

static CUR_ID: AtomicUsize = AtomicUsize::new(1);

/// A unique id for a byte stream (monotonically increasing for the process's lifetime).
#[must_use]
pub fn new_byte_writer_id() -> usize {
    CUR_ID.fetch_add(1, Ordering::SeqCst)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_are_unique_and_increasing() {
        let first = new_byte_writer_id();
        let second = new_byte_writer_id();
        assert!(second > first);
    }
}
