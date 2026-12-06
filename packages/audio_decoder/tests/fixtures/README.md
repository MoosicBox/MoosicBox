# MP3 delay regression packet

`delay_frame.mp3` is the first complete MPEG-1 Layer III mono frame (417 bytes,
44.1 kHz, 1152 decoded frames) from this locally generated sine wave:

```sh
ffmpeg -hide_banner -loglevel error -f lavfi \
  -i 'sine=frequency=1000:sample_rate=44100:duration=0.1' \
  -ac 1 -c:a libmp3lame -b:a 128k -write_xing 0 -id3v2_version 0 \
  -f mp3 pipe:1
```

Generated with FFmpeg 9.0.1. The first frame begins `ff fb 90 c4`; its byte length
is `144 * 128000 / 44100` rounded down. SHA-256:
`dd736147eb4ba1ba704ca6aaced9082c4abec8beb63a594bbbcae844d337070c`.

`src/playback_tests.rs` supplies a minimal demuxer with explicit PTS -576 and
576 leading trim frames, then runs the real registered Symphonia MP3 decoder.
Both production playback APIs must retain the resulting 576 valid frames,
retain all 1152 when gapless is disabled without seeking, and trim precisely
for seeks at zero, within the packet, and at its end. The expected PCM is the
same real decoder's untrimmed output suffix, not fabricated sample data.

## Stateful SILK reference

`wb_sequence_0.packet` through `wb_sequence_3.packet` and
`wb_sequence.api48.pcm` are byte copies of the independently frozen native SILK
reference fixtures under `packages/opus_native/src/silk/reference/`. They are
four persistent 20 ms WB mono packets and their raw 48 kHz API output. Original
provenance is `wb_sequence.provenance.json` in that directory: pinned libopus
revision `34bba701ae97c913de719b1f7c10686f62cddb15`, fixed point, scalar, no
floating API. Tests build Ogg pages with valid CRCs around those packets, not
new generated expectations. PCM gain is calculated independently from the
OpusHead Q8 dB field before exact f32 comparison.

`hybrid.packet` is copied from the frozen `hybrid_fb_mono/packet.bin` corpus
case.

Copied reference fixture SHA-256 identities:

```text
c5769ac67e20531256cc006e22152d5803391106bde3fe31bcb9bf887187b721  wb_sequence.api48.pcm
d0d1e64fb63b3042aa12c1db896a34ac8f559fcbd9417b530219a01335ac1c0b  hybrid.packet
11a5cb8ea03471e2ece1dad52cadb3230907736d0fc6c71207a69424498682df  wb_sequence_0.packet
015ee60b9b8c38c0a98338903eaa19d338d7f74621d1250378ee4c86b9e9f888  wb_sequence_1.packet
3f7bb807834127db7c0c4522c265ac6113e66670f351d43f27e690013a684bb0  wb_sequence_2.packet
9932b6085f54ba96e52c3b7430128e58578f4b7da5a3d7938ddf8173ed0744bf  wb_sequence_3.packet
```

## Hybrid persistent product flow

`hybrid_sequence_{0,1,2,3}.packet` and `hybrid_sequence.pcm` are copied from
`packages/opus_native/test_vectors/frozen/hybrid_fb_mono/{.,packet_001,packet_002,packet_003}`,
concatenating the four independently generated `expected.pcm` files. Their
metadata pins fixed-point scalar C revision `34bba701ae97c913de719b1f7c10686f62cddb15`.
Native must match that fixed-point oracle exactly.

`tests/opus_decode.rs` decodes them in an Ogg stream through the pipeline decode
nodes and compares against that oracle exactly; no tolerance, zero expectation, or
native-generated reference is used. (The libopus 1.6.1 capture of the same sequence
that checked the C runtime backend is no longer kept: Opus decodes natively.)

## Video containers (spec/media Phase 0)

`tests/video_containers.rs` characterizes the containers YouTube serves. The
fixtures are 2 s of a 440 Hz sine at 48 kHz stereo; the ones with video carry a
32x32, 5 fps `testsrc2` track placed **first** in the container, so the demuxer
has to pick the audio track past it. Generated with FFmpeg 9.0.2:

```sh
A="sine=frequency=440:sample_rate=48000:duration=2"
V="testsrc2=size=32x32:rate=5:duration=2"
ffmpeg -f lavfi -i "$A" -ac 2 -c:a libopus -b:a 32k \
  -map_metadata -1 -fflags +bitexact -f webm sine_opus.webm
ffmpeg -f lavfi -i "$V" -f lavfi -i "$A" -map 0:v -map 1:a \
  -c:v libvpx-vp9 -b:v 20k -deadline realtime -c:a libopus -ac 2 -b:a 32k \
  -map_metadata -1 -fflags +bitexact -f webm vp9_opus.webm
ffmpeg -f lavfi -i "$V" -f lavfi -i "$A" -map 0:v -map 1:a \
  -c:v libx264 -preset ultrafast -pix_fmt yuv420p -b:v 20k -c:a aac -ac 2 -b:a 48k \
  -map_metadata -1 -fflags +bitexact -movflags +faststart -f mp4 h264_aac.mp4
ffmpeg -f lavfi -i "$A" -ac 2 -c:a aac -b:a 48k \
  -map_metadata -1 -fflags +bitexact -f ipod sine_aac.m4a
ffmpeg -f lavfi -i "$A" -ac 2 -c:a aac -b:a 48k -map_metadata -1 -fflags +bitexact \
  -movflags +frag_keyframe+empty_moov+default_base_moof -frag_duration 500000 \
  -f mp4 sine_aac_fragmented.m4a
```

* `sine_opus.webm`: Opus in WebM, audio only (YouTube itag 251's shape)
* `vp9_opus.webm`: VP9 video, then Opus audio, in WebM
* `h264_aac.mp4`: H.264 video, then AAC-LC audio, fast start (itag 18's shape)
* `sine_aac.m4a`: AAC-LC in MP4 with the `moov` atom at the end
* `sine_aac_fragmented.m4a`: AAC-LC in fragmented MP4 (DASH-style, itag 140's shape)

SHA-256:

```text
fa5550e98fed5581579bccaa0597e68801fb2ae5d8ae190eee780255ac233c3c  sine_opus.webm
0a66c898c96093b5a444994770461eeee2f09676d8c6e0c8a95b0a34a2acd31e  vp9_opus.webm
17b1a9791a2026fb6c7bc19c1bc5b1721ec8653fa7aaad3d9894e72fd2e388bc  h264_aac.mp4
11071428a94bbae7d48b7b14945d4f4ef17eceb6c4e82385c3f04c96297d07da  sine_aac.m4a
ba110d318d53f01f76842afc2560b60a9b59a6cb3e149bd80ebaa778320c8fc6  sine_aac_fragmented.m4a
```

FFmpeg decodes `sine_opus.webm` with a -20.9 dBFS peak (0.0899); with the
Matroska channel description accepted, the native Opus decoder matched that
(peak 0.0897) during the spike.
