//! The backend of our own protocol, `switchy_quic_wire`, encrypted or (simulated) not.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Instant;

use switchy_quic_wire::crypto::ClientCrypto;
use switchy_quic_wire::endpoint::{Accept, Endpoint, Random};
#[cfg(feature = "simulator")]
use switchy_quic_wire::plain;
#[cfg(not(feature = "simulator"))]
use switchy_quic_wire::tls;

use crate::EndpointConfig;
use crate::core::{Config, Core, Direction, Event, Id, ReadError, Stats, WriteError};

/// Our own protocol.
pub struct Ours {
    endpoint: Endpoint,
    client: Option<Arc<dyn ClientCrypto>>,
    config: Arc<Config>,
}

fn random() -> Random {
    Arc::new(|bytes| {
        switchy_random::secure_fill_bytes(bytes).expect("the system has random bytes");
    })
}

impl Ours {
    /// With TLS.
    ///
    /// # Errors
    ///
    /// * If a TLS configuration is not fit for QUIC
    #[cfg(not(feature = "simulator"))]
    pub fn new(now: Instant, config: &EndpointConfig) -> Result<Self, String> {
        let random = random();
        let client = config
            .client
            .clone()
            .map(tls::Client::new)
            .transpose()
            .map_err(|error| error.to_string())?;
        let mut secret = [0; 32];
        random(&mut secret);
        let server = config
            .server
            .clone()
            .map(|server| tls::Server::new(server, &secret))
            .transpose()
            .map_err(|error| error.to_string())?;
        let client = client.map(|client| Arc::new(client) as Arc<dyn ClientCrypto>);
        let accept = server.map(|server| Accept::new(Arc::new(server)));
        Ok(Self::start(now, config, random, client, accept))
    }

    /// Without encryption: only the protocols of the TLS configurations are used.
    #[cfg(feature = "simulator")]
    #[must_use]
    pub fn plain(now: Instant, config: &EndpointConfig) -> Self {
        let random = random();
        let client = config.client.as_ref().map(|client| {
            let protocols = client.alpn_protocols.clone();
            Arc::new(plain::Client { protocols }) as Arc<dyn ClientCrypto>
        });
        let mut secret = [0; 8];
        random(&mut secret);
        let accept = config.server.as_ref().map(|server| {
            Accept::new(Arc::new(plain::Server {
                protocols: server.alpn_protocols.clone(),
                secret: u64::from_be_bytes(secret),
            }))
        });
        Self::start(now, config, random, client, accept)
    }

    fn start(
        now: Instant,
        config: &EndpointConfig,
        random: Random,
        client: Option<Arc<dyn ClientCrypto>>,
        accept: Option<Accept>,
    ) -> Self {
        let transport = Arc::new(config.transport.clone());
        let accept = accept.map(|accept| Accept {
            config: transport.clone(),
            max_connections: config.max_connections,
            max_unvalidated: config.max_unvalidated,
            ..accept
        });
        Self {
            endpoint: Endpoint::new(now, random, accept),
            client,
            config: transport,
        }
    }
}

impl Core for Ours {
    fn connect(&mut self, now: Instant, remote: SocketAddr, name: &str) -> Result<Id, String> {
        let client = self.client.as_ref().ok_or(crate::NO_CLIENT)?;
        self.endpoint
            .connect(now, remote, name, client, self.config.clone())
    }

    fn stop_accepting(&mut self) {
        self.endpoint.stop_accepting();
    }

    fn receive(&mut self, now: Instant, from: SocketAddr, datagram: &mut [u8]) {
        self.endpoint.receive(now, from, datagram);
    }

    fn transmit(&mut self, now: Instant, out: &mut Vec<u8>) -> Option<SocketAddr> {
        self.endpoint.transmit(now, out)
    }

    fn timeout(&self) -> Option<Instant> {
        self.endpoint.timeout()
    }

    fn on_timeout(&mut self, now: Instant) {
        self.endpoint.on_timeout(now);
    }

    fn event(&mut self) -> Option<(Id, Event)> {
        self.endpoint.event()
    }

    fn is_empty(&self) -> bool {
        self.endpoint.is_empty()
    }

    fn open(&mut self, id: Id, direction: Direction) -> Option<u64> {
        self.endpoint.open(id, direction)
    }

    fn accept(&mut self, id: Id, direction: Direction) -> Option<u64> {
        self.endpoint.accept_stream(id, direction)
    }

    fn write(&mut self, id: Id, stream: u64, bytes: &[u8]) -> Result<usize, WriteError> {
        self.endpoint.write(id, stream, bytes)
    }

    fn finish(&mut self, id: Id, stream: u64) -> Result<(), WriteError> {
        self.endpoint.finish(id, stream)
    }

    fn reset(&mut self, id: Id, stream: u64, code: u64) -> Result<(), WriteError> {
        self.endpoint.reset(id, stream, code)
    }

    fn read(&mut self, id: Id, stream: u64, out: &mut [u8]) -> Result<usize, ReadError> {
        self.endpoint.read(id, stream, out)
    }

    fn stop(&mut self, id: Id, stream: u64, code: u64) -> Result<(), ReadError> {
        self.endpoint.stop(id, stream, code)
    }

    fn close(&mut self, now: Instant, id: Id, code: u64, reason: &[u8]) {
        self.endpoint.close(now, id, code, reason);
    }

    fn remote(&self, id: Id) -> Option<SocketAddr> {
        self.endpoint.remote(id)
    }

    fn protocol(&self, id: Id) -> Option<Vec<u8>> {
        self.endpoint.protocol(id)
    }

    fn server_name(&self, id: Id) -> Option<String> {
        self.endpoint.server_name(id)
    }

    fn certificates(&self, id: Id) -> Vec<Vec<u8>> {
        self.endpoint.certificates(id)
    }

    fn stats(&mut self, id: Id) -> Option<Stats> {
        self.endpoint.stats(id)
    }
}
