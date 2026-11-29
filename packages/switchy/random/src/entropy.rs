//! Operating-system entropy, for secrets and for seeding generators.
//!
//! Every system's own cryptographically secure source, called directly:
//!
//! * Linux and Android: the `getrandom` system call (blocking until the kernel's pool is
//!   initialized). A kernel without it (`ENOSYS`, before 3.17) or a sandbox refusing it
//!   (`EPERM`) falls back to reading `/dev/urandom`, after one read of `/dev/random` has waited
//!   for the pool to be initialized.
//! * macOS, iOS and the BSDs, illumos and Solaris: `getentropy`, 256 bytes at a time.
//! * Windows: `ProcessPrng` (`bcryptprimitives.dll`, Windows 10 and later), or
//!   `BCryptGenRandom` with the system-preferred generator on Windows 7 targets.
//! * Other Unix systems: `/dev/urandom`.
//!
//! Failure is an error, never a weaker answer: nothing here falls back to a seeded generator.
//! In a simulation build (`--cfg getrandom_backend="custom"`, which routes every other source
//! of randomness to the run's seed) the source refuses, so host entropy cannot leak into a run.

use std::io;

/// Fills `dest` entirely from the operating system's entropy source.
///
/// # Errors
///
/// * The source failed, or is unavailable (including in a simulation build). `dest` may be
///   partly written: discard it.
pub fn fill(dest: &mut [u8]) -> io::Result<()> {
    #[cfg(getrandom_backend = "custom")]
    {
        let _ = dest;
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "operating-system entropy is disabled in a simulation build",
        ))
    }
    #[cfg(not(getrandom_backend = "custom"))]
    {
        if dest.is_empty() {
            return Ok(());
        }
        imp::fill(dest)
    }
}

#[cfg(all(
    not(getrandom_backend = "custom"),
    any(target_os = "linux", target_os = "android")
))]
mod imp {
    use std::{
        ffi::{c_long, c_uint, c_void},
        io::{self, Read as _},
        sync::OnceLock,
    };

    #[cfg(target_arch = "x86_64")]
    const SYS_GETRANDOM: c_long = 318;
    #[cfg(target_arch = "x86")]
    const SYS_GETRANDOM: c_long = 355;
    #[cfg(any(
        target_arch = "aarch64",
        target_arch = "riscv64",
        target_arch = "riscv32",
        target_arch = "loongarch64"
    ))]
    const SYS_GETRANDOM: c_long = 278;
    #[cfg(target_arch = "arm")]
    const SYS_GETRANDOM: c_long = 384;
    #[cfg(any(target_arch = "powerpc", target_arch = "powerpc64"))]
    const SYS_GETRANDOM: c_long = 359;
    #[cfg(target_arch = "s390x")]
    const SYS_GETRANDOM: c_long = 349;

    /// Whether this architecture's system call number is known here.
    const HAS_SYSCALL: bool = cfg!(any(
        target_arch = "x86_64",
        target_arch = "x86",
        target_arch = "aarch64",
        target_arch = "riscv64",
        target_arch = "riscv32",
        target_arch = "loongarch64",
        target_arch = "arm",
        target_arch = "powerpc",
        target_arch = "powerpc64",
        target_arch = "s390x"
    ));

    unsafe extern "C" {
        fn syscall(number: c_long, ...) -> c_long;
    }

    const ENOSYS: i32 = 38;
    const EPERM: i32 = 1;

    /// Whether the system call works here (decided once per process).
    static USE_SYSCALL: OnceLock<bool> = OnceLock::new();

    #[allow(unreachable_code, unused_variables)] // architectures without a known number
    fn getrandom(dest: &mut [u8]) -> io::Result<usize> {
        #[cfg(any(
            target_arch = "x86_64",
            target_arch = "x86",
            target_arch = "aarch64",
            target_arch = "riscv64",
            target_arch = "riscv32",
            target_arch = "loongarch64",
            target_arch = "arm",
            target_arch = "powerpc",
            target_arch = "powerpc64",
            target_arch = "s390x"
        ))]
        {
            let flags: c_uint = 0;
            // SAFETY: `dest` is valid for writes of `dest.len()` bytes; the kernel writes at
            // most that many.
            let ret = unsafe {
                syscall(
                    SYS_GETRANDOM,
                    dest.as_mut_ptr().cast::<c_void>(),
                    dest.len(),
                    flags,
                )
            };
            return if ret < 0 {
                Err(io::Error::last_os_error())
            } else {
                Ok(usize::try_from(ret).unwrap_or(0))
            };
        }
        Err(io::Error::from_raw_os_error(ENOSYS))
    }

    fn syscall_works() -> bool {
        HAS_SYSCALL
            && *USE_SYSCALL.get_or_init(|| match getrandom(&mut []) {
                Ok(_) => true,
                Err(error) => !matches!(error.raw_os_error(), Some(ENOSYS | EPERM)),
            })
    }

    /// The fallback: `/dev/urandom`, once `/dev/random` has shown the pool is initialized.
    fn fill_from_file(dest: &mut [u8]) -> io::Result<()> {
        static READY: OnceLock<Result<(), (io::ErrorKind, String)>> = OnceLock::new();
        READY
            .get_or_init(|| {
                let mut byte = [0];
                std::fs::File::open("/dev/random")
                    .and_then(|mut random| random.read_exact(&mut byte))
                    .map_err(|error| (error.kind(), error.to_string()))
            })
            .clone()
            .map_err(|(kind, message)| io::Error::new(kind, message))?;
        std::fs::File::open("/dev/urandom")?.read_exact(dest)
    }

    pub fn fill(dest: &mut [u8]) -> io::Result<()> {
        if !syscall_works() {
            return fill_from_file(dest);
        }
        let mut filled = 0;
        while filled < dest.len() {
            match getrandom(&mut dest[filled..]) {
                Ok(0) => {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        "getrandom returned no bytes",
                    ));
                }
                Ok(written) => filled += written.min(dest.len() - filled),
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }
}

#[cfg(all(
    not(getrandom_backend = "custom"),
    any(
        target_vendor = "apple",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly",
        target_os = "illumos",
        target_os = "solaris",
        target_os = "haiku"
    )
))]
mod imp {
    use std::{
        ffi::{c_int, c_void},
        io,
    };

    unsafe extern "C" {
        fn getentropy(buf: *mut c_void, buflen: usize) -> c_int;
    }

    /// `getentropy`'s per-call limit.
    const MAX: usize = 256;

    pub fn fill(dest: &mut [u8]) -> io::Result<()> {
        for chunk in dest.chunks_mut(MAX) {
            // SAFETY: `chunk` is valid for writes of `chunk.len()` (at most 256) bytes.
            if unsafe { getentropy(chunk.as_mut_ptr().cast(), chunk.len()) } != 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Ok(())
    }
}

#[cfg(all(
    not(getrandom_backend = "custom"),
    unix,
    not(any(
        target_os = "linux",
        target_os = "android",
        target_vendor = "apple",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly",
        target_os = "illumos",
        target_os = "solaris",
        target_os = "haiku"
    ))
))]
mod imp {
    use std::io::{self, Read as _};

    pub fn fill(dest: &mut [u8]) -> io::Result<()> {
        std::fs::File::open("/dev/urandom")?.read_exact(dest)
    }
}

#[cfg(all(
    not(getrandom_backend = "custom"),
    windows,
    not(target_vendor = "win7")
))]
mod imp {
    use std::io;

    #[link(name = "bcryptprimitives", kind = "raw-dylib")]
    unsafe extern "system" {
        fn ProcessPrng(data: *mut u8, len: usize) -> i32;
    }

    pub fn fill(dest: &mut [u8]) -> io::Result<()> {
        // SAFETY: `dest` is valid for writes of `dest.len()` bytes. `ProcessPrng` is
        // documented to always succeed (returning TRUE).
        if unsafe { ProcessPrng(dest.as_mut_ptr(), dest.len()) } == 0 {
            return Err(io::Error::other("ProcessPrng failed"));
        }
        Ok(())
    }
}

#[cfg(all(not(getrandom_backend = "custom"), windows, target_vendor = "win7"))]
mod imp {
    use std::{ffi::c_void, io};

    const BCRYPT_USE_SYSTEM_PREFERRED_RNG: u32 = 0x0000_0002;

    #[link(name = "bcrypt")]
    unsafe extern "system" {
        fn BCryptGenRandom(algorithm: *mut c_void, buffer: *mut u8, len: u32, flags: u32) -> i32;
    }

    pub fn fill(dest: &mut [u8]) -> io::Result<()> {
        for chunk in dest.chunks_mut(u32::MAX as usize) {
            let len = u32::try_from(chunk.len()).unwrap_or(u32::MAX);
            // SAFETY: `chunk` is valid for writes of `len` bytes; a null algorithm handle is
            // allowed with `BCRYPT_USE_SYSTEM_PREFERRED_RNG`.
            let status = unsafe {
                BCryptGenRandom(
                    std::ptr::null_mut(),
                    chunk.as_mut_ptr(),
                    len,
                    BCRYPT_USE_SYSTEM_PREFERRED_RNG,
                )
            };
            if status < 0 {
                return Err(io::Error::other(format!(
                    "BCryptGenRandom failed: NTSTATUS {status:#x}"
                )));
            }
        }
        Ok(())
    }
}

#[cfg(all(not(getrandom_backend = "custom"), not(any(unix, windows))))]
mod imp {
    use std::io;

    pub fn fill(_dest: &mut [u8]) -> io::Result<()> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "no operating-system entropy source on this target",
        ))
    }
}

#[cfg(all(test, not(getrandom_backend = "custom")))]
mod tests {
    use super::fill;

    #[test]
    fn fills_every_size_and_differs_between_calls() {
        for len in [0, 1, 7, 8, 255, 256, 257, 4096] {
            let mut bytes = vec![0; len];
            fill(&mut bytes).unwrap();
            if len >= 16 {
                assert!(bytes.iter().any(|&b| b != 0), "{len} zero bytes");
            }
        }
        let mut a = [0; 32];
        let mut b = [0; 32];
        fill(&mut a).unwrap();
        fill(&mut b).unwrap();
        assert_ne!(a, b);
    }

    /// Chunks past `getentropy`'s 256-byte limit are filled too, not left zero.
    #[test]
    fn the_tail_of_a_large_buffer_is_filled() {
        let mut bytes = vec![0; 1024];
        fill(&mut bytes).unwrap();
        assert!(bytes[768..].iter().any(|&b| b != 0));
    }
}
