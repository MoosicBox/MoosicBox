#!/usr/bin/env python3
"""Explicit opt-in pinned-C companion for encoder_libopus_envelope.rs.

Requires MOOSICBOX_OPUS_REFERENCE_ORACLE pointing to the Cargo-built
reference_oracle example. Usage: RATE CHANNELS MODE BITRATE FRAME_SIZE, where
MODE is 0 (Auto) or an OPUS_SET_FORCE_MODE value. stdin: LE u32 sample count,
that many interleaved LE i16 input samples, then LE u32-length-prefixed native
packets. The C decoder decodes the native packets; the C encoder, configured
like the native one (CBR; the audio application, or restricted low delay for
explicit CELT), encodes the same input plus the
frames needed to cover libopus's lookahead, and the C decoder decodes those.

stdout: five LE u32-length-prefixed sections: C-decoded native PCM (i16),
C-encoded/C-decoded PCM (i16), the TOC byte of each C packet, the length of
each C packet (u32), and each C packet's frame count (u8, from the TOC code
and, for code 3, the frame-count byte).
"""
import os
import pathlib
import struct
import sys

root = pathlib.Path(__file__).resolve().parents[1]
sys.path.insert(0, str(root / "libopus/src"))
from oracle import Oracle

executable = os.environ.get("MOOSICBOX_OPUS_REFERENCE_ORACLE")
if not executable:
    raise RuntimeError(
        "Set MOOSICBOX_OPUS_REFERENCE_ORACLE to the explicitly built "
        "moosicbox_opus_native_libopus reference_oracle executable."
    )

rate, channels, mode, bitrate, size = map(int, sys.argv[1:6])
raw = sys.stdin.buffer.read()
(count,) = struct.unpack_from("<I", raw, 0)
offset = 4 + 2 * count
source = list(struct.unpack_from("<" + "h" * count, raw, 4))
packets = []
while offset < len(raw):
    (length,) = struct.unpack_from("<I", raw, offset)
    offset += 4
    if length > 65535 or offset + length > len(raw):
        raise ValueError("invalid/truncated packet")
    packets.append(list(raw[offset : offset + length]))
    offset += length

native_pcm = []
with Oracle(executable) as decoder:
    decoder.request("decoder", rate=rate, channels=channels)
    for packet in packets:
        output = decoder.request("decode", frame_size=size, packet=packet)
        if output["samples"] != size:
            raise ValueError("C decoder returned an unexpected duration")
        native_pcm.extend(output["pcm"])

c_pcm = []
c_tocs = []
c_lengths = []
c_counts = []
with Oracle(executable) as reference:
    # Explicit CELT (force mode 1002) is coded natively as libopus codes it at
    # OPUS_APPLICATION_RESTRICTED_LOWDELAY (lookahead Fs/400), so the C
    # reference uses that application too; other modes use the audio one.
    if mode == 1002:
        reference.request("encoder", rate=rate, channels=channels, application=2051)
    else:
        reference.request("encoder", rate=rate, channels=channels)
    reference.request(
        "configure",
        controls=([[11002, mode]] if mode else []) + [[4002, bitrate], [4006, 0]],
    )
    reference.request("decoder", rate=rate, channels=channels)
    # Cover libopus's own lookahead (Fs/400 + Fs/250) with zero-padded frames.
    extra = -(-(rate // 400 + rate // 250) // size)
    for index in range(-(-count // (size * channels)) + extra):
        block = source[index * size * channels : (index + 1) * size * channels]
        block += [0] * (size * channels - len(block))
        packet = reference.request("encode", frame_size=size, pcm=block)["packet"]
        c_tocs.append(packet[0])
        c_lengths.append(len(packet))
        code = packet[0] & 3
        c_counts.append(packet[1] & 63 if code == 3 else (1 if code == 0 else 2))
        c_pcm.extend(
            reference.request("decode", frame_size=size, packet=packet)["pcm"]
        )

out = sys.stdout.buffer
for section, fmt in (
    (native_pcm, "h"),
    (c_pcm, "h"),
    (c_tocs, "B"),
    (c_lengths, "I"),
    (c_counts, "B"),
):
    out.write(struct.pack("<I", len(section)))
    out.write(struct.pack("<" + fmt * len(section), *section))
