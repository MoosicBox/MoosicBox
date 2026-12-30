//! The demuxer's error type.

/// Why a Matroska file could not be read.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Reading or seeking the input failed.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    /// The input does not start with the EBML header of a Matroska or `WebM` file.
    #[error("not a Matroska file: {0}")]
    NotMatroska(&'static str),
    /// The input ends inside an element: the file is truncated.
    #[error("the file ends inside the element at byte {offset}")]
    UnexpectedEof {
        /// Where the incomplete element (or its enclosing element) is.
        offset: u64,
    },
    /// An element breaks the format's rules.
    #[error("invalid data at byte {offset}: {message}")]
    Invalid {
        /// Where the element is.
        offset: u64,
        /// What is wrong with it.
        message: &'static str,
    },
    /// An element is larger than this crate reads into memory.
    #[error("the element at byte {offset} has {size} bytes, more than the limit of {limit}")]
    TooLarge {
        /// Where the element is.
        offset: u64,
        /// Its size in bytes.
        size: u64,
        /// The largest size accepted.
        limit: u64,
    },
    /// The file uses a feature this crate does not implement.
    #[error("unsupported: {0}")]
    Unsupported(&'static str),
    /// A track number that names no track of the file.
    #[error("the file has no track {0}")]
    NoSuchTrack(u64),
}

impl Error {
    pub(crate) const fn invalid(offset: u64, message: &'static str) -> Self {
        Self::Invalid { offset, message }
    }
}

/// The result of reading a Matroska file.
pub type Result<T> = std::result::Result<T, Error>;
