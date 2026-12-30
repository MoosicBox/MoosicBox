//! The driver's libraries, loaded at run time, and a CUDA context on one of its devices.

use core::{
    ffi::{c_int, c_void},
    fmt, ptr,
};

use libloading::Library;
use moosicbox_video_encoder::EncodeError;
use moosicbox_video_pipeline_models::Unsupported;
use switchy_thread::sync::Arc;

use crate::ffi::{
    API_VERSION, CreateInstanceFn, CudaContextCreateFn, CudaContextFn, CudaContextPopFn,
    CudaDeviceGetFn, CudaInitFn, FunctionList, GetMaxVersionFn, SUCCESS, Zeroed as _,
};

#[cfg(windows)]
const CUDA_LIBRARY: &str = "nvcuda.dll";
#[cfg(not(windows))]
const CUDA_LIBRARY: &str = "libcuda.so.1";
#[cfg(windows)]
const NVENC_LIBRARY: &str = "nvEncodeAPI64.dll";
#[cfg(not(windows))]
const NVENC_LIBRARY: &str = "libnvidia-encode.so.1";

/// The CUDA functions used.
#[derive(Clone, Copy)]
pub struct Cuda {
    pub init: CudaInitFn,
    pub device_get: CudaDeviceGetFn,
    pub context_create: CudaContextCreateFn,
    pub context_push: CudaContextFn,
    pub context_pop: CudaContextPopFn,
    pub context_destroy: CudaContextFn,
}

/// NVIDIA's driver: its CUDA and NVENC functions.
pub struct Driver {
    pub(crate) cuda: Cuda,
    pub(crate) nvenc: FunctionList,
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
    // SAFETY: this runs the library's initialisers. It is the vendor's driver library, asked
    // for by its fixed name, and made to be loaded this way.
    unsafe { Library::new(name) }
        .map_err(|error| unavailable(format!("{name} could not be loaded ({error})")))
}

/// Looks up `symbol` in `library`.
///
/// # Safety
///
/// `T` must be the function pointer type of the symbol.
unsafe fn function<T: Copy>(library: &Library, symbol: &str) -> Result<T, Unsupported> {
    // SAFETY: the caller vouches for the type.
    unsafe { library.get::<T>(symbol) }
        .map(|function| *function)
        .map_err(|error| unavailable(format!("the driver has no {symbol} ({error})")))
}

impl Driver {
    /// Loads the driver's libraries and their functions.
    ///
    /// # Errors
    ///
    /// * [`Unsupported::Unavailable`] if a library or function is missing, or the driver is
    ///   older than version 12.0 of the NVENC API
    pub fn load() -> Result<Self, Unsupported> {
        let cuda_library = load(CUDA_LIBRARY)?;
        let nvenc_library = load(NVENC_LIBRARY)?;
        // SAFETY: the types are those of `cuda.h` for these symbols.
        let cuda = unsafe {
            Cuda {
                init: function(&cuda_library, "cuInit")?,
                device_get: function(&cuda_library, "cuDeviceGet")?,
                context_create: function(&cuda_library, "cuCtxCreate_v2")?,
                context_push: function(&cuda_library, "cuCtxPushCurrent_v2")?,
                context_pop: function(&cuda_library, "cuCtxPopCurrent_v2")?,
                context_destroy: function(&cuda_library, "cuCtxDestroy_v2")?,
            }
        };
        // SAFETY: the types are those of `nvEncodeAPI.h` for these symbols.
        let (max_version, create_instance) = unsafe {
            (
                function(&nvenc_library, "NvEncodeAPIGetMaxSupportedVersion")?,
                function(&nvenc_library, "NvEncodeAPICreateInstance")?,
            )
        };
        let nvenc = create(max_version, create_instance)?;
        Ok(Self {
            cuda,
            nvenc,
            _libraries: vec![cuda_library, nvenc_library],
        })
    }

    /// A driver of functions in this program, for tests.
    #[cfg(test)]
    pub(crate) fn from_functions(
        cuda: Cuda,
        max_version: GetMaxVersionFn,
        create_instance: CreateInstanceFn,
    ) -> Result<Self, Unsupported> {
        Ok(Self {
            cuda,
            nvenc: create(max_version, create_instance)?,
            _libraries: Vec::new(),
        })
    }
}

/// Checks the driver's version and gets its functions.
fn create(
    max_version: GetMaxVersionFn,
    create_instance: CreateInstanceFn,
) -> Result<FunctionList, Unsupported> {
    let mut version = 0;
    // SAFETY: the driver writes one integer to where it is told.
    let status = unsafe { max_version(&raw mut version) };
    if status != SUCCESS {
        return Err(unavailable(format!("NVENC reports no version ({status})")));
    }
    let (major, minor) = (version >> 4, version & 0xF);
    if major < API_VERSION {
        return Err(unavailable(format!(
            "the driver offers NVENC {major}.{minor}, older than the {API_VERSION}.0 needed"
        )));
    }
    let mut functions = FunctionList::zeroed();
    functions.version = FunctionList::VERSION;
    // SAFETY: the driver fills in a function list of the version stated in it.
    let status = unsafe { create_instance(&raw mut functions) };
    if status != SUCCESS {
        return Err(unavailable(format!("NVENC does not start ({status})")));
    }
    Ok(functions)
}

/// A CUDA context, which NVENC sessions run in.
pub struct Context {
    pub driver: Arc<Driver>,
    raw: *mut c_void,
}

impl Context {
    /// Makes a context on device number `device`.
    ///
    /// # Errors
    ///
    /// * [`Unsupported::Unavailable`] if there is no such device or it cannot be used
    pub fn new(driver: Arc<Driver>, device: i32) -> Result<Self, Unsupported> {
        let check = |status: c_int, what: &str| {
            if status == 0 {
                Ok(())
            } else {
                Err(unavailable(format!("CUDA {what} (error {status})")))
            }
        };
        let cuda = driver.cuda;
        let mut handle = 0;
        let mut raw = ptr::null_mut();
        // SAFETY: called as `cuda.h` says: `cuInit` first, with no flags, then with places to
        // write one device number and one context to.
        unsafe {
            check((cuda.init)(0), "does not start")?;
            check(
                (cuda.device_get)(&raw mut handle, device),
                &format!("has no device {device}"),
            )?;
            check(
                (cuda.context_create)(&raw mut raw, 0, handle),
                "gives no context",
            )?;
            // Creating it made it current; whoever uses it does that for itself.
            (cuda.context_pop)(&raw mut raw);
        }
        Ok(Self { driver, raw })
    }

    /// The context as NVENC takes it.
    pub const fn device(&self) -> *mut c_void {
        self.raw
    }

    /// Makes the context current on this thread until the guard drops.
    ///
    /// # Errors
    ///
    /// * [`EncodeError::Backend`] if the context is lost
    pub fn enter(&self) -> Result<Entered, EncodeError> {
        // SAFETY: the context lives as long as `self`.
        let status = unsafe { (self.driver.cuda.context_push)(self.raw) };
        if status != 0 {
            return Err(EncodeError::Backend(format!(
                "the CUDA context is lost (error {status})"
            )));
        }
        Ok(Entered {
            pop: self.driver.cuda.context_pop,
        })
    }
}

impl Drop for Context {
    fn drop(&mut self) {
        // SAFETY: made by `cuCtxCreate`, destroyed once, and nothing uses it any more.
        let status = unsafe { (self.driver.cuda.context_destroy)(self.raw) };
        if status != 0 {
            log::warn!("CUDA context not destroyed: error {status}");
        }
    }
}

/// Keeps a [`Context`] current.
pub struct Entered {
    pop: CudaContextPopFn,
}

impl Drop for Entered {
    fn drop(&mut self) {
        let mut raw = ptr::null_mut();
        // SAFETY: undoes the push this guard was made for, on the same thread: the guard holds
        // no reference to hand it to another, and is only ever a local variable.
        unsafe { (self.pop)(&raw mut raw) };
    }
}

#[cfg(test)]
mod tests {
    use core::ffi::c_int;

    use pretty_assertions::assert_eq;

    use super::*;

    unsafe extern "C" fn version_11_1(version: *mut u32) -> c_int {
        // SAFETY: the caller passes a place for one integer.
        unsafe { *version = 11 << 4 | 1 };
        SUCCESS
    }

    unsafe extern "C" fn version_13(version: *mut u32) -> c_int {
        // SAFETY: the caller passes a place for one integer.
        unsafe { *version = 13 << 4 };
        SUCCESS
    }

    unsafe extern "C" fn no_instance(_: *mut FunctionList) -> c_int {
        15
    }

    fn reason(max_version: GetMaxVersionFn) -> String {
        match create(max_version, no_instance).err() {
            Some(Unsupported::Unavailable(reason)) => reason,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn a_driver_that_is_too_old_or_fails_says_so() {
        assert_eq!(
            reason(version_11_1),
            "the driver offers NVENC 11.1, older than the 12.0 needed"
        );
        assert_eq!(reason(version_13), "NVENC does not start (15)");
    }

    #[test]
    fn a_missing_library_is_named() {
        let error = load("libno-such-driver.so.1").unwrap_err();
        assert!(error.to_string().contains("libno-such-driver.so.1"));
    }
}
