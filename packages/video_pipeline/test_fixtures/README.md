# Video pipeline test fixtures

Short, generated, license-free video, audio, subtitle and Matroska files with reference
outputs made by independent decoders, for the video pipeline's tests (see
`spec/video-pipeline/`, decision V10). The files are too large to commit, so
`generate.sh` makes them in `generated/`, which git ignores.

```sh
sudo apt install ffmpeg mjpegtools mkvtoolnix python3 # Debian/Ubuntu
./generate.sh                                         # about 15 s on 4 cores, 620 MB
./generate.sh --no-raw                                # without the .yuv files, 70 MB
```

- `ffmpeg` (with `libx264`), `ffprobe`, `mpeg2enc` and `python3` are required. Without
  `mkvmerge` the `mkvmerge_*` files are left out.
- These tools are for this directory only. Product code never uses them.
- `generated/` is replaced only when everything in it is complete.
- The same tool versions make the same bytes. Other versions can make different ones, so
  tests compare with the lists next to a file and never have checksums in their code.
  `TOOLS` has the versions used, `MD5SUMS` the checksum of every file.
- Made and checked with ffmpeg 6.1.1, x264 0.164, mjpegtools 2.1.0 and mkvmerge 82.0.

`baseline.sh` measures ffmpeg's transcode speed with these files, for the table in the
plan's Phase 0.

## Use in tests

The directory is `packages/video_pipeline/test_fixtures/generated/`, reached from
`CARGO_MANIFEST_DIR`. **A test that needs it skips when the directory is absent**: it says
so on stderr and returns.

```rust
/// Path of a generated fixture, or `None` when the fixtures were not generated.
fn fixture(name: &str) -> Option<std::path::PathBuf> {
    // One more `..` for a crate one level deeper, such as packages/video_codec/mpeg2.
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../video_pipeline/test_fixtures/generated");
    if !dir.is_dir() {
        eprintln!("skipped: run packages/video_pipeline/test_fixtures/generate.sh");
        return None;
    }
    Some(dir.join(name))
}

#[test]
fn decodes_interlaced_ntsc() {
    let Some(path) = fixture("mpeg2_480i_ntsc_interlaced.m2v") else {
        return;
    };
    // ...
}
```

When the directory is there, a missing file is a failure and not a reason to skip, so that
a misspelt name can't pass. Only two kinds of file may be missing on their own: `.yuv`
(`--no-raw`) and `mkvmerge_*`. Tests check frames against `.frames`, which is always there,
and use `.yuv` for PSNR or to find where a frame differs.

## Files

Everything is 2 s long unless noted, and audio is 48 kHz. The picture is a slow zoom over
fine detail with a moving test pattern and some noise. Each audio channel has its own tone,
the front channels also have short bursts and the left one a sweep.

### MPEG-2 video (`.m2v`, `.yuv`, `.frames`)

| File | Contents |
| --- | --- |
| `mpeg2_480i_ntsc_telecine` | 48 film pictures at 23.976 fps, 720x480 16:9, shown at 29.97 fps through `repeat_first_field` (soft telecine), progressive pictures |
| `mpeg2_480i_ntsc_telecine_hard` | The same film with 3:2 pulldown in the pictures (60 frames, no flags), for inverse telecine |
| `mpeg2_480i_ntsc_interlaced` | 60 frames of 59.94 fields/s, top field first, 4:3; alternate scan, intra VLC table 1, non-linear quantiser, 10-bit DC |
| `mpeg2_576i_pal_interlaced` | 50 frames of 50 fields/s, 720x576, top field first, 16:9 |
| `mpeg2_480i_ntsc_dualprime` | 30 frames (1 s), interlaced frame pictures with dual-prime prediction, no B pictures |

**Not covered**: field pictures (`picture_structure` 1 or 2). ffmpeg can't write them and
`mpeg2enc -I 2` of mjpegtools 2.1.0 crashes. Public streams that are meant to have them are
`mpeg2_field_encoding.ts`, `sony-ct3.bs` and `tcela-6.bits` in
<https://fate-suite.ffmpeg.org/mpeg2/>. They are not downloaded here, and nobody checked
their licence or contents.

### H.264 video (`.h264`, Annex B, `.yuv`, `.frames`)

48 progressive frames at 23.976 fps each, headers in front of every IDR picture.

| File | Contents |
| --- | --- |
| `h264_720p_cabac` | High, CABAC, 3 B-frames with pyramid, 4 references, 8x8 transform, weighted prediction |
| `h264_720p_cavlc` | Main, CAVLC, 2 B-frames, 3 references |
| `h264_1080p_cabac` | High 4.1 like a Blu-ray: 4 slices, access unit delimiters, HRD, open GOPs, CABAC, 3 B-frames |
| `h264_1080p_cavlc` | High 4.1, CAVLC, 2 B-frames, 3 references, 8x8 transform |

### Audio (PCM in `.f32le`, `.s16le` or `.s24le`, list in `.pcm`)

| File | Contents | Reference |
| --- | --- | --- |
| `ac3_2_0.ac3` | AC-3 2.0, 192 kbit/s | `f32le`, no dynamic range compression |
| `ac3_5_1.ac3` | AC-3 5.1, 448 kbit/s | `f32le`, no dynamic range compression |
| `dts_5_1.dts` | DTS core 5.1, 1536 kbit/s | `f32le` |
| `truehd_5_1.thd` | TrueHD 5.1, 24 bits | `s24le`, equal to the encoder's input |
| `lpcm_dvd_s16_2_0.lpcm`, `lpcm_dvd_s24_2_0.lpcm` | DVD LPCM packets, each with its 3-byte header | `s16le`, `s24le` |
| `lpcm_bluray_s16_2_0.lpcm`, `lpcm_bluray_s24_5_1.lpcm` | Blu-ray LPCM packets, each with its 4-byte header | `s16le`, `s24le` |

The channel order of the PCM is FL FR FC LFE SL SR. An `.lpcm` file is its packets one after
the other; the sizes to cut it at are in the `.packets` file next to it.

### Subtitles (`.events`, `.rgba`)

| File | Contents |
| --- | --- |
| `subtitle_pgs.sup` | PGS, 1920x1080, made by `make_pgs.py`: "SUB 1", then "SUB 2" with the forced flag |
| `subtitle_dvd.mkv` | The same at 720x480 as DVD subtitles (VobSub) with the palette in the codec private data |

### Matroska (`.mkv`, `.packets`)

Video and audio start at 0. The tracks are the elementary streams above: the script checks
that the video decodes to the frames in the stream's `.frames` and that the audio packets
are the stream's bytes, so those references hold here too.

| File | Video | Audio | Subtitles |
| --- | --- | --- | --- |
| `mkv_mpeg2_telecine_ac3` | `mpeg2_480i_ntsc_telecine` | `ac3_2_0`, `ac3_5_1` | DVD |
| `mkv_mpeg2_interlaced_ac3` | `mpeg2_480i_ntsc_interlaced` | `ac3_2_0` | |
| `mkv_mpeg2_pal_ac3` | `mpeg2_576i_pal_interlaced` | `ac3_5_1` | |
| `mkv_h264_ac3` | `h264_1080p_cabac` | `ac3_5_1` | PGS |
| `mkv_h264_dts` | `h264_720p_cabac` | `dts_5_1` | |
| `mkv_h264_truehd` | `h264_1080p_cavlc` | `truehd_5_1`, `ac3_5_1` | |
| `mkv_h264_lpcm` | `h264_720p_cavlc` | PCM of `lpcm_bluray_s24_5_1` and `lpcm_bluray_s16_2_0`, little-endian (`A_PCM/INT/LIT`) | |
| `mkvmerge_mpeg2_ac3` | `mpeg2_480i_ntsc_telecine` | `ac3_2_0`, `ac3_5_1` | DVD |
| `mkvmerge_h264_dts` | `h264_1080p_cabac` | `dts_5_1` | PGS |

ffmpeg writes the `mkv_*` files, without lacing or compression. mkvmerge laces audio frames
and compresses subtitles with zlib.

## List formats

All lists are ASCII text with one entry per line and single spaces between columns. Lines
that start with `#` describe the file; the one with `# columns` names the columns. MD5 is
lower-case hexadecimal. `-` means that a value is not known.

`.frames`, decoded frames in display order. The MD5 is of the frame's `bytes` bytes in the
`.yuv` file: the Y, Cb and Cr planes without padding.

```text
# format yuv420p 720x480
# columns index type interlaced top_field_first repeat_first_field bytes md5
0 I 0 1 1 518400 00f3b3ddf3979e02c85f206868259ff0
```

`.pcm`, decoded audio in blocks of 1536 samples per channel (the last may be shorter),
interleaved. The first line has sample format, rate, channel count and layout.

```text
# format f32le 48000 6 5.1(side)
# columns index samples bytes md5
0 1536 36864 f8c386c6fdd7582d71288716f1eee42c
```

`.packets`, the packets of all tracks in file order. `pts` and `duration` are in the
track's time base. The data is what the track holds after lacing and compression are
undone, so H.264 has length prefixes.

```text
# track INDEX KIND CODEC TIME_BASE CODEC_PRIVATE_BYTES CODEC_PRIVATE_MD5
# columns track pts duration keyframe bytes md5
0 0 50 1 45250 12a42550e575b479c9caa83169380784
```

- The track index counts from 0. The codec is ffmpeg's name, not Matroska's ID.
- It is ffprobe's view: in a laced block, only the first frame has `keyframe` 1, and the
  times of the others are worked out from the frame duration and can be 1 tick off from
  another demuxer's.
- PCM packets have no duration.

`.events`, bitmap subtitles. The MD5 is of the picture's `bytes` bytes in the `.rgba` file:
8-bit R, G, B, A, not premultiplied, `width` x `height`. Times are in milliseconds from the
start.

```text
# columns index start_ms end_ms x y width height forced bytes md5
0 250 1000 296 400 128 40 0 20480 1e3a74e605d29c54333144bddda63c2f
```

## How exact the references are

- **H.264, TrueHD and LPCM** decode to exactly one result: compare checksums.
- **MPEG-2** leaves the rounding of the IDCT open. The references use ffmpeg's `simple`
  integer IDCT, which is the same on every machine. A decoder with another accurate IDCT
  differs by small amounts that add up until the next I picture. For these files, ffmpeg's
  floating-point IDCT (`-idct faani`) stays at 62 dB PSNR or more per frame with no sample
  off by more than 3, and libmpeg2, a different decoder, at 59 dB with the same maximum.
  A limit of 55 dB per frame leaves room for that and still finds real errors.
- **AC-3 and DTS** are not bit-exact between decoders (AC-3 also fills empty bands with
  noise): compare by signal-to-noise ratio, not by checksum.
- **Subtitles**: the conversion of the palette to RGB can round differently by 1.

## Commands

`generate.sh` is the full truth; these are its commands with the paths and the repeated
options left out. Every ffmpeg command also has `-threads 1` and `bitexact` flags.

`SCENE(w, h, rate, matrix)` is this filter graph. `patch` is a third of the size:

```text
mandelbrot=s=WxH:r=RATE:start_scale=2:end_scale=0.05:end_pts=6*RATE:maxiter=400,
  scale=out_color_matrix=MATRIX:out_range=tv,format=yuv420p[back];
testsrc2=s=W/3xH/3:r=RATE,scale=out_color_matrix=MATRIX:out_range=tv,format=yuv420p[patch];
[back][patch]overlay=x='(W-w)/2*(1+sin(2*PI*t/2.7))':y='(H-h)/2*(1+cos(2*PI*t/3.1))',
  noise=alls=5:allf=t:all_seed=7
```

MPEG-2, where `MPEG2` is `-c:v mpeg2video -pix_fmt yuv420p -g 15 -bf 2 -b:v 7000k -minrate 0
-maxrate 8000k -bufsize 1835k` and `FIELDS` is `interlace=scan=tff:lowpass=linear`:

```sh
# mpeg2_480i_ntsc_telecine
ffmpeg -filter_complex "SCENE(720,480,24000/1001,bt601),setsar=32/27" -frames:v 48 -f yuv4mpegpipe film.y4m
mpeg2enc -f 8 -F 1 -p -I 0 -n n -a 3 -q 5 -b 8000 -R 2 -g 12 -G 15 -o OUT.m2v <film.y4m
# mpeg2_480i_ntsc_telecine_hard
ffmpeg -i film.y4m -vf telecine=first_field=top:pattern=23,setfield=tff MPEG2 -flags:v +ildct+ilme OUT.m2v
# mpeg2_480i_ntsc_interlaced
ffmpeg -filter_complex "SCENE(720,480,60000/1001,bt601),FIELDS,setsar=8/9" -frames:v 60 MPEG2 -flags:v +ildct+ilme \
    -alternate_scan 1 -intra_vlc 1 -non_linear_quant 1 -qmax 28 -dc 2 OUT.m2v
# mpeg2_576i_pal_interlaced
ffmpeg -filter_complex "SCENE(720,576,50,bt601),FIELDS,setsar=64/45" -frames:v 50 MPEG2 -flags:v +ildct+ilme OUT.m2v
# mpeg2_480i_ntsc_dualprime
ffmpeg -filter_complex "SCENE(720,480,60000/1001,bt601),FIELDS,setsar=8/9" -frames:v 30 -f yuv4mpegpipe fields.y4m
mpeg2enc -f 8 -I 1 -z t -n n -a 2 -q 5 -b 8000 -R 0 --dualprime-mpeg2 -g 12 -G 15 -o OUT.m2v <fields.y4m
```

H.264, all with `threads=1:keyint=24:min-keyint=1` in front of the parameters:

```sh
ffmpeg -filter_complex "SCENE(W,H,24000/1001,bt709),setsar=1" -frames:v 48 -c:v libx264 -preset medium -crf 20 \
    -pix_fmt yuv420p -flags:v -global_header -profile:v PROFILE -x264-params PARAMETERS OUT.nut
ffmpeg -i OUT.nut -c copy OUT.h264
# h264_720p_cabac, high
cabac=1:bframes=3:b-pyramid=normal:ref=4:8x8dct=1:weightp=2
# h264_720p_cavlc, main
cabac=0:bframes=2:ref=3:weightp=0
# h264_1080p_cabac, high
cabac=1:bframes=3:b-pyramid=strict:ref=4:8x8dct=1:slices=4:aud=1:level=4.1:bluray-compat=1:open-gop=1:vbv-maxrate=30000:vbv-bufsize=30000:nal-hrd=vbr
# h264_1080p_cavlc, high
cabac=0:bframes=2:ref=3:8x8dct=1:level=4.1
```

Audio, from `aevalsrc` tones in 24-bit WAV files:

```sh
ffmpeg -i stereo_s24.wav -c:a ac3 -b:a 192k ac3_2_0.ac3
ffmpeg -i surround_s24.wav -c:a ac3 -b:a 448k ac3_5_1.ac3
ffmpeg -i surround_s24.wav -c:a dca -strict -2 -b:a 1536k dts_5_1.dts
ffmpeg -i surround_s24.wav -c:a truehd -strict -2 truehd_5_1.thd
ffmpeg -i SOURCE.wav -c:a pcm_dvd -sample_fmt s16 -map 0:a -f data OUT.lpcm # or pcm_bluray, s32
```

Subtitles and Matroska:

```sh
make_pgs.py 1920 1080 8 subtitle_pgs.sup subtitle_pgs.events
make_pgs.py 720 480 4 dvd.sup subtitle_dvd.events
ffmpeg -copyts -fix_sub_duration -i dvd.sup -c:s dvdsub subtitle_dvd.mkv
ffmpeg -copyts -itsoffset -FIRST_PTS -i VIDEO -i AUDIO -i SUBTITLES -map 0:v -map 1:a -map 2:s -c copy \
    -avoid_negative_ts disabled -cluster_time_limit 500 OUT.mkv
mkvmerge --deterministic 1 --no-date --cluster-length 500ms -o OUT.mkv VIDEO AUDIO SUBTITLES
```

References:

```sh
ffmpeg -idct simple -i VIDEO -fps_mode passthrough -f rawvideo OUT.yuv # -idct for MPEG-2 only
ffmpeg -idct simple -i VIDEO -fps_mode passthrough -f framemd5 -
ffprobe -show_entries frame=pict_type,interlaced_frame,top_field_first,repeat_pict VIDEO
ffmpeg -drc_scale 0 -i AUDIO -c:a pcm_f32le -f f32le OUT.f32le # -drc_scale for AC-3 only
ffmpeg -drc_scale 0 -i AUDIO -af asetnsamples=n=1536:p=0 -c:a pcm_f32le -f framemd5 -
ffprobe -show_streams -show_data_hash MD5 FILE.mkv
ffprobe -fflags +noparse+nofillin -show_packets -show_data_hash MD5 FILE.mkv
```
