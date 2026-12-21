#!/usr/bin/env bash
# Builds the example's Rust static library for the iOS simulator (default) or a
# device (`--device`), where `Flutter/HyperChad.xcconfig` links it from. Run it
# before `flutter build ios` / `flutter run`, where Rust has the iOS targets
# (`nix develop .#ios`).
set -euo pipefail

target=aarch64-apple-ios-sim
[ "${1:-}" = --device ] && target=aarch64-apple-ios
workspace="$(cd "$(dirname "$0")/../../../../../.." && pwd)"

# Xcode's tools, not a C toolchain an outer shell exported.
unset CC CXX LD AR SDKROOT NIX_CFLAGS_COMPILE NIX_LDFLAGS
# C code in the Rust library (ring, ...) targets the same iOS as the app.
export IPHONEOS_DEPLOYMENT_TARGET=13.0

cd "$workspace"
CARGO_TARGET_DIR="$workspace/target/flutter" \
    cargo build -p hyperchad_mobile_example --features flutter --target "$target"
