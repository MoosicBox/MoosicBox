//! Asynchronous I/O: the traits, their `async` helpers and in-memory utilities.
//!
//! These are switchy's own (no Tokio), with Tokio's shapes, and shared by the native and
//! simulator backends. The Tokio backend keeps re-exporting Tokio's.

mod ext;
mod read_buf;
mod traits;
mod util;

pub use ext::{
    AsyncBufReadExt, AsyncReadExt, AsyncSeekExt, AsyncWriteExt, FillBuf, Flush, Lines, Read,
    ReadExact, ReadLine, ReadNum, ReadToEnd, ReadToString, ReadUntil, Seek, Shutdown, Take, Write,
    WriteAll, WriteNum, WriteVectored,
};
pub use read_buf::ReadBuf;
pub use traits::{AsyncBufRead, AsyncRead, AsyncSeek, AsyncWrite};
pub use util::{
    BufReader, BufWriter, DuplexStream, Empty, Join, ReadHalf, Sink, WriteHalf, copy, duplex,
    empty, join, sink, split,
};

pub use std::io::{Error, ErrorKind, Result, SeekFrom};
