#!/usr/bin/env bash
# Fetches the VobSub files of a disc from FFmpeg's FATE suite. The test that uses them skips
# without them; they are not checked in or shipped.
#
# Usage: fetch.sh
set -euo pipefail

out="$(cd "$(dirname "$0")" && pwd)/fate"
mkdir -p "$out"
for file in vobsub.idx vobsub.sub; do
    curl -sfL --retry 3 -o "$out/$file" "https://fate-suite.ffmpeg.org/sub/$file"
done
