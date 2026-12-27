//! The client's HTTP cache (RFC 9111, feature `cache`), on `switchy_http_cache`: fresh
//! responses are served from storage, stale ones revalidated with conditional requests,
//! complete responses stored as their bodies are read, and unsafe requests invalidate.
//! Times come from `switchy_time`, so the cache follows the simulator's clock.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::SystemTime;

use crate::net::rt::time::Instant;
use switchy_http_cache::{HttpCache, Lookup, Storage};
use switchy_http_wire::{Headers, Url};

use super::{AddressRule, Body, Client, Error, Head, Response, within};

/// A cache a client keeps responses in, which several clients may share.
pub type SharedCache = Arc<Mutex<HttpCache<BoxedStorage>>>;

/// Any [`Storage`], boxed, so clients need not name the storage type.
pub struct BoxedStorage(Box<dyn Storage + Send>);

impl BoxedStorage {
    /// Box `storage`.
    #[must_use]
    pub fn new(storage: impl Storage + Send + 'static) -> Self {
        Self(Box::new(storage))
    }
}

impl std::fmt::Debug for BoxedStorage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("BoxedStorage")
    }
}

impl Storage for BoxedStorage {
    fn get(&mut self, url: &str) -> Vec<switchy_http_cache::Entry> {
        self.0.get(url)
    }

    fn put(&mut self, entry: switchy_http_cache::Entry) {
        self.0.put(entry);
    }

    fn remove(&mut self, url: &str) {
        self.0.remove(url);
    }

    fn clear(&mut self) {
        self.0.clear();
    }
}

/// The largest body kept in the cache; larger responses pass through uncached.
const MAX_ENTRY: usize = 16 << 20;

/// A response whose body is being collected for the cache.
#[derive(Debug)]
pub struct Fill {
    request: switchy_http_cache::Request,
    pub response: switchy_http_cache::Response,
    body: Vec<u8>,
    request_time: SystemTime,
    response_time: SystemTime,
}

fn lock(cache: &SharedCache) -> MutexGuard<'_, HttpCache<BoxedStorage>> {
    cache.lock().unwrap_or_else(PoisonError::into_inner)
}

fn safe(method: &str) -> bool {
    matches!(method, "GET" | "HEAD" | "OPTIONS" | "TRACE")
}

impl Client {
    /// Send one request through the cache (or straight to the network without one).
    pub(super) async fn fetch(
        &self,
        method: &str,
        url: &Url,
        headers: &Headers,
        body: Option<&[u8]>,
        deadline: Option<Instant>,
        addresses: Option<&AddressRule>,
    ) -> Result<Response, Error> {
        let network = |headers: Headers| async move {
            within(
                deadline,
                self.exchange(method, url, &headers, body, deadline, addresses),
            )
            .await?
        };
        let Some(cache) = &self.inner.cache else {
            return network(headers.clone()).await;
        };
        let request = switchy_http_cache::Request {
            method: method.to_owned(),
            url: url.to_string(),
            headers: headers.clone(),
        };
        let now = switchy_time::now();
        let lookup = lock(cache).lookup(&request, now);
        match lookup {
            Lookup::Fresh(entry) | Lookup::StaleWhileRevalidate(entry, _) => {
                return Ok(self.cached(&entry, now, deadline));
            }
            Lookup::Miss {
                only_if_cached: true,
            } => {
                // RFC 9111 section 5.2.1.7: nothing stored may answer, so 504.
                let mut head = Head::new(504);
                let _ = head.headers.append("Content-Length", "0");
                return Ok(self.memory_response(head, Vec::new(), deadline));
            }
            Lookup::Revalidate(entry, fields) => {
                let mut conditional = headers.clone();
                for (name, value) in fields.iter() {
                    conditional.remove(name);
                    conditional.append(name, value).map_err(Error::Protocol)?;
                }
                let request_time = switchy_time::now();
                let response = network(conditional).await?;
                let response_time = switchy_time::now();
                if response.head.status != 304 {
                    return Ok(self.filling(response, request, request_time, response_time));
                }
                let not_modified = switchy_http_cache::Response {
                    status: 304,
                    headers: response.head.headers.clone(),
                };
                response.discard().await;
                let freshened = lock(cache).revalidated(
                    &request,
                    entry,
                    &not_modified,
                    request_time,
                    response_time,
                );
                if let Some(entry) = freshened {
                    return Ok(self.cached(&entry, response_time, deadline));
                }
                // The 304 did not validate what was stored: ask again unconditionally.
            }
            Lookup::Miss { .. } => {}
        }
        let request_time = switchy_time::now();
        let response = network(headers.clone()).await?;
        let response_time = switchy_time::now();
        if !safe(method) && response.head.status < 400 {
            let as_response = switchy_http_cache::Response {
                status: response.head.status,
                headers: response.head.headers.clone(),
            };
            lock(cache).invalidate(
                &request,
                &as_response,
                |value| url.join(value).ok().map(|url| url.to_string()),
                |a, b| {
                    let origin = |text: &str| {
                        Url::parse(text)
                            .ok()
                            .map(|url| (url.scheme(), url.host_str(), url.port_or_default()))
                    };
                    origin(a).is_some_and(|a| Some(a) == origin(b))
                },
            );
        }
        Ok(self.filling(response, request, request_time, response_time))
    }

    /// Mark `response` to be stored once its body has been read, if it may be.
    fn filling(
        &self,
        mut response: Response,
        request: switchy_http_cache::Request,
        request_time: SystemTime,
        response_time: SystemTime,
    ) -> Response {
        let Some(cache) = &self.inner.cache else {
            return response;
        };
        let candidate = switchy_http_cache::Response {
            status: response.head.status,
            headers: response.head.headers.clone(),
        };
        let storable = request.method == "GET"
            && switchy_http_cache::policy::is_storable(lock(cache).policy(), &request, &candidate);
        if storable {
            response.cache_fill = Some(Box::new(Fill {
                request,
                response: candidate,
                body: Vec::new(),
                request_time,
                response_time,
            }));
        }
        response
    }

    /// A response for a stored entry, with its `Age`.
    fn cached(
        &self,
        entry: &switchy_http_cache::Entry,
        now: SystemTime,
        deadline: Option<Instant>,
    ) -> Response {
        let mut head = Head::new(entry.status);
        head.headers = entry.headers.clone();
        head.headers.remove("age");
        let _ = head
            .headers
            .append("Age", entry.age_seconds(now).to_string());
        self.memory_response(head, entry.body.clone(), deadline)
    }

    fn memory_response(&self, head: Head, body: Vec<u8>, deadline: Option<Instant>) -> Response {
        Response {
            head,
            body: Body::Memory(Some(body)),
            deadline,
            remote: None,
            client: self.clone(),
            #[cfg(any(
                feature = "gzip",
                feature = "deflate",
                feature = "brotli",
                feature = "zstd"
            ))]
            decoding: None,
            cache_fill: None,
        }
    }
}

impl Response {
    /// Collect `chunk` (the next decoded piece, `None` at the end) for the cache, and
    /// store the response once the body is complete.
    pub(super) fn fill_cache(&mut self, chunk: Option<&[u8]>) {
        let Some(fill) = &mut self.cache_fill else {
            return;
        };
        match chunk {
            Some(chunk) if fill.body.len() + chunk.len() > MAX_ENTRY => self.cache_fill = None,
            Some(chunk) => fill.body.extend_from_slice(chunk),
            None => {
                let Some(fill) = self.cache_fill.take() else {
                    return;
                };
                if let Some(cache) = &self.client.inner.cache {
                    lock(cache).store(
                        &fill.request,
                        &fill.response,
                        fill.body,
                        fill.request_time,
                        fill.response_time,
                    );
                }
            }
        }
    }
}
