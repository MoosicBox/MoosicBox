#!/usr/bin/env bash
# Measures how fast ffmpeg transcodes two of the fixtures to H.264 (libx264, veryfast,
# CRF 23) at each rung of the ladder, as the reference for the video pipeline's own
# speed. Prints a Markdown table. Takes about a minute; run generate.sh first and leave
# the machine alone meanwhile. The runs are one after the other on purpose.
#
# Usage: baseline.sh

set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/generated"

# measure FILE LOOPS FFMPEG_OPTIONS...: frames per second of wall-clock time
measure() {
    local file=$1 loops=$2 expected log
    shift 2
    expected=$(($(ffprobe -loglevel error -select_streams v -count_packets \
        -show_entries stream=nb_read_packets -of default=nw=1:nk=1 "$file") * loops))
    log=$(ffmpeg -nostdin -hide_banner -loglevel info -nostats -benchmark -progress pipe:1 \
        -stream_loop $((loops - 1)) -i "$file" -map 0:v -fps_mode passthrough "$@" -f null - 2>&1)
    # Counts the frames that came out, so that a run cut short can't look fast.
    awk -v expected="$expected" '
        /^frame=/ { frames = substr($0, 7) + 0 }
        /^bench: utime/ { sub(/.*rtime=/, ""); time = $0 + 0 }
        END {
            if (frames != expected || time <= 0) {
                print "baseline.sh: " frames " frames instead of " expected >"/dev/stderr"
                exit 1
            }
            printf "%.0f", frames / time
        }' <<<"$log"
}

# row LABEL FILE LOOPS SOURCE_RATE ASPECT DEINTERLACE
row() {
    local label=$1 file=$2 loops=$3 rate=$4 aspect=$5 filters=$6 height width fps
    printf '| %s' "$label"
    fps=$(measure "$file" $((loops * 4)))
    printf ' | %s (%s×)' "$fps" "$(awk "BEGIN { printf \"%.1f\", $fps / ($rate) }")"
    for height in 1080 720 480 360; do
        width=$(awk "BEGIN { printf \"%d\", int($height * $aspect / 2 + 0.5) * 2 }")
        fps=$(measure "$file" "$loops" -vf "${filters}scale=$width:$height,setsar=1" \
            -c:v libx264 -preset veryfast -crf 23)
        printf ' | %s (%s×)' "$fps" "$(awk "BEGIN { printf \"%.1f\", $fps / ($rate) }")"
    done
    echo ' |'
}

echo '| Source | Decode only | 1080p | 720p | 480p | 360p |'
echo '| --- | --- | --- | --- | --- | --- |'
row 'MPEG-2 480i, 29.97 fps' mkv_mpeg2_interlaced_ac3.mkv 20 30000/1001 4/3 bwdif=mode=send_frame,
row 'H.264 1080p, 23.976 fps' mkv_h264_ac3.mkv 10 24000/1001 16/9 ''
