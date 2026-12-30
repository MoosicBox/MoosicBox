#!/usr/bin/env bash
# Makes the MPEG-1/2 reference fixtures of tests/reference.rs: elementary streams and, next to
# each, the frames an independent decoder (ffmpeg) gets from it as raw planar YUV.
#
# Usage: generate.sh [--conformance]
#
#   --conformance  also download the ISO/IEC 13818-4 conformance streams, which cover what
#                  ffmpeg cannot encode: field pictures, dual prime, 16x8 vectors, concealment
#                  vectors, custom matrices. About 100 MB to download, 400 MB on disk.
#
# They add to the fixtures of packages/video_pipeline/test_fixtures/generate.sh, which the tests
# use as well. Everything goes to generated/ here, which git ignores. Needs ffmpeg, and curl and gzip for --conformance.
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")"
mkdir -p generated
cd generated

# limited COMMAND...: runs it in the background, at most four at a time.
pids=()
limited() {
    if ((${#pids[@]} >= 4)); then
        wait "${pids[0]}"
        pids=("${pids[@]:1}")
    fi
    "$@" &
    pids+=($!)
}
# Waits for the rest; a failed one ends the script.
finish() {
    local pid
    for pid in "${pids[@]}"; do
        wait "$pid"
    done
    pids=()
}

# reference STREAM FRAMES: the first frames of STREAM, through ffmpeg's floating-point IDCT, the
# closest to the ideal transform.
reference() {
    local format=yuv420p
    if ffprobe -v error -f mpegvideo -show_entries stream=pix_fmt -of csv=p=0 "$1" | grep -q 422; then
        format=yuv422p
    fi
    ffmpeg -v error -y -nostdin -flags +bitexact -idct faani -f mpegvideo -i "$1" \
        -frames:v "$2" -fps_mode passthrough -pix_fmt "$format" -f rawvideo "${1%.*}.yuv"
}

# encode NAME SOURCE OPTIONS...
encode() {
    local name=$1 source=$2
    shift 2
    ffmpeg -v error -y -nostdin -f lavfi -i "$source,noise=alls=12:allf=t:all_seed=1" \
        -frames:v 20 -flags +bitexact -threads 1 "$@" "$name"
    reference "$name" 20
}

ntsc=testsrc2=size=720x480:rate=30000/1001
pal=testsrc2=size=720x576:rate=25
small=testsrc2=size=352x240:rate=30000/1001
interlaced=(-flags +bitexact+ildct+ilme)

limited encode ntsc_interlaced.m2v "$ntsc" -c:v mpeg2video -b:v 7M -g 12 -bf 2 "${interlaced[@]}" -top 1
limited encode pal_interlaced.m2v "$pal" -c:v mpeg2video -b:v 6M -g 12 -bf 2 "${interlaced[@]}" \
    -top 0 -alternate_scan 1
limited encode ntsc_film.m2v testsrc2=size=720x480:rate=24000/1001 -c:v mpeg2video -b:v 5M -g 12 -bf 2
limited encode intra_vlc.m2v "$small" -c:v mpeg2video -q:v 3 -g 6 -bf 1 -intra_vlc 1 \
    -non_linear_quant 1 -qmax 28 -dc 10
limited encode studio_422.m2v "$small" -c:v mpeg2video -pix_fmt yuv422p -b:v 8M -g 6 -bf 2 \
    "${interlaced[@]}" -top 1 -intra_vlc 1
limited encode odd_size.m2v testsrc2=size=350x238:rate=25 -c:v mpeg2video -b:v 2M -g 10 -bf 2
limited encode mpeg1.m1v "$small" -c:v mpeg1video -b:v 1500k -g 12 -bf 2
finish

if [[ ${1:-} == --conformance ]]; then
    base=https://standards.iso.org/ittf/PubliclyAvailableStandards
    base+=/ISO_IEC_13818-4_2004_Conformance_Testing/Video/bitstreams
    # Left out: streams whose coefficients exceed 12 bits (Tek9, teracom_vlc4, tcela-11), which
    # ffmpeg does not clip as the standard demands; MPEG-1 D pictures (tcela-18), which it does
    # not decode; and changes of size (MEI.stream17), of which it loses a frame.
    streams=(
        422-profile/hhi/hhi_burst_422/hhi_burst_422_short.bits
        422-profile/ibm/ibm_dp_intra_422/ibm_dp_intra_422.m2v
        422-profile/sony/sony_422_id03-1/sony_422_id03-1.bs
        422-profile/sony/sony_422_id13-1/sony_422_id13-1.bs
        422-profile/tek/Tek6-422-bigBpic/Tek6.bit
        422-profile/tek/Tek7-422-smallSlices/Tek7.bit
        main-profile/att/att_mismatch/att.bits
        main-profile/ccett/mcp10ccett/mcp10ccett.bits
        main-profile/chromatic/chroma_dct_type-1/test.mpg
        main-profile/compcore/ccm1/ccm1.mpg
        main-profile/gi/gi4/video.bits
        main-profile/gi/gi_from_tape/gi_stream
        main-profile/hhi/hhi_burst_short/hhi_burst_short.bits
        main-profile/ibm/ibm-bw-v3/ibm-bw.BITS
        main-profile/lep/bits_conf_lep_11/bits_conf_lep_11.bits
        main-profile/mei/MEI.stream16v2/MEI.stream16v2
        main-profile/mei/mei.2conftest.4f/mei_2stream.4f
        main-profile/nokia/nokia6/nokia6_dual.bit
        main-profile/nokia/nokia_7/nokia7_dual.bit
        main-profile/ntr/ntr_skipped_v3/ntr_skipped_v3.bits
        main-profile/sony/sony-ct1/sony-ct1.bits
        main-profile/sony/sony-ct2/sony-ct2.bits
        main-profile/sony/sony-ct3/sony-ct3.bs
        main-profile/sony/sony-ct4/sony-ct4.bs
        main-profile/tceh/tceh_conf2/conf2.bits
        main-profile/tcela/tcela-10-killer/tcela-10.bits
        main-profile/tcela/tcela-14-bff-dp/tcela-14.short.bits
        main-profile/tcela/tcela-15-stuffing/tcela-15.bits
        main-profile/tcela/tcela-16-matrices/tcela-16.bits
        main-profile/tcela/tcela-17-dots/tcela-17.bits
        main-profile/tcela/tcela-19-wide/tcela-19.bits
        main-profile/tcela/tcela-6-slices/tcela-6.bits
        main-profile/tcela/tcela-7-slices/tcela-7.bits
        main-profile/tcela/tcela-8-fp-dp/tcela-8.bits
        main-profile/tcela/tcela-9-fp-dp/tcela-9.bits
        main-profile/tek/Tek-5.2/conf4.bit
        main-profile/ti/TI_cl_2/TI_c1_2.bits
        main-profile/toshiba/toshiba_DPall-0/toshiba_DPall-0.mpg
    )
    fetch() {
        local name
        name=iso_$(basename "$(dirname "$1")" | tr . _).m2v
        curl -sSfL --retry 3 "$base/$1.gz" | gunzip > "$name"
        reference "$name" 12
    }
    for stream in "${streams[@]}"; do
        limited fetch "$stream"
    done
    finish
fi

echo "$(find . -name '*.yuv' | wc -l) streams with references in $PWD"
