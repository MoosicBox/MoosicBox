//! Entries in files: what lasts, what goes, and what damage does.
#![cfg(feature = "disk")]
#![allow(clippy::unwrap_used)]

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use switchy_fs::simulator::{CrashPolicy, Fault, Filesystem, OpClass, with_filesystem};
use switchy_fs::sync as fs;
use switchy_http_cache::{DiskConfig, DiskStorage, Entry, Storage};
use switchy_http_wire::Headers;

const DIRECTORY: &str = "/cache/http";

fn config() -> DiskConfig {
    DiskConfig {
        directory: PathBuf::from(DIRECTORY),
        disk_bytes: 100_000,
        memory_bytes: 50_000,
    }
}

fn open() -> DiskStorage {
    DiskStorage::open(config()).unwrap()
}

fn on_a_disk<T>(work: impl FnOnce() -> T) -> T {
    let disk = std::sync::Arc::new(Filesystem::new());
    with_filesystem(&disk, work)
}

fn entry(url: &str, body: &[u8], language: Option<&str>) -> Entry {
    let mut headers = Headers::new();
    headers.append("Content-Type", "text/css").unwrap();
    headers.append("X-Bytes", b"\xe9\xff".as_slice()).unwrap();
    headers.append("Set-Thing", "a").unwrap();
    headers.append("Set-Thing", "b").unwrap();
    Entry {
        url: url.to_owned(),
        status: 200,
        headers,
        body: body.to_vec(),
        vary: vec![
            ("accept-language".to_owned(), language.map(str::to_owned)),
            ("x-empty".to_owned(), Some(String::new())),
        ],
        request_time: SystemTime::UNIX_EPOCH + Duration::new(1_700_000_000, 123_456_789),
        response_time: SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_001),
    }
}

fn files() -> Vec<PathBuf> {
    let entries = fs::read_dir_sorted(Path::new(DIRECTORY)).unwrap();
    entries.into_iter().map(|entry| entry.path()).collect()
}

#[test]
fn entries_last_from_one_run_to_the_next() {
    on_a_disk(|| {
        let (en, de) = (
            entry("a", b"hello", Some("en")),
            entry("a", b"hallo", Some("de")),
        );
        let none = entry("b c", b"", None);
        let mut storage = open();
        for entry in [&en, &de, &none] {
            storage.put(entry.clone());
        }
        // (Whether it is written yet or not.)
        assert_eq!(storage.get("a"), [en.clone(), de.clone()]);
        drop(storage);

        let mut storage = open();
        assert_eq!(storage.memory_size(), 0);
        assert_eq!(storage.get("a"), [en.clone(), de]);
        assert_eq!(storage.get("b c"), [none]);
        assert_eq!(storage.get("b"), []);
        assert!(storage.memory_size() > 0);
        drop(storage);

        // Another variant is put to those that are only in the file, or takes the place of one.
        let mut storage = open();
        let newer = entry("a", b"servus", Some("de"));
        storage.put(newer.clone());
        drop(storage);
        assert_eq!(open().get("a"), [en, newer]);
        assert_eq!(files().len(), 2);
    });
}

#[test]
fn what_is_removed_is_gone_at_once_and_for_good() {
    on_a_disk(|| {
        let mut storage = open();
        for url in ["a", "b", "c"] {
            storage.put(entry(url, b"x", None));
        }
        drop(storage);
        let mut storage = open();
        storage.remove("a");
        assert_eq!(storage.get("a"), []);
        drop(storage);
        let mut storage = open();
        assert_eq!(storage.get("a"), []);
        assert_eq!(storage.get("b").len(), 1);
        storage.put(entry("d", b"x", None));
        storage.clear();
        for url in ["b", "c", "d"] {
            assert_eq!(storage.get(url), [], "{url}");
        }
        storage.put(entry("e", b"x", None));
        assert_eq!(storage.get("e").len(), 1);
        storage.flush();
        assert_eq!(files().len(), 1);
        drop(storage);
        assert_eq!(open().get("e").len(), 1);
    });
}

#[test]
fn what_was_not_used_for_longest_goes_first() {
    on_a_disk(|| {
        let body = vec![7; 9_000];
        let mut storage = open();
        for n in 0..10 {
            storage.put(entry(&format!("{n}"), &body, None));
            storage.flush();
        }
        assert_eq!(storage.get("0").len(), 1);
        for n in 10..13 {
            storage.put(entry(&format!("{n}"), &body, None));
            storage.flush();
        }
        drop(storage);
        let mut storage = open();
        let left: Vec<usize> = (0..13)
            .filter(|n| !storage.get(&format!("{n}")).is_empty())
            .collect();
        assert!(left.contains(&0) && !left.contains(&1), "{left:?}");
        assert_eq!(left.len(), 10);
        // A smaller limit holds from the start on.
        drop(storage);
        let storage = DiskStorage::open(DiskConfig {
            disk_bytes: 20_000,
            ..config()
        })
        .unwrap();
        drop(storage);
        assert_eq!(files().len(), 2);
    });
}

#[test]
fn one_that_is_too_large_does_not_leave_the_older_one() {
    on_a_disk(|| {
        let mut storage = open();
        storage.put(entry("a", b"old", None));
        storage.flush();
        storage.put(entry("a", &vec![1; 60_000], None));
        assert_eq!(storage.get("a"), []);
        drop(storage);
        assert_eq!(open().get("a"), []);
        assert_eq!(files().len(), 0);
    });
}

#[test]
fn a_damaged_file_counts_as_missing() {
    on_a_disk(|| {
        let whole = entry("a", b"the body", Some("en"));
        let mut storage = open();
        storage.put(whole.clone());
        drop(storage);
        let file = files().remove(0);
        let bytes = fs::read(&file).unwrap();
        for at in 0..bytes.len() {
            fs::write(&file, &bytes[..at]).unwrap();
            assert_eq!(open().get("a"), [], "cut at {at}");
            let mut damaged = bytes.clone();
            damaged[at] ^= 0x10;
            fs::write(&file, &damaged).unwrap();
            assert_eq!(open().get("a"), [], "damaged at {at}");
        }
        let mut longer = bytes.clone();
        longer.push(0);
        fs::write(&file, &longer).unwrap();
        assert_eq!(open().get("a"), []);
        fs::write(&file, &bytes).unwrap();
        assert_eq!(open().get("a"), [whole]);
        // One of another URL under this name, and what a crash left.
        let other = file.with_file_name(format!("{:032x}.http", 0));
        fs::rename(&file, &other).unwrap();
        fs::write(file.with_extension("part"), b"half").unwrap();
        let mut storage = open();
        assert_eq!(storage.get("a"), []);
        storage.put(entry("a", b"new", None));
        drop(storage);
        assert_eq!(files().len(), 2);
        assert_eq!(open().get("a")[0].body, b"new");
    });
}

#[test]
fn only_the_owner_can_read_the_files() {
    on_a_disk(|| {
        open().put(entry("a", b"x", None));
        let mode = fs::metadata(&files()[0]).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    });
}

/// After a power loss each URL has all of what was put for it at some time, or nothing.
#[test]
fn a_power_loss_leaves_whole_entries_or_none() {
    let disk = std::sync::Arc::new(Filesystem::new());
    with_filesystem(&disk, || {
        let body = |url: usize, round: usize| vec![u8::try_from(url * 20 + round).unwrap(); 3_000];
        let mut found = 0;
        for round in 0..12 {
            let mut storage = open();
            for url in 0..5 {
                storage.put(entry(&format!("{url}"), &body(url, round), None));
            }
            storage.flush();
            disk.crash(&CrashPolicy::power_loss());
            drop(storage);
            let mut storage = open();
            for url in 0..5 {
                for entry in storage.get(&format!("{url}")) {
                    found += 1;
                    assert!((0..=round).any(|round| entry.body == body(url, round)));
                }
            }
        }
        assert!(found > 0);
    });
}

#[test]
fn a_full_disk_costs_only_the_entry() {
    let disk = std::sync::Arc::new(Filesystem::new());
    with_filesystem(&disk, || {
        let mut storage = open();
        storage.put(entry("a", b"old", None));
        storage.put(entry("b", b"b", None));
        storage.flush();
        for class in [OpClass::Write, OpClass::Rename] {
            disk.inject_fault(class, Fault::NoSpace);
            storage.put(entry("a", b"new", None));
            storage.flush();
            assert_eq!(files().len(), 1, "{class:?}");
        }
        drop(storage);
        let mut storage = open();
        assert_eq!(storage.get("a"), []);
        assert_eq!(storage.get("b").len(), 1);
    });
}
