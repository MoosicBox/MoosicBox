#!/usr/bin/env bash
# Fetches the VC-1 streams of the Advanced profile in FFmpeg's FATE suite and the per-frame
# checksums FFmpeg's own decoder gives for them. The tests skip what is absent, so running
# this is optional; nothing it fetches is checked in or shipped.
#
# Usage: fetch.sh [directory]    (default: next to this script, in `fate/`)
set -euo pipefail

out="${1:-$(cd "$(dirname "$0")" && pwd)/fate}"
samples=https://fate-suite.ffmpeg.org
references=https://raw.githubusercontent.com/FFmpeg/FFmpeg/master/tests/ref/fate
mkdir -p "$out"

# fetch <file> <url>
fetch() {
    [ -s "$out/$1" ] && return
    curl -sfL --retry 3 -o "$out/$1" "$2" || echo "could not fetch $1" >&2
}

for name in SA00040 SA00050 SA10091 SA10143 SA20021 ilaced_twomv; do
    fetch "$name.vc1" "$samples/vc1/$name.vc1"
    fetch "$name.ref" "$references/vc1_${name,,}"
done
fetch vc1-ism.ism "$samples/isom/vc1-wmapro.ism"
fetch vc1-ism.ref "$references/vc1-ism"
echo "$(find "$out" -name '*.ref' | wc -l) streams in $out"
