//! Daily files rotate on worker writes, using UTC rather than producer time.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::SystemTime;
use switchy_fs::sync::{File, OpenOptions};
use switchy_time::calendar::{Date, UtcDateTime};

/// The UTC calendar day `at` falls on.
fn utc_day(at: SystemTime) -> Date {
    UtcDateTime::from(at).date()
}

/// The file a day's logs go to: `{prefix}.{YYYY-MM-DD}`, or the bare date without a prefix.
fn file_name(prefix: &str, day: Date) -> String {
    if prefix.is_empty() {
        day.to_string()
    } else {
        format!("{prefix}.{day}")
    }
}

pub struct DailyFile {
    dir: PathBuf,
    prefix: String,
    day: Date,
    file: File,
}

impl DailyFile {
    pub(super) fn new(dir: &Path, prefix: &str) -> Self {
        let day = utc_day(switchy_time::now());
        Self {
            dir: dir.into(),
            prefix: prefix.into(),
            day,
            file: open(dir, prefix, day).expect("initializing rolling file appender failed"),
        }
    }

    fn rotate(&mut self, day: Date) {
        if day <= self.day {
            return;
        }
        // Advance even on open failure: keep writing the old file until the next day.
        self.day = day;
        match open(&self.dir, &self.prefix, day) {
            Ok(next) => {
                if let Err(err) = self.file.flush() {
                    switchy_process::eprintln!("Couldn't flush previous writer: {err}");
                }
                self.file = next;
            }
            Err(err) => switchy_process::eprintln!("Couldn't create writer for logs: {err}"),
        }
    }
}

fn open(dir: &Path, prefix: &str, day: Date) -> io::Result<File> {
    let path = dir.join(file_name(prefix, day));
    let options = || OpenOptions::new().create(true).append(true);
    options().open(&path).or_else(|_| {
        if let Some(parent) = path.parent() {
            switchy_fs::sync::create_dir_all(parent)?;
        }
        options().open(path)
    })
}

impl Write for DailyFile {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.rotate(utc_day(switchy_time::now()));
        self.file.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, UNIX_EPOCH};

    /// The exact names log files get, pinned before the calendar code changed hands.
    #[test]
    fn file_names_follow_the_utc_day() {
        let cases: &[(u64, &str, &str)] = &[
            (0, "bmux.log", "bmux.log.1970-01-01"),
            (86_399, "bmux.log", "bmux.log.1970-01-01"),
            (86_400, "bmux.log", "bmux.log.1970-01-02"),
            (951_782_400, "app", "app.2000-02-29"),
            (1_709_164_799, "app", "app.2024-02-28"),
            (1_709_164_800, "app", "app.2024-02-29"),
            (1_796_083_199, "bmux.log", "bmux.log.2026-11-30"),
            (1_796_083_200, "bmux.log", "bmux.log.2026-12-01"),
            (1_798_761_599, "", "2026-12-31"),
            (1_798_761_600, "", "2027-01-01"),
            (4_107_542_400, "x", "x.2100-03-01"),
            (253_402_300_799, "late", "late.9999-12-31"),
        ];
        for &(secs, prefix, expected) in cases {
            let day = utc_day(UNIX_EPOCH + Duration::from_secs(secs));
            assert_eq!(file_name(prefix, day), expected, "at {secs}s");
        }
        // Windows counts system time in 100ns steps, so step back by a whole one.
        let before_epoch = utc_day(UNIX_EPOCH - Duration::from_micros(1));
        assert_eq!(file_name("bmux.log", before_epoch), "bmux.log.1969-12-31");
    }

    #[test]
    fn empty_prefix_and_failed_roll_forward() {
        let dir = tempfile::tempdir().unwrap();
        let mut sink = DailyFile::new(dir.path(), "");
        let today = sink.day;
        let tomorrow = today.next_day().unwrap();
        let blocked = dir.path().join(tomorrow.to_string());
        std::fs::create_dir(&blocked).unwrap();
        sink.rotate(tomorrow);
        std::fs::remove_dir(&blocked).unwrap();
        sink.rotate(tomorrow); // no retry on the failed date
        sink.file.write_all(b"fallback").unwrap();
        let later = tomorrow.next_day().unwrap();
        sink.rotate(later);
        sink.rotate(today); // backwards clock must not reopen old file
        sink.file.write_all(b"new").unwrap();
        assert_eq!(
            std::fs::read(dir.path().join(today.to_string())).unwrap(),
            b"fallback"
        );
        assert!(!blocked.exists());
        assert_eq!(
            std::fs::read(dir.path().join(later.to_string())).unwrap(),
            b"new"
        );
    }
}
