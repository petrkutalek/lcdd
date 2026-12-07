# /// script
# requires-python = ">=3.10"
# ///
"""Sends HELLO and the manufacturer's probe (code 255) and prints what the display answers
(DESIGN §3.4, HW-TESTING §8.15). Stop the daemon first: it holds the port exclusively.

    uv run python -I tools/probe255.py /dev/ttyACM0
"""

import contextlib
import os
import select
import sys
import termios
import time
import tty

HELLO = bytes([0x45] * 6)
PROBE = bytes([0x00, 0x00, 0x00, 0x00, 0x00, 0xFF])
# probe with non-zero coordinates, as it would arrive from misaligned pixel data
PROBE_XY = bytes([0x3F, 0xC0, 0x12, 0x34, 0x56, 0xFF])


@contextlib.contextmanager
def open_port(path):
    fd = os.open(path, os.O_RDWR | os.O_NOCTTY)
    try:
        tty.setraw(fd)
        attrs = termios.tcgetattr(fd)
        # cflag: local line, receiver on, no RTS/CTS flow control
        attrs[2] |= termios.CLOCAL | termios.CREAD
        attrs[2] &= ~termios.CRTSCTS
        attrs[4] = attrs[5] = termios.B115200
        termios.tcsetattr(fd, termios.TCSANOW, attrs)
        termios.tcflush(fd, termios.TCIOFLUSH)
        yield fd
    finally:
        os.close(fd)


def read_until_quiet(fd, t0, first_timeout=1.0, quiet=0.2):
    """Reads until nothing arrives for `quiet` seconds (or nothing at all within `first_timeout`).
    Returns the bytes and the time of the first byte in ms after `t0`."""
    data = bytearray()
    timeout = first_timeout
    first_ms = None
    while True:
        ready, _, _ = select.select([fd], [], [], timeout)
        if not ready:
            return bytes(data), first_ms
        chunk = os.read(fd, 256)
        if not chunk:
            return bytes(data), first_ms
        if first_ms is None:
            first_ms = (time.monotonic() - t0) * 1e3
        data += chunk
        timeout = quiet


def ask(fd, name, cmd):
    termios.tcflush(fd, termios.TCIFLUSH)
    # latency counts from before the write: the reply may arrive before tcdrain() returns
    t0 = time.monotonic()
    os.write(fd, cmd)
    termios.tcdrain(fd)
    reply, first_ms = read_until_quiet(fd, t0)
    latency = f"{first_ms:.1f} ms" if first_ms is not None else "-"
    print(f"{name:9} sent {cmd.hex(' ')}  reply {len(reply)} B [{reply.hex(' ')}]  first byte after {latency}")
    input("  watch the display; Enter for the next step ")


def main():
    if len(sys.argv) != 2:
        sys.exit(f"usage: {sys.argv[0]} /dev/ttyACM0")
    with open_port(sys.argv[1]) as fd:
        # wait as Studio does after open
        time.sleep(0.1)
        ask(fd, "HELLO", HELLO)
        ask(fd, "PROBE", PROBE)
        ask(fd, "PROBE", PROBE)
        ask(fd, "PROBE_XY", PROBE_XY)
        ask(fd, "HELLO", HELLO)


if __name__ == "__main__":
    main()
