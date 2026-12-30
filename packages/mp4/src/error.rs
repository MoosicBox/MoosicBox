//! The crate's error type.

/// Why something could not be written or read.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// Writing failed.
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    /// What is to be written makes no valid file.
    #[error("invalid: {0}")]
    Invalid(&'static str),
    /// A codec or feature this crate does not write or read.
    #[error("unsupported: {0}")]
    Unsupported(&'static str),
    /// The file read is truncated or breaks the format's rules.
    #[error("malformed box at byte {offset}: {message}")]
    Malformed {
        /// Where the box is.
        offset: usize,
        /// What is wrong with it.
        message: &'static str,
    },
}

impl Error {
    pub(crate) const fn malformed(offset: usize, message: &'static str) -> Self {
        Self::Malformed { offset, message }
    }
}

/// The result of writing or reading.
pub type Result<T> = std::result::Result<T, Error>;
