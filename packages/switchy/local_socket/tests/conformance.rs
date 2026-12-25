//! Every scenario here runs natively (`--features native`, on the host's kind of socket) and in
//! simulation (`--features simulator`, on both kinds, on any host). The assertions are shared, so
//! a scenario that passes both ways shows that the simulator models the real sockets.
#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]
#![cfg(any(feature = "simulator", feature = "native"))]

use std::{future::Future, io, path::PathBuf, time::Duration};

use pretty_assertions::assert_eq;
use switchy_async::{
    io::{AsyncReadExt as _, AsyncWriteExt as _},
    runtime::Builder,
    task,
    time::timeout,
};
use switchy_local_socket::{Listener, Name, Stream};

/// How long anything may take natively (simulated time is much shorter).
const LIMIT: Duration = Duration::from_secs(20);
/// Windows' `ERROR_PIPE_BUSY`.
const PIPE_BUSY: i32 = 231;

/// Which kind of name a scenario runs with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Path,
    Pipe,
}

/// The kinds this backend has.
fn kinds() -> Vec<Kind> {
    if cfg!(feature = "simulator") {
        vec![Kind::Path, Kind::Pipe]
    } else if cfg!(windows) {
        vec![Kind::Pipe]
    } else {
        vec![Kind::Path]
    }
}

/// A name of its own for one scenario, removed when it ends.
struct Scene {
    kind: Kind,
    name: Name,
    directory: Option<PathBuf>,
}

impl Scene {
    fn new(kind: Kind, scenario: &str) -> Self {
        let unique = format!("switchy-{}-{scenario}", std::process::id());
        match kind {
            Kind::Pipe => Self {
                kind,
                name: Name::Pipe(format!(r"\\.\pipe\{unique}")),
                directory: None,
            },
            Kind::Path => {
                // Short: a socket's path has about a hundred bytes.
                let directory = PathBuf::from("/tmp").join(unique);
                create_dir(&directory);
                Self {
                    kind,
                    name: Name::Path(directory.join("s")),
                    directory: Some(directory),
                }
            }
        }
    }

    fn path(&self) -> &PathBuf {
        match &self.name {
            Name::Path(path) => path,
            Name::Pipe(name) => panic!("{name} is a pipe"),
        }
    }
}

impl Drop for Scene {
    fn drop(&mut self) {
        if let Some(directory) = &self.directory {
            remove_dir(directory);
        }
    }
}

#[cfg(feature = "simulator")]
mod files {
    pub use switchy_fs::simulator::sync::{create_dir_all, remove_dir_all, remove_file};
    pub use switchy_fs::simulator::sync::{rename, write};
}
#[cfg(not(feature = "simulator"))]
mod files {
    pub use std::fs::{create_dir_all, remove_dir_all, remove_file, rename, write};
}

fn create_dir(path: &PathBuf) {
    files::create_dir_all(path).expect("the scenario's directory");
}

fn remove_dir(path: &PathBuf) {
    let _ = files::remove_dir_all(path);
}

/// Run `scenario` with each kind of name the backend has.
fn each<F: Future<Output = ()> + 'static>(name: &str, scenario: impl Fn(Scene) -> F) {
    for kind in kinds() {
        println!("{name} with a {kind:?}");
        let runtime = Builder::new().enable_all().build().expect("a runtime");
        let work = scenario(Scene::new(kind, name));
        runtime.block_on(async move { timeout(LIMIT, work).await.expect("in time") });
    }
}

/// A connected pair: the client's end, then the server's.
async fn pair(listener: &Listener, name: &Name) -> (Stream, Stream) {
    let client = Stream::connect(name).await.expect("connect");
    let server = listener.accept().await.expect("accept");
    (client, server)
}

/// What the peer's close reads as: the end, or on some systems a broken connection.
fn is_end(read: &io::Result<usize>) -> bool {
    match read {
        Ok(read) => *read == 0,
        Err(error) => matches!(
            error.kind(),
            io::ErrorKind::BrokenPipe | io::ErrorKind::ConnectionReset
        ),
    }
}

#[test]
fn both_ends_talk() {
    each("talk", |scene| async move {
        let listener = Listener::bind(&scene.name).expect("bind");
        let (mut client, mut server) = pair(&listener, &scene.name).await;
        client.write_all(b"question").await.expect("write");
        let mut bytes = [0; 8];
        server.read_exact(&mut bytes).await.expect("read");
        assert_eq!(&bytes, b"question");
        server.write_all(b"answer").await.expect("write");
        let mut bytes = [0; 6];
        client.read_exact(&mut bytes).await.expect("read");
        assert_eq!(&bytes, b"answer");
    });
}

#[test]
fn an_accept_waits_for_its_client() {
    each("wait", |scene| async move {
        let listener = Listener::bind(&scene.name).expect("bind");
        let name = scene.name.clone();
        let accepting = task::spawn(async move {
            let mut server = listener.accept().await.expect("accept");
            server.read_u8().await.expect("read")
        });
        task::yield_now().await;
        let mut client = Stream::connect(&name).await.expect("connect");
        client.write_all(&[7]).await.expect("write");
        assert_eq!(accepting.await.expect("the server"), 7);
    });
}

#[test]
fn a_client_may_write_before_it_is_accepted() {
    each("early", |scene| async move {
        let listener = Listener::bind(&scene.name).expect("bind");
        let mut client = Stream::connect(&scene.name).await.expect("connect");
        client.write_all(b"early").await.expect("write");
        let mut server = listener.accept().await.expect("accept");
        let mut bytes = [0; 5];
        server.read_exact(&mut bytes).await.expect("read");
        assert_eq!(&bytes, b"early");
    });
}

#[test]
fn a_client_that_left_before_it_was_accepted_does_not_stop_the_next() {
    each("left", |scene| async move {
        let listener = Listener::bind(&scene.name).expect("bind");
        drop(Stream::connect(&scene.name).await.expect("connect"));
        if scene.kind == Kind::Path {
            // It is accepted, and has nothing to say.
            let mut server = listener.accept().await.expect("accept");
            assert!(is_end(&server.read(&mut [0; 1]).await));
        }
        // A pipe's instance is busy with it until the listener accepts again.
        let accepting = task::spawn(async move { listener.accept().await.map(|_| ()) });
        // Kept until it is accepted: one that left too would leave the server waiting.
        let _client = loop {
            match Stream::connect(&scene.name).await {
                Ok(client) => break client,
                Err(error) => assert_eq!(error.raw_os_error(), Some(PIPE_BUSY), "{error}"),
            }
            task::yield_now().await;
        };
        accepting.await.expect("the server").expect("accept");
    });
}

#[test]
fn a_dropped_peer_reads_as_the_end_after_its_data() {
    each("eof", |scene| async move {
        let listener = Listener::bind(&scene.name).expect("bind");
        let (mut client, mut server) = pair(&listener, &scene.name).await;
        client.write_all(b"last").await.expect("write");
        drop(client);
        let mut bytes = [0; 4];
        server.read_exact(&mut bytes).await.expect("read");
        assert_eq!(&bytes, b"last");
        assert!(is_end(&server.read(&mut bytes).await));
    });
}

#[test]
fn writing_to_a_dropped_peer_fails() {
    each("epipe", |scene| async move {
        let listener = Listener::bind(&scene.name).expect("bind");
        let (client, mut server) = pair(&listener, &scene.name).await;
        drop(client);
        let error = server.write_all(b"anyone?").await.expect_err("no reader");
        // Windows says ERROR_NO_DATA, which std calls a broken pipe too.
        assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
    });
}

#[test]
fn a_writer_waits_for_a_reader_that_stopped() {
    each("backpressure", |scene| async move {
        const SIZE: usize = 4 << 20;
        let listener = Listener::bind(&scene.name).expect("bind");
        let (mut client, mut server) = pair(&listener, &scene.name).await;
        let writing = task::spawn(async move {
            let bytes: Vec<u8> = (0..SIZE).map(pattern).collect();
            // In parts: Windows takes one write whole, however large, and then waits.
            for part in bytes.chunks(64 << 10) {
                client.write_all(part).await.expect("write");
            }
            client
        });
        for _ in 0..50 {
            task::yield_now().await;
        }
        assert!(!writing.is_finished(), "nothing holds 4 MiB");
        let mut bytes = vec![0; SIZE];
        server.read_exact(&mut bytes).await.expect("read");
        assert!(bytes.iter().enumerate().all(|(i, b)| *b == pattern(i)));
        drop(writing.await.expect("the writer"));
    });
}

fn pattern(index: usize) -> u8 {
    u8::try_from(index % 251).expect("below 251")
}

#[test]
fn connections_are_independent() {
    each("many", |scene| async move {
        let listener = Listener::bind(&scene.name).expect("bind");
        let mut pairs = Vec::new();
        for _ in 0..5 {
            pairs.push(pair(&listener, &scene.name).await);
        }
        for (index, (client, _)) in (0_u8..).zip(&mut pairs) {
            client.write_all(&[index]).await.expect("write");
        }
        for (index, (_, server)) in (0_u8..5).zip(&mut pairs).rev() {
            assert_eq!(server.read_u8().await.expect("read"), index);
        }
    });
}

#[test]
fn nothing_there_is_not_found() {
    each("missing", |scene| async move {
        let error = Stream::connect(&scene.name).await.expect_err("nothing");
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
    });
}

#[test]
fn a_name_in_use_cannot_be_bound() {
    each("in-use", |scene| async move {
        let _listener = Listener::bind(&scene.name).expect("bind");
        let error = Listener::bind(&scene.name).expect_err("in use");
        let expected = match scene.kind {
            Kind::Path => io::ErrorKind::AddrInUse,
            Kind::Pipe => io::ErrorKind::PermissionDenied,
        };
        assert_eq!(error.kind(), expected);
    });
}

#[test]
fn a_dropped_listener_leaves_a_path_but_not_a_pipe() {
    each("stale", |scene| async move {
        drop(Listener::bind(&scene.name).expect("bind"));
        let error = Stream::connect(&scene.name).await.expect_err("gone");
        match scene.kind {
            Kind::Path => {
                assert_eq!(error.kind(), io::ErrorKind::ConnectionRefused);
                let error = Listener::bind(&scene.name).expect_err("the path is there");
                assert_eq!(error.kind(), io::ErrorKind::AddrInUse);
                files::remove_file(scene.path()).expect("remove");
            }
            Kind::Pipe => assert_eq!(error.kind(), io::ErrorKind::NotFound),
        }
        let listener = Listener::bind(&scene.name).expect("bind again");
        drop(pair(&listener, &scene.name).await);
    });
}

#[test]
fn connections_outlive_their_listener() {
    each("outlive", |scene| async move {
        let listener = Listener::bind(&scene.name).expect("bind");
        let (mut client, mut server) = pair(&listener, &scene.name).await;
        drop(listener);
        client.write_all(&[1]).await.expect("write");
        assert_eq!(server.read_u8().await.expect("read"), 1);
    });
}

#[test]
fn a_dropped_listener_drops_who_waited() {
    each("refused", |scene| async move {
        let listener = Listener::bind(&scene.name).expect("bind");
        let mut client = Stream::connect(&scene.name).await.expect("connect");
        drop(listener);
        assert!(is_end(&client.read(&mut [0; 1]).await));
    });
}

#[test]
fn a_pipe_serves_one_waiting_client_and_keeps_its_name_while_used() {
    each("busy", |scene| async move {
        if scene.kind != Kind::Pipe {
            return;
        }
        let listener = Listener::bind(&scene.name).expect("bind");
        let first = Stream::connect(&scene.name).await.expect("connect");
        let error = Stream::connect(&scene.name).await.expect_err("taken");
        assert_eq!(error.raw_os_error(), Some(PIPE_BUSY));
        let server = listener.accept().await.expect("accept");
        drop(listener);
        let error = Stream::connect(&scene.name)
            .await
            .expect_err("no instance waits");
        assert_eq!(error.raw_os_error(), Some(PIPE_BUSY));
        drop((first, server));
        let error = Stream::connect(&scene.name).await.expect_err("gone");
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
    });
}

#[test]
fn a_path_follows_the_file_system() {
    each("files", |scene| async move {
        if scene.kind != Kind::Path {
            return;
        }
        let listener = Listener::bind(&scene.name).expect("bind");
        // Renamed, the socket answers at its new path only.
        let moved = scene.path().with_file_name("moved");
        files::rename(scene.path(), &moved).expect("rename");
        let error = Stream::connect(&scene.name).await.expect_err("moved away");
        assert_eq!(error.kind(), io::ErrorKind::NotFound);
        drop(pair(&listener, &Name::Path(moved.clone())).await);
        // Removed, its path is free for another while it lives.
        files::remove_file(&moved).expect("remove");
        let other = Listener::bind(&Name::Path(moved.clone())).expect("bind");
        drop(pair(&other, &Name::Path(moved)).await);
        // A file that is no socket refuses.
        files::write(scene.path(), b"plain").expect("write");
        let error = Stream::connect(&scene.name).await.expect_err("a file");
        assert!(
            // macOS says it is not a socket.
            error.kind() == io::ErrorKind::ConnectionRefused || error.raw_os_error() == Some(38),
            "{error:?}"
        );
    });
}

#[test]
fn a_path_reports_its_peers_user() {
    each("peer", |scene| async move {
        let listener = Listener::bind(&scene.name).expect("bind");
        let (client, server) = pair(&listener, &scene.name).await;
        match scene.kind {
            Kind::Path => assert_eq!(
                client.peer_uid().expect("the server's"),
                server.peer_uid().expect("the client's")
            ),
            Kind::Pipe => assert_eq!(
                client.peer_uid().expect_err("no ids").kind(),
                io::ErrorKind::Unsupported
            ),
        }
    });
}

#[test]
fn a_half_closed_path_still_receives() {
    each("half", |scene| async move {
        if scene.kind != Kind::Path {
            return;
        }
        let listener = Listener::bind(&scene.name).expect("bind");
        let (mut client, mut server) = pair(&listener, &scene.name).await;
        client.write_all(b"done").await.expect("write");
        client.shutdown().await.expect("shutdown");
        let mut said = Vec::new();
        server.read_to_end(&mut said).await.expect("read");
        assert_eq!(said, b"done");
        server.write_all(b"ok").await.expect("write");
        let mut bytes = [0; 2];
        client.read_exact(&mut bytes).await.expect("read");
        assert_eq!(&bytes, b"ok");
    });
}

/// A peer closed with data it never read: Linux says so after what it sent is read.
#[test]
fn a_peer_that_closed_with_data_unread() {
    #[cfg(feature = "simulator")]
    let systems = [
        switchy_local_socket::simulator::Personality::Linux,
        switchy_local_socket::simulator::Personality::MacOs,
    ];
    #[cfg(not(feature = "simulator"))]
    let systems = [()];
    for system in systems {
        #[cfg(feature = "simulator")]
        let resets = {
            switchy_local_socket::simulator::set_personality(system);
            system == switchy_local_socket::simulator::Personality::Linux
        };
        #[cfg(not(feature = "simulator"))]
        let resets = {
            let () = system;
            cfg!(target_os = "linux")
        };
        each("unread", |scene| async move {
            if scene.kind != Kind::Path {
                return;
            }
            let listener = Listener::bind(&scene.name).expect("bind");
            let (mut client, mut server) = pair(&listener, &scene.name).await;
            client.write_all(b"unread").await.expect("write");
            server.write_all(b"bye").await.expect("write");
            drop(server);
            let mut bytes = [0; 3];
            client.read_exact(&mut bytes).await.expect("read");
            assert_eq!(&bytes, b"bye");
            let read = client.read(&mut bytes).await;
            if resets {
                let error = read.expect_err("a reset");
                assert_eq!(error.kind(), io::ErrorKind::ConnectionReset);
            } else {
                assert_eq!(read.expect("the end"), 0);
            }
        });
    }
}
