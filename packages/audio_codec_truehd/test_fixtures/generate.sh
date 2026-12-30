#!/usr/bin/env bash
# Fetches the TrueHD and MLP streams of FFmpeg's FATE suite into generated/ next to this
# script, encodes more with ffmpeg, and has ffmpeg decode them all:
#   NAME        the stream
#   NAME.s32le  its samples, interleaved
#
# The tests skip what is absent. Nothing this fetches is checked in or shipped.
# Needs curl and ffmpeg. Usage: generate.sh

set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
out=$here/generated
tmp=$(mktemp -d "$here/generated.tmp.XXXXXX")
trap 'rm -rf "$tmp"' EXIT

run() { ffmpeg -nostdin -loglevel error -y "$@"; }

decode() {
    run -f "$1" -i "$tmp/$2" -f s32le "$tmp/$2.s32le"
}

fetch() {
    curl -sfL --retry 3 -o "$tmp/$3" "https://fate-suite.ffmpeg.org/$2"
    decode "$1" "$3"
}

fetch truehd truehd/atmos.thd atmos.thd &
fetch truehd truehd/ticket-1726-monocut.thd mono.thd &
fetch truehd lossless-audio/truehd_5.1.raw surround.thd &
fetch mlp lossless-audio/luckynight-partial.mlp luckynight.mlp &

# Tones and noise, different in every channel, with a silent and a loud part.
source=
for ((i = 0; i < 6; i++)); do
    source+="(0.3*sin(2*PI*$((110 * (i * 2 + 3)))*t)+0.05*sin(2*PI*$((997 * (i + 2)))*t)"
    source+="+(random($i)-0.5)*(0.01+0.9*between(t\,0.3\,0.35)))*(1-between(t\,0.15\,0.2))"
    ((i == 5)) || source+='|'
done

encode() {
    local codec=$1 layout=$2 rate=$3 format=$4 name=$5
    shift 5
    run -f lavfi -i "aevalsrc=$source:c=5.1:s=$rate:d=0.5" \
        -af "channelmap=$(map "$layout"):$layout" \
        -strict experimental -c:a "$codec" -sample_fmt "$format" "$@" -f "$codec" "$tmp/$name"
    decode "$codec" "$name"
}

# The first channels of the source, whichever the layout has.
map() {
    local count
    case $1 in
        mono) count=1 ;; stereo) count=2 ;; 2.1 | 3.0 | '3.0(back)') count=3 ;;
        quad | 3.1 | 4.0) count=4 ;; 4.1 | 5.0 | '5.0(side)') count=5 ;; *) count=6 ;;
    esac
    seq -s '|' 0 $((count - 1))
}

wait -n && wait -n && wait -n && wait -n
for layout in mono stereo 2.1 3.0 '3.0(back)' quad 3.1 4.0 4.1 5.0 5.1; do
    encode mlp "$layout" 48000 s32p "encoded_${layout//[()]/_}.mlp" &
    while (($(jobs -rp | wc -l) >= 4)); do wait -n; done
done
for layout in mono stereo 2.1 3.0 3.1 4.0 4.1 '5.0(side)' '5.1(side)'; do
    encode truehd "$layout" 48000 s32p "encoded_${layout//[()]/_}.thd" &
    while (($(jobs -rp | wc -l) >= 4)); do wait -n; done
done
for rate in 44100 88200 96000 176400 192000; do
    encode truehd '5.1(side)' $rate s32p "encoded_$rate.thd" &
    encode mlp stereo $rate s16p "encoded_$rate.mlp" -max_interval 128 -prediction_order search &
    while (($(jobs -rp | wc -l) >= 4)); do wait -n; done
done
while (($(jobs -p | wc -l) > 0)); do wait -n; done

rm -rf "$out"
mv "$tmp" "$out"
chmod 755 "$out"
