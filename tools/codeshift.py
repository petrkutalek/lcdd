# /// script
# requires-python = ">=3.10"
# ///
"""Generates assets/testpat_rgb565/17_command_codes_320x480.png, the test pattern for
the pixel byte replacement (docs/DESIGN.md §3.3 item 9, docs/HW-TESTING.md §8.14).

lcdd sends no pixel byte equal to a device command code: red moves one step or blue
up to two steps (proto::wire_pixel). The pattern holds four ramps of 32 bands; a white
tick marks every band whose color lcdd changes. On the display neighboring bands at
the ticks merge; GET /framebuffer keeps the exact colors.

  1  red 0..31,  green 43, blue 0   changes red   8, 12, 13, 24
  2  blue 0..31, green 43, red 0    changes blue  5, 6, 7, 12, 13, 14, 25, 26
  3  red 0..31,  green 0,  blue 0   changes red   5
  4  blue 0..31, green 32, red 0    control, no change

Standard library only.

usage: uv run tools/codeshift.py [OUTPUT_DIR] [--preview FILE]
  --preview FILE  also writes a 2x preview: left as sent by the client, right as the
                  panel gets it
"""

import argparse
import os
import struct
import zlib

W, H = 320, 480
OUT = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "assets", "testpat_rgb565"))
NAME = f"17_command_codes_{W}x{H}.png"

# proto::COMMAND_CODES
COMMAND_CODES = frozenset({40, 41, 69, 101, 102, 103, 108, 109, 110, 121, 122, 195, 197})


def safe_high(b):
    """High byte rrrrrggg: red one step down, else one step up (proto::SAFE_HIGH)."""
    if b not in COMMAND_CODES:
        return b
    if b >= 8 and b - 8 not in COMMAND_CODES:
        return b - 8
    if b <= 0xF7 and b + 8 not in COMMAND_CODES:
        return b + 8
    raise ValueError(b)


def safe_low(b):
    """Low byte gggbbbbb: blue -1, +1, -2, +2, green bits kept (proto::SAFE_LOW)."""
    if b not in COMMAND_CODES:
        return b
    blue = b & 0x1F
    for d in (-1, 1, -2, 2):
        c = (b & 0xE0) | (blue + d)
        if 0 <= blue + d <= 31 and c not in COMMAND_CODES:
            return c
    raise ValueError(b)


def wire_pixel(p):
    """The RGB565 value lcdd sends for pixel p (proto::wire_pixel)."""
    return (safe_high(p >> 8) << 8) | safe_low(p & 0xFF)


def p565(r5, g6, b5):
    return (r5 << 11) | (g6 << 5) | b5


def rgb888(p):
    """Bit replication; lcdd's conversion (truncation) gives back exactly p."""
    r, g, b = p >> 11, (p >> 5) & 0x3F, p & 0x1F
    return (r << 3 | r >> 2, g << 2 | g >> 4, b << 3 | b >> 2)


def write_png(path, rows):
    """8-bit RGB PNG from rows of (r, g, b)."""

    def chunk(kind, data):
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data))

    raw = b"".join(b"\0" + bytes(c for px in row for c in px) for row in rows)
    ihdr = struct.pack(">IIBBBBB", len(rows[0]), len(rows), 8, 2, 0, 0, 0)
    with open(path, "wb") as f:
        f.write(b"\x89PNG\r\n\x1a\n")
        f.write(chunk(b"IHDR", ihdr))
        f.write(chunk(b"IDAT", zlib.compress(raw, 9)))
        f.write(chunk(b"IEND", b""))


# (label, band index -> RGB565, ramped channel of an RGB565 value)
RAMPS = (
    ("red 0..31, green 43, blue 0", lambda i: p565(i, 43, 0), lambda p: p >> 11),
    ("blue 0..31, green 43, red 0", lambda i: p565(0, 43, i), lambda p: p & 0x1F),
    ("red 0..31, green 0, blue 0", lambda i: p565(i, 0, 0), lambda p: p >> 11),
    ("blue 0..31, green 32, red 0 (control)", lambda i: p565(0, 32, i), lambda p: p & 0x1F),
)
BAND, RAMP_H, GAP_H, TICK_H = W // 32, 100, 4, 12
BLACK, WHITE = (0, 0, 0), (255, 255, 255)


def pattern(on_panel):
    """Rows of the pattern; on_panel=True gives the colors the panel gets."""
    rows = []
    for _, color, _ in RAMPS:
        bands = [color(i) for i in range(32)]
        shown = [wire_pixel(p) for p in bands] if on_panel else bands
        rows += [[rgb888(shown[x // BAND]) for x in range(W)]] * RAMP_H
        # white tick under every band whose color lcdd changes
        changed = [wire_pixel(p) != p for p in bands]
        tick = [WHITE if changed[x // BAND] and 2 <= x % BAND < 8 else BLACK for x in range(W)]
        rows += [[BLACK] * W] * GAP_H + [tick] * TICK_H + [[BLACK] * W] * GAP_H
    return rows


def main():
    ap = argparse.ArgumentParser(description="Test pattern for lcdd's pixel byte replacement.")
    ap.add_argument("outdir", nargs="?", default=OUT)
    ap.add_argument("--preview", metavar="FILE", help="also write a 2x preview, sent | on the panel")
    args = ap.parse_args()

    # the model must agree with the examples of the Rust unit test
    assert wire_pixel(0x776E) == 0x776F and wire_pixel(0x106E) == 0x106F and wire_pixel(0x6C09) == 0x6409

    sent = pattern(on_panel=False)
    os.makedirs(args.outdir, exist_ok=True)
    path = os.path.join(args.outdir, NAME)
    write_png(path, sent)
    print(path)

    if args.preview:
        gap = [(128, 128, 128)] * 8
        preview = []
        for a, b in zip(sent, pattern(on_panel=True)):
            row = [px for px in a for _ in range(2)] + gap + [px for px in b for _ in range(2)]
            preview += [row, row]
        write_png(args.preview, preview)
        print(args.preview)

    for label, color, channel in RAMPS:
        changes = [f"{i}->{channel(wire_pixel(color(i)))}" for i in range(32) if wire_pixel(color(i)) != color(i)]
        print(f"  {label}: {', '.join(changes) or 'no change'}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
