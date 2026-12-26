//! `process` is there with any simulator, also without `thread-simulator`: features of the whole
//! build add up, so a package using it can't know what another one enables. No program of the
//! operating system runs then.
#![cfg(all(feature = "process", feature = "simulator"))]

use std::io::ErrorKind;

use switchy_async::process::{Child, Command, Stdio};

#[test]
fn only_registered_programs_exist_in_simulation() {
    let runtime = switchy_async::Builder::new().build().unwrap();

    let child: std::io::Result<Child> = runtime.block_on(async {
        Command::new("/bin/sh")
            .args(["-c", "exit 0"])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
    });

    assert_eq!(child.unwrap_err().kind(), ErrorKind::NotFound);
    runtime.wait().unwrap();
}
