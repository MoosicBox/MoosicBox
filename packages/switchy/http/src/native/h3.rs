//! The client's HTTP/3: when it is used, and requests over it.

use std::{
    future::{Future as _, poll_fn},
    net::SocketAddr,
    pin::pin,
    sync::{Arc, MutexGuard, PoisonError, Weak},
    task::{Poll, Waker},
};

use switchy_http_wire::{Response as Head, Scheme, Url};

use super::{
    AddressRule, Body, Client, Connected, Error, Exchange, Host, Http3Server, Inner, Response,
    Slot, Unanswered, idempotent,
};
use crate::alternatives::Alternatives;
use crate::h3_client::{Failure, H3Connection};
use crate::net::{self, ConnectError, rt::time::Instant};

/// Ends a host's `moving` state, however the attempt ends.
struct Moving {
    inner: Weak<Inner>,
    key: String,
}

impl Drop for Moving {
    fn drop(&mut self) {
        if let Some(inner) = self.inner.upgrade()
            && let Some(host) = inner.lock_pool().hosts.get_mut(&self.key)
        {
            host.moving = false;
            host.waiters.drain(..).for_each(Waker::wake);
        }
    }
}

impl Inner {
    fn alternatives(&self) -> MutexGuard<'_, Alternatives> {
        self.alternatives
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// For a simulated client given no configuration, one that names the protocol, which is
    /// all that a simulation uses of it.
    fn h3_tls(&self) -> Result<Arc<rustls::ClientConfig>, Error> {
        if let Some(tls) = &self.tls {
            return Ok(Arc::clone(&tls.h3));
        }
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let mut config = rustls::ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])
            .map_err(Error::Tls)?
            .with_root_certificates(rustls::RootCertStore::empty())
            .with_no_client_auth();
        config.alpn_protocols = vec![b"h3".to_vec()];
        Ok(Arc::new(config))
    }
}

impl Client {
    /// The port at which HTTP/3 is worth trying for `key`, unless that is being done.
    pub(super) fn h3_port(&self, key: &str, url: &Url, proxy: Option<&Url>) -> Option<u16> {
        if !self.inner.http3 || proxy.is_some() || url.scheme() != Scheme::Https {
            return None;
        }
        let is_moving = |host: &Host| host.moving;
        if self.inner.lock_pool().hosts.get(key).is_some_and(is_moving) {
            return None;
        }
        self.inner
            .alternatives()
            .port(&url.authority(), Instant::now())
    }

    /// Remember whether the server of `url` says that it speaks HTTP/3.
    pub(super) fn learn_alternatives(&self, url: &Url, response: &Response) {
        // (Who answers over anything else might not be the server.)
        if !self.inner.http3 || url.scheme() != Scheme::Https {
            return;
        }
        let values: Vec<_> = (response.head.headers.get_all("alt-svc"))
            .filter_map(|value| std::str::from_utf8(value).ok())
            .collect();
        let authority = url.authority();
        let mut alternatives = self.inner.alternatives();
        if !values.is_empty() {
            let value = values.join(",");
            alternatives.learn(&authority, &url.host_str(), &value, Instant::now());
        }
        alternatives.answered(&authority, response.remote.map(|remote| remote.ip()));
    }

    /// The servers known to speak HTTP/3, to give another client
    /// ([`Self::restore_http3_servers`]): a server is only asked over HTTP/3 once it said, over
    /// an older version, that it speaks it. They tell where this client was.
    #[must_use]
    pub fn http3_servers(&self) -> Vec<Http3Server> {
        self.inner.alternatives().servers(Instant::now())
    }

    /// A number that is another one once [`Self::http3_servers`] changed by more than the time
    /// that passed.
    #[must_use]
    pub fn http3_changes(&self) -> u64 {
        self.inner.alternatives().changes()
    }

    /// Use HTTP/3 with `servers`, which another client knew, from the first request on. Their
    /// times count from now.
    pub fn restore_http3_servers(&self, servers: Vec<Http3Server>) {
        (self.inner.alternatives()).restore(servers, Instant::now());
    }

    async fn connect_h3(
        &self,
        url: &Url,
        port: u16,
        addresses: Option<&AddressRule>,
    ) -> Result<(H3Connection, SocketAddr), Error> {
        let host = url.host_str();
        let is_allowed = |address| addresses.is_none_or(|rule| (rule.0)(address));
        let mut found =
            net::lookup(&host, port, is_allowed)
                .await
                .map_err(|error| match error {
                    ConnectError::Address(address) => Error::Address(address),
                    ConnectError::Io(error) => Error::Connect(error),
                })?;
        // Where the server answered over TCP it is most likely to answer now.
        let known = self.inner.alternatives().address(&url.authority());
        if let Some(known) = known {
            found.sort_by_key(|address| {
                (address.ip() != known, address.is_ipv4() != known.is_ipv4())
            });
        }
        // (More would only have their turn long after HTTP/2.)
        found.truncate(2);
        H3Connection::connect(&found, &host, self.inner.h3_tls()?).await
    }

    /// Connect over HTTP/3 at `port`, and remember whether that works.
    async fn try_h3(
        &self,
        url: &Url,
        port: u16,
        addresses: Option<&AddressRule>,
    ) -> Option<(H3Connection, SocketAddr)> {
        let result = self.connect_h3(url, port, addresses).await;
        let mut alternatives = self.inner.alternatives();
        match &result {
            Ok(_) => alternatives.works(&url.authority()),
            // (This says something about the request, not about the server.)
            Err(Error::Address(_)) => {}
            Err(_) => alternatives.failed(&url.authority(), Instant::now()),
        }
        drop(alternatives);
        result.ok()
    }

    /// Connect over HTTP/3 beside the connections there are to `key`, for the requests to come:
    /// none waits for it.
    pub(super) fn move_to_h3(
        &self,
        key: &str,
        url: &Url,
        port: u16,
        addresses: Option<&AddressRule>,
    ) {
        let mut pool = self.inner.lock_pool();
        let Some(host) = pool.hosts.get_mut(key) else {
            return;
        };
        // (One that is there may only be used for other requests than this one.)
        let max = self.inner.pool_config.max_connections_per_host.max(1);
        if host.moving || host.probing || host.h3.is_some() || host.open >= max {
            return;
        }
        host.moving = true;
        host.open += 1;
        drop(pool);
        let moving = Moving {
            inner: Arc::downgrade(&self.inner),
            key: key.to_owned(),
        };
        let slot = Slot {
            inner: Arc::downgrade(&self.inner),
            key: key.to_owned(),
            remote: None,
        };
        let (client, url, addresses) = (self.clone(), url.clone(), addresses.cloned());
        drop(net::rt::task::spawn(async move {
            if let Some((connection, remote)) = client.try_h3(&url, port, addresses.as_ref()).await
            {
                client.share(&moving.key, Connected::H3(connection, remote), slot, false);
            }
            drop(moving);
        }));
    }

    /// Connect over HTTP/3 at `port`, and over TCP if that takes long or fails.
    pub(super) async fn race(
        &self,
        url: &Url,
        port: u16,
        offer_h2: bool,
        addresses: Option<&AddressRule>,
    ) -> Result<Connected, Error> {
        // A task, for whether it works is worth knowing even if it is not used.
        let quic = net::rt::task::spawn({
            let (client, url, addresses) = (self.clone(), url.clone(), addresses.cloned());
            async move { client.try_h3(&url, port, addresses.as_ref()).await }
        });
        let mut quic = pin!(quic);
        let head_start = self.inner.alternatives().head_start();
        let early = net::rt::time::timeout(head_start, quic.as_mut()).await;
        let mut has_failed = match early {
            Ok(Ok(Some((connection, remote)))) => return Ok(Connected::H3(connection, remote)),
            Ok(_) => true,
            Err(_) => false,
        };
        let mut tcp = pin!(self.connect(url, None, offer_h2, addresses));
        let mut error = None;
        poll_fn(|cx| {
            if !has_failed && let Poll::Ready(result) = quic.as_mut().poll(cx) {
                if let Ok(Some((connection, remote))) = result {
                    return Poll::Ready(Ok(Connected::H3(connection, remote)));
                }
                has_failed = true;
            }
            if error.is_none()
                && let Poll::Ready(result) = tcp.as_mut().poll(cx)
            {
                match result {
                    Ok((transport, h2, remote)) => {
                        return Poll::Ready(Ok(Connected::Tcp(transport, h2, remote)));
                    }
                    Err(failed) => error = Some(failed),
                }
            }
            if has_failed && let Some(error) = error.take() {
                return Poll::Ready(Err(error));
            }
            Poll::Pending
        })
        .await
    }

    pub(super) async fn h3_exchange(
        &self,
        connection: &H3Connection,
        remote: SocketAddr,
        request: &Exchange<'_>,
    ) -> Result<Response, Unanswered> {
        let Exchange {
            method,
            body,
            deadline,
            ..
        } = *request;
        let fields = self.request_fields(request).map_err(|error| Unanswered {
            error,
            may_retry: false,
        })?;
        let sent = connection.send(&fields, body, method == "HEAD").await;
        if sent.is_err() && connection.is_cut_off() {
            let authority = request.url.authority();
            (self.inner.alternatives()).failed(&authority, Instant::now());
        }
        let (status, headers, stream) = sent.map_err(|failure| Unanswered {
            may_retry: match failure {
                Failure::Refused => true,
                Failure::Lost(_) => idempotent(method),
                Failure::Failed(_) => false,
            },
            error: failure.into(),
        })?;
        let mut head = Head::new(status);
        head.headers = headers;
        let is_empty = method == "HEAD" || status == 204 || status == 304;
        Ok(Response {
            head,
            body: Body::H3((!is_empty).then(|| Box::new(stream))),
            deadline,
            remote: Some(remote),
            client: self.clone(),
            #[cfg(any(
                feature = "gzip",
                feature = "deflate",
                feature = "brotli",
                feature = "zstd"
            ))]
            decoding: None,
            #[cfg(feature = "cache")]
            cache_fill: None,
        })
    }
}
