//! Windows named pipes.

use std::{
    io, mem,
    pin::Pin,
    task::{Context, Poll},
};

use switchy_async::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::windows::named_pipe::{ClientOptions, NamedPipeClient, NamedPipeServer, ServerOptions},
    sync::Mutex,
};

use crate::{Name, unsupported};

/// A client connected to the waiting instance, and closed its end again.
const ERROR_NO_DATA: i32 = 232;

/// A claimed pipe name, accepting connections.
#[derive(Debug)]
pub struct Listener {
    name: String,
    /// The instance waiting for a client: always one, so the name stays claimed.
    waiting: Mutex<NamedPipeServer>,
}

fn instance(name: &str, first: bool) -> io::Result<NamedPipeServer> {
    ServerOptions::new()
        .first_pipe_instance(first)
        .reject_remote_clients(true)
        .create(name)
}

impl Listener {
    /// Claims `name`, which is free again once the listener and every connection it accepted
    /// are dropped.
    ///
    /// # Errors
    ///
    /// * If the name is claimed ([`io::ErrorKind::PermissionDenied`]) or cannot be created
    /// * If `name` is a path
    pub fn bind(name: &Name) -> io::Result<Self> {
        match name {
            Name::Pipe(name) => Ok(Self {
                waiting: Mutex::new(instance(name, true)?),
                name: name.clone(),
            }),
            Name::Path(_) => Err(unsupported(name)),
        }
    }

    /// Waits for a connection.
    ///
    /// # Errors
    ///
    /// * The operating system's error
    pub async fn accept(&self) -> io::Result<Stream> {
        let mut waiting = self.waiting.lock().await;
        while let Err(error) = waiting.connect().await {
            if error.raw_os_error() != Some(ERROR_NO_DATA) {
                return Err(error);
            }
            // The client left already: free its instance for the next one.
            waiting.disconnect()?;
        }
        let next = instance(&self.name, false)?;
        Ok(Stream(End::Server(mem::replace(&mut *waiting, next))))
    }
}

/// A connection.
#[derive(Debug)]
pub struct Stream(End);

#[derive(Debug)]
enum End {
    Server(NamedPipeServer),
    Client(NamedPipeClient),
}

impl Stream {
    /// Connects to the listener that claimed `name`.
    ///
    /// # Errors
    ///
    /// * If nothing claimed the name ([`io::ErrorKind::NotFound`]), or another client has the
    ///   waiting instance (`ERROR_PIPE_BUSY`, raw os error 231)
    /// * If `name` is a path
    pub async fn connect(name: &Name) -> io::Result<Self> {
        std::future::poll_fn(|_| {
            Poll::Ready(match name {
                Name::Pipe(name) => ClientOptions::new()
                    .open(name)
                    .map(|client| Self(End::Client(client))),
                Name::Path(_) => Err(unsupported(name)),
            })
        })
        .await
    }

    /// The user the peer runs as.
    ///
    /// # Errors
    ///
    /// * Always: Windows has no user ids (a pipe's access list says who may open it)
    pub fn peer_uid(&self) -> io::Result<u32> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "named pipes have no peer user id",
        ))
    }
}

impl AsyncRead for Stream {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match &mut self.0 {
            End::Server(pipe) => Pin::new(pipe).poll_read(cx, buf),
            End::Client(pipe) => Pin::new(pipe).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for Stream {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match &mut self.0 {
            End::Server(pipe) => Pin::new(pipe).poll_write(cx, buf),
            End::Client(pipe) => Pin::new(pipe).poll_write(cx, buf),
        }
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match &mut self.0 {
            End::Server(pipe) => Pin::new(pipe).poll_flush(cx),
            End::Client(pipe) => Pin::new(pipe).poll_flush(cx),
        }
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match &mut self.0 {
            End::Server(pipe) => Pin::new(pipe).poll_shutdown(cx),
            End::Client(pipe) => Pin::new(pipe).poll_shutdown(cx),
        }
    }
}
