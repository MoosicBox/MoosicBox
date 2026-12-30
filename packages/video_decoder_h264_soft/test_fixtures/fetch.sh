#!/usr/bin/env bash
# Fetches the H.264 conformance streams of FFmpeg's FATE suite and the per-frame checksums
# FFmpeg's own decoder gives for them. The tests skip what is absent, so running this is
# optional; nothing it fetches is checked in or shipped.
#
# Usage: fetch.sh [directory]    (default: next to this script, in `fate/`)
set -euo pipefail

out="${1:-$(cd "$(dirname "$0")" && pwd)/fate}"
samples=https://fate-suite.ffmpeg.org/h264-conformance
tests=https://raw.githubusercontent.com/FFmpeg/FFmpeg/master/tests
mkdir -p "$out"

# "<test name> <sample path>" for each frame checksum test.
curl -sfL "$tests/fate/h264.mak" |
    sed -nE 's#^fate-h264-conformance-([^:]+): *CMD = framecrc .*h264-conformance/([^ ]+).*#\1 \2#p' |
    xargs -P 8 -L 1 bash -c '
        out=$1 samples=$2 tests=$3 name=$4 path=$5
        [ -s "$out/$name.ref" ] && [ -s "$out/$name.264" ] && exit 0
        curl -sfL --retry 3 -o "$out/$name.264" "$samples/$path" &&
            curl -sfL --retry 3 -o "$out/$name.ref" "$tests/ref/fate/h264-conformance-$name" ||
            echo "could not fetch $name" >&2
    ' _ "$out" "$samples" "$tests"
echo "$(find "$out" -name '*.ref' | wc -l) streams in $out"
