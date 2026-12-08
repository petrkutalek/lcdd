# /// script
# requires-python = ">=3.10"
# dependencies = []
# ///
"""Hardware test: bitmaps whose payload ends in a short USB packet of 6, 12 or 16 bytes
(docs/DESIGN.md §3.3 item 10).

The device leaves out such a last packet. Every rectangle is drawn by its
own POST /fill, so each one is a flush of its own. Compare the panel with the description
printed at the end; GET /framebuffer is saved as short_bitmaps.png for comparison.

usage: uv run tools/short_bitmaps.py [--url http://HOST:PORT]
"""

import argparse
import contextlib
import http.client
import json
import sys
import urllib.parse

RED = "ff5e3a"
GRAY = "808080"

# small shapes of 3, 6 and 8 pixels, and 3x3 (18 bytes) as a control
SHAPES = ((3, 1), (1, 3), (2, 3), (3, 2), (2, 4), (4, 2), (3, 3))

EXPECTED = """\
Expected on the panel (HW-TESTING §8.16):
- top left, 40 rows: row n holds three 1 x n px lines; gray marks at the left label every
  5th row (longer every 10th). Every row is drawn and 1 px longer than the one above:
  rows 3, 6 and 8 are present, rows 35, 38 and 40 are not shorter than their neighbors.
- below, 7 rows of 20 small rectangles: 3x1, 1x3, 2x3, 3x2, 2x4, 4x2 and 3x3; every row is drawn.
- right, two vertical bars of 8x160 and 8x161 px; bottom, horizontal bars of 160x8 and 161x8 px.
  The 161x8 bar has a straight right end, as long as the bar above it plus 1 px.
A missing or short row or a missing end of the 161x8 bar means that the device did not draw
all of a bitmap (daemon older than the fix, DESIGN §10.7)."""


def fill(conn: http.client.HTTPConnection, x: int, y: int, w: int, h: int, color: str) -> None:
    body = json.dumps({"x": x, "y": y, "w": w, "h": h, "color": color})
    conn.request("POST", "/fill", body=body, headers={"Content-Type": "application/json"})
    response = conn.getresponse()
    # the body must be read completely before the connection can be reused
    reply = response.read()
    if response.status != 200:
        raise SystemExit(f"POST /fill: HTTP {response.status}: {reply.decode(errors='replace')}")


def run(conn: http.client.HTTPConnection) -> None:
    fill(conn, 0, 0, 320, 480, "000000")

    # 1 x n lines, payload 2n bytes
    for n in range(1, 41):
        y = 4 + 6 * (n - 1)
        if n % 5 == 0:
            fill(conn, 0, y, 30 if n % 10 == 0 else 15, 1, GRAY)
        for x in (40, 110, 180):
            fill(conn, x, y, n, 1, RED)

    # small shapes
    for row, (w, h) in enumerate(SHAPES):
        y = 256 + 12 * row
        fill(conn, 0, y, 10, 1, GRAY)
        for i in range(20):
            fill(conn, 30 + 12 * i, y, w, h, RED)

    # bars: 2560 bytes in one write, and 2560 + 16 bytes
    fill(conn, 280, 4, 8, 160, RED)
    fill(conn, 300, 4, 8, 161, RED)
    fill(conn, 30, 360, 160, 8, RED)
    fill(conn, 30, 380, 161, 8, RED)

    conn.request("GET", "/framebuffer")
    response = conn.getresponse()
    with open("short_bitmaps.png", "wb") as out:
        out.write(response.read())


def main() -> None:
    parser = argparse.ArgumentParser(description="Draws the bitmap sizes the device does not draw.")
    parser.add_argument("--url", default="http://127.0.0.1:8523", help="lcdd base URL (default: %(default)s)")
    args = parser.parse_args()

    url = urllib.parse.urlsplit(args.url)
    if url.scheme != "http" or not url.hostname:
        parser.error("--url must have the form http://host[:port]")

    # one connection is reused for all requests and closed on exit
    with contextlib.closing(http.client.HTTPConnection(url.hostname, url.port or 80, timeout=10)) as conn:
        try:
            run(conn)
        except (OSError, http.client.HTTPException) as error:
            raise SystemExit(f"lcdd: {error}")
    print(EXPECTED)
    print("GET /framebuffer saved as short_bitmaps.png", file=sys.stderr)


if __name__ == "__main__":
    main()
