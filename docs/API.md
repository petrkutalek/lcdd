# lcdd HTTP API reference

This document is self-contained. It describes the HTTP API of `lcdd`, a daemon that drives a 3.5" USB LCD (320×480 pixels). Give it to a developer or an LLM that writes a client for the display. A machine-readable version of the same API is in [openapi.yaml](openapi.yaml) (OpenAPI 3.1).

API version: lcdd 2.3.0.

## 1. Essentials

- Base URL: `http://127.0.0.1:8523` (the default; the daemon is started with `--listen ADDR:PORT`).
- Plain HTTP/1.1 on a local address, with keep-alive (§2.1). No authentication.
- Display: **320 × 480 pixels, portrait**. Origin `(0, 0)` is the top-left corner; `x` grows to the right, `y` grows down. Valid pixels: `x` 0..319, `y` 0..479.
- Colors are stored as RGB565 (5 bits red, 6 green, 5 blue). `RRGGBB` values and image pixels are converted by dropping the low bits of each channel (`GET /framebuffer` expands them back by bit replication, e.g. `336699` reads back as `31659C`). Semi-transparent pixels are blended in 8 bits per channel before the conversion.
- The daemon keeps the whole display content in memory and sends only changed pixels to the device. Drawing the same content again costs nothing.
- Transfer speed to the device is about 246 kB/s: a full screen takes about 1.25 s, a 100×20 area about 16 ms.
- The display content survives USB disconnects: the daemon redraws it after the device comes back.

## 2. Request rules

These apply to every endpoint.

| Rule | Otherwise |
|---|---|
| No `Origin` header (browsers always send one; plain HTTP clients do not) | `403` |
| `Host` header is an IP literal or `localhost`, optionally with a port (HTTP clients set this automatically from the URL) | `403` |
| JSON bodies are sent with `Content-Type: application/json` | `415` |
| JSON bodies contain exactly the documented fields (unknown fields are refused) | `400` |
| Query strings contain only the documented parameters, each at most once | `400` |
| Image bodies at most 2 MiB (2 097 152 bytes), JSON bodies at most 4 KiB (4 096 bytes) | `413` |
| Request line and headers together at most 16 KiB (16 384 bytes) | `431` |
| The request line and headers arrive within 10 s, the body within 30 s | connection closed; `408` for the body |

Errors always come back as JSON:

```json
{"error": "human-readable message"}
```

A web page in a browser cannot use the API (the `Origin` rule). Call it from a backend process, a script or a command-line tool.

`413` is sent as soon as the announced `Content-Length` exceeds the limit, before the body is read; the daemon then closes the connection. A client that is still sending the body may see the connection closed before it reads the response. `431` and closed connections carry no JSON body.

### 2.1 Connections

| Item | Behavior |
|---|---|
| persistent connections | HTTP/1.1 connections stay open after a response (keep-alive). HTTP/1.0 connections stay open only with `Connection: keep-alive`. `Connection: close` in a request closes the connection after its response. |
| idle timeout | a connection is closed 10 s after its last response if no new request has arrived completely, without a response |
| request head timeout | the request line and all headers must arrive within 10 s of the connection being opened or of the previous response; otherwise the connection is closed without a response |
| body timeout | the whole body must arrive within 30 s; otherwise `408` |
| request head size | at most 16 KiB; otherwise `431` and the connection is closed |
| connections | at most 32 open at a time; a further connection is closed at once, without a response, until another one ends |
| pipelining | requests sent one after another on a connection without waiting are answered in order |
| `Keep-Alive` response header | not sent |

A client that sends updates regularly should keep one connection open and send one request at a time on it, for example one `http.client.HTTPConnection` in Python. If more than 10 s pass between two requests, the daemon has closed the connection in the meantime and the next request on it fails (in Python with `RemoteDisconnected` or `BrokenPipeError`): close the connection and send the request again on a new one. Every request of this API can be repeated without harm. `curl` reuses one connection for several URLs given in one command. The MCP bridge `lcdd-mcp` opens a new connection for each call.

## 3. Endpoints

| Method | Path | Purpose |
|---|---|---|
| `GET` | `/status` | connection, power, brightness, statistics |
| `GET` | `/framebuffer` | current display content as PNG |
| `POST` | `/power` | switch the display on or off |
| `POST` | `/brightness` | set the backlight brightness |
| `POST` | `/image` | draw a PNG or JPEG image into a rectangle |
| `POST` | `/fill` | fill a rectangle with one color |
| `POST` | `/refresh` | resend the whole content to the device |
| `POST` | `/reset` | restart the device, then redraw everything |

Any other path gives `404`. A known path with another method gives `405` with an `Allow` header.

### 3.1 `GET /status`

Response `200`, `application/json`:

```json
{
  "connected": true,
  "sub_revision": "USBMONITOR_3_5",
  "width": 320,
  "height": 480,
  "orientation": "portrait",
  "power": "on",
  "brightness": 50,
  "stats": {
    "flushes": 12,
    "commands": 30,
    "bytes": 401234,
    "connects": 1,
    "resets": 0,
    "hello_unanswered": 0,
    "last_flush": {"rects": 1, "bytes": 2406, "ms": 10}
  },
  "worker": {"phase": "idle", "last_progress_ms": 312, "stalled": false}
}
```

| Field | Type | Meaning |
|---|---|---|
| `connected` | bool | the serial device is open |
| `sub_revision` | string or `null` | device identification from its HELLO reply; `null` before the first connect or if unknown |
| `width`, `height` | integer | display size in pixels (320, 480) |
| `orientation` | string | always `"portrait"` |
| `power` | string | `"on"`, `"off"`, or `"off-until-image"` (off until the first drawing request, see §3.3) |
| `brightness` | integer | 0..100, the requested level |
| `stats.flushes` | integer | number of transfers to the device since start |
| `stats.commands` | integer | number of device commands sent |
| `stats.bytes` | integer | bytes sent to the device |
| `stats.connects` | integer | successful (re)connects to the device |
| `stats.resets` | integer | RESET commands sent to the device (`POST /reset`) |
| `stats.hello_unanswered` | integer | identification requests (HELLO) that got no reply within 1 s at a (re)connect; HELLO is sent up to 3 times in all. Without any reply `sub_revision` is `null` and the daemon carries on |
| `stats.last_flush` | object | the most recent transfer, see *Flush report* in §3.5 |
| `worker.phase` | string | what the serial worker is doing: `connect` (opening the device or waiting for it), `idle`, `hello` (waiting for the device's identification), `write`, `drain` (waiting until the data has gone to the device), `reset` (waiting for the device to leave USB after `POST /reset`), `stopped` |
| `worker.last_progress_ms` | integer | milliseconds since the serial worker last made progress; below about 1000 while it waits for work |
| `worker.stalled` | bool | no progress for 10 s: the worker is blocked, typically because the device has stopped taking data (DESIGN §4.8). Drawing requests with `wait=1` then get `503`. A re-plug or a re-enumeration of the USB device (`lcdd usb-reset`, README) ends it |

### 3.2 `GET /framebuffer`

Response `200`, `image/png`, 320×480, RGB, 8 bits per channel. It is the content the daemon holds for the display. When the device is connected and the last transfer has finished, the panel shows this content, except that colors whose RGB565 bytes equal a device command code are sent with red one step or blue up to two steps away (about 10 % of the RGB565 colors, see [DESIGN.md §3.3](DESIGN.md#33-properties-relevant-to-the-design) item 9).

### 3.3 `POST /power`

Request, `application/json`:

```json
{"on": true}
```

Response `200`: the status object (§3.1).

- The call returns after the command has been sent to the device, at most 5 s (`503` after that, §4).
- Drawing works while the display is off. The changes are sent to the device and appear when it is switched on.
- Depending on how the daemon was started (`--initial-power`), the display may start as `"off-until-image"`. The first `/image` or `/fill` then switches it on. `POST /power` overrides this at any time.

### 3.4 `POST /brightness`

Request, `application/json`:

```json
{"level": 30}
```

`level`: integer 0..100. 0 is dark, 100 is the brightest.

Response `200`: the status object. Values outside 0..100 give `400`.

While the display is off, the level is stored and applied when the display is switched on.

### 3.5 `POST /image`

Draws an image into the rectangle `x, y, w, h`.

Query parameters:

| Name | Required | Type | Meaning |
|---|---|---|---|
| `x` | yes | integer | left edge, 0..319 |
| `y` | yes | integer | top edge, 0..479 |
| `w` | yes | integer | width, at least 1, `x + w ≤ 320` |
| `h` | yes | integer | height, at least 1, `y + h ≤ 480` |
| `wait` | no | `0` or `1` | default `1`; see §3.9 |

Body: the raw bytes of a PNG or JPEG file, with `Content-Type: image/png` or `image/jpeg`. The file type is detected from the content; the two content types are interchangeable.

Rules:
- The image must be **exactly `w` × `h` pixels**. It is never scaled or cropped. Otherwise `422`.
- The rectangle must lie completely on the display. Otherwise `400`.
- PNG transparency is composited over the current content (straight alpha): alpha 0 keeps the existing pixel, alpha 255 replaces it. JPEG is always opaque.
- Other formats (GIF, BMP, WebP, …) give `415`. A broken PNG or JPEG gives `422`.

Response with `wait=1` (default): `200`, *draw result*:

```json
{"flushed": true, "flush": {"rects": 1, "bytes": 4006, "ms": 16}}
```

Response with `wait=0`: `202`:

```json
{"flushed": false, "flush": null}
```

*Flush report* (`flush`, and `stats.last_flush` in the status):

| Field | Type | Meaning |
|---|---|---|
| `rects` | integer | rectangles sent in that transfer (0 if nothing changed) |
| `bytes` | integer | bytes sent to the device |
| `ms` | integer | duration of the transfer in whole milliseconds, rounded to the nearest |

The transfer can include changes of other requests made at the same time.

### 3.6 `POST /fill`

Fills a rectangle with one color.

Query parameter: `wait` (optional, `0` or `1`, default `1`).

Request, `application/json`:

```json
{"x": 0, "y": 0, "w": 320, "h": 40, "color": "003366"}
```

| Field | Type | Meaning |
|---|---|---|
| `x`, `y`, `w`, `h` | integer | rectangle, same rules as for `/image` |
| `color` | string | exactly 6 hex digits `RRGGBB`, upper or lower case, no `#` |

Response: draw result, `200` (`wait=1`) or `202` (`wait=0`).

### 3.7 `POST /refresh`

Sends the whole display content to the device again (about 1.25 s). No body. Use it if the panel content is suspected to differ from `/framebuffer`, for example after the device was disturbed by another program. The daemon redraws on its own after a reconnect, so this is rarely needed.

Query parameter: `wait` (optional, `0` or `1`, default `1`).

Response: draw result, `200` or `202`.

### 3.8 `POST /reset`

Sends the RESET command. The device restarts, disconnects from USB and enumerates again, which takes a few seconds. The daemon reopens it, initializes it and redraws the whole content with the current power state and brightness, as after an unplug. No body. Use it when the panel shows wrong content that `/refresh` does not fix, or after a system resume (sleep hook in the [README](../README.md#after-a-system-resume)). Some modules ignore drawing after a reset until they are replugged ([DESIGN.md §4.7](DESIGN.md#47-reset)), so do not send it routinely.

Query parameter: `wait` (optional, `0` or `1`, default `1`). With `wait=1` the response comes after the redraw, at most after 15 s (else `503`). If the device is not connected, nothing is sent: the next connect initializes it anyway.

Response: draw result, `200` or `202`. The flush report is that of the redraw (`rects: 1`, `bytes: 307206`, plus 12 B if the screen is on).

### 3.9 `wait`

| | `wait=1` (default) | `wait=0` |
|---|---|---|
| Response | after the change has been sent to the device | immediately |
| Status code | `200` | `202` |
| Device disconnected | `503` after 5 s (`/reset`: 15 s) | `202` |
| Use for | normal updates; natural flow control | fire-and-forget updates at a high rate |

With `wait=0`, rapid updates of the same area are merged: only the latest content is sent. In both modes the change is kept in memory and drawn as soon as the device is available.

`POST /power` and `POST /brightness` always wait.

## 4. Status codes

| Code | Meaning | What to do |
|---|---|---|
| `200` | done | – |
| `202` | accepted (`wait=0`) | – |
| `400` | bad parameters or JSON, rectangle empty or off the display, brightness out of range, bad color | fix the request |
| `403` | `Origin` header present, or `Host` not local | call from a non-browser client, use `127.0.0.1` or `localhost` in the URL |
| `404` | unknown path | – |
| `405` | wrong method; see `Allow` | – |
| `408` | the body did not arrive within 30 s | send the body right after the headers |
| `413` | body too large (images 2 MiB, JSON 4 KiB) | send a smaller image; strip metadata (EXIF, ICC profiles, text chunks) |
| `415` | wrong `Content-Type`, or the image is neither PNG nor JPEG | – |
| `422` | image cannot be decoded, or its size is not `w`×`h` | render the image at exactly `w`×`h` |
| `431` | request line and headers larger than 16 KiB (no JSON body) | send fewer or shorter headers |
| `500` | internal error in the daemon; it keeps serving | report it with the daemon log |
| `503` | the change is stored but could not be sent within 5 s (`/reset`: 15 s; device unplugged or busy) | retry later or check `GET /status` (`connected`); the change is drawn after reconnect anyway |

## 5. Client guidelines

- **Draw only what changes.** Divide the screen into areas (header, values, footer) and post each area as its own image when it changes. A 100×20 field takes about 16 ms; the full screen 1.25 s.
- **Do not worry about redundant updates.** Posting unchanged content sends nothing to the device (`"rects": 0`).
- **Render text yourself.** The API has no text drawing. Render text into a PNG of the area's exact size, e.g. with Pillow, and post it.
- **Prefer PNG for UI graphics** (sharp, small for flat colors). Use JPEG for photos.
- **Design for RGB565.** Flat colors look best; smooth gradients show bands.
- **Use transparency** to draw shapes or text over existing content without redrawing the background.
- **Check `GET /status`** at startup: `connected` and `power`. Switch the display on with `POST /power {"on": true}` if needed.
- **Handle `503`** as "not shown yet", not as a lost update.
- **Use one connection, one request at a time.** All transfers to the device go through one serial line, so parallel requests do not finish sooner. At most 32 connections can be open at a time (§2.1).

## 6. Examples

curl:

```bash
curl -s http://127.0.0.1:8523/status
```

```bash
curl -s -H 'Content-Type: application/json' -d '{"on": true}' http://127.0.0.1:8523/power
```

```bash
curl -s -H 'Content-Type: application/json' -d '{"x":0,"y":0,"w":320,"h":40,"color":"003366"}' http://127.0.0.1:8523/fill
```

```bash
curl -s --data-binary @header.png -H 'Content-Type: image/png' 'http://127.0.0.1:8523/image?x=0&y=0&w=320&h=40'
```

```bash
curl -s http://127.0.0.1:8523/framebuffer -o screen.png
```

Python (standard library only for HTTP; Pillow to render text; run with `uv run clock.py`):

```python
# /// script
# requires-python = ">=3.10"
# dependencies = ["pillow"]
# ///
"""Shows the current time in a 320x60 field at the top of the display."""
import contextlib
import http.client
import io
import json
import time

from PIL import Image, ImageDraw, ImageFont

HOST, PORT = "127.0.0.1", 8523


def call(conn, method, path, body=b"", content_type=None):
    headers = {"Content-Type": content_type} if content_type else {}
    for attempt in range(2):
        try:
            conn.request(method, path, body=body, headers=headers)
            resp = conn.getresponse()
            data = resp.read()
            break
        except (http.client.RemoteDisconnected, BrokenPipeError, ConnectionResetError):
            # the daemon closed the idle connection (§2.1): send once more on a new one
            conn.close()
            if attempt:
                raise
    if resp.status not in (200, 202):
        raise RuntimeError(f"{method} {path}: HTTP {resp.status}: {data.decode(errors='replace')}")
    return json.loads(data) if resp.getheader("Content-Type") == "application/json" else data


def draw_png(conn, x, y, img):
    with io.BytesIO() as buf:
        img.save(buf, "PNG")
        png = buf.getvalue()
    w, h = img.size
    return call(conn, "POST", f"/image?x={x}&y={y}&w={w}&h={h}", png, "image/png")


def main():
    font = ImageFont.load_default(size=40)
    # one connection for all requests, closed on exit
    with contextlib.closing(http.client.HTTPConnection(HOST, PORT, timeout=10)) as conn:
        call(conn, "POST", "/power", json.dumps({"on": True}).encode(), "application/json")
        while True:
            img = Image.new("RGB", (320, 60), (0, 51, 102))
            draw = ImageDraw.Draw(img)
            draw.text((160, 30), time.strftime("%H:%M:%S"), font=font, fill=(255, 255, 255), anchor="mm")
            # only the changed digits are sent to the device
            draw_png(conn, 0, 0, img)
            time.sleep(1)


if __name__ == "__main__":
    main()
```

## 7. Limits and behavior summary

| Item | Value |
|---|---|
| display | 320 × 480 px, portrait, RGB565 |
| image formats | PNG (with alpha), JPEG |
| image size | exactly `w` × `h`, at most 320 × 480 |
| max request body | images 2 MiB, JSON 4 KiB |
| max request line and headers | 16 KiB |
| connections | at most 32 open; closed after 10 s without a request |
| wait timeout | 5 s |
| throughput to device | about 246 kB/s (full screen 1.25 s) |
| authentication | none; local access only |
| state persistence | in memory only; a daemon restart starts with the configured background or splash |

## 8. MCP

For LLM agents that use MCP (Model Context Protocol) instead of HTTP, the separate program `lcdd-mcp` exposes these functions, except `POST /reset`, as MCP tools over stdio: `get_status`, `get_screenshot`, `set_power`, `set_brightness`, `draw_image` (base64 PNG/JPEG), `fill_rect`, `refresh`. See [DESIGN.md §11](DESIGN.md#11-mcp-bridge-lcdd-mcp).
