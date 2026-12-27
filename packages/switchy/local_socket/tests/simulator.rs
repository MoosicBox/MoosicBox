//! What only the simulator does: its faults, its limits, and its files.
#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]
#![cfg(feature = "simulator")]

use std::{future::Future, io, path::Path};

use pretty_assertions::assert_eq;
use switchy_async::{
    io::{AsyncReadExt as _, AsyncWriteExt as _},
    runtime::Builder,
};
use switchy_fs::{FileKind, simulator as files};
use switchy_local_socket::{
    Listener, Name, Stream,
    simulator::{Faults, Personality, set_backlog, set_buffer, set_faults, set_personality},
};

const PATH: &str = "/run/s";

fn run(scenario: impl Future<Output = ()> + 'static) {
    files::sync::create_dir_all("/run").expect("a directory");
    let runtime = Builder::new().enable_all().build().expect("a runtime");
    runtime.block_on(scenario);
}

fn name() -> Name {
    Name::Path(PATH.into())
}

#[test]
fn short_transfers_lose_nothing() {
    run(async {
        set_buffer(64);
        set_faults(Faults {
            short_read: 0.5,
            short_write: 0.5,
            accept: 0.0,
        });
        let listener = Listener::bind(&name()).expect("bind");
        let mut client = Stream::connect(&name()).await.expect("connect");
        let mut server = listener.accept().await.expect("accept");
        let sent: Vec<u8> = (0..=255).cycle().take(5000).collect();
        let expected = sent.clone();
        let mut cut = false;
        let writing = switchy_async::task::spawn(async move {
            client.write_all(&sent).await.expect("write");
        });
        let mut received = Vec::new();
        let mut bytes = [0; 64];
        loop {
            let read = server.read(&mut bytes).await.expect("read");
            if read == 0 {
                break;
            }
            cut |= read < 32;
            received.extend_from_slice(&bytes[..read]);
        }
        writing.await.expect("the writer");
        assert_eq!(received, expected);
        assert!(cut, "no transfer was short");
    });
}

#[test]
fn a_failed_accept_keeps_the_connection_waiting() {
    run(async {
        let listener = Listener::bind(&name()).expect("bind");
        let _client = Stream::connect(&name()).await.expect("connect");
        set_faults(Faults {
            accept: 1.0,
            ..Faults::default()
        });
        listener.accept().await.expect_err("the fault");
        set_faults(Faults::default());
        listener.accept().await.expect("the connection still waits");
    });
}

#[test]
fn a_full_backlog_turns_connections_away() {
    run(async {
        set_backlog(1);
        let _listener = Listener::bind(&name()).expect("bind");
        let _waiting = Stream::connect(&name()).await.expect("connect");
        for (system, expected) in [
            (Personality::Linux, io::ErrorKind::WouldBlock),
            (Personality::MacOs, io::ErrorKind::ConnectionRefused),
        ] {
            set_personality(system);
            let error = Stream::connect(&name()).await.expect_err("full");
            assert_eq!(error.kind(), expected);
        }
    });
}

#[test]
fn a_socket_is_an_entry_that_is_no_file() {
    run(async {
        let _listener = Listener::bind(&name()).expect("bind");
        let metadata = files::sync::symlink_metadata(PATH).expect("the entry");
        assert_eq!(metadata.kind(), FileKind::Socket);
        assert_eq!(
            metadata.mode(),
            0o777 & !files::current_filesystem().umask()
        );
        files::sync::read(PATH).expect_err("a socket cannot be opened");
        files::sync::write(PATH, b"").expect_err("nor written over");
    });
}

#[test]
fn its_mode_and_owner_decide_who_connects() {
    run(async {
        let filesystem = files::current_filesystem();
        files::sync::set_permissions("/run", switchy_fs::Permissions::from_mode(0o777))
            .expect("open the directory");
        filesystem.set_credentials(1000, 1000);
        let listener = Listener::bind(&name()).expect("bind");
        files::sync::set_permissions(PATH, switchy_fs::Permissions::from_mode(0o600))
            .expect("close the socket");
        filesystem.set_credentials(2000, 2000);
        let error = Stream::connect(&name()).await.expect_err("another user");
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        filesystem.set_credentials(1000, 1000);
        let client = Stream::connect(&name()).await.expect("the owner");
        let server = listener.accept().await.expect("accept");
        assert_eq!(server.peer_uid().expect("a user"), 1000);
        drop(client);
    });
}

#[test]
fn a_crash_loses_a_socket_whose_directory_was_not_synchronized() {
    run(async {
        files::sync::sync_directory("/").expect("the directory lasts");
        let listener = Listener::bind(&name()).expect("bind");
        files::crash(
            &files::current_filesystem(),
            &files::CrashPolicy {
                file_data: files::FileDataLoss::DropPending,
                directory_ops: files::DirectoryOpLoss::DropPending,
            },
        );
        drop(listener);
        assert!(!files::exists(Path::new(PATH)));
        Listener::bind(&name()).expect("bind again");
    });
}
