#!/usr/bin/env bash
# Generates the video pipeline's test fixtures and their reference outputs into
# generated/ next to this script. README.md describes every file and format.
#
# This script is the only place in the video pipeline that may use external codec
# tools. Needs ffmpeg and ffprobe (with libx264), mpeg2enc (mjpegtools) and python3;
# also uses mkvmerge (mkvtoolnix) for the mkvmerge_* files when it is there.
#
# Usage: generate.sh [--no-raw]
#   --no-raw  leave out the large raw .yuv files; the checksum lists stay complete

# `parallel` sets `scratch` for the functions it runs, in their own subshells.
# shellcheck disable=SC2030,SC2031

set -euo pipefail

here=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
out=$here/generated
raw=1

for arg in "$@"; do
    case $arg in
        --no-raw) raw=0 ;;
        *)
            sed -n '2,/^$/s/^# \{0,1\}//p' "${BASH_SOURCE[0]}"
            exit 2
            ;;
    esac
done

for tool in ffmpeg ffprobe mpeg2enc python3; do
    if ! command -v "$tool" >/dev/null; then
        echo "generate.sh: $tool is missing (Debian/Ubuntu: apt install ffmpeg mjpegtools mkvtoolnix python3)" >&2
        exit 1
    fi
done

# Everything is made in a temporary directory that replaces generated/ only when all
# of it is complete, so tests never see half a set.
tmp=$(mktemp -d "$here/generated.tmp.XXXXXX")
trap 'rm -rf "$tmp"' EXIT
work=$tmp/work
mkdir "$work"
cd "$tmp"

readonly FILM=24000/1001 NTSC_FIELDS=60000/1001 PAL_FIELDS=50
readonly FILM_FRAMES=48

step() { echo "==> $*"; }

# parallel COMMAND...: runs the functions at the same time, each with its own directory
# for intermediate files; fails when one of them does
parallel() {
    local command pids=() pid failed=0
    for command in "$@"; do
        (
            scratch=$(mktemp -d "$work/scratch.XXXXXX")
            $command
        ) &
        pids+=($!)
    done
    for pid in "${pids[@]}"; do
        wait "$pid" || failed=1
    done
    return "$failed"
}

ff() {
    ffmpeg -nostdin -hide_banner -loglevel error -xerror -y -threads 1 -filter_threads 1 \
        -filter_complex_threads 1 "$@"
}

probe() { ffprobe -hide_banner -loglevel error "$@"; }

# --- Sources -----------------------------------------------------------------

# scene WIDTH HEIGHT RATE MATRIX: a filter graph with a slow zoom over fine detail, a
# test pattern (hard edges, saturated colours) that moves in both directions, and noise.
scene() {
    local patch_w=$(($1 / 3 / 2 * 2)) patch_h=$(($2 / 3 / 2 * 2))
    echo "mandelbrot=s=$1x$2:r=$3:start_scale=2:end_scale=0.05:end_pts=6*$3:maxiter=400,\
scale=out_color_matrix=$4:out_range=tv:flags=bicubic+accurate_rnd+bitexact,format=yuv420p[back];\
testsrc2=s=${patch_w}x${patch_h}:r=$3,\
scale=out_color_matrix=$4:out_range=tv:flags=bicubic+accurate_rnd+bitexact,format=yuv420p[patch];\
[back][patch]overlay=x='(W-w)/2*(1+sin(2*PI*t/2.7))':y='(H-h)/2*(1+cos(2*PI*t/3.1))',\
noise=alls=5:allf=t:all_seed=7"
}

# surround and stereo sources: a different tone per channel (finds swapped channels), a
# sweep and short bursts in the front channels (finds offsets, makes encoders switch
# blocks).
audio_sources() {
    local sweep="0.15*sin(2*PI*(200*t+2000*t*t))"
    local burst="0.35*sin(2*PI*3000*t)*lt(mod(t+0.1,0.5),0.01)"
    local left="0.25*sin(2*PI*330*t)+$sweep+$burst"
    local right="0.25*sin(2*PI*440*t)+$burst"
    ff -f lavfi -i "aevalsrc=exprs='$left|$right|0.3*sin(2*PI*550*t)|0.4*sin(2*PI*55*t)|0.2*sin(2*PI*660*t)|0.2*sin(2*PI*770*t)':channel_layout=5.1(side):sample_rate=48000:duration=2" \
        -c:a pcm_s24le "$work/surround_s24.wav"
    ff -f lavfi -i "aevalsrc=exprs='$left|$right':channel_layout=stereo:sample_rate=48000:duration=2" \
        -c:a pcm_s24le "$work/stereo_s24.wav"
    ff -f lavfi -i "aevalsrc=exprs='$left|$right':channel_layout=stereo:sample_rate=48000:duration=2" \
        -c:a pcm_s16le "$work/stereo_s16.wav"
}

# --- References --------------------------------------------------------------

# video_reference FILE: FILE's frames in display order as FILE-stem.yuv and .frames
video_reference() {
    local file=$1 name=${1%.*} format idct=()
    # An integer IDCT with the same result on every machine.
    [[ $file == *.m2v ]] && idct=(-idct simple)
    format=$(probe -select_streams v -show_entries stream=width,height,pix_fmt -of compact=p=0 "$file" |
        sed -E 's/^width=([0-9]+)\|height=([0-9]+)\|pix_fmt=([^|]+).*/\3 \1x\2/')

    ff -flags:v bitexact "${idct[@]}" -i "$file" -map 0:v -fps_mode passthrough \
        -f rawvideo "$name.yuv" -map 0:v -fps_mode passthrough -f framemd5 "$scratch/md5"
    probe -select_streams v -of compact=p=0 -show_entries \
        frame=pict_type,interlaced_frame,top_field_first,repeat_pict "$file" >"$scratch/info"
    grep -v '^#' "$scratch/md5" | tr -d ' ' >"$scratch/sums"
    if [[ $(wc -l <"$scratch/sums") != $(wc -l <"$scratch/info") ]]; then
        echo "generate.sh: frame counts of $file differ" >&2
        exit 1
    fi

    {
        echo "# format $format"
        echo "# columns index type interlaced top_field_first repeat_first_field bytes md5"
        paste -d'|' "$scratch/info" "$scratch/sums" | awk -F'|' '{
            split("", value)
            for (i = 1; i < NF; i++) {
                split($i, pair, "=")
                value[pair[1]] = pair[2]
            }
            split($NF, sum, ",")
            print NR - 1, value["pict_type"], value["interlaced_frame"], value["top_field_first"],
                (value["repeat_pict"] > 0 ? 1 : 0), sum[5], sum[6]
        }'
    } >"$name.frames"
    [[ $raw == 1 ]] || rm "$name.yuv"
}

# audio_reference FILE SAMPLE_FORMAT: FILE's PCM as FILE-stem.SAMPLE_FORMAT and .pcm
audio_reference() {
    local file=$1 sample=$2 name=${1%.*} drc=() channels
    # Without the dynamic range compression a player may apply.
    [[ $file == *.ac3 || $file == *.eac3 ]] && drc=(-drc_scale 0)
    channels=$(probe -show_entries stream=channels,channel_layout -of csv=p=0 "$file" | tr , ' ')
    ff -flags:a bitexact "${drc[@]}" -i "$file" -map 0:a -c:a "pcm_$sample" -f "$sample" "$name.$sample" \
        -map 0:a -af asetnsamples=n=1536:p=0 -c:a "pcm_$sample" -f framemd5 "$scratch/md5"
    {
        echo "# format $sample 48000 $channels"
        echo "# columns index samples bytes md5"
        grep -v '^#' "$scratch/md5" | tr -d ' ' | awk -F, '{ print NR - 1, $4, $5, $6 }'
    } >"$name.pcm"
}

# packet_reference FILE.mkv: the packets of all tracks in file order, as stored
packet_reference() {
    local file=$1
    {
        probe -show_streams -show_data_hash MD5 -of compact=p=0 "$file" | awk -F'|' '{
            split("", value)
            for (i = 1; i <= NF; i++) {
                at = index($i, "=")
                value[substr($i, 1, at - 1)] = substr($i, at + 1)
            }
            hash = value["extradata_hash"]
            sub(/^MD5:/, "", hash)
            print "# track", value["index"], value["codec_type"], value["codec_name"],
                value["time_base"], value["extradata_size"] + 0, (hash == "" ? "-" : hash)
        }'
        echo "# columns track pts duration keyframe bytes md5"
        probe -fflags +noparse+nofillin -show_packets -show_data_hash MD5 -of compact=p=0 "$file" |
            awk -F'|' '
                function known(text) { return text == "" || text == "N/A" ? "-" : text }
                {
                    split("", value)
                    for (i = 1; i <= NF; i++) {
                        at = index($i, "=")
                        value[substr($i, 1, at - 1)] = substr($i, at + 1)
                    }
                    hash = value["data_hash"]
                    sub(/^MD5:/, "", hash)
                    print value["stream_index"], known(value["pts"]), known(value["duration"]),
                        (value["flags"] ~ /K/ ? 1 : 0), value["size"], hash
                }'
    } >"${file%.*}.packets"
}

# subtitle_reference FILE WIDTH HEIGHT: adds pictures to make_pgs.py's event list
subtitle_reference() {
    local file=$1 name=${1%.*} index start end x y w h forced sum
    : >"$name.rgba"
    while read -r index start end x y w h forced; do
        if [[ $index == "#" ]]; then
            echo "$index $start $end $x $y $w $h $forced"
            continue
        fi
        # Over a transparent canvas, in the middle of the event.
        ff -copyts -i "$file" -filter_complex \
            "color=black@0:s=$2x$3:r=20:d=2,format=rgba[canvas];[canvas][0:s]overlay=format=auto,\
select='eq(n,$(((start + end) / 100)))',crop=$w:$h:$x:$y,format=rgba[v]" \
            -map '[v]' -fps_mode passthrough -f rawvideo "$scratch/picture"
        sum=$(md5sum <"$scratch/picture")
        echo "$index $start $end $x $y $w $h $forced $(wc -c <"$scratch/picture") ${sum%% *}"
        cat "$scratch/picture" >>"$name.rgba"
    done <"$work/$name.events" >"$name.events"
}

# --- MPEG-2 ------------------------------------------------------------------

mpeg2_options=(
    -c:v mpeg2video -pix_fmt yuv420p -g 15 -bf 2 -b:v 7000k -minrate 0 -maxrate 8000k
    -bufsize 1835k -flags:v +bitexact
)

# interlaced_mpeg2 NAME WIDTH HEIGHT FIELD_RATE FRAMES SAR COLOUR EXTRA...: each field is
# its own moment in time
interlaced_mpeg2() {
    local name=$1 w=$2 h=$3 rate=$4 frames=$5 sar=$6 colour=$7 transfer=$7
    shift 7
    # The transfer curve of BT.470 B/G has a name of its own.
    [[ $colour == bt470bg ]] && transfer=gamma28
    ff -filter_complex "$(scene "$w" "$h" "$rate" bt601),interlace=scan=tff:lowpass=linear,setsar=${sar}[v]" \
        -map '[v]' -frames:v "$frames" "${mpeg2_options[@]}" -flags:v +ildct+ilme+bitexact \
        -color_primaries "$colour" -color_trc "$transfer" -colorspace "$colour" "$@" "$name.m2v"
    video_reference "$name.m2v"
}

mpeg2_fixtures() {
    step "MPEG-2: film at 480i with repeat-first-field flags"
    # ffmpeg's encoder can't write the flags, mpeg2enc can.
    ff -filter_complex "$(scene 720 480 $FILM bt601),setsar=32/27[v]" -map '[v]' \
        -frames:v $FILM_FRAMES -f yuv4mpegpipe "$work/film.y4m"
    mpeg2enc -v 0 -f 8 -F 1 -p -I 0 -n n -a 3 -q 5 -b 8000 -R 2 -g 12 -G 15 \
        -o mpeg2_480i_ntsc_telecine.m2v <"$work/film.y4m" 2>/dev/null
    video_reference mpeg2_480i_ntsc_telecine.m2v

    step "MPEG-2: film at 480i with the pulldown in the pictures"
    ff -i "$work/film.y4m" -vf "telecine=first_field=top:pattern=23,setfield=tff" \
        "${mpeg2_options[@]}" -flags:v +ildct+ilme+bitexact mpeg2_480i_ntsc_telecine_hard.m2v
    video_reference mpeg2_480i_ntsc_telecine_hard.m2v

    step "MPEG-2: interlaced 480i and 576i"
    interlaced_mpeg2 mpeg2_480i_ntsc_interlaced 720 480 $NTSC_FIELDS 60 8/9 smpte170m \
        -alternate_scan 1 -intra_vlc 1 -non_linear_quant 1 -qmax 28 -dc 2
    interlaced_mpeg2 mpeg2_576i_pal_interlaced 720 576 $PAL_FIELDS 50 64/45 bt470bg

    step "MPEG-2: interlaced 480i with dual-prime prediction"
    ff -filter_complex "$(scene 720 480 $NTSC_FIELDS bt601),interlace=scan=tff:lowpass=linear,setsar=8/9[v]" \
        -map '[v]' -frames:v 30 -f yuv4mpegpipe "$work/fields.y4m"
    mpeg2enc -v 0 -f 8 -I 1 -z t -n n -a 2 -q 5 -b 8000 -R 0 --dualprime-mpeg2 -g 12 -G 15 \
        -o mpeg2_480i_ntsc_dualprime.m2v <"$work/fields.y4m" 2>/dev/null
    video_reference mpeg2_480i_ntsc_dualprime.m2v
}

# --- H.264 -------------------------------------------------------------------

# h264 NAME WIDTH HEIGHT PROFILE X264_PARAMS
h264() {
    local name=$1 w=$2 h=$3 profile=$4 params=$5
    # Headers in the stream, in front of each IDR picture, not in the container.
    ff -filter_complex "$(scene "$w" "$h" $FILM bt709),setsar=1[v]" -map '[v]' \
        -frames:v $FILM_FRAMES -c:v libx264 -preset medium -crf 20 -pix_fmt yuv420p \
        -profile:v "$profile" -flags:v +bitexact-global_header -color_range tv \
        -color_primaries bt709 -color_trc bt709 -colorspace bt709 \
        -x264-params "threads=1:keyint=24:min-keyint=1:$params" "$work/$name.nut"
    ff -i "$work/$name.nut" -c copy "$name.h264"
    video_reference "$name.h264"
}

h264_720p_cabac() {
    step "H.264: 720p, CABAC"
    h264 h264_720p_cabac 1280 720 high "cabac=1:bframes=3:b-pyramid=normal:ref=4:8x8dct=1:weightp=2"
}

h264_720p_cavlc() {
    step "H.264: 720p, CAVLC"
    h264 h264_720p_cavlc 1280 720 main "cabac=0:bframes=2:ref=3:weightp=0"
}

h264_1080p_cabac() {
    step "H.264: 1080p, CABAC"
    # Like a Blu-ray: four slices, access unit delimiters, HRD, open GOPs.
    h264 h264_1080p_cabac 1920 1080 high \
        "cabac=1:bframes=3:b-pyramid=strict:ref=4:8x8dct=1:slices=4:aud=1:level=4.1:bluray-compat=1:open-gop=1:vbv-maxrate=30000:vbv-bufsize=30000:nal-hrd=vbr"
}

h264_1080p_cavlc() {
    step "H.264: 1080p, CAVLC"
    h264 h264_1080p_cavlc 1920 1080 high "cabac=0:bframes=2:ref=3:8x8dct=1:level=4.1"
}

# --- Audio -------------------------------------------------------------------

# lpcm NAME SOURCE ENCODER SAMPLE_FORMAT: disc LPCM packets with their headers
lpcm() {
    local name=$1 source=$2 encoder=$3 sample=$4 pcm=s16le
    [[ $sample == s32 ]] && pcm=s24le
    ff -i "$work/$source.wav" -c:a "$encoder" -sample_fmt "$sample" -map 0:a -f data "$name.lpcm" \
        -c:a "$encoder" -sample_fmt "$sample" -map 0:a -f framemd5 "$scratch/md5"
    {
        echo "# track 0 audio $encoder 1/48000 0 -"
        echo "# columns track pts duration keyframe bytes md5"
        grep -v '^#' "$scratch/md5" | tr -d ' ' | awk -F, '{ print 0, $3, $4, 1, $5, $6 }'
    } >"$name.packets"
    # LPCM decodes to its source.
    cp "$work/$source.wav" "$name.wav"
    audio_reference "$name.wav" "$pcm"
    rm "$name.wav"
}

audio_fixtures() {
    step "Audio: AC-3, DTS, TrueHD, LPCM"
    audio_sources
    ff -i "$work/stereo_s24.wav" -c:a ac3 -b:a 192k -flags:a +bitexact ac3_2_0.ac3
    ff -i "$work/surround_s24.wav" -c:a ac3 -b:a 448k -flags:a +bitexact ac3_5_1.ac3
    ff -i "$work/surround_s24.wav" -c:a dca -strict -2 -b:a 1536k -flags:a +bitexact dts_5_1.dts
    ff -i "$work/surround_s24.wav" -c:a truehd -strict -2 -flags:a +bitexact truehd_5_1.thd
    audio_reference ac3_2_0.ac3 f32le
    audio_reference ac3_5_1.ac3 f32le
    audio_reference dts_5_1.dts f32le
    audio_reference truehd_5_1.thd s24le
    lpcm lpcm_dvd_s16_2_0 stereo_s16 pcm_dvd s16
    lpcm lpcm_dvd_s24_2_0 stereo_s24 pcm_dvd s32
    lpcm lpcm_bluray_s16_2_0 stereo_s16 pcm_bluray s16
    lpcm lpcm_bluray_s24_5_1 surround_s24 pcm_bluray s32

    # TrueHD is lossless, so its reference has to be the source.
    ff -i "$work/surround_s24.wav" -f s24le "$work/surround.s24le"
    cmp "$work/surround.s24le" truehd_5_1.s24le
}

# --- Subtitles ---------------------------------------------------------------

subtitle_fixtures() {
    step "Subtitles: PGS and DVD bitmaps"
    python3 "$here/make_pgs.py" 1920 1080 8 subtitle_pgs.sup "$work/subtitle_pgs.events"
    subtitle_reference subtitle_pgs.sup 1920 1080

    python3 "$here/make_pgs.py" 720 480 4 "$work/dvd.sup" "$work/subtitle_dvd.events"
    ff -copyts -fix_sub_duration -i "$work/dvd.sup" -c:s dvdsub -flags:s +bitexact \
        -fflags +bitexact subtitle_dvd.mkv
    subtitle_reference subtitle_dvd.mkv 720 480
    packet_reference subtitle_dvd.mkv
}

# --- Matroska ----------------------------------------------------------------

# check_mkv FILE VIDEO [AUDIO...]: the file's tracks are the elementary streams they
# were made from, so those files' references hold for it too
check_mkv() {
    local file=$1 video=$2 track=0 audio idct=()
    shift 2
    [[ $video == *.m2v ]] && idct=(-idct simple)
    ff -flags:v bitexact "${idct[@]}" -i "$file" -map 0:v -fps_mode passthrough -f framemd5 "$scratch/md5"
    if ! diff <(grep -v '^#' "$scratch/md5" | tr -d ' ' | cut -d, -f6) \
        <(grep -v '^#' "${video%.*}.frames" | cut -d' ' -f7) >/dev/null; then
        echo "generate.sh: $file decodes to other frames than $video" >&2
        exit 1
    fi
    for audio in "$@"; do
        ff -fflags +noparse -i "$file" -map "0:a:$track" -c copy \
            -bsf:a setts=ts=N -f data "$scratch/track"
        if [[ $audio == *.wav ]]; then
            ff -i "$audio" -c copy -map 0:a -f data "$scratch/expected"
        else
            cp "$audio" "$scratch/expected"
        fi
        if ! cmp "$scratch/track" "$scratch/expected"; then
            echo "generate.sh: $file has other audio than $audio" >&2
            exit 1
        fi
        track=$((track + 1))
    done
    packet_reference "$file"
}

# mkv NAME VIDEO SUBTITLE|- AUDIO...
mkv() {
    local file=$1.mkv video=$2 subtitle=$3 audio start inputs=() maps=(-map 0:v) index=1
    shift 3
    if [[ $video == *.h264 ]]; then
        # The encoder's output has the timestamps, the elementary stream has none.
        inputs=(-i "$work/${video%.*}.nut")
    else
        inputs=(-fflags +genpts -i "$video")
    fi
    # Without the encoder's delay, so that the first picture is shown at 0 like the audio.
    start=$(probe "${inputs[@]}" -select_streams v -show_entries packet=pts_time -of csv=p=0 | sort -n | head -n 1)
    inputs=(-itsoffset "-$start" "${inputs[@]}")
    for audio in "$@"; do
        inputs+=(-i "$audio")
        maps+=(-map "$index:a")
        index=$((index + 1))
    done
    if [[ $subtitle != - ]]; then
        inputs+=(-i "$subtitle")
        maps+=(-map "$index:s")
    fi
    ff -copyts "${inputs[@]}" "${maps[@]}" -c copy -fflags +bitexact \
        -avoid_negative_ts disabled -cluster_time_limit 500 "$file"
    check_mkv "$file" "$video" "$@"
}

# mkvmerge_mkv NAME VIDEO SUBTITLE AUDIO...: mkvmerge laces audio frames and compresses
# subtitles (zlib), ffmpeg does neither
mkvmerge_mkv() {
    local file=$1.mkv video=$2 subtitle=$3
    shift 3
    mkvmerge --quiet --deterministic 1 --no-date --cluster-length 500ms \
        -o "$file" "$video" "$@" "$subtitle"
    check_mkv "$file" "$video" "$@"
}

matroska_dvd() {
    step "Matroska: DVD-like files"
    mkv mkv_mpeg2_telecine_ac3 mpeg2_480i_ntsc_telecine.m2v subtitle_dvd.mkv ac3_2_0.ac3 ac3_5_1.ac3
    mkv mkv_mpeg2_interlaced_ac3 mpeg2_480i_ntsc_interlaced.m2v - ac3_2_0.ac3
    mkv mkv_mpeg2_pal_ac3 mpeg2_576i_pal_interlaced.m2v - ac3_5_1.ac3
}

matroska_bluray() {
    step "Matroska: Blu-ray-like files"
    mkv mkv_h264_ac3 h264_1080p_cabac.h264 subtitle_pgs.sup ac3_5_1.ac3
    mkv mkv_h264_dts h264_720p_cabac.h264 - dts_5_1.dts
    mkv mkv_h264_truehd h264_1080p_cavlc.h264 - truehd_5_1.thd ac3_5_1.ac3
    mkv mkv_h264_lpcm h264_720p_cavlc.h264 - "$work/surround_s24.wav" "$work/stereo_s16.wav"
}

matroska_mkvmerge() {
    if command -v mkvmerge >/dev/null; then
        step "Matroska: files by mkvmerge"
        mkvmerge_mkv mkvmerge_mpeg2_ac3 mpeg2_480i_ntsc_telecine.m2v subtitle_dvd.mkv ac3_2_0.ac3 ac3_5_1.ac3
        mkvmerge_mkv mkvmerge_h264_dts h264_1080p_cabac.h264 subtitle_pgs.sup dts_5_1.dts
    else
        echo "generate.sh: no mkvmerge, leaving out the mkvmerge_* files" >&2
    fi
}

# The longest first; the Matroska files are made from the others.
parallel h264_1080p_cabac h264_1080p_cavlc h264_720p_cabac h264_720p_cavlc \
    mpeg2_fixtures audio_fixtures subtitle_fixtures
parallel matroska_dvd matroska_bluray matroska_mkvmerge

rm -rf "$work"
{
    ffmpeg -version | head -n 1
    dpkg-query -W -f '${Package} ${Version}\n' mjpegtools libx264-164 2>/dev/null || true
    if command -v mkvmerge >/dev/null; then mkvmerge --version; fi
} >TOOLS
md5sum -- * >"$here/.md5sums.$$"
mv "$here/.md5sums.$$" MD5SUMS

chmod 755 "$tmp"
rm -rf "$out"
mv "$tmp" "$out"
trap - EXIT
step "Done: $(du -sh "$out" | cut -f1) in $out"
