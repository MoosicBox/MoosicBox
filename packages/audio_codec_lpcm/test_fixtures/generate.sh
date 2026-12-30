#!/usr/bin/env bash
# Generates disc LPCM in every layout ffmpeg can write into generated/ next to this script:
#   NAME.lpcm   packets with their headers, one after the other
#   NAME.sizes  their sizes in bytes, one per line
#   NAME.f32le  what they decode to, interleaved
#
# Needs ffmpeg. Usage: generate.sh

set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
out=$here/generated
tmp=$(mktemp -d "$here/generated.tmp.XXXXXX")
trap 'rm -rf "$tmp"' EXIT
cd "$tmp"

ff() { ffmpeg -nostdin -loglevel error -y "$@"; }

# lpcm ENCODER RATE SAMPLE_FORMAT LAYOUT CHANNELS
lpcm() {
    local encoder=$1 rate=$2 sample=$3 layout=$4 channels=$5 name tones i pcm=s16le
    [[ $sample == s32 ]] && pcm=s24le
    name=${encoder#pcm_}_${pcm%le}_${rate}_$(tr -d '()' <<<"${layout//./_}")
    tones=
    for ((i = 1; i <= channels; i++)); do
        tones+="${tones:+|}0.$i*sin(2*PI*$((i * 150))*t)"
    done
    ff -f lavfi -i "aevalsrc=$tones:s=$rate:c=$layout:d=0.1" -c:a "pcm_$pcm" "$name.wav"
    ff -i "$name.wav" -c:a "$encoder" -sample_fmt "$sample" -map 0:a -f data "$name.lpcm" \
        -c:a "$encoder" -sample_fmt "$sample" -map 0:a -f framecrc "$name.crc"
    grep -v '^#' "$name.crc" | tr -d ' ' | cut -d, -f5 >"$name.sizes"
    ff -i "$name.wav" -c:a pcm_f32le -f f32le "$name.f32le"
    rm "$name.wav" "$name.crc"
}

for sample in s16 s32; do
    for rate in 48000 96000; do
        for layout in mono:1 stereo:2 '5.1(side):6' 7.1:8; do
            # A DVD has no room for more than 9.8 Mbit/s.
            bits=24
            [[ $sample == s16 ]] && bits=16
            if ((rate * bits * ${layout#*:} <= 9800000)); then
                lpcm pcm_dvd $rate $sample "${layout%:*}" "${layout#*:}"
            fi
        done
    done
    for rate in 48000 192000; do
        for layout in mono:1 stereo:2 3.0:3 '3.0(back):3' 4.0:4 'quad(side):4' '5.0(side):5' \
            '5.1(side):6' 7.0:7 7.1:8; do
            # ffmpeg 6.1 clears the top byte of five of these eight channels.
            [[ $layout$sample == 7.1:8s32 ]] && continue
            lpcm pcm_bluray $rate $sample "${layout%:*}" "${layout#*:}"
        done
    done
done

rm -rf "$out"
mv "$tmp" "$out"
chmod 755 "$out"
