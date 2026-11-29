#!/usr/bin/env python3
"""Regenerates the audio pipeline test fixtures with ffmpeg.

The fixtures are committed; this script documents how they were made. Encoder
output depends on the ffmpeg/encoder versions, so regenerating with a different
ffmpeg can change bytes (and therefore the recorded hashes). After regenerating,
update README.md with `--readme` output and refresh the characterization hashes
(`UPDATE_GOLDEN=1 cargo test -p moosicbox_audio_decoder --test characterization`).

Signals are chosen so that bugs are visible:
* stereo fixtures carry different frequencies per channel (detects channel swaps);
* chirps sweep frequency over time (detects seek/offset errors and dropped frames);
* gapless pairs are cut from one continuous signal mid-waveform (detects gaps).

Usage: generate.py [--readme]
"""

import hashlib
import pathlib
import subprocess
import sys

HERE = pathlib.Path(__file__).resolve().parent


def sine_stereo(rate: int, seconds: float) -> str:
    return (
        f"aevalsrc=exprs='0.5*sin(2*PI*440*t)|0.5*sin(2*PI*660*t)'"
        f":sample_rate={rate}:duration={seconds}"
    )


def sine_mono(rate: int, seconds: float) -> str:
    return f"aevalsrc=exprs='0.5*sin(2*PI*440*t)':sample_rate={rate}:duration={seconds}"


def chirp_stereo(rate: int, seconds: float, start: float = 0.0) -> str:
    # Linear chirp 100 Hz -> 8 kHz over 4 s; `start` offsets t so pairs continue it.
    phase = f"2*PI*(100*(t+{start})+0.5*(7900/4)*(t+{start})*(t+{start}))"
    return (
        f"aevalsrc=exprs='0.5*sin({phase})|0.4*cos({phase})'"
        f":sample_rate={rate}:duration={seconds}"
    )


def surround_5_1(rate: int, seconds: float) -> str:
    freqs = [220, 330, 440, 55, 550, 660]  # FL FR FC LFE BL BR
    exprs = "|".join(f"0.3*sin(2*PI*{f}*t)" for f in freqs)
    return f"aevalsrc=exprs='{exprs}':channel_layout=5.1:sample_rate={rate}:duration={seconds}"


# name, lavfi source, encoder args
FIXTURES = [
    ("sine_s16_44100_stereo.flac", sine_stereo(44100, 2), ["-c:a", "flac", "-sample_fmt", "s16"]),
    ("chirp_s24_96000_stereo.flac", chirp_stereo(96000, 1), ["-c:a", "flac", "-sample_fmt", "s32", "-bits_per_raw_sample", "24"]),
    ("sine_s16_48000_mono.flac", sine_mono(48000, 2), ["-c:a", "flac", "-sample_fmt", "s16"]),
    ("sine_44100_stereo_cbr320.mp3", sine_stereo(44100, 2), ["-c:a", "libmp3lame", "-b:a", "320k"]),
    ("sine_44100_stereo_vbr.mp3", sine_stereo(44100, 2), ["-c:a", "libmp3lame", "-q:a", "4"]),
    ("sine_44100_stereo.m4a", sine_stereo(44100, 2), ["-c:a", "aac", "-b:a", "128k"]),
    ("sine_44100_stereo.aac", sine_stereo(44100, 2), ["-c:a", "aac", "-b:a", "128k", "-f", "adts"]),
    ("sine_48000_stereo.opus", sine_stereo(48000, 2), ["-c:a", "libopus", "-b:a", "96k"]),
    ("sine_s16_48000_5_1.wav", surround_5_1(48000, 0.5), ["-c:a", "pcm_s16le"]),
    ("chirp_s16_44100_stereo.wav", chirp_stereo(44100, 2), ["-c:a", "pcm_s16le"]),
    # Gapless pair, same rate: A is [0, 1.5) s, B is [1.5, 3) s of the same chirp.
    ("gapless_same_a_44100.flac", chirp_stereo(44100, 1.5), ["-c:a", "flac", "-sample_fmt", "s16"]),
    ("gapless_same_b_44100.flac", chirp_stereo(44100, 1.5, 1.5), ["-c:a", "flac", "-sample_fmt", "s16"]),
    # Gapless pair, rate change: A is gapless_same_a_44100.flac; B continues the chirp at 48 kHz.
    ("gapless_rate_b_48000.flac", chirp_stereo(48000, 1.5, 1.5), ["-c:a", "flac", "-sample_fmt", "s16"]),
]


def generate() -> None:
    for name, source, args in FIXTURES:
        out = HERE / name
        cmd = [
            "ffmpeg", "-hide_banner", "-loglevel", "error", "-y",
            "-f", "lavfi", "-i", source,
            "-map_metadata", "-1", "-fflags", "+bitexact", "-flags:a", "+bitexact",
            *args, str(out),
        ]
        subprocess.run(cmd, check=True)


def readme_table() -> str:
    lines = ["| File | Bytes | SHA-256 |", "| --- | --- | --- |"]
    for name, _, _ in FIXTURES:
        data = (HERE / name).read_bytes()
        lines.append(f"| `{name}` | {len(data)} | `{hashlib.sha256(data).hexdigest()}` |")
    return "\n".join(lines)


if __name__ == "__main__":
    if "--readme" in sys.argv:
        print(readme_table())
    else:
        generate()
        print(readme_table())
