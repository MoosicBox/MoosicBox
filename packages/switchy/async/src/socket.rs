//! Options of sockets that neither `std` nor Tokio can set.

#[cfg(all(feature = "net", any(unix, windows)))]
use std::io;
use std::time::Duration;

/// How the operating system finds out that the peer of a silent connection is gone.
///
/// It asks after `idle` without anything from the peer, then every `interval`. After `count`
/// questions in a row without an answer the connection fails. So a dead peer is noticed after
/// about `idle + interval * count`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Keepalive {
    /// The silence before the first question.
    pub idle: Duration,
    /// The time between the questions.
    pub interval: Duration,
    /// The questions in a row without an answer. (Windows before version 1703 has a fixed
    /// number, 10.)
    pub count: u32,
}

/// Sets how the operating system asks whether the peer of `stream` is still there. `None` stops
/// that.
///
/// # Errors
///
/// * If the operating system refuses the option
#[cfg(all(feature = "net", unix))]
pub fn set_keepalive(
    stream: &impl std::os::fd::AsFd,
    keepalive: Option<Keepalive>,
) -> io::Result<()> {
    apply(&socket2::SockRef::from(stream), keepalive)
}

/// Sets how the operating system asks whether the peer of `stream` is still there. `None` stops
/// that.
///
/// # Errors
///
/// * If the operating system refuses the option
#[cfg(all(feature = "net", windows))]
pub fn set_keepalive(
    stream: &impl std::os::windows::io::AsSocket,
    keepalive: Option<Keepalive>,
) -> io::Result<()> {
    apply(&socket2::SockRef::from(stream), keepalive)
}

#[cfg(all(feature = "net", any(unix, windows)))]
fn apply(socket: &socket2::Socket, keepalive: Option<Keepalive>) -> io::Result<()> {
    let Some(keepalive) = keepalive else {
        return socket.set_keepalive(false);
    };
    let asked = socket2::TcpKeepalive::new().with_time(keepalive.idle);
    // (OpenBSD, for one, has the system's settings for these only.)
    #[cfg(any(
        target_os = "android",
        target_os = "dragonfly",
        target_os = "freebsd",
        target_os = "illumos",
        target_os = "linux",
        target_os = "netbsd",
        target_vendor = "apple",
        windows
    ))]
    let asked = {
        let every = asked.with_interval(keepalive.interval);
        let counted = every.clone().with_retries(keepalive.count);
        // Windows before version 1703 cannot count.
        if !cfg!(windows) || socket.set_tcp_keepalive(&counted).is_ok() {
            counted
        } else {
            every
        }
    };
    socket.set_tcp_keepalive(&asked)
}

#[cfg(all(
    test,
    feature = "net",
    any(target_os = "linux", target_os = "macos", windows)
))]
mod tests {
    use std::{
        net::{TcpListener, TcpStream},
        time::Duration,
    };

    use super::{Keepalive, set_keepalive};

    #[test]
    fn the_system_takes_every_value() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let stream = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let socket = socket2::SockRef::from(&stream);
        assert!(!socket.keepalive().unwrap());
        let keepalive = Keepalive {
            idle: Duration::from_secs(60),
            interval: Duration::from_secs(15),
            count: 4,
        };
        set_keepalive(&stream, Some(keepalive)).unwrap();
        assert!(socket.keepalive().unwrap());
        // (socket2 cannot read these two on Windows.)
        #[cfg(not(windows))]
        {
            assert_eq!(socket.tcp_keepalive_time().unwrap(), keepalive.idle);
            assert_eq!(socket.tcp_keepalive_interval().unwrap(), keepalive.interval);
        }
        assert_eq!(socket.tcp_keepalive_retries().unwrap(), keepalive.count);
        set_keepalive(&stream, None).unwrap();
        assert!(!socket.keepalive().unwrap());
    }
}
