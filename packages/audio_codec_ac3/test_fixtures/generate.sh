#!/usr/bin/env bash
# Generates AC-3 and E-AC-3 streams of every channel layout and sample rate into generated/
# next to this script, and fetches the E-AC-3 streams of FFmpeg's FATE suite into
# generated/fate/:
#   NAME.ac3, .eac3    the stream
#   NAME.f32le         what ffmpeg decodes it to, without dynamic range control, interleaved
#   NAME.stereo.f32le  the same mixed down to stereo, for NAMEs with more than two channels
#   NAME.mono.f32le    the same mixed down to mono, for NAMEs with more than one channel
#
# ffmpeg's encoder uses no short transforms, delta bit allocation, or phase flags. (Its
# decoder, in 6.1, has faults of its own with the first two.) src/testing.rs covers those.
#
# The tests skip what is absent. Nothing this fetches is checked in or shipped.
# Needs ffmpeg and curl. Usage: generate.sh

set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
out=$here/generated
tmp=$(mktemp -d "$here/generated.tmp.XXXXXX")
trap 'rm -rf "$tmp"' EXIT
cd "$tmp"

ff() { ffmpeg -nostdin -loglevel error -y "$@"; }

# ac3 or eac3 LAYOUT CHANNELS LFE_CHANNEL RATE KBPS ENCODER_OPTIONS...: a stream of tones that swell
# and fade, each channel's its own, with some noise. LFE_CHANNEL is -1 without one.
ac3() { encode ac3 "$@"; }
eac3() { encode eac3 "$@"; }
encode() {
    local codec=$1 layout=$2 channels=$3 lfe=$4 rate=$5 kbps=$6 name sources='' i
    shift 6
    name=$(tr -d '()' <<<"${layout//./_}")_${rate}_$kbps
    if [[ $codec == eac3 ]]; then name=enhanced_$name; fi
    for ((i = 0; i < channels; i++)); do
        if ((i == lfe)); then
            sources+="${sources:+|}0.3*sin(2*PI*50*t)"
        else
            sources+="${sources:+|}0.2*sin(2*PI*$((300 + i * 170))*t*(1+t))*(1+sin(2*PI*3*t+$i))"
            sources+="+0.1*sin(2*PI*$((2000 + i * 900))*t)+0.01*(random($i)-0.5)"
        fi
    done
    ff -f lavfi -i "aevalsrc=$sources:s=$rate:c=$layout:d=1" -c:a "$codec" -b:a "${kbps}k" \
        -flags:a +bitexact "$@" "$name.$codec"
    ff -drc_scale 0 -i "$name.$codec" -c:a pcm_f32le -f f32le "$name.f32le"
    if ((channels > 2)); then
        ff -drc_scale 0 -downmix stereo -i "$name.$codec" -c:a pcm_f32le -f f32le "$name.stereo.f32le"
    fi
    if ((channels > 1)); then
        ff -drc_scale 0 -downmix mono -i "$name.$codec" -c:a pcm_f32le -f f32le "$name.mono.f32le"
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

# Without mixing levels, decoders differ on what they are.
eac3 mono 1 -1 48000 64
eac3 stereo 2 -1 48000 96
eac3 stereo 2 -1 44100 192
eac3 stereo 2 -1 32000 128
eac3 3.0 3 -1 48000 256 -loro_cmixlev 0.5
eac3 '3.0(back)' 3 -1 48000 256 -loro_surmixlev 0.5
eac3 4.0 4 -1 48000 320 -loro_cmixlev 0.707 -loro_surmixlev 0.5
eac3 'quad(side)' 4 -1 48000 320 -loro_surmixlev 0.707
eac3 '5.0(side)' 5 -1 44100 384 -loro_cmixlev 1 -loro_surmixlev 0.841
eac3 '5.1(side)' 6 3 48000 224 -loro_cmixlev 0.5 -loro_surmixlev 0
# Three, two, and one block to a syncframe.
eac3 '5.1(side)' 6 3 48000 1536 -loro_cmixlev 0.707 -loro_surmixlev 0.707
eac3 '5.1(side)' 6 3 48000 3072 -loro_cmixlev 0.707 -loro_surmixlev 0.707
eac3 '5.1(side)' 6 3 48000 6144 -loro_cmixlev 0.707 -loro_surmixlev 0.707

mkdir fate
for name in coupling_aht.ec3 csi_miami_5.1_256_spx_small.eac3 \
    csi_miami_stereo_128_spx_small.eac3 matrix2_commentary1_stereo_192_small.eac3 \
    serenity_english_5.1_1536_small.eac3 the_great_wall_7.1.eac3; do
    stem=fate/${name%.*}
    curl -sfL --retry 3 -o "$stem.eac3" "https://fate-suite.ffmpeg.org/eac3/$name"
    ff -drc_scale 0 -i "$stem.eac3" -c:a pcm_f32le -f f32le "$stem.f32le"
done

rm -rf "$out"
mv "$tmp" "$out"
chmod 755 "$out"
