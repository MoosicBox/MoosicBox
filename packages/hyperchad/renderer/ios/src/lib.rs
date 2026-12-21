//! The iOS host for `HyperChad` apps.
//!
//! The app's routes, layout and actions run in Rust on the shared native runtime
//! (`hyperchad_renderer_native::session`); an iOS toolkit (the bundled `UIKit`
//! toolkit, or `SwiftUI`, Flutter, ...) mirrors the result with real iOS views. The
//! two speak the native protocol through a small C interface, declared for Swift
//! in `toolkit/uikit/Sources/CHyperChad/include/hyperchad.h`, which an app's
//! static library exports with [`export_app!`]:
//!
//! ```rust,ignore
//! use hyperchad_renderer_ios::{AppConfig, AppEnvironment, AppRoutes};
//!
//! hyperchad_renderer_ios::export_app!(|_env: &AppEnvironment| AppConfig {
//!     routes: AppRoutes::Bundled(my_app::router()),
//!     initial_route: "/".to_owned(),
//!     background: None,
//!     live: None,
//!     responsive_triggers: std::collections::BTreeMap::new(),
//! });
//! ```
//!
//! The toolkit watches the session's wake descriptor on its frame thread, calls
//! `hyperchad_frame`, applies the returned frame to its views on the main thread
//! and passes user input back with `hyperchad_input` from any thread.

#![cfg_attr(feature = "fail-on-warnings", deny(warnings))]
#![warn(clippy::all, clippy::pedantic, clippy::nursery, clippy::cargo)]
#![allow(clippy::multiple_crate_versions)]

pub mod logger;
pub mod text;

use std::ffi::{CStr, c_char, c_void};
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, PoisonError};

use hyperchad_renderer_native::session::MOBILE_CALCULATOR_DEFAULTS;
pub use hyperchad_renderer_native::session::{AppConfig, AppRoutes, InputQueue};
use hyperchad_transformer::layout::calc::Calculator;
use text::IosFontMetrics;
pub use text::MeasureFn;

/// An iOS app window.
pub type Session = hyperchad_renderer_native::session::Session<IosFontMetrics>;

/// What the platform tells an app when it starts.
#[derive(Clone, Debug)]
pub struct AppEnvironment {
    /// The app's private data directory (Application Support), for state it keeps
    /// across launches (such as a remote origin's cookie file).
    pub data_dir: PathBuf,
}

/// Bytes handed to the toolkit, which frees them with [`bytes_free`].
#[repr(C)]
#[derive(Debug)]
pub struct HyperChadBytes {
    /// The first byte, or null when there are none.
    pub ptr: *mut u8,
    /// How many bytes.
    pub len: usize,
    /// The allocation's capacity (for freeing).
    pub capacity: usize,
}

impl HyperChadBytes {
    const fn empty() -> Self {
        Self {
            ptr: std::ptr::null_mut(),
            len: 0,
            capacity: 0,
        }
    }

    fn from_vec(bytes: Vec<u8>) -> Self {
        let mut bytes = std::mem::ManuallyDrop::new(bytes);
        Self {
            ptr: bytes.as_mut_ptr(),
            len: bytes.len(),
            capacity: bytes.capacity(),
        }
    }
}

/// What a handle the toolkit holds points to. Input goes to the queue, so the
/// main thread never waits for a frame the frame thread is running.
pub struct Handle {
    session: Mutex<Session>,
    inputs: InputQueue,
}

impl Handle {
    fn session(&self) -> MutexGuard<'_, Session> {
        self.session.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// `hyperchad_create`: starts the app `app` builds and returns its handle, or
/// null if it could not start (the reason is logged).
///
/// # Safety
///
/// `data_dir` must be a NUL-terminated UTF-8 path; `measure` must be callable
/// from any thread with `measure_context` until [`destroy`], as
/// [`IosFontMetrics::new`] requires.
pub unsafe fn create(
    data_dir: *const c_char,
    measure: MeasureFn,
    measure_context: *mut c_void,
    app: impl FnOnce(&AppEnvironment) -> AppConfig,
) -> *mut Handle {
    logger::init();
    if data_dir.is_null() {
        log::error!("hyperchad ios: no data directory");
        return std::ptr::null_mut();
    }
    // SAFETY: the caller passes a NUL-terminated string.
    let data_dir = unsafe { CStr::from_ptr(data_dir) };
    let environment = AppEnvironment {
        data_dir: PathBuf::from(data_dir.to_string_lossy().into_owned()),
    };
    // SAFETY: forwarded from the caller.
    let metrics = unsafe { IosFontMetrics::new(measure, measure_context) };
    match Session::new(
        app(&environment),
        // UIKit's scroll indicators overlay the content: no gutter.
        Calculator::new(metrics, MOBILE_CALCULATOR_DEFAULTS).with_scrollbar_size(0.0),
    ) {
        Ok(session) => {
            let inputs = session.input_queue();
            Box::into_raw(Box::new(Handle {
                session: Mutex::new(session),
                inputs,
            }))
        }
        Err(error) => {
            log::error!("hyperchad ios: {error}");
            std::ptr::null_mut()
        }
    }
}

/// The handle behind a pointer the toolkit holds.
///
/// # Safety
///
/// `handle` must come from [`create`] and not have been passed to [`destroy`].
const unsafe fn handle<'a>(handle: *const Handle) -> Option<&'a Handle> {
    // SAFETY: the caller guarantees `handle` is null or a live `create` result.
    unsafe { handle.as_ref() }
}

/// `hyperchad_wake_fd`: the descriptor to watch for wakes, or -1.
///
/// # Safety
///
/// `value` must be a live handle.
#[must_use]
pub unsafe fn wake_fd(value: *const Handle) -> i32 {
    // SAFETY: forwarded from the caller.
    unsafe { handle(value) }.map_or(-1, |handle| handle.session().wake_fd())
}

/// `hyperchad_input`: one encoded input, applied by the next frame. Safe to call
/// from any thread, including while another runs a frame. False if `bytes` is
/// not a valid input.
///
/// # Safety
///
/// `value` must be a live handle and `bytes` must point to `len` readable bytes.
pub unsafe fn input(value: *const Handle, bytes: *const u8, len: usize) -> bool {
    // SAFETY: forwarded from the caller.
    let Some(handle) = (unsafe { handle(value) }) else {
        return false;
    };
    if bytes.is_null() {
        return false;
    }
    // SAFETY: the caller passes `len` readable bytes.
    let bytes = unsafe { std::slice::from_raw_parts(bytes, len) };
    match handle.inputs.push(bytes) {
        Ok(()) => true,
        Err(error) => {
            log::error!("hyperchad ios: bad input: {error}");
            false
        }
    }
}

/// `hyperchad_frame`: runs a frame at `now_ms` (a monotonic clock in
/// milliseconds) and writes the encoded frame to `out`. False, with `out`
/// empty, when nothing changed.
///
/// # Safety
///
/// `value` must be a live handle and `out` writable.
pub unsafe fn frame(value: *const Handle, now_ms: u64, out: *mut HyperChadBytes) -> bool {
    // SAFETY: forwarded from the caller.
    let frame = unsafe { handle(value) }.and_then(|handle| handle.session().frame(now_ms));
    let changed = frame.is_some();
    let bytes = frame.map_or_else(HyperChadBytes::empty, HyperChadBytes::from_vec);
    if out.is_null() {
        // SAFETY: nobody else owns the bytes.
        unsafe { bytes_free(bytes) };
        return false;
    }
    // SAFETY: the caller passes a writable `out`.
    unsafe { out.write(bytes) };
    changed
}

/// `hyperchad_next_deadline`: when to run a frame unprompted, on the frame
/// clock, or -1.
///
/// # Safety
///
/// `value` must be a live handle.
#[must_use]
pub unsafe fn next_deadline(value: *const Handle) -> i64 {
    // SAFETY: forwarded from the caller.
    unsafe { handle(value) }
        .and_then(|handle| handle.session().next_deadline())
        .map_or(-1, |deadline| i64::try_from(deadline).unwrap_or(i64::MAX))
}

/// `hyperchad_take_effects`: newline-separated UTF-8 effects (see
/// [`Session::take_effects`]) written to `out`, empty when there are none.
///
/// # Safety
///
/// `value` must be a live handle and `out` writable.
pub unsafe fn take_effects(value: *const Handle, out: *mut HyperChadBytes) {
    // SAFETY: forwarded from the caller.
    let effects = unsafe { handle(value) }.map_or_else(String::new, |handle| {
        handle.session().take_effects().join("\n")
    });
    let bytes = HyperChadBytes::from_vec(effects.into_bytes());
    if out.is_null() {
        // SAFETY: nobody else owns the bytes.
        unsafe { bytes_free(bytes) };
        return;
    }
    // SAFETY: the caller passes a writable `out`.
    unsafe { out.write(bytes) };
}

/// `hyperchad_bytes_free`: frees bytes this library handed out.
///
/// # Safety
///
/// `bytes` must come from this library and not have been freed.
#[allow(clippy::needless_pass_by_value)] // C passes the struct by value.
pub unsafe fn bytes_free(bytes: HyperChadBytes) {
    if !bytes.ptr.is_null() {
        // SAFETY: `ptr`, `len` and `capacity` describe a `Vec<u8>` this library
        // leaked in `HyperChadBytes::from_vec`.
        drop(unsafe { Vec::from_raw_parts(bytes.ptr, bytes.len, bytes.capacity) });
    }
}

/// `hyperchad_destroy`: stops the app and frees its session.
///
/// # Safety
///
/// `value` must be a live handle (or null) and is invalid afterwards; no frame
/// may be running on it.
pub unsafe fn destroy(value: *mut Handle) {
    if !value.is_null() {
        // SAFETY: the caller hands back ownership of a `create` result.
        drop(unsafe { Box::from_raw(value) });
    }
}

/// Exports the C interface the iOS toolkits call (`hyperchad.h`) for the app
/// `$app` (an expression of type `impl FnOnce(&AppEnvironment) -> AppConfig`)
/// from the app's own static library.
#[macro_export]
macro_rules! export_app {
    ($app:expr) => {
        /// Starts the app; see `hyperchad.h`.
        ///
        /// # Safety
        ///
        /// As `hyperchad_renderer_ios::create`.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn hyperchad_create(
            data_dir: *const ::std::ffi::c_char,
            measure: $crate::MeasureFn,
            measure_context: *mut ::std::ffi::c_void,
        ) -> *mut $crate::Handle {
            // SAFETY: forwarded from the toolkit.
            unsafe { $crate::create(data_dir, measure, measure_context, $app) }
        }

        /// See `hyperchad.h`.
        ///
        /// # Safety
        ///
        /// As `hyperchad_renderer_ios::wake_fd`.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn hyperchad_wake_fd(handle: *const $crate::Handle) -> i32 {
            // SAFETY: forwarded from the toolkit.
            unsafe { $crate::wake_fd(handle) }
        }

        /// See `hyperchad.h`.
        ///
        /// # Safety
        ///
        /// As `hyperchad_renderer_ios::input`.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn hyperchad_input(
            handle: *const $crate::Handle,
            bytes: *const u8,
            len: usize,
        ) -> bool {
            // SAFETY: forwarded from the toolkit.
            unsafe { $crate::input(handle, bytes, len) }
        }

        /// See `hyperchad.h`.
        ///
        /// # Safety
        ///
        /// As `hyperchad_renderer_ios::frame`.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn hyperchad_frame(
            handle: *const $crate::Handle,
            now_ms: u64,
            out: *mut $crate::HyperChadBytes,
        ) -> bool {
            // SAFETY: forwarded from the toolkit.
            unsafe { $crate::frame(handle, now_ms, out) }
        }

        /// See `hyperchad.h`.
        ///
        /// # Safety
        ///
        /// As `hyperchad_renderer_ios::next_deadline`.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn hyperchad_next_deadline(handle: *const $crate::Handle) -> i64 {
            // SAFETY: forwarded from the toolkit.
            unsafe { $crate::next_deadline(handle) }
        }

        /// See `hyperchad.h`.
        ///
        /// # Safety
        ///
        /// As `hyperchad_renderer_ios::take_effects`.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn hyperchad_take_effects(
            handle: *const $crate::Handle,
            out: *mut $crate::HyperChadBytes,
        ) {
            // SAFETY: forwarded from the toolkit.
            unsafe { $crate::take_effects(handle, out) }
        }

        /// See `hyperchad.h`.
        ///
        /// # Safety
        ///
        /// As `hyperchad_renderer_ios::bytes_free`.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn hyperchad_bytes_free(bytes: $crate::HyperChadBytes) {
            // SAFETY: forwarded from the toolkit.
            unsafe { $crate::bytes_free(bytes) }
        }

        /// See `hyperchad.h`.
        ///
        /// # Safety
        ///
        /// As `hyperchad_renderer_ios::destroy`.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn hyperchad_destroy(handle: *mut $crate::Handle) {
            // SAFETY: forwarded from the toolkit.
            unsafe { $crate::destroy(handle) }
        }
    };
}
