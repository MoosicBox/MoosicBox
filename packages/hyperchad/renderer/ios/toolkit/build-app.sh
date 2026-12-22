#!/usr/bin/env bash
# Builds an iOS Simulator app from a HyperChad app's Rust crate and a folder of
# Swift sources with its Info.plist, using the UIKit toolkit in this directory.
# With --run it installs and launches the app on a booted simulator (booting one
# if none is).
#
#     build-app.sh --workspace DIR --crate NAME --app DIR --name NAME \
#         [--release] [--run] [--cargo-arg ARG]... [--framework NAME]...
#         [--header FILE]...
#
# --workspace is the Cargo workspace holding --crate, which must build a
# `staticlib` exporting `hyperchad.h` (`hyperchad_renderer_ios::export_app!`).
# --app holds the app's Swift sources and Info.plist, whose CFBundleExecutable
# must be --name, and optionally a Resources folder copied into the app (such
# as its icons). The app is written to <workspace>/target/ios/<name>.app.
# --framework links another system framework the Rust library uses (such as
# AudioToolbox and AVFAudio for audio). --header makes the C functions an app's
# own library exports (beyond `hyperchad.h`) callable from its Swift.
#
# Run where Rust has the iOS targets and Xcode is installed (`nix develop .#ios`
# in MoosicBox).
set -euo pipefail

toolkit="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
workspace=""
crate=""
app_dir=""
name=""
profile=debug
run=false
cargo_extra=()
frameworks=()
headers=()
while [ $# -gt 0 ]; do
    case "$1" in
        --workspace) workspace="$(cd "$2" && pwd)"; shift 2 ;;
        --crate) crate="$2"; shift 2 ;;
        --app) app_dir="$(cd "$2" && pwd)"; shift 2 ;;
        --name) name="$2"; shift 2 ;;
        --release) profile=release; shift ;;
        --run) run=true; shift ;;
        --cargo-arg) cargo_extra+=("$2"); shift 2 ;;
        --framework) frameworks+=(-framework "$2"); shift 2 ;;
        --header) headers+=("$(cd "$(dirname "$2")" && pwd)/$(basename "$2")"); shift 2 ;;
        *) echo "unknown argument: $1" >&2; exit 2 ;;
    esac
done
for required in workspace crate app_dir name; do
    if [ -z "${!required}" ]; then echo "missing --${required/_dir/}" >&2; exit 2; fi
done

case "$(uname -m)" in
    arm64) rust_target=aarch64-apple-ios-sim; swift_target=arm64-apple-ios16.0-simulator ;;
    *) rust_target=x86_64-apple-ios; swift_target=x86_64-apple-ios16.0-simulator ;;
esac

# Xcode's tools, not a C toolchain an outer shell exported.
unset CC CXX LD AR SDKROOT NIX_CFLAGS_COMPILE NIX_LDFLAGS
# C code in the Rust library (ring, ...) targets the same iOS as the app.
export IPHONEOS_DEPLOYMENT_TARGET=16.0

cargo_args=(build -p "$crate" --target "$rust_target")
[ "$profile" = release ] && cargo_args+=(--release)
(cd "$workspace" && cargo "${cargo_args[@]}" ${cargo_extra[@]+"${cargo_extra[@]}"})
library="$workspace/target/$rust_target/$profile/lib${crate}.a"

app="$workspace/target/ios/$name.app"
rm -rf "$app"
mkdir -p "$app"
cp "$app_dir/Info.plist" "$app/Info.plist"
if [ -d "$app_dir/Resources" ]; then cp -R "$app_dir/Resources/." "$app/"; fi

# Swift sees `hyperchad.h` and the app's own headers through one bridging
# header.
bridging="$workspace/target/ios/$name-bridging.h"
mkdir -p "$(dirname "$bridging")"
{
    echo "#include \"$toolkit/Sources/CHyperChad/include/hyperchad.h\""
    for header in ${headers[@]+"${headers[@]}"}; do echo "#include \"$header\""; done
} > "$bridging"

# Debug builds define DEBUG, so an app can enable automation only there.
swift_flags=(-Onone -g -D DEBUG)
[ "$profile" = release ] && swift_flags=(-O)
# The toolkit and the app compile as one module; the bridging header stands in
# for the CHyperChad module of the Swift package. The Rust library is linked by
# path: `-l` could pick a `cdylib` build of the same crate (for Android) instead.
xcrun --sdk iphonesimulator swiftc \
    -target "$swift_target" \
    -swift-version 5 \
    "${swift_flags[@]}" \
    -module-name "$name" \
    -parse-as-library \
    -import-objc-header "$bridging" \
    "$toolkit"/Sources/HyperChadProtocol/*.swift \
    "$toolkit"/Sources/HyperChadUIKit/*.swift \
    "$toolkit"/Sources/HyperChadSwiftUI/*.swift \
    "$app_dir"/*.swift \
    "$library" \
    -framework UIKit -framework CoreText -framework Security -framework SystemConfiguration \
    ${frameworks[@]+"${frameworks[@]}"} \
    -o "$app/$name"

codesign --force --sign - "$app" >/dev/null
echo "built $app"

if [ "$run" = true ]; then
    bundle="$(/usr/libexec/PlistBuddy -c 'Print :CFBundleIdentifier' "$app/Info.plist")"
    if ! xcrun simctl list devices booted | grep -q Booted; then
        device="$(xcrun simctl list devices available | grep -m1 -E 'iPhone' | sed -E 's/.*\(([0-9A-F-]{36})\).*/\1/')"
        xcrun simctl boot "$device"
    fi
    xcrun simctl install booted "$app"
    xcrun simctl terminate booted "$bundle" >/dev/null 2>&1 || true
    xcrun simctl launch booted "$bundle"
fi
