//! Addresses to connect or bind to, resolved off the runtime's threads when DNS is involved.

use std::{
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6},
};

mod sealed {
    use std::{io, net::SocketAddr};

    /// What a [`super::ToSocketAddrs`] resolves to.
    pub enum Resolution {
        /// Known addresses, no lookup needed.
        Ready(Vec<SocketAddr>),
        /// A host name to look up with `std` on a blocking thread.
        Lookup(String),
        /// The input was invalid.
        Error(io::Error),
    }

    pub trait Sealed {
        fn resolution(&self) -> Resolution;
    }
}

use sealed::{Resolution, Sealed};

/// Values that resolve to socket addresses (as `tokio::net::ToSocketAddrs`).
pub trait ToSocketAddrs: Sealed {}

macro_rules! ready_addr {
    ($($ty:ty),*) => {$(
        impl Sealed for $ty {
            fn resolution(&self) -> Resolution {
                Resolution::Ready(vec![SocketAddr::from(*self)])
            }
        }
        impl ToSocketAddrs for $ty {}
    )*};
}

ready_addr!(
    SocketAddr,
    SocketAddrV4,
    SocketAddrV6,
    (IpAddr, u16),
    (Ipv4Addr, u16),
    (Ipv6Addr, u16)
);

impl Sealed for &[SocketAddr] {
    fn resolution(&self) -> Resolution {
        Resolution::Ready(self.to_vec())
    }
}
impl ToSocketAddrs for &[SocketAddr] {}

impl Sealed for str {
    fn resolution(&self) -> Resolution {
        self.parse::<SocketAddr>().map_or_else(
            |_| Resolution::Lookup(self.to_owned()),
            |addr| Resolution::Ready(vec![addr]),
        )
    }
}
impl ToSocketAddrs for str {}

impl Sealed for String {
    fn resolution(&self) -> Resolution {
        self.as_str().resolution()
    }
}
impl ToSocketAddrs for String {}

impl Sealed for (&str, u16) {
    fn resolution(&self) -> Resolution {
        let (host, port) = *self;
        host.parse::<IpAddr>().map_or_else(
            |_| Resolution::Lookup(format!("{host}:{port}")),
            |ip| Resolution::Ready(vec![SocketAddr::new(ip, port)]),
        )
    }
}
impl ToSocketAddrs for (&str, u16) {}

impl Sealed for (String, u16) {
    fn resolution(&self) -> Resolution {
        (self.0.as_str(), self.1).resolution()
    }
}
impl ToSocketAddrs for (String, u16) {}

impl<T: Sealed + ?Sized> Sealed for &T {
    fn resolution(&self) -> Resolution {
        (**self).resolution()
    }
}
impl<T: ToSocketAddrs + ?Sized> ToSocketAddrs for &T {}

/// Resolves `addr`, looking host names up on the blocking pool.
pub async fn resolve<A: ToSocketAddrs>(addr: A) -> io::Result<Vec<SocketAddr>> {
    match addr.resolution() {
        Resolution::Ready(addrs) => Ok(addrs),
        Resolution::Error(e) => Err(e),
        Resolution::Lookup(host) => crate::native::task::spawn_blocking(move || {
            std::net::ToSocketAddrs::to_socket_addrs(&host).map(Iterator::collect)
        })
        .await
        .map_err(io::Error::from)?,
    }
}

/// Looks `host` up, returning its socket addresses.
///
/// # Errors
///
/// * The resolution error
pub async fn lookup_host<A: ToSocketAddrs>(
    host: A,
) -> io::Result<impl Iterator<Item = SocketAddr>> {
    Ok(resolve(host).await?.into_iter())
}
