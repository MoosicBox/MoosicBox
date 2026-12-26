//! Records: the length-prefixed (and, after a Noise handshake, encrypted)
//! messages a pipe carries once upgraded.
//!
//! Each record is a big-endian `u16` length followed by that many bytes: a
//! Noise transport message (ciphertext and a 16-byte tag) when the pipe is
//! not encrypted on its own, the plaintext otherwise. Records are numbered
//! per direction, and the number is the Noise nonce, so a dropped, repeated
//! or reordered record fails to decrypt.

use std::io;
use std::pin::Pin;
use std::task::{Context, Poll};
use switchy_thread::sync::{Arc, Mutex, PoisonError};

use snow::StatelessTransportState;
use switchy_async::io::{AsyncRead, AsyncReadExt as _, AsyncWrite, AsyncWriteExt as _, ReadBuf};

use crate::backend::Pipe;

/// The largest record body on the wire (the Noise message limit).
pub const MAX_RECORD: usize = 65_535;

/// The bytes a Noise transport message adds to its plaintext.
pub const TAG_LENGTH: usize = 16;

/// The largest plaintext a record carries, whether or not it is encrypted
/// (so frame sizes do not depend on the pipe).
pub const MAX_PLAINTEXT: usize = MAX_RECORD - TAG_LENGTH;

/// A pipe shared by its two halves. Each poll locks it only for the poll, so
/// the reading and the writing task never wait on each other.
struct Shared(Mutex<Box<dyn Pipe>>);

impl Shared {
    fn with<T>(&self, poll: impl FnOnce(Pin<&mut Box<dyn Pipe>>) -> T) -> T {
        let mut pipe = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        poll(Pin::new(&mut *pipe))
    }
}

/// The reading half of a pipe.
pub struct ReadHalf(Arc<Shared>);

/// The writing half of a pipe.
pub struct WriteHalf(Arc<Shared>);

/// Split `pipe` into halves that can be used from different tasks.
pub fn split(pipe: Box<dyn Pipe>) -> (ReadHalf, WriteHalf) {
    let shared = Arc::new(Shared(Mutex::new(pipe)));
    (ReadHalf(shared.clone()), WriteHalf(shared))
}

impl AsyncRead for ReadHalf {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        self.0.with(|pipe| pipe.poll_read(cx, buf))
    }
}

impl AsyncWrite for WriteHalf {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.0.with(|pipe| pipe.poll_write(cx, buf))
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.0.with(|pipe| pipe.poll_flush(cx))
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.0.with(|pipe| pipe.poll_shutdown(cx))
    }
}

/// The Noise transport state both halves share (it is stateless: each half
/// keeps its own nonce).
pub type Cipher = Arc<StatelessTransportState>;

/// Reads records.
pub struct RecordReader {
    io: ReadHalf,
    cipher: Option<Cipher>,
    nonce: u64,
    body: Vec<u8>,
}

impl RecordReader {
    pub const fn new(io: ReadHalf) -> Self {
        Self {
            io,
            cipher: None,
            nonce: 0,
            body: Vec::new(),
        }
    }

    /// Decrypt every record from now on.
    pub fn encrypt(&mut self, cipher: Cipher) {
        self.cipher = Some(cipher);
        self.nonce = 0;
    }

    /// The next record's plaintext and the bytes it took on the wire, or
    /// `None` at a clean end of the pipe (between records).
    ///
    /// # Errors
    ///
    /// * The pipe failed or ended inside a record
    /// * The record is longer than `max` (refused before its body is read)
    /// * It does not decrypt (tampered, dropped or reordered)
    pub async fn read(&mut self, max: usize) -> io::Result<Option<(Vec<u8>, usize)>> {
        let mut length = [0_u8; 2];
        if self.io.read(&mut length[..1]).await? == 0 {
            return Ok(None);
        }
        self.io.read_exact(&mut length[1..]).await?;
        let length = usize::from(u16::from_be_bytes(length));
        let limit = if self.cipher.is_some() {
            max + TAG_LENGTH
        } else {
            max
        };
        if length > limit {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("record of {length} bytes exceeds the limit of {limit}"),
            ));
        }
        self.body.resize(length, 0);
        self.io.read_exact(&mut self.body).await?;
        let plaintext = match &self.cipher {
            None => self.body.clone(),
            Some(cipher) => {
                if length < TAG_LENGTH {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "record shorter than its tag",
                    ));
                }
                let mut plaintext = vec![0; length - TAG_LENGTH];
                let read = cipher
                    .read_message(self.nonce, &self.body, &mut plaintext)
                    .map_err(|error| {
                        io::Error::new(
                            io::ErrorKind::InvalidData,
                            format!("record failed to decrypt: {error}"),
                        )
                    })?;
                plaintext.truncate(read);
                self.nonce += 1;
                plaintext
            }
        };
        Ok(Some((plaintext, length + 2)))
    }
}

/// Writes records.
pub struct RecordWriter {
    io: WriteHalf,
    cipher: Option<Cipher>,
    nonce: u64,
    wire: Vec<u8>,
}

impl RecordWriter {
    pub const fn new(io: WriteHalf) -> Self {
        Self {
            io,
            cipher: None,
            nonce: 0,
            wire: Vec::new(),
        }
    }

    /// Encrypt every record from now on.
    pub fn encrypt(&mut self, cipher: Cipher) {
        self.cipher = Some(cipher);
        self.nonce = 0;
    }

    /// Write `plaintext` (at most [`MAX_PLAINTEXT`] bytes) as one record,
    /// without flushing. Returns the bytes it took on the wire.
    ///
    /// # Errors
    ///
    /// * The pipe failed
    /// * `plaintext` is too long
    pub async fn write(&mut self, plaintext: &[u8]) -> io::Result<usize> {
        if plaintext.len() > MAX_PLAINTEXT {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("record of {} bytes is too long", plaintext.len()),
            ));
        }
        self.wire.clear();
        match &self.cipher {
            None => {
                self.wire.extend_from_slice(&length_prefix(plaintext.len()));
                self.wire.extend_from_slice(plaintext);
            }
            Some(cipher) => {
                let length = plaintext.len() + TAG_LENGTH;
                self.wire.resize(2 + length, 0);
                self.wire[..2].copy_from_slice(&length_prefix(length));
                cipher
                    .write_message(self.nonce, plaintext, &mut self.wire[2..])
                    .map_err(|error| io::Error::other(format!("encrypting a record: {error}")))?;
                self.nonce += 1;
            }
        }
        self.io.write_all(&self.wire).await?;
        Ok(self.wire.len())
    }

    /// Flush the pipe.
    ///
    /// # Errors
    ///
    /// * The pipe failed
    pub async fn flush(&mut self) -> io::Result<()> {
        self.io.flush().await
    }

    /// Flush and close the pipe's sending direction.
    ///
    /// # Errors
    ///
    /// * The pipe failed
    pub async fn shutdown(&mut self) -> io::Result<()> {
        self.io.shutdown().await
    }

    /// Write raw bytes, outside any record (the handshake's prelude).
    ///
    /// # Errors
    ///
    /// * The pipe failed
    pub async fn write_raw(&mut self, bytes: &[u8]) -> io::Result<()> {
        self.io.write_all(bytes).await?;
        self.io.flush().await
    }
}

impl RecordReader {
    /// Read exactly `bytes.len()` raw bytes, outside any record.
    ///
    /// # Errors
    ///
    /// * The pipe failed or ended first
    pub async fn read_raw(&mut self, bytes: &mut [u8]) -> io::Result<()> {
        self.io.read_exact(bytes).await.map(|_| ())
    }
}

fn length_prefix(length: usize) -> [u8; 2] {
    u16::try_from(length)
        .expect("record lengths are checked against MAX_RECORD")
        .to_be_bytes()
}
