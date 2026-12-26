//! How long the tunnel server waits before it gives up, and how much it holds.

use std::{
    sync::{
        LazyLock,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use actix_web::{HttpRequest, web::Data};

/// The default for [`Limits::max_held_bytes`].
const DEFAULT_MAX_HELD_BYTES: usize = 256 * 1024 * 1024;

static MAX_HELD_BYTES: LazyLock<usize> =
    LazyLock::new(|| switchy_env::var_parse_or("MAX_HELD_BYTES", DEFAULT_MAX_HELD_BYTES));

/// How long the tunnel server waits before it gives up, and how much it holds.
/// Tests put lower ones in the app data.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    /// How long a request waits for the headers of its response, and then for
    /// each further part of it.
    pub response_timeout: Duration,
    /// How often connections are pinged.
    pub heartbeat_interval: Duration,
    /// How long a connection may show no sign of life before it is closed.
    pub connection_timeout: Duration,
    /// How many bytes of one response may wait for its client. The protocol
    /// can't tell the server to slow down, so a response that comes in much
    /// faster than its client reads has to end here.
    pub max_held_bytes: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            response_timeout: Duration::from_mins(2),
            heartbeat_interval: Duration::from_secs(5),
            connection_timeout: Duration::from_secs(20),
            max_held_bytes: *MAX_HELD_BYTES,
        }
    }
}

impl Limits {
    /// The limits for `req`.
    pub fn of(req: &HttpRequest) -> Self {
        req.app_data::<Data<Self>>()
            .map_or_else(Self::default, |limits| ***limits)
    }
}

/// The bytes of one response that came in and that its client didn't take yet.
#[derive(Debug)]
pub struct HeldBytes {
    held: AtomicUsize,
    limit: usize,
}

impl HeldBytes {
    /// None yet, of up to `limit`.
    #[must_use]
    pub const fn new(limit: usize) -> Self {
        Self {
            held: AtomicUsize::new(0),
            limit,
        }
    }

    /// Notes that `bytes` more came in. Returns how many are held then, if
    /// that is more than the limit.
    pub fn add(&self, bytes: usize) -> Option<usize> {
        let held = self.held.fetch_add(bytes, Ordering::SeqCst) + bytes;
        (held > self.limit).then_some(held)
    }

    /// Notes that the client took `bytes` of them.
    pub fn remove(&self, bytes: usize) {
        self.held.fetch_sub(bytes, Ordering::SeqCst);
    }
}
