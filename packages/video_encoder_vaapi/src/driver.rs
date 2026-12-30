//! libva, loaded at run time, and a display: the driver of one render node.

use core::{
    ffi::{CStr, c_char, c_int},
    fmt, ptr,
};
use std::{
    fs::{File, OpenOptions},
    os::fd::AsRawFd as _,
    path::Path,
};

use libloading::Library;
use moosicbox_video_encoder::EncodeError;
use moosicbox_video_pipeline_models::Unsupported;
use switchy_thread::sync::Arc;

use crate::ffi::{
    ATTRIB_NOT_SUPPORTED, ConfigAttrib, DrmFunctions, Functions, Id, RawDisplay, SUCCESS, Status,
    SurfaceAttrib, Zeroed as _,
};

const LIBRARY: &str = "libva.so.2";
const DRM_LIBRARY: &str = "libva-drm.so.2";

/// The most surface attributes a driver is expected to list; libva has 12 kinds, and pixel
/// formats come one by one.
const MAX_SURFACE_ATTRIBUTES: usize = 256;

/// libva's functions.
pub struct Driver {
    pub(crate) va: Functions,
    pub(crate) drm: DrmFunctions,
    /// What the functions are in; empty for the tests' stand-in.
    _libraries: Vec<Library>,
}

impl fmt::Debug for Driver {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Driver").finish_non_exhaustive()
    }
}

fn unavailable(reason: impl Into<String>) -> Unsupported {
    Unsupported::Unavailable(reason.into())
}

fn load(name: &str) -> Result<Library, Unsupported> {
    // SAFETY: this runs the library's initialisers. It is libva, asked for by its fixed name,
    // and made to be loaded this way.
    unsafe { Library::new(name) }
        .map_err(|error| unavailable(format!("{name} could not be loaded ({error})")))
}

impl Driver {
    /// Loads libva and its functions.
    ///
    /// # Errors
    ///
    /// * [`Unsupported::Unavailable`] if a library or function is missing
    pub fn load() -> Result<Self, Unsupported> {
        let library = load(LIBRARY)?;
        let drm_library = load(DRM_LIBRARY)?;
        Ok(Self {
            va: Functions::load(&library)?,
            drm: DrmFunctions::load(&drm_library)?,
            _libraries: vec![library, drm_library],
        })
    }

    /// A driver of functions in this program, for tests.
    #[cfg(test)]
    pub(crate) const fn from_functions(va: Functions, drm: DrmFunctions) -> Self {
        Self {
            va,
            drm,
            _libraries: Vec::new(),
        }
    }
}

/// Copies a string of the library.
///
/// # Safety
///
/// `text` must be null or point to a string that ends in a zero byte.
unsafe fn text(text: *const c_char) -> String {
    if text.is_null() {
        return "unknown".into();
    }
    // SAFETY: not null, and the caller vouches for the rest.
    unsafe { CStr::from_ptr(text) }
        .to_string_lossy()
        .into_owned()
}

/// An initialised display.
pub struct Display {
    driver: Arc<Driver>,
    raw: RawDisplay,
    /// The render node, open as long as the display is used.
    _node: File,
}

// SAFETY: the display is a handle of the library, which may be used from any thread as long as
// one does at a time; the type is not `Sync`, which ensures that.
#[allow(clippy::non_send_fields_in_send_ty)]
unsafe impl Send for Display {}

impl Display {
    /// Opens the driver of the render node `device`.
    ///
    /// # Errors
    ///
    /// * [`Unsupported::Unavailable`] if the node cannot be opened or has no working driver
    pub fn open(driver: Arc<Driver>, device: &Path) -> Result<Self, Unsupported> {
        let node = OpenOptions::new()
            .read(true)
            .write(true)
            .open(device)
            .map_err(|error| {
                unavailable(format!("{} cannot be opened ({error})", device.display()))
            })?;
        // SAFETY: the file descriptor is open, and stays so until after the display's end.
        let raw = unsafe { (driver.drm.get_display)(node.as_raw_fd()) };
        if raw.is_null() {
            return Err(unavailable(format!(
                "{} gives no display",
                device.display()
            )));
        }
        let (mut major, mut minor) = (0, 0);
        // SAFETY: the display is valid; without a callback libva keeps what it would print on
        // every start to itself. `vaInitialize` writes the version to the two integers.
        let status = unsafe {
            (driver.va.set_info_callback)(raw, None, ptr::null_mut());
            (driver.va.initialize)(raw, &raw mut major, &raw mut minor)
        };
        // From here on the display has to be terminated, also when initialising failed.
        let display = Self {
            driver,
            raw,
            _node: node,
        };
        if status != SUCCESS {
            return Err(unavailable(format!(
                "{} has no VA-API driver ({})",
                device.display(),
                display.reason(status)
            )));
        }
        log::debug!(
            "VA-API {major}.{minor} on {}: {}",
            device.display(),
            display.vendor()
        );
        Ok(display)
    }

    /// The library's functions.
    pub fn va(&self) -> &Functions {
        &self.driver.va
    }

    /// The display as the functions take it.
    pub const fn raw(&self) -> RawDisplay {
        self.raw
    }

    fn reason(&self, status: Status) -> String {
        // SAFETY: gives a constant string for any status.
        unsafe { text((self.va().error_str)(status)) }
    }

    /// Turns a status into a result; `what` says what was attempted.
    ///
    /// # Errors
    ///
    /// * [`EncodeError::Backend`] unless it is success
    pub fn check(&self, status: Status, what: &str) -> Result<(), EncodeError> {
        if status == SUCCESS {
            return Ok(());
        }
        Err(EncodeError::Backend(format!(
            "{what} failed: {}",
            self.reason(status)
        )))
    }

    /// Logs a failure to free something, which nothing can be done about.
    pub fn freed(&self, status: Status, what: &str) {
        if status != SUCCESS {
            log::warn!("VA-API {what} not destroyed: {}", self.reason(status));
        }
    }

    /// The driver's name and version.
    pub fn vendor(&self) -> String {
        // SAFETY: the display is valid; the string is the driver's, constant while it is.
        unsafe { text((self.va().query_vendor_string)(self.raw)) }
    }

    /// The `VAProfile`s the driver has.
    ///
    /// # Errors
    ///
    /// * [`EncodeError::Backend`] if the driver fails
    pub fn profiles(&self) -> Result<Vec<c_int>, EncodeError> {
        // SAFETY: the display is valid.
        let most = unsafe { (self.va().max_num_profiles)(self.raw) };
        self.list(most, "listing profiles", |list, count| {
            // SAFETY: the list has room for as many as the driver said it writes at most.
            unsafe { (self.va().query_config_profiles)(self.raw, list, count) }
        })
    }

    /// The `VAEntrypoint`s of `profile`.
    ///
    /// # Errors
    ///
    /// * [`EncodeError::Backend`] if the driver fails
    pub fn entrypoints(&self, profile: c_int) -> Result<Vec<c_int>, EncodeError> {
        // SAFETY: the display is valid.
        let most = unsafe { (self.va().max_num_entrypoints)(self.raw) };
        self.list(most, "listing entrypoints", |list, count| {
            // SAFETY: the list has room for as many as the driver said it writes at most.
            unsafe { (self.va().query_config_entrypoints)(self.raw, profile, list, count) }
        })
    }

    fn list(
        &self,
        most: c_int,
        what: &str,
        query: impl FnOnce(*mut c_int, *mut c_int) -> Status,
    ) -> Result<Vec<c_int>, EncodeError> {
        let mut list = vec![0; usize::try_from(most).unwrap_or(0)];
        let mut count = 0;
        self.check(query(list.as_mut_ptr(), &raw mut count), what)?;
        list.truncate(usize::try_from(count).unwrap_or(0));
        Ok(list)
    }

    /// The values of the configuration attributes `kinds`; `None` for those not supported.
    ///
    /// # Errors
    ///
    /// * [`EncodeError::Backend`] if the driver fails
    pub fn attributes<const N: usize>(
        &self,
        profile: c_int,
        entrypoint: c_int,
        kinds: [u32; N],
    ) -> Result<[Option<u32>; N], EncodeError> {
        let mut attributes = kinds.map(|kind| ConfigAttrib {
            kind,
            value: ATTRIB_NOT_SUPPORTED,
        });
        // SAFETY: the driver writes the values of the attributes listed, `N` of them.
        let status = unsafe {
            (self.va().get_config_attributes)(
                self.raw,
                profile,
                entrypoint,
                attributes.as_mut_ptr(),
                c_int::try_from(N).unwrap_or(0),
            )
        };
        self.check(status, "reading attributes")?;
        Ok(attributes
            .map(|attribute| Some(attribute.value).filter(|value| *value != ATTRIB_NOT_SUPPORTED)))
    }

    /// What surfaces of the configuration `config` can be.
    ///
    /// # Errors
    ///
    /// * [`EncodeError::Backend`] if the driver fails
    pub fn surface_attributes(&self, config: Id) -> Result<Vec<SurfaceAttrib>, EncodeError> {
        let mut attributes = vec![SurfaceAttrib::zeroed(); MAX_SURFACE_ATTRIBUTES];
        let mut count = u32::try_from(attributes.len()).unwrap_or(0);
        // SAFETY: the driver writes at most as many attributes as `count` says there is room
        // for, and then their number to it.
        let status = unsafe {
            (self.va().query_surface_attributes)(
                self.raw,
                config,
                attributes.as_mut_ptr(),
                &raw mut count,
            )
        };
        self.check(status, "reading surface attributes")?;
        attributes.truncate(count as usize);
        Ok(attributes)
    }
}

impl Drop for Display {
    fn drop(&mut self) {
        // SAFETY: whatever was made on the display is destroyed: its owners hold the display.
        let status = unsafe { (self.va().terminate)(self.raw) };
        self.freed(status, "display");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_library_is_named() {
        let error = load("libno-such-va.so.2").unwrap_err();
        assert!(error.to_string().contains("libno-such-va.so.2"));
    }
}
