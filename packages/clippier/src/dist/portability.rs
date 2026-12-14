//! Checks that staged Linux executables run on other systems.
//!
//! An executable built inside a Nix shell asks for a dynamic loader in
//! `/nix/store`, which exists on no other distribution: such a binary
//! packages fine and then fails with "required file not found" everywhere
//! it is installed. Staging refuses it.

use std::{fs::File, io::Read as _, path::Path};

use super::{DistError, Result, error::IoContext as _};

/// `PT_INTERP`: the program header naming the dynamic loader.
const PT_INTERP: u32 = 3;

/// Reads the dynamic loader a 64-bit little-endian ELF executable requests,
/// or `None` if it is not one or requests none (static executables).
///
/// # Errors
///
/// * [`DistError::Io`] if the file cannot be read
pub fn elf_interpreter(path: &Path) -> Result<Option<String>> {
    let mut bytes = Vec::new();
    File::open(path)
        .and_then(|mut file| file.read_to_end(&mut bytes))
        .context(|| format!("reading {}", path.display()))?;
    Ok(interpreter(&bytes))
}

fn interpreter(bytes: &[u8]) -> Option<String> {
    // ELF magic, 64-bit class, little-endian data.
    if bytes.get(..6)? != b"\x7fELF\x02\x01" {
        return None;
    }
    let u16_at = |at: usize| Some(u16::from_le_bytes(bytes.get(at..at + 2)?.try_into().ok()?));
    let u32_at = |at: usize| Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?));
    let u64_at = |at: usize| {
        let value = u64::from_le_bytes(bytes.get(at..at + 8)?.try_into().ok()?);
        usize::try_from(value).ok()
    };
    let program_headers = u64_at(0x20)?;
    let entry_size = usize::from(u16_at(0x36)?);
    let count = usize::from(u16_at(0x38)?);
    (0..count).find_map(|index| {
        let header = program_headers.checked_add(index.checked_mul(entry_size)?)?;
        if u32_at(header)? != PT_INTERP {
            return None;
        }
        let offset = u64_at(header + 0x08)?;
        let size = u64_at(header + 0x20)?;
        let raw = bytes.get(offset..offset.checked_add(size)?)?;
        let raw = raw.split(|&b| b == 0).next()?;
        Some(String::from_utf8_lossy(raw).into_owned())
    })
}

/// Refuses a Linux executable whose dynamic loader lives in `/nix/store`.
///
/// # Errors
///
/// * [`DistError::Payload`] naming the loader and how to build portably
/// * [`DistError::Io`] if the file cannot be read
pub fn check_linux_executable(path: &Path) -> Result<()> {
    match elf_interpreter(path)? {
        Some(loader) if loader.starts_with("/nix/store/") => Err(DistError::Payload(format!(
            "{} needs the loader {loader}, which only exists on this machine; \
             build release binaries outside a Nix shell (as CI does) or for a musl target",
            path.display()
        ))),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A minimal ELF64 header with one `PT_INTERP` program header pointing
    /// at `loader`.
    fn elf_with_interpreter(loader: &str) -> Vec<u8> {
        let mut bytes = vec![0_u8; 0x40 + 0x38];
        bytes[..6].copy_from_slice(b"\x7fELF\x02\x01");
        bytes[0x20..0x28].copy_from_slice(&0x40_u64.to_le_bytes());
        bytes[0x36..0x38].copy_from_slice(&0x38_u16.to_le_bytes());
        bytes[0x38..0x3a].copy_from_slice(&1_u16.to_le_bytes());
        let header = 0x40;
        bytes[header..header + 4].copy_from_slice(&PT_INTERP.to_le_bytes());
        let offset = bytes.len() as u64;
        let size = loader.len() as u64 + 1;
        bytes[header + 0x08..header + 0x10].copy_from_slice(&offset.to_le_bytes());
        bytes[header + 0x20..header + 0x28].copy_from_slice(&size.to_le_bytes());
        bytes.extend_from_slice(loader.as_bytes());
        bytes.push(0);
        bytes
    }

    #[test]
    fn reads_the_requested_loader() {
        let bytes = elf_with_interpreter("/lib64/ld-linux-x86-64.so.2");
        assert_eq!(
            interpreter(&bytes).as_deref(),
            Some("/lib64/ld-linux-x86-64.so.2")
        );
        assert_eq!(interpreter(b"#!/bin/sh\n"), None);
        assert_eq!(
            interpreter(&bytes[..0x30]),
            None,
            "truncated headers are not ELF"
        );
    }

    #[test]
    fn refuses_nix_store_loaders() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tool");
        std::fs::write(
            &path,
            elf_with_interpreter("/nix/store/abc-glibc/lib/ld-linux-x86-64.so.2"),
        )
        .unwrap();
        let error = check_linux_executable(&path).unwrap_err().to_string();
        assert!(error.contains("only exists on this machine"), "{error}");
        std::fs::write(&path, elf_with_interpreter("/lib64/ld-linux-x86-64.so.2")).unwrap();
        check_linux_executable(&path).unwrap();
    }

    #[test]
    fn the_test_binary_itself_is_readable() {
        let current = std::env::current_exe().unwrap();
        // Whatever it requests, reading it must not fail.
        elf_interpreter(&current).unwrap();
    }
}
