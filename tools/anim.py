# /// script
# requires-python = ">=3.10"
# dependencies = ["pillow>=10.1"]
# ///
"""Animation through the lcdd HTTP API: a ball bouncing over a static background,
with a frame counter. Shows how much the daemon sends per frame.

Modes:
  full     every frame is sent as a full 320x480 PNG; the daemon finds the changed
           pixels itself and sends only those (the point of this test)
  rect     only the rectangle around the old and new ball position is sent
  refresh  like full, but with POST /refresh after every frame: a full redraw each
           time, for comparison

Every request uses wait=1, so the reported time is the transfer to the device.
Stop with Ctrl-C; a summary is printed.

usage: uv run tools/anim.py [--daemon ADDR:PORT] [--mode full|rect|refresh]
                            [--frames N] [--radius PX] [--speed PX]
"""

import argparse
import contextlib
import http.client
import io
import json
import sys
import time

from PIL import Image, ImageDraw, ImageFont

W, H = 320, 480
FULL_FRAME_BYTES = 6 + W * H * 2
BG = (0, 24, 48)
GRID = (0, 60, 110)
BALL = (255, 170, 0)
TEXT = (255, 255, 255)


def background():
    im = Image.new("RGB", (W, H), BG)
    d = ImageDraw.Draw(im)
    for x in range(0, W, 40):
        d.line([(x, 0), (x, H - 1)], fill=GRID)
    for y in range(0, H, 40):
        d.line([(0, y), (W - 1, y)], fill=GRID)
    d.rectangle([0, 0, W - 1, H - 1], outline=GRID)
    return im


def png(im):
    with io.BytesIO() as out:
        im.save(out, "PNG", compress_level=1)
        return out.getvalue()


class Lcd:
    """Keep-alive HTTP/1.1 connection to the daemon."""

    def __init__(self, addr):
        host, port = addr.rsplit(":", 1)
        self.conn = http.client.HTTPConnection(host, int(port), timeout=15)

    def close(self):
        self.conn.close()

    def call(self, method, path, body=None, content_type=None):
        headers = {"Content-Type": content_type} if content_type else {}
        self.conn.request(method, path, body=body, headers=headers)
        resp = self.conn.getresponse()
        data = json.loads(resp.read() or b"null")
        if resp.status not in (200, 202):
            raise RuntimeError(f"{method} {path}: HTTP {resp.status}: {data}")
        return data

    def image(self, x, y, im):
        return self.call("POST", f"/image?x={x}&y={y}&w={im.width}&h={im.height}&wait=1", png(im), "image/png")


def parse_args():
    p = argparse.ArgumentParser(description="Bouncing-ball animation through the lcdd HTTP API.")
    p.add_argument("--daemon", default="127.0.0.1:8523", help="lcdd address (default 127.0.0.1:8523)")
    p.add_argument("--mode", choices=("full", "rect", "refresh"), default="full", help="what is sent per frame")
    p.add_argument("--frames", type=int, default=0, help="number of frames, 0 = until Ctrl-C (default 0)")
    p.add_argument("--radius", type=int, default=20, help="ball radius in pixels (default 20)")
    p.add_argument("--speed", type=int, default=6, help="ball movement per frame in pixels (default 6)")
    return p.parse_args()


def main():
    a = parse_args()
    bg = background()
    font = ImageFont.load_default(size=14)
    r = a.radius
    x, y, dx, dy = W // 3, H // 4, a.speed, a.speed * 3 // 4 or 1
    prev = None
    frames = 0
    total_ms = total_bytes = total_rects = 0.0

    with contextlib.closing(Lcd(a.daemon)) as lcd:
        print(lcd.call("GET", "/status"), file=sys.stderr)
        # start from a known state: the full background, screen on
        lcd.image(0, 0, bg)
        lcd.call("POST", "/power", json.dumps({"on": True}), "application/json")
        tty = sys.stdout.isatty()
        print(f"{'frame':>6} {'rects':>5} {'bytes':>7} {'ms':>8} {'% of full':>9}")
        t_start = time.monotonic()
        try:
            while a.frames == 0 or frames < a.frames:
                frames += 1
                x += dx
                y += dy
                if not r <= x <= W - 1 - r:
                    dx = -dx
                    x = max(r, min(W - 1 - r, x))
                if not r <= y <= H - 1 - r:
                    dy = -dy
                    y = max(r, min(H - 1 - r, y))
                box = (x - r, y - r, x + r, y + r)

                frame = bg.copy()
                d = ImageDraw.Draw(frame)
                d.ellipse(box, fill=BALL)
                d.text((8, 6), f"frame {frames}", fill=TEXT, font=font)

                if a.mode == "rect":
                    # the area the ball leaves and enters; the counter is a second rectangle
                    u = (
                        box
                        if prev is None
                        else (min(box[0], prev[0]), min(box[1], prev[1]), max(box[2], prev[2]), max(box[3], prev[3]))
                    )
                    res = [
                        lcd.image(u[0], u[1], frame.crop((u[0], u[1], u[2] + 1, u[3] + 1))),
                        lcd.image(0, 0, frame.crop((0, 0, 120, 24))),
                    ]
                elif a.mode == "full":
                    res = [lcd.image(0, 0, frame)]
                else:
                    res = [lcd.image(0, 0, frame), lcd.call("POST", "/refresh?wait=1")]
                prev = box

                rects = sum(v["flush"]["rects"] for v in res)
                sent = sum(v["flush"]["bytes"] for v in res)
                ms = sum(v["flush"]["ms"] for v in res)
                total_rects += rects
                total_bytes += sent
                total_ms += ms
                line = f"{frames:6} {rects:5} {sent:7} {ms:8} {100 * sent / FULL_FRAME_BYTES:8.1f}%"
                # on a terminal, overwrite one line (\r, then clear to the end of the line)
                if tty:
                    print(f"\r{line}\x1b[K", end="", flush=True)
                else:
                    print(line)
        except KeyboardInterrupt:
            pass
        wall = time.monotonic() - t_start
        if tty:
            # finish the overwritten line (also after Ctrl-C, which the terminal echoes as ^C)
            print()

    if frames:
        print(
            f"\n{frames} frames in {wall:.1f} s = {frames / wall:.1f} fps (incl. PNG encoding and HTTP)\n"
            f"per frame: {total_rects / frames:.1f} rects, {total_bytes / frames:.0f} B "
            f"({100 * total_bytes / frames / FULL_FRAME_BYTES:.1f} % of a full frame), "
            f"{total_ms / frames:.1f} ms transfer (full frame ~1250 ms)"
        )
    return 0


if __name__ == "__main__":
    sys.exit(main())
