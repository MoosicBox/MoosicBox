//! Entries in files: [`DiskStorage`].
//!
//! Each URL has one file, which is written anew as a whole when something of it changes. A
//! thread of the storage's own writes and removes them, so that nobody waits for that; what
//! still waits for it is answered from memory, and is never older than what was put last.
//!
//! A file that is cut short, damaged or of another version of this format counts as missing.
//! It holds the URL it is of, which is checked, so two URLs whose names are the same by
//! accident only take each other's place.
//!
//! Only the owner can read the files (where files have modes): they tell what somebody
//! visited. Several storages, also of several processes, can use one directory; each
//! keeps to its limit by what it knows is there.

mod format;

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use switchy_fs::sync as fs;
use switchy_thread::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use switchy_thread::thread::{Builder, JoinHandle};

use crate::policy::Entry;
use crate::storage::{MemoryStorage, Storage};

const FILE_ENDING: &str = ".http";
/// (Of files that are being written; those found at the start were left by a crash.)
const UNFINISHED_ENDING: &str = ".part";

/// What a [`DiskStorage`] may take, and where.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskConfig {
    /// The directory of the files. It is created if it is missing, and nothing else should
    /// be in it.
    pub directory: PathBuf,
    /// The most that the files may take. What was not used for longest goes first.
    pub disk_bytes: u64,
    /// The most that entries in memory may take; those that wait to be written may take
    /// as much again.
    pub memory_bytes: usize,
}

/// A [`Storage`] of files, with the entries used last in memory too.
#[derive(Debug)]
pub struct DiskStorage {
    memory: MemoryStorage,
    config: DiskConfig,
    queue: Arc<Queue>,
    writer: Option<JoinHandle<()>>,
}

/// The name of a URL's file, without its ending.
type Name = String;

/// What is to become of a file.
#[derive(Debug, Clone)]
enum Change {
    Write(Arc<Vec<u8>>),
    Remove,
}

#[derive(Debug, Default)]
struct Queue {
    state: Mutex<Waiting>,
    changed: Condvar,
}

/// What the writer has yet to do.
#[derive(Debug, Default)]
struct Waiting {
    /// With the number of the change, by which the writer sees whether it is still the last.
    /// A change stays here until it is done.
    changes: BTreeMap<Name, (u64, Change)>,
    /// The bytes of the changes.
    bytes: usize,
    /// How many there were.
    count: u64,
    /// The files that were used since the writer looked.
    used: BTreeSet<Name>,
    /// All files that are there are to go, before any of the changes.
    clears: bool,
    /// The writer is to end when it has done all.
    ends: bool,
    /// The writer is at something.
    is_busy: bool,
}

impl Queue {
    fn lock(&self) -> MutexGuard<'_, Waiting> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Waiting {
    fn set(&mut self, name: Name, change: Change) {
        self.count += 1;
        self.bytes += change.len();
        if let Some((_, old)) = self.changes.insert(name, (self.count, change)) {
            self.bytes -= old.len();
        }
    }

    /// The change with this number is done; a later one of the same file is not.
    fn finish(&mut self, name: &str, number: u64) {
        if self.changes.get(name).is_some_and(|c| c.0 == number)
            && let Some((_, change)) = self.changes.remove(name)
        {
            self.bytes -= change.len();
        }
    }

    fn is_idle(&self) -> bool {
        self.changes.is_empty() && !self.clears && !self.is_busy
    }
}

impl Change {
    fn len(&self) -> usize {
        match self {
            Self::Write(bytes) => bytes.len(),
            Self::Remove => 0,
        }
    }
}

impl DiskStorage {
    /// A storage with what is in the directory of `config`.
    ///
    /// # Errors
    ///
    /// * The directory cannot be created.
    /// * The thread that writes cannot be started.
    pub fn open(config: DiskConfig) -> std::io::Result<Self> {
        fs::create_dir_all(&config.directory)?;
        let queue = Arc::new(Queue::default());
        let writer = Writer {
            directory: config.directory.clone(),
            limit: config.disk_bytes,
            files: Files::default(),
        };
        let writer = {
            let queue = Arc::clone(&queue);
            Builder::new()
                .name("http-cache".to_owned())
                .spawn(move || writer.run(&queue))?
        };
        Ok(Self {
            memory: MemoryStorage::new(config.memory_bytes),
            config,
            queue,
            writer: Some(writer),
        })
    }

    /// The bytes that entries in memory take.
    #[must_use]
    pub const fn memory_size(&self) -> usize {
        self.memory.size()
    }

    /// Waits until all that was put and removed is so in the directory.
    pub fn flush(&self) {
        let mut waiting = self.queue.lock();
        while !waiting.is_idle() {
            waiting = (self.queue.changed.wait(waiting)).unwrap_or_else(PoisonError::into_inner);
        }
        drop(waiting);
    }

    /// What is stored for `url` outside of the memory.
    fn load(&self, url: &str, name: &str) -> Vec<Entry> {
        let waiting = self.queue.lock();
        let change = waiting.changes.get(name).map(|(_, change)| change.clone());
        let clears = waiting.clears;
        drop(waiting);
        let bytes = match change {
            Some(Change::Write(bytes)) => return format::decode(&bytes, url).unwrap_or_default(),
            Some(Change::Remove) => return Vec::new(),
            None if clears => return Vec::new(),
            None => fs::read(file(&self.config.directory, name)),
        };
        let Ok(bytes) = bytes else {
            return Vec::new();
        };
        // (Whatever is there instead is replaced when the URL is stored again.)
        format::decode(&bytes, url).unwrap_or_default()
    }

    fn change(&self, name: Name, change: Change) {
        self.queue.lock().set(name, change);
        self.queue.changed.notify_all();
    }

    /// Entries that are larger are not kept in a file: they would push out many others.
    const fn largest(&self) -> u64 {
        self.config.disk_bytes / 8
    }
}

impl Storage for DiskStorage {
    fn get(&mut self, url: &str) -> Vec<Entry> {
        let name = format::name_of(url);
        let mut entries = self.memory.get(url);
        if entries.is_empty() {
            entries = self.load(url, &name);
            for entry in &entries {
                self.memory.put(entry.clone());
            }
        }
        if !entries.is_empty() {
            // (The writer needs not be woken for that.)
            self.queue.lock().used.insert(name);
        }
        entries
    }

    fn put(&mut self, entry: Entry) {
        let name = format::name_of(&entry.url);
        if self.memory.peek(&entry.url).is_empty() {
            for other in self.load(&entry.url, &name) {
                self.memory.put(other);
            }
        }
        let others = self.memory.peek(&entry.url);
        let mut entries: Vec<&Entry> = others.iter().filter(|e| e.vary != entry.vary).collect();
        entries.push(&entry);
        let size = format::size_of(&entries);
        let is_kept = u64::try_from(size).is_ok_and(|size| size <= self.largest())
            && self.queue.lock().bytes.saturating_add(size) <= self.config.memory_bytes;
        // One that is not kept must not leave the older one there.
        let change = if is_kept {
            Change::Write(Arc::new(format::encode(&entry.url, &entries)))
        } else {
            Change::Remove
        };
        self.change(name, change);
        self.memory.put(entry);
    }

    fn remove(&mut self, url: &str) {
        self.memory.remove(url);
        self.change(format::name_of(url), Change::Remove);
    }

    fn clear(&mut self) {
        self.memory.clear();
        let mut waiting = self.queue.lock();
        waiting.changes.clear();
        waiting.used.clear();
        waiting.bytes = 0;
        waiting.clears = true;
        drop(waiting);
        self.queue.changed.notify_all();
    }
}

/// Everything is in the directory afterwards.
impl Drop for DiskStorage {
    fn drop(&mut self) {
        self.queue.lock().ends = true;
        self.queue.changed.notify_all();
        if let Some(writer) = self.writer.take() {
            let _ = writer.join();
        }
    }
}

fn file(directory: &Path, name: &str) -> PathBuf {
    directory.join(format!("{name}{FILE_ENDING}"))
}

/// The files that are there, in the order they were used in.
#[derive(Debug, Default)]
struct Files {
    by_name: BTreeMap<Name, (u64, u64)>,
    by_use: BTreeMap<u64, Name>,
    uses: u64,
    bytes: u64,
}

impl Files {
    fn add(&mut self, name: Name, size: u64) {
        self.forget(&name);
        self.uses += 1;
        self.bytes += size;
        self.by_use.insert(self.uses, name.clone());
        self.by_name.insert(name, (self.uses, size));
    }

    fn forget(&mut self, name: &str) {
        if let Some((used, size)) = self.by_name.remove(name) {
            self.by_use.remove(&used);
            self.bytes -= size;
        }
    }

    fn use_again(&mut self, name: Name) {
        if let Some((_, size)) = self.by_name.get(&name) {
            let size = *size;
            self.add(name, size);
        }
    }

    fn oldest(&self) -> Option<Name> {
        self.by_use.values().next().cloned()
    }
}

/// What is to be done next.
enum Task {
    RemoveAll,
    /// With the number of the change.
    Make(Name, u64, Change),
}

/// What the thread of a storage does.
struct Writer {
    directory: PathBuf,
    limit: u64,
    files: Files,
}

impl Writer {
    fn run(mut self, queue: &Queue) {
        self.find_files();
        self.make_room();
        while let Some(task) = self.next(queue) {
            match &task {
                Task::RemoveAll => self.remove_all(),
                Task::Make(name, _, change) => self.make(name, change),
            }
            let mut waiting = queue.lock();
            waiting.is_busy = false;
            match task {
                Task::RemoveAll => waiting.clears = false,
                Task::Make(name, number, _) => waiting.finish(&name, number),
            }
            drop(waiting);
            queue.changed.notify_all();
        }
    }

    /// Waits for something to do; `None` when nothing will come any more.
    fn next(&mut self, queue: &Queue) -> Option<Task> {
        let mut waiting = queue.lock();
        let task = loop {
            for name in std::mem::take(&mut waiting.used) {
                self.files.use_again(name);
            }
            let first = (waiting.changes.iter()).min_by_key(|(_, (number, _))| *number);
            if waiting.clears {
                break Some(Task::RemoveAll);
            } else if let Some((name, (number, change))) = first {
                break Some(Task::Make(name.clone(), *number, change.clone()));
            } else if waiting.ends {
                break None;
            }
            waiting = (queue.changed.wait(waiting)).unwrap_or_else(PoisonError::into_inner);
        };
        waiting.is_busy = task.is_some();
        drop(waiting);
        task
    }

    /// Finds what earlier runs left.
    fn find_files(&mut self) {
        let Ok(entries) = fs::read_dir_sorted(&self.directory) else {
            return;
        };
        let mut found = Vec::new();
        for entry in entries {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };
            if name.ends_with(UNFINISHED_ENDING) {
                let _ = fs::remove_file(&path);
            } else if let Some(name) = name.strip_suffix(FILE_ENDING)
                && let Ok(metadata) = fs::metadata(&path)
            {
                let written = metadata.modified().unwrap_or(SystemTime::UNIX_EPOCH);
                found.push((written, name.to_owned(), metadata.len()));
            }
        }
        found.sort();
        for (_, name, size) in found {
            self.files.add(name, size);
        }
    }

    fn make(&mut self, name: &str, change: &Change) {
        if let Change::Write(bytes) = change
            && self.write(name, bytes).is_ok()
        {
            let size = u64::try_from(bytes.len()).unwrap_or(u64::MAX);
            self.files.add(name.to_owned(), size);
            self.make_room();
        } else {
            // (Also if it could not be written: the older one must not be used.)
            self.remove(name);
        }
    }

    /// Writes a file so that it is there as a whole or not at all.
    fn write(&self, name: &str, bytes: &[u8]) -> std::io::Result<()> {
        let unfinished = (self.directory).join(format!("{name}{UNFINISHED_ENDING}"));
        let mut options = fs::OpenOptions::new().write(true).create_new(true);
        if cfg!(unix) {
            options = options.mode(0o600);
        }
        let mut out = options.open(&unfinished)?;
        let done = (out.write_all(bytes))
            .and_then(|()| out.flush())
            .and_then(|()| {
                drop(out);
                fs::rename(&unfinished, file(&self.directory, name))
            });
        if done.is_err() {
            let _ = fs::remove_file(&unfinished);
        }
        done
    }

    fn remove(&mut self, name: &str) {
        self.files.forget(name);
        let _ = fs::remove_file(file(&self.directory, name));
    }

    fn remove_all(&mut self) {
        // (Others may have added some.)
        self.files = Files::default();
        self.find_files();
        while let Some(name) = self.files.oldest() {
            self.remove(&name);
        }
    }

    fn make_room(&mut self) {
        while self.files.bytes > self.limit
            && let Some(name) = self.files.oldest()
        {
            self.remove(&name);
        }
    }
}
