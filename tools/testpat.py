# /// script
# requires-python = ">=3.10"
# dependencies = ["pillow>=10.1"]
# ///
"""Generates the panel test patterns in assets/testpat_rgb565/.

Every pattern is a full-screen 320x480 PNG whose pixels are exact RGB565 colors
(expanded to 8 bits by bit replication, as lcdd does), so the daemon sends them to
the panel unchanged. Text uses Pillow's built-in font (Aileron, CC0).

usage: uv run tools/testpat.py [OUTPUT_DIR]
"""

import colorsys
import math
import os
import sys

from PIL import Image, ImageDraw, ImageFont

W, H = 320, 480
OUT = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "assets", "testpat_rgb565")


def ex5(v):
    return (v << 3) | (v >> 2)


def ex6(v):
    return (v << 2) | (v >> 4)


def c565(r, g, b):
    """Truncates an 8-bit color to RGB565 and expands it again (lcdd's conversion)."""
    return ex5(r >> 3), ex6(g >> 2), ex5(b >> 3)


def gray(r5):
    """The most neutral RGB565 gray for red/blue level r5 (0..31)."""
    v = ex5(r5)
    g6 = min(range(64), key=lambda g: abs(ex6(g) - v))
    return v, ex6(g6), v


def font(size):
    return ImageFont.load_default(size=size)


def quantize(im):
    """Maps every pixel to its exact RGB565 color (removes antialiasing in-between values)."""
    lut = [ex5(v >> 3) for v in range(256)] + [ex6(v >> 2) for v in range(256)] + [ex5(v >> 3) for v in range(256)]
    return im.point(lut)


def label(d, xy, text, fill, size=11, anchor="la"):
    d.text(xy, text, fill=fill, font=font(size), anchor=anchor)


BLACK, WHITE = (0, 0, 0), (255, 255, 255)
RED, GREEN, BLUE = (255, 0, 0), (0, 255, 0), (0, 0, 255)
CYAN, MAGENTA, YELLOW = (0, 255, 255), (255, 0, 255), (255, 255, 0)


def geometry(im):
    """Orientation, edges, aspect ratio: is anything mirrored, rotated, cut off or stretched?"""
    d = ImageDraw.Draw(im)
    grid = gray(8)
    for x in range(0, W, 40):
        d.line([(x, 0), (x, H - 1)], fill=grid)
    for y in range(0, H, 40):
        d.line([(0, y), (W - 1, y)], fill=grid)
    # the outermost rows and columns: a missing edge pixel shows as a gap in this frame
    d.rectangle([0, 0, W - 1, H - 1], outline=WHITE)
    # 2 px cross on the exact center (between pixels 159/160 and 239/240)
    d.rectangle([159, 0, 160, H - 1], fill=CYAN)
    d.rectangle([0, 239, W - 1, 240], fill=CYAN)
    # circles must look round: a stretched image makes them ellipses
    d.ellipse([10, 90, 309, 389], outline=WHITE)
    d.ellipse([110, 190, 209, 289], outline=YELLOW)
    # corner markers identify rotation and mirroring
    for (x, y), c, t in (
        ((3, 3), RED, "TL"),
        ((W - 23, 3), GREEN, "TR"),
        ((3, H - 23), BLUE, "BL"),
        ((W - 23, H - 23), WHITE, "BR"),
    ):
        d.rectangle([x, y, x + 19, y + 19], fill=c)
        label(d, (x + 10, y + 10), t, BLACK if c in (WHITE, GREEN) else WHITE, 10, "mm")
    d.polygon([(160, 24), (145, 44), (175, 44)], fill=WHITE)
    label(d, (160, 50), "TOP", WHITE, 14, "ma")
    label(d, (160, 300), "320 x 480", WHITE, 14, "ma")
    # 1 px ticks every 10 px along the top and left edges
    for x in range(10, W, 10):
        d.line([(x, 1), (x, 4 if x % 50 else 8)], fill=WHITE)
    for y in range(10, H, 10):
        d.line([(1, y), (4 if y % 50 else 8, y)], fill=WHITE)


def color_bars(im):
    """Primaries and secondaries at full level, and an 8-step gray scale."""
    d = ImageDraw.Draw(im)
    for i, c in enumerate((WHITE, YELLOW, CYAN, GREEN, MAGENTA, RED, BLUE, BLACK)):
        d.rectangle([i * 40, 0, i * 40 + 39, 359], fill=c)
    for i, r5 in enumerate((0, 4, 9, 13, 18, 22, 27, 31)):
        c = gray(r5)
        d.rectangle([i * 40, 360, i * 40 + 39, H - 1], fill=c)
        label(d, (i * 40 + 20, 470), f"{c[0]:02X}", WHITE if r5 < 16 else BLACK, 10, "ms")


def ramps(im):
    """Every RGB565 level of each channel: 32 red, 64 green, 32 blue, 32 gray.
    A missing, doubled or out-of-order step points to a stuck or swapped data bit."""
    d = ImageDraw.Draw(im)
    bands = (
        ("R 32 levels", 32, lambda v: (ex5(v), 0, 0)),
        ("G 64 levels", 64, lambda v: (0, ex6(v), 0)),
        ("B 32 levels", 32, lambda v: (0, 0, ex5(v))),
        ("gray 32 levels", 32, gray),
    )
    for b, (name, n, color) in enumerate(bands):
        y0 = b * 120
        step = W // n
        for v in range(n):
            d.rectangle([v * step, y0, v * step + step - 1, y0 + 99], fill=color(v))
        # ticks every 8 levels under the ramp
        for v in range(0, n + 1, 8):
            x = min(v * step, W - 1)
            d.line([(x, y0 + 100), (x, y0 + 104)], fill=WHITE)
        label(d, (4, y0 + 106), name, WHITE, 11)


def bit_order(im):
    """One bar per RGB565 bit, bit 15 on the left. Top: only that bit set; bottom: all
    bits except that one. Expected top: 5 red (bits 15-11), 6 green (10-5), 5 blue (4-0),
    each group darker to the right. Swapped bytes or a stuck bit break this order."""
    d = ImageDraw.Draw(im)
    for i in range(16):
        bit = 15 - i
        for y0, y1, v in ((0, 269, 1 << bit), (330, H - 1, 0xFFFF ^ (1 << bit))):
            c = (ex5(v >> 11), ex6((v >> 5) & 0x3F), ex5(v & 0x1F))
            d.rectangle([i * 20, y0, i * 20 + 19, y1], fill=c)
        label(d, (i * 20 + 10, 315), str(bit), WHITE, 11, "mm")
    # channel legend between the two rows of bars
    for x0, x1, t, c in ((0, 99, "R", RED), (100, 219, "G", GREEN), (220, 319, "B", BLUE)):
        d.line([(x0 + 2, 276), (x1 - 2, 276)], fill=c, width=2)
        label(d, ((x0 + x1) // 2, 292), t, c, 12, "mm")


def gamma(im):
    """Solid grays against a 1 px black/white mix (50 % of the light). The patch that
    blends with its background gives the panel's gamma at the current brightness.
    Top: checkerboard background; bottom: horizontal lines."""
    d = ImageDraw.Draw(im)
    for y in range(H):
        for x in range(W):
            on = (x + y) % 2 == 0 if y < 240 else y % 2 == 0
            im.putpixel((x, y), WHITE if on else BLACK)
    for half in (0, 240):
        for k, r5 in enumerate(range(20, 26)):
            c = gray(r5)
            g = math.log(0.5) / math.log(c[0] / 255)
            col, row = k % 3, k // 3
            x0, y0 = 15 + col * 100, half + 30 + row * 100
            d.rectangle([x0, y0, x0 + 89, y0 + 79], fill=c)
            label(d, (x0 + 45, y0 + 76), f"{g:.1f}", BLACK, 12, "ms")
    d.rectangle([20, 3, 299, 19], fill=BLACK)
    label(d, (160, 11), "gamma: the patch that blends with the background", WHITE, 11, "mm")


def levels(im):
    """The darkest and brightest RGB565 grays: can the panel tell them from black and white?"""
    d = ImageDraw.Draw(im)
    d.rectangle([0, 240, W - 1, H - 1], fill=WHITE)
    for half, r5s, bg, fg in ((0, range(1, 9), BLACK, gray(16)), (240, range(30, 22, -1), WHITE, gray(16))):
        for k, r5 in enumerate(r5s):
            c = gray(r5)
            x0, y0 = 20 + (k % 4) * 75, half + 25 + (k // 4) * 110
            d.rectangle([x0, y0, x0 + 54, y0 + 74], fill=c)
            label(d, (x0, y0 + 80), f"{c[0]:02X}", fg, 12)


def checker(im):
    """1 px checkerboard: every pixel differs from its neighbours (crosstalk, flicker, focus)."""
    for y in range(H):
        for x in range(W):
            if (x + y) % 2 == 0:
                im.putpixel((x, y), WHITE)


def lines(im):
    """1 px and 2 px gratings: vertical left, horizontal right; 1 px top, 2 px bottom."""
    for y in range(H):
        for x in range(W):
            width = 1 if y < 240 else 2
            pos = x if x < 160 else y
            if (pos // width) % 2 == 0:
                im.putpixel((x, y), WHITE)


def hue(im):
    """Hue across, lightness down (white at the top, black at the bottom): smoothness
    of saturated colors and banding of the RGB565 steps."""
    for y in range(H):
        light = 1 - y / (H - 1)
        for x in range(W):
            r, g, b = colorsys.hls_to_rgb(x / W, light, 1.0)
            im.putpixel((x, y), (round(r * 255), round(g * 255), round(b * 255)))


def text(im):
    """Text from 8 to 24 px, light on dark and dark on light: the smallest readable size
    for client-rendered labels."""
    d = ImageDraw.Draw(im)
    d.rectangle([0, 240, W - 1, H - 1], fill=WHITE)
    for y0, fg in ((6, WHITE), (246, BLACK)):
        y = y0
        for size in (8, 9, 10, 11, 12, 14, 16, 20, 24):
            label(d, (6, y), f"{size} px  Ag 0123456789 -.:%", fg, size)
            y += size + 8


def solid(color):
    def draw(im):
        ImageDraw.Draw(im).rectangle([0, 0, W - 1, H - 1], fill=color)

    return draw


PATTERNS = [
    ("01_geometry", geometry),
    ("02_color_bars", color_bars),
    ("03_ramps", ramps),
    ("04_bit_order", bit_order),
    ("05_gamma", gamma),
    ("06_levels", levels),
    ("07_checker_1px", checker),
    ("08_lines", lines),
    ("09_hue_sweep", hue),
    ("10_text", text),
    # uniformity, dead pixels, backlight bleed (black at brightness 100)
    ("11_black", solid(BLACK)),
    ("12_white", solid(WHITE)),
    ("13_red", solid(RED)),
    ("14_green", solid(GREEN)),
    ("15_blue", solid(BLUE)),
    ("16_gray50", solid(gray(16))),
]


def main():
    out = sys.argv[1] if len(sys.argv) > 1 else OUT
    os.makedirs(out, exist_ok=True)
    for name, draw in PATTERNS:
        with Image.new("RGB", (W, H), BLACK) as im:
            draw(im)
            with quantize(im) as q:
                path = os.path.join(out, f"{name}_{W}x{H}.png")
                q.save(path, optimize=True)
                print(path)
    return 0


if __name__ == "__main__":
    sys.exit(main())
