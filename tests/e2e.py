# /// script
# requires-python = ">=3.10"
# dependencies = ["pillow"]
# ///
"""End-to-end test of the lcdd daemon against a simulated display on a pseudo-terminal.

The fake display decodes the rev. A protocol, keeps its own framebuffer and records
commands. The test compares that framebuffer with GET /framebuffer, checks command
order (screen off/on around drawing), the HTTP error codes, the HTTP connection limits
(keep-alive, timeouts, body and header sizes, connection count), the MCP bridge lcdd-mcp
(expected next to lcdd), reconnect after a simulated unplug, POST /reset with a
simulated re-enumeration, what the daemon sends when it stops (--on-exit) and the
systemd notifications, including the watchdog keep-alive while the display stops reading.

usage: uv run tests/e2e.py target/release/lcdd
"""

import base64
import contextlib
import http.client
import io
import json
import os
import pty
import select
import signal
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import time

from PIL import Image

W, H = 320, 480
PORT = 18523

# limits of the daemon (src/constants.rs)
MAX_IMAGE_BODY = 2 * 1024 * 1024
MAX_JSON_BODY = 4 * 1024
MAX_HEADER_BYTES = 16 * 1024
HEADER_READ_TIMEOUT = 10
MAX_CONNECTIONS = 32

# commands the daemon sends when it (re)connects, in this order
INIT = ["HELLO", ("MIRROR", 0), ("ORIENTATION", 0, 320, 480), "OFF"]

# command codes that no pixel byte may carry (proto::COMMAND_CODES, issue #9)
COMMAND_CODES = {40, 41, 69, 101, 102, 103, 108, 109, 110, 121, 122, 195, 197}


def safe_high(b):
    """High byte rrrrrggg as sent: red one step down, else one step up (proto::SAFE_HIGH)."""
    if b not in COMMAND_CODES:
        return b
    return b - 8 if b >= 8 and b - 8 not in COMMAND_CODES else b + 8


def safe_low(b):
    """Low byte gggbbbbb as sent: blue -1, +1, -2, +2, green bits kept (proto::SAFE_LOW)."""
    if b not in COMMAND_CODES:
        return b
    blue = b & 0x1F
    for d in (-1, 1, -2, 2):
        c = (b & 0xE0) | (blue + d)
        if 0 <= blue + d <= 31 and c not in COMMAND_CODES:
            return c
    raise ValueError(b)


def on_panel(fb):
    """The pixels the panel receives for the desired framebuffer fb (proto::wire_pixel)."""
    return [(safe_high(v >> 8) << 8) | safe_low(v & 0xFF) for v in fb]


class FakeDisplay:
    """Simulated UsbMonitor 3.5" on the master side of a pty."""

    def __init__(self, link):
        self.link = link
        self.fb = [0] * (W * H)
        self.events = []
        self.errors = []
        # pixel payload bytes equal to a command code; the daemon must send none
        self.code_bytes = 0
        # bitmaps whose last USB packet has 6, 12 or 16 bytes, which the device leaves out
        # (DESIGN §3.3 item 10)
        self.ignored_bitmaps = []
        self.lock = threading.Lock()
        self.master = None
        # RESET: leave and re-enter "USB" (new pty, white screen); False: ignore RESET
        self.reenumerate = True
        # True: read nothing, like firmware that has stopped taking data; writes of the
        # daemon block once the pty buffer is full
        self.frozen = False
        # HELLOs to leave unanswered, and the answer to the others
        self.hello_misses = 0
        self.hello_reply = b"\x01" * 6
        self.plug()

    def plug(self):
        master, slave = pty.openpty()
        name = os.ttyname(slave)
        os.close(slave)
        tmp = self.link + ".new"
        if os.path.lexists(tmp):
            os.unlink(tmp)
        os.symlink(name, tmp)
        os.replace(tmp, self.link)
        self.master = master
        self.thread = threading.Thread(target=self.run, args=(master,), daemon=True)
        self.thread.start()

    def unplug(self):
        # stop the reader first: close() does not interrupt a read() blocked in another thread,
        # and the pty would stay open (no hang-up for the daemon)
        master, self.master = self.master, None
        self.thread.join(timeout=2)
        os.close(master)

    def run(self, master):
        buf = bytearray()
        while self.master == master:
            if self.frozen:
                time.sleep(0.02)
                continue
            if not select.select([master], [], [], 0.05)[0]:
                continue
            try:
                data = os.read(master, 1 << 16)
            except OSError:
                # EIO while no slave is open yet
                time.sleep(0.01)
                continue
            if not data:
                return
            buf += data
            self.parse(buf, master)

    def parse(self, buf, master):
        while len(buf) >= 6:
            head = bytes(buf[:6])
            if head == b"\x45" * 6:
                if self.hello_misses:
                    self.hello_misses -= 1
                else:
                    os.write(master, self.hello_reply)
                self.event("HELLO")
                del buf[:6]
                continue
            x = (head[0] << 2) | (head[1] >> 6)
            y = ((head[1] & 0x3F) << 4) | (head[2] >> 4)
            ex = ((head[2] & 0x0F) << 6) | (head[3] >> 2)
            ey = ((head[3] & 0x03) << 8) | head[4]
            cmd = head[5]
            if cmd == 101:
                self.event("RESET")
                del buf[:6]
                if self.reenumerate:
                    # not from this reader thread: unplug() joins it
                    threading.Thread(target=self.reenumeration, daemon=True).start()
                    return
                continue
            if cmd == 108:
                self.event("OFF")
            elif cmd == 109:
                self.event("ON")
            elif cmd == 110:
                self.event(("BRIGHTNESS", x))
            elif cmd == 122:
                if len(buf) < 16:
                    return
                self.event(("MIRROR", buf[6]))
                del buf[:16]
                continue
            elif cmd == 121:
                if len(buf) < 16:
                    return
                self.event(("ORIENTATION", buf[6] - 100, (buf[7] << 8) | buf[8], (buf[9] << 8) | buf[10]))
                del buf[:16]
                continue
            elif cmd == 197:
                w, h = ex - x + 1, ey - y + 1
                need = 6 + w * h * 2
                if len(buf) < need:
                    return
                px = struct.unpack_from(f"<{w * h}H", buf, 6)
                self.code_bytes += sum(1 for b in buf[6:need] if b in COMMAND_CODES)
                if (need - 6) % 64 in (6, 12, 16):
                    self.ignored_bitmaps.append((x, y, w, h))
                with self.lock:
                    for row in range(h):
                        o = (y + row) * W + x
                        self.fb[o:o + w] = px[row * w:(row + 1) * w]
                self.event(("BITMAP", x, y, w, h))
                del buf[:need]
                continue
            else:
                self.errors.append(f"unknown command {cmd}")
            del buf[:6]

    def reenumeration(self):
        self.unplug()
        time.sleep(0.3)
        with self.lock:
            self.fb = [0xFFFF] * (W * H)
        self.plug()

    def event(self, e):
        with self.lock:
            self.events.append(e)

    def take_events(self, settle=0.3):
        # tcdrain() on a pty returns before this reader has parsed the data: wait until quiet
        last, quiet_since = -1, time.monotonic()
        while time.monotonic() - quiet_since < settle:
            with self.lock:
                n = len(self.events)
            if n != last:
                last, quiet_since = n, time.monotonic()
            time.sleep(0.02)
        with self.lock:
            ev, self.events = self.events, []
        return ev


class Client:
    """One keep-alive HTTP/1.1 connection to the daemon under test, for all requests.

    The daemon closes it after 10 s without a request, after some error responses and
    when a test starts a new daemon; a request that finds it closed is sent once more on
    a new connection. Every request of the API can be repeated without harm."""

    def __init__(self):
        self.conn = http.client.HTTPConnection("127.0.0.1", PORT, timeout=10)

    def close(self):
        self.conn.close()

    def request(self, method, path, body=None, headers=None):
        for attempt in range(2):
            try:
                self.conn.request(method, path, body=body, headers=headers or {})
                r = self.conn.getresponse()
                data = r.read()
                break
            except (http.client.RemoteDisconnected, BrokenPipeError, ConnectionResetError):
                self.conn.close()
                if attempt:
                    raise
            except BaseException:
                # e.g. a timeout or a refused connection: the next request starts afresh
                self.conn.close()
                raise
        ctype = r.getheader("Content-Type", "")
        return r.status, (json.loads(data) if ctype == "application/json" and data else data)


CLIENT = Client()


def request(method, path, body=None, headers=None):
    return CLIENT.request(method, path, body, headers)


def raw_exchange(data, timeout=5):
    """Sends raw bytes on a new connection; returns what arrives until the server closes it."""
    with socket.create_connection(("127.0.0.1", PORT), timeout=timeout) as s:
        try:
            s.sendall(data)
        except OSError:
            # the server may answer and close before the whole request was sent
            pass
        out = b""
        try:
            while chunk := s.recv(65536):
                out += chunk
        except OSError:
            pass
        return out


def status_line(response):
    """Status code of a raw HTTP response, or None."""
    parts = response.split(b"\r\n", 1)[0].split()
    return int(parts[1]) if len(parts) >= 2 and parts[1].isdigit() else None


def post_json(path, obj):
    return request("POST", path, json.dumps(obj), {"Content-Type": "application/json"})


def png(img):
    with io.BytesIO() as out:
        img.save(out, "PNG")
        return out.getvalue()


def jpeg(img):
    with io.BytesIO() as out:
        img.convert("RGB").save(out, "JPEG", quality=90)
        return out.getvalue()


def daemon_fb():
    status, data = request("GET", "/framebuffer")
    assert status == 200, status
    img = Image.open(io.BytesIO(data)).convert("RGB")
    assert img.size == (W, H)
    # PNG holds RGB565 expanded to 8 bits; truncation restores the exact RGB565 value
    d = img.tobytes()
    return [((d[i] >> 3) << 11) | ((d[i + 1] >> 2) << 5) | (d[i + 2] >> 3) for i in range(0, len(d), 3)]


def wait_until(cond, what, timeout=10):
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        if cond():
            return
        time.sleep(0.05)
    raise AssertionError(f"timeout waiting for {what}")


def connected():
    try:
        s, st = request("GET", "/status")
        return s == 200 and st["connected"]
    except OSError:
        return False


def check(name, cond, detail=""):
    print(("PASS " if cond else "FAIL ") + name + (f"  ({detail})" if detail and not cond else ""))
    if not cond:
        check.failed += 1


check.failed = 0


def main():
    binary = sys.argv[1]
    with contextlib.closing(CLIENT), tempfile.TemporaryDirectory() as tmp:
        link = os.path.join(tmp, "lcd")
        fake = FakeDisplay(link)
        log = []
        with subprocess.Popen(
            [binary, "--listen", f"127.0.0.1:{PORT}", "--background", "102030", "--brightness", "40",
             "--initial-power", "first-image", link],
            stderr=subprocess.PIPE,
            text=True,
        ) as proc:
            threading.Thread(target=lambda: log.extend(proc.stderr), daemon=True).start()
            try:
                run_tests(fake, os.path.join(os.path.dirname(binary), "lcdd-mcp"))
                stop_test(fake, proc, log)
            finally:
                if proc.poll() is None:
                    proc.terminate()
                    proc.wait(timeout=5)
                print("--- daemon log ---")
                print("".join(log), end="")
        check("fake display saw no unknown commands", not fake.errors, fake.errors)
        check("no pixel byte equal to a command code", fake.code_bytes == 0, fake.code_bytes)
        check("no bitmap whose last USB packet has 6, 12 or 16 bytes", not fake.ignored_bitmaps, fake.ignored_bitmaps)
        splash_test(binary, os.path.join(tmp, "lcd2"))
        reset_test(binary, os.path.join(tmp, "lcd3"))
        stop_during_flush_test(binary, os.path.join(tmp, "lcd4"))
        stop_keep_test(binary, os.path.join(tmp, "lcd5"))
        stop_disconnected_test(binary, os.path.join(tmp, "lcd6"))
        watchdog_test(binary, os.path.join(tmp, "lcd7"), os.path.join(tmp, "notify"), os.path.join(tmp, "stalled"))
        hello_test(binary, os.path.join(tmp, "lcd8"))
        cli_test(binary, tmp)
    print(f"{check.failed} failure(s)")
    return 1 if check.failed else 0


def tool_call(send, name, args, rid=10):
    return send({"jsonrpc": "2.0", "id": rid, "method": "tools/call", "params": {"name": name, "arguments": args}})


def mcp_checks(prefix, send, fake, level):
    """MCP tool checks; `send` returns the JSON-RPC response."""
    params = {"protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": {"name": "e2e", "version": "1"}}
    r = send({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": params})
    check(f"{prefix}: initialize", r["result"]["protocolVersion"] == "2025-06-18"
          and "tools" in r["result"]["capabilities"], r)
    tools = {t["name"] for t in send({"jsonrpc": "2.0", "id": 2, "method": "tools/list"})["result"]["tools"]}
    check(f"{prefix}: tools/list", tools == {"get_status", "get_screenshot", "set_power", "set_brightness",
                                             "draw_image", "fill_rect", "refresh"}, tools)
    fake.take_events()
    img = Image.new("RGB", (16, 8), (0, 200, level))
    r = tool_call(send, "draw_image", {"x": 200, "y": 10, "w": 16, "h": 8,
                                       "data": base64.b64encode(png(img)).decode()})
    res = json.loads(r["result"]["content"][0]["text"])
    check(f"{prefix}: draw_image flushed", not r["result"].get("isError") and res["flushed"], r)
    check(f"{prefix}: draw_image reached the device", ("BITMAP", 200, 10, 16, 8) in fake.take_events())
    check(f"{prefix}: framebuffers equal after draw_image", fake.fb == on_panel(daemon_fb()))
    r = tool_call(send, "draw_image", {"x": 0, "y": 0, "w": 4, "h": 4, "data": base64.b64encode(png(img)).decode()})
    check(f"{prefix}: size mismatch is a tool error", r["result"].get("isError") is True, r)
    r = tool_call(send, "fill_rect", {"x": 319, "y": 0, "w": 2, "h": 2, "color": "ffffff"})
    check(f"{prefix}: out of bounds is a tool error", r["result"].get("isError") is True, r)
    r = tool_call(send, "fill_rect", {"x": 0, "y": 470, "w": 320, "h": 10, "color": "ffff00"})
    check(f"{prefix}: fill_rect", not r["result"].get("isError"), r)
    r = tool_call(send, "set_brightness", {"level": level})
    check(f"{prefix}: set_brightness", json.loads(r["result"]["content"][0]["text"])["brightness"] == level, r)
    check(f"{prefix}: brightness command sent", ("BRIGHTNESS", 255 * (100 - level) // 100) in fake.take_events())
    r = tool_call(send, "get_screenshot", {})
    shot = r["result"]["content"][0]
    img = Image.open(io.BytesIO(base64.b64decode(shot["data"])))
    check(f"{prefix}: get_screenshot", shot["type"] == "image" and shot["mimeType"] == "image/png"
          and img.size == (W, H), shot.get("type"))
    r = send({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "draw_text"}})
    check(f"{prefix}: unknown tool -> -32602", r["error"]["code"] == -32602, r)
    r = send({"jsonrpc": "2.0", "id": 4, "method": "prompts/list"})
    check(f"{prefix}: unknown method -> -32601", r["error"]["code"] == -32601, r)


def mcp_tests(fake, mcp_binary):
    s, _ = request("POST", "/mcp", "{}", {"Content-Type": "application/json"})
    check("daemon has no /mcp endpoint (404)", s == 404, s)

    with subprocess.Popen([mcp_binary, "--daemon", f"127.0.0.1:{PORT}"], stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE) as p:
        def stdio_send(msg):
            p.stdin.write(json.dumps(msg).encode() + b"\n")
            p.stdin.flush()
            line = p.stdout.readline()
            assert line.endswith(b"\n"), line
            return json.loads(line)

        mcp_checks("mcp stdio", stdio_send, fake, 70)
        # a notification gets no answer: the next line belongs to the following request
        p.stdin.write(b'{"jsonrpc":"2.0","method":"notifications/initialized"}\n')
        r = stdio_send({"jsonrpc": "2.0", "id": 99, "method": "ping"})
        check("mcp stdio: notification not answered", r == {"jsonrpc": "2.0", "id": 99, "result": {}}, r)
        p.stdin.close()
        check("mcp stdio: exits on EOF", p.wait(timeout=5) == 0)
        err = p.stderr.read().decode()
        check("mcp stdio: logs only on stderr", "forwarding" in err, err)


def cli_test(binary, tmp):
    """Options that do not exist end the program with exit code 2."""
    r = subprocess.run([binary, "--max-body", "4096", "/dev/null"], capture_output=True, text=True, timeout=5)
    check("cli: unknown option -> exit code 2", r.returncode == 2 and "unknown option" in r.stderr, r.stderr)
    # systemd would wait for READY=1 in vain: an unusable NOTIFY_SOCKET is an error
    r = subprocess.run([binary, "--listen", f"127.0.0.1:{PORT}", "/nonexistent/lcdd-test"], capture_output=True,
                       text=True, timeout=5, env=dict(os.environ, NOTIFY_SOCKET="vsock:2:1"))
    check("cli: unusable NOTIFY_SOCKET -> exit code 1", r.returncode == 1 and "NOTIFY_SOCKET" in r.stderr, r.stderr)
    # usb-reset needs a real USB device; anything else is refused before sysfs is written
    r = subprocess.run([binary, "usb-reset", "/dev/null"], capture_output=True, text=True, timeout=5)
    check("cli: usb-reset of a non-USB device -> exit code 1", r.returncode == 1
          and "usb-reset: /dev/null:" in r.stderr and "not a USB serial device" in r.stderr, r.stderr)
    r = subprocess.run([binary, "usb-reset", "/nonexistent/lcdd-test"], capture_output=True, text=True, timeout=5)
    check("cli: usb-reset of a missing device -> exit code 1", r.returncode == 1, r.stderr)
    r = subprocess.run([binary, "usb-reset", "--method", "power", "/dev/null"], capture_output=True, text=True,
                       timeout=5)
    check("cli: usb-reset --method power -> exit code 2", r.returncode == 2 and "--method" in r.stderr, r.stderr)
    # usb-reset --stall-file: no file, nothing to do; a file is removed before the reset
    stall = os.path.join(tmp, "cli-stalled")
    r = subprocess.run([binary, "usb-reset", "--stall-file", stall], capture_output=True, text=True, timeout=5)
    check("cli: usb-reset without a stall file -> exit code 0", r.returncode == 0
          and "nothing to do" in r.stderr, r.stderr)
    with open(stall, "w") as f:
        f.write("/dev/null\n")
    r = subprocess.run([binary, "usb-reset", "--stall-file", stall], capture_output=True, text=True, timeout=5)
    check("cli: usb-reset of the device in a stall file: file removed, non-USB refused", r.returncode == 1
          and not os.path.exists(stall) and "not a USB serial device" in r.stderr, r.stderr)
    with open(stall, "w") as f:
        f.write("dev/null\n")
    r = subprocess.run([binary, "usb-reset", "--stall-file", stall], capture_output=True, text=True, timeout=5)
    check("cli: usb-reset of an invalid stall file -> exit code 1, removed", r.returncode == 1
          and not os.path.exists(stall) and "invalid stall file" in r.stderr, r.stderr)
    r = subprocess.run([binary, "usb-reset", "--stall-file", stall, "/dev/null"], capture_output=True, text=True,
                       timeout=5)
    check("cli: usb-reset with a device and --stall-file -> exit code 2", r.returncode == 2, r.stderr)
    r = subprocess.run([binary, "--stall-file", "/nonexistent/lcdd/stalled", "/dev/null"], capture_output=True,
                       text=True, timeout=5)
    check("cli: --stall-file in a missing directory -> exit code 1", r.returncode == 1
          and "does not exist" in r.stderr, r.stderr)


class NotifyListener:
    """The service manager's side of sd_notify: a datagram socket that records messages."""

    def __init__(self, path):
        self.sock = socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM)
        self.sock.bind(path)
        self.sock.settimeout(0.1)
        self.messages = []
        self.lock = threading.Lock()
        self.running = True
        self.thread = threading.Thread(target=self.run, daemon=True)
        self.thread.start()

    def run(self):
        while self.running:
            try:
                data = self.sock.recv(4096)
            except TimeoutError:
                continue
            except OSError:
                return
            with self.lock:
                self.messages.append((time.monotonic(), data.decode()))

    def close(self):
        self.running = False
        self.thread.join(timeout=2)
        self.sock.close()

    def since(self, t0, prefix=""):
        with self.lock:
            return [(t, m) for t, m in self.messages if t >= t0 and m.startswith(prefix)]

    def last_status(self):
        with self.lock:
            st = [m for _, m in self.messages if m.startswith("STATUS=")]
        return st[-1] if st else None


def watchdog_test(binary, link, notify_path, stall_path):
    """Type=notify: READY=1, STATUS=, WATCHDOG=1 while the worker makes progress; a display
    that stops reading stalls the worker, which stops the keep-alives until it resumes. The
    stall file exists while the worker is stalled."""
    fake = FakeDisplay(link)
    listener = NotifyListener(notify_path)
    log = []
    env = dict(os.environ, NOTIFY_SOCKET=notify_path, WATCHDOG_USEC="2000000")
    env.pop("WATCHDOG_PID", None)
    # left from an earlier run: the daemon removes it at start
    with open(stall_path, "w") as f:
        f.write("stale\n")
    with contextlib.closing(listener), subprocess.Popen(
        [binary, "--listen", f"127.0.0.1:{PORT}", "--initial-power", "on", "--stall-file", stall_path, link],
        stderr=subprocess.PIPE, text=True, env=env,
    ) as proc:
        threading.Thread(target=lambda: log.extend(proc.stderr), daemon=True).start()
        try:
            wait_until(connected, "daemon connected")
            wait_until(lambda: "ON" in fake.events, "screen on")
            check("notify: READY=1", listener.since(0, "READY=1") != [], listener.messages[:3])
            wait_until(lambda: listener.last_status() == "STATUS=connected (USBMONITOR_3_5)", "STATUS connected")
            t0 = time.monotonic()
            time.sleep(2)
            pings = [t for t, _ in listener.since(t0, "WATCHDOG=1")]
            gaps = [b - a for a, b in zip([t0, *pings], pings)]
            check("notify: WATCHDOG=1 at least four times per interval", len(pings) >= 3 and max(gaps) < 1,
                  (len(pings), [round(g, 2) for g in gaps]))
            st = request("GET", "/status")[1]
            check("status: worker idle, not stalled", st["worker"]["phase"] == "idle"
                  and not st["worker"]["stalled"] and st["worker"]["last_progress_ms"] < 1500, st["worker"])
            check("stall file: stale file removed at start", not os.path.exists(stall_path))

            # the display stops reading: a full frame fills the pty buffer and write() blocks
            fake.frozen = True
            fake.take_events()
            s, _ = request("POST", "/refresh?wait=0")
            t_freeze = time.monotonic()
            wait_until(lambda: request("GET", "/status")[1]["worker"]["stalled"], "stall reported", timeout=15)
            took = time.monotonic() - t_freeze
            st = request("GET", "/status")[1]
            check("stall: reported after about 10 s, status still answers", s == 202 and 9.5 <= took < 13
                  and st["connected"] and st["worker"]["phase"] in ("write", "drain"), (s, round(took, 1), st))
            t1 = time.monotonic()
            time.sleep(2)
            check("stall: no WATCHDOG=1 while stalled", listener.since(t1, "WATCHDOG=1") == [],
                  len(listener.since(t1, "WATCHDOG=1")))
            check("stall: STATUS names the stall", (listener.last_status() or "").startswith(
                "STATUS=serial worker stalled in phase "), listener.last_status())
            check("stall: logged once", "".join(log).count("serial worker stalled") == 1, "".join(log)[-400:])
            wait_until(lambda: os.path.exists(stall_path), "stall file created", timeout=2)
            with open(stall_path, "rb") as f:
                content = f.read()
            check("stall file: holds the absolute device path", content == os.path.abspath(link).encode() + b"\n",
                  content)
            check("stall file: no temporary file left", os.listdir(os.path.dirname(stall_path)).count(
                os.path.basename(stall_path) + ".tmp") == 0)

            # the display reads again: the frame completes, the keep-alives resume
            fake.frozen = False
            wait_until(lambda: not request("GET", "/status")[1]["worker"]["stalled"], "stall ended")
            t2 = time.monotonic()
            wait_until(lambda: listener.since(t2, "WATCHDOG=1"), "keep-alive resumed", timeout=3)
            check("stall ended: keep-alive, STATUS and log", listener.last_status()
                  == "STATUS=connected (USBMONITOR_3_5)" and "serial worker resumed" in "".join(log),
                  (listener.last_status(), "".join(log)[-200:]))
            check("stall ended: the full frame arrived", ("BITMAP", 0, 0, 320, 480) in fake.take_events())
            wait_until(lambda: not os.path.exists(stall_path), "stall file removed", timeout=2)

            t3 = time.monotonic()
            proc.send_signal(signal.SIGTERM)
            code = proc.wait(timeout=5)
            time.sleep(0.2)
            check("notify: STOPPING=1, exit code 0", code == 0 and listener.since(t3, "STOPPING=1") != [], code)
        finally:
            fake.frozen = False
            if proc.poll() is None:
                proc.kill()
                proc.wait()


def splash_test(binary, link):
    """--initial-power splash: the splash is drawn while off, then the screen turns on."""
    fake = FakeDisplay(link)
    with subprocess.Popen([binary, "--listen", f"127.0.0.1:{PORT}", "--initial-power", "splash", link],
                          stderr=subprocess.DEVNULL) as proc:
        try:
            wait_until(connected, "splash daemon connected")
            wait_until(lambda: "ON" in fake.events, "screen on with splash")
            ev = fake.take_events()
            check("splash: init, full frame, ON, brightness", ev[:4] == INIT
                  and ("BITMAP", 0, 0, 320, 480) in ev and ev[-2] == "ON" and ev[-1][0] == "BRIGHTNESS", ev)
            fb = daemon_fb()
            check("splash: framebuffers equal", fake.fb == on_panel(fb))
            check("splash: some pixels needed a change", on_panel(fb) != fb)
            check("splash: no pixel byte equal to a command code", fake.code_bytes == 0, fake.code_bytes)
            check("splash: not a plain background", len(set(fb)) > 8, len(set(fb)))
            check("splash: status power on", request("GET", "/status")[1]["power"] == "on")
        finally:
            proc.terminate()
            proc.wait(timeout=5)


def stop_test(fake, proc, log):
    """Default --on-exit off: SIGTERM switches the screen off, then the daemon exits with 0."""
    fake.take_events()
    check("stop: screen is on before SIGTERM", request("GET", "/status")[1]["power"] == "on")
    proc.send_signal(signal.SIGTERM)
    code = proc.wait(timeout=5)
    check("stop: exit code 0 after SIGTERM", code == 0, code)
    ev = fake.take_events()
    check("stop: only SCREEN_OFF sent", ev == ["OFF"], ev)
    time.sleep(0.1)
    text = "".join(log)
    check("stop: logged", "SIGTERM received; stopping" in text and "screen switched off" in text, text[-300:])


def hello_test(binary, link):
    """INIT sends HELLO again while it gets no reply, at most three times; any reply ends it."""
    fake = FakeDisplay(link)
    fake.hello_misses = 1
    log = []
    with subprocess.Popen([binary, "--listen", f"127.0.0.1:{PORT}", "--initial-power", "on", link],
                          stderr=subprocess.PIPE, text=True) as proc:
        threading.Thread(target=lambda: log.extend(proc.stderr), daemon=True).start()
        try:
            def reconnect(misses, reply=b"\x01" * 6):
                fake.unplug()
                wait_until(lambda: not request("GET", "/status")[1]["connected"], "disconnect detected")
                fake.hello_misses, fake.hello_reply = misses, reply
                fake.plug()
                wait_until(connected, "reconnect")
                wait_until(lambda: "ON" in fake.events, "screen on")
                return fake.take_events(), request("GET", "/status")[1]

            # one HELLO left unanswered, as seen on the module
            wait_until(connected, "daemon connected")
            wait_until(lambda: "ON" in fake.events, "screen on")
            ev = fake.take_events()
            st = request("GET", "/status")[1]
            check("hello: answered at the second attempt", ev[:5] == ["HELLO", *INIT]
                  and st["sub_revision"] == "USBMONITOR_3_5" and st["stats"]["hello_unanswered"] == 1, (ev[:5], st))
            check("hello: second attempt logged", "HELLO answered at attempt 2 of 3" in "".join(log), "".join(log))

            # no reply at all: three attempts, then INIT goes on
            ev, st = reconnect(3)
            check("hello: three attempts without a reply, then INIT", ev[:6] == ["HELLO", "HELLO", *INIT]
                  and st["sub_revision"] is None and st["stats"]["hello_unanswered"] == 4, (ev[:6], st))
            check("hello: missing reply logged", "no reply to HELLO after 3 attempts" in "".join(log), "".join(log))

            # an unexpected reply is not retried and is logged in hex
            ev, st = reconnect(0, b"\x02\x03")
            check("hello: unexpected reply, one attempt", ev[:4] == INIT and st["sub_revision"] is None
                  and st["stats"]["hello_unanswered"] == 4, (ev[:4], st))
            check("hello: unexpected reply logged in hex", "unexpected HELLO reply (2 B: 02 03)" in "".join(log),
                  "".join(log))
            check("hello: no unknown commands", not fake.errors, fake.errors)
        finally:
            proc.terminate()
            proc.wait(timeout=5)


def daemon_on(binary, link, *extra):
    return subprocess.Popen([binary, "--listen", f"127.0.0.1:{PORT}", "--initial-power", "on", *extra, link],
                            stderr=subprocess.DEVNULL)


def stop_during_flush_test(binary, link):
    """A flush in progress is completed before SCREEN_OFF; nothing follows it."""
    fake = FakeDisplay(link)
    with daemon_on(binary, link) as proc:
        try:
            wait_until(connected, "daemon connected")
            wait_until(lambda: "ON" in fake.events, "screen on")
            fake.take_events()
            s, _ = request("POST", "/refresh?wait=0")
            proc.send_signal(signal.SIGTERM)
            code = proc.wait(timeout=5)
            ev = fake.take_events()
            check("stop during flush: refresh accepted", s == 202, s)
            check("stop during flush: full frame completed, then SCREEN_OFF", code == 0
                  and ev in (["OFF"], [("BITMAP", 0, 0, 320, 480), "OFF"]), (code, ev))
            check("stop during flush: no unknown commands", not fake.errors, fake.errors)
        finally:
            if proc.poll() is None:
                proc.kill()
                proc.wait()


def stop_keep_test(binary, link):
    """--on-exit keep: SIGINT ends the daemon without sending anything."""
    fake = FakeDisplay(link)
    with daemon_on(binary, link, "--on-exit", "keep") as proc:
        try:
            wait_until(connected, "daemon connected")
            wait_until(lambda: "ON" in fake.events, "screen on")
            fake.take_events()
            proc.send_signal(signal.SIGINT)
            code = proc.wait(timeout=5)
            ev = fake.take_events()
            check("on-exit keep: exit code 0 after SIGINT, nothing sent", code == 0 and ev == [], (code, ev))
        finally:
            if proc.poll() is None:
                proc.kill()
                proc.wait()


def stop_disconnected_test(binary, link):
    """Without the device, SIGTERM ends the daemon at once."""
    fake = FakeDisplay(link)
    with daemon_on(binary, link) as proc:
        try:
            wait_until(connected, "daemon connected")
            fake.unplug()
            wait_until(lambda: not request("GET", "/status")[1]["connected"], "disconnect detected")
            t0 = time.monotonic()
            proc.send_signal(signal.SIGTERM)
            code = proc.wait(timeout=5)
            took = time.monotonic() - t0
            check("stop while disconnected: exit code 0 within 1 s", code == 0 and took < 1, (code, round(took, 2)))
        finally:
            if proc.poll() is None:
                proc.kill()
                proc.wait()


def reset_test(binary, link):
    """POST /reset: RESET, re-enumeration, INIT, full redraw with the current state."""
    fake = FakeDisplay(link)
    with subprocess.Popen([binary, "--listen", f"127.0.0.1:{PORT}", "--initial-power", "on", "--brightness", "40",
                           link], stderr=subprocess.DEVNULL) as proc:
        try:
            wait_until(connected, "reset daemon connected")
            wait_until(lambda: "ON" in fake.events, "screen on")
            post_json("/fill", {"x": 5, "y": 5, "w": 30, "h": 30, "color": "ff00ff"})
            post_json("/power", {"on": False})
            fake.take_events()

            s, r = request("POST", "/reset")
            ev = fake.take_events()
            check("reset: 200 after the redraw", s == 200 and r["flushed"]
                  and r["flush"]["bytes"] == 6 + W * H * 2, (s, r))
            check("reset: RESET, then INIT and the full frame; screen stays off",
                  ev == ["RESET", *INIT, ("BITMAP", 0, 0, 320, 480)], ev)
            check("reset: framebuffers equal", fake.fb == on_panel(daemon_fb()))
            st = request("GET", "/status")[1]
            check("reset: stats", st["stats"]["resets"] == 1 and st["stats"]["connects"] == 2
                  and st["power"] == "off", st)

            post_json("/power", {"on": True})
            fake.take_events()
            s, r = request("POST", "/reset?wait=0")
            check("reset wait=0 -> 202", s == 202 and not r["flushed"], (s, r))
            wait_until(lambda: "BRIGHTNESS" in [e[0] for e in fake.events if isinstance(e, tuple)], "redraw")
            ev = fake.take_events()
            check("reset: screen on again with the brightness", ev[:1] == ["RESET"] and ev[-3:] ==
                  [("BITMAP", 0, 0, 320, 480), "ON", ("BRIGHTNESS", 153)], ev)

            # a device that stays on USB is reopened after the hang-up timeout (5 s)
            fake.reenumerate = False
            t0 = time.monotonic()
            s, r = request("POST", "/reset")
            took = time.monotonic() - t0
            ev = fake.take_events()
            check("reset without re-enumeration: reopened after ~5 s", s == 200 and 5 <= took < 9
                  and ev[:5] == ["RESET", *INIT], (s, round(took, 1), ev[:5]))
            fake.reenumerate = True

            # while disconnected nothing is sent; the reconnect initializes the device anyway
            fake.unplug()
            wait_until(lambda: not request("GET", "/status")[1]["connected"], "disconnect detected")
            s, _ = request("POST", "/reset?wait=0")
            fake.plug()
            wait_until(connected, "reconnect")
            wait_until(lambda: "ON" in fake.events, "screen on after reconnect")
            ev = fake.take_events()
            st = request("GET", "/status")[1]
            check("reset while disconnected: no RESET sent", s == 202 and "RESET" not in ev
                  and st["stats"]["resets"] == 3, (s, ev[:4], st["stats"]))
            check("reset: no unknown commands", not fake.errors, fake.errors)
        finally:
            proc.terminate()
            proc.wait(timeout=5)


def http_limit_tests():
    head = b"Host: 127.0.0.1\r\nContent-Type: image/png\r\n"

    # bodies are refused by their announced length, before anything is buffered
    r = raw_exchange(b"POST /image?x=0&y=0&w=1&h=1 HTTP/1.1\r\n" + head
                     + f"Content-Length: {MAX_IMAGE_BODY + 1}\r\n\r\n".encode() + b"\0" * 4096)
    check("image body too large -> 413", status_line(r) == 413, r[:80])
    r = raw_exchange(b"POST /image?x=0&y=0&w=1&h=1 HTTP/1.1\r\n" + head
                     + b"Content-Length: 1000000000000000\r\n\r\nabc")
    check("huge Content-Length -> 413", status_line(r) == 413, r[:80])
    check("daemon alive after huge Content-Length", request("GET", "/status")[0] == 200)

    # request heads
    r = raw_exchange(b"GET /status HTTP/1.1\r\nHost: 127.0.0.1\r\nX-Pad: " + b"a" * MAX_HEADER_BYTES + b"\r\n\r\n")
    check("request head too large -> 431", status_line(r) == 431, r[:80])

    # keep-alive: several requests on one connection, also pipelined
    with contextlib.closing(http.client.HTTPConnection("127.0.0.1", PORT, timeout=10)) as c:
        statuses, socks = [], set()
        for _ in range(3):
            c.request("GET", "/status")
            r = c.getresponse()
            r.read()
            statuses.append(r.status)
            socks.add(id(c.sock))
        check("keep-alive: three requests on one connection", statuses == [200] * 3 and len(socks) == 1,
              (statuses, len(socks)))
    r = raw_exchange(b"GET /status HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n"
                     b"GET /nope HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
    check("pipelining: answers in order", r.count(b"HTTP/1.1 ") == 2
          and r.index(b"200 OK") < r.index(b"404 Not Found"), r[:120])

    # connection limit: idle connections beyond the limit are closed at once; the test's
    # own connection would take one of the slots
    CLIENT.close()
    with contextlib.ExitStack() as idle:
        for _ in range(MAX_CONNECTIONS):
            idle.enter_context(socket.create_connection(("127.0.0.1", PORT), timeout=3))
        time.sleep(0.3)
        with socket.create_connection(("127.0.0.1", PORT), timeout=3) as extra:
            try:
                extra.sendall(b"GET /status HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
                got = extra.recv(100)
            except OSError:
                got = b""
        check(f"connection {MAX_CONNECTIONS + 1} is closed without an answer", got == b"", got)
    wait_until(lambda: request("GET", "/status")[0] == 200, "connections accepted again")
    check("connections accepted again after the others closed", True)

    # header timeout: closes a connection with an incomplete head and an idle keep-alive connection
    with (
        socket.create_connection(("127.0.0.1", PORT), timeout=HEADER_READ_TIMEOUT + 5) as partial,
        socket.create_connection(("127.0.0.1", PORT), timeout=HEADER_READ_TIMEOUT + 5) as kept,
    ):
        partial.sendall(b"GET /status HTTP/1.1\r\n")
        kept.sendall(b"GET /status HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
        t0 = time.monotonic()
        first = kept.recv(65536)
        check("idle test: first answer", status_line(first) == 200, first[:40])
        closed = [s.recv(100) == b"" for s in (partial, kept)]
        took = time.monotonic() - t0
        check("incomplete head and idle connection closed after the header timeout", all(closed)
              and HEADER_READ_TIMEOUT - 1 <= took <= HEADER_READ_TIMEOUT + 3, (closed, round(took, 1)))


def run_tests(fake, mcp_binary):
    wait_until(connected, "daemon connected")
    wait_until(lambda: request("GET", "/status")[1]["stats"]["flushes"] >= 1, "first flush")

    # start: INIT, full background frame; no brightness, screen stays off
    ev = fake.take_events()
    check("init sequence", ev[:4] == INIT, ev[:4])
    check("no brightness while off", not any(isinstance(e, tuple) and e[0] == "BRIGHTNESS" for e in ev), ev)
    check("full background frame drawn", ("BITMAP", 0, 0, 320, 480) in ev, ev)
    check("screen stays off until first image", "ON" not in ev, ev)
    s, st = request("GET", "/status")
    check("status power off-until-image", st["power"] == "off-until-image", st)
    check("framebuffers equal after start", fake.fb == on_panel(daemon_fb()))

    # first image (with alpha): drawn while off, then screen on
    img = Image.new("RGBA", (40, 30))
    for yy in range(30):
        for xx in range(40):
            img.putpixel((xx, yy), (xx * 6, yy * 8, 200, 255 if xx < 20 else 120))
    s, r = request("POST", "/image?x=10&y=20&w=40&h=30", png(img), {"Content-Type": "image/png"})
    check("first image 200 flushed", s == 200 and r["flushed"], (s, r))
    check("flush ms is an integer", type(r["flush"]["ms"]) is int and r["flush"]["ms"] >= 0, r)
    check("last_flush ms is an integer", type(request("GET", "/status")[1]["stats"]["last_flush"]["ms"]) is int)
    ev = fake.take_events()
    check("bitmap, then ON, then brightness 40 %", ev[-2:] == ["ON", ("BRIGHTNESS", 153)]
          and any(e[0] == "BITMAP" for e in ev[:-2] if isinstance(e, tuple)), ev)
    check("only the changed area sent", ("BITMAP", 10, 20, 40, 30) in ev, ev)
    check("framebuffers equal after alpha image", fake.fb == on_panel(daemon_fb()))
    check("status power on", request("GET", "/status")[1]["power"] == "on")

    # the opaque version of the image: the first post changes only the translucent half,
    # the second one changes nothing
    s, r = request("POST", "/image?x=10&y=20&w=40&h=30", png(img.convert("RGB")), {"Content-Type": "image/png"})
    s, r = request("POST", "/image?x=10&y=20&w=40&h=30", png(img.convert("RGB")), {"Content-Type": "image/png"})
    check("unchanged image sends nothing", s == 200 and r["flush"]["rects"] == 0 and r["flush"]["bytes"] == 0, r)

    # two distant changes in one flush -> two rectangles
    request("POST", "/fill?wait=0", json.dumps({"x": 0, "y": 300, "w": 10, "h": 10, "color": "ff0000"}),
            {"Content-Type": "application/json"})
    s, r = request("POST", "/fill", json.dumps({"x": 300, "y": 300, "w": 10, "h": 10, "color": "00ff00"}),
                   {"Content-Type": "application/json"})
    check("fill 200", s == 200, (s, r))
    check("framebuffers equal after fill", fake.fb == on_panel(daemon_fb()))
    fake.take_events()

    # the device leaves out a last USB packet of 6, 12 or 16 bytes (DESIGN §3.3 item 10), e.g. all
    # of 3, 6 and 8 pixels or the end of 35 pixels: the daemon sends a slightly larger rectangle
    for x, w, h in ((20, 1, 6), (40, 3, 1), (60, 2, 4), (316, 1, 3), (100, 35, 1)):
        s, r = post_json("/fill", {"x": x, "y": 400, "w": w, "h": h, "color": "ff5e3a"})
        ev = [e for e in fake.take_events() if isinstance(e, tuple) and e[0] == "BITMAP"]
        sent = [e for e in ev if (2 * e[3] * e[4]) % 64 not in (6, 12, 16)]
        check(f"fill {w}x{h} sent as a drawable rectangle", s == 200 and len(sent) == 1 and len(ev) == 1
              and sent[0][1] <= x and sent[0][1] + sent[0][3] >= x + w, (s, ev))
    check("framebuffers equal after small fills", fake.fb == on_panel(daemon_fb()))

    # 8x161 px = 2576 payload bytes, last packet 16 bytes: sent as 8x162 (2592 bytes)
    s, r = post_json("/fill", {"x": 200, "y": 150, "w": 8, "h": 161, "color": "00ff00"})
    check("fill 8x161 sent as 8x162", s == 200 and r["flush"]["bytes"] == 6 + 2592, (s, r))
    check("framebuffers equal after fill 8x161", fake.fb == on_panel(daemon_fb()))
    fake.take_events()

    # JPEG
    s, r = request("POST", "/image?x=100&y=100&w=64&h=48", jpeg(Image.new("RGB", (64, 48), (250, 100, 0))),
                   {"Content-Type": "image/jpeg"})
    check("jpeg 200", s == 200 and r["flushed"], (s, r))
    check("framebuffers equal after jpeg", fake.fb == on_panel(daemon_fb()))

    # color 0x776E: bytes 6E 77, i.e. SET_BRIGHTNESS after a one-byte shift (issue #9)
    s, r = request("POST", "/fill", json.dumps({"x": 0, "y": 200, "w": 8, "h": 8, "color": "70ec70"}),
                   {"Content-Type": "application/json"})
    i = 200 * W
    check("command-code color: stored exactly", s == 200 and daemon_fb()[i] == 0x776E, (s, r))
    check("command-code color: sent with blue one step up", fake.fb[i] == 0x776F, hex(fake.fb[i]))

    # wait=0
    s, r = request("POST", "/image?x=0&y=0&w=1&h=1&wait=0", png(Image.new("RGB", (1, 1), (1, 2, 3))),
                   {"Content-Type": "image/png"})
    check("wait=0 -> 202", s == 202 and not r["flushed"], (s, r))

    # power and brightness
    fake.take_events()
    s, st = post_json("/power", {"on": False})
    check("power off: only SCREEN_OFF", s == 200 and st["power"] == "off" and fake.take_events() == ["OFF"], (s, st))
    s, st = post_json("/brightness", {"level": 20})
    ev = fake.take_events()
    check("brightness while off: stored, nothing sent", s == 200 and st["brightness"] == 20 and ev == [], (s, st, ev))
    s, st = post_json("/power", {"on": True})
    ev = fake.take_events()
    check("power on: ON, then the stored brightness", s == 200 and st["power"] == "on"
          and ev == ["ON", ("BRIGHTNESS", 204)], (s, st, ev))
    s, st = post_json("/brightness", {"level": 30})
    check("brightness 30 % -> 178", s == 200 and ("BRIGHTNESS", 178) in fake.take_events(), (s, st))

    # error codes
    tiny = png(Image.new("RGB", (2, 2)))
    pngh = {"Content-Type": "image/png"}
    cases = [
        ("out of bounds", request("POST", "/image?x=319&y=0&w=2&h=2", tiny, pngh)[0], 400),
        ("missing param", request("POST", "/image?x=0&y=0&w=2", tiny, pngh)[0], 400),
        ("unknown param", request("POST", "/image?x=0&y=0&w=2&h=2&q=1", tiny, pngh)[0], 400),
        ("size mismatch", request("POST", "/image?x=0&y=0&w=3&h=3", tiny, pngh)[0], 422),
        ("corrupt png", request("POST", "/image?x=0&y=0&w=2&h=2", b"\x89PNG\r\n\x1a\ngarbage", pngh)[0], 422),
        ("not an image", request("POST", "/image?x=0&y=0&w=2&h=2", b"hello", pngh)[0], 415),
        ("gif body", request("POST", "/image?x=0&y=0&w=2&h=2", b"GIF89a.....", pngh)[0], 415),
        ("wrong content type", request("POST", "/image?x=0&y=0&w=2&h=2", tiny, {"Content-Type": "text/plain"})[0], 415),
        ("json without content type",
         request("POST", "/power", '{"on": true}', {"Content-Type": "text/plain"})[0], 415),
        ("bad json", post_json("/power", {"on": 1})[0], 400),
        ("unknown json field", post_json("/power", {"on": True, "x": 1})[0], 400),
        ("brightness > 100", post_json("/brightness", {"level": 101})[0], 400),
        ("origin header", request("GET", "/status", headers={"Origin": "http://evil.example"})[0], 403),
        ("foreign host", request("GET", "/status", headers={"Host": "evil.example:8523"})[0], 403),
        ("json body too large", request("POST", "/fill", b" " * (MAX_JSON_BODY + 1),
                                        {"Content-Type": "application/json"})[0], 413),
        ("unknown query parameter on GET", request("GET", "/status?t=1")[0], 400),
        ("unknown path", request("GET", "/nope")[0], 404),
        ("wrong method", request("GET", "/power")[0], 405),
    ]
    for name, got, want in cases:
        check(f"error: {name} -> {want}", got == want, got)

    http_limit_tests()

    # refresh: full frame resent
    s, r = request("POST", "/refresh")
    check("refresh sends full frame", s == 200 and r["flush"]["bytes"] == 6 + W * H * 2, r)
    check("refresh: one full-frame bitmap", fake.take_events() == [("BITMAP", 0, 0, 320, 480)])

    mcp_tests(fake, mcp_binary)

    # unplug / replug
    before = daemon_fb()
    fake.unplug()
    wait_until(lambda: not request("GET", "/status")[1]["connected"], "disconnect detected")
    check("disconnect detected", True)
    # changes while disconnected are kept; wait=1 times out with 503
    t0 = time.monotonic()
    s, r = request("POST", "/fill", json.dumps({"x": 50, "y": 400, "w": 20, "h": 20, "color": "0000ff"}),
                   {"Content-Type": "application/json"})
    check("fill while disconnected -> 503 after timeout", s == 503 and time.monotonic() - t0 >= 4.5, (s, r))
    fake.fb = [0] * (W * H)
    fake.plug()
    wait_until(connected, "reconnect")
    wait_until(lambda: "ON" in fake.events, "screen on after reconnect")
    ev = fake.take_events()
    check("reconnect: init, full redraw, ON, brightness", ev[:4] == INIT
          and ("BITMAP", 0, 0, 320, 480) in ev and ev[-2] == "ON" and ev[-1][0] == "BRIGHTNESS", ev)
    after = daemon_fb()
    check("framebuffers equal after reconnect", fake.fb == on_panel(after))
    check("change made while disconnected is shown", after != before)
    st = request("GET", "/status")[1]
    check("connects == 2", st["stats"]["connects"] == 2, st["stats"])


if __name__ == "__main__":
    sys.exit(main())
