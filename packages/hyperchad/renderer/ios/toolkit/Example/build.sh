#!/usr/bin/env bash
# Builds the HyperChad mobile example (packages/hyperchad/examples/mobile) as an
# iOS Simulator app with the UIKit toolkit, and with `--run` installs and
# launches it on a booted simulator (booting one if none is).
#
# Run in `nix develop .#ios` (Rust with the iOS targets; Xcode for the rest):
#
#     packages/hyperchad/renderer/ios/toolkit/Example/build.sh [--release] [--run]
#
# The app is written to target/ios/HyperChadExample.app.
set -euo pipefail

toolkit="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
repo="$(cd "$toolkit/../../../../.." && pwd)"
profile=debug
run=false
for arg in "$@"; do
    case "$arg" in
        --release) profile=release ;;
        --run) run=true ;;
        *) echo "unknown argument: $arg" >&2; exit 2 ;;
    esac
done

case "$(uname -m)" in
    arm64) rust_target=aarch64-apple-ios-sim; swift_target=arm64-apple-ios16.0-simulator ;;
    *) rust_target=x86_64-apple-ios; swift_target=x86_64-apple-ios16.0-simulator ;;
esac

# Xcode's tools, not a C toolchain an outer shell exported.
unset CC CXX LD AR SDKROOT NIX_CFLAGS_COMPILE NIX_LDFLAGS

cargo_args=(build -p hyperchad_mobile_example --target "$rust_target")
[ "$profile" = release ] && cargo_args+=(--release)
(cd "$repo" && cargo "${cargo_args[@]}")

app="$repo/target/ios/HyperChadExample.app"
rm -rf "$app"
mkdir -p "$app"
cp "$toolkit/Example/Info.plist" "$app/Info.plist"

swift_flags=(-Onone -g)
[ "$profile" = release ] && swift_flags=(-O)
# The toolkit and the app compile as one module; the bridging header stands in
# for the CHyperChad module of the Swift package. The Rust library is linked by
# path: `-l` would pick the crate's Android `cdylib` build, a dylib, instead.
xcrun --sdk iphonesimulator swiftc \
    -target "$swift_target" \
    -swift-version 5 \
    "${swift_flags[@]}" \
    -module-name HyperChadExample \
    -parse-as-library \
    -import-objc-header "$toolkit/Sources/CHyperChad/include/hyperchad.h" \
    "$toolkit"/Sources/HyperChadProtocol/*.swift \
    "$toolkit"/Sources/HyperChadUIKit/*.swift \
    "$toolkit"/Example/*.swift \
    "$repo/target/$rust_target/$profile/libhyperchad_mobile_example.a" \
    -framework UIKit -framework CoreText -framework Security -framework SystemConfiguration \
    -o "$app/HyperChadExample"

codesign --force --sign - "$app" >/dev/null
echo "built $app"

if [ "$run" = true ]; then
    if ! xcrun simctl list devices booted | grep -q Booted; then
        device="$(xcrun simctl list devices available | grep -m1 -E 'iPhone' | sed -E 's/.*\(([0-9A-F-]{36})\).*/\1/')"
        xcrun simctl boot "$device"
    fi
    xcrun simctl install booted "$app"
    xcrun simctl terminate booted com.hyperchad.example >/dev/null 2>&1 || true
    xcrun simctl launch booted com.hyperchad.example
fi
