//! Signals behave the same on every backend: the operating system's on the native and Tokio
//! runtimes, and the run's in simulation, under several schedules.
#![cfg(all(
    feature = "signal",
    feature = "time",
    any(
        feature = "simulator",
        all(unix, any(feature = "tokio", feature = "native"))
    )
))]
#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use std::{
    future::Future,
    task::{Context, Poll, Waker},
};

use switchy_async::{
    signal::{
        ctrl_c,
        unix::{Signal, SignalKind, signal},
    },
    task,
};

/// Run `scenario` on the backend's runtime; in simulation under several schedules.
fn everywhere<F: Future<Output = ()>>(scenario: impl Fn() -> F) {
    #[cfg(not(feature = "simulator"))]
    switchy_async::Builder::new()
        .enable_all()
        .build()
        .unwrap()
        .block_on(scenario());
    #[cfg(feature = "simulator")]
    for seed in 0..32 {
        let context = switchy_simulation::Context::new(seed);
        switchy_simulation::with_context(context, || {
            switchy_simulation::begin_run();
            let runtime = switchy_async::simulator::runtime::Runtime::new();
            runtime.block_on(scenario());
            runtime.wait().unwrap();
        });
    }
}

/// Send this process a signal, as another would.
fn raise(kind: SignalKind) {
    #[cfg(feature = "simulator")]
    assert_eq!(
        switchy_async::signal::simulator::send(&switchy_async::runtime::Handle::current(), kind),
        switchy_async::signal::simulator::Delivery::Caught
    );
    #[cfg(not(feature = "simulator"))]
    // SAFETY: a plain call, for a signal the test listens for.
    assert_eq!(
        unsafe { libc::kill(libc::getpid(), kind.as_raw_value()) },
        0
    );
}

/// Whether `signal` has nothing to receive.
fn is_quiet(signal: &mut Signal) -> bool {
    signal
        .poll_recv(&mut Context::from_waker(Waker::noop()))
        .is_pending()
}

/// Signals are the whole process's, and the harness runs tests at once: each scenario has kinds
/// of its own.
#[test]
fn a_listener_sees_what_arrives_after_it_was_made() {
    everywhere(|| async {
        let mut first = signal(SignalKind::user_defined1()).unwrap();
        assert!(is_quiet(&mut first));
        raise(SignalKind::user_defined1());
        assert_eq!(first.recv().await, Some(()));
        let mut second = signal(SignalKind::user_defined1()).unwrap();
        assert!(is_quiet(&mut first), "one delivery is received once");
        assert!(is_quiet(&mut second), "it came before this one listened");
        raise(SignalKind::user_defined1());
        assert_eq!(first.recv().await, Some(()));
        assert_eq!(second.recv().await, Some(()));
    });
}

#[test]
fn deliveries_nobody_received_yet_count_as_one() {
    everywhere(|| async {
        let mut counted = signal(SignalKind::user_defined2()).unwrap();
        let mut last = signal(SignalKind::alarm()).unwrap();
        for _ in 0..3 {
            raise(SignalKind::user_defined2());
        }
        // Signals are passed on in order, so once this one is, those were.
        raise(SignalKind::alarm());
        last.recv().await;
        assert_eq!(counted.recv().await, Some(()));
        assert!(is_quiet(&mut counted));
    });
}

#[test]
fn a_waiting_task_is_woken() {
    everywhere(|| async {
        let mut listeners = (0..3).map(|_| signal(SignalKind::hangup()).unwrap());
        let waiting: Vec<_> = listeners
            .by_ref()
            .map(|mut listener| task::spawn(async move { listener.recv().await }))
            .collect();
        task::yield_now().await;
        raise(SignalKind::hangup());
        for task in waiting {
            assert_eq!(task.await.unwrap(), Some(()));
        }
    });
}

/// The process would die of it otherwise.
#[test]
fn a_signal_listened_for_once_stays_caught() {
    everywhere(|| async {
        drop(signal(SignalKind::quit()).unwrap());
        raise(SignalKind::quit());
        let mut later = signal(SignalKind::quit()).unwrap();
        raise(SignalKind::quit());
        assert_eq!(later.recv().await, Some(()));
    });
}

#[test]
fn ctrl_c_completes_at_an_interrupt() {
    everywhere(|| async {
        let mut interrupted = Box::pin(ctrl_c());
        let mut cx = Context::from_waker(Waker::noop());
        // Listens from its first poll.
        assert!(matches!(interrupted.as_mut().poll(&mut cx), Poll::Pending));
        raise(SignalKind::interrupt());
        interrupted.await.unwrap();
    });
}

/// `SIGKILL` and `SIGSEGV` have these numbers on every system.
#[test]
fn signals_that_cannot_be_caught_are_refused() {
    everywhere(|| async {
        for number in [9, 11, 0, -1] {
            assert!(
                signal(SignalKind::from_raw(number)).is_err(),
                "signal {number}"
            );
        }
    });
}

#[cfg(feature = "simulator")]
mod simulated {
    use pretty_assertions::assert_eq;
    use switchy_async::{
        signal::{
            simulator::{Delivery, send, send_console},
            unix::{SignalKind, signal},
            windows::{self, Event},
        },
        simulator::runtime::Runtime,
    };

    #[test]
    fn a_signal_reaches_only_its_process() {
        let (one, other) = (Runtime::new(), Runtime::new());
        let listen = || async { signal(SignalKind::terminate()).unwrap() };
        let mut here = one.block_on(listen());
        let mut there = other.block_on(listen());
        assert_eq!(
            send(&one.handle(), SignalKind::terminate()),
            Delivery::Caught
        );
        assert_eq!(one.block_on(here.recv()), Some(()));
        assert!(super::is_quiet(&mut there));
    }

    #[test]
    fn what_a_process_does_not_catch_has_the_systems_effect() {
        let process = Runtime::new();
        let handle = process.handle();
        for (kind, effect) in [
            (SignalKind::terminate(), Delivery::Ends),
            (SignalKind::from_raw(9), Delivery::Ends),
            (SignalKind::window_change(), Delivery::Ignored),
            (SignalKind::child(), Delivery::Ignored),
            (SignalKind::from_raw(20), Delivery::Stops),
        ] {
            assert_eq!(send(&handle, kind), effect, "{kind:?}");
        }
        process.shutdown_now();
        assert_eq!(send(&handle, SignalKind::terminate()), Delivery::Gone);
    }

    /// Unlike a Unix signal, which stays caught.
    #[test]
    fn a_console_event_is_caught_only_while_something_listens() {
        let process = Runtime::new();
        let handle = process.handle();
        assert_eq!(send_console(&handle, Event::Close), Delivery::Ends);
        let mut closed = process.block_on(async { windows::ctrl_close().unwrap() });
        assert_eq!(send_console(&handle, Event::Close), Delivery::Caught);
        assert_eq!(send_console(&handle, Event::CtrlC), Delivery::Ends);
        assert_eq!(process.block_on(closed.recv()), Some(()));
        drop(closed);
        assert_eq!(send_console(&handle, Event::Close), Delivery::Ends);
    }
}
