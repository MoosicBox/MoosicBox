//! Telling the time, also that spent asleep.

use std::{
    net::{IpAddr, SocketAddr, UdpSocket},
    time::{Duration, Instant, SystemTime},
};

/// A moment on both clocks: the monotonic one, which stands still on many systems while
/// the computer sleeps, and the wall clock, which doesn't, but can be set.
#[derive(Debug, Clone, Copy)]
pub struct Moment {
    monotonic: Instant,
    wall: SystemTime,
}

impl Moment {
    pub fn now() -> Self {
        Self {
            monotonic: switchy_time::instant_now(),
            wall: switchy_time::now(),
        }
    }

    #[cfg(test)]
    pub fn before(&self, time: Duration) -> Self {
        Self {
            monotonic: self.monotonic,
            wall: self.wall - time,
        }
    }

    /// How long ago this was, sleep included.
    pub fn elapsed(&self) -> Duration {
        Self::now().since(self)
    }

    fn since(&self, earlier: &Self) -> Duration {
        self.monotonic
            .duration_since(earlier.monotonic)
            .max(self.wall.duration_since(earlier.wall).unwrap_or_default())
    }
}

/// How much later than planned a check is when the computer slept in between.
const SLEPT: Duration = Duration::from_secs(5);

/// Notices when the computer slept, or reaches the server another way than before.
#[derive(Debug)]
pub struct Surroundings {
    server: Option<SocketAddr>,
    /// This computer's address on the way to the server, if there is one.
    route: Option<IpAddr>,
    checked: Moment,
}

impl Surroundings {
    pub fn new(server: Option<SocketAddr>) -> Self {
        Self {
            server,
            route: server.and_then(route_to),
            checked: Moment::now(),
        }
    }

    /// The same, but as if the computer had slept for `time` since.
    #[cfg(test)]
    pub fn slept(mut self, time: Duration) -> Self {
        self.checked.wall -= time;
        self
    }

    /// The same, but on the way to `server`.
    #[cfg(test)]
    pub const fn with_server(mut self, server: SocketAddr) -> Self {
        self.server = Some(server);
        self
    }

    /// Whether something changed since the last check, which was meant to be
    /// `interval` ago.
    pub fn changed(&mut self, interval: Duration) -> bool {
        let now = Moment::now();
        let slept = now.since(&self.checked) > interval + SLEPT;
        self.checked = now;

        let route = self.server.and_then(route_to);
        let moved = route != self.route;
        self.route = route;

        slept || moved
    }
}

/// The address this computer would send to `server` from. This sends nothing.
fn route_to(server: SocketAddr) -> Option<IpAddr> {
    let any: SocketAddr = if server.is_ipv4() {
        ([0; 4], 0).into()
    } else {
        ([0_u16; 8], 0).into()
    };
    let socket = UdpSocket::bind(any).ok()?;
    socket.connect(server).ok()?;
    Some(socket.local_addr().ok()?.ip())
}

#[cfg(test)]
mod tests {
    use super::*;

    const INTERVAL: Duration = Duration::from_secs(1);

    #[test_log::test]
    fn sleep_and_another_network_are_noticed_once() {
        let server = Some(SocketAddr::from(([127, 0, 0, 1], 80)));
        let mut surroundings = Surroundings::new(server);
        assert_eq!(surroundings.route, Some([127, 0, 0, 1].into()));
        assert!(!surroundings.changed(INTERVAL));

        // The monotonic clock stood still
        surroundings.checked.wall -= Duration::from_mins(1);
        assert!(surroundings.changed(INTERVAL));
        assert!(!surroundings.changed(INTERVAL));

        surroundings.route = Some([192, 168, 1, 2].into());
        assert!(surroundings.changed(INTERVAL));
        assert!(!surroundings.changed(INTERVAL));
    }
}
