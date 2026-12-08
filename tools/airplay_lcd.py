# /// script
# requires-python = ">=3.10"
# dependencies = ["pillow>=10.1"]
# ///
"""Now-playing screen for AirPlay: shows the metadata of shairport-sync on the lcdd LCD.

Listens for the UDP metadata packets of shairport-sync (its `metadata` section with
`socket_address` and `socket_port`) and draws title, artist, album, cover art, play
state and progress on the 320x480 display through the lcdd HTTP API, over one
keep-alive connection. Only screen areas whose content changed are posted.

shairport-sync configuration (shairport-sync.conf):

    metadata = {
        enabled = "yes";
        include_cover_art = "yes";
        socket_address = "127.0.0.1";
        socket_port = 5555;
        socket_msglength = 65000;
        progress_interval = 1.0;
    };

`progress_interval` is optional: with it the position follows the player's
`phbt` packets, otherwise it is extrapolated from the track start.

usage: uv run tools/airplay_lcd.py [--listen 127.0.0.1:5555] [--url http://127.0.0.1:8523]
                                    [--brightness 0-100] [--idle-brightness 0-100]
                                    [--off-after SECONDS] [--font PATH] [--font-bold PATH] [--dump]
"""

import argparse
import contextlib
import hashlib
import http.client
import io
import json
import math
import os
import selectors
import signal
import socket
import struct
import sys
import time
import urllib.parse

from PIL import Image, ImageDraw, ImageFont

WIDTH = 320
HEIGHT = 480

# screen areas: name -> (x, y, w, h)
HEADER = (0, 0, 320, 32)
COVER = (16, 40, 288, 288)
TITLE = (16, 340, 288, 30)
ARTIST = (16, 372, 288, 24)
ALBUM = (16, 398, 288, 24)
PROGRESS = (16, 430, 288, 40)

BACKGROUND = (11, 15, 24)
HEADER_BG = (20, 27, 43)
PLACEHOLDER = (42, 53, 80)
PLACEHOLDER_FG = (108, 122, 153)
TEXT = (240, 243, 248)
TEXT_2 = (200, 208, 224)
MUTED = (125, 137, 163)
HEADER_FG = (138, 150, 176)
PLAYING = (61, 220, 132)
PAUSED = (255, 196, 61)
ACCENT = (255, 94, 58)

# RTP timestamps of AirPlay audio count frames at 44.1 kHz
RATE = 44100

# a burst of packets (metadata bundle, cover art) is drawn once it has been quiet this long
QUIET = 0.25
# but not later than this after the first change
MAX_DELAY = 2.0
# retry interval while lcdd cannot be reached
RETRY = 2.0
# GET /status after this long without a request: keeps the connection open (lcdd closes idle
# connections after 10 s), so a new connection means that lcdd may have restarted and lost the content
HEARTBEAT = 5.0
# incomplete chunked items are dropped after this time
CHUNK_TIMEOUT = 2.0
# limits for chunked items (cover art)
MAX_CHUNKS = 512
MAX_ITEM = 8 << 20
# limit for decoded images, against decompression bombs
MAX_PIXELS = 25_000_000
# texts are cut to this many characters before rendering
MAX_TEXT = 512
# items kept from one metadata bundle (mdst..mden)
MAX_BUNDLE = 64
# requested receive buffer: lcdd may block the loop for about 0.6 s while it draws the cover
RCVBUF = 4 << 20
# track durations remembered per persistent track ID
DURATION_CACHE = 256

# places where distributions install DejaVu Sans
FONT_DIRS = (
    "/usr/share/fonts/truetype/dejavu",
    "/usr/share/fonts/TTF",
    "/usr/share/fonts/dejavu-sans-fonts",
    "/usr/share/fonts/dejavu",
    "/usr/local/share/fonts",
)


class ApiError(Exception):
    def __init__(self, status: int, body: bytes) -> None:
        super().__init__(f"HTTP {status}: {body.decode(errors='replace').strip()}")
        self.status = status


def log(message: str) -> None:
    print(message, file=sys.stderr, flush=True)


# ---------------------------------------------------------------- UDP packets


def fourcc(value: bytes) -> str:
    return value.decode("latin-1")


class Reassembler:
    """Joins the chunks of items larger than one datagram ("ssnc" "chnk")."""

    def __init__(self) -> None:
        # (type, code) -> [total, next index, parts, size, started]
        self.pending: dict[tuple[str, str], list] = {}

    def add(self, packet: bytes, now: float) -> tuple[str, str, bytes] | None:
        if len(packet) < 24:
            return None
        index, total = struct.unpack(">II", packet[8:16])
        key = (fourcc(packet[16:20]), fourcc(packet[20:24]))
        data = packet[24:]
        if total == 0 or total > MAX_CHUNKS or index >= total:
            return None
        if index == 0:
            self.pending[key] = [total, 0, [], 0, now]
        entry = self.pending.get(key)
        # a lost or reordered chunk spoils the item
        if entry is None or entry[0] != total or entry[1] != index:
            self.pending.pop(key, None)
            return None
        entry[1] += 1
        entry[2].append(data)
        entry[3] += len(data)
        if entry[3] > MAX_ITEM:
            del self.pending[key]
            return None
        if entry[1] < total:
            return None
        del self.pending[key]
        return key[0], key[1], b"".join(entry[2])

    def expire(self, now: float) -> None:
        for key in [k for k, v in self.pending.items() if now - v[4] > CHUNK_TIMEOUT]:
            del self.pending[key]


def parse(packet: bytes, chunks: Reassembler, now: float) -> tuple[str, str, bytes] | None:
    """Returns (type, code, data) of a complete item, or None."""
    if len(packet) < 8:
        return None
    if packet[:8] == b"ssncchnk":
        return chunks.add(packet, now)
    return fourcc(packet[:4]), fourcc(packet[4:8]), packet[8:]


def image_length(data: bytes) -> int | None:
    """Length of the JPEG or PNG at the start of data; shairport-sync may send stale bytes after it."""
    if data[:3] == b"\xff\xd8\xff":
        i = 2
        while i + 4 <= len(data):
            if data[i] != 0xFF:
                return None
            marker = data[i + 1]
            if marker == 0xD9:
                return i + 2
            if marker == 0xFF:
                # fill byte
                i += 1
                continue
            if marker == 0x01 or 0xD0 <= marker <= 0xD7:
                i += 2
                continue
            (length,) = struct.unpack(">H", data[i + 2:i + 4])
            i += 2 + length
            if marker == 0xDA:
                # entropy-coded data ends at the first marker that is not a stuffed 0xFF or a restart
                while i + 1 < len(data):
                    if data[i] == 0xFF and data[i + 1] != 0 and not 0xD0 <= data[i + 1] <= 0xD7:
                        break
                    i += 1
        return None
    if data[:8] == b"\x89PNG\r\n\x1a\n":
        i = 8
        while i + 12 <= len(data):
            (length,) = struct.unpack(">I", data[i:i + 4])
            kind = data[i + 4:i + 8]
            i += 12 + length
            if kind == b"IEND":
                return i if i <= len(data) else None
        return None
    return None


def text(data: bytes) -> str:
    return data.decode("utf-8", errors="replace").replace("\x00", "").strip()[:MAX_TEXT]


def describe(kind: str, code: str, data: bytes) -> str:
    if code == "PICT":
        return f"{kind} {code} {len(data)} bytes, image {image_length(data)} bytes"
    try:
        value = data.decode("utf-8")
    except UnicodeDecodeError:
        value = None
    if value is not None and value.isprintable():
        return f"{kind} {code} {value!r}"
    return f"{kind} {code} 0x{data[:32].hex()}{'...' if len(data) > 32 else ''}"


# ---------------------------------------------------------------- player state


class Player:
    """Playback state built from the metadata items."""

    def __init__(self) -> None:
        self.active = False
        self.idle_since = time.monotonic()
        self.client = ""
        self.title = ""
        self.artist = ""
        self.album = ""
        self.track: bytes | None = None
        self.playing = False
        # cover art: the image bytes, without stale trailing data
        self.cover: bytes | None = None
        self.durations: dict[bytes, float] = {}
        self.prgr_duration: float | None = None
        self.start: int | None = None
        # position: elapsed seconds at monotonic time `anchor_time`
        self.anchor = 0.0
        self.anchor_time = time.monotonic()
        # items of the bundle between mdst and mden
        self.bundle: dict[str, bytes] | None = None

    @property
    def duration(self) -> float | None:
        if self.track is not None and self.track in self.durations:
            return self.durations[self.track]
        return self.prgr_duration

    def elapsed(self, now: float) -> float:
        value = self.anchor + (now - self.anchor_time if self.playing else 0.0)
        duration = self.duration
        if duration is not None:
            value = min(value, duration)
        return max(0.0, value)

    def set_position(self, frame: int, now: float) -> None:
        if self.start is None:
            return
        delta = (frame - self.start) % (1 << 32)
        # a frame before the start (wrapped) means the start belongs to the next track
        if delta >= 1 << 31:
            delta = 0
        self.anchor = delta / RATE
        self.anchor_time = now

    def activate(self) -> None:
        self.active = True

    def deactivate(self, now: float) -> None:
        self.active = False
        self.idle_since = now
        self.playing = False
        self.title = self.artist = self.album = self.client = ""
        self.track = None
        self.cover = None
        self.start = None
        self.prgr_duration = None
        self.anchor = 0.0

    def set_playing(self, playing: bool, now: float) -> None:
        if playing != self.playing:
            self.anchor = self.elapsed(now)
            self.anchor_time = now
            self.playing = playing

    def handle(self, kind: str, code: str, data: bytes, now: float) -> bool:
        """Applies one item; returns True if the screen may need an update."""
        if self.bundle is not None and kind == "core":
            if code in self.bundle or len(self.bundle) < MAX_BUNDLE:
                self.bundle[code] = data
            return False
        if kind != "ssnc":
            return False
        if code == "mdst":
            self.bundle = {}
            return False
        if code == "mden":
            if self.bundle is not None:
                self.apply_bundle(self.bundle, now)
                self.bundle = None
            return True
        if code in ("pbeg", "abeg", "conn"):
            self.activate()
            return True
        if code == "pend":
            self.deactivate(now)
            return True
        if code == "snam":
            self.client = text(data)
            return True
        if code == "prgr":
            try:
                start, current, end = (int(v) for v in data.decode("ascii").split("/"))
            except ValueError:
                return False
            self.activate()
            self.start = start
            self.prgr_duration = ((end - start) % (1 << 32)) / RATE
            self.set_position(current, now)
            return True
        if code == "phbt":
            try:
                frame = int(data.decode("ascii").split("/")[0])
            except ValueError:
                return False
            self.set_position(frame, now)
            return True
        if code == "paus":
            self.set_playing(False, now)
            return True
        if code == "pres":
            self.set_playing(True, now)
            return True
        if code == "PICT":
            length = image_length(data)
            # an empty or unknown picture means no cover art; the real one usually follows at once
            self.cover = data[:length] if length else None
            return True
        return False

    def apply_bundle(self, items: dict[str, bytes], now: float) -> None:
        self.activate()
        mper = items.get("mper")
        if mper or "minm" in items:
            track = mper or (items.get("minm", b"") + b"\0" + items.get("asar", b"") + b"\0" + items.get("asal", b""))
            if track != self.track:
                self.track = track
                self.cover = None
            self.title = text(items.get("minm", b""))
            self.artist = text(items.get("asar", b""))
            self.album = text(items.get("asal", b""))
        track = self.track
        astm = items.get("astm")
        if astm is not None and len(astm) == 4 and track is not None:
            ms = struct.unpack(">I", astm)[0]
            if ms:
                self.durations[track] = ms / 1000
                while len(self.durations) > DURATION_CACHE:
                    del self.durations[next(iter(self.durations))]
        caps = items.get("caps")
        # DACP play status as AirPlay sends it: 1 playing, 2 paused
        if caps == b"\x01":
            self.set_playing(True, now)
        elif caps == b"\x02":
            self.set_playing(False, now)


# ---------------------------------------------------------------- rendering


def find_font(name: str) -> str | None:
    for directory in FONT_DIRS:
        path = os.path.join(directory, name)
        if os.path.isfile(path):
            return path
    return None


class Fonts:
    def __init__(self, regular: str | None, bold: str | None) -> None:
        regular = regular or find_font("DejaVuSans.ttf")
        bold = bold or find_font("DejaVuSans-Bold.ttf") or regular
        if regular is None:
            log("warning: DejaVu Sans not found (use --font); the built-in font has no Czech diacritics")
        self.paths = {False: regular, True: bold}
        self.cache: dict[tuple[int, bool], ImageFont.FreeTypeFont] = {}

    def get(self, size: int, bold: bool = False) -> ImageFont.FreeTypeFont:
        key = (size, bold)
        if key not in self.cache:
            path = self.paths[bold]
            self.cache[key] = ImageFont.truetype(path, size) if path else ImageFont.load_default(size=size)
        return self.cache[key]


def fit(draw: ImageDraw.ImageDraw, value: str, font: ImageFont.FreeTypeFont, width: int) -> str:
    if draw.textlength(value, font=font) <= width:
        return value
    low, high = 0, len(value)
    # longest prefix that fits together with the ellipsis
    while low < high:
        mid = (low + high + 1) // 2
        if draw.textlength(value[:mid].rstrip() + "…", font=font) <= width:
            low = mid
        else:
            high = mid - 1
    return value[:low].rstrip() + "…"


def text_area(fonts: Fonts, area: tuple, value: str, size: int, color: tuple, bold: bool = False) -> Image.Image:
    image = Image.new("RGB", area[2:], BACKGROUND)
    if value:
        draw = ImageDraw.Draw(image)
        font = fonts.get(size, bold)
        draw.text((0, area[3] // 2), fit(draw, value, font, area[2]), font=font, fill=color, anchor="lm")
    return image


def mmss(seconds: float) -> str:
    seconds = int(seconds)
    if seconds >= 3600:
        return f"{seconds // 3600}:{seconds // 60 % 60:02d}:{seconds % 60:02d}"
    return f"{seconds // 60}:{seconds % 60:02d}"


def render_header(fonts: Fonts, player: Player) -> Image.Image:
    image = Image.new("RGB", HEADER[2:], HEADER_BG)
    draw = ImageDraw.Draw(image)
    label = f"{player.client} · AirPlay" if player.client else "AirPlay"
    draw.text((16, 16), fit(draw, label, fonts.get(13), 250), font=fonts.get(13), fill=HEADER_FG, anchor="lm")
    if player.active:
        if player.playing:
            draw.polygon([(292, 9), (292, 23), (304, 16)], fill=PLAYING)
        else:
            draw.rectangle([292, 9, 295, 23], fill=PAUSED)
            draw.rectangle([300, 9, 303, 23], fill=PAUSED)
    return image


def render_placeholder() -> Image.Image:
    image = Image.new("RGB", COVER[2:], PLACEHOLDER)
    draw = ImageDraw.Draw(image)
    # an eighth note
    draw.ellipse([106, 168, 146, 200], fill=PLACEHOLDER_FG)
    draw.rectangle([138, 84, 146, 184], fill=PLACEHOLDER_FG)
    draw.polygon([(146, 84), (182, 104), (182, 124), (146, 104)], fill=PLACEHOLDER_FG)
    return image


def render_cover(data: bytes | None) -> Image.Image:
    if data is None:
        return render_placeholder()
    try:
        with Image.open(io.BytesIO(data)) as source:
            source.draft("RGB", COVER[2:])
            image = source.convert("RGB")
    except (OSError, ValueError, Image.DecompressionBombError) as error:
        log(f"cover art: {error}")
        return render_placeholder()
    # crop to a centered square, then scale
    side = min(image.size)
    left = (image.width - side) // 2
    top = (image.height - side) // 2
    image = image.crop((left, top, left + side, top + side))
    return image.resize(COVER[2:], Image.LANCZOS)


def render_progress(fonts: Fonts, player: Player, now: float) -> Image.Image:
    image = Image.new("RGB", PROGRESS[2:], BACKGROUND)
    if not player.active or player.start is None:
        return image
    draw = ImageDraw.Draw(image)
    width = PROGRESS[2]
    elapsed = player.elapsed(now)
    duration = player.duration
    draw.rectangle([0, 4, width - 1, 9], fill=PLACEHOLDER)
    if duration:
        filled = round(width * min(1.0, elapsed / duration))
        if filled:
            draw.rectangle([0, 4, filled - 1, 9], fill=ACCENT)
    font = fonts.get(13)
    draw.text((0, 28), mmss(elapsed), font=font, fill=TEXT_2, anchor="lm")
    if duration:
        draw.text((width, 28), mmss(duration), font=font, fill=TEXT_2, anchor="rm")
    return image


def render(fonts: Fonts, player: Player, now: float, cover_cache: dict) -> dict[tuple, Image.Image]:
    if player.active:
        title, artist, album = player.title, player.artist, player.album
    else:
        title, artist, album = "Nothing playing", "", ""
    # the cover is decoded only when its bytes change
    key = hashlib.sha256(player.cover).digest() if player.cover else None
    if cover_cache.get("key", 0) != key:
        cover_cache["key"] = key
        cover_cache["image"] = render_cover(player.cover)
    return {
        HEADER: render_header(fonts, player),
        COVER: cover_cache["image"],
        TITLE: text_area(fonts, TITLE, title, 20, TEXT, bold=True),
        ARTIST: text_area(fonts, ARTIST, artist, 16, TEXT_2),
        ALBUM: text_area(fonts, ALBUM, album, 13, MUTED),
        PROGRESS: render_progress(fonts, player, now),
    }


# ---------------------------------------------------------------- lcdd client


class Lcd:
    """lcdd over one keep-alive connection; a dropped connection is reopened once per request."""

    def __init__(self, conn: http.client.HTTPConnection) -> None:
        self.conn = conn
        # area -> digest of the pixels last drawn there
        self.drawn: dict[tuple, bytes] = {}
        self.ready = False
        self.power: bool | None = None
        self.last_request = 0.0

    def request(self, method: str, path: str, body: bytes | None = None, content_type: str | None = None) -> bytes:
        headers = {"Content-Type": content_type} if content_type else {}
        fresh = self.conn.sock is None
        for attempt in (0, 1):
            try:
                self.conn.request(method, path, body=body, headers=headers)
                response = self.conn.getresponse()
                # the body must be read completely before the connection can be reused
                reply = response.read()
                self.last_request = time.monotonic()
                break
            except (ConnectionError, http.client.HTTPException):
                # the connection was closed by lcdd; every request may be repeated
                self.conn.close()
                fresh = True
                if attempt:
                    raise
        if fresh and self.ready:
            log("new connection to lcdd; drawing everything again")
            self.ready = False
        if response.status == 503:
            # not shown yet: the device is disconnected, lcdd draws the change after reconnect
            log(f"{method} {path}: {reply.decode(errors='replace').strip()}")
        elif response.status not in (200, 202):
            raise ApiError(response.status, reply)
        return reply

    def post_json(self, path: str, payload: dict) -> None:
        self.request("POST", path, json.dumps(payload).encode(), "application/json")

    def status(self) -> None:
        status = json.loads(self.request("GET", "/status"))
        self.power = status.get("power") == "on"

    def setup(self) -> None:
        self.status()
        self.post_json("/fill", {"x": 0, "y": 0, "w": WIDTH, "h": HEIGHT, "color": "%02x%02x%02x" % BACKGROUND})
        self.drawn.clear()
        self.ready = True

    def draw(self, areas: dict[tuple, Image.Image]) -> None:
        for area, image in areas.items():
            digest = hashlib.sha256(image.tobytes()).digest()
            if self.drawn.get(area) == digest:
                continue
            with io.BytesIO() as out:
                if area == COVER:
                    image.save(out, format="JPEG", quality=92)
                    content_type = "image/jpeg"
                else:
                    image.save(out, format="PNG", compress_level=1)
                    content_type = "image/png"
                body = out.getvalue()
            x, y, w, h = area
            self.request("POST", f"/image?x={x}&y={y}&w={w}&h={h}", body, content_type)
            self.drawn[area] = digest

    def set_power(self, on: bool) -> None:
        if self.power != on:
            self.post_json("/power", {"on": on})
            self.power = on

    def set_brightness(self, level: int) -> None:
        # while the display is off, lcdd only stores the level
        self.post_json("/brightness", {"level": level})


# ---------------------------------------------------------------- main loop


def run(sock: socket.socket, lcd: Lcd, fonts: Fonts, args: argparse.Namespace) -> None:
    player = Player()
    chunks = Reassembler()
    cover_cache: dict = {}
    # the first drawing replaces whatever lcdd shows
    dirty_since: float | None = time.monotonic()
    last_packet = 0.0
    retry_at = 0.0
    shown_second = None
    brightness = None
    last_error = None

    with selectors.DefaultSelector() as selector:
        selector.register(sock, selectors.EVENT_READ)
        while True:
            now = time.monotonic()
            off_at = None
            if args.off_after is not None and not player.active and lcd.power is not False:
                off_at = player.idle_since + args.off_after

            # wake up for the next drawing, the next second of progress or the power-off time
            deadlines = [now + 1.0]
            if dirty_since is not None:
                due = now if now - dirty_since >= MAX_DELAY else last_packet + QUIET
                deadlines.append(max(due, retry_at))
            if player.active and player.playing:
                elapsed = player.elapsed(now)
                deadlines.append(now + math.floor(elapsed) + 1.01 - elapsed)
            if off_at is not None:
                deadlines.append(max(off_at, retry_at))
            if lcd.ready:
                deadlines.append(lcd.last_request + HEARTBEAT)
            timeout = max(0.0, min(deadlines) - now)

            for _ in selector.select(timeout):
                # read everything that is queued before drawing
                while True:
                    try:
                        packet = sock.recv(65536)
                    except BlockingIOError:
                        break
                    now = time.monotonic()
                    last_packet = now
                    item = parse(packet, chunks, now)
                    if item is None:
                        continue
                    if args.dump:
                        log(describe(*item))
                    if player.handle(*item, now) and dirty_since is None:
                        dirty_since = now

            now = time.monotonic()
            chunks.expire(now)
            if lcd.ready and now - lcd.last_request >= HEARTBEAT:
                try:
                    lcd.status()
                except (OSError, http.client.HTTPException):
                    lcd.conn.close()
                    lcd.ready = False
            if not lcd.ready and dirty_since is None:
                dirty_since = now
            if dirty_since is None:
                if player.active and player.playing and int(player.elapsed(now)) != shown_second:
                    dirty_since = now
                elif off_at is not None and now >= off_at:
                    dirty_since = now
            if dirty_since is None or now < retry_at:
                continue
            if now - last_packet < QUIET and now - dirty_since < MAX_DELAY:
                continue

            try:
                if not lcd.ready:
                    lcd.setup()
                    brightness = None
                if off_at is not None and now >= off_at:
                    lcd.set_power(False)
                else:
                    lcd.draw(render(fonts, player, now, cover_cache))
                    lcd.set_power(True)
                    wanted = args.brightness if player.active else args.idle_brightness
                    if wanted != brightness:
                        lcd.set_brightness(wanted)
                        brightness = wanted
                shown_second = int(player.elapsed(now)) if player.active else None
                dirty_since = None
                last_error = None
            except (OSError, http.client.HTTPException) as error:
                lcd.conn.close()
                # lcdd may have restarted: clear the screen and draw everything again
                lcd.ready = False
                lcd.power = None
                retry_at = now + RETRY
                message = f"lcdd: {error}"
                if message != last_error:
                    log(message)
                last_error = message


def address(value: str) -> tuple[str, int]:
    host, sep, port = value.rpartition(":")
    if not sep or not host or not port.isdigit() or not 0 < int(port) < 65536:
        raise argparse.ArgumentTypeError("expected HOST:PORT")
    return host, int(port)


def main() -> None:
    parser = argparse.ArgumentParser(description="AirPlay now-playing screen for the lcdd USB LCD.")
    parser.add_argument("--listen", type=address, default=("127.0.0.1", 5555), metavar="HOST:PORT",
                        help="UDP address of the shairport-sync metadata (default: 127.0.0.1:5555)")
    parser.add_argument("--url", default="http://127.0.0.1:8523", help="lcdd base URL (default: %(default)s)")
    parser.add_argument("--brightness", type=int, choices=range(101), metavar="0-100", default=50,
                        help="backlight while a client is connected (default: %(default)s)")
    parser.add_argument("--idle-brightness", type=int, choices=range(101), metavar="0-100", default=15,
                        help="backlight with nothing playing (default: %(default)s)")
    parser.add_argument("--off-after", type=float, metavar="SECONDS",
                        help="switch the display off after this long with nothing playing")
    parser.add_argument("--font", help="TrueType font for text (default: DejaVu Sans)")
    parser.add_argument("--font-bold", help="TrueType font for the title (default: DejaVu Sans Bold)")
    parser.add_argument("--dump", action="store_true", help="print every received metadata item to stderr")
    args = parser.parse_args()

    url = urllib.parse.urlsplit(args.url)
    if url.scheme != "http" or not url.hostname:
        parser.error("--url must have the form http://host[:port]")
    if args.off_after is not None and args.off_after < 0:
        parser.error("--off-after must not be negative")

    Image.MAX_IMAGE_PIXELS = MAX_PIXELS
    fonts = Fonts(args.font, args.font_bold)
    # SIGTERM (systemd stop) ends the program like Ctrl+C
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(0))

    try:
        with socket.socket(socket.AF_INET, socket.SOCK_DGRAM) as sock:
            sock.setsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF, RCVBUF)
            # Linux reports twice the usable size
            granted = sock.getsockopt(socket.SOL_SOCKET, socket.SO_RCVBUF) // 2
            if granted < 1 << 20:
                log(f"warning: UDP receive buffer is {granted} bytes; cover art may be lost while the display "
                    "is busy (raise net.core.rmem_max to 4194304)")
            sock.bind(args.listen)
            sock.setblocking(False)
            # one connection is reused for all requests and closed on exit
            # lcdd answers within 5 s, so 10 s means something is wrong
            with contextlib.closing(http.client.HTTPConnection(url.hostname, url.port or 80, timeout=10)) as conn:
                run(sock, Lcd(conn), fonts, args)
    except ApiError as error:
        raise SystemExit(f"lcdd: {error}")
    except KeyboardInterrupt:
        pass


if __name__ == "__main__":
    main()
