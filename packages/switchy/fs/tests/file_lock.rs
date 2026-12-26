//! Participating owners contend on opened file identity.
#![cfg(all(feature = "sync", any(feature = "std", feature = "simulator")))]

#[test]
fn lock_contends_across_rename_and_releases_on_drop() {
    use switchy_fs::sync::{File, rename_file, write};
    let root = switchy_fs::temp_dir::TempDir::new().unwrap();
    let path = root.path().join("owner");
    let moved = root.path().join("moved");
    write(&path, b"lock").unwrap();
    let guard = File::open(&path).unwrap().try_lock_exclusive().unwrap();
    let contender = File::open(&path).unwrap();
    std::thread::spawn(move || {
        let result = contender.try_lock_exclusive();
        assert!(matches!(result, Err(error) if error.kind() == std::io::ErrorKind::WouldBlock));
    })
    .join()
    .unwrap();
    let result = File::open(&path).unwrap().try_lock_exclusive();
    assert!(matches!(result, Err(error) if error.kind() == std::io::ErrorKind::WouldBlock));
    rename_file(&path, &moved).unwrap();
    let result = File::open(&moved).unwrap().try_lock_exclusive();
    assert!(matches!(result, Err(error) if error.kind() == std::io::ErrorKind::WouldBlock));
    std::thread::spawn(move || drop(guard)).join().unwrap();
    let _next = File::open(&moved).unwrap().try_lock_exclusive().unwrap();
}

/// A waiting lock is taken only once its holder lets go, and then sees what the holder
/// wrote.
#[cfg(feature = "simulator")]
#[test]
fn a_simulated_lock_waits_for_its_holder() {
    use std::sync::Arc;

    use switchy_fs::simulator::{Filesystem, sync as fs, with_filesystem};
    use switchy_thread::{
        simulator::{Config, run_with},
        thread,
    };

    for seed in 0..50 {
        run_with(Config::random(), seed, || {
            let filesystem = Arc::new(Filesystem::default());
            let (holder, waiter) = with_filesystem(&filesystem, || {
                fs::write("/lock", b"held").unwrap();
                let holder = fs::File::open("/lock").unwrap();
                holder.lock().unwrap();
                (holder, fs::File::open("/lock").unwrap())
            });
            let theirs = Arc::clone(&filesystem);
            let waiting = thread::spawn(move || {
                waiter.lock().unwrap();
                with_filesystem(&theirs, || fs::read("/lock").unwrap())
            });
            thread::sleep(std::time::Duration::from_millis(20));
            with_filesystem(&filesystem, || fs::write("/lock", b"done").unwrap());
            drop(holder);
            assert_eq!(waiting.join().unwrap(), b"done", "seed {seed}");
        })
        .result
        .unwrap();
    }
}

/// The same with the operating system's locks. However late the waiter starts, it can
/// only see what was written before the lock was released.
#[cfg(feature = "std")]
#[test]
fn a_native_lock_waits_for_its_holder() {
    use switchy_fs::standard::sync as fs;

    let root = switchy_fs::standard::temp_dir::TempDir::new().unwrap();
    let (lock, data) = (root.path().join("lock"), root.path().join("data"));
    fs::write(&lock, b"").unwrap();
    fs::write(&data, b"held").unwrap();
    let holder = fs::File::open(&lock).unwrap();
    holder.lock().unwrap();
    let waiter = fs::File::open(&lock).unwrap();
    let read = data.clone();
    let waiting = std::thread::spawn(move || {
        waiter.lock().unwrap();
        fs::read(read).unwrap()
    });
    fs::write(&data, b"done").unwrap();
    drop(holder);
    assert_eq!(waiting.join().unwrap(), b"done");
}

/// A FIFO with no writer would hang a plain open for reading forever.
#[cfg(all(unix, feature = "std"))]
#[test]
fn a_nonblocking_open_does_not_wait_for_a_fifo() {
    use switchy_fs::{FileKind, standard::sync as fs, sync::OpenOptions};

    let root = switchy_fs::standard::temp_dir::TempDir::new().unwrap();
    let path = root.path().join("fifo");
    let made = std::process::Command::new("mkfifo")
        .arg(&path)
        .status()
        .unwrap();
    assert!(made.success());
    let options = OpenOptions::new().read(true).nonblocking(true);
    let by_path = fs::File::open_with(&path, &options).unwrap();
    let in_directory = fs::Dir::open(root.path())
        .unwrap()
        .open_file_at("fifo", &options)
        .unwrap();
    for file in [by_path, in_directory] {
        assert_eq!(file.metadata().unwrap().kind(), FileKind::Other);
    }
}
