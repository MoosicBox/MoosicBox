#!/usr/bin/env bash
# Builds MoosicBox for the iOS Simulator with HyperChad's UIKit toolkit, and
# with `--run` installs and launches it on a booted simulator.
#
#     packages/app/mobile/ios/build.sh [--release] [--run]
#
# Run in `nix develop .#ios` (Rust with the iOS targets, and Xcode). The app is
# written to target/ios/MoosicBox.app.
set -euo pipefail

ios="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo="$(cd "$ios/../../../.." && pwd)"
exec "$repo/packages/hyperchad/renderer/ios/toolkit/build-app.sh" \
    --workspace "$repo" \
    --crate moosicbox_app_mobile \
    --app "$ios" \
    --name MoosicBox \
    --framework AudioToolbox \
    --framework AVFAudio \
    --framework MediaPlayer \
    --header "$ios/moosicbox_media.h" \
    "$@"
