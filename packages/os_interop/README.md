# MoosicBox OS Interop

Helpers for working across operating system conventions.

## Overview

The package converts paths written from WSL (Windows Subsystem for Linux)
into Windows paths. WSL mounts each Windows drive under `/mnt/<drive letter>`,
so a client running in WSL may send `/mnt/c/Music` for the folder Windows
calls `C:\Music`.

- `path::to_native_path` converts a path to the form this computer uses: the
  WSL conversion on Windows, unchanged everywhere else.
- `path::wsl_to_windows_path` always does the conversion, whatever operating
  system it runs on.

Only a single-letter mount at the very start of a path counts as a drive.
`/mnt/data/song.flac` keeps its `mnt` and `data` directories and only has its
separators changed.

## Installation

```toml
[dependencies]
moosicbox_os_interop = "0.1.0"
```

## Usage

```rust
use moosicbox_os_interop::path::{to_native_path, wsl_to_windows_path};

assert_eq!(wsl_to_windows_path("/mnt/c/Music/song.flac"), "C:\\Music\\song.flac");

// `C:\Music\song.flac` on Windows, `/mnt/c/Music/song.flac` elsewhere.
let path = to_native_path("/mnt/c/Music/song.flac");
```

## Cargo features

- `fail-on-warnings`: turn compiler warnings into errors.
