//! The C interface to an app session.
//!
//! It serves toolkits that reach Rust through C and measure text with their
//! own engine: the iOS toolkits (`UIKit`, `SwiftUI`) and Flutter, on iOS and
//! Android.
//!
//! Messages are the native protocol: frames come out of `hyperchad_frame`,
//! inputs go into `hyperchad_input`. The toolkit measures text through a
//! callback ([`MeasureFn`]), so the lines Rust lays out are the lines it draws.
//! An app's library exports the interface with [`export_ffi_app!`]:
//!
//! ```rust,ignore
//! use hyperchad_renderer_native::ffi::{AppConfig, AppEnvironment, AppRoutes};
//!
//! hyperchad_renderer_native::export_ffi_app!(|_env: &AppEnvironment| AppConfig {
//!     routes: AppRoutes::Bundled(my_app::router()),
//!     initial_route: "/".to_owned(),
//!     background: None,
//!     live: None,
//!     responsive_triggers: std::collections::BTreeMap::new(),
//! });
//! ```
//!
//! The toolkit runs frames (`hyperchad_frame`) when the session's wake
//! descriptor becomes readable or its next deadline comes, on one thread at a
//! time: the measuring callback is called on that thread, during frames and
//! `hyperchad_create`. Input (`hyperchad_input`) may come from any thread.

pub mod logger;
pub mod text;

use std::ffi::{CStr, c_char, c_void};
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard, PoisonError};

use crate::session::MOBILE_CALCULATOR_DEFAULTS;
pub use crate::session::{AppConfig, AppRoutes, InputQueue};
use hyperchad_transformer::layout::calc::Calculator;
pub use text::{CallbackFontMetrics, MeasureFn};

/// An app session measuring text through the toolkit.
pub type Session = crate::session::Session<CallbackFontMetrics>;

/// What the platform tells an app when it starts.
#[derive(Clone, Debug)]
pub struct AppEnvironment {
    /// The app's private data directory (Application Support on iOS), for state
    /// it keeps across launches (such as a remote origin's cookie file).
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
    /// The app's own images, loaded without waiting for frames.
    images: crate::images::AppImages,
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
/// [`CallbackFontMetrics::new`] requires.
pub unsafe fn create(
    data_dir: *const c_char,
    measure: MeasureFn,
    measure_context: *mut c_void,
    app: impl FnOnce(&AppEnvironment) -> AppConfig,
) -> *mut Handle {
    // SAFETY: forwarded from the caller.
    unsafe { create_with(data_dir, measure, measure_context, app, |_| {}) }
}

/// [`create`], then `setup` with the session before its first frame.
///
/// A bundled app hands the session its action handler, element defaults and UI
/// states there, and takes its renderer
/// ([`crate::session::Session::renderer`]) for what it pushes.
///
/// # Safety
///
/// As [`create`].
pub unsafe fn create_with(
    data_dir: *const c_char,
    measure: MeasureFn,
    measure_context: *mut c_void,
    app: impl FnOnce(&AppEnvironment) -> AppConfig,
    setup: impl FnOnce(&mut Session),
) -> *mut Handle {
    logger::init();
    if data_dir.is_null() {
        log::error!("hyperchad: no data directory");
        return std::ptr::null_mut();
    }
    // SAFETY: the caller passes a NUL-terminated string.
    let data_dir = unsafe { CStr::from_ptr(data_dir) };
    let environment = AppEnvironment {
        data_dir: PathBuf::from(data_dir.to_string_lossy().into_owned()),
    };
    // SAFETY: forwarded from the caller.
    let metrics = unsafe { CallbackFontMetrics::new(measure, measure_context) };
    match Session::new(
        app(&environment),
        // Mobile toolkits' scroll indicators overlay the content: no gutter.
        Calculator::new(metrics, MOBILE_CALCULATOR_DEFAULTS).with_scrollbar_size(0.0),
    ) {
        Ok(mut session) => {
            setup(&mut session);
            let inputs = session.input_queue();
            let images = session.images();
            Box::into_raw(Box::new(Handle {
                session: Mutex::new(session),
                inputs,
                images,
            }))
        }
        Err(error) => {
            log::error!("hyperchad: {error}");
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
            log::error!("hyperchad: bad input: {error}");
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

/// `hyperchad_image`: writes one of the app's own images to `out`.
///
/// `source` is the image's UTF-8 path, `source_len` bytes long. The image comes
/// as PNG or the file's own encoding, drawn for `width` by `height` pixels when
/// it is a vector image. False, with `out` empty, when the app has no such
/// image. Called from any thread, without waiting for frames.
///
/// # Safety
///
/// `value` must be a live handle, `source` readable for `source_len` bytes and
/// `out` writable.
pub unsafe fn image(
    value: *const Handle,
    source: *const u8,
    source_len: usize,
    width: u32,
    height: u32,
    out: *mut HyperChadBytes,
) -> bool {
    let loaded = if source.is_null() {
        None
    } else {
        // SAFETY: the caller passes `source_len` readable bytes.
        let source = unsafe { std::slice::from_raw_parts(source, source_len) };
        // SAFETY: forwarded from the caller.
        unsafe { handle(value) }.and_then(|handle| {
            handle
                .images
                .load(&String::from_utf8_lossy(source), width, height)
        })
    };
    let found = loaded.is_some();
    let bytes = loaded.map_or_else(HyperChadBytes::empty, HyperChadBytes::from_vec);
    if out.is_null() {
        // SAFETY: nobody else owns the bytes.
        unsafe { bytes_free(bytes) };
        return false;
    }
    // SAFETY: the caller passes a writable `out`.
    unsafe { out.write(bytes) };
    found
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

/// Exports the C interface toolkits call (`hyperchad.h`) for the app `$app`
/// (an expression of type `impl FnOnce(&ffi::AppEnvironment) -> ffi::AppConfig`)
/// from the app's own library.
#[macro_export]
macro_rules! export_ffi_app {
    ($app:expr) => {
        $crate::export_ffi_app!($app, |_: &mut $crate::ffi::Session| {});
    };
    ($app:expr, $setup:expr) => {
        // Platform plugins: Swift's through C; on Android (Flutter), Kotlin's
        // through JNI.
        $crate::__platform::export_c_bridge!();
        #[cfg(target_os = "android")]
        $crate::__platform::export_android_bridge!();

        /// Starts the app; see `hyperchad.h`.
        ///
        /// # Safety
        ///
        /// As `hyperchad_renderer_native::ffi::create`.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn hyperchad_create(
            data_dir: *const ::std::ffi::c_char,
            measure: $crate::ffi::MeasureFn,
            measure_context: *mut ::std::ffi::c_void,
        ) -> *mut $crate::ffi::Handle {
            // SAFETY: forwarded from the toolkit.
            unsafe { $crate::ffi::create_with(data_dir, measure, measure_context, $app, $setup) }
        }

        /// See `hyperchad.h`.
        ///
        /// # Safety
        ///
        /// As `hyperchad_renderer_native::ffi::wake_fd`.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn hyperchad_wake_fd(handle: *const $crate::ffi::Handle) -> i32 {
            // SAFETY: forwarded from the toolkit.
            unsafe { $crate::ffi::wake_fd(handle) }
        }

        /// See `hyperchad.h`.
        ///
        /// # Safety
        ///
        /// As `hyperchad_renderer_native::ffi::input`.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn hyperchad_input(
            handle: *const $crate::ffi::Handle,
            bytes: *const u8,
            len: usize,
        ) -> bool {
            // SAFETY: forwarded from the toolkit.
            unsafe { $crate::ffi::input(handle, bytes, len) }
        }

        /// See `hyperchad.h`.
        ///
        /// # Safety
        ///
        /// As `hyperchad_renderer_native::ffi::frame`.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn hyperchad_frame(
            handle: *const $crate::ffi::Handle,
            now_ms: u64,
            out: *mut $crate::ffi::HyperChadBytes,
        ) -> bool {
            // SAFETY: forwarded from the toolkit.
            unsafe { $crate::ffi::frame(handle, now_ms, out) }
        }

        /// See `hyperchad.h`.
        ///
        /// # Safety
        ///
        /// As `hyperchad_renderer_native::ffi::next_deadline`.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn hyperchad_next_deadline(
            handle: *const $crate::ffi::Handle,
        ) -> i64 {
            // SAFETY: forwarded from the toolkit.
            unsafe { $crate::ffi::next_deadline(handle) }
        }

        /// See `hyperchad.h`.
        ///
        /// # Safety
        ///
        /// As `hyperchad_renderer_native::ffi::take_effects`.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn hyperchad_take_effects(
            handle: *const $crate::ffi::Handle,
            out: *mut $crate::ffi::HyperChadBytes,
        ) {
            // SAFETY: forwarded from the toolkit.
            unsafe { $crate::ffi::take_effects(handle, out) }
        }

        /// See `hyperchad.h`.
        ///
        /// # Safety
        ///
        /// As `hyperchad_renderer_native::ffi::image`.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn hyperchad_image(
            handle: *const $crate::ffi::Handle,
            source: *const u8,
            source_len: usize,
            width: u32,
            height: u32,
            out: *mut $crate::ffi::HyperChadBytes,
        ) -> bool {
            // SAFETY: forwarded from the toolkit.
            unsafe { $crate::ffi::image(handle, source, source_len, width, height, out) }
        }

        /// See `hyperchad.h`.
        ///
        /// # Safety
        ///
        /// As `hyperchad_renderer_native::ffi::bytes_free`.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn hyperchad_bytes_free(bytes: $crate::ffi::HyperChadBytes) {
            // SAFETY: forwarded from the toolkit.
            unsafe { $crate::ffi::bytes_free(bytes) }
        }

        /// See `hyperchad.h`.
        ///
        /// # Safety
        ///
        /// As `hyperchad_renderer_native::ffi::destroy`.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn hyperchad_destroy(handle: *mut $crate::ffi::Handle) {
            // SAFETY: forwarded from the toolkit.
            unsafe { $crate::ffi::destroy(handle) }
        }
    };
}
