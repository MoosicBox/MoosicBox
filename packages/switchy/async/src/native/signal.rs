//! Process signals: Unix signal streams and Ctrl-C.
//!
//! The first listener of a signal installs a handler for it (for the rest of the process, as
//! Tokio does) that writes the signal's number to a pipe. One dispatcher thread reads the pipe
//! and wakes the signal's listeners; each listener sees every delivery after it was created,
//! with deliveries between two of its receives coalesced into one.

use std::io;

/// Completes at the next Ctrl-C (SIGINT on Unix, a console control event on Windows).
///
/// # Errors
///
/// * If the handler cannot be installed
pub async fn ctrl_c() -> io::Result<()> {
    #[cfg(unix)]
    {
        let mut signal = unix::signal(unix::SignalKind::interrupt())?;
        signal.recv().await;
        Ok(())
    }
    #[cfg(windows)]
    {
        let mut signal = windows::ctrl_c()?;
        signal.recv().await;
        Ok(())
    }
}

#[cfg(unix)]
pub mod unix {
    //! Unix signal streams.

    use std::{
        collections::BTreeMap,
        io,
        os::fd::{AsRawFd, FromRawFd, OwnedFd},
        sync::{
            Mutex, MutexGuard, OnceLock, PoisonError,
            atomic::{AtomicI32, Ordering},
        },
        task::{Context, Poll, Waker},
    };

    /// The kinds of signal a [`Signal`] listens for.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
    pub struct SignalKind(libc::c_int);

    impl SignalKind {
        /// A signal by its number.
        #[must_use]
        pub const fn from_raw(signum: libc::c_int) -> Self {
            Self(signum)
        }

        /// The signal's number.
        #[must_use]
        pub const fn as_raw_value(&self) -> libc::c_int {
            self.0
        }

        /// SIGALRM.
        #[must_use]
        pub const fn alarm() -> Self {
            Self(libc::SIGALRM)
        }

        /// SIGCHLD.
        #[must_use]
        pub const fn child() -> Self {
            Self(libc::SIGCHLD)
        }

        /// SIGHUP.
        #[must_use]
        pub const fn hangup() -> Self {
            Self(libc::SIGHUP)
        }

        /// SIGINT.
        #[must_use]
        pub const fn interrupt() -> Self {
            Self(libc::SIGINT)
        }

        /// SIGIO.
        #[must_use]
        pub const fn io() -> Self {
            Self(libc::SIGIO)
        }

        /// SIGPIPE.
        #[must_use]
        pub const fn pipe() -> Self {
            Self(libc::SIGPIPE)
        }

        /// SIGQUIT.
        #[must_use]
        pub const fn quit() -> Self {
            Self(libc::SIGQUIT)
        }

        /// SIGTERM.
        #[must_use]
        pub const fn terminate() -> Self {
            Self(libc::SIGTERM)
        }

        /// SIGUSR1.
        #[must_use]
        pub const fn user_defined1() -> Self {
            Self(libc::SIGUSR1)
        }

        /// SIGUSR2.
        #[must_use]
        pub const fn user_defined2() -> Self {
            Self(libc::SIGUSR2)
        }

        /// SIGWINCH.
        #[must_use]
        pub const fn window_change() -> Self {
            Self(libc::SIGWINCH)
        }
    }

    impl From<libc::c_int> for SignalKind {
        fn from(signum: libc::c_int) -> Self {
            Self(signum)
        }
    }

    impl From<SignalKind> for libc::c_int {
        fn from(kind: SignalKind) -> Self {
            kind.0
        }
    }

    /// The pipe's write end, for the handler (async-signal-safe: one atomic load, one write).
    static PIPE_WRITE: AtomicI32 = AtomicI32::new(-1);

    #[derive(Default)]
    struct Slot {
        installed: bool,
        deliveries: u64,
        next_listener: u64,
        listeners: BTreeMap<u64, Option<Waker>>,
    }

    struct Globals {
        slots: Mutex<BTreeMap<libc::c_int, Slot>>,
    }

    impl Globals {
        fn slots(&self) -> MutexGuard<'_, BTreeMap<libc::c_int, Slot>> {
            self.slots.lock().unwrap_or_else(PoisonError::into_inner)
        }
    }

    static GLOBALS: OnceLock<io::Result<Globals>> = OnceLock::new();

    #[cfg(target_os = "linux")]
    unsafe fn errno() -> *mut libc::c_int {
        // SAFETY: returns this thread's errno location.
        unsafe { libc::__errno_location() }
    }

    #[cfg(target_os = "android")]
    unsafe fn errno() -> *mut libc::c_int {
        // SAFETY: returns this thread's errno location.
        unsafe { libc::__errno() }
    }

    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    unsafe fn errno() -> *mut libc::c_int {
        // SAFETY: returns this thread's errno location.
        unsafe { libc::__error() }
    }

    extern "C" fn handler(signum: libc::c_int) {
        let fd = PIPE_WRITE.load(Ordering::Relaxed);
        if fd < 0 {
            return;
        }
        // SAFETY: only async-signal-safe calls; errno is saved and restored around the write.
        unsafe {
            let errno = errno();
            let saved = *errno;
            let byte = u8::try_from(signum).unwrap_or(0);
            libc::write(fd, (&raw const byte).cast(), 1);
            *errno = saved;
        }
    }

    fn globals() -> io::Result<&'static Globals> {
        GLOBALS
            .get_or_init(|| {
                let mut fds = [0; 2];
                // SAFETY: pipe writes two new descriptors into `fds`.
                if unsafe { libc::pipe(fds.as_mut_ptr()) } != 0 {
                    return Err(io::Error::last_os_error());
                }
                // SAFETY: both descriptors are new and owned here.
                let (read, write) =
                    unsafe { (OwnedFd::from_raw_fd(fds[0]), OwnedFd::from_raw_fd(fds[1])) };
                // SAFETY: plain fcntl calls on our descriptors. The write end never blocks the
                // handler; the read end blocks the dispatcher.
                unsafe {
                    for fd in [read.as_raw_fd(), write.as_raw_fd()] {
                        libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
                    }
                    let flags = libc::fcntl(write.as_raw_fd(), libc::F_GETFL);
                    libc::fcntl(write.as_raw_fd(), libc::F_SETFL, flags | libc::O_NONBLOCK);
                }
                std::thread::Builder::new()
                    .name("switchy-signal".to_owned())
                    .stack_size(64 * 1024)
                    .spawn(move || dispatch(&read))?;
                PIPE_WRITE.store(write.as_raw_fd(), Ordering::SeqCst);
                // The write end lives as long as the process (the handler may run any time).
                std::mem::forget(write);
                Ok(Globals {
                    slots: Mutex::new(BTreeMap::new()),
                })
            })
            .as_ref()
            .map_err(|e| io::Error::new(e.kind(), e.to_string()))
    }

    fn dispatch(read: &OwnedFd) {
        let mut buf = [0_u8; 64];
        loop {
            // SAFETY: reads into `buf` from our pipe.
            let n = unsafe { libc::read(read.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) };
            if n < 0 {
                if io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return;
            }
            if n == 0 {
                return;
            }
            let Some(Ok(globals)) = GLOBALS.get() else {
                continue;
            };
            let mut wakers = Vec::new();
            {
                let mut slots = globals.slots();
                for &byte in &buf[..usize::try_from(n).unwrap_or(0)] {
                    if let Some(slot) = slots.get_mut(&libc::c_int::from(byte)) {
                        slot.deliveries += 1;
                        wakers.extend(slot.listeners.values_mut().filter_map(Option::take));
                    }
                }
            }
            for waker in wakers {
                waker.wake();
            }
        }
    }

    fn install(signum: libc::c_int) -> io::Result<()> {
        // SAFETY: `sigaction` is plain old data; the handler is async-signal-safe.
        unsafe {
            let mut action: libc::sigaction = std::mem::zeroed();
            action.sa_sigaction = handler as *const () as usize;
            action.sa_flags = libc::SA_RESTART;
            libc::sigemptyset(&raw mut action.sa_mask);
            if libc::sigaction(signum, &raw const action, std::ptr::null_mut()) != 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(())
    }

    /// Listens for `kind`: each [`Signal::recv`] completes after a delivery.
    ///
    /// # Errors
    ///
    /// * For signals that cannot be handled (SIGKILL, SIGSTOP, SIGILL, SIGFPE, SIGSEGV), or if
    ///   the handler cannot be installed
    pub fn signal(kind: SignalKind) -> io::Result<Signal> {
        let signum = kind.0;
        if signum <= 0
            || signum > 255
            || [
                libc::SIGKILL,
                libc::SIGSTOP,
                libc::SIGILL,
                libc::SIGFPE,
                libc::SIGSEGV,
            ]
            .contains(&signum)
        {
            return Err(io::Error::other(format!(
                "Refusing to register signal {signum}"
            )));
        }
        let globals = globals()?;
        let mut slots = globals.slots();
        let slot = slots.entry(signum).or_default();
        if !slot.installed {
            install(signum)?;
            slot.installed = true;
        }
        let id = slot.next_listener;
        slot.next_listener += 1;
        slot.listeners.insert(id, None);
        Ok(Signal {
            signum,
            id,
            seen: slot.deliveries,
        })
    }

    /// A stream of deliveries of one signal ([`signal`]).
    #[derive(Debug)]
    pub struct Signal {
        signum: libc::c_int,
        id: u64,
        seen: u64,
    }

    impl Signal {
        /// Waits for the next delivery. Never ends (`None` is kept for Tokio's signature).
        pub async fn recv(&mut self) -> Option<()> {
            std::future::poll_fn(|cx| self.poll_recv(cx)).await
        }

        /// Polls for the next delivery.
        pub fn poll_recv(&mut self, cx: &mut Context<'_>) -> Poll<Option<()>> {
            let Some(Ok(globals)) = GLOBALS.get() else {
                return Poll::Ready(None);
            };
            let mut slots = globals.slots();
            let Some(slot) = slots.get_mut(&self.signum) else {
                return Poll::Ready(None);
            };
            if slot.deliveries > self.seen {
                self.seen = slot.deliveries;
                return Poll::Ready(Some(()));
            }
            slot.listeners.insert(self.id, Some(cx.waker().clone()));
            Poll::Pending
        }
    }

    impl Drop for Signal {
        fn drop(&mut self) {
            if let Some(Ok(globals)) = GLOBALS.get()
                && let Some(slot) = globals.slots().get_mut(&self.signum)
            {
                slot.listeners.remove(&self.id);
            }
        }
    }
}

#[cfg(windows)]
pub mod windows {
    //! Windows console control events (as `tokio::signal::windows`).
    //!
    //! One console control handler is installed (for the rest of the process) with the first
    //! listener. It reports an event to its listeners and claims it (`TRUE`) while any listen,
    //! leaving it to the default handling otherwise.
    //!
    //! Windows ends the process a few seconds after the window closes, the user logs off or the
    //! system shuts down, whatever listens: a listener has until then to clean up and exit.

    use std::{
        collections::BTreeMap,
        io,
        sync::{Mutex, MutexGuard, OnceLock, PoisonError},
        task::{Context, Poll, Waker},
    };

    use windows_sys::{
        Win32::System::Console::{
            CTRL_BREAK_EVENT, CTRL_C_EVENT, CTRL_CLOSE_EVENT, CTRL_LOGOFF_EVENT,
            CTRL_SHUTDOWN_EVENT, SetConsoleCtrlHandler,
        },
        core::BOOL,
    };

    #[derive(Default)]
    struct Slot {
        deliveries: u64,
        next_listener: u64,
        listeners: BTreeMap<u64, Option<Waker>>,
    }

    static SLOTS: Mutex<BTreeMap<u32, Slot>> = Mutex::new(BTreeMap::new());
    static INSTALLED: OnceLock<io::Result<()>> = OnceLock::new();

    fn slots() -> MutexGuard<'static, BTreeMap<u32, Slot>> {
        SLOTS.lock().unwrap_or_else(PoisonError::into_inner)
    }

    unsafe extern "system" fn handler(event: u32) -> BOOL {
        let mut wakers = Vec::new();
        let handled = {
            let mut slots = slots();
            match slots.get_mut(&event) {
                Some(slot) if !slot.listeners.is_empty() => {
                    slot.deliveries += 1;
                    wakers.extend(slot.listeners.values_mut().filter_map(Option::take));
                    true
                }
                _ => false,
            }
        };
        for waker in wakers {
            waker.wake();
        }
        // Windows ends the process as soon as a handler returns from one of these, handled or
        // not. Not returning gives the listeners the time it allows (five seconds, when a window
        // closes). The handler runs on a thread of its own, so nothing else waits.
        if handled && [CTRL_CLOSE_EVENT, CTRL_LOGOFF_EVENT, CTRL_SHUTDOWN_EVENT].contains(&event) {
            loop {
                std::thread::park();
            }
        }
        BOOL::from(handled)
    }

    fn install() -> io::Result<()> {
        INSTALLED
            .get_or_init(|| {
                // SAFETY: installs our handler, which only touches the global listener table.
                if unsafe { SetConsoleCtrlHandler(Some(handler), 1) } == 0 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            })
            .as_ref()
            .copied()
            .map_err(|e| io::Error::new(e.kind(), e.to_string()))
    }

    fn listen(event: u32) -> io::Result<CtrlEvent> {
        install()?;
        let mut slots = slots();
        let slot = slots.entry(event).or_default();
        let id = slot.next_listener;
        slot.next_listener += 1;
        slot.listeners.insert(id, None);
        Ok(CtrlEvent {
            event,
            id,
            seen: slot.deliveries,
        })
    }

    /// Listens for Ctrl-C.
    ///
    /// # Errors
    ///
    /// * If the handler cannot be installed
    pub fn ctrl_c() -> io::Result<CtrlEvent> {
        listen(CTRL_C_EVENT)
    }

    /// Listens for Ctrl-Break.
    ///
    /// # Errors
    ///
    /// * If the handler cannot be installed
    pub fn ctrl_break() -> io::Result<CtrlEvent> {
        listen(CTRL_BREAK_EVENT)
    }

    /// Listens for the console window closing.
    ///
    /// # Errors
    ///
    /// * If the handler cannot be installed
    pub fn ctrl_close() -> io::Result<CtrlEvent> {
        listen(CTRL_CLOSE_EVENT)
    }

    /// Listens for the user logging off.
    ///
    /// # Errors
    ///
    /// * If the handler cannot be installed
    pub fn ctrl_logoff() -> io::Result<CtrlEvent> {
        listen(CTRL_LOGOFF_EVENT)
    }

    /// Listens for the system shutting down.
    ///
    /// # Errors
    ///
    /// * If the handler cannot be installed
    pub fn ctrl_shutdown() -> io::Result<CtrlEvent> {
        listen(CTRL_SHUTDOWN_EVENT)
    }

    /// A stream of one console control event.
    #[derive(Debug)]
    pub struct CtrlEvent {
        event: u32,
        id: u64,
        seen: u64,
    }

    /// Ctrl-C events ([`ctrl_c`]).
    pub type CtrlC = CtrlEvent;
    /// Ctrl-Break events ([`ctrl_break`]).
    pub type CtrlBreak = CtrlEvent;
    /// Console close events ([`ctrl_close`]).
    pub type CtrlClose = CtrlEvent;
    /// Log-off events ([`ctrl_logoff`]).
    pub type CtrlLogoff = CtrlEvent;
    /// Shutdown events ([`ctrl_shutdown`]).
    pub type CtrlShutdown = CtrlEvent;

    impl CtrlEvent {
        /// Waits for the next event. Never ends (`None` is kept for Tokio's signature).
        pub async fn recv(&mut self) -> Option<()> {
            std::future::poll_fn(|cx| self.poll_recv(cx)).await
        }

        /// Polls for the next event.
        pub fn poll_recv(&mut self, cx: &mut Context<'_>) -> Poll<Option<()>> {
            let mut slots = slots();
            let Some(slot) = slots.get_mut(&self.event) else {
                return Poll::Ready(None);
            };
            if slot.deliveries > self.seen {
                self.seen = slot.deliveries;
                return Poll::Ready(Some(()));
            }
            slot.listeners.insert(self.id, Some(cx.waker().clone()));
            Poll::Pending
        }
    }

    impl Drop for CtrlEvent {
        fn drop(&mut self) {
            if let Some(slot) = slots().get_mut(&self.event) {
                slot.listeners.remove(&self.id);
            }
        }
    }
}
