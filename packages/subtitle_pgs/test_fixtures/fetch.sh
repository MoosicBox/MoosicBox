#!/usr/bin/env bash
# Fetches the PGS stream of a disc from FFmpeg's FATE suite. The test that uses it skips
# without it; it is not checked in or shipped.
#
# Usage: fetch.sh
set -euo pipefail

out="$(cd "$(dirname "$0")" && pwd)/fate"
mkdir -p "$out"
curl -sfL --retry 3 -o "$out/pgs_sub.sup" https://fate-suite.ffmpeg.org/sub/pgs_sub.sup
