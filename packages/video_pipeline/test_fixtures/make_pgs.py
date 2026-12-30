#!/usr/bin/env python3
"""Writes a small PGS (Blu-ray bitmap subtitle) stream for the video test fixtures.

No common command-line tool turns pictures into PGS, so `generate.sh` calls this.
The stream shows two pictures one after the other: a normal one ("SUB 1") and one
with the forced flag ("SUB 2"), each white with a grey shadow and a black outline
on a transparent background. The text is not symmetric, so flips are visible.

Usage: make_pgs.py WIDTH HEIGHT SCALE OUT.sup OUT.events

OUT.events lists what the stream shows, in the format README.md describes, up to
and including the `forced` column; `generate.sh` adds the picture checksums.
"""

import struct
import sys

GLYPHS = {
    "S": ("01111", "10000", "10000", "01110", "00001", "00001", "11110"),
    "U": ("10001", "10001", "10001", "10001", "10001", "10001", "01110"),
    "B": ("11110", "10001", "10001", "11110", "10001", "10001", "11110"),
    " ": ("00000",) * 7,
    "1": ("00100", "01100", "00100", "00100", "00100", "00100", "01110"),
    "2": ("01110", "10001", "00001", "00010", "00100", "01000", "11111"),
}

TRANSPARENT, WHITE, BLACK, GREY = range(4)
# Palette entries: index -> (Y, Cr, Cb, alpha), limited range.
PALETTE = {
    TRANSPARENT: (16, 128, 128, 0),
    WHITE: (235, 128, 128, 255),
    BLACK: (16, 128, 128, 255),
    GREY: (162, 128, 128, 255),
}

# (text, start ms, end ms, forced)
EVENTS = (("SUB 1", 250, 1000, False), ("SUB 2", 1250, 1750, True))

PCS, WDS, PDS, ODS, END = 0x16, 0x17, 0x14, 0x15, 0x80
EPOCH_START, NORMAL = 0x80, 0x00


def draw(text: str, scale: int) -> list[bytearray]:
    """Returns rows of palette indices, with a one-cell margin around the text."""
    cells_w = len(text) * 6 + 2
    cells_h = 7 + 3
    cells = [[TRANSPARENT] * cells_w for _ in range(cells_h)]
    filled = [
        (1 + i * 6 + x, 1 + y)
        for i, char in enumerate(text)
        for y, row in enumerate(GLYPHS[char])
        for x, bit in enumerate(row)
        if bit == "1"
    ]
    for x, y in filled:
        for dy in (-1, 0, 1):
            for dx in (-1, 0, 1):
                cells[y + dy][x + dx] = BLACK
    for x, y in filled:
        cells[y + 1][x + 1] = GREY
    for x, y in filled:
        cells[y][x] = WHITE
    return [
        bytearray(index for index in row for _ in range(scale))
        for row in cells
        for _ in range(scale)
    ]


def run_length_encode(rows: list[bytearray]) -> bytes:
    out = bytearray()
    for row in rows:
        x = 0
        while x < len(row):
            colour = row[x]
            run = 1
            while x + run < len(row) and row[x + run] == colour and run < 0x3FFF:
                run += 1
            x += run
            if colour and run < 3:
                out += bytes([colour]) * run
                continue
            flags = 0x80 if colour else 0
            if run < 64:
                out += bytes([0, flags | run])
            else:
                out += bytes([0, flags | 0x40 | run >> 8, run & 0xFF])
            if colour:
                out.append(colour)
        out += b"\0\0"
    return bytes(out)


def segment(kind: int, pts_ms: int, body: bytes) -> bytes:
    return b"PG" + struct.pack(">IIBH", pts_ms * 90, 0, kind, len(body)) + body


def main() -> None:
    width, height, scale = (int(arg) for arg in sys.argv[1:4])
    sup_path, events_path = sys.argv[4:6]
    stream = bytearray()
    events = ["# columns index start_ms end_ms x y width height forced bytes md5"]
    number = 0

    for index, (text, start, end, forced) in enumerate(EVENTS):
        rows = draw(text, scale)
        w, h = len(rows[0]), len(rows)
        x, y = (width - w) // 2 // 2 * 2, (height - h - height // 12) // 2 * 2
        window = struct.pack(">BBHHHH", 1, 0, x, y, w, h)

        def composition(state: int, objects: bytes) -> bytes:
            count = 1 if objects else 0
            return (
                struct.pack(">HHBHBBBB", width, height, 0x10, number, state, 0, 0, count)
                + objects
            )

        shown = struct.pack(">HBBHH", 0, 0, 0x40 if forced else 0, x, y)
        stream += segment(PCS, start, composition(EPOCH_START, shown))
        stream += segment(WDS, start, window)
        stream += segment(
            PDS,
            start,
            bytes([0, 0]) + b"".join(bytes([i, *entry]) for i, entry in PALETTE.items()),
        )
        data = struct.pack(">HH", w, h) + run_length_encode(rows)
        stream += segment(
            ODS, start, struct.pack(">HBB", 0, 0, 0xC0) + len(data).to_bytes(3, "big") + data
        )
        stream += segment(END, start, b"")
        number += 1
        stream += segment(PCS, end, composition(NORMAL, b""))
        stream += segment(WDS, end, window)
        stream += segment(END, end, b"")
        number += 1
        events.append(f"{index} {start} {end} {x} {y} {w} {h} {int(forced)}")

    with open(sup_path, "wb") as file:
        file.write(stream)
    with open(events_path, "w", encoding="ascii") as file:
        file.write("\n".join(events) + "\n")


if __name__ == "__main__":
    main()
