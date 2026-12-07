# /// script
# requires-python = ">=3.10"
# ///
"""Sustained load through the lcdd HTTP API (HW-TESTING §8.14, DESIGN §3.3 item 9).

Fills random rectangles over one keep-alive HTTP/1.1 connection. Every request uses
wait=1, so the next one starts as soon as the previous flush has reached the device,
and the serial link stays busy without gaps from process start or TCP connects.

Colors:
  random   random RRGGBB per rectangle
  issue9   70ec70 and 000000 in turn: RGB565 0x776E is sent as the bytes 6E 77, and 0x6E
           is SET_BRIGHTNESS, the case captured in issue #9

A progress line is printed every --report seconds (time, requests, flushed bytes), so a
fault seen on the display can be matched to a time. Stop with Ctrl-C; a summary is printed.

usage: uv run python -I tools/stress.py [--daemon ADDR:PORT] [--colors random|issue9]
                                        [--duration S] [--report S] [--seed N]
"""

import argparse
import contextlib
import http.client
import json
import random
import sys
import time

W, H = 320, 480


class Lcd:
    """Keep-alive HTTP/1.1 connection to the daemon; reconnects once after an error."""

    def __init__(self, addr):
        host, _, port = addr.rpartition(":")
        self.host, self.port = host, int(port)
        self.conn = None

    def close(self):
        if self.conn is not None:
            self.conn.close()
            self.conn = None

    def request(self, method, path, body=None):
        headers = {"Content-Type": "application/json"} if body is not None else {}
        for attempt in (0, 1):
            if self.conn is None:
                self.conn = http.client.HTTPConnection(self.host, self.port, timeout=30)
            try:
                self.conn.request(method, path, body=body, headers=headers)
                with contextlib.closing(self.conn.getresponse()) as r:
                    data = r.read()
                    return r.status, json.loads(data) if data else None
            except (OSError, http.client.HTTPException):
                # the daemon closes an idle connection after 10 s; retry once on a new one
                self.close()
                if attempt:
                    raise
        raise AssertionError("unreachable")


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--daemon", default="127.0.0.1:8523")
    ap.add_argument("--colors", choices=("random", "issue9"), default="random")
    ap.add_argument("--duration", type=float, default=3600, help="seconds, default 3600")
    ap.add_argument("--report", type=float, default=10, help="seconds between progress lines")
    ap.add_argument("--seed", type=int, default=None, help="random seed, for a repeatable run")
    a = ap.parse_args()

    rng = random.Random(a.seed)
    lcd = Lcd(a.daemon)
    requests = errors = flushed_bytes = 0
    t0 = time.monotonic()
    next_report = a.report

    def line():
        el = time.monotonic() - t0
        rate = requests / el if el > 0 else 0.0
        return (f"{el:8.1f} s  {requests:7d} requests ({rate:5.1f}/s)  "
                f"{flushed_bytes / 1e6:8.2f} MB flushed  {errors} errors")

    try:
        with contextlib.closing(lcd):
            while time.monotonic() - t0 < a.duration:
                w = rng.randint(1, W)
                h = rng.randint(1, H)
                if a.colors == "issue9":
                    color = "70ec70" if requests % 2 == 0 else "000000"
                else:
                    color = f"{rng.getrandbits(24):06x}"
                body = json.dumps({"x": rng.randint(0, W - w), "y": rng.randint(0, H - h),
                                   "w": w, "h": h, "color": color})
                s, r = lcd.request("POST", "/fill", body)
                requests += 1
                if s == 200 and r and r.get("flush"):
                    flushed_bytes += r["flush"]["bytes"]
                else:
                    errors += 1
                if time.monotonic() - t0 >= next_report:
                    print(line(), flush=True)
                    next_report += a.report
    except KeyboardInterrupt:
        pass
    print("done:", line())
    with contextlib.closing(Lcd(a.daemon)) as st:
        _, status = st.request("GET", "/status")
    print("status:", json.dumps({k: status[k] for k in ("connected", "power", "brightness")}),
          json.dumps({k: status["stats"][k] for k in ("flushes", "commands", "bytes", "connects")}))
    return 0 if errors == 0 else 1


if __name__ == "__main__":
    sys.exit(main())
