#!/usr/bin/env bash
# Fetches the DTS streams of FFmpeg's FATE suite into generated/ next to this script, and has
# ffmpeg decode them:
#   NAME        the stream
#   NAME.s32le  its samples as the fixed-point decoder gives them, interleaved
#   NAME.f32le  its samples as the floating-point decoder gives them, unless it is lossless
#
# The tests skip what is absent. Nothing this fetches is checked in or shipped.
# Needs curl and ffmpeg. Usage: generate.sh

set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
out=$here/generated
tmp=$(mktemp -d "$here/generated.tmp.XXXXXX")
trap 'rm -rf "$tmp"' EXIT

fetch() {
    local name=${1##*/}
    curl -sfL --retry 3 -o "$tmp/$name" "https://fate-suite.ffmpeg.org/dts/$1"
    cd "$tmp"
    decode() { ffmpeg -nostdin -loglevel error -y "${@:2}" -i "$name" -f "$1" "$name.$1"; }
    decode s32le -flags +bitexact -c:a dca
    case $name in
        xll* | master* | dtsx*) ;;
        *) decode f32le -c:a dca ;;
    esac
}

suite=dcadec-suite
fetch master_audio_7.1_24bit.dts &
fetch dts_es.dts &
wait -n
for name in core_51_24_48_768_0 core_51_24_48_768_1 x96_51_24_96_1509 x96_xch_61_24_96_3840 \
    x96_xxch_71_24_96_3840 xbr_51_24_48_3840 xbr_xch_61_24_48_3840 xbr_xxch_71_24_48_3840 \
    xch_61_24_48_768 xll_51_16_192_768_0 xll_51_16_192_768_1 xll_51_24_48_768 \
    xll_51_24_48_none xll_71_24_48_768_0 xll_71_24_48_768_1 xll_71_24_96_768 \
    xll_x96_51_24_96_1509 xll_xch_61_24_48_768 xxch_71_24_48_2046; do
    fetch "$suite/$name.dtshd" &
    # Four at a time, stopping at the first failure.
    while (($(jobs -rp | wc -l) >= 4)); do wait -n; done
done
while (($(jobs -p | wc -l) > 0)); do wait -n; done

rm -rf "$out"
mv "$tmp" "$out"
chmod 755 "$out"
