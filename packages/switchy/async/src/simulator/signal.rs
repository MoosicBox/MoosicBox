//! Process signals and console control events of the simulation run.
//!
//! A simulated process is a [`Runtime`](super::runtime::Runtime): what listens on one gets the
//! signals sent to it with [`simulator::send`] (or [`simulator::send_console`]), and no other
//! runtime's, nor the operating system's. Both systems' modules exist on every host, and
//! signals have Linux's numbers there, so a run is the same wherever it runs.
//!
//! As natively, each listener sees every delivery after it was created, with deliveries between
//! two of its receives coalesced into one. A Unix signal listened for once stays caught for the
//! rest of the process, whether or not anything still listens; a console event is caught only
//! while something does.

use std::{
    collections::BTreeMap,
    io,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    task::{Context, Poll, Waker},
};

use super::runtime::Handle;

/// Completes at the next Ctrl-C: `SIGINT`, or the console's Ctrl-C event, whichever the
/// simulated system sends.
///
/// # Errors
///
/// * Never in simulation
pub async fn ctrl_c() -> io::Result<()> {
    let mut interrupt = unix::signal(unix::SignalKind::interrupt())?;
    let mut event = windows::ctrl_c()?;
    std::future::poll_fn(|cx| {
        if interrupt.poll_recv(cx).is_ready() || event.poll_recv(cx).is_ready() {
            return Poll::Ready(());
        }
        Poll::Pending
    })
    .await;
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    Signal(i32),
    Console(u32),
}

/// What one process does with one kind of signal, once something listened for it.
#[derive(Debug, Default)]
struct Slot {
    deliveries: u64,
    next_listener: u64,
    listeners: BTreeMap<u64, Option<Waker>>,
}

/// The run's slots, by process (its runtime's identifier) and kind.
#[derive(Debug, Default)]
struct Table(Mutex<BTreeMap<(usize, Kind), Slot>>);

impl Table {
    fn slots(&self) -> MutexGuard<'_, BTreeMap<(usize, Kind), Slot>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[derive(Debug)]
struct Listener {
    table: Arc<Table>,
    process: usize,
    kind: Kind,
    id: u64,
    seen: u64,
}

impl Listener {
    /// # Panics
    ///
    /// * If called outside a runtime, as with Tokio
    fn new(kind: Kind) -> Self {
        let process = Handle::current().id();
        let table = switchy_simulation::state::<Table>();
        let mut slots = table.slots();
        let slot = slots.entry((process, kind)).or_default();
        let id = slot.next_listener;
        slot.next_listener += 1;
        slot.listeners.insert(id, None);
        let seen = slot.deliveries;
        drop(slots);
        Self {
            table,
            process,
            kind,
            id,
            seen,
        }
    }

    fn poll_recv(&mut self, cx: &Context<'_>) -> Poll<Option<()>> {
        let mut slots = self.table.slots();
        let Some(slot) = slots.get_mut(&(self.process, self.kind)) else {
            return Poll::Ready(None);
        };
        if slot.deliveries > self.seen {
            self.seen = slot.deliveries;
            return Poll::Ready(Some(()));
        }
        slot.listeners.insert(self.id, Some(cx.waker().clone()));
        drop(slots);
        Poll::Pending
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        let waker = self
            .table
            .slots()
            .get_mut(&(self.process, self.kind))
            .and_then(|slot| slot.listeners.remove(&self.id));
        // Dropped once the table is unlocked: it may be a task's last reference, whose future
        // may hold listeners of its own.
        drop(waker);
    }
}

pub mod simulator {
    //! Sending signals to a simulated process.

    use super::{Handle, Kind, Table, unix, windows};

    /// What became of a signal.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum Delivery {
        /// The process catches it: its listeners see it.
        Caught,
        /// The process does not, and the system ignores it then (`SIGWINCH`, `SIGCHLD`).
        Ignored,
        /// The process does not, and the system stops it then (`SIGTSTP`), until `SIGCONT`.
        /// Nothing stopped it: that is for the caller to simulate.
        Stops,
        /// The process does not, and the system ends it then. Nothing ended it: the caller does,
        /// with [`Runtime::shutdown_now`](super::super::runtime::Runtime::shutdown_now) and
        /// whatever else its simulated process owns.
        Ends,
        /// There is no such process any more: its runtime was shut down.
        Gone,
    }

    /// Send a Unix signal to the process running on `runtime`.
    #[must_use = "a signal the process does not catch may end it, which is up to the caller"]
    pub fn send(runtime: &Handle, signal: unix::SignalKind) -> Delivery {
        let number = signal.as_raw_value();
        deliver(runtime, Kind::Signal(number), |caught| {
            if caught {
                return Delivery::Caught;
            }
            match number {
                // SIGCHLD, SIGCONT, SIGURG, SIGWINCH.
                17 | 18 | 23 | 28 => Delivery::Ignored,
                // SIGSTOP, SIGTSTP, SIGTTIN, SIGTTOU.
                19..=22 => Delivery::Stops,
                _ => Delivery::Ends,
            }
        })
    }

    /// Send a Windows console control event to the process running on `runtime`.
    ///
    /// Windows also ends a process that catches [`windows::Event::Close`],
    /// [`windows::Event::Logoff`] or [`windows::Event::Shutdown`], some seconds later if it has
    /// not ended by then: that is for the caller to simulate.
    #[must_use = "an event the process does not catch ends it, which is up to the caller"]
    pub fn send_console(runtime: &Handle, event: windows::Event) -> Delivery {
        deliver(runtime, Kind::Console(event as u32), |caught| {
            if caught {
                Delivery::Caught
            } else {
                Delivery::Ends
            }
        })
    }

    fn deliver(runtime: &Handle, kind: Kind, outcome: impl FnOnce(bool) -> Delivery) -> Delivery {
        if runtime.is_shut_down() {
            return Delivery::Gone;
        }
        let table = switchy_simulation::state::<Table>();
        let mut wakers = Vec::new();
        let caught = {
            let mut slots = table.slots();
            match slots.get_mut(&(runtime.id(), kind)) {
                Some(slot) if matches!(kind, Kind::Signal(_)) || !slot.listeners.is_empty() => {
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
        outcome(caught)
    }
}

pub mod unix {
    //! Unix signal streams.

    use std::{
        io,
        task::{Context, Poll},
    };

    use super::{Kind, Listener};

    /// The kinds of signal a [`Signal`] listens for, with Linux's numbers.
    #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
    pub struct SignalKind(i32);

    macro_rules! kinds {
        ($($name:ident = $number:literal, $doc:literal;)*) => {
            impl SignalKind {
                $(
                    #[doc = $doc]
                    #[must_use]
                    pub const fn $name() -> Self {
                        Self($number)
                    }
                )*
            }
        };
    }

    kinds! {
        hangup = 1, "SIGHUP.";
        interrupt = 2, "SIGINT.";
        quit = 3, "SIGQUIT.";
        user_defined1 = 10, "SIGUSR1.";
        user_defined2 = 12, "SIGUSR2.";
        pipe = 13, "SIGPIPE.";
        alarm = 14, "SIGALRM.";
        terminate = 15, "SIGTERM.";
        child = 17, "SIGCHLD.";
        window_change = 28, "SIGWINCH.";
        io = 29, "SIGIO.";
    }

    impl SignalKind {
        /// A signal by its number (Linux's).
        #[must_use]
        pub const fn from_raw(signum: i32) -> Self {
            Self(signum)
        }

        /// The signal's number (Linux's).
        #[must_use]
        pub const fn as_raw_value(&self) -> i32 {
            self.0
        }
    }

    impl From<i32> for SignalKind {
        fn from(signum: i32) -> Self {
            Self(signum)
        }
    }

    impl From<SignalKind> for i32 {
        fn from(kind: SignalKind) -> Self {
            kind.0
        }
    }

    /// Listens for `kind`: each [`Signal::recv`] completes after a delivery.
    ///
    /// # Errors
    ///
    /// * For signals that cannot be handled (SIGKILL, SIGSTOP, SIGILL, SIGFPE, SIGSEGV)
    ///
    /// # Panics
    ///
    /// * If called outside a runtime
    pub fn signal(kind: SignalKind) -> io::Result<Signal> {
        let signum = kind.0;
        // SIGILL, SIGFPE, SIGKILL, SIGSEGV, SIGSTOP; and Linux's last signal is 64.
        if !(1..=64).contains(&signum) || [4, 8, 9, 11, 19].contains(&signum) {
            return Err(io::Error::other(format!(
                "Refusing to register signal {signum}"
            )));
        }
        Ok(Signal(Listener::new(Kind::Signal(signum))))
    }

    /// A stream of deliveries of one signal ([`signal`]).
    #[derive(Debug)]
    pub struct Signal(Listener);

    impl Signal {
        /// Waits for the next delivery. Never ends (`None` is kept for Tokio's signature).
        pub async fn recv(&mut self) -> Option<()> {
            std::future::poll_fn(|cx| self.poll_recv(cx)).await
        }

        /// Polls for the next delivery.
        pub fn poll_recv(&mut self, cx: &mut Context<'_>) -> Poll<Option<()>> {
            self.0.poll_recv(cx)
        }
    }
}

pub mod windows {
    //! Windows console control events (as `tokio::signal::windows`).

    use std::{
        io,
        task::{Context, Poll},
    };

    use super::{Kind, Listener};

    /// The events, for [`super::simulator::send_console`].
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    #[repr(u32)]
    pub enum Event {
        /// Ctrl-C ([`ctrl_c`]).
        CtrlC = 0,
        /// Ctrl-Break ([`ctrl_break`]).
        CtrlBreak = 1,
        /// The console window closed ([`ctrl_close`]).
        Close = 2,
        /// The user logged off ([`ctrl_logoff`]).
        Logoff = 5,
        /// The system shuts down ([`ctrl_shutdown`]).
        Shutdown = 6,
    }

    macro_rules! events {
        ($($name:ident => $event:ident, $doc:literal;)*) => {
            $(
                #[doc = $doc]
                ///
                /// # Errors
                ///
                /// * Never in simulation
                ///
                /// # Panics
                ///
                /// * If called outside a runtime
                pub fn $name() -> io::Result<CtrlEvent> {
                    Ok(CtrlEvent(Listener::new(Kind::Console(Event::$event as u32))))
                }
            )*
        };
    }

    events! {
        ctrl_c => CtrlC, "Listens for Ctrl-C.";
        ctrl_break => CtrlBreak, "Listens for Ctrl-Break.";
        ctrl_close => Close, "Listens for the console window closing.";
        ctrl_logoff => Logoff, "Listens for the user logging off.";
        ctrl_shutdown => Shutdown, "Listens for the system shutting down.";
    }

    /// A stream of one console control event.
    #[derive(Debug)]
    pub struct CtrlEvent(Listener);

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
            self.0.poll_recv(cx)
        }
    }
}
