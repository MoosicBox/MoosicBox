#!/usr/bin/env bash
# Generates the clips and reference outputs that `tests/references.rs` compares the filters
# with, into `generated/` (not checked in). Needs FFmpeg, which is allowed here only: the
# filters themselves never use it.
set -euo pipefail

cd "$(dirname "$0")"
mkdir -p generated
cd generated

run() { ffmpeg -hide_banner -loglevel error -y "$@"; }

# Pictures with fine detail and hard edges, moving all over.
detail="mandelbrot=size=1280x720:rate=24000/1001:maxiter=200:start_scale=0.02:end_scale=0.01:end_pts=100"
moving() { echo "testsrc2=size=1440x960:rate=$1,scroll=h=0.0021:v=0.0013,scale=360:240:flags=area,format=yuv420p"; }

# Scaling and pixel formats.
exact="accurate_rnd+full_chroma_int+bitexact"
run -f lavfi -i "$detail" -frames:v 2 -pix_fmt yuv420p detail.y4m
for kernel in bicubic lanczos; do
    run -i detail.y4m -vf "scale=854:480:flags=$kernel+$exact" "scaled_$kernel.y4m"
done
run -i detail.y4m -pix_fmt yuv420p10le -strict -1 \
    -vf "scale=out_range=limited:flags=bicubic+$exact" ten_bits.y4m
run -i detail.y4m -pix_fmt yuv444p -vf "scale=flags=bilinear+$exact" full_chroma.y4m

# True interlaced video, top field first, and one frame per field out of bwdif.
run -f lavfi -i "$(moving 60000/1001)" -frames:v 40 instants.y4m
run -i instants.y4m -vf "tinterlace=interleave_top,setfield=tff" interlaced.y4m
run -i interlaced.y4m -vf "setfield=tff,bwdif=mode=send_field:parity=tff" bwdif.y4m

# Film, the same after 3:2 pulldown, and both kinds of video as a disc stores them.
run -f lavfi -i "$(moving 24000/1001)" -frames:v 40 film.y4m
run -i film.y4m -vf "telecine=first_field=top:pattern=23" telecined.y4m
for clip in interlaced telecined; do
    run -i "$clip.y4m" -vf setfield=tff -c:v mpeg2video -flags +ildct+ilme -b:v 5M -maxrate 8M \
        -bufsize 1835k -bf 2 -g 15 -f mpeg2video "$clip.m2v"
    run -i "$clip.m2v" -pix_fmt yuv420p "${clip}_mpeg2.y4m"
    rm "$clip.m2v"
done

echo "Generated in $(pwd):"
ls -l
