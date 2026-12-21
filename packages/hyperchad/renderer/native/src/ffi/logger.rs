//! Sends `log` records where the platform shows them: logcat on Android,
//! standard error elsewhere (which Xcode's console and
//! `xcrun simctl launch --console` show on iOS).

struct Logger;

#[cfg(target_os = "android")]
unsafe extern "C" {
    fn __android_log_write(
        priority: i32,
        tag: *const std::ffi::c_char,
        text: *const std::ffi::c_char,
    ) -> i32;
}

impl log::Log for Logger {
    fn enabled(&self, metadata: &log::Metadata<'_>) -> bool {
        metadata.level() <= log::Level::Info || metadata.target().starts_with("hyperchad")
    }

    fn log(&self, record: &log::Record<'_>) {
        if !self.enabled(record.metadata()) {
            return;
        }
        #[cfg(target_os = "android")]
        {
            let priority = match record.level() {
                log::Level::Error => 6,
                log::Level::Warn => 5,
                log::Level::Info => 4,
                log::Level::Debug => 3,
                log::Level::Trace => 2,
            };
            let text = format!("{}: {}", record.target(), record.args()).replace('\0', " ");
            if let Ok(text) = std::ffi::CString::new(text) {
                // SAFETY: both strings are NUL-terminated and outlive the call.
                unsafe { __android_log_write(priority, c"HyperChad".as_ptr(), text.as_ptr()) };
            }
        }
        #[cfg(not(target_os = "android"))]
        eprintln!(
            "HyperChad [{}] {}: {}",
            record.level(),
            record.target(),
            record.args()
        );
    }

    fn flush(&self) {}
}

static LOGGER: Logger = Logger;

/// Installs the logger once; later calls do nothing (as does a call after the
/// app installed its own).
pub fn init() {
    if log::set_logger(&LOGGER).is_ok() {
        log::set_max_level(log::LevelFilter::Debug);
    }
}
