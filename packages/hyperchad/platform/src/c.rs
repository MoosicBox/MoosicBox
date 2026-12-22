//! The C side of the channel, which iOS's Swift plugin host uses:
//! `hyperchad_plugins_attach` and `hyperchad_plugins_emit` (see `hyperchad.h`).

use std::ffi::{CStr, CString, c_char};

/// Hands the platform a message: plugin, method and JSON payload, each a
/// NUL-terminated UTF-8 string that lives only for the call. From any thread.
pub type Dispatch = unsafe extern "C" fn(*const c_char, *const c_char, *const c_char);

/// `hyperchad_plugins_attach`: messages go to `dispatch` from now on.
pub fn attach(dispatch: Dispatch) {
    super::attach(move |plugin, method, payload| {
        let (Ok(plugin), Ok(method), Ok(payload)) = (
            CString::new(plugin),
            CString::new(method),
            CString::new(payload),
        ) else {
            log::error!("hyperchad_platform: {plugin}.{method} has a NUL byte");
            return;
        };
        // SAFETY: `dispatch` takes NUL-terminated strings it doesn't keep past
        // the call.
        unsafe { dispatch(plugin.as_ptr(), method.as_ptr(), payload.as_ptr()) };
    });
}

/// `hyperchad_plugins_emit`: a plugin's event.
///
/// # Safety
///
/// Each argument must be null or a NUL-terminated string.
pub unsafe fn emit(plugin: *const c_char, event: *const c_char, payload: *const c_char) {
    let read = |value: *const c_char| {
        if value.is_null() {
            String::new()
        } else {
            // SAFETY: the caller passes NUL-terminated strings.
            unsafe { CStr::from_ptr(value) }
                .to_string_lossy()
                .into_owned()
        }
    };
    let plugin = read(plugin);
    if !plugin.is_empty() {
        super::emit(&plugin, &read(event), &read(payload));
    }
}

/// Exports the C functions iOS's plugin host calls from the app's library.
/// The iOS host's `export_app!` invokes it.
#[macro_export]
macro_rules! export_c_bridge {
    () => {
        /// See `hyperchad.h`.
        #[unsafe(no_mangle)]
        pub extern "C" fn hyperchad_plugins_attach(dispatch: $crate::c::Dispatch) {
            $crate::c::attach(dispatch);
        }

        /// See `hyperchad.h`.
        ///
        /// # Safety
        ///
        /// As `hyperchad_platform::c::emit`.
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn hyperchad_plugins_emit(
            plugin: *const ::std::ffi::c_char,
            event: *const ::std::ffi::c_char,
            payload: *const ::std::ffi::c_char,
        ) {
            // SAFETY: forwarded from the plugin host.
            unsafe { $crate::c::emit(plugin, event, payload) }
        }
    };
}
