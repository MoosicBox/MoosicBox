//! Sends `log` records to Android's logcat under the tag `HyperChad`.

use std::ffi::CString;

#[cfg(target_os = "android")]
#[link(name = "log")]
unsafe extern "C" {
    fn __android_log_write(
        priority: libc::c_int,
        tag: *const libc::c_char,
        text: *const libc::c_char,
    ) -> libc::c_int;
}

struct Logcat;

impl log::Log for Logcat {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.level() <= log::Level::Info || metadata.target().starts_with("hyperchad")
    }

    fn log(&self, record: &log::Record<'_>) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let Ok(text) = CString::new(format!("{}: {}", record.target(), record.args())) else {
            return;
        };
        write(record.level(), &text);
    }

    fn flush(&self) {}
}

#[cfg(target_os = "android")]
fn write(level: log::Level, text: &CString) {
    // Android's priorities: VERBOSE 2, DEBUG 3, INFO 4, WARN 5, ERROR 6.
    let priority = match level {
        log::Level::Trace => 2,
        log::Level::Debug => 3,
        log::Level::Info => 4,
        log::Level::Warn => 5,
        log::Level::Error => 6,
    };
    // SAFETY: both strings are NUL-terminated and outlive the call.
    unsafe {
        __android_log_write(priority, c"HyperChad".as_ptr(), text.as_ptr());
    }
}

#[cfg(not(target_os = "android"))]
fn write(level: log::Level, text: &CString) {
    eprintln!("[{level}] {}", text.to_string_lossy());
}

static LOGGER: Logcat = Logcat;

/// Installs the logcat logger once; later calls do nothing.
pub fn init() {
    if log::set_logger(&LOGGER).is_ok() {
        log::set_max_level(log::LevelFilter::Debug);
    }
}
