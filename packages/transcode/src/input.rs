//! Where a title's bytes come from.

use std::io::{self, Read, Seek};

/// An open input.
pub trait MediaRead: Read + Seek + Send {}

impl<T: Read + Seek + Send> MediaRead for T {}

/// A title's bytes. A job reads video and each audio rendition through a reader of its own, so
/// it is opened more than once.
///
/// Any function that opens the title will do:
///
/// ```rust,no_run
/// # use moosicbox_transcode::{MediaInput, MediaRead};
/// # fn give(_: impl MediaInput) {}
/// give(|| Ok(Box::new(std::fs::File::open("title.mkv")?) as Box<dyn MediaRead>));
/// ```
pub trait MediaInput: Send + Sync + 'static {
    /// Opens the title at its start.
    ///
    /// # Errors
    ///
    /// * If it cannot be opened
    fn open(&self) -> io::Result<Box<dyn MediaRead>>;
}

impl<F> MediaInput for F
where
    F: Fn() -> io::Result<Box<dyn MediaRead>> + Send + Sync + 'static,
{
    fn open(&self) -> io::Result<Box<dyn MediaRead>> {
        self()
    }
}
