#!/usr/bin/env python3
"""Pinned-C streams for the native decoder parity sweep (decoder_sweep.rs).

Requires MOOSICBOX_OPUS_REFERENCE_ORACLE pointing to the Cargo-built
reference_oracle example. Usage: decoder_sweep_oracle.py SHARD SHARDS
[FILTER], or decoder_sweep_oracle.py decode < STREAMS. Pinned C opus_encode codes a deterministic set of streams across
applications, forced modes, rates, layouts, durations, bitrates (CBR, VBR,
constrained VBR), complexities, in-band FEC, DTX and mid-stream control
switches, from deterministic synthetic content (tones, sweeps, noise,
silence, clicks, speech-like and music-like segments). Pinned C decodes each
stream, with deterministic packet loss concealed or recovered through FEC.
Further streams decode at another rate or channel count than they were
encoded with, apply decoder gain, are replayed through the float API, or are
multistream streams (with remapped decoder layouts).

In decode mode, pinned C decodes streams coded elsewhere (by the native
encoder): stdin is u32 stream count, then per stream u32 decode rate, u32
channels, i32 gain, u32 flags, u32 name length + name, u32 step count and
per step u8 kind, u32 decode frame size, u32 packet length + packet.

stdout (all little endian): u32 magic "SWP2", u32 stream count, then per
stream: u32 decode rate, u32 decode channels, i32 decoder gain (Q7.8 dB),
u32 flags (1: also replay through the float output API), u32 multistream
streams and u32 coupled streams (0 and 0 for an elementary decoder), u32
mapping length + decoder mapping, u32 name length + UTF-8 name, u32 step
count, then per step:
u8 kind (0 packet, 1 loss concealment, 2 FEC decode of the lost frame from
the next packet), u32 decode frame size (samples per channel requested from
the decoder: 5760 for packets), u32 packet length + packet, u32 decoded
sample count (per channel) + interleaved i16 PCM of pinned C's decoder.
"""
import math
import os
import pathlib
import struct
import sys

root = pathlib.Path(__file__).resolve().parents[1]
sys.path.insert(0, str(root / "libopus/src"))
from oracle import Oracle

VOIP, AUDIO, LOWDELAY = 2048, 2049, 2051
# Random draws (bitrate, VBR, complexity, content, FEC, loss, DTX, switches)
# per systematic application/mode/rate/layout/duration cell.
VARIANTS = int(os.environ.get("MOOSICBOX_OPUS_SWEEP_VARIANTS", "5"))
SILK, HYBRID, CELT = 1000, 1001, 1002


class Random:
    """Deterministic LCG; independent of Python's random module."""

    def __init__(self, seed):
        self.state = seed & 0xFFFFFFFF

    def next(self):
        self.state = (self.state * 1664525 + 1013904223) & 0xFFFFFFFF
        return self.state

    def below(self, n):
        return (self.next() >> 8) % n

    def unit(self):
        return ((self.next() >> 8) & 0xFFFF) / 32768.0 - 1.0


def content(kind, rate, channels, count, seed):
    """Interleaved i16 input of `count` samples per channel."""
    rng = Random(seed)
    pcm = []
    phase = [0.0] * channels
    for n in range(count):
        t = n / rate
        segment = kind if kind != "switch" else (
            "tone", "noise", "silence", "speech", "clicks", "music")[(n * 6 // count) % 6]
        for c in range(channels):
            if segment == "tone":
                value = 0.5 * math.sin(2 * math.pi * (440 + 110 * c) * t)
            elif segment == "sweep":
                f = 50 + (rate / 2.2 - 50) * (n / count)
                phase[c] += 2 * math.pi * f / rate
                value = 0.4 * math.sin(phase[c])
            elif segment == "noise":
                value = 0.3 * rng.unit()
            elif segment == "silence":
                value = 0.0
            elif segment == "quiet":
                value = 0.0005 * rng.unit()
            elif segment == "clicks":
                value = 0.9 if (n + 37 * c) % (rate // 7) < 3 else 0.002 * rng.unit()
            elif segment == "speech":
                pitch = 120 + 30 * math.sin(2 * math.pi * 1.7 * t)
                phase[c] += 2 * math.pi * pitch / rate
                syllable = abs(math.sin(2 * math.pi * 3.1 * t))
                voiced = sum(math.sin(phase[c] * h) * 0.85 ** h for h in range(1, 20)
                             if h * pitch < rate / 2.2)
                value = 0.25 * syllable * voiced * (1.0 if c == 0 else 0.7) + 0.003 * rng.unit()
            elif segment == "music":
                chord = (220, 277.18, 329.63, 440, 1318.5)
                value = sum(0.12 * math.sin(2 * math.pi * f * (1 + 0.002 * c) * t) for f in chord
                            if f < rate / 2.2)
                value *= 0.6 + 0.4 * math.sin(2 * math.pi * 0.7 * t)
                if (n // (rate // 4)) % 3 == 0 and n % (rate // 4) < rate // 200:
                    value += 0.5 * rng.unit()
            elif segment == "anticorrelated":
                value = 0.4 * math.sin(2 * math.pi * 330 * t) * (1 if c == 0 else -1)
            elif segment == "loud":
                value = 0.999 if (n // 13) % 2 == 0 else -0.999
            else:
                raise ValueError(segment)
            pcm.append(max(-32768, min(32767, int(round(value * 32767)))))
    return pcm


# Signed Q7.8 dB decoder gains (OPUS_SET_GAIN), including both extremes.
GAINS = (0, 0, 0, 256, -256, 1536, -1536, -3072, 4096, 32767, -32768)
# Multistream (streams, coupled streams, mapping): mono, stereo, dual mono,
# three channels, 5.1, 7.1, a silent mapped-out channel and two coupled pairs.
LAYOUTS = (
    (1, 0, (0,)), (1, 1, (0, 1)), (2, 0, (0, 1)), (2, 1, (0, 1, 2)),
    (4, 2, (0, 4, 1, 2, 3, 5)), (5, 3, (0, 6, 1, 2, 3, 4, 5, 7)),
    (2, 1, (2, 0, 1, 255)), (2, 2, (0, 1, 2, 3)),
)


def decode_suffix(case):
    """Name suffix for decoder settings other than the encode format."""
    out = ""
    if case.get("layout"):
        streams, coupled, _, dec_mapping = case["layout"]
        out += f"-ms{streams}x{coupled}-map{'.'.join(map(str, dec_mapping))}"
    if case.get("dec_rate", case["rate"]) != case["rate"]:
        out += f"-dec{case['dec_rate']}"
    if case.get("dec_channels", case["channels"]) != case["channels"] and not case.get("layout"):
        out += f"-dec{case['dec_channels']}ch"
    if case.get("gain"):
        out += f"-gain{case['gain']}"
    if case.get("float"):
        out += "-float"
    return out


def cases():
    """Deterministic stream list: (name, settings) pairs."""
    rng = Random(0x5EED)
    rates = (8000, 12000, 16000, 24000, 48000)
    durations = (25, 50, 100, 200, 400, 600, 800, 1000, 1200)  # tenths of ms
    kinds = ("tone", "sweep", "noise", "silence", "quiet", "clicks", "speech", "music",
             "switch", "anticorrelated", "loud")
    bitrates = (6000, 8000, 10000, 12000, 16000, 20000, 24000, 32000, 40000, 48000,
                64000, 96000, 128000, 192000, 256000, 510000)
    out = []
    # Systematic cover: every mode/application x rate x layout x duration.
    for application in (VOIP, AUDIO, LOWDELAY):
        modes = (None,) if application == LOWDELAY else (None, SILK, HYBRID, CELT)
        for mode in modes:
            for rate in rates:
                for channels in (1, 2):
                    for tenths, _ in ((t, v) for t in durations for v in range(VARIANTS)):
                        out.append(dict(
                            application=application, mode=mode, rate=rate,
                            channels=channels, tenths=tenths,
                            bitrate=bitrates[rng.below(len(bitrates))] * channels // (1 + (channels == 2 and rng.below(2))),
                            vbr=rng.below(3), complexity=rng.below(11),
                            kind=kinds[rng.below(len(kinds))],
                            fec=rng.below(3) == 0, loss=rng.below(4) * 5, dtx=rng.below(6) == 0,
                            switch=rng.below(3) == 0, seed=rng.next()))
    # Bitrate extremes per layout, and redundancy-inducing mode switches.
    for rate in rates:
        for channels in (1, 2):
            for bitrate in (500, 2000, 4000, 300000 * channels):
                out.append(dict(application=AUDIO, mode=None, rate=rate, channels=channels,
                                tenths=200, bitrate=bitrate, vbr=0, complexity=10,
                                kind="music", fec=False, loss=0, dtx=False, switch=False,
                                seed=rng.next()))
            out.append(dict(application=AUDIO, mode="cycle", rate=rate, channels=channels,
                            tenths=200, bitrate=32000 * channels, vbr=1, complexity=10,
                            kind="switch", fec=True, loss=10, dtx=False, switch=True,
                            seed=rng.next()))
    # Decode formats other than the encode format: every decode rate and
    # layout for 48 and 16 kHz encodes, with decoder gain, and a share of
    # streams also replayed through the float output API.
    for rate in (48000, 16000):
        for dec_rate in rates:
            for channels in (1, 2):
                for dec_channels in (1, 2):
                    for mode in (None, SILK, HYBRID, CELT):
                        for _ in range(VARIANTS):
                            applications = (VOIP, AUDIO, LOWDELAY) if mode is None else (VOIP, AUDIO)
                            out.append(dict(
                                application=applications[rng.below(len(applications))],
                                mode=mode, rate=rate, channels=channels,
                                tenths=durations[rng.below(len(durations))],
                                bitrate=bitrates[rng.below(len(bitrates))] * channels,
                                vbr=rng.below(3), complexity=rng.below(11),
                                kind=kinds[rng.below(len(kinds))],
                                fec=rng.below(3) == 0, loss=rng.below(4) * 5,
                                dtx=rng.below(6) == 0, switch=rng.below(3) == 0,
                                seed=rng.next(), dec_rate=dec_rate,
                                dec_channels=dec_channels,
                                gain=GAINS[rng.below(len(GAINS))],
                                float=rng.below(3) == 0))
    # Multistream layouts, decoded with the encoder's mapping or a remapped,
    # duplicated, reduced or silenced one, at any decode rate, with loss/FEC.
    for streams, coupled, mapping in LAYOUTS:
        for rate in rates:
            for _ in range(VARIANTS):
                total = streams + coupled
                remaps = (list(mapping), list(reversed(mapping)),
                          [mapping[0]] + list(mapping), list(mapping[:-1]) or [0],
                          list(mapping) + [255],
                          [x if x == 255 else total - 1 - x for x in mapping])
                out.append(dict(
                    application=(VOIP, AUDIO, LOWDELAY)[rng.below(3)],
                    mode=(None, None, SILK, HYBRID, CELT)[rng.below(5)], rate=rate,
                    channels=len(mapping), tenths=durations[rng.below(len(durations))],
                    bitrate=bitrates[rng.below(len(bitrates))] * streams,
                    vbr=rng.below(3), complexity=rng.below(11),
                    kind=kinds[rng.below(len(kinds))],
                    fec=rng.below(3) == 0, loss=rng.below(4) * 5,
                    dtx=rng.below(6) == 0, switch=rng.below(3) == 0, seed=rng.next(),
                    dec_rate=rates[rng.below(len(rates))],
                    gain=GAINS[rng.below(len(GAINS))],
                    layout=(streams, coupled, list(mapping),
                            remaps[rng.below(len(remaps))])))
    names = []
    for index, case in enumerate(out):
        names.append((f"{index:04}-app{case['application']}-m{case['mode']}-{case['rate']}-"
                      f"{case['channels']}ch-{case['tenths'] / 10:g}ms-{case['bitrate']}-"
                      f"vbr{case['vbr']}-c{case['complexity']}-{case['kind']}"
                      f"{'-fec' if case['fec'] else ''}{'-dtx' if case['dtx'] else ''}"
                      f"{'-switch' if case['switch'] else ''}-loss{case['loss']}"
                      f"{decode_suffix(case)}", case))
    return names


def stream(executable, case):
    rate, channels = case["rate"], case["channels"]
    dec_rate = case.get("dec_rate", rate)
    layout = case.get("layout")
    ms = "multistream_" if layout else ""
    frame = rate * case["tenths"] // 10000
    frames = max(6, min(40, 800 // max(1, case["tenths"] // 10)))
    pcm = content(case["kind"], rate, channels, frames * frame, case["seed"])
    rng = Random(case["seed"] ^ 0xA5A5)
    steps = []
    with Oracle(executable) as o:
        if layout:
            streams, coupled, mapping, dec_mapping = layout
            o.request("multistream_encoder", rate=rate, channels=channels, streams=streams,
                      coupled_streams=coupled, mapping=mapping,
                      application=case["application"])
        else:
            o.request("encoder", rate=rate, channels=channels, application=case["application"])
        controls = [[4002, case["bitrate"]], [4006, int(case["vbr"] > 0)],
                    [4020, int(case["vbr"] == 2)], [4010, case["complexity"]],
                    [4012, int(case["fec"])], [4014, case["loss"]], [4016, int(case["dtx"])]]
        if case["mode"] in (SILK, HYBRID, CELT):
            controls.append([11002, case["mode"]])
        o.request(ms + "configure", controls=controls)
        if layout:
            o.request("multistream_decoder", rate=dec_rate, channels=len(dec_mapping),
                      streams=streams, coupled_streams=coupled, mapping=dec_mapping)
            if case.get("gain"):
                o.request("multistream_gain", gain_q8=case["gain"])
        else:
            o.request("decoder", rate=dec_rate, channels=case.get("dec_channels", channels))
            if case.get("gain"):
                o.request("decoder_configure", controls=[[4034, case["gain"]]])
        packets = []
        for index in range(frames):
            if case["switch"] and index % 5 == 4:
                # Mid-stream control changes: bitrate, bandwidth and mode.
                changes = [[4002, (6000, 12000, 24000, 48000, 96000, 160000)[rng.below(6)] * channels],
                           [4008, (-1000, 1101, 1103, 1104, 1105)[rng.below(5)]]]
                if case["application"] != LOWDELAY:
                    changes.append([11002, (-1000, SILK, HYBRID, CELT)[rng.below(4)]])
                o.request(ms + "configure", controls=changes)
            elif case["mode"] == "cycle":
                o.request("configure", controls=[[11002, (SILK, CELT, HYBRID, CELT, SILK)[index % 5]]])
            block = pcm[index * frame * channels:(index + 1) * frame * channels]
            packets.append(o.request(ms + "encode", frame_size=frame, pcm=block)["packet"])
        lost = set()
        if case["loss"]:
            for index in range(1, frames - 1):
                if rng.below(100) < case["loss"] * 2 and index - 1 not in lost:
                    lost.add(index)
        for index, packet in enumerate(packets):
            if index in lost:
                request = frame * dec_rate // rate
                if case["fec"] and index + 1 < frames and rng.below(2) == 0:
                    kind, data = 2, packets[index + 1]
                else:
                    kind, data = 1, None
                out = o.request(ms + "decode", frame_size=request, packet=data, fec=kind == 2)
            else:
                kind, request, data = 0, 5760, packet
                out = o.request(ms + "decode", frame_size=request, packet=data)
            steps.append((kind, request, bytes(data or []), out["samples"], out["pcm"]))
    return steps


MAGIC = 0x32505753  # b"SWP2": streams carry decoder settings.


def header(name, case):
    """Stream header: decode rate, channels, gain, flags (1: also replay
    through the float API), multistream streams/coupled/mapping (empty for
    an elementary decoder) and name."""
    layout = case.get("layout")
    mapping = bytes(layout[3]) if layout else b""
    channels = len(mapping) if layout else case.get("dec_channels", case["channels"])
    encoded = name.encode()
    return (struct.pack("<IIiIII", case.get("dec_rate", case["rate"]), channels,
                        case.get("gain", 0), int(bool(case.get("float"))),
                        layout[0] if layout else 0, layout[1] if layout else 0)
            + struct.pack("<I", len(mapping)) + mapping
            + struct.pack("<I", len(encoded)) + encoded)


def decode_streams(executable, data):
    """Decode externally coded streams with pinned C; SWP2 output."""
    def take(count):
        nonlocal data
        head, data = data[:count], data[count:]
        return head

    (count,) = struct.unpack("<I", take(4))
    output = [struct.pack("<II", MAGIC, count)]
    with Oracle(executable) as o:
        for _ in range(count):
            rate, channels, gain, flags, length = struct.unpack("<IIiII", take(20))
            name = take(length)
            (steps,) = struct.unpack("<I", take(4))
            o.request("decoder", rate=rate, channels=channels)
            o.request("decoder_configure", controls=[[4034, gain]])
            output.append(struct.pack("<IIiIIII", rate, channels, gain, flags, 0, 0, 0)
                          + struct.pack("<I", len(name)) + name + struct.pack("<I", steps))
            for _ in range(steps):
                kind, request, length = struct.unpack("<BII", take(9))
                packet = take(length)
                out = o.request("decode", frame_size=request,
                                packet=None if kind == 1 else list(packet), fec=kind == 2)
                output.append(struct.pack("<BII", kind, request, len(packet)) + packet)
                output.append(struct.pack("<I", out["samples"])
                              + struct.pack(f"<{len(out['pcm'])}h", *out["pcm"]))
    return b"".join(output)


def main():
    executable = os.environ.get("MOOSICBOX_OPUS_REFERENCE_ORACLE")
    if not executable:
        raise RuntimeError("Set MOOSICBOX_OPUS_REFERENCE_ORACLE to the reference_oracle executable.")
    if sys.argv[1] == "decode":
        sys.stdout.buffer.write(decode_streams(executable, sys.stdin.buffer.read()))
        return
    shard, shards = int(sys.argv[1]), int(sys.argv[2])
    selected = [c for i, c in enumerate(cases()) if i % shards == shard]
    if len(sys.argv) > 3:
        selected = [c for c in selected if sys.argv[3] in c[0]]
    output = [struct.pack("<II", MAGIC, len(selected))]
    for name, case in selected:
        steps = stream(executable, case)
        output.append(header(name, case))
        output.append(struct.pack("<I", len(steps)))
        for kind, request, data, samples, pcm in steps:
            output.append(struct.pack("<BII", kind, request, len(data)) + data)
            output.append(struct.pack("<I", samples) + struct.pack(f"<{len(pcm)}h", *pcm))
    sys.stdout.buffer.write(b"".join(output))


if __name__ == "__main__":
    main()
