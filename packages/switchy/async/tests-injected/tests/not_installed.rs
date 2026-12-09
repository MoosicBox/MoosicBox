//! The injected backend before (and after) an executor is installed: a process of its own, so
//! nothing has installed one yet.

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

use std::panic::catch_unwind;

use switchy_async_injected_tests::{executor, selected};

fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|message| (*message).to_owned())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_default()
}

// One test: installing is process-wide, and the "before" checks must run before it.
#[test]
fn calls_before_install_fail_naming_install_and_install_happens_once() {
    if !selected() {
        return;
    }
    assert!(switchy_async::injected::installed().is_none());
    assert!(switchy_async::runtime::Handle::try_current().is_err());

    let spawn = catch_unwind(|| drop(switchy_async::task::spawn(async {}))).expect_err("panics");
    assert!(
        panic_message(&*spawn).contains("switchy_async::injected::install"),
        "{}",
        panic_message(&*spawn)
    );
    let clock = catch_unwind(switchy_async::time::Instant::now).expect_err("panics");
    assert!(panic_message(&*clock).contains("switchy_async::injected::install"));
    let blocking =
        catch_unwind(|| drop(switchy_async::task::spawn_blocking(|| {}))).expect_err("panics");
    assert!(panic_message(&*blocking).contains("switchy_async::injected::install"));
    // A host on `native` switched to this backend finds out where it builds its runtime.
    let error = switchy_async::Builder::new()
        .build()
        .expect_err("no executor to view");
    assert!(
        error
            .to_string()
            .contains("switchy_async::injected::install"),
        "{error}"
    );

    assert_eq!(switchy_async::injected::install(executor()), Ok(()));
    assert_eq!(
        switchy_async::injected::install(executor()),
        Err(switchy_async::injected::InstallError::AlreadyInstalled)
    );
    assert!(switchy_async::injected::installed().is_some());
    assert!(switchy_async::runtime::Handle::try_current().is_ok());
    let runtime = switchy_async::Builder::new().build().expect("runtime");
    let value = runtime.block_on(async { switchy_async::task::spawn(async { 9 }).await });
    assert_eq!(value.expect("joined"), 9);
}
