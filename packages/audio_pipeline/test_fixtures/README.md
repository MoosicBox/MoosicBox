# Audio pipeline test fixtures

Small, generated, license-free audio files used by the audio pipeline
characterization, parity, and regression tests (see `spec/audio-pipeline/`).

Regenerate with `./generate.py` (requires `ffmpeg` with `libmp3lame` and
`libopus`). Generated with ffmpeg 9.0.2. Encoder output can change between ffmpeg
versions, so after regenerating, update the table below
(`./generate.py --readme`) and the characterization hashes.

The gapless rate-change pair is `gapless_same_a_44100.flac` followed by
`gapless_rate_b_48000.flac`.

| File | Bytes | SHA-256 |
| --- | --- | --- |
| `sine_s16_44100_stereo.flac` | 86284 | `248a7f78502ab0675d8a3e1b61191a4f0de6dbaad9b464fccbcfe3c4dc7a89e7` |
| `chirp_s24_96000_stereo.flac` | 254481 | `7ebaed97f36049d1cf91f736c33c9c4566074178ccba4762857b353ed2405ef6` |
| `sine_s16_48000_mono.flac` | 50606 | `a30b76c5f32ed1e542c08103927400321454550e90add8c24fb3d465967a6fd6` |
| `sine_44100_stereo_cbr320.mp3` | 82566 | `5018851e6087c839940d776d8dec924f59612b59dff959df285928745f107d13` |
| `sine_44100_stereo_vbr.mp3` | 15236 | `c3acee570c5ce7a59e4407b20ebc8dc3b092b3a08dd81b958a144b1b3e5c9717` |
| `sine_44100_stereo.m4a` | 33886 | `14fdd94871585aad5deb4ca766fe1a4cdc6ba7db2d1e4cb5ffb2a4ecf79b3207` |
| `sine_44100_stereo.aac` | 33380 | `08138c2ef220d46d68154974b6140fcad84e6d69132db1e4eaf368be706f39ba` |
| `sine_48000_stereo.opus` | 36719 | `fe19030de2ef9c122223d75a39ba9133e956cbc6f63511ab5676bef7a9d0bae5` |
| `sine_s16_48000_5_1.wav` | 288068 | `5a9c72740bba4f40c37c4c49ce4e16aba45d1fd3be277d5faa23a1eafa261ac1` |
| `chirp_s16_44100_stereo.wav` | 352844 | `087897ac6015544ac8c78bce9fbf60708a19481f2cbccfb5f915ee41097783fa` |
| `gapless_same_a_44100.flac` | 70356 | `1952b6bd92cce24b8e1c3531001761ec581d93eeb35a3520b80236ea8285771a` |
| `gapless_same_b_44100.flac` | 74294 | `070a5e10ae4ca02f3b5df4a1b4f78d6170aa68d94f5a996ee7f4315ce804f6cc` |
| `gapless_rate_b_48000.flac` | 79448 | `528ebf0b439c66a0d74ceb2f6ffcb99c8e04389f4d418e64335b2fb53253c989` |
