#!/usr/bin/env bash
# Builds the HyperChad mobile example (packages/hyperchad/examples/mobile) as an
# iOS Simulator app with the UIKit toolkit, and with `--run` installs and
# launches it on a booted simulator.
#
# Run in `nix develop .#ios` (Rust with the iOS targets; Xcode for the rest):
#
#     packages/hyperchad/renderer/ios/toolkit/Example/build.sh [--release] [--run]
#
# The app is written to target/ios/HyperChadExample.app.
set -euo pipefail
example="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
exec "$example/../build-app.sh" \
    --workspace "$example/../../../../../.." \
    --crate hyperchad_mobile_example \
    --app "$example" \
    --name HyperChadExample \
    "$@"
