//! The simulator's HTTP client: the [`native`](crate::native) client over the simulation
//! run's sockets.
//!
//! Requests reach the run's hosts by name, through its network and its faults, and are
//! answered by whatever listens there (such as [`crate::server`]). One nobody answers
//! fails, as it does outside: there is no answer by default. `https` is carried in the clear
//! (see [`crate::native`]).
//!
//! This module is only available when the `simulator` feature is enabled.
//!
//! # Usage
//!
//! Use the exported types from the parent crate (`switchy_http::Client`, etc.) rather than
//! accessing this module directly. The parent crate automatically selects the appropriate
//! backend based on enabled features.

use std::{collections::BTreeMap, marker::PhantomData, time::Duration};

use async_trait::async_trait;
use bytes::Bytes;
use switchy_http_wire::Url;

use crate::{
    Error, GenericClient, GenericClientBuilder, GenericRequestBuilder, GenericResponse, Method,
    StatusCode, native,
};

/// Simulator HTTP client.
pub struct Client(native::Client);

impl Client {
    /// Create a new simulator HTTP client.
    ///
    /// # Panics
    ///
    /// * Never: a simulated client needs nothing from the system
    #[must_use]
    pub fn new() -> Self {
        Self(native::Client::new().expect("a client without TLS"))
    }
}

impl Default for Client {
    fn default() -> Self {
        Self::new()
    }
}

impl GenericClient<crate::SimulatorRequestBuilder> for Client {
    fn request(&self, method: Method, url: &str) -> crate::SimulatorRequestBuilder {
        crate::RequestBuilderWrapper(
            RequestBuilder {
                client: self.0.clone(),
                method,
                url: Url::parse(url).map_err(native::Error::Url),
                headers: vec![],
                body: Bytes::new(),
                timeout: None,
            },
            PhantomData,
        )
    }
}

/// Builder for constructing a simulator HTTP client.
///
/// Options left unset keep the other backends' defaults (no timeouts, no `User-Agent`).
#[derive(Debug, Default)]
pub struct ClientBuilder {
    timeout: Option<Duration>,
    connect_timeout: Option<Duration>,
    user_agent: Option<String>,
}

impl crate::SimulatorClientBuilder {
    /// Create a new client builder for the simulator HTTP client.
    #[must_use]
    pub const fn new() -> Self {
        Self(
            ClientBuilder {
                timeout: None,
                connect_timeout: None,
                user_agent: None,
            },
            PhantomData,
            PhantomData,
        )
    }
}

impl GenericClientBuilder<crate::SimulatorRequestBuilder, crate::SimulatorClient>
    for ClientBuilder
{
    fn timeout(&mut self, timeout: Duration) {
        self.timeout = Some(timeout);
    }

    fn connect_timeout(&mut self, timeout: Duration) {
        self.connect_timeout = Some(timeout);
    }

    fn user_agent(&mut self, user_agent: &str) {
        self.user_agent = Some(user_agent.to_owned());
    }

    /// Simulated connections don't use TLS, so there is nothing to trust.
    fn root_certificates(&mut self, _pem: &[u8]) {}

    fn build(self) -> Result<crate::SimulatorClient, Error> {
        let mut builder = native::Client::builder();
        if let Some(timeout) = self.timeout {
            builder = builder.timeout(timeout);
        }
        if let Some(timeout) = self.connect_timeout {
            builder = builder.connect_timeout(timeout);
        }
        if let Some(user_agent) = self.user_agent {
            builder = builder.user_agent(&user_agent);
        }
        Ok(crate::ClientWrapper(Client(builder.build()?), PhantomData))
    }
}

/// Request builder for the simulator HTTP client.
pub struct RequestBuilder {
    client: native::Client,
    method: Method,
    url: Result<Url, native::Error>,
    headers: Vec<(String, String)>,
    body: Bytes,
    timeout: Option<Duration>,
}

#[async_trait]
impl GenericRequestBuilder<crate::SimulatorResponse> for RequestBuilder {
    fn header(&mut self, name: &str, value: &str) {
        self.headers.push((name.to_owned(), value.to_owned()));
    }

    fn query_param(&mut self, name: &str, value: &str) {
        if let Ok(url) = &mut self.url {
            url.append_query_pair(name, value);
        }
    }

    fn query_param_opt(&mut self, name: &str, value: Option<&str>) {
        if let Some(value) = value {
            self.query_param(name, value);
        }
    }

    fn query_params(&mut self, params: &[(&str, &str)]) {
        for (name, value) in params {
            self.query_param(name, value);
        }
    }

    fn body(&mut self, body: Bytes) {
        self.body = body;
    }

    fn timeout(&mut self, timeout: Duration) {
        self.timeout = Some(timeout);
    }

    async fn send(&mut self) -> Result<crate::SimulatorResponse, Error> {
        // Sent once: the wrapper is consumed by sending.
        let url = std::mem::replace(
            &mut self.url,
            Err(native::Error::Refused("the request was sent already")),
        )?;
        let mut request = self
            .client
            .request_to(self.method.as_ref(), url)
            .body(std::mem::take(&mut self.body));
        for (name, value) in self.headers.drain(..) {
            request = request.header(&name, &value);
        }
        if let Some(timeout) = self.timeout {
            request = request.timeout(timeout);
        }
        let response = request.send().await?;
        let status = StatusCode::try_from_u16(response.status()).map_err(|_| Error::Decode)?;
        Ok(crate::ResponseWrapper(Response {
            status,
            headers: None,
            inner: Some(response),
        }))
    }
}

/// HTTP response from the simulator client.
pub struct Response {
    status: StatusCode,
    headers: Option<BTreeMap<String, String>>,
    /// None once the body was taken.
    inner: Option<native::Response>,
}

impl Response {
    fn take_body(&mut self) -> Result<native::Response, Error> {
        self.inner
            .take()
            .ok_or(Error::Native(native::Error::Refused(
                "the body was read already",
            )))
    }
}

#[async_trait]
impl GenericResponse for Response {
    fn status(&self) -> StatusCode {
        self.status
    }

    fn headers(&mut self) -> &BTreeMap<String, String> {
        let inner = &self.inner;
        self.headers.get_or_insert_with(|| {
            inner
                .iter()
                .flat_map(|response| response.headers().iter())
                .filter_map(|(name, value)| {
                    let value = std::str::from_utf8(value).ok()?;
                    Some((name.to_ascii_lowercase(), value.to_owned()))
                })
                .collect()
        })
    }

    fn header_values(&mut self, name: &str) -> Vec<String> {
        self.inner
            .iter()
            .flat_map(|response| response.headers().get_all(name))
            .filter_map(|value| std::str::from_utf8(value).ok())
            .map(ToOwned::to_owned)
            .collect()
    }

    async fn text(&mut self) -> Result<String, Error> {
        let bytes = self.bytes().await?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }

    async fn bytes(&mut self) -> Result<Bytes, Error> {
        let mut response = self.take_body()?;
        let mut body = vec![];
        while let Some(chunk) = response.chunk().await? {
            body.extend_from_slice(&chunk);
        }
        Ok(body.into())
    }

    #[cfg(feature = "stream")]
    fn bytes_stream(
        &mut self,
    ) -> std::pin::Pin<Box<dyn futures_core::Stream<Item = Result<Bytes, Error>> + Send>> {
        let response = match self.take_body() {
            Ok(response) => response,
            Err(error) => return Box::pin(futures_util::stream::iter([Err(error)])),
        };
        Box::pin(futures_util::stream::try_unfold(
            response,
            |mut response| async move {
                let chunk = response.chunk().await?;
                Ok(chunk.map(|chunk| (Bytes::from(chunk), response)))
            },
        ))
    }
}
