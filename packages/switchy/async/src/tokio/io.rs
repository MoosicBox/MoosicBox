//! I/O utilities for the Tokio runtime.
//!
//! This module re-exports Tokio's async I/O traits and utilities for reading, writing, and
//! seeking: the same names the native and simulator backends provide.

pub use tokio::io::{AsyncBufRead, AsyncRead, AsyncSeek, AsyncWrite, ReadBuf};
#[cfg(feature = "io")]
pub use tokio::io::{
    AsyncBufReadExt, AsyncReadExt, AsyncSeekExt, AsyncWriteExt, BufReader, BufWriter, DuplexStream,
    Empty, Join, Lines, ReadHalf, Sink, Stderr, Stdin, Stdout, Take, WriteHalf, copy, duplex,
    empty, join, sink, split, stderr, stdin, stdout,
};

pub use std::io::{Error, ErrorKind, Result, SeekFrom};
