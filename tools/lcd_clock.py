# /// script
# requires-python = ">=3.10"
# dependencies = []
# ///
"""Analog clock for the 320x480 LCD driven by the lcdd HTTP API."""

import argparse
import contextlib
import functools
import http.client
import json
import math
import struct
import sys
import time
import urllib.parse
import zlib

WIDTH = 320
HEIGHT = 480

# Dial center and radius.
CX = 160.0
CY = 166.0
RADIUS = 152.0

BACKGROUND = (6, 9, 16)
BEZEL = (150, 162, 184)
BEZEL_EDGE = (58, 68, 90)
DIAL = (16, 23, 40)
MAJOR = (236, 240, 248)
MINOR = (100, 114, 142)
HAND = (244, 246, 250)
ACCENT = (255, 94, 58)
SHADOW = (0, 0, 0)
MUTED = (134, 148, 176)

DAYS = ("PONDĚLÍ", "ÚTERÝ", "STŘEDA", "ČTVRTEK", "PÁTEK", "SOBOTA", "NEDĚLE")

# Stroke font on a grid 4 units wide and 6 units high; polylines are separated by "|".
GLYPHS = {
    "0": "1,0 3,0 4,1 4,5 3,6 1,6 0,5 0,1 1,0",
    "1": "1,1 2,0 2,6",
    "2": "0,1 1,0 3,0 4,1 4,2 0,6 4,6",
    "3": "0,0 4,0 2,2.5 3,2.5 4,3.5 4,5 3,6 1,6 0,5",
    "4": "3,6 3,0 0,4 4,4",
    "5": "4,0 0,0 0,2.5 3,2.5 4,3.5 4,5 3,6 0,6",
    "6": "3,0 1,0 0,1 0,5 1,6 3,6 4,5 4,4 3,3 0,3",
    "7": "0,0 4,0 1,6",
    "8": "1,0 3,0 4,1 4,2 3,3 1,3 0,2 0,1 1,0|1,3 0,4 0,5 1,6 3,6 4,5 4,4 3,3",
    "9": "4,3 1,3 0,2 0,1 1,0 3,0 4,1 4,5 3,6 1,6",
    ".": "0.3,6 0.3,6",
    "A": "0,6 2,0 4,6|0.8,4 3.2,4",
    "B": "0,0 0,6 3,6 4,5 4,4 3,3 0,3|3,3 4,2 4,1 3,0 0,0",
    "C": "4,1 3,0 1,0 0,1 0,5 1,6 3,6 4,5",
    "D": "0,0 0,6 2,6 4,4 4,2 2,0 0,0",
    "E": "4,0 0,0 0,6 4,6|0,3 3,3",
    "I": "2,0 2,6",
    "K": "0,0 0,6|4,0 0,3.5|1.4,2.5 4,6",
    "L": "0,0 0,6 4,6",
    "N": "0,6 0,0 4,6 4,0",
    "O": "1,0 3,0 4,1 4,5 3,6 1,6 0,5 0,1 1,0",
    "P": "0,6 0,0 3,0 4,1 4,2 3,3 0,3",
    "R": "0,6 0,0 3,0 4,1 4,2 3,3 0,3|2,3 4,6",
    "S": "4,1 3,0 1,0 0,1 0,2 1,3 3,3 4,4 4,5 3,6 1,6 0,5",
    "T": "0,0 4,0|2,0 2,6",
    "U": "0,0 0,5 1,6 3,6 4,5 4,0",
    "V": "0,0 2,6 4,0",
    "Y": "0,0 2,3 4,0|2,3 2,6",
}

# Accented letters: base letter and the shape of the mark above it.
ACUTE = "1.5,-1 2.8,-2"
CARON = "1,-2 2,-1 3,-2"
ACCENTED = {"Í": ("I", ACUTE), "Ú": ("U", ACUTE), "Ý": ("Y", ACUTE), "Á": ("A", ACUTE),
            "Ě": ("E", CARON), "Ř": ("R", CARON), "Č": ("C", CARON)}


class ApiError(Exception):
    """Error response of the daemon."""

    def __init__(self, status: int, body: bytes) -> None:
        super().__init__(f"HTTP {status}: {body.decode(errors='replace')}")
        self.status = status


class Canvas:
    """Minimal RGB frame buffer with anti-aliased drawing and PNG export."""

    def __init__(self, pixels: bytes | None = None) -> None:
        self.pixels = bytearray(pixels or bytes(BACKGROUND) * (WIDTH * HEIGHT))

    def line(self, x0: float, y0: float, x1: float, y1: float, w0: float,
             color: tuple[int, int, int], w1: float | None = None, alpha: float = 1.0) -> None:
        """Line with round caps; the width changes linearly from w0 to w1."""
        r0 = w0 / 2
        r1 = r0 if w1 is None else w1 / 2
        reach = max(r0, r1) + 1
        dx, dy = x1 - x0, y1 - y0
        length2 = dx * dx + dy * dy
        pixels = self.pixels
        for py in range(max(0, int(min(y0, y1) - reach)), min(HEIGHT, int(max(y0, y1) + reach) + 1)):
            left, right = min(x0, x1), max(x0, x1)
            # Limit long slanted lines to the part of the row close to the line.
            if abs(dy) > 1e-6:
                center = x0 + (py - y0) * dx / dy
                spread = reach * (length2 ** 0.5) / abs(dy)
                left = max(left, min(center - spread, right))
                right = min(right, max(center + spread, left))
            for px in range(max(0, int(left - reach)), min(WIDTH, int(right + reach) + 1)):
                t = ((px - x0) * dx + (py - y0) * dy) / length2 if length2 else 0.0
                t = 0.0 if t < 0 else 1.0 if t > 1 else t
                distance = ((px - x0 - t * dx) ** 2 + (py - y0 - t * dy) ** 2) ** 0.5
                # Coverage of the pixel, used for anti-aliasing.
                cover = r0 + (r1 - r0) * t + 0.5 - distance
                if cover <= 0:
                    continue
                cover = min(cover, 1.0) * alpha
                i = (py * WIDTH + px) * 3
                for c in range(3):
                    pixels[i + c] = int(pixels[i + c] + (color[c] - pixels[i + c]) * cover + 0.5)

    def disc(self, x: float, y: float, radius: float, color: tuple[int, int, int], alpha: float = 1.0) -> None:
        self.line(x, y, x, y, 2 * radius, color, alpha=alpha)

    def text(self, value: str, y: float, size: float, width: float,
             color: tuple[int, int, int], x: float = CX) -> None:
        """Draw text centered at x; size is the length of one grid unit in pixels."""
        advance = [3 if char in " ." else 6 for char in value]
        left = x - (sum(advance) - 2) * size / 2
        for char, step in zip(value, advance):
            if char != " ":
                base, mark = ACCENTED.get(char, (char, ""))
                # The dot is drawn bolder than the strokes.
                thickness = width * 1.5 if char == "." else width
                for polyline in f"{GLYPHS[base]}|{mark}".split("|"):
                    points = [tuple(map(float, p.split(","))) for p in polyline.split()]
                    for (ax, ay), (bx, by) in zip(points, points[1:]):
                        self.line(left + ax * size, y + ay * size, left + bx * size, y + by * size, thickness, color)
            left += step * size

    def png(self) -> bytes:
        def chunk(kind: bytes, data: bytes) -> bytes:
            body = kind + data
            return struct.pack(">I", len(data)) + body + struct.pack(">I", zlib.crc32(body))

        stride = WIDTH * 3
        # Every scanline is prefixed with filter type 0 (none).
        raw = b"".join(b"\0" + self.pixels[i : i + stride] for i in range(0, len(self.pixels), stride))
        # 8 bits per channel, color type 2 (truecolor RGB).
        header = struct.pack(">IIBBBBB", WIDTH, HEIGHT, 8, 2, 0, 0, 0)
        return (
            b"\x89PNG\r\n\x1a\n"
            + chunk(b"IHDR", header)
            + chunk(b"IDAT", zlib.compress(raw, 2))
            + chunk(b"IEND", b"")
        )


def polar(turn: float, radius: float) -> tuple[float, float]:
    """Point on the dial; turn is the clockwise fraction of a circle from 12 o'clock."""
    angle = turn * math.tau
    return CX + radius * math.sin(angle), CY - radius * math.cos(angle)


@functools.lru_cache(maxsize=1)
def background(year: int, month: int, day: int, weekday: int) -> bytes:
    """Everything that changes at most once a day."""
    canvas = Canvas()
    canvas.disc(CX, CY, RADIUS, BEZEL_EDGE)
    canvas.disc(CX, CY, RADIUS - 2, BEZEL)
    canvas.disc(CX, CY, RADIUS - 5, DIAL)
    for minute in range(60):
        major = minute % 5 == 0
        inner = RADIUS - (26 if major else 16)
        canvas.line(*polar(minute / 60, inner), *polar(minute / 60, RADIUS - 11),
                    4.0 if major else 1.4, MAJOR if major else MINOR)
    for hour in range(1, 13):
        x, y = polar(hour / 12, RADIUS - 46)
        quarter = hour % 3 == 0
        size = 3.2 if quarter else 2.1
        canvas.text(str(hour), y - 3 * size, size, 3.4 if quarter else 2.0, MAJOR if quarter else MUTED, x)
    canvas.text(DAYS[weekday], 364, 5.0, 3.6, ACCENT)
    canvas.text(f"{day}. {month}. {year}", 424, 4.4, 3.0, MAJOR)
    return bytes(canvas.pixels)


def render(now: time.struct_time) -> bytes:
    canvas = Canvas(background(now.tm_year, now.tm_mon, now.tm_mday, now.tm_wday))
    second = now.tm_sec
    minute = now.tm_min + second / 60
    hour = now.tm_hour % 12 + minute / 60

    # Hour and minute hands: position, length, tail, width at the base and at the tip.
    for turn, length, tail, base, tip in ((hour / 12, 80, 16, 11, 6), (minute / 60, 122, 20, 8, 4)):
        start, end = polar(turn, -tail), polar(turn, length)
        canvas.line(start[0] + 3, start[1] + 4, end[0] + 3, end[1] + 4, base, SHADOW, tip, alpha=0.35)
        canvas.line(*start, *end, base, HAND, tip)

    turn = second / 60
    start, end = polar(turn, -34), polar(turn, 135)
    canvas.line(start[0] + 4, start[1] + 6, end[0] + 4, end[1] + 6, 2.4, SHADOW, 1.4, alpha=0.35)
    canvas.line(*start, *end, 2.6, ACCENT, 1.6)
    # Counterweight of the second hand.
    canvas.line(*polar(turn, -34), *polar(turn, -18), 6, ACCENT)
    canvas.disc(CX, CY, 8, ACCENT)
    canvas.disc(CX, CY, 3, DIAL)
    return canvas.png()


def post(conn: http.client.HTTPConnection, path: str, body: bytes, content_type: str) -> None:
    # The connection is opened automatically if it is not open yet.
    conn.request("POST", path, body=body, headers={"Content-Type": content_type})
    response = conn.getresponse()
    # The body must be read completely before the connection can be reused.
    reply = response.read()
    if response.status not in (200, 202):
        raise ApiError(response.status, reply)


def post_json(conn: http.client.HTTPConnection, path: str, payload: dict) -> None:
    post(conn, path, json.dumps(payload).encode(), "application/json")


def run(conn: http.client.HTTPConnection, brightness: int | None) -> None:
    image_path = f"/image?x=0&y=0&w={WIDTH}&h={HEIGHT}&wait=0"
    configured = False
    last_error = None

    while True:
        # Render the frame for the next second in advance and send it exactly on time.
        target = int(time.time()) + 1
        frame = render(time.localtime(target))
        time.sleep(max(0.0, target - time.time()))
        try:
            if not configured:
                if brightness is not None:
                    post_json(conn, "/brightness", {"level": brightness})
            # The full frame is sent; the daemon transfers only changed pixels to the device.
            post(conn, image_path, frame, "image/png")
            if not configured:
                # Switch on after the first frame, so old content is not shown.
                post_json(conn, "/power", {"on": True})
                configured = True
            last_error = None
        except ApiError as error:
            # 503 is temporary (device unplugged or busy); other codes will not fix themselves.
            if error.status != 503:
                raise SystemExit(str(error))
            if str(error) != last_error:
                print(error, file=sys.stderr)
            last_error = str(error)
        except (OSError, http.client.HTTPException) as error:
            # Drop the broken connection; the next request opens a new one.
            conn.close()
            # The daemon may have restarted: apply the settings again.
            configured = False
            message = f"connection failed: {error}"
            if message != last_error:
                print(message, file=sys.stderr)
            last_error = message


def main() -> None:
    parser = argparse.ArgumentParser(description="Clock for the lcdd USB LCD.")
    parser.add_argument("--url", default="http://127.0.0.1:8523", help="lcdd base URL (default: %(default)s)")
    parser.add_argument("--brightness", type=int, choices=range(101), metavar="0-100", help="backlight level")
    args = parser.parse_args()

    url = urllib.parse.urlsplit(args.url)
    if url.scheme != "http" or not url.hostname:
        parser.error("--url must have the form http://host[:port]")

    try:
        # One connection is reused for all requests and closed on exit.
        # The daemon answers within 5 s, so 10 s means something is wrong.
        with contextlib.closing(http.client.HTTPConnection(url.hostname, url.port or 80, timeout=10)) as conn:
            run(conn, args.brightness)
    except KeyboardInterrupt:
        pass


if __name__ == "__main__":
    main()
