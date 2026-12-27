//! This process's standard streams, and the macros that print to them.
//!
//! Natively they are the standard library's. In simulation they are those of the simulated
//! process the current thread belongs to, if it is one's.

#[cfg(not(feature = "simulator"))]
pub use std::io::{IsTerminal, Stderr, Stdin, Stdout, stderr, stdin, stdout};
#[cfg(not(feature = "simulator"))]
pub use std::{eprint, eprintln, print, println};

#[cfg(feature = "simulator")]
pub use simulated::{IsTerminal, Stderr, Stdin, Stdout, stderr, stdin, stdout};

#[cfg(feature = "simulator")]
mod simulated {
    use std::io::{self, Read, Write};

    use crate::simulator::host;

    /// Standard input, as [`std::io::Stdin`].
    #[derive(Debug)]
    pub struct Stdin(());

    /// Standard output, as [`std::io::Stdout`], but never held back.
    #[derive(Debug)]
    pub struct Stdout(());

    /// Standard error, as [`std::io::Stderr`].
    #[derive(Debug)]
    pub struct Stderr(());

    /// This process's standard input.
    #[must_use]
    pub const fn stdin() -> Stdin {
        Stdin(())
    }

    /// This process's standard output.
    #[must_use]
    pub const fn stdout() -> Stdout {
        Stdout(())
    }

    /// This process's standard error.
    #[must_use]
    pub const fn stderr() -> Stderr {
        Stderr(())
    }

    /// Whether a standard stream is a terminal, as [`std::io::IsTerminal`].
    pub trait IsTerminal {
        /// Whether it is one.
        fn is_terminal(&self) -> bool;
    }

    impl IsTerminal for Stdin {
        fn is_terminal(&self) -> bool {
            host::is_terminal(0).unwrap_or_else(|| io::IsTerminal::is_terminal(&io::stdin()))
        }
    }

    impl IsTerminal for Stdout {
        fn is_terminal(&self) -> bool {
            host::is_terminal(1).unwrap_or_else(|| io::IsTerminal::is_terminal(&io::stdout()))
        }
    }

    impl IsTerminal for Stderr {
        fn is_terminal(&self) -> bool {
            host::is_terminal(2).unwrap_or_else(|| io::IsTerminal::is_terminal(&io::stderr()))
        }
    }

    impl Stdin {
        /// The stream itself: only one thread runs at a time.
        #[must_use]
        pub const fn lock(&self) -> Self {
            Self(())
        }
    }

    impl Read for Stdin {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            host::read_input(buffer).map_or_else(|| io::stdin().read(buffer), Ok)
        }
    }

    impl Stdout {
        /// The stream itself: each write is whole.
        #[must_use]
        pub const fn lock(&self) -> Self {
            Self(())
        }
    }

    impl Write for Stdout {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            host::write_output(1, bytes).map_or_else(
                || io::stdout().write(bytes),
                |written| written.map(|()| bytes.len()),
            )
        }

        fn flush(&mut self) -> io::Result<()> {
            io::stdout().flush()
        }
    }

    impl Stderr {
        /// The stream itself: each write is whole.
        #[must_use]
        pub const fn lock(&self) -> Self {
            Self(())
        }
    }

    impl Write for Stderr {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            host::write_output(2, bytes).map_or_else(
                || io::stderr().write(bytes),
                |written| written.map(|()| bytes.len()),
            )
        }

        fn flush(&mut self) -> io::Result<()> {
            io::stderr().flush()
        }
    }
}

/// Print to `stream` as the standard library's macros do, panicking where they do.
#[cfg(feature = "simulator")]
#[doc(hidden)]
pub fn print_to(stream: &mut impl std::io::Write, name: &str, text: std::fmt::Arguments<'_>) {
    // As one write, so what other threads print does not come between.
    if let Err(error) = stream.write_all(std::fmt::format(text).as_bytes()) {
        panic!("failed printing to {name}: {error}");
    }
}

/// [`std::print`] to this process's standard output.
#[cfg(feature = "simulator")]
#[macro_export]
macro_rules! print {
    ($($text:tt)*) => {
        $crate::print_to(&mut $crate::stdout(), "stdout", ::std::format_args!($($text)*))
    };
}

/// [`std::println`] to this process's standard output.
#[cfg(feature = "simulator")]
#[macro_export]
macro_rules! println {
    () => { $crate::print!("\n") };
    ($($text:tt)*) => {
        $crate::print!("{}\n", ::std::format_args!($($text)*))
    };
}

/// [`std::eprint`] to this process's standard error.
#[cfg(feature = "simulator")]
#[macro_export]
macro_rules! eprint {
    ($($text:tt)*) => {
        $crate::print_to(&mut $crate::stderr(), "stderr", ::std::format_args!($($text)*))
    };
}

/// [`std::eprintln`] to this process's standard error.
#[cfg(feature = "simulator")]
#[macro_export]
macro_rules! eprintln {
    () => { $crate::eprint!("\n") };
    ($($text:tt)*) => {
        $crate::eprint!("{}\n", ::std::format_args!($($text)*))
    };
}
