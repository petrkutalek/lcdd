# /// script
# requires-python = ">=3.10"
# dependencies = []
# ///
"""Stress test for issue #9: random rectangles over the HTTP API with a chosen colour policy.

Modes:
  random   any RGB565 colour (the original stress test)
  safe     only colours whose two bytes are no command code of the device
           (0x45 HELLO, 0x6C SCREEN_OFF, 0x6D SCREEN_ON, 0x6E SET_BRIGHTNESS,
           0x79 SET_ORIENTATION, 0xC5 DISPLAY_BITMAP); power and brightness
           should never change if the hypothesis of issue #9 holds
  trigger  every other rectangle in one RGB565 colour (default 0x106E, read as
           SET_BRIGHTNESS 65 = about 75 % after an odd shift), the others in safe
           colours, so that every rectangle changes pixels and is sent

--duty sets the share of time the link is busy: after each request the script
sleeps so that requests take `duty` of the wall time (1.0 = no pause).

usage: uv run tools/glitch_stress.py --mode safe --duration 3600
"""

import argparse
import contextlib
import http.client
import json
import random
import sys
import time
import urllib.parse

W, H = 320, 480
# command codes of the rev. A protocol (docs/DESIGN.md §3.2) and DISPLAY_BITMAP
COMMAND_BYTES = {0x45, 0x6C, 0x6D, 0x6E, 0x79, 0xC5}


def rgb_hex(v):
    """RRGGBB string that the daemon converts to exactly RGB565 value v."""
    r = (v >> 11) << 3
    g = ((v >> 5) & 0x3F) << 2
    b = (v & 0x1F) << 3
    # same conversion as proto::rgb565 in the daemon
    assert ((r >> 3) << 11) | ((g >> 2) << 5) | (b >> 3) == v
    return f"{r:02x}{g:02x}{b:02x}"


def is_safe(v):
    return (v & 0xFF) not in COMMAND_BYTES and (v >> 8) not in COMMAND_BYTES


def safe_colour(rng):
    while True:
        v = rng.randrange(0x10000)
        if is_safe(v):
            return v


def random_rect(rng):
    w = rng.randint(1, W)
    h = rng.randint(1, H)
    return rng.randint(0, W - w), rng.randint(0, H - h), w, h


def request(conn, method, path, body=None):
    headers = {"Content-Type": "application/json"} if body is not None else {}
    conn.request(method, path, body=body, headers=headers)
    resp = conn.getresponse()
    data = resp.read()
    return resp.status, json.loads(data) if data else None


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--url", default="http://127.0.0.1:8523")
    ap.add_argument("--mode", choices=("random", "safe", "trigger"), default="random")
    ap.add_argument("--colour", default="106e", help="RGB565 value in hex for --mode trigger (default 106e)")
    ap.add_argument("--duty", type=float, default=1.0, help="share of time the link is busy, 0 < duty <= 1")
    ap.add_argument("--duration", type=float, default=0, help="seconds to run (0 = until Ctrl+C)")
    ap.add_argument("--seed", type=int, default=None)
    ap.add_argument("--report", type=float, default=10, help="seconds between summary lines")
    a = ap.parse_args()
    if not 0 < a.duty <= 1:
        ap.error("--duty must be in (0, 1]")
    trigger = int(a.colour, 16)
    if not 0 <= trigger <= 0xFFFF:
        ap.error("--colour must be an RGB565 value 0..ffff")

    url = urllib.parse.urlsplit(a.url)
    rng = random.Random(a.seed)
    start = time.monotonic()
    last_report = start
    n = sent = errors = 0
    busy = 0.0

    print(f"mode={a.mode} duty={a.duty} trigger=0x{trigger:04x} start={time.strftime('%H:%M:%S')}", flush=True)
    with contextlib.closing(http.client.HTTPConnection(url.hostname, url.port or 80, timeout=10)) as conn:
        try:
            while not a.duration or time.monotonic() - start < a.duration:
                if a.mode == "random":
                    v = rng.randrange(0x10000)
                elif a.mode == "safe":
                    v = safe_colour(rng)
                else:
                    v = trigger if n % 2 == 0 else safe_colour(rng)
                x, y, w, h = random_rect(rng)
                body = json.dumps({"x": x, "y": y, "w": w, "h": h, "color": rgb_hex(v)})

                t0 = time.monotonic()
                try:
                    status, r = request(conn, "POST", "/fill", body)
                except (OSError, http.client.HTTPException) as e:
                    # the connection is reopened by the next request
                    conn.close()
                    errors += 1
                    print(f"{time.strftime('%H:%M:%S')} request failed: {e}", flush=True)
                    time.sleep(1)
                    continue
                took = time.monotonic() - t0
                busy += took
                n += 1
                if status == 200 and r and r.get("flush"):
                    sent += r["flush"]["bytes"]
                else:
                    errors += 1
                    print(f"{time.strftime('%H:%M:%S')} HTTP {status}: {r}", flush=True)

                # pause so that the requests take `duty` of the wall time
                if a.duty < 1:
                    time.sleep(took * (1 - a.duty) / a.duty)

                now = time.monotonic()
                if now - last_report >= a.report:
                    elapsed = now - start
                    print(f"{time.strftime('%H:%M:%S')} t={elapsed:7.0f} s requests={n} "
                          f"{sent / elapsed / 1000:6.1f} kB/s busy={busy / elapsed:4.0%} errors={errors}", flush=True)
                    last_report = now
        except KeyboardInterrupt:
            pass

        elapsed = time.monotonic() - start
        print(f"done: {elapsed:.0f} s, {n} requests, {sent} B, {errors} errors", flush=True)
        status, st = request(conn, "GET", "/status")
        print("daemon:", json.dumps({k: st[k] for k in ("connected", "power", "brightness", "stats")}), flush=True)
    return 1 if errors else 0


if __name__ == "__main__":
    sys.exit(main())
