//! Decides which hardware SHA-256 backends are compiled in.
//!
//! With `std` a backend is compiled for its architecture and chosen at run time by feature
//! detection. Without `std` there is no detection, so a backend is compiled only when the
//! target enables every feature it needs: its instructions can't even be compiled for a
//! target such as `x86_64-unknown-none`, which turns SSE off.

use std::env;

fn main() {
    println!("cargo::rustc-check-cfg=cfg(sha256_armv8)");
    println!("cargo::rustc-check-cfg=cfg(sha256_sha_ni)");

    let std = env::var_os("CARGO_FEATURE_STD").is_some();
    let arch = env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    let features = env::var("CARGO_CFG_TARGET_FEATURE").unwrap_or_default();
    let enabled = |needed: &[&str]| {
        needed
            .iter()
            .all(|feature| features.split(',').any(|enabled| enabled == *feature))
    };

    if arch == "aarch64" && (std || enabled(&["sha2"])) {
        println!("cargo::rustc-cfg=sha256_armv8");
    }
    if arch == "x86_64" && (std || enabled(&["sha", "sse2", "ssse3", "sse4.1"])) {
        println!("cargo::rustc-cfg=sha256_sha_ni");
    }
}
