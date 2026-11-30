//! The simulator's fault switch points, as seen by the primitives every backend shares.
//!
//! Under the simulator these are its seeded faults (see `simulator::faults`); otherwise a ready
//! leaf is always ready and nothing is drawn.

#[cfg(feature = "simulator")]
pub use crate::simulator::faults::spurious_pending_now;
// Only the synchronization primitives have switch points.
#[cfg(all(feature = "simulator", feature = "sync"))]
pub use crate::simulator::faults::spurious_point;

#[cfg(not(feature = "simulator"))]
mod none {
    use std::{
        future::Future,
        pin::Pin,
        task::{Context, Poll},
    };

    /// Never a spurious `Pending` outside the simulator.
    #[inline]
    pub fn spurious_pending_now(_cx: &Context<'_>, _ready: impl FnOnce() -> bool) -> bool {
        false
    }

    /// Ready at once outside the simulator.
    #[cfg_attr(not(feature = "sync"), allow(dead_code))]
    #[inline]
    pub fn spurious_point<F: FnOnce() -> bool + Unpin>(_ready: F) -> SpuriousPoint {
        SpuriousPoint
    }

    /// The future [`spurious_point`] returns.
    #[cfg_attr(not(feature = "sync"), allow(dead_code))]
    pub struct SpuriousPoint;

    impl Future for SpuriousPoint {
        type Output = ();

        fn poll(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<()> {
            Poll::Ready(())
        }
    }
}

#[cfg(not(feature = "simulator"))]
pub use none::spurious_pending_now;
#[cfg(all(not(feature = "simulator"), feature = "sync"))]
pub use none::spurious_point;
