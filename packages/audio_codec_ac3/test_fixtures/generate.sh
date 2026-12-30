#!/usr/bin/env bash
# Generates AC-3 streams of every channel layout and sample rate into generated/ next to this
# script:
#   NAME.ac3           the stream
#   NAME.f32le         what ffmpeg decodes it to, without dynamic range control, interleaved
#   NAME.stereo.f32le  the same mixed down to stereo, for NAMEs with more than two channels
#   NAME.mono.f32le    the same mixed down to mono, for NAMEs with more than one channel
#
# ffmpeg's encoder uses no short transforms, delta bit allocation, or phase flags. (Its
# decoder, in 6.1, has faults of its own with the first two.) src/testing.rs covers those.
#
# Needs ffmpeg. Usage: generate.sh

set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
out=$here/generated
tmp=$(mktemp -d "$here/generated.tmp.XXXXXX")
trap 'rm -rf "$tmp"' EXIT
cd "$tmp"

ff() { ffmpeg -nostdin -loglevel error -y "$@"; }

# ac3 LAYOUT CHANNELS LFE_CHANNEL RATE KBPS ENCODER_OPTIONS...: a stream of tones that swell
# and fade, each channel's its own, with some noise. LFE_CHANNEL is -1 without one.
ac3() {
    local layout=$1 channels=$2 lfe=$3 rate=$4 kbps=$5 name sources='' i
    shift 5
    name=$(tr -d '()' <<<"${layout//./_}")_${rate}_$kbps
    for ((i = 0; i < channels; i++)); do
        if ((i == lfe)); then
            sources+="${sources:+|}0.3*sin(2*PI*50*t)"
        else
            sources+="${sources:+|}0.2*sin(2*PI*$((300 + i * 170))*t*(1+t))*(1+sin(2*PI*3*t+$i))"
            sources+="+0.1*sin(2*PI*$((2000 + i * 900))*t)+0.01*(random($i)-0.5)"
        fi
    done
    ff -f lavfi -i "aevalsrc=$sources:s=$rate:c=$layout:d=1" -c:a ac3 -b:a "${kbps}k" \
        -flags:a +bitexact "$@" "$name.ac3"
    ff -drc_scale 0 -i "$name.ac3" -c:a pcm_f32le -f f32le "$name.f32le"
    if ((channels > 2)); then
        ff -drc_scale 0 -downmix stereo -i "$name.ac3" -c:a pcm_f32le -f f32le "$name.stereo.f32le"
    fi
    if ((channels > 1)); then
        ff -drc_scale 0 -downmix mono -i "$name.ac3" -c:a pcm_f32le -f f32le "$name.mono.f32le"
    fi
}

ac3 mono 1 -1 48000 96
ac3 mono 1 -1 32000 64
ac3 stereo 2 -1 48000 96
ac3 stereo 2 -1 48000 448
ac3 stereo 2 -1 44100 192
ac3 stereo 2 -1 32000 128
ac3 3.0 3 -1 48000 256 -center_mixlev 0.5
ac3 '3.0(back)' 3 -1 48000 256 -surround_mixlev 0.707
ac3 4.0 4 -1 48000 320
ac3 'quad(side)' 4 -1 48000 320 -surround_mixlev 0.5
ac3 '5.0(side)' 5 -1 44100 384 -center_mixlev 0.707 -surround_mixlev 0.707
ac3 '5.1(side)' 6 3 48000 224
ac3 '5.1(side)' 6 3 48000 448 -center_mixlev 0.5 -surround_mixlev 0
ac3 '5.1(side)' 6 3 44100 640
ac3 '5.1(side)' 6 3 32000 384

rm -rf "$out"
mv "$tmp" "$out"
chmod 755 "$out"
