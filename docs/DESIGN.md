# lcdd: design and technical analysis

## 1. Scope

**In scope**
- Display on/off and brightness.
- Drawing a PNG or JPEG image into a rectangle `x, y, w, h`, with alpha compositing.
- Filling a rectangle with one color, redrawing the whole display, reading back the content as PNG.
- Built-in splash screen at start.
- Reconnect after the device is unplugged.
- MCP access for LLM clients through the separate bridge `lcdd-mcp`.

**Out of scope**
- Port autodetection.
- Runtime orientation changes.
- Image scaling.
- Configuration files and environment variables.
- Other commands of the display (clear, pixel lists); mirror only reset to normal at INIT (§4.4), RESET only on request (§4.7).

### Decisions

| Topic | Decision |
|---|---|
| Serial device | given as a positional CLI argument, never autodetected |
| Configuration | command line only |
| Default listen address | `127.0.0.1:8523` |
| Concurrency model | HTTP on `hyper` 1 over a small `tokio` runtime; the serial port in its own std thread (rationale in §9) |
| Orientation | compile-time constant **portrait** (measured: same throughput as landscape, §10.2) |
| Write mode | header in its **own `write()`**, payload in chunks of `width·8` bytes (a multiple of 64 B), as in Python. Combined writes are not drawn by the device (§10.3) |
| Per-command overhead `C` | compile-time constant **32 B** (measured ≈ 27 B incl. header with split writes, §10.2) |
| `wait` timeout | **5 s** (full frame takes 1.25 s) |
| Rectangle outside the display | `400` |
| Image size ≠ `w`×`h` | `422`, no scaling |
| Completion of drawing requests | `wait=1` by default (answer after the data reached the device, §6.1) |
| MCP | only as a separate bridge `lcdd-mcp` (MCP over stdio ↔ the daemon's REST API); the daemon itself has no MCP code path and no `/mcp` endpoint (§11) |
| Power after start | `--initial-power off\|on\|first-image\|splash`, default `splash` (the built-in splash screen is drawn while the screen is off, then the screen turns on) |
| Power at exit | `--on-exit off\|keep`, default `off`: on `SIGTERM`/`SIGINT` the screen is switched off (§4.6) |
| Splash screen | built into the binary (`include_bytes!`, `assets/splash.png`), shown with `--initial-power splash`; no file access at runtime |

## 2. Hardware

| Property | Value |
|---|---|
| Panel | 320×480 IPS, RGB565 |
| Interface | USB CDC ACM (`/dev/ttyACM*`), VID `0x1a86`, PID `0x5722`, serial `USB35INCHIPSV2` |
| Identification | HELLO reply `01 01 01 01 01 01`, i.e. sub-revision `USBMONITOR_3_5` |
| Line settings | 115200 Bd, 8N1, no hardware flow control |

With CDC ACM the baud rate set on the host does not limit throughput: data travels as USB bulk transfers. The real throughput is limited by the device firmware and is measured with `lcdd bench`.

## 3. Protocol (rev. A)

Source: `library/lcd/lcd_comm_rev_a.py`, `lcd_comm.py` and `serialize.py` from turing-smart-screen-python. The vendor's own description of the same protocol is compared in §3.4.

### 3.1 Command header

![command header](command-header.svg)

Every command starts with 6 bytes:
- four 10-bit coordinates `x, y, ex, ey`, packed big-endian into 40 bits,
- one command code byte.

Coordinates are logical, i.e. relative to the current orientation. `ex` and `ey` are inclusive.

### 3.2 Commands used

| Command | Code | Encoding | Example (hex) |
|---|---|---|---|
| HELLO | 69 | 6× `0x45` | `45 45 45 45 45 45` → reply `01×6` |
| SCREEN_OFF | 108 | header, coords 0 | `00 00 00 00 00 6C` |
| SCREEN_ON | 109 | header, coords 0 | `00 00 00 00 00 6D` |
| SET_BRIGHTNESS | 110 | `x = 255·(100−level)/100`; 0 = brightest, 255 = darkest. Also switches the screen on (§3.3 item 7) | 50 %: `1F C0 00 00 00 6E` |
| SET_MIRROR | 122 | 16 B: header, mode (0 = normal), zero padding; sent at INIT with mode 0 | normal: `00 00 00 00 00 7A 00 00 00 00 00 00 00 00 00 00` |
| RESET | 101 | header, coords 0; the device restarts and enumerates again (§4.7) | `00 00 00 00 00 65` |
| SET_ORIENTATION | 121 | 16 B: header, `orientation+100`, width BE, height BE, zero padding | portrait: `00 00 00 00 00 79 64 01 40 01 E0 00 00 00 00 00` |
| DISPLAY_BITMAP | 197 | header `x0,y0,x1,y1`, then `w·h·2` bytes RGB565 LE, row-major | full screen: `00 00 04 FD DF C5` + 307 200 B |

Orientation values: `PORTRAIT=0`, `REVERSE_PORTRAIT=1`, `LANDSCAPE=2`, `REVERSE_LANDSCAPE=3`. The Python implementation defaults to PORTRAIT in every place. The orientation the panel has after power-up cannot be read from the code, so lcdd sends `SET_ORIENTATION` at start and after every reconnect.

Pixel format: `(r >> 3) << 11 | (g >> 2) << 5 | (b >> 3)`, little-endian.

### 3.3 Properties relevant to the design

1. **No acknowledgements.** The device answers only HELLO. Nothing confirms that a bitmap was drawn.
2. **Commands must not interleave with bitmap payload.** The Python code prevents that with a mutex around its queue. In lcdd a single thread owns the port, so interleaving cannot happen by construction.
3. **Write pattern.** The Python code writes the header on its own and the payload in chunks of `display_width·8` bytes. Over USB the byte stream is the same as with one combined write, and `lcdd bench` measures equal timings for large transfers (combined is about twice as fast for tiny ones, §10.2). The device nevertheless does not draw combined writes: a filmed benchmark run shows no change during all combined cases (§10.3). lcdd therefore writes the header on its own and the payload in chunks, like Python.
   A likely explanation comes from upstream PR [mathoudebine/turing-smart-screen-python#1138](https://github.com/mathoudebine/turing-smart-screen-python/pull/1138) (issue #7, macOS): the firmware processes data **per 64-byte USB packet**. A short packet in the middle of the pixel data is drawn padded with stale bytes, and a zero-length packet is drawn as a duplicate packet; either puts the pixel stream out of step. A combined write puts the header and the first 58 payload bytes into one packet. Not verified on the tested module; probe step 5 of §10.3 does not fit it.
   On Linux, cdc-acm sends every `write()` as whole 64-byte packets plus at most one short packet at its end, and sends no zero-length packet unless the device has the `SEND_ZERO_PACKET` quirk. With the header in its own `write()` and payload chunks that are a multiple of 64 bytes (`BITMAP_CHUNK` = 2560 B, checked at compile time against `USB_PACKET`), the only short packet of a bitmap is its last one, past which nothing is drawn. This matches §10.4, where rectangles whose payload is not a multiple of 64 bytes (100×20, 1×1) were drawn correctly. The PR also reports that a pixel counter out of step swallows further commands, RESET included, as pixel data.
   To check the absence of zero-length packets: with `usbmon`, the bulk OUT URBs of a flush are 6 B (headers) and up to 2560 B (payload), none of length 0 (HW-TESTING §8.13).
4. **Python drops the alpha channel** without compositing. lcdd composites onto the current framebuffer, so transparent PNGs draw correctly.
5. **Brightness:** Python computes `int(255 - level/100*255)` in floating point. That gives 203 for level 20, where the exact value is 204. lcdd uses exact integer arithmetic.
6. **Orientation and throughput:** the amount of data is the same in every orientation (`w·h·2` bytes plus 6 bytes of header). Measured: 246.9 kB/s in portrait and 246.0 kB/s in landscape, no difference (§10.2).
7. **Two commands switch the screen on.** `SCREEN_ON` (109) switches the screen on; `SET_BRIGHTNESS` (110) switches it on and sets the brightness. The vendor's description lists both as wake commands (§3.4), and the device behaves so (§10.5): a `SET_BRIGHTNESS` sent while the screen is off switches the screen and its backlight on. `SCREEN_OFF` switches the screen off completely, backlight included; bitmaps sent after it do not switch it on (§10.2). lcdd therefore sends `SET_BRIGHTNESS` only while the screen is on, right after `SCREEN_ON`, and at init sends the mirror mode and the orientation before `SCREEN_OFF`, so that only bitmaps follow `SCREEN_OFF` while the screen is to stay off.
8. **Unused commands.** The Python code also defines CLEAR (white, portrait only) and TO_BLACK (untested). DISPLAY_PIXELS (195) is defined only for next-gen UsbMonitor devices and its format is not in the source. None of these are used. SET_MIRROR is sent only at INIT with mode 0 (§4.4), RESET only on `POST /reset` (§4.7).
9. **Lost bytes turn pixel data into commands** ([issue #9](https://github.com/petrkutalek/lcdd/issues/9)). Under sustained load the firmware loses bytes that USB has delivered and acknowledged; usbmon shows a correct stream from the host. The pixel counter of a bitmap then runs into the following bytes, and the firmware parses later pixel data as 6-byte commands, with the command code in byte 5 of each group. A captured case: one byte lost before a rectangle of color `0x776E` (bytes `6E 77`) gave `SET_BRIGHTNESS` with values 278 and 477, and the display became much brighter. The protocol has no acknowledgement, so the loss cannot be detected. lcdd therefore sends no pixel byte equal to a command code (`proto::COMMAND_CODES`: the codes of §3.2 and item 8, and the unnamed codes 40 and 41 of the Python implementation). In the high byte (`rrrrrggg`) red moves one step down, or up where that is not safe; in the low byte (`gggbbbbb`) blue moves at most two steps; green never changes (`proto::wire_pixel`). About 10 % of the RGB565 colors change (6 487 of 65 536); the desired FB, the panel FB and `GET /framebuffer` keep the exact values. On the display a changed color takes the color of a neighboring step: in a ramp two or three neighboring steps merge. Which steps merge depends on the other channel bits; with green 43 and red 0, blue steps 4–6 and 11–13 merge into one band each. Of the test patterns, `03_ramps` loses red step 5 (equal to step 4), and a few grays in `03_ramps`, `05_gamma` and `06_levels` move by one step; `17_command_codes` shows the effect (HW-TESTING §8.9, §8.14). A shifted bitmap can still be drawn wrong until its area changes again; header bytes are not changed, and firmware commands not listed in the Python implementation are not covered.
10. **A last USB packet of 6, 12 or 16 bytes is not drawn** (§10.7). A bitmap payload goes out as full 64-byte packets and one short packet of `len % 64` bytes (item 3). If that short packet has 6, 12 or 16 bytes, the device leaves it out: a bitmap of 3, 6 or 8 pixels, whatever its shape (1×6, 6×1, 2×3, 2×4, …), leaves the panel unchanged, and one of 35, 38 or 40 pixels (64 + 6, 12 or 16 bytes) or 8×161 pixels (2 560 + 16 bytes) is drawn without its last 3, 6 or 8 pixels. How the payload is split into write() calls makes no difference as long as the pieces are whole packets, because the packets on the bus stay the same. The lengths are those of one short command, two short commands and one long command (§3.2); a likely explanation is that the firmware takes a short packet of such a length for commands, but its code is not available. Short packets of other lengths (2–62 bytes) are drawn, and the following commands are not affected. The protocol has no acknowledgement, so the daemon cannot detect it: the panel FB recorded the pixels as drawn, and they stayed wrong until their area changed again (one-pixel steps of a progress bar, remnants of erased text). lcdd therefore enlarges a rectangle whose pixel count modulo 32 is 3, 6 or 8 to the smallest one around it, by up to two columns or rows, whose payload ends otherwise (`diff::drawable`); the extra pixels are sent with their desired values. On the 320×480 display every size has such a rectangle; the largest addition is 478 pixels.

### 3.4 Comparison with the vendor's description

Source: [xushouzun/TurzxOpenSource](https://github.com/xushouzun/TurzxOpenSource), `docs/serial-protocol.md` at commit `3268dc3` (2026-11-25), and the code that implements it in the vendor's Windows program "Studio": `src/TURZX.WinUsbDisplay.Studio/NativeTheme/NativeThemeSerialSession.cs` and `NativeThemeDevice.cs`. The document describes the device `1A86:5722` with `USB35INCH` in its USB instance name, the same device as in §2. It calls commands "registers". This comparison is a document review only; nothing in it was run on the hardware.

**Agrees**

| Topic | Vendor | lcdd (§2, §3) |
|---|---|---|
| Identification | VID:PID `1A86:5722`, `USB35INCH` in the instance name. A code comment says the same VID:PID is also used by other device types (e.g. digit displays), told apart by `USB35INCH` | VID `0x1a86`, PID `0x5722`, serial `USB35INCHIPSV2` |
| Line settings | 115200 Bd, 8N1, no flow control, DTR and RTS on | 115200 Bd, 8N1, `CRTSCTS` cleared. lcdd does not set the modem lines itself; the Linux tty layer raises DTR and RTS when the port is opened with a baud rate other than 0 |
| Header | 6 bytes, four 10-bit coordinates X, Y, EndX, EndY, then the command byte; same bit layout, end coordinates inclusive | §3.1. The vendor's example `00 00 07 7D 3F C5` (480×320) decodes to `0, 0, 479, 319` |
| 16-byte commands | the header takes the first 6 bytes of the 16-byte buffer, data from byte 6. A code comment: sending 6 + 16 bytes makes the firmware read 6 extra bytes and puts the following brightness and image commands out of step | `SET_ORIENTATION` is 16 bytes in total, written with one `write()` |
| SET_BRIGHTNESS (110) | "wake / backlight": `X = 255 − level`, level 0 darkest, 255 brightest; level 0 = `3F C0 00 00 00 6E` | `x` = 0 brightest, 255 darkest; same bytes. Switches the screen on as well (§3.3 item 7) |
| SCREEN_ON (109) | "wake", coordinates 0 | same |
| SET_ORIENTATION (121) | byte 6 = 100 + type, width and height big-endian in bytes 7–10; landscape 480×320 = `… 79 66 01 E0 01 40 …` | same encoding; portrait = `… 79 64 01 40 01 E0 …` |
| Orientation types | 0, 1 portrait; 2 landscape, 3 landscape inverted | `PORTRAIT=0`, `REVERSE_PORTRAIT=1`, `LANDSCAPE=2`, `REVERSE_LANDSCAPE=3` |
| SET_MIRROR (122) | 16 bytes, byte 6 = mode, 0 = normal | same; lcdd sends mode 0 at INIT (§3.2) |
| DISPLAY_BITMAP (197) | header with the rectangle, then RGB565, row-major, no row padding, low byte first; also used for changed regions only | §3.2, §5 |
| Pixel conversion | `(r >> 3) << 11 \| (g >> 2) << 5 \| (b >> 3)` | same formula |
| No acknowledgements | Studio reads nothing from the port; write errors are the only feedback | §3.3 item 1 |
| No interleaving | one region or frame at a time | §3.3 item 2 |

**Write pattern.** The document does not describe it; the code does. `SendRegion` writes the 6-byte header on its own, waits 10 ms, writes the whole pixel payload with one `Write()`, and waits 10 ms again. Other commands, 16-byte ones included, are one `Write()` each. This fits §10.3: the vendor's program also never puts the header and the payload into one write, and probe step 4 (header separate, payload in one `write()`) was drawn on the tested module. lcdd sends without the 10 ms pauses; with split writes no ignored data was observed (§10.4), but under sustained load the firmware loses bytes all the same (§3.3 item 9). Whether the pauses would change that is not known. The vendor's payload is not cut into chunks; how the Windows driver splits it into USB packets is not documented.

**Differs**

| Topic | Vendor | lcdd and measurements | Effect on lcdd |
|---|---|---|---|
| Transport | "CH340 serial port", a Windows COM port | on Linux the device binds to `cdc_acm` and appears as `/dev/ttyACM*` (§2). `0x1a86` is the vendor ID of WCH, the maker of the CH340 | none; the byte stream is the same |
| Throughput | "at 115200 8N1 a full frame takes about 27 seconds" (307 200 B × 10 bit / 115 200 Bd = 26.7 s); Studio sends changed regions once per second | measured 246 kB/s, a full frame in 1.25 s; the baud rate setting has no effect (§10.2) | none; the vendor figure follows from the nominal baud rate, not from a measurement in the document |
| Connection check | command 255, coordinates 0 (`00 00 00 00 00 FF`); no reply is read | HELLO (6× `0x45`, code 69), reply `01×6` | none. The vendor document does not mention HELLO |
| Start-up | open; 100 ms; 255; 100 ms; brightness `X = 0` (brightest); `SCREEN_ON`; 100 ms; mirror 0; orientation; 500 ms; brightness; full frame drawn while the screen is on | HELLO; mirror 0; orientation; `SCREEN_OFF`; full frame while off; `SCREEN_ON`; brightness; no pauses (§4.4) | none. The vendor wakes the screen with both wake commands (brightness, then `SCREEN_ON`) and draws while it is on; lcdd draws while the screen is off and then wakes it with `SCREEN_ON` followed by brightness |
| Mirror mode | set to 0 at every start | set to 0 at INIT, after HELLO and before the orientation | none |
| Native canvas | "the device canvas is 480 × 320"; landscape type 2 is Studio's default | panel 320×480; lcdd always sends portrait (type 0) | none; `SET_ORIENTATION` sets the logical size in every case |

**Not in the vendor document.** `SCREEN_OFF` (108), RESET (101), HELLO (69), CLEAR (102), TO_BLACK (103), DISPLAY_PIXELS (195) and the codes 40 and 41 are not mentioned; Studio has no screen-off function. The document therefore has nothing on switching the screen off, on the per-packet processing of §3.3 item 3, on lost bytes (§3.3 item 9, [issue #9](https://github.com/petrkutalek/lcdd/issues/9)), or on the reset risk of §4.7.

**Open points** (for a later hardware test):

1. **Code 255 is not in `proto::COMMAND_CODES`.** The vendor lists 255 as a command. Pixel bytes `0xFF` are therefore sent unchanged, and after a byte loss (§3.3 item 9) a `0xFF` in byte 5 of a 6-byte group would be read as that command. What the firmware does with it is not documented. Adding 255 to the list would change every pixel byte `0xFF`, which includes both bytes of white (`0xFFFF`).
2. **Reply to 255.** The vendor never reads from the port, so whether the device answers 255 is not known. HELLO (§3.2) stays the connection check of lcdd.

Whether a mirror mode set by another program survives a reset or a USB power cycle is not documented either; lcdd sets mode 0 at every INIT, so it does not depend on it.

## 4. Architecture

![architecture](architecture.svg)

### 4.1 Two framebuffers

| Buffer | Owner | Meaning |
|---|---|---|
| **desired FB** | shared, `Mutex` | content clients want on the display; every change increments `write_gen` |
| **panel FB** | serial worker only | content that is on the panel; has a `valid` flag |

### 4.2 Serial worker loop

1. Wait on a `Condvar` until there is work: a new `write_gen`, a refresh, a reset (§4.7), a stop request (§4.6), an invalid panel FB (after a (re)connect), or a power or brightness state that differs from what was last sent. While idle, check the port for hang-up once per second.
2. Under the lock: note `write_gen`, the power state and the brightness, diff the desired FB against the panel FB, copy the pixels of the resulting rectangles (§5), unlock. The diff covers the whole screen (153 600 `u16` comparisons), so no dirty-region bookkeeping is needed. If the panel FB is invalid, every pixel counts as changed.
3. Without the lock, send the flush in the order of §4.4: `SCREEN_OFF` if needed, the rectangles (pixel bytes that equal a command code replaced, §3.3 item 9), `tcdrain()`, `SCREEN_ON` and brightness if needed, `tcdrain()`. Bitmaps are sent whatever the power state; the panel keeps pixels sent while it is off. HTTP handlers are never blocked for the duration of a serial transfer.
4. Update the panel FB, set `flushed_gen` to the noted `write_gen`, update the statistics and publish the flush in the flush log: a `tokio::sync::watch` channel holding the latest flushed generation and the reports of the last 16 flushes, each with the range of generations it carried. HTTP handlers waiting for a generation wake up and take the report of the flush that carried their change (§6.1). A write error instead marks the port as disconnected (§4.3).

The worker sleeps on a `Condvar` because it is a std thread; the HTTP side never blocks on it. It only takes the `Mutex` for short updates of the desired FB and notifies the `Condvar`.

The REST handlers do not touch the framebuffers directly. They call a small service layer (`Service` in `src/service.rs`).

### 4.3 Consequences

- **Coalescing.** When clients write faster than the port can transfer, intermediate states are skipped and only the latest content is sent.
- **Diff after quantization.** Changes that disappear in RGB565, such as JPEG noise in the low bits, are not sent.
- **Recovery.** Two things count as a disconnect: a write error, and a hang-up on the descriptor. The hang-up is checked with `poll()` every second while idle, without sending anything to the device. A disconnect marks the panel FB as invalid. The worker then tries to reopen the same device path once per second. After it succeeds it sends HELLO, the mirror mode, the orientation and `SCREEN_OFF` (INIT). HELLO is sent again when no reply arrives within 1 s, at most 3 times in all (`HELLO_ATTEMPTS`): the module was seen to leave a single HELLO unanswered and to answer the next one (§10.8). Any reply ends the attempts; one that is not `01×6` is logged in hex, and an answer after a miss is logged with its attempt. Without any reply the daemon logs a warning and carries on as with a rev. A display, so a firmware that takes no data blocks in the following `tcdrain()` and is reported as a stall (§4.8). `stats.hello_unanswered` counts the misses. After INIT the daemon runs a normal flush: a full redraw from the desired FB, and `SCREEN_ON` followed by the brightness if the power state is on. Clients can keep posting images while the device is disconnected; with `wait=1` they get `503` after the timeout.
- **Start.** The desired FB is filled with `--background`. The panel FB starts invalid, so the first flush sends a full frame. Power handling is in §4.4.

### 4.4 Power states

![power states](power-states.svg)

When USB is connected, the display powers up showing a white screen. At INIT the daemon sends HELLO, `SET_MIRROR` (normal), `SET_ORIENTATION` and `SCREEN_OFF` (in this order, so that nothing but bitmaps follows `SCREEN_OFF`, §3.3 item 7), and then goes to the state chosen by `--initial-power`:

| Mode | Behavior |
|---|---|
| `first-image` | the screen stays off until the first `/image` or `/fill` has been flushed, then it turns on; the first visible content is `--background` plus that drawing |
| `off` | the screen stays off until `POST /power {"on": true}`; images are stored in the desired FB |
| `on` | the screen turns on at once, showing `--background` |
| `splash` (default) | the built-in splash screen is put into the desired FB before the worker starts, and the screen turns on after the first flush has drawn it. Client drawings replace it where they cover it (only changed regions are sent). `--background` is not visible, because the splash covers the whole display |

Further rules:
- `POST /power` overrides the state at any time.
- After a reconnect, the device again shows a white screen. The daemon goes through INIT again and then returns to the state it had before the disconnect, not to `--initial-power`.

**Turning on without visible artifacts.** `lcdd probe` showed on the real device that a bitmap sent while the screen is off is kept and appears after `SCREEN_ON`. The worker therefore orders every flush like this:

1. `SCREEN_OFF`, if the screen should be off and is not.
2. All rectangles, then `tcdrain()`.
3. `SCREEN_ON`, if the screen should be on and is not.
4. Brightness, if the screen is on and the level changed or is unknown (after a reconnect), then `tcdrain()`.

A newly visible screen therefore always shows a complete frame. This covers the first image, `POST /power` and the redraw after a reconnect.

While the screen is off, only bitmaps follow `SCREEN_OFF`, because `SET_BRIGHTNESS` would switch the screen on (§3.3 item 7). `POST /brightness` while off stores the level and returns at once; the level is sent right after the next `SCREEN_ON`. The two commands (12 B) are sent within about 0.25 ms of each other.

The probe also showed that brightness 0 % is fully dark, so it looks the same as off. The fallbacks considered before the probe (switching on at brightness 0 and then drawing, or switching on and then drawing) are not needed.

`GET /status` reports `power` as `"on"`, `"off"` or `"off-until-image"`.

### 4.5 Splash screen

`assets/splash.svg` is the source; `assets/splash.png` (exactly 320×480, 12 kB) is embedded in the binary with `include_bytes!` (`constants::SPLASH_PNG`). It goes through the normal image path (decoder, desired FB, diff), so the worker draws it while the screen is off and then sends `SCREEN_ON`. The display shows no white or black phase between INIT and the splash. A full frame takes about 1.25 s.

The splash stays in the desired FB until a client draws over it, so it is also redrawn after a reconnect. A unit test checks that the PNG decodes to the display size; a wrong size would otherwise stop the daemon at start with an error.

To change the splash, edit the SVG, render it to a 320×480 PNG with any SVG renderer and rebuild, for example:

```bash
rsvg-convert -w 320 -h 480 assets/splash.svg -o assets/splash.png
```

The SVG uses the fonts Inter and JetBrains Mono (both SIL Open Font License); a renderer without them substitutes other fonts. RGB565 has 32/64/32 levels per channel, so flat colors look best; gradients show bands.

### 4.6 Stopping

`SIGTERM` (`systemctl stop`, shutdown) and `SIGINT` (Ctrl+C) stop the daemon in this order:

1. `signal::stop_requested` (tokio's signal handling) completes. It is polled once before the address is bound, so the handlers are in place before the first request.
2. `http::serve` shuts the runtime down: the accept loop, every connection and every request in progress end. Blocking work in progress (decoding, PNG encoding) gets up to 1 s (`HTTP_STOP_TIMEOUT`). After this nothing changes the state any more. Under systemd the daemon sends `STOPPING=1` (§4.8).
3. `Shared::stop` sets `State::lifecycle` to `Stopping` and wakes the worker. The worker completes the flush in progress, so no bitmap is cut off and the panel does not wait for pixel data that never comes (§3.3 item 2). With `--on-exit off` it then sends `SCREEN_OFF`, if the screen is on, followed by `tcdrain()`, closes the port and sets `Stopped`. Nothing follows `SCREEN_OFF`, so the screen goes off completely, backlight included (§3.3 item 7).
4. The main thread waits for `Stopped` for at most 3 s (`STOP_TIMEOUT`: a full frame takes 1.25 s) and exits with status 0. If the worker does not finish in time, e.g. because a write to the device blocks, the daemon logs it and exits anyway; closing the tty can then delay the end of the process by up to 30 s (§4.8).

While the device is unplugged, the worker waits for its next open attempt; the stop request ends that wait, so the daemon exits at once. `--on-exit keep` skips `SCREEN_OFF` and leaves the last content on.

Reason: the display is powered by USB, and many computers keep USB powered while off or suspended (USB standby power). Without a `SCREEN_OFF` on exit the backlight stays on with a still image, which wastes power and, on an IPS panel, can leave retention (HW-TESTING §8.12). The same complaint appears in turing-smart-screen-python (issues #181, #531, #687, PR #1082).

A dedicated signal thread with `sigwait()` would not need tokio, but blocking the signals in every thread needs `sigprocmask()`/`pthread_sigmask()`, which `rustix` offers only as unsafe functions of its `runtime` module, and lcdd has no `unsafe` code (§8). tokio's signal handling adds one package (`signal-hook-registry`) and about 45 kB to `lcdd`. It uses `sigaction()` and a `socketpair()`; `RestrictAddressFamilies=` in the unit restricts only `socket()`, and `@system-service` contains both calls (HW-TESTING §8.11 checks the stop in the sandbox).

### 4.7 Reset

`POST /reset` sets `State::reset` as one change (a new `write_gen`). The worker handles it between flushes, so RESET never lands inside bitmap payload (§3.3 item 2):

1. Send RESET (`00 00 00 00 00 65`), then `tcdrain()`.
2. Wait until the descriptor reports a hang-up (the device left USB), checking every 20 ms, for at most 5 s (`RESET_HANGUP_TIMEOUT`; the Python implementation sleeps 5 s before reopening). A stop request (§4.6) ends the wait early. Count the reset in `stats.resets`.
3. Close the port, as on any disconnect: the panel FB becomes invalid, power and brightness unknown.
4. The normal reconnect (§4.3) reopens the same path once per second, runs INIT and redraws the full frame with the current power state and brightness. That flush carries the reset's generation, so a `wait=1` request returns its report. The wait is 15 s (`RESET_WAIT_TIMEOUT`) instead of 5 s, because re-enumeration, reopening and the full frame (1.25 s) take longer than a flush.

If the device does not leave USB within 5 s, the port is closed and reopened all the same, which still re-initializes the device and redraws it. If the device is not connected when the request arrives, nothing is sent: the next connect clears `State::reset`, because INIT and the full redraw are what the reset would lead to.

Stable device paths matter here: the device may come back as another `ttyACM` number, which only the `/dev/serial/` names follow ([README, Device path](../README.md#device-path)).

Use: the daemon cannot see when the panel content is wrong (§3.3 item 1). A reset gives a client or a sleep hook a way to bring the module to a known state without a replug, e.g. after a system resume, where turing-smart-screen-python reports corrupted content and lost orientation while the device stayed on USB (issues #591, #419, PR #1069).

Risk: reports in turing-smart-screen-python say that a reset can leave some modules unusable until replugged. The Python program resets at every start unless `RESET_ON_STARTUP: false`, and its wiki recommends `false` for the Turing 3.5" with a separate mainboard. In issue #562 a rev. A module failed after about 30 minutes with the reset and ran 6 hours without it. In PR #1138 a reset at start left a unit ignoring drawing until it was replugged. lcdd therefore never resets on its own. Not yet tested on the module used here (HW-TESTING §8.15).

### 4.8 Watchdog

The firmware can stop taking data while the module stays on USB (§10.8). The bulk OUT transfers then never complete: `write()` blocks once the driver's buffers are full, and `tcdrain()` blocks with fewer bytes. Neither has a timeout, and the descriptor reports no hang-up, so the serial worker blocks for good. Before this section the daemon did not notice: HTTP kept answering, `GET /status` showed `connected: true`, and every `wait=1` request got `503`.

**Detection.** The worker records its progress outside the state lock: a `Phase` (`connect`, `idle`, `hello`, `write`, `drain`, `reset`, `stopped`) and the time of the last progress, both atomics in `Shared`, set by `Shared::beat` before every step that can block and at least once per second while idle or while the device is absent. Its longest regular steps are the wait for the hang-up after RESET (5 s, with progress every 20 ms), a full frame (~1.25 s) and the HELLO reply (1 s per read). After `STALL_LIMIT` (10 s) without progress the worker counts as stalled. The time is `Instant` (`CLOCK_MONOTONIC`), which stands still during suspend, so a resume is not taken for a stall. `GET /status` reports it as `worker.phase`, `worker.last_progress_ms` and `worker.stalled` (API §3.1). An absent device is not a stall: the worker keeps retrying the open.

**Monitor.** A task of the HTTP runtime (`watchdog::run`) checks the worker once per second. When a stall begins it logs `serial worker stalled: no progress for N s in phase P`, and `serial worker resumed` when it ends. The task reads the connection state under the lock, so a deadlocked lock also ends its reports.

**systemd.** With `Type=notify` systemd passes `$NOTIFY_SOCKET`; `notify.rs` sends datagrams to it with `std::os::unix::net::UnixDatagram` (std only, no libsystemd, no unsafe code; abstract addresses `@name` through `std::os::linux::net::SocketAddrExt`):

| Message | When |
|---|---|
| `READY=1` | the listening address is bound |
| `STATUS=…` | on change: `connected (USBMONITOR_3_5)`, `waiting for the device`, `serial worker stalled in phase P: …` |
| `WATCHDOG=1` | with `WatchdogSec=` (`$WATCHDOG_USEC`, `$WATCHDOG_PID`): on every monitor tick while the worker is not stalled, at least four times per interval |
| `STOPPING=1` | after `SIGTERM`/`SIGINT`, when HTTP has stopped (§4.6) |

A `$NOTIFY_SOCKET` that cannot be used (an unsupported address such as `vsock:`, or no `AF_UNIX` socket allowed by the sandbox) ends the daemon with status 1: systemd would otherwise wait for `READY=1` until its start timeout. Without `$NOTIFY_SOCKET` nothing is sent; the stall is still logged and reported by `GET /status`.

The unit sets `WatchdogSec=20s`. A stall that begins at t0 stops the keep-alives at t0 + 10 s; systemd aborts the daemon (`SIGABRT`) at the latest at t0 + 30 s and restarts it (`Restart=always`). The watchdog also catches a stalled runtime.

**Limits.**

- A restart does not revive such a display. In §10.8 two new processes blocked again in INIT; only a re-plug helped. The watchdog therefore makes the fault visible and restarts the daemon; the device itself needs a re-plug or a re-enumeration: `lcdd usb-reset`, by hand or automatically (both below).
- A process that ends while the worker is blocked does not exit at once: closing the tty waits for the unsent data up to the port's `closing_wait`, 30 s by default (`TIOCGSERIAL` on the module: `closing_wait=30.00 s`). `SIGKILL` does not shorten that wait (§10.8). Changing `closing_wait` needs `CAP_SYS_ADMIN`, so the daemon cannot do it itself.
- A display that stops taking data while nothing is drawn is noticed with the next flush.

**Re-enumeration (`lcdd usb-reset`).** A re-enumeration of the USB device makes the tty hang up: a blocked `write()` or `tcdrain()` returns (in §10.8 at the re-plug the next write failed with `EIO`), the worker disconnects and reconnects as after a re-plug (§4.3), and the process keeps running, so `closing_wait` does not matter. The root hub of the tested port cannot switch its power (§10.8), so a power cycle like a re-plug is not available there; sysfs offers two re-enumerations without one. `lcdd usb-reset DEVICE` (`src/usbreset.rs`, std only) does either, as root:

1. Resolve `DEVICE` (e.g. its `/dev/serial/by-path/` name) to the tty, `/sys/class/tty/<tty>/device` to the USB interface, and its parent to the USB device (`2-4`). Refuse any USB ID but `1a86:5722`.
2. `--method port` (default): write `1` to `disable` of the device's port (`…/2-0:1.0/usb2-port4`) and of its USB 3 peer (`peer`, the same connector), the peer first; after 2 s write `0`, the USB 2 port first, as uhubctl does. The device disconnects and enumerates again; this was the method after which the module answered the first HELLO (§10.8). `--method authorized`: `authorized` 0, after 2 s 1; the device is deconfigured and configured again without a reset of the port.
3. Wait up to 15 s for `DEVICE` to exist again and report the time.

Whether either method revives a display whose firmware takes no data is not known yet: both were tested only on a working display.

**Automatic recovery.** With `--stall-file PATH` the monitor creates `PATH` when a stall begins and removes it when the stall ends (`src/stallfile.rs`). The file holds the absolute device path and a newline; it is written under `PATH.tmp` and renamed, so a reader never sees it half written. The daemon also removes it at start (left from a run that was killed) and when it stops. It checks at start that the directory exists and fails otherwise, but it does not create the file then: that would start a recovery.

The units in `contrib/` connect it to `lcdd usb-reset`:

| Unit | Runs as | Does |
|---|---|---|
| `lcdd.service` | dynamic user | `RuntimeDirectory=lcdd` (removed when the daemon stops), `--stall-file /run/lcdd/stalled` |
| `lcdd-recover.path` | | `PathExists=/run/lcdd/stalled` starts `lcdd-recover.service`; `WantedBy=lcdd.service` |
| `lcdd-recover.service` | root | `Type=oneshot`, `lcdd usb-reset --stall-file /run/lcdd/stalled`; `StartLimitBurst=3` in 30 min |

`usb-reset --stall-file` reads the device path and removes the file before the re-enumeration; without the file it exits with 0 (the stall ended meanwhile). The removal matters for `PathExists=`: systemd starts the service again as soon as it ends while the path still exists. A display that stays stalled after a reset is therefore not reset again at once; the next attempt follows the next stall, at the earliest when the watchdog has restarted the daemon (≤ 30 s) and the new process has stalled (10 s more). After 3 attempts in 30 min the start limit fails `lcdd-recover.path`, which then stops watching until `systemctl reset-failed`; the watchdog keeps restarting the daemon.

Timeline of a stall that a re-enumeration ends, as designed (not run on a stalled display yet):

| t | Event |
|---|---|
| t0 | the last progress of the worker, which then blocks in `write()`/`tcdrain()` |
| t0 + 10 s | stall: log, `STATUS=`, keep-alives stop, `/run/lcdd/stalled` created; systemd starts `lcdd-recover.service` |
| ≈ t0 + 10 s | `usb-reset` removes the file and disables the port: hang-up, the blocked call returns, the worker counts as not stalled (`connect`) |
| t0 + 12 s | ports enabled; the device enumerates again in 3–4 s (§10.8), the worker reconnects, the keep-alives have resumed |
| t0 + 30 s | the watchdog would have aborted the daemon; with the recovery it does not |

The service runs as root because the sysfs attributes belong to root, with `CapabilityBoundingSet=CAP_DAC_OVERRIDE` (the stall file belongs to the daemon's dynamic user, mode 0600), no network and a read-only file system apart from `/sys`, `/dev`, `/proc` and `/run/lcdd`. It cannot use `ProtectKernelTunables=` (read-only `/sys`) or `PrivateDevices=` (no `/dev/serial/`). The daemon's user can write any absolute path into the stall file; `usb-reset` acts on it only if it is a tty of a USB device with the ID `1a86:5722`, so the worst it can cause is a re-enumeration of such a display.

## 5. Diff → rectangles

![diff](diff-rects.svg)

Cost model: `cost(rect) = C + 2·w·h` bytes, where `C` is the fixed cost of one command expressed in bytes. It covers the 6-byte header plus the firmware's per-command time, multiplied by the throughput. `C` is a constant in the code, measured with `lcdd bench`.

1. **Row spans:** for every row, find the first and last changed pixel.
2. **Bands:** join consecutive changed rows into bands with x range `[min x0, max x1]`.
3. **Column-gap split:** inside a band, split at any run of unchanged columns wider than `C / (2·h)`.
4. **Merge:** greedily merge neighboring rectangles when `cost(bbox) ≤ cost(a) + cost(b)`.
5. **Cap:** if there are more than `MAX_RECTS` rectangles, use one rectangle per band instead; if there are still too many, a single bounding box. The merge in step 4 is skipped when there are more than `4·MAX_RECTS` pieces, to bound its quadratic cost.

The algorithm is a pure function, `diff(desired, panel) -> Vec<Rect>`, and is unit-tested separately. The worker then passes every rectangle through `diff::drawable`, which enlarges one whose payload would end in a short USB packet of 6, 12 or 16 bytes, because the device leaves that packet out (§3.3 item 10).

## 6. HTTP API

Client-facing reference, with the endpoints, the request and response formats and the status codes: [API.md](API.md), and [openapi.yaml](openapi.yaml) (OpenAPI 3.1). This section gives the design reasons.

Request rules:
- JSON bodies require `Content-Type: application/json`; `/image` requires `image/png` or `image/jpeg`. The image format itself is detected from the magic bytes; a body that is neither format gets `415`.
- Requiring these content types makes browsers send a CORS preflight, which the daemon does not answer, so a web page cannot post to it (CSRF).
- Requests carrying an `Origin` header (sent by browsers) and requests whose `Host` is not an IP literal or `localhost` (DNS rebinding) are refused with `403`.
- Query parameters are strict: unknown or duplicated parameters get `400`, so a misspelled `wait` is not silently ignored.
- `POST /power` and `POST /brightness` always wait until the command has been sent (up to the timeout) and then return the status, so a client sees the state the device has.
- A panic in a request handler gives `500`; the daemon keeps serving (§6.2).

### 6.1 `wait` semantics

| | `wait=1` (default) | `wait=0` |
|---|---|---|
| Response sent | after the worker has written and drained the data that contains this change | right after the desired FB was updated |
| Client learns | data left the host (bytes, rects, time) | the request was accepted |
| Fast senders | throttled: natural backpressure | intermediate states coalesced |
| Device disconnected | `503` after the timeout | `202`, no signal |

The report in the response describes the flush that carried the change; several requests may have been coalesced into it.

`tcdrain()` returns once the cdc-acm driver has completed its write transfers, which means the device accepted the data over USB. Whether the pixels are actually on the panel cannot be known, because the protocol has no acknowledgement. The timeout is 5 s. A full frame takes 1.25 s, so the timeout leaves 4× margin.

### 6.2 Connections

The server speaks HTTP/1.1 only (`hyper::server::conn::http1`). Client-facing description: [API.md §2.1](API.md#21-connections).

| Parameter | Value | Constant |
|---|---|---|
| keep-alive | on; a connection serves any number of requests | – |
| idle timeout | 10 s after the last response | `HEADER_READ_TIMEOUT` |
| request head timeout | 10 s from the start of the head (from accept for the first request) | `HEADER_READ_TIMEOUT` |
| request head size | 16 KiB, then `431` and close | `MAX_HEADER_BYTES` |
| body timeout | 30 s for the whole body, then `408` | `BODY_READ_TIMEOUT` |
| open connections | 32; a further connection is accepted and closed at once | `MAX_CONNECTIONS` |
| pipelining | requests are read and answered in order, one at a time | – |
| `TCP_NODELAY` | on | – |

- hyper applies the head timeout also while waiting for the next request on a kept-alive connection, so one value covers both. On expiry the connection is closed without a response, which is the usual behavior for an idle connection.
- `Connection: close` from the client, HTTP/1.0 without `Connection: keep-alive`, and responses sent before the body was read (`413`, and errors raised before reading) end the connection after the response. hyper reads a small unread body and keeps the connection; a larger one is not read and the connection is closed.
- When all 32 slots are taken, a new connection is closed without a response, and the daemon logs this once until a slot is free again. Each connection is a tokio task; a slow or idle client holds a slot but no thread.
- Each request runs in its own task. A panic in the handler ends that task only; the client gets `500` and the connection stays usable.

### 6.3 Body limits

| Body | Limit | Constant | Reason |
|---|---|---|---|
| `/image` | 2 MiB | `MAX_IMAGE_BODY` | the largest valid image (320×480) as uncompressed 16-bit RGBA PNG is 1 229 443 B; 8-bit RGBA ≈ 615 kB; JPEG at quality 100 ≈ 631 kB |
| JSON (`/power`, `/brightness`, `/fill`) | 4 KiB | `MAX_JSON_BODY` | the largest valid body is under 100 B |

- The body is wrapped in `http_body_util::Limited`. If the announced `Content-Length` already exceeds the limit, the request is answered with `413` before anything is read or allocated; a chunked body is counted while it arrives and gets `413` as soon as it exceeds the limit.
- The checks run in this order: `Origin`/`Host`, path and method, query, `Content-Type`, body. A request with a bad query or content type is refused without reading the body.
- Decoding and PNG encoding run on tokio's blocking pool (`spawn_blocking`, at most 4 threads), so the two runtime workers stay free for I/O.

## 7. Command line

```
lcdd [--listen ADDR:PORT] [--brightness 0..100] [--background RRGGBB]
     [--initial-power off|on|first-image|splash] [--on-exit off|keep]
     [--stall-file PATH] <DEVICE>
lcdd usb-reset [--method port|authorized] <DEVICE | --stall-file PATH>
lcdd bench [--brightness 0..100] <DEVICE>
lcdd probe [--brightness 0..100] <DEVICE>
```

`bench` and `probe` are compiled only with the cargo feature `hw-tests` (`cargo build --release --features hw-tests`). The parser accepts the subcommands in every build; without the feature, `lcdd` reports how to rebuild and exits with code 2. Leaving them out makes the default `lcdd` 33 kB smaller (1 224 864 B instead of 1 258 064 B) and keeps code that writes test patterns to the device out of production builds.

Request limits are compile-time constants in `src/constants.rs` (§6.3), not options: they follow from the display size, not from the deployment.

The parser uses std only. Unknown options, duplicated options, missing or out-of-range values and a missing `<DEVICE>` all end the program with exit code 2.

## 8. Security

- The daemon listens on loopback by default. The unit in `contrib/` listens on `0.0.0.0` and the API has no authentication, so the `IPAddressAllow=` lines decide who can use it.
- The serial device is opened with `O_NOCTTY` and `TIOCEXCL`, so a second process cannot open it. The daemon clears the flag (`TIOCNXCL`) before it closes the port: the flag belongs to the tty, and where the tty outlives the close (a device that does not leave USB after RESET, or the pty of the end-to-end test), the daemon's own reopen would otherwise fail with `EBUSY` unless it runs as root.
- Limits: request bodies (2 MiB for images, 4 KiB for JSON, refused by the announced length before anything is read), request head (16 KiB), timeouts for the head (10 s) and the body (30 s), at most 32 open connections (§6.2, §6.3), image dimensions and decoder allocations (`image::Limits`: at most 320×480 and 16 MiB), and coordinate checks with overflow-free arithmetic.
- Bounded resources: 4 threads at rest (main, serial worker, 2 runtime workers), at most 4 more while images are decoded or PNGs encoded. The unit sets `TasksMax=16`.
- Browser protection: `Origin` and `Host` checks, plus required content types (§6).
- No `unsafe` in lcdd, enforced by `unsafe_code = "forbid"` in `Cargo.toml` (library, binaries, tests). termios goes through the safe `rustix` API.
- No other file access at runtime: besides the device and the listening socket, the daemon uses only systemd's notification socket, when `$NOTIFY_SOCKET` is set, and the stall file of `--stall-file` (§4.8). That allows the strict systemd sandbox of `contrib/lcdd.service`:
  - `ProtectSystem=strict`,
  - `DevicePolicy=closed` with `DeviceAllow=char-ttyACM rw` (`PrivateDevices=yes` would hide the tty),
  - `IPAddressDeny=any` with `IPAddressAllow=` for `localhost` and `192.168.0.0/16`,
  - `RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6` (`AF_UNIX` for the notifications only),
  - `SystemCallFilter=@system-service`,
  - `MemoryDenyWriteExecute=yes`.
- The process command line is readable by every local user (`/proc/<pid>/cmdline`, unless `/proc` is mounted with `hidepid`). The current options contain no secrets.

## 9. Dependencies: tokio for the network, the serial line in its own thread

| Crate | Purpose |
|---|---|
| `rustix` (`termios`, `fs`, `event`) | raw tty setup, `tcdrain`, `TIOCEXCL`, `poll` for hang-up detection |
| `hyper` 1 (`http1`, `server`), `hyper-util` (`tokio`), `http-body-util` | HTTP/1.1 server: keep-alive, head size limit and timeouts, body limit |
| `tokio` (`rt-multi-thread`, `net`, `signal`, `sync`, `time`) | runtime with 2 worker threads, TCP accept, connection semaphore, `watch` channel for the flush log, timeouts, `SIGTERM`/`SIGINT` (§4.6) |
| `image`, features `png` and `jpeg` only | decoding |
| `serde`, `serde_json` | JSON bodies |

`Cargo.lock` lists 56 packages, `lcdd` included.

**Network side.** The daemon is reachable from the LAN (unit in `contrib/`), so the HTTP layer has to bound what a client can hold: the size of the request head, the time to send it, the time to send the body, the memory a body may allocate, and the number of connections. A thread-per-connection server ties one thread to every open or idle connection, so the thread count follows the clients. A thread-based server without these limits was rejected: `tiny_http` 0.12 reads request heads without a size limit and without a timeout, starts a thread per connection, and allocates a buffer of the full announced `Content-Length` before reading. Each of these lets a single client exhaust memory or threads. With hyper on tokio every limit is a server setting (§6.2, §6.3), an idle connection is a task without a thread, and the daemon runs with a fixed number of threads (§8).

**Serial side.** The serial worker stays a std thread with blocking `write()` and `tcdrain()` on a descriptor it owns alone. The port has a single user, and the device does not answer during normal operation, so there is nothing to multiplex. An async tty (`tokio-serial` / `mio-serial`) would not remove blocking: `tcdrain()` has no asynchronous form, so it would have to run in `spawn_blocking` or block a runtime worker. `tokio-serial` calls it in `poll_flush` on the runtime thread and drops its error. The worker would also need the same reconnect and hang-up logic as now. The two sides meet only in the `Mutex`-protected state (with a `Condvar` towards the worker) and in the `watch` channel of the flush log (towards the handlers, §4.2).

### 9.1 Release profile

`Cargo.toml` builds small binaries:

```toml
[profile.release]
opt-level = "s"
lto = true
codegen-units = 1
strip = true
```

Measured with Rust 1.97 on x86_64 (decode = median time of `POST /image?wait=0` with a full-screen 320×480 PNG: receive, decode, write to the framebuffer):

| Profile | `lcdd` | `lcdd-mcp` | decode |
|---|---:|---:|---:|
| cargo default | 2 131 424 B | 960 568 B | 1.49 ms |
| `strip` | 1 610 688 B | 702 832 B | – |
| + `lto`, `codegen-units = 1` | 1 380 696 B | 546 840 B | – |
| + `opt-level = "s"` (used) | 1 080 016 B | 479 696 B | 1.89 ms |
| + `panic = "abort"` | 1 007 656 B | 450 792 B | 2.00 ms |
| `opt-level = "z"` instead of `"s"`, with `panic = "abort"` | 1 032 280 B | 445 952 B | 2.30 ms |

- The table was measured on an earlier code base (thread-based HTTP server, bench and probe built in); it compares the profiles, not the current sizes. Current default build with Rust 1.97: `lcdd` 1 224 864 B (1 258 064 B with `--features hw-tests`), `lcdd-mcp` 478 392 B.
- The slower decode is negligible next to the serial transfer (1.25 s for a full frame).
- `opt-level = "z"` makes `lcdd` larger and slower than `"s"`.
- `panic = "abort"` is not used: a panic would end the whole process, and the display content would be lost on the restart by systemd. With unwinding, a panic in an HTTP handler ends only its tokio task: that request fails with `500` and the runtime keeps serving (§6.2). A panic in the serial worker ends the process with exit code 1, because without the worker no request could complete; systemd then restarts the daemon.

## 10. Measurement: `lcdd bench`

For each orientation (portrait 320×480, landscape 480×320) and each write mode, the benchmark sends a series of bitmaps of fixed size. It times each series from the first write to the final `tcdrain()`.

| Case | Size | Count |
|---|---|---|
| full frame | W×H | 6 |
| strip | W×32 | 20 |
| strip | W×4 | 100 |
| block | 32×32 | 150 |
| block | 8×8 | 400 |
| pixel | 1×1 | 1000 |

Write modes:
- **split**: header in its own `write()`, payload in `W·8`-byte chunks (Python behavior),
- **combined**: header and payload in one `write()`.

Two estimates are printed per mode:

- **fit**: least-squares fit of `time/op = a + b·bytes/op`. Throughput is `1/b`, the per-command time is `a`, the overhead is `C = a/b` bytes.
- **direct**: throughput from the full frames, per-command time from the 1×1 case minus its transfer time.

What the results decided:

| Constant | Derived from |
|---|---|
| `C` (per-command overhead) | per-command time × throughput, from the faster write mode |
| orientation | the faster of portrait and landscape; if both are equal, portrait |
| write mode | split vs combined |
| `wait` timeout | full-frame time with margin |

### 10.1 `lcdd probe`

The probe runs interactive checks. The user watches the display and answers each question, and a summary is printed at the end.

| Step | Action | Question | Decides |
|---|---|---|---|
| 0 | `SCREEN_ON`, brightness, portrait, blue frame | is it blue? | sanity check |
| 1 | `SCREEN_OFF` | dark, lit black, or unchanged? | whether off really means off |
| 2a | red frame while off | still looks off? | whether drawing while off is invisible |
| 2b | `SCREEN_ON` | red, blue, white or other? | red: bitmaps sent while off are kept, so turning on shows a complete frame (§4.4) |
| 3 | blue frame at brightness 0 % | dark or dim? | brightness 0 % = off? |
| 4 | yellow frame, header separate, payload in one `write()` | yellow? | whether payload chunking is needed |
| 5 | green frame, header + payload in one `write()` | green? | whether the header must be a separate write (run last; may need a replug) |

### 10.2 Results (UsbMonitor 3.5", 2026-12-05)

Benchmark (bytes include the 6-byte header):

| Case | split ms/op | combined ms/op | kB/s |
|---|---|---|---|
| full frame 320×480 | 1244 | 1257 | 245–247 |
| strip W×32 (portrait) | 84.9 | 85.5 | 240–241 |
| strip W×4 (portrait) | 10.24 | 10.25 | 250 |
| block 32×32 | 8.28 | 8.19 | 248–251 |
| block 8×8 | 0.571 | 0.571 | 235 |
| pixel 1×1 | 0.118 | 0.062 | 68 / 128 |

Landscape gave the same numbers within ±1 %.

Evaluation:
- **Throughput ≈ 246 kB/s.** One pixel costs 8.1 µs and a full frame 1.25 s. The nominal 115200 Bd would be 11.5 kB/s, so the baud rate setting has no effect.
- **Orientation:** no difference, so the daemon uses portrait.
- **Write mode:** the timings are the same for large transfers. For 1×1 the combined write takes half the time, because each extra `write()` costs about 0.056 ms. The benchmark only measures timing, not whether the device drew anything. See §10.3.
- **Per-command overhead:** the least-squares "fit" values (38–161 B) are dominated by noise in the full-frame cases and are not used. Direct estimate for split writes, which the daemon uses: 1×1 takes 0.118 ms, of which 8 B of transfer is 0.0325 ms, leaving 0.085 ms ≈ 21 B. With the 6-byte header, `C ≈ 27 B`; the code uses **32 B**.
- If the firmware has an input buffer of a few kB, the 1×1 case (8 kB in total) could hide processing time. The 8×8 case (53 kB) gives the same result, so the effect is small. A wrong `C` costs at most a few tens of bytes per rectangle.

Probe:

| Check | Result |
|---|---|
| `SCREEN_OFF` | backlight fully off |
| bitmap while off | not visible while off, shown after `SCREEN_ON` (kept) |
| brightness 0 % | dark |
| HELLO latency | 0.1 ms; the 5 s in the Python log came from its `Reset()` |

### 10.3 Write pattern: combined writes are not drawn

First daemon test on real hardware:
- Nothing was drawn. Power and brightness (6-byte commands) worked.
- The daemon wrote header and payload in one `write()` at the time.

In `lcdd probe` steps 4 and 5, run afterwards, all three write patterns were reported as drawing a full frame:
- header separate, payload in chunks (steps 0–3, Python),
- header separate, payload in one `write()` (step 4),
- header and payload in one `write()` (step 5).

At that point the conclusion was that the write pattern was not the cause, and that the display had frozen during the preceding `lcdd bench` run. The filmed benchmark below disproves the freeze: the device ignores combined writes.

Second benchmark run (2026-12-05 12:42): the display stopped changing after the split-mode cases, while the benchmark process kept running.

Third run (12:50), filmed (55 s video, analyzed frame by frame at 1 fps):

| Video time | Benchmark phase | Display |
|---|---|---|
| 0–9 s | portrait, split, full frames | red/yellow frames drawn top to bottom |
| 9–12 s | portrait, split, strips and blocks | green, cyan, blue, red drawn as expected |
| 13–24 s | **portrait, combined, all cases** (≈ 11.8 s by the timings) | **unchanged**: split end state (red, green 8×8 band, blue 1×1 line) |
| 25 s | landscape: `SET_ORIENTATION` + black frame (split) | drawing resumes |
| 25–39 s | landscape, split, all cases | drawn as expected (bands appear vertical, landscape seen in portrait) |
| 39–51 s | **landscape, combined, all cases** | **unchanged** |
| 52–53 s | final portrait black frame (split) | drawn |

Findings:
- No combined write was drawn in any orientation or case: not full frames, strips, blocks or pixels.
- The device did not hang. The next split command after each combined phase was drawn normally. This matches the timings: the combined cases took as long as the split ones, so the device consumed the data at the full rate.
- The first daemon test (combined writes at the time, nothing drawn) fits the same picture.
- One observation does not fit: probe step 5 (one combined full frame, green) was reported as drawn. It is not resolved. Possibly the device state before that write differed.

**Decision:** the daemon uses the split pattern only: header in its own `write()`, payload in chunks of `width·8` bytes. The combined results in `lcdd bench` measure timing only; the device does not draw that data.

### 10.4 Daemon on real hardware (2026-12-05)

All checks of HW-TESTING §8 passed:

| Step | Result |
|---|---|
| start | white power-up screen dark at once (see the correction below); first flush = brightness (6 B) + background frame (307 206 B), 1246 ms (before the fix of §10.5, which no longer sends the brightness while off) |
| first image 320×480 | complete frame shown at once on `SCREEN_ON`; 307 212 B (frame + `SCREEN_ON`) |
| field 100×20 | 1 rect, 4 006 B, 16.2 ms (247 kB/s) |
| box 120×40 with alpha | 1 rect, 9 606 B, 39.3 ms; transparency composited |
| fill 320×20 | 1 rect, 12 806 B |
| power off / image / power on | drawn while off, shown complete on power on; `SCREEN_ON` 0.12 ms |
| repeated power on | no command sent (0 B) |
| brightness 10 % / 100 % | 6 B each, ~0.1 ms |
| `/framebuffer` | identical to the panel |
| `/refresh` | 307 206 B, 1245 ms |
| unplug / replug | hang-up detected, reopen retried, reconnected |

Correction: in the later check of §10.5, the screen was on after start, showing the black background frame: the brightness of the first flush had switched it on.

Known gap: the protocol has no acknowledgement, so the daemon cannot notice if the device ignores data, as it ignores combined writes (§10.3). With split writes this was not observed.

Typical update times at 246 kB/s: a 100×20 text field (4 kB) takes 16 ms, a 320×60 strip (38 kB) 156 ms.

Step-by-step instructions: [HW-TESTING.md](HW-TESTING.md).

### 10.5 Power off with the backlight lit (2026-12-05)

Report: after start, and after `POST /power {"on": false}`, the display was not completely dark: the screen was black with the backlight lit. `lcdd probe` step 1 (a single `SCREEN_OFF`) did switch it off.

Cause: the daemon sent `SET_BRIGHTNESS` while the screen was off. At start it sent HELLO, `SCREEN_OFF`, `SET_ORIENTATION`, `SET_BRIGHTNESS` and the full bitmap of the black background. `SET_BRIGHTNESS` is a wake command (§3.3 item 7): it switched the screen on, showing the black frame. In the probe, brightness was always set while the screen was on.

Fix: brightness only while the screen is on, right after `SCREEN_ON`; orientation before `SCREEN_OFF` in INIT, so that nothing but bitmaps follows `SCREEN_OFF` (§4.4). Sequences:

| Event | Sent |
|---|---|
| start, `first-image` | HELLO, `SET_MIRROR`, `SET_ORIENTATION`, `SCREEN_OFF`, full bitmap |
| first image | bitmap, `SCREEN_ON`, `SET_BRIGHTNESS` |
| `POST /power off` | `SCREEN_OFF` |
| `POST /brightness` while off | nothing (stored) |
| `POST /power on` | `SCREEN_ON`, `SET_BRIGHTNESS` (if changed) |

The end-to-end test checks these sequences. Verified on the hardware (HW-TESTING §8.8): the screen goes off completely after start, after `POST /power off` and after a brightness change while off, and comes on again with `POST /power on`. `SET_MIRROR` was added to INIT later (§4.4) and is not covered by the check of 2026-12-05 (HW-TESTING §8.1).

### 10.6 Service in the systemd sandbox (2026-12-05)

The unit of `contrib/` installed unchanged, including `SystemCallFilter=@system-service`, `SystemCallFilter=~@privileged @resources`, `SystemCallErrorNumber=EPERM`, `TasksMax=16` and `MemoryMax=128M`. Each code path was run once (HW-TESTING §8.11):

| Check | Result |
|---|---|
| start | `active (running)`, 4 tasks (main, serial worker, 2 runtime workers), 2 MiB memory, peak 2.7 MiB |
| `GET /framebuffer` (PNG encoding on the blocking pool) | `200`, 11 932 B; tasks 4 → 5, back to 4 after about 10 s |
| `POST /image` 320×480 with the same PNG (body read, decoding, `wait=1`) | `200`, `rects: 0, bytes: 0` (no difference to the panel) |
| `GET /status` on the same connection | `200`, no new connection (keep-alive) |
| status after start | `flushes: 2, commands: 3, bytes: 307 218`: full frame (6 + 307 200 B), `SCREEN_ON` and brightness (6 B each); the empty flush of the previous row is counted |
| idle connection | closed after 10.0 s without a response |
| unplug / replug | hang-up detected by `poll()`; the by-path link disappeared (`os error 2`, logged once) and returned under the same name; reconnected 4 s after the hang-up |

No `os error 1` (`EPERM`) in the log, so no call on these paths is blocked by the filter. Not run in the sandbox: `413`, `431` and the connection limit. They use the same system calls (`accept4`, `read`, `write`, `close`, `epoll_wait`) as the paths above.

### 10.7 Bitmaps that are not drawn (2026-12-08)

Found with the AirPlay example (`tools/airplay_lcd.py`): a progress bar that grew by 1 px per second (1×6 px per step) stayed mostly empty, only steps of 2 px were visible, and erased text left remnants. `GET /framebuffer` was correct in every case. Each rectangle below was drawn by its own `POST /fill` (one flush, header and payload in separate writes, as in the daemon), on a black screen. The script is `tools/short_bitmaps.py` (HW-TESTING §8.16).

Before the fix, rows of 1×*n* px (payload 2*n* bytes), three copies each, *n* = 1…40:

| *n* | 1–2 | 3 | 4–5 | 6 | 7 | 8 | 9–40 |
|---|---|---|---|---|---|---|---|
| payload (B) | 2–4 | 6 | 8–10 | 12 | 14 | 16 | 18–80 |
| drawn | yes | **no** | yes | **no** | yes | **no** | yes, see below |

All three copies behaved the same. Other shapes (each 20 or 40 times):

| Size | Payload (B) | Drawn |
|---|---|---|
| 1×1, 1×2, 2×1 | 2, 4, 4 | yes |
| 3×1, 1×3 | 6 | no |
| 1×6, 6×1, 2×3, 3×2 | 12 | no |
| 2×4, 4×2 | 16 | no |
| 2×6, 3×3, 3×6, 5×6, 8×6 | 24, 18, 36, 60, 96 | yes |
| 8×160 | 2 560 | yes |
| 8×161, 161×8 | 2 560 + 16 | all but the last 8 pixels |

The timing made no difference: rectangles 0.05 s, 0.25 s and 1 s apart, alone or followed at once by a larger one in the same flush, behaved the same.

A first fix enlarged only rectangles of 3, 6 or 8 pixels and wrote a last payload piece of 16 bytes together with the 64 bytes before it (2 576 B as 2 496 + 80 B). On the panel, rows 3, 6 and 8 and the small shapes were then drawn, but rows 35, 38 and 40 (70, 76 and 80 B) ended 3, 6 and 8 pixels short, and 161×8 still lacked its last 8 pixels. The rows 35, 38 and 40 had been short in the first run as well; at that size the difference had been missed on the photo. The rule is therefore the length of the last USB packet, not of the payload or of the write (§3.3 item 10), and the change of the write split had no effect, because the packets on the bus were the same.

With the corrected fix (`diff::drawable` on the last packet), `tools/short_bitmaps.py` showed every row complete and 1 px longer than the one above, rows 35, 38 and 40 included, all small shapes, and the 161×8 bar with a straight end.

### 10.8 Display that stops taking data (2026-12-15)

The daemon (2.3.0, unit of `contrib/`) had run for 13.5 h with a client drawing regularly. The display then stopped showing changes. The kernel log has no USB event until the re-plug, and the daemon logged nothing.

| Time | Event |
|---|---|
| 07:44:38 | `systemctl restart`: `SIGTERM received; stopping` |
| 07:44:41 | `serial worker did not finish within 3 s; exiting` |
| 07:45:08 | `State 'stop-sigterm' timed out. Killing.` (`TimeoutStopSec=30s`), `SIGKILL` |
| 07:45:11.9 | process gone, 30.4 s after `exiting`; result `timeout` |
| 07:45:12 | new process: `listening`, but neither `connected` nor `cannot open` |
| 07:45:24–07:45:57 | the same again: worker does not finish, the process ends 30.1 s after `exiting` |
| 07:45:58 | third process: `listening`, nothing more for 34 s |
| 07:46:32 | re-plug: `unexpected HELLO reply`, `connected (unknown)`, 4.5 ms later `write failed: Input/output error`, then `No such file or directory` |
| 07:46:36 | `connected (USBMONITOR_3_5)`; the display works |

Findings:

- The worker of the first process was blocked in `write()` or `tcdrain()`: `Shared::stop` waits 3 s, and nothing else in the worker takes that long.
- The firmware took no data and did not answer HELLO: the third process logged its connect only at the re-plug, with no HELLO reply, so it had been blocked in the `tcdrain()` of INIT (`worker::init`) for 34 s. A restart of the daemon does not help; RESET cannot help either, because the firmware does not read it.
- Each process ended about 30 s after `exiting`, also when `SIGKILL` came 3 s earlier: closing the tty waited for the unsent data (`closing_wait`, 30 s on the module, §4.8).
- Re-enumeration without a power cycle, tested on a working display: `authorized` 0 → 1 in sysfs, and disabling and enabling the USB port (`disable` of the port in sysfs). The daemon noticed the hang-up and reconnected within 3–4 s in both cases. After `authorized` the first HELLO was not answered twice (`unknown`); after the port was disabled and enabled it was. In a separate check the module left the first of five HELLOs unanswered and answered the others. Whether either method revives a display in this state is not known yet: the root hub of the port has no power switching (`wHubCharacteristics 0x000a`), so only a re-plug cuts its power.

The daemon now detects this state (§4.8).

## 11. MCP bridge (`lcdd-mcp`)

![mcp](mcp.svg)

The display is also available to LLM clients (Claude, GitHub Copilot, in-house clients) as an MCP (Model Context Protocol) server. MCP is not part of the daemon: the separate binary `lcdd-mcp` is a bridge that speaks MCP over stdio to the client and the REST API (§6) to the daemon.

- The daemon keeps a single, plain REST interface; it contains no MCP code and has no `/mcp` endpoint.
- The bridge runs as the client's own process, without access to the serial port. A fault in it cannot affect the daemon or the display state.
- The bridge is optional: without it, nothing changes for REST clients.

The server is stateless: tools only, no resources, prompts, sessions or server-initiated messages. No text rasterization: text is drawn by the client as a PNG and sent with `draw_image`.

### 11.1 Interface

The dispatcher (`src/bin/lcdd-mcp/mcp.rs`) works on the trait `Lcd`, defined in the same file; the types `Status`, `DrawResult` and `Error` come from `src/service.rs`:

```rust
pub trait Lcd: Send + Sync {
    fn status(&self) -> Result<Status, Error>;
    fn set_power(&self, on: bool) -> Result<Status, Error>;
    fn set_brightness(&self, level: u8) -> Result<Status, Error>;
    fn draw_image(&self, x: u16, y: u16, w: u16, h: u16, data: &[u8], wait: bool) -> Result<DrawResult, Error>;
    fn fill_rect(&self, x: u16, y: u16, w: u16, h: u16, rgb: (u8, u8, u8), wait: bool) -> Result<DrawResult, Error>;
    fn refresh(&self, wait: bool) -> Result<DrawResult, Error>;
    fn screenshot_png(&self) -> Result<Vec<u8>, Error>;
}
```

It is implemented by `HttpLcd` (`src/bin/lcdd-mcp/client.rs`), a client of the REST API, and by a mock in the unit tests of `src/bin/lcdd-mcp/mcp.rs`.

`HttpLcd` maps the REST status codes to `Error`: `400` → `BadRequest`, `415` → `UnsupportedMedia`, `422` → `Unprocessable`, `503` → `Timeout`; any other status and connection failures → `Unavailable`. The bridge reports all of them as tool errors.

### 11.2 Protocol

Specification revision **2025-11-25** (current at the time of writing). The server also accepts **2025-06-18** and **2025-03-26**; the subset used here is the same in all three.

Version negotiation (`initialize`): if the client's `protocolVersion` is supported, it is echoed; otherwise the server answers with `2025-11-25` and the client decides whether to continue.

| Message | Answer |
|---|---|
| `initialize` | `protocolVersion`, `capabilities: {"tools": {"listChanged": false}}`, `serverInfo {name, title, version}`, `instructions` |
| `ping` | `{}` |
| `tools/list` | 7 tool definitions (no pagination) |
| `tools/call` | tool result |
| any notification (`notifications/initialized`, `notifications/cancelled`, …) | none |
| a JSON-RPC response from the client | none |
| other methods | error `-32601` |
| unknown tool name | error `-32602` |
| invalid JSON | error `-32700` |
| batch (JSON array), `jsonrpc` ≠ `"2.0"`, `id` not a string or integer | error `-32600` |

Batches were removed from the specification in 2025-06-18 and are refused for all revisions.

Error placement follows the specification: errors in tool arguments (missing or unknown fields, values out of range, invalid base64, bad color) and execution errors (rectangle off the display, image size mismatch, timeout, daemon unreachable) are returned as a tool result with `isError: true` and a text message, so the model can correct the call. Only protocol errors (unknown method or tool, malformed message) are JSON-RPC errors.

### 11.3 Tools

| Tool | Arguments | Result | Annotations |
|---|---|---|---|
| `get_status` | – | status JSON as text | read-only |
| `get_screenshot` | – | `image` content, `image/png`, base64: the desired FB, so the model can see the display | read-only |
| `set_power` | `on: bool` | status | idempotent |
| `set_brightness` | `level: 0..100` | status | idempotent |
| `draw_image` | `x, y, w, h`, `data` (base64 PNG/JPEG), `wait` (default `true`) | draw result | destructive, idempotent |
| `fill_rect` | `x, y, w, h`, `color` (`RRGGBB`), `wait` (default `true`) | draw result | destructive, idempotent |
| `refresh` | `wait` (default `true`) | draw result | idempotent |

- Input schemas are JSON Schema (2020-12, the default dialect) with `additionalProperties: false` and the display limits as `minimum`/`maximum`; the arguments are validated again on the server.
- The same validation applies as in the REST API: the rectangle must fit on the display, and the image must be exactly `w`×`h`.
- Results are text content holding the same JSON as the REST responses ([API.md §3](API.md#3-endpoints)).

### 11.4 Bridge process

```
lcdd-mcp [--daemon ADDR:PORT]      (default 127.0.0.1:8523; also --help, --version)
```

- Refuses unknown arguments and a repeated `--daemon` with exit code 2, like `lcdd` (§7).
- Reads newline-delimited JSON-RPC messages from stdin and writes one response per line to stdout. Empty lines are skipped; a line longer than 8 MiB ends the process with an error.
- Logs only to stderr, because stdout carries the protocol.
- Ends with exit code 0 when stdin is closed.
- Forwards each tool call to the REST API through a minimal HTTP/1.1 client on `std::net::TcpStream` (one connection per call, `Connection: close`, `Content-Length` or chunked responses, 2 s connect timeout, 15 s I/O timeout, 16 MiB response limit).
- Has no access to the serial port. If the daemon is not reachable, tool calls return `isError: true` and the bridge keeps running.
- Built from the same cargo package (`src/bin/lcdd-mcp/`) as a second binary. Its own modules (`mcp`, `client`, `base64`) live in that directory and are not part of the library, so the daemon does not compile them.

### 11.5 Client configuration

The configuration for Claude Code, Claude Desktop and VS Code is in the [README](../README.md#mcp). An in-house client spawns `lcdd-mcp`, writes one JSON object per line and reads one line per request:

```
→ {"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-11-25","capabilities":{},"clientInfo":{"name":"x","version":"1"}}}
← {"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-11-25","capabilities":{"tools":{"listChanged":false}},...}}
→ {"jsonrpc":"2.0","method":"notifications/initialized"}
→ {"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"fill_rect","arguments":{"x":0,"y":0,"w":320,"h":40,"color":"003366"}}}
← {"jsonrpc":"2.0","id":2,"result":{"content":[{"type":"text","text":"{\"flushed\":true,\"flush\":{...}}"}]}}
```

The bridge sends images to the daemon as raw PNG/JPEG (`POST /image`), so the daemon's 2 MiB image limit applies to the decoded file, not to the base64 text. A 2 MiB image is about 2.7 MiB as base64, well within the bridge's 8 MiB line limit (`MAX_LINE`).

## 12. Source layout

| File | Content | State |
|---|---|---|
| `src/lib.rs` | library crate shared by both binaries (daemon and the types used by the bridge) | done |
| `src/main.rs` | `lcdd` binary: daemon, `usb-reset`, bench, probe | done |
| `src/bin/lcdd-mcp/main.rs` | MCP bridge: stdio ↔ REST | done, e2e-tested |
| `src/bin/lcdd-mcp/mcp.rs` | MCP dispatcher, trait `Lcd`, tool definitions | done, tests (mock `Lcd`) |
| `src/bin/lcdd-mcp/client.rs` | `HttpLcd`: `Lcd` over the REST API, minimal HTTP/1.1 client | done, tests |
| `src/bin/lcdd-mcp/base64.rs` | base64 encode/decode for MCP image data | done, tests (RFC 4648 vectors) |
| `src/cli.rs` | argument parsing | done, tests |
| `src/constants.rs` | fixed parameters (orientation, `C`, chunk size, timeouts, splash) | done |
| `src/proto.rs` | command encoding, `Rect`, RGB565 | done, tests |
| `src/serial.rs` | tty open/configure, write, drain, read with timeout, hang-up check | done |
| `src/fb.rs` | framebuffer, alpha compositing | done, tests |
| `src/diff.rs` | diff → rectangles | done, tests (incl. randomized coverage test) |
| `src/worker.rs` | shared state, flush log, serial worker, power sequencing, reconnect, stop, reset, progress (`Phase`, §4.8) | done, tests (flush log, stop, progress) |
| `src/signal.rs` | `SIGTERM`/`SIGINT` as a future (§4.6) | done, e2e-tested |
| `src/notify.rs` | systemd notifications (`sd_notify` protocol), watchdog interval (§4.8) | done, tests, e2e-tested |
| `src/watchdog.rs` | health monitor: stall of the serial worker, `STATUS=`, `WATCHDOG=1` (§4.8) | done, tests, e2e-tested |
| `src/usbreset.rs` | `lcdd usb-reset`: re-enumeration of the display's USB device through sysfs (§4.8) | done, tests (fake sysfs tree); run on hardware only as the manual equivalent (§10.8) |
| `src/stallfile.rs` | stall file of `--stall-file`, read by `usb-reset --stall-file` (§4.8) | done, tests, e2e-tested |
| `src/testutil.rs` | helpers for unit tests (temporary directory) | done |
| `src/service.rs` | async service layer (`Service`), waiting for flushes, decoding and encoding off the runtime threads, types shared with the MCP bridge, color and image-format parsing | done, tests |
| `src/http.rs` | tokio runtime and its shutdown, accept loop and connection limit, hyper server settings, REST routes, body limits, validation, Origin/Host checks | done, tests |
| `build.rs` | embeds the short git commit hash for `--version` (`LCDD_GIT_HASH`) | done |
| `src/bench.rs` | benchmark (feature `hw-tests`) | done |
| `src/probe.rs` | interactive hardware checks (feature `hw-tests`) | done |
| `tests/e2e.py` | end-to-end test against a simulated display on a pty, incl. the MCP bridge `lcdd-mcp`, `POST /reset` with a simulated re-enumeration, the stop (`--on-exit`) and the systemd notifications with a display that stops reading; one keep-alive connection for its requests | done |
| `contrib/lcdd.service` | hardened systemd unit (README, systemd) | done, run on hardware (§10.6) |
| `contrib/lcdd-recover.path`, `contrib/lcdd-recover.service` | automatic recovery of a stalled display (§4.8) | done, `systemd-analyze verify`; not run on hardware |
| `contrib/arch/` | Arch Linux package: `PKGBUILD` (latest signed release tag), `lcdd.install`, `Makefile`, signing keys in `keys/pgp/` | done |
| `contrib/man/lcdd.8`, `contrib/man/lcdd-mcp.1` | man pages (man(7) macros) | done, `mandoc -T lint`; options and version checked by `cargo test` |
| `contrib/bash-completion/lcdd`, `contrib/bash-completion/lcdd-mcp` | bash completions (need the `bash-completion` package) | done, `tests/completion.sh`; options checked by `cargo test` |
| `tests/completion.sh` | test of the bash completions without a terminal | done |
| `assets/splash.svg`, `assets/splash.png` | splash screen source and the embedded PNG | done |
| `tools/lcd_clock.py` | analog clock over the HTTP API, standard library only | done |
| `tools/anim.py` | animation over the HTTP API, shows the bytes sent per frame | done, tested against the simulated display |
| `tools/airplay_lcd.py` | AirPlay now-playing screen from the UDP metadata of shairport-sync (cover art, title, artist, album, progress), Pillow only | done, run on hardware with shairport-sync; it led to §10.7 |
| `tools/short_bitmaps.py` | hardware test of the bitmap sizes the device does not draw (§3.3 item 10, HW-TESTING §8.16), standard library only | done, run on hardware (§10.7) |
| `tools/testpat.py`, `assets/testpat_rgb565/` | panel test patterns (exact RGB565) and their generator | done |
| `tools/codeshift.py`, `assets/testpat_rgb565/17_command_codes_320x480.png` | test pattern for the command code replacement (§3.3 item 9), standard library only | done, model checked against `proto::wire_pixel` |
| `assets/retention/`, `tools/retention_exercise.sh` | checkerboards for the image retention test and the black/white clearing script (HW-TESTING §8.12), bash only | done, script tested against the simulated display |
| `docs/QUIRKS.md`, `docs/quirks.svg` | summary of the firmware quirks and their workarounds, with references to this document | done |
| `docs/hero.png` | README picture: rendering of the module with the splash screen | done |
| `docs/API.md`, `docs/openapi.yaml` | HTTP API reference for client authors and LLMs; OpenAPI 3.1 | done, validated |
| `CHANGELOG.md` | release notes; the version is set in `Cargo.toml` | done |
| `.github/workflows/ci.yml`, `.github/dependabot.yml` | lints and tests of pull requests (the amd64 job of the release); weekly dependency updates | done |
| `.github/workflows/release.yml` | release on version tags: lints, tests, static binaries for amd64, arm64 and armv7, with man pages and bash completions in the archive | done, cross builds and e2e (amd64; arm64 and armv7 under qemu) checked locally |
| `AGENTS.md`, `CLAUDE.md`, `.github/prompts/` | rules and task instructions for coding agents | – |
| `rustfmt.toml` | code formatting (`cargo fmt`, line width 120) | – |
