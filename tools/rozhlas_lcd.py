# /// script
# requires-python = ">=3.10"
# dependencies = ["pillow>=10.1"]
# ///
"""Live programme of a Czech Radio (Český rozhlas) station on the lcdd LCD.

Shows what a station of Czech Radio broadcasts now: programme title and subtitle, the
picture of the episode (or the cut-out of its host, or the station picture), a time
axis with the segment boundaries, the song on air and the next programmes. No audio.

Data come from the public APIs that the mujRozhlas web player uses:

    api.mujrozhlas.cz   stations, schedule of the day, participants of an episode
    api.rozhlas.cz      song on air (playlist/now)
    portal.rozhlas.cz   pictures
    data.rozhlas.cz     pictures

Each host is reached over one keep-alive HTTPS connection (through HTTPS_PROXY when set),
lcdd over one keep-alive HTTP connection. The screen is drawn as three horizontal bands
and only bands whose pixels changed are posted.

usage: uv run tools/rozhlas_lcd.py --station CODE [--url http://127.0.0.1:8523]
                                    [--brightness 0-100] [--font PATH] [--font-bold PATH]
                                    [--snapshot FILE] [--list-stations]
"""

import argparse
import contextlib
import datetime
import gzip
import hashlib
import http.client
import io
import json
import os
import re
import signal
import ssl
import sys
import time
import urllib.parse
import urllib.request
import zoneinfo

from PIL import Image, ImageDraw, ImageFilter, ImageFont, ImageOps

WIDTH = 320
HEIGHT = 480

# y of the time axis; the picture ends on it
AXIS_Y = 340
# episode or station picture: full width, bottom edge on the axis
PICTURE = (320, 258)
# box for a cut-out of a person (aspect ratio kept), standing on the axis
CUTOUT = (300, 244)
# pixels per minute on the time axis; "now" is fixed in the middle
PPM = 6
# boundary ticks above the axis
TICK = 12
# baseline of the last line of the list of next programmes
LIST_END = 474

# screen bands posted separately: (x, y, w, h)
TOP = (0, 0, WIDTH, AXIS_Y - 44)
AXIS = (0, AXIS_Y - 44, WIDTH, 70)
INFO = (0, AXIS_Y + 26, WIDTH, HEIGHT - AXIS_Y - 26)
BANDS = (TOP, AXIS, INFO)

API = "api.mujrozhlas.cz"
PLAYLIST_API = "api.rozhlas.cz"
# hosts pictures are loaded from; URLs from the API pointing elsewhere are ignored
PICTURE_HOSTS = frozenset({"portal.rozhlas.cz", "data.rozhlas.cz"})

TIMEZONE = "Europe/Prague"
# polling intervals in seconds
PLAYLIST_EVERY = 20
SCHEDULE_EVERY = 15 * 60
STATIONS_EVERY = 24 * 3600
# after a failed request
API_RETRY = 30
# a picture that failed to load is tried again after this long
PICTURE_RETRY = 600
# HTTPS timeout
API_TIMEOUT = 15
# limits for responses (after decompression) and decoded pictures
MAX_JSON = 32 << 20
MAX_PICTURE = 16 << 20
MAX_PIXELS = 25_000_000
PICTURE_CACHE = 16
PARTICIPANTS_CACHE = 64

# retry interval while lcdd cannot be reached
RETRY = 2.0
# GET /status after this long without a request: keeps the connection open (lcdd closes idle
# connections after 10 s), so a new connection means that lcdd may have restarted and lost the content
HEARTBEAT = 5.0

# places where distributions install DejaVu Sans
FONT_DIRS = (
    "/usr/share/fonts/truetype/dejavu",
    "/usr/share/fonts/TTF",
    "/usr/share/fonts/dejavu-sans-fonts",
    "/usr/share/fonts/dejavu",
    "/usr/local/share/fonts",
)

# a date such as "16. 12. 2026"
DATE = re.compile(r"\d{1,2}\.\s*\d{1,2}\.\s*\d{4}")


class ApiError(Exception):
    def __init__(self, status: int, body: bytes) -> None:
        super().__init__(f"HTTP {status}: {body.decode(errors='replace').strip()}")
        self.status = status


def log(message: str) -> None:
    print(message, file=sys.stderr, flush=True)


# ---------------------------------------------------------------- HTTPS client


class Https:
    """One keep-alive HTTPS connection to one host; a dropped connection is reopened once per request."""

    def __init__(self, host: str, context: ssl.SSLContext) -> None:
        self.host = host
        proxy = None if urllib.request.proxy_bypass(host) else urllib.request.getproxies().get("https")
        if proxy:
            parts = urllib.parse.urlsplit(proxy if "://" in proxy else "http://" + proxy)
            if parts.scheme != "http" or not parts.hostname:
                raise SystemExit(f"unsupported HTTPS proxy: {proxy}")
            self.conn = http.client.HTTPSConnection(parts.hostname, parts.port or 80, timeout=API_TIMEOUT,
                                                    context=context)
            self.conn.set_tunnel(host, 443)
        else:
            self.conn = http.client.HTTPSConnection(host, timeout=API_TIMEOUT, context=context)

    def get(self, path: str, limit: int) -> bytes:
        headers = {"Accept-Encoding": "gzip", "User-Agent": "lcdd-rozhlas_lcd"}
        for attempt in (0, 1):
            try:
                self.conn.request("GET", path, headers=headers)
                response = self.conn.getresponse()
                body = response.read(limit + 1)
                if len(body) > limit:
                    # the rest is not read, so the connection cannot be reused
                    self.conn.close()
                    raise ValueError(f"https://{self.host}{path}: response larger than {limit} bytes")
                break
            except (ConnectionError, http.client.HTTPException, ssl.SSLError):
                # the server closed the keep-alive connection; GET may be repeated
                self.conn.close()
                if attempt:
                    raise
        if response.status != 200:
            raise ApiError(response.status, body[:200])
        if response.getheader("Content-Encoding", "").lower() == "gzip":
            with gzip.GzipFile(fileobj=io.BytesIO(body)) as unpacked:
                body = unpacked.read(limit + 1)
            if len(body) > limit:
                raise ValueError(f"https://{self.host}{path}: response larger than {limit} bytes")
        return body

    def close(self) -> None:
        self.conn.close()


class Web:
    """The HTTPS connections, one per host, created on first use."""

    def __init__(self) -> None:
        self.context = ssl.create_default_context()
        self.conns: dict[str, Https] = {}

    def get(self, host: str, path: str, limit: int) -> bytes:
        if host not in self.conns:
            self.conns[host] = Https(host, self.context)
        return self.conns[host].get(path, limit)

    def json(self, host: str, path: str):
        return json.loads(self.get(host, path, MAX_JSON))

    def close(self) -> None:
        for conn in self.conns.values():
            conn.close()


# ---------------------------------------------------------------- programme data


def parse_time(value) -> datetime.datetime | None:
    try:
        moment = datetime.datetime.fromisoformat(value)
    except (TypeError, ValueError):
        return None
    return moment if moment.tzinfo else None


def text(value, limit: int = 512) -> str:
    return " ".join(value.split())[:limit] if isinstance(value, str) else ""


def picture_url(asset) -> tuple[str, tuple[float, float]] | None:
    """URL and focal point (0..1, 0..1) of an asset, if it is an allowed HTTPS URL."""
    if not isinstance(asset, dict) or not isinstance(asset.get("url"), str):
        return None
    parts = urllib.parse.urlsplit(asset["url"])
    if parts.scheme != "https" or parts.hostname not in PICTURE_HOSTS or parts.port not in (None, 443):
        return None
    focal = (0.5, 0.5)
    try:
        fx, fy = (min(100.0, max(0.0, float(v))) / 100 for v in str(asset.get("focal_point", "50,50")).split(","))
        focal = (fx, fy)
    except ValueError:
        pass
    return asset["url"], focal


class Segment:
    """One block of the schedule; consecutive blocks of the same episode are merged."""

    def __init__(self, item: dict) -> None:
        attributes = item.get("attributes") or {}
        self.id = item.get("id")
        self.since = parse_time(attributes.get("since"))
        self.till = parse_time(attributes.get("till"))
        show = attributes.get("mirroredShow") or {}
        self.title = text(show.get("title")) or text(attributes.get("title"))
        self.subtitle = text(attributes.get("title"))
        self.picture = picture_url(attributes.get("asset"))
        participants = ((item.get("relationships") or {}).get("participants") or {}).get("data")
        self.has_participants = bool(participants)

    def valid(self) -> bool:
        return bool(self.id and self.since and self.till and self.since < self.till)


def station_segments(items: list, station_id: str) -> list[Segment]:
    segments = []
    for item in items:
        if not isinstance(item, dict):
            continue
        station = ((item.get("relationships") or {}).get("station") or {}).get("data") or {}
        if station.get("id") != station_id:
            continue
        segment = Segment(item)
        if segment.valid():
            segments.append(segment)
    return segments


def merge(segments: list[Segment]) -> list[Segment]:
    result: list[Segment] = []
    for segment in sorted(segments, key=lambda s: s.since):
        if result and result[-1].till > segment.since:
            # overlapping or repeated (from two days): keep the first
            if result[-1].id == segment.id:
                result[-1].till = max(result[-1].till, segment.till)
            continue
        if result and result[-1].id == segment.id and result[-1].till == segment.since:
            result[-1].till = segment.till
            continue
        result.append(segment)
    return result


def shown_subtitle(title: str, subtitle: str) -> str:
    """The subtitle, or "" if it only repeats the title, with or without a date."""
    rest = DATE.sub("", subtitle).strip(" -–—,:")
    if not rest or rest.casefold() == title.casefold():
        return ""
    return subtitle


def recase(value: str, sentence: bool) -> str:
    """Text in capitals (as the playlist sends it) in title case, or in sentence case."""
    if value != value.upper():
        return value
    if sentence:
        return value[:1].upper() + value[1:].lower()
    return " ".join(word[:1].upper() + word[1:].lower() for word in value.split(" "))


class Programme:
    """Station, schedule, participants and song, refreshed from the APIs."""

    def __init__(self, web: Web, code: str, zone: datetime.tzinfo) -> None:
        self.web = web
        self.code = code
        self.zone = zone
        self.station: dict | None = None
        # day -> (monotonic time of the download, segments of the station)
        self.days: dict[datetime.date, tuple[float, list[Segment]]] = {}
        self.segments: list[Segment] = []
        # episode id -> (name, cut-out URL) or None
        self.participants: dict[str, tuple[str, str] | None] = {}
        self.song: tuple[str, str] | None = None
        self.stations_at = -STATIONS_EVERY
        self.playlist_at = -PLAYLIST_EVERY
        self.errors: dict[str, str] = {}

    def failed(self, what: str, error: Exception) -> None:
        message = f"{what}: {error}"
        if self.errors.get(what) != message:
            log(message)
        self.errors[what] = message

    def ok(self, what: str) -> None:
        if self.errors.pop(what, None):
            log(f"{what}: ok again")

    def load_stations(self) -> list[dict]:
        data = self.web.json(API, "/stations").get("data")
        if not isinstance(data, list):
            raise ValueError("unexpected response")
        return [s for s in data if isinstance(s, dict) and isinstance(s.get("attributes"), dict)]

    def update_station(self, mono: float) -> None:
        if mono - self.stations_at < STATIONS_EVERY:
            return
        try:
            stations = self.load_stations()
        except (OSError, ValueError, http.client.HTTPException) as error:
            self.failed("stations", error)
            self.stations_at = mono - STATIONS_EVERY + API_RETRY
            return
        self.ok("stations")
        self.stations_at = mono
        found = [s for s in stations if s["attributes"].get("code") == self.code]
        if not found:
            codes = ", ".join(sorted(str(s["attributes"].get("code")) for s in stations))
            raise SystemExit(f"unknown station {self.code!r}; known: {codes}")
        self.station = found[0]

    def update_schedule(self, now: datetime.datetime, mono: float) -> None:
        if self.station is None:
            return
        local = now.astimezone(self.zone)
        # the axis looks back half an hour, the list of next programmes a few hours ahead
        needed = {(local + datetime.timedelta(hours=h)).date() for h in (-0.5, 0, 4)}
        for day in list(self.days):
            if day not in needed:
                del self.days[day]
        changed = False
        for day in sorted(needed):
            fetched = self.days.get(day)
            if fetched is not None and mono - fetched[0] < SCHEDULE_EVERY:
                continue
            path = "/schedule-day-flat?" + urllib.parse.urlencode({"filter[day]": day.isoformat()})
            try:
                items = self.web.json(API, path).get("data")
                if not isinstance(items, list):
                    raise ValueError("unexpected response")
            except (OSError, ValueError, http.client.HTTPException) as error:
                self.failed(f"schedule {day}", error)
                # keep the old data and try again later
                old = fetched[1] if fetched else []
                self.days[day] = (mono - SCHEDULE_EVERY + API_RETRY, old)
                continue
            self.ok(f"schedule {day}")
            self.days[day] = (mono, station_segments(items, self.station["id"]))
            changed = True
        if changed or not self.segments:
            self.segments = merge([s for _, segments in self.days.values() for s in segments])

    def update_playlist(self, mono: float) -> None:
        if mono - self.playlist_at < PLAYLIST_EVERY:
            return
        self.playlist_at = mono
        try:
            data = self.web.json(PLAYLIST_API, f"/data/v2/playlist/now/{urllib.parse.quote(self.code)}.json")
        except (OSError, ValueError, http.client.HTTPException) as error:
            self.failed("playlist", error)
            return
        self.ok("playlist")
        data = data.get("data") if isinstance(data, dict) else None
        if isinstance(data, dict) and data.get("status") == "onair":
            artist = recase(text(data.get("interpret"), 200), sentence=False)
            track = recase(text(data.get("track"), 200), sentence=True)
            self.song = (artist, track) if artist or track else None
        else:
            # "quiet" or anything else: no music
            self.song = None

    def host(self, segment: Segment) -> tuple[str, str] | None:
        """Name and cut-out URL of the first participant that has a cut-out."""
        if not segment.has_participants:
            return None
        if segment.id in self.participants:
            return self.participants[segment.id]
        result = None
        try:
            path = f"/schedule-episode/{urllib.parse.quote(segment.id)}/participants"
            people = self.web.json(API, path).get("data")
            for person in people if isinstance(people, list) else []:
                attributes = person.get("attributes") if isinstance(person, dict) else None
                if not isinstance(attributes, dict):
                    continue
                cutout = picture_url(attributes.get("assetHost"))
                if cutout:
                    result = (text(attributes.get("title"), 100), cutout[0])
                    break
        except (OSError, ValueError, http.client.HTTPException) as error:
            self.failed("participants", error)
            return None
        self.ok("participants")
        while len(self.participants) >= PARTICIPANTS_CACHE:
            del self.participants[next(iter(self.participants))]
        self.participants[segment.id] = result
        return result

    def update(self, now: datetime.datetime, mono: float) -> None:
        self.update_station(mono)
        self.update_schedule(now, mono)
        self.update_playlist(mono)

    def current(self, now: datetime.datetime) -> int | None:
        for index, segment in enumerate(self.segments):
            if segment.since <= now < segment.till:
                return index
        return None


# ---------------------------------------------------------------- pictures


class Pictures:
    """Downloaded pictures, scaled and sharpened for their place, by URL and kind."""

    def __init__(self, web: Web) -> None:
        self.web = web
        self.cache: dict[tuple, Image.Image | None] = {}
        self.failed_at: dict[tuple, float] = {}

    def get(self, url: str, focal: tuple[float, float] | None, mono: float) -> Image.Image | None:
        """focal None: cut-out (RGBA, fitted into CUTOUT); otherwise a picture cropped to PICTURE."""
        key = (url, focal)
        if key in self.cache:
            return self.cache[key]
        if mono - self.failed_at.get(key, -PICTURE_RETRY) < PICTURE_RETRY:
            return None
        parts = urllib.parse.urlsplit(url)
        path = parts.path + ("?" + parts.query if parts.query else "")
        try:
            data = self.web.get(parts.hostname, path, MAX_PICTURE)
            image = cutout(data) if focal is None else picture(data, focal)
        except (OSError, ValueError, http.client.HTTPException, Image.DecompressionBombError) as error:
            log(f"picture {url}: {error}")
            self.failed_at[key] = mono
            return None
        while len(self.cache) >= PICTURE_CACHE:
            del self.cache[next(iter(self.cache))]
        self.cache[key] = image
        return image


def sharpen(image: Image.Image) -> Image.Image:
    # downscaling by LANCZOS softens edges; unsharp masking restores them
    return image.filter(ImageFilter.UnsharpMask(radius=1.0, percent=80, threshold=2))


def picture(data: bytes, focal: tuple[float, float]) -> Image.Image:
    with Image.open(io.BytesIO(data)) as source:
        # JPEG: decode at a reduced scale, but at least twice the target size
        source.draft("RGB", (PICTURE[0] * 2, PICTURE[1] * 2))
        image = ImageOps.exif_transpose(source).convert("RGB")
    image = ImageOps.fit(image, PICTURE, Image.Resampling.LANCZOS, centering=focal)
    return sharpen(image)


def cutout(data: bytes) -> Image.Image:
    with Image.open(io.BytesIO(data)) as source:
        image = ImageOps.exif_transpose(source).convert("RGBA")
    scale = min(CUTOUT[0] / image.width, CUTOUT[1] / image.height)
    size = (max(1, round(image.width * scale)), max(1, round(image.height * scale)))
    image = image.resize(size, Image.Resampling.LANCZOS)
    # sharpen the colour only; a sharpened alpha channel gets a halo
    alpha = image.getchannel("A")
    image = sharpen(image.convert("RGB")).convert("RGBA")
    image.putalpha(alpha)
    return image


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


def fit(draw: ImageDraw.ImageDraw, value: str, font: ImageFont.FreeTypeFont, width: float) -> str:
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


def wrap(draw: ImageDraw.ImageDraw, value: str, font: ImageFont.FreeTypeFont, width: float, lines: int) -> list[str]:
    words = value.split()
    result: list[str] = []
    line = ""
    for index, word in enumerate(words):
        candidate = f"{line} {word}".strip()
        if draw.textlength(candidate, font=font) <= width:
            line = candidate
            continue
        if line:
            result.append(line)
        if len(result) == lines:
            # no room left: the last line takes the rest, cut with an ellipsis
            result[-1] = fit(draw, " ".join([result[-1], *words[index:]]), font, width)
            return result
        line = word
    if line:
        result.append(fit(draw, line, font, width))
    return result[:lines]


def rgb(value: str) -> tuple[int, int, int]:
    value = value.lstrip("#")
    if not re.fullmatch(r"[0-9a-fA-F]{6}", value):
        # Czech Radio blue
        value = "4f9fd8"
    return tuple(int(value[i:i + 2], 16) for i in (0, 2, 4))


def shade(color: tuple[int, int, int], k: float) -> tuple[int, int, int]:
    """k > 0 mixes in white, k < 0 black."""
    if k >= 0:
        return tuple(round(c + (255 - c) * k) for c in color)
    return tuple(round(c * (1 + k)) for c in color)


def hhmm(moment: datetime.datetime) -> str:
    return f"{moment.hour}:{moment.minute:02d}"


class Palette:
    def __init__(self, color: tuple[int, int, int]) -> None:
        self.top = color
        self.bottom = shade(color, -0.22)
        self.separator = shade(color, -0.4)
        self.dark = shade(color, -0.75)
        self.soft = shade(color, 0.85)
        self.pill = shade(color, 0.45)
        mask = Image.linear_gradient("L").resize((WIDTH, HEIGHT))
        self.background = Image.composite(Image.new("RGB", (WIDTH, HEIGHT), self.bottom),
                                          Image.new("RGB", (WIDTH, HEIGHT), self.top), mask)
        self.fade = self.make_fade()

    def make_fade(self) -> Image.Image:
        """Overlay of the picture: the background colour at its top and bottom edge."""
        # (position 0..1, alpha 0..1, colour)
        stops = ((0.0, 0.95, self.top), (0.3, 0.1, self.top), (0.75, 0.25, self.bottom), (1.0, 1.0, self.bottom))
        column = Image.new("RGBA", (1, PICTURE[1]))
        for y in range(PICTURE[1]):
            p = y / (PICTURE[1] - 1)
            for (p0, a0, c0), (p1, a1, c1) in zip(stops, stops[1:]):
                if p0 <= p <= p1:
                    k = (p - p0) / (p1 - p0)
                    color = tuple(round(u + (v - u) * k) for u, v in zip(c0, c1))
                    column.putpixel((0, y), (*color, round(255 * (a0 + (a1 - a0) * k))))
                    break
        return column.resize(PICTURE)


def render(fonts: Fonts, programme: Programme, pictures: Pictures, now: datetime.datetime, mono: float,
           palettes: dict) -> Image.Image:
    station = programme.station["attributes"] if programme.station else {}
    color = rgb(text(station.get("color"), 7))
    if color not in palettes:
        palettes.clear()
        palettes[color] = Palette(color)
    palette = palettes[color]
    frame = palette.background.copy()
    draw = ImageDraw.Draw(frame)

    index = programme.current(now)
    segment = programme.segments[index] if index is not None else None
    if segment is not None:
        title, subtitle = segment.title, shown_subtitle(segment.title, segment.subtitle)
    else:
        title, subtitle = text(station.get("title")) or programme.code, ""

    # picture: the episode's, else the cut-out of its host, else the station's
    host = None
    image = None
    if segment is not None and segment.picture:
        image = pictures.get(segment.picture[0], segment.picture[1], mono)
    if image is None and segment is not None:
        host = programme.host(segment)
        if host is not None:
            image = pictures.get(host[1], None, mono)
            if image is None:
                host = None
    if image is None:
        station_picture = picture_url(station.get("asset"))
        if station_picture:
            image = pictures.get(station_picture[0], station_picture[1], mono)

    if image is not None and host is None:
        top = AXIS_Y - PICTURE[1]
        frame.paste(image, (0, top))
        layer = frame.crop((0, top, WIDTH, AXIS_Y)).convert("RGBA")
        layer.alpha_composite(palette.fade)
        frame.paste(layer.convert("RGB"), (0, top))
    elif image is not None:
        layer = frame.convert("RGBA")
        layer.alpha_composite(image, ((WIDTH - image.width) // 2, AXIS_Y - image.height))
        frame = layer.convert("RGB")
        draw = ImageDraw.Draw(frame)
        name = host[0]
        if name:
            font = fonts.get(12, bold=True)
            name = fit(draw, name, font, 260)
            w = draw.textlength(name, font=font) + 24
            y = max(80, AXIS_Y - image.height - 26)
            draw.rounded_rectangle((160 - w / 2, y, 160 + w / 2, y + 20), radius=10, fill=palette.pill)
            draw.text((160, y + 10), name, font=font, fill=palette.dark, anchor="mm")

    # title: 21 px, smaller down to 16 px, then cut
    size = 21
    while size > 16 and draw.textlength(title, font=fonts.get(size, True)) > 300:
        size -= 1
    font = fonts.get(size, bold=True)
    draw.text((160, 28), fit(draw, title, font, 300), font=font, fill=(255, 255, 255), anchor="ms")
    font = fonts.get(12)
    for i, line in enumerate(wrap(draw, subtitle, font, 300, 2)):
        draw.text((160, 50 + i * 15), line, font=font, fill=palette.soft, anchor="ms")

    draw_axis(frame, fonts, programme, segment, palette, now)
    draw_info(draw, fonts, programme, index, palette)
    return frame


def draw_axis(frame: Image.Image, fonts: Fonts, programme: Programme, segment: Segment | None, palette: Palette,
              now: datetime.datetime) -> None:
    def x_of(moment: datetime.datetime) -> int:
        # whole pixels: the axis moves by 1 px every 60 / PPM seconds
        return 160 + round((moment - now).total_seconds() / 60 * PPM)

    overlay = Image.new("RGBA", frame.size, (0, 0, 0, 0))
    draw = ImageDraw.Draw(overlay)
    for item in programme.segments:
        x = x_of(item.since)
        if 0 <= x < WIDTH:
            draw.line((x, AXIS_Y - TICK, x, AXIS_Y), fill=(255, 255, 255, 178))
    draw.line((160, AXIS_Y, WIDTH, AXIS_Y), fill=(255, 255, 255, 115), width=2)
    draw.line((160, AXIS_Y - 40, 160, AXIS_Y), fill=(255, 255, 255, 178))
    frame.paste(Image.alpha_composite(frame.convert("RGBA"), overlay).convert("RGB"))

    draw = ImageDraw.Draw(frame)
    draw.rectangle((0, AXIS_Y - 1, 160, AXIS_Y + 1), fill=(255, 255, 255))
    draw.ellipse((155, AXIS_Y - 5, 165, AXIS_Y + 5), fill=palette.top, outline=(255, 255, 255), width=2)
    draw.rounded_rectangle((141, AXIS_Y + 7, 179, AXIS_Y + 21), radius=7, fill=(255, 255, 255))
    font = fonts.get(10)
    local = now.astimezone(programme.zone)
    draw.text((160, AXIS_Y + 14), hhmm(local), font=font, fill=palette.dark, anchor="mm")
    if segment is None:
        return
    for moment in (segment.since, segment.till):
        x = x_of(moment)
        # labels that would overlap the "now" bubble or leave the screen are left out
        if abs(x - 160) > 34 and 12 < x < WIDTH - 12:
            draw.text((x, AXIS_Y + 14), hhmm(moment.astimezone(programme.zone)), font=font, fill=palette.soft,
                      anchor="mm")


def draw_info(draw: ImageDraw.ImageDraw, fonts: Fonts, programme: Programme, index: int | None,
              palette: Palette) -> None:
    song = programme.song
    if song:
        artist, track = song
        font = fonts.get(16, bold=True)
        draw.text((14, AXIS_Y + 46), fit(draw, artist, font, 292), font=font, fill=(255, 255, 255), anchor="ls")
        font = fonts.get(13)
        draw.text((14, AXIS_Y + 65), fit(draw, track, font, 292), font=font, fill=palette.soft, anchor="ls")
        separator = AXIS_Y + 78
    else:
        separator = AXIS_Y + 32
    draw.line((14, separator, WIDTH - 14, separator), fill=palette.separator)
    bold, regular = fonts.get(12, bold=True), fonts.get(12)
    y = separator + 19
    following = programme.segments[index + 1:] if index is not None else []
    for item in following:
        if y > LIST_END:
            break
        label = hhmm(item.since.astimezone(programme.zone))
        draw.text((14, y), label, font=bold, fill=(255, 255, 255), anchor="ls")
        x = 14 + draw.textlength(label + "  ", font=bold)
        draw.text((x, y), fit(draw, item.title, regular, WIDTH - 14 - x), font=regular, fill=(255, 255, 255),
                  anchor="ls")
        y += 17


# ---------------------------------------------------------------- lcdd client


class Lcd:
    """lcdd over one keep-alive connection; a dropped connection is reopened once per request."""

    def __init__(self, conn: http.client.HTTPConnection) -> None:
        self.conn = conn
        # band -> digest of the pixels last drawn there
        self.drawn: dict[tuple, bytes] = {}
        self.ready = False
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

    def setup(self, brightness: int | None) -> None:
        self.request("GET", "/status")
        self.drawn.clear()
        if brightness is not None:
            # the brightness command also switches the screen on
            self.post_json("/brightness", {"level": brightness})
        self.post_json("/power", {"on": True})
        self.ready = True

    def draw(self, frame: Image.Image) -> None:
        for band in BANDS:
            x, y, w, h = band
            image = frame.crop((x, y, x + w, y + h))
            digest = hashlib.sha256(image.tobytes()).digest()
            if self.drawn.get(band) == digest:
                continue
            with io.BytesIO() as out:
                image.save(out, format="PNG", compress_level=1)
                body = out.getvalue()
            self.request("POST", f"/image?x={x}&y={y}&w={w}&h={h}", body, "image/png")
            self.drawn[band] = digest


# ---------------------------------------------------------------- main loop


def run(lcd: Lcd, web: Web, fonts: Fonts, args: argparse.Namespace, zone: datetime.tzinfo) -> None:
    programme = Programme(web, args.station, zone)
    pictures = Pictures(web)
    palettes: dict = {}
    retry_at = 0.0
    last_error = None
    while True:
        mono = time.monotonic()
        now = datetime.datetime.now(datetime.timezone.utc)
        programme.update(now, mono)
        frame = render(fonts, programme, pictures, now, mono, palettes)

        if lcd.ready and mono - lcd.last_request >= HEARTBEAT:
            try:
                lcd.request("GET", "/status")
            except (OSError, http.client.HTTPException):
                lcd.conn.close()
                lcd.ready = False
        if mono >= retry_at:
            try:
                if not lcd.ready:
                    lcd.setup(args.brightness)
                lcd.draw(frame)
                last_error = None
            except (OSError, http.client.HTTPException) as error:
                lcd.conn.close()
                # lcdd may have restarted: draw everything again
                lcd.ready = False
                retry_at = mono + RETRY
                message = f"lcdd: {error}"
                if message != last_error:
                    log(message)
                last_error = message
        # wake up at the next full second
        time.sleep(1.0 - time.time() % 1.0)


def snapshot(web: Web, fonts: Fonts, args: argparse.Namespace, zone: datetime.tzinfo) -> None:
    programme = Programme(web, args.station, zone)
    now = datetime.datetime.now(datetime.timezone.utc)
    mono = time.monotonic()
    programme.update(now, mono)
    if programme.station is None:
        raise SystemExit("station list could not be loaded")
    render(fonts, programme, Pictures(web), now, mono, {}).save(args.snapshot)


def main() -> None:
    parser = argparse.ArgumentParser(description="Live programme of a Czech Radio station for the lcdd USB LCD.")
    parser.add_argument("--station", metavar="CODE",
                        help="station code as in mujRozhlas, e.g. radiozurnal, dvojka, olomouc (--list-stations)")
    parser.add_argument("--url", default="http://127.0.0.1:8523", help="lcdd base URL (default: %(default)s)")
    parser.add_argument("--brightness", type=int, choices=range(101), metavar="0-100",
                        help="backlight after start (default: leave it as it is)")
    parser.add_argument("--font", help="TrueType font for text (default: DejaVu Sans)")
    parser.add_argument("--font-bold", help="TrueType font for titles (default: DejaVu Sans Bold)")
    parser.add_argument("--snapshot", metavar="FILE", help="render one screen to a PNG file and exit (no lcdd)")
    parser.add_argument("--list-stations", action="store_true", help="print the station codes and exit")
    args = parser.parse_args()

    url = urllib.parse.urlsplit(args.url)
    if url.scheme != "http" or not url.hostname:
        parser.error("--url must have the form http://host[:port]")
    if not args.list_stations and not args.station:
        parser.error("--station is required (see --list-stations)")

    Image.MAX_IMAGE_PIXELS = MAX_PIXELS
    try:
        zone = zoneinfo.ZoneInfo(TIMEZONE)
    except zoneinfo.ZoneInfoNotFoundError:
        log(f"warning: time zone {TIMEZONE} not found; using the local time zone")
        zone = datetime.datetime.now().astimezone().tzinfo
    # SIGTERM (systemd stop) ends the program like Ctrl+C
    signal.signal(signal.SIGTERM, lambda *_: sys.exit(0))

    try:
        with contextlib.closing(Web()) as web:
            if args.list_stations:
                programme = Programme(web, "", zone)
                for station in sorted(programme.load_stations(), key=lambda s: str(s["attributes"].get("code"))):
                    attributes = station["attributes"]
                    print(f"{attributes.get('code')}\t{attributes.get('title')}")
                return
            fonts = Fonts(args.font, args.font_bold)
            if args.snapshot:
                snapshot(web, fonts, args, zone)
                return
            # one connection is reused for all requests and closed on exit
            # lcdd answers within 5 s, so 10 s means something is wrong
            with contextlib.closing(http.client.HTTPConnection(url.hostname, url.port or 80, timeout=10)) as conn:
                run(Lcd(conn), web, fonts, args, zone)
    except (ApiError, OSError, http.client.HTTPException) as error:
        raise SystemExit(f"error: {error}")
    except KeyboardInterrupt:
        pass


if __name__ == "__main__":
    main()
