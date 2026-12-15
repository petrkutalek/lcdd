# Testing on real hardware

## 1. Preconditions

- A Linux machine with the display connected over USB.
- A Rust toolchain, 1.88 or newer (edition 2024), e.g. installed via `rustup`.
- Nothing else may use the port. Stop the Python program first (turing-smart-screen-python). lcdd opens the port exclusively, so a second user gets `Device or resource busy`.
- Your user can access the device (group `dialout` on most distributions):

```bash
ls -l /dev/ttyACM* /dev/serial/by-path/ /dev/serial/by-id/
```

```bash
id -nG
```

If `dialout` is missing:

```bash
sudo usermod -aG dialout "$USER"
```

Then log out and back in for the group change to take effect.

### ModemManager

ModemManager probes new `ttyACM` devices by sending AT commands to them. It can grab the port or put unexpected bytes into the display's input. Check whether it is running:

```bash
systemctl is-active ModemManager
```

If it is active, tell it to ignore the display:

```bash
echo 'ATTRS{idVendor}=="1a86", ATTRS{idProduct}=="5722", ENV{ID_MM_DEVICE_IGNORE}="1"' | sudo tee /etc/udev/rules.d/99-lcdd.rules
```

```bash
sudo udevadm control --reload-rules
```

Then unplug the display and plug it back in.

## 2. Build and unit tests

`lcdd probe` and `lcdd bench` (§4, §5) need the cargo feature `hw-tests`:

```bash
cargo build --release --features hw-tests
```

```bash
cargo test
```

## 3. Device information

```bash
lsusb -v -d 1a86:5722 2>/dev/null | grep -E 'idVendor|idProduct|iProduct|iSerial|bcdUSB|wMaxPacketSize|bInterfaceClass'
```

```bash
udevadm info -q property -n /dev/ttyACM0 | grep -E 'ID_SERIAL|ID_MODEL|ID_USB_DRIVER|DEVLINKS'
```

## 4. Probe (interactive)

```bash
./target/release/lcdd probe /dev/ttyACM0
```

Watch the display and answer each question with the letter shown. Keep the summary printed at the end.

## 5. Benchmark

```bash
./target/release/lcdd bench /dev/ttyACM0 | tee bench.txt
```

The benchmark draws colored test patterns in portrait and in landscape, and leaves the display black when it finishes. Its run time depends on the device throughput.

## 6. What to report

1. The probe summary.
2. The complete `bench.txt`.
3. The output of the commands in §3.
4. Anything unusual you saw on the display: flicker, wrong colors, shifted or garbled images, a frozen display.
5. Any error message, verbatim.

## 7. Troubleshooting

| Symptom | Likely cause | Check / fix |
|---|---|---|
| `Permission denied` | user not in `dialout` | §1 |
| `Device or resource busy` | another process has the port open | `fuser -v /dev/ttyACM0` |
| HELLO reply `(0 B)` / `unknown` | the device did not answer within 1 s | unplug and replug the display, run the probe again |
| benchmark hangs | the device stopped reading data (flow control) | Ctrl+C, replug, report the last printed line |
| garbled image | bytes lost or misaligned | report which case and orientation it happened in |

## 8. Daemon on real hardware

Use a second terminal for the `curl` commands. Test images:

```bash
uv run --with pillow python3 -c "
from PIL import Image, ImageDraw
im = Image.new('RGB', (320, 480), (20, 40, 80)); d = ImageDraw.Draw(im)
for i in range(0, 320, 20): d.line([(i, 0), (319 - i, 479)], fill=(255, 200, 0))
im.save('full.png')
t = Image.new('RGBA', (120, 40), (255, 255, 255, 0)); ImageDraw.Draw(t).rectangle([0, 0, 119, 39], outline=(255, 0, 0, 255), width=4)
t.save('box.png')
Image.new('RGB', (100, 20), (0, 200, 0)).save('field.png')"
```

### 8.1 Start: the display must go dark and stay dark

Plug the display in. It shows its white power-up screen. Then start the daemon:

```bash
./target/release/lcdd --initial-power first-image /dev/ttyACM0
```

Expected:
- Log lines `listening on http://127.0.0.1:8523` and `connected to /dev/ttyACM0 (USBMONITOR_3_5)`.
- The white screen goes dark within a fraction of a second.
- The screen stays dark (`--initial-power first-image`), also in a dark room: no backlight glow. INIT sends `SET_MIRROR` before `SET_ORIENTATION` and `SCREEN_OFF` (DESIGN §4.4); a lit backlight here would mean that it has to move.
- The first image (§8.2) is not mirrored: `01_geometry` (§8.9) shows its corners in the expected places.

```bash
curl -s http://127.0.0.1:8523/status
```

Expected: `"connected":true`, `"power":"off-until-image"`.

### 8.2 First image: a complete frame appears at once

```bash
curl -s --data-binary @full.png -H 'Content-Type: image/png' 'http://127.0.0.1:8523/image?x=0&y=0&w=320&h=480'
```

Expected:
- The screen turns on showing the complete picture, without a white flash and without a visible top-to-bottom drawing.
- The response is `"flushed":true` with `"bytes":307218` (frame 307 206 B, `SCREEN_ON` and `SET_BRIGHTNESS` 6 B each) and `"ms"` around 1250.

### 8.3 Partial updates

```bash
curl -s --data-binary @field.png -H 'Content-Type: image/png' 'http://127.0.0.1:8523/image?x=10&y=10&w=100&h=20'
```

Expected: a green field at the top left, `"rects":1`, `"bytes":4006`, `"ms"` around 16.

Send the same request again. Expected: `"rects":0`, `"bytes":0`.

```bash
curl -s --data-binary @box.png -H 'Content-Type: image/png' 'http://127.0.0.1:8523/image?x=100&y=200&w=120&h=40'
```

Expected: a red frame with the picture visible inside it (transparency).

```bash
curl -s -H 'Content-Type: application/json' -d '{"x":0,"y":460,"w":320,"h":20,"color":"ff00ff"}' http://127.0.0.1:8523/fill
```

Expected: a magenta bar at the bottom.

### 8.4 Power and brightness

```bash
curl -s -H 'Content-Type: application/json' -d '{"on":false}' http://127.0.0.1:8523/power
```

```bash
curl -s --data-binary @field.png -H 'Content-Type: image/png' 'http://127.0.0.1:8523/image?x=200&y=100&w=100&h=20'
```

```bash
curl -s -H 'Content-Type: application/json' -d '{"on":true}' http://127.0.0.1:8523/power
```

Expected: the screen goes dark, stays dark while the image is sent, and turns on with the new green field already in place.

```bash
curl -s -H 'Content-Type: application/json' -d '{"level":10}' http://127.0.0.1:8523/brightness
```

```bash
curl -s -H 'Content-Type: application/json' -d '{"level":100}' http://127.0.0.1:8523/brightness
```

### 8.5 Framebuffer and refresh

```bash
curl -s http://127.0.0.1:8523/framebuffer -o screen.png
```

Expected: `screen.png` matches the display.

```bash
curl -s -X POST http://127.0.0.1:8523/refresh
```

Expected: the display looks the same (full redraw of identical content), `"bytes":307206`.

### 8.6 Unplug and replug

1. Unplug the USB cable. Expected log within about 1 s: `device hung up; reconnecting`, then `cannot open ...` (retrying).
2. While unplugged, send the green field to a new position (`x=200&y=300`). Expected: after 5 s, HTTP 503.
3. Plug the cable back in. Expected:
   - the log shows `connected to ...`,
   - the white power-up screen disappears,
   - the full picture appears at once, including the change from step 2.

If the device comes back under a different name (`ttyACM1`), the daemon keeps retrying the old path. In that case use a stable path from §1: `/dev/serial/by-path/...` names the USB port and stays valid as long as the display is plugged into the same port; `/dev/serial/by-id/...` names the device by its USB serial number, which is the same on every module of this type ([README, Device path](../README.md#device-path)).

### 8.7 Splash screen

Stop the daemon and start it with the default `--initial-power splash` (replace the device path):

```bash
./target/release/lcdd /dev/ttyACM0
```

Expected:
- the white power-up screen disappears, then the whole splash screen appears at once (about 1.25 s after start, no partly drawn frame),
- `curl -s http://127.0.0.1:8523/status` shows `"power":"on"`,
- after unplug and replug, the splash appears again,
- the first image sent with `curl` (§8.2) replaces only its rectangle; the rest of the splash stays.

### 8.8 Power off in the dark (DESIGN §10.5)

Check in a dark room; the backlight glow of a black screen is hard to see in daylight.

1. Start the daemon with `--initial-power first-image`. Expected: after the white power-up screen, the display is completely dark (no backlight glow).
2. Send an image (§8.2). Expected: the image appears.
3. Switch off:
   ```bash
   curl -s -H 'Content-Type: application/json' -d '{"on": false}' http://127.0.0.1:8523/power
   ```
   Expected: completely dark.
4. While off, change the brightness:
   ```bash
   curl -s -H 'Content-Type: application/json' -d '{"level": 80}' http://127.0.0.1:8523/brightness
   ```
   Expected: still completely dark.
5. Switch on, then off again:
   ```bash
   curl -s -H 'Content-Type: application/json' -d '{"on": true}' http://127.0.0.1:8523/power
   ```
   ```bash
   curl -s -H 'Content-Type: application/json' -d '{"on": false}' http://127.0.0.1:8523/power
   ```
   Expected: on at 80 % brightness, then completely dark.
6. Unplug and replug the USB cable while the display is off. Expected: white power-up screen, then completely dark.

### 8.9 Panel test patterns

`assets/testpat_rgb565/` holds 17 full-screen patterns. Every pixel is an exact RGB565 color, so lcdd does not change it when it converts the image. The panel gets exactly the file content except for colors with a byte equal to a device command code (DESIGN §3.3 item 9): those are sent with red one step or blue up to two steps away. Patterns 01–16 are generated by `tools/testpat.py`, pattern 17 by `tools/codeshift.py`:

```bash
uv run tools/testpat.py
```

```bash
uv run tools/codeshift.py
```

Show one pattern:

```bash
curl -s --data-binary @assets/testpat_rgb565/01_geometry_320x480.png -H 'Content-Type: image/png' 'http://127.0.0.1:8523/image?x=0&y=0&w=320&h=480'
```

Show all of them, 5 s each:

```bash
for f in assets/testpat_rgb565/*.png; do echo "$f"; curl -s -o /dev/null --data-binary @"$f" -H 'Content-Type: image/png' 'http://127.0.0.1:8523/image?x=0&y=0&w=320&h=480'; sleep 5; done
```

| Pattern | Expected | A fault shows as |
|---|---|---|
| `01_geometry` | white 1 px frame on all four edges; red TL, green TR, blue BL, white BR; TOP arrow at the top; round circles; cyan cross in the center | a missing edge line (coordinate off by one), swapped corners (mirrored or rotated), ellipses (wrong scaling), a sheared grid (lost bytes) |
| `02_color_bars` | white, yellow, cyan, green, magenta, red, blue, black; 8 evenly spaced grays | wrong or swapped colors (byte order, channel swap) |
| `03_ramps` | 32 red, 64 green, 32 blue and 32 gray steps, each brighter than its left neighbor; red step 5 equals step 4 (command code replacement), gray steps 3, 5 and 25 have blue (gray 5 also red) one step lower | a missing, doubled or reversed step elsewhere: stuck or swapped data bit |
| `04_bit_order` | top: 5 red bars (bits 15–11), 6 green (10–5), 5 blue (4–0), each group darker to the right; bottom: the same order with one bit missing | colors in the wrong group: swapped bytes or bit order |
| `05_gamma` | one patch per half blends with the 1 px pattern around it; its label is the panel's gamma at the current brightness (typical 2.0–2.4); the patch of gray 25 (`CE`) has blue one step lower | – (measurement); repeat at brightness 30 and 100 |
| `06_levels` | top: 8 dark patches (`08`–`42`) distinguishable from black; bottom: 8 light patches (`F7`–`BD`) distinguishable from white; patches `18` and `CE` have blue one step lower, `29` also red | patches that vanish: crushed blacks or clipped whites |
| `07_checker_1px` | a fine, even gray; no flicker, no moving patterns | flicker, stripes or moiré: polarity inversion artifacts or a pixel offset |
| `08_lines` | 1 px gratings at the top, 2 px at the bottom; vertical left, horizontal right; all evenly sharp | merged or uneven lines; vertical and horizontal looking very different |
| `09_hue_sweep` | smooth hues across, white at the top to black at the bottom | strong bands beyond the RGB565 steps, missing hues |
| `10_text` | text from 8 to 24 px, white on black and black on white | gives the smallest readable label size for clients |
| `11_black` … `16_gray50` | uniform fields | dead or stuck pixels, uneven backlight; `11_black` at brightness 100 in a dark room shows backlight bleed |
| `17_command_codes` | four ramps of 32 bands; at every white tick the band takes the color of a neighbor (table in §8.14); the bottom ramp (control) has no tick and 32 distinct bands | ticked bands distinct from their neighbors: the daemon does not replace command code bytes; a merge without a tick: data bit fault as in `03_ramps` |

### 8.10 Animation: only changed areas are sent

`tools/anim.py` moves a ball over a static background and sends every frame as a full 320×480 PNG. The daemon compares it with what the panel shows and sends only the changed areas.

```bash
uv run tools/anim.py
```

```bash
uv run tools/anim.py --mode refresh --frames 10
```

Expected with the default `--mode full` (ball radius 20 px, 6 px per frame): about 2 rectangles and 4.4 kB per frame, which is 1.4 % of a full frame, and roughly 20 ms of transfer instead of 1250 ms. The ball moves smoothly, and the background never flickers. With `--mode refresh` every frame is a full redraw (about 1.25 s each), drawn visibly from top to bottom. `--mode rect` sends only the rectangle around the ball and should give the same byte counts as `full`.

### 8.11 Installed service in the systemd sandbox (DESIGN §10.6)

The unit in `contrib/` runs the daemon under a system call filter (`SystemCallFilter=`) with `SystemCallErrorNumber=EPERM`. A blocked call therefore does not kill the process and is not logged by the kernel; it fails with `EPERM`, which the daemon reports as `Operation not permitted (os error 1)`. A clean start alone does not show that every code path is allowed, so each path is run once. Install the unit as described in the [README](../README.md#install-the-unit), then:

```bash
systemctl status lcdd
```

Expected: `active (running)`, `Tasks: 4 (limit: 16)`, log lines `listening on ...` and `connected to ...`.

PNG encoding on the blocking thread pool, then the thread count:

```bash
curl -sS -o /dev/null http://127.0.0.1:8523/framebuffer; systemctl show -p TasksCurrent lcdd
```

Expected: `TasksCurrent=5`; about 10 s later `4` again.

PNG decoding, waiting for the flush, and keep-alive (two requests on one connection):

```bash
curl -sS -o /tmp/fb.png http://127.0.0.1:8523/framebuffer
```

```bash
curl -sS -w ' %{http_code} conn=%{num_connects}\n' -H 'Content-Type: image/png' --data-binary @/tmp/fb.png 'http://127.0.0.1:8523/image?x=0&y=0&w=320&h=480' --next -w ' %{http_code} conn=%{num_connects}\n' http://127.0.0.1:8523/status
```

Expected: the draw result (`"rects":0`, the image equals the panel) with `200 conn=1`, then the status with `200 conn=0`.

Idle timeout: a connection that sends nothing is closed after 10 s without a response.

```bash
time (exec 3<>/dev/tcp/127.0.0.1/8523; cat <&3)
```

Expected: `real` about 10 s, no output.

Stop and start the service (signal handling, `--on-exit off`):

```bash
sudo systemctl stop lcdd; systemctl show -p ExecMainStatus,Result lcdd
```

Expected: the screen goes dark at once, backlight included; `ExecMainStatus=0`, `Result=success`; log lines `SIGTERM received; stopping` and `screen switched off`. Then:

```bash
sudo systemctl start lcdd
```

Unplug and replug the display, then check the log:

```bash
journalctl -u lcdd -b --no-pager | grep -iE 'not permitted|os error|panic|hung up|connected'
```

Expected: `device hung up; reconnecting`, one `cannot open ... (os error 2) (retrying)` while unplugged, then `connected to ...`. Any `os error 1` is a blocked system call. To find out which one, let the filter kill the process instead, so that the kernel logs the call number:

```bash
sudo systemctl edit lcdd
```

```ini
[Service]
SystemCallErrorNumber=
```

```bash
sudo systemctl restart lcdd
```

Repeat the failing step, then:

```bash
journalctl -k -b | grep -i 'audit.*syscall='
```

`ausyscall <number>` (package `audit`) gives the name. Remove the override afterwards:

```bash
sudo systemctl revert lcdd
```

### 8.12 Image retention

A static image left on an IPS panel can leave a faint ghost that fades after the image changes (temporary image retention). This test produces it on purpose, makes it visible and clears it again. It takes 15–30 min with the pattern on the screen, plus the time to clear the ghost.

`assets/retention/` holds two full-screen 320×480 checkerboards with 40 px squares (8 × 12), pure black `000000` and white `ffffff`:

| File | Top-left square |
|---|---|
| `checker_40px_320x480.png` | white |
| `checker_40px_inverted_320x480.png` | black |

Each is the other with black and white swapped.

1. Set the brightness used in practice, for example the 30 of the unit, or 100 for the strongest effect. Note the value.

   ```bash
   curl -s -H 'Content-Type: application/json' -d '{"level": 100}' http://127.0.0.1:8523/brightness
   ```

2. Show the checkerboard and leave it for 15–30 min. Note the time. Nothing else may draw on the display in the meantime (stop `tools/lcd_clock.py` and other clients).

   ```bash
   curl -s --data-binary @assets/retention/checker_40px_320x480.png -H 'Content-Type: image/png' 'http://127.0.0.1:8523/image?x=0&y=0&w=320&h=480'
   ```

3. Detection: fill the whole display with 50 % gray and look at it at once, straight on and at an angle, in a dim room.

   ```bash
   curl -s -H 'Content-Type: application/json' -d '{"x":0,"y":0,"w":320,"h":480,"color":"808080"}' http://127.0.0.1:8523/fill
   ```

   Expected without retention: a uniform gray. Retention shows as a faint checkerboard in the gray. Note whether it is visible, whether the former white or black squares look lighter, and how long it takes to fade by itself (look again every minute or two).

4. Control: repeat steps 2 and 3 with `checker_40px_inverted_320x480.png`. A ghost caused by retention follows the last pattern, so its squares swap places. A pattern that stays in the same place in both runs is non-uniformity of the panel or the backlight, not retention; compare with `16_gray50` from §8.9 before the test.

5. Clearing: fill the display with black and white in turn. `tools/retention_exercise.sh` does that through `/fill`, by default every 2 s for 30 min:

   ```bash
   tools/retention_exercise.sh
   ```

   ```bash
   tools/retention_exercise.sh -u http://192.168.1.10:8523 -p 5 -d 10
   ```

   | Option | Default | Meaning |
   |---|---|---|
   | `-u URL` | `http://127.0.0.1:8523` | daemon address |
   | `-p SECONDS` | `2` | time each color is shown |
   | `-d MINUTES` | `30` | total duration; `0` runs until Ctrl-C |

   Every fill changes all pixels and is a full redraw, about 1.25 s on the serial line, so a period below that has no effect. A failed request (daemon down, display unplugged: `503`) is reported and the script goes on. It prints the elapsed time every 30 cycles and a summary at the end or on Ctrl-C. It needs only `bash` and sends all fills on one keep-alive connection.

6. Check again with the 50 % gray fill from step 3. If a ghost remains, run step 5 again and note the total time until the gray is uniform.

Record: the brightness, the time the checkerboard was on, whether and how strongly the ghost was visible, the result of the control, and the time until it was gone (by itself, and with the script).

### 8.13 USB packets (DESIGN §3.3)

Checks that cdc-acm sends no zero-length packets to the display. Needs root and the `usbmon` module.

```bash
sudo modprobe usbmon
```

```bash
lsusb -d 1a86:5722
```

Note the bus number (`Bus 001` → `1`) and start the capture on that bus, keeping only bulk OUT submissions:

```bash
sudo cat /sys/kernel/debug/usb/usbmon/1u | awk '$3 == "S" && $4 ~ /^Bo:/ {print $6}' | sort -n | uniq -c
```

In a second terminal:

```bash
curl -s -X POST http://127.0.0.1:8523/refresh
```

```bash
curl -s -H 'Content-Type: application/json' -d '{"x":10,"y":10,"w":100,"h":20,"color":"ff0000"}' http://127.0.0.1:8523/fill
```

Stop the capture with Ctrl-C. Expected: URB lengths of 6 (headers and commands), 2560 and smaller payload lengths, and no URB of length `0`.

### 8.14 Sustained load with random colors (DESIGN §3.3 item 9)

Draw random rectangles in random colors for an hour, so that the link stays busy:

```bash
end=$((SECONDS + 3600)); while ((SECONDS < end)); do w=$((RANDOM % 320 + 1)); h=$((RANDOM % 480 + 1)); curl -s -o /dev/null -H 'Content-Type: application/json' -d "{\"x\":$((RANDOM % (321 - w))),\"y\":$((RANDOM % (481 - h))),\"w\":$w,\"h\":$h,\"color\":\"$(printf '%06x' $((RANDOM * 32768 + RANDOM)) | tail -c 6)\"}" http://127.0.0.1:8523/fill; done
```

Expected: the display never switches off and its brightness never changes. Areas drawn wrong can still occur.

The color shift of the replacement is visible with `17_command_codes` (§8.9):

```bash
curl -s --data-binary @assets/testpat_rgb565/17_command_codes_320x480.png -H 'Content-Type: image/png' 'http://127.0.0.1:8523/image?x=0&y=0&w=320&h=480'
```

| Ramp (top to bottom) | Changed bands (band → color sent) |
|---|---|
| red 0–31, green 43, blue 0 | 8→7, 12→11, 13→14, 24→23 |
| blue 0–31, green 43, red 0 | 5→4, 6→4, 7→8, 12→11, 13→11, 14→15, 25→24, 26→27 |
| red 0–31, green 0, blue 0 | 5→4 |
| blue 0–31, green 32, red 0 (control) | none |

Expected: at every tick the band looks the same as the neighbor named in the table, so 4–6 and 11–13 of the second ramp form wide bands. With a build without the replacement (before [#10](https://github.com/petrkutalek/lcdd/pull/10)) every ramp has 32 distinct bands. `GET /framebuffer` returns the exact colors of the file in both cases. `uv run tools/codeshift.py --preview preview.png` writes a 2× preview: the file on the left, the colors the panel gets on the right.

### 8.15 Reset (DESIGN §4.7)

Run this last: a reset may leave the module ignoring drawing until it is replugged. Draw something first, so the redraw is visible:

```bash
curl -s -H 'Content-Type: application/json' -d '{"x":0,"y":0,"w":320,"h":60,"color":"ff8000"}' http://127.0.0.1:8523/fill
```

```bash
time curl -s -X POST http://127.0.0.1:8523/reset
```

Expected:
- The display goes white or dark for a few seconds (restart), then shows the same content as before, with the orange bar, at the same brightness.
- `"flushed":true`, `"bytes":307218` (screen on), `real` well below 15 s.
- The log shows `reset sent, device left USB after N ms; reconnecting`, then `connected to ...`. `dmesg` shows the USB disconnect and the new enumeration; note whether the tty name changed.
- `GET /status`: `stats.resets` is 1, `stats.connects` grew by 1.

Then draw again (e.g. the fill above with another color). Expected: drawn at once. If nothing is drawn any more, the module is one of those that ignore drawing after a reset: note it and replug.

If the log says `device still present after 5 s`, the module did not restart on RESET; note what the display showed.

After a system resume (optional): suspend the computer with the display attached and the daemon running, resume, and note what the display shows. Then send the reset above and note whether that restores it. With the sleep hook from the [README](../README.md#after-a-system-resume), check that the display is redrawn after resume without further action.

### 8.16 Short bitmaps (DESIGN §3.3 item 10)

Draws rectangles whose payload ends in a short USB packet of the lengths the device leaves out (6, 12 or 16 bytes), each in its own flush. It needs the daemon of this version or later, which enlarges them, and checks that they are drawn completely:

```bash
uv run tools/short_bitmaps.py
```

Expected (the script prints the same):
- Top left, 40 rows: row *n* holds three 1×*n* px lines; gray marks at the left label every 5th row (longer every 10th). Every row is drawn and each one is 1 px longer than the one above: rows 3, 6 and 8 are present, rows 35, 38 and 40 are not shorter than their neighbors.
- Below, 7 rows of 20 small red rectangles of 3, 6 and 8 pixels (3×1, 1×3, 2×3, 3×2, 2×4, 4×2) and 3×3 as a control: every row is drawn.
- Right, two vertical bars of 8×160 and 8×161 px; bottom, horizontal bars of 160×8 and 161×8 px. The 161×8 bar has a straight right end, 1 px longer than the bar above it; with an older daemon its last 8 pixels (the last 16-byte USB packet) are missing.

`GET /framebuffer` shows the same in any version; a row or the bar end missing on the panel only means that the device did not draw a bitmap the daemon sent. With an older daemon rows 3, 6 and 8 and the 3-, 6- and 8-pixel rectangles are missing, and rows 35, 38 and 40 end 3, 6 and 8 pixels short (DESIGN §10.7).

### 8.17 Readiness and watchdog under systemd (DESIGN §4.8)

With the unit of `contrib/` (`Type=notify`, `WatchdogSec=20s`), after `sudo systemctl restart lcdd`:

```bash
systemctl status lcdd --no-pager | sed -n 1,8p
```

Expected: `active (running)` and a line `Status: "connected (USBMONITOR_3_5)"`. No `os error 1` and no `cannot notify systemd` in the log.

The keep-alives arrive (the timestamp moves on between two calls a few seconds apart) and the worker is not stalled:

```bash
systemctl show -p WatchdogUSec,WatchdogTimestampMonotonic,NRestarts lcdd; sleep 3; systemctl show -p WatchdogTimestampMonotonic lcdd
```

```bash
curl -s http://127.0.0.1:8523/status
```

Expected: `WatchdogUSec=20s`, a larger `WatchdogTimestampMonotonic` the second time, `NRestarts=0`; in the status `"worker":{"phase":"idle",...,"stalled":false}`.

Unplug the display for 30 s, then replug it. Expected: `Status: "waiting for the device"` while it is unplugged, `connected (USBMONITOR_3_5)` again afterwards, and still `NRestarts=0`: an absent device does not trigger the watchdog.

A display that stops taking data (DESIGN §10.8) cannot be provoked on purpose. When it happens, before re-plugging:

1. Save the log: `journalctl -u lcdd -u lcdd-recover -o short-precise --no-pager | tail -60`. Expected: `serial worker stalled: no progress for 10 s in phase …`. With the recovery units installed, in the same second `lcdd-recover.service` starts, `usb-reset` logs `stall file /run/lcdd/stalled names …` and `disabling …`, the daemon logs `device hung up` and `serial worker resumed`, and about 5 s later `connected to … (USBMONITOR_3_5)`; no `Watchdog timeout`. Without them, or if the reset did not help: within 20 s `Watchdog timeout` from systemd and a restart.
2. If the display did not recover: record where the worker blocks: as root, `cat /proc/$(systemctl show -p MainPID --value lcdd)/task/*/stack`.
3. Without the recovery units, try a re-enumeration without a re-plug and note whether the display recovers within about 10 s (log `device hung up`, then `connected to …`): first `sudo lcdd usb-reset --method authorized DEVICE`, then, if it did not help, `sudo lcdd usb-reset DEVICE` (port disabled and enabled). Re-plug only if neither helped.

`lcdd usb-reset` on a working display checks the mechanism (it does not show that it revives a display that takes no data):

```bash
sudo lcdd usb-reset /dev/serial/by-path/pci-0000:00:14.0-usb-0:4:1.0
```

Expected: `disabling …usb2-port4 and …usb3-port4 for 2 s` (no peer on some machines), no warning that the device is still present, `is back as /dev/ttyACM0 after` about 3000–5000 ms; in the daemon's log `device hung up`, then `connected to … (USBMONITOR_3_5)`. The same with `--method authorized`.

The automatic recovery (units `lcdd-recover.path` and `lcdd-recover.service` installed and `lcdd-recover.path` active) on a working display: write the stall file as the daemon would, under a temporary name first, so the service never reads it half written:

```bash
systemctl is-active lcdd-recover.path
```

```bash
sudo sh -c 'printf "%s\n" /dev/serial/by-path/pci-0000:00:14.0-usb-0:4:1.0 > /run/lcdd/stalled.tmp && mv /run/lcdd/stalled.tmp /run/lcdd/stalled'
```

```bash
journalctl -u lcdd -u lcdd-recover -o short-precise --no-pager -n 20; ls /run/lcdd
```

Expected: `active`; `lcdd-recover.service` ran once (`stall file /run/lcdd/stalled names …`, `disabling …`, `is back as … after` about 3000–5000 ms, `Finished`), the daemon reconnected, and `/run/lcdd` is empty. The file belongs to root here instead of the daemon's user, so this does not check `CAP_DAC_OVERRIDE`; a real stall does.

### 8.18 What to report

- The daemon log.
- The JSON responses with `bytes` and `ms` from §8.2 and §8.3.
- For the test patterns (§8.9): faults per pattern, the gamma read from `05_gamma`, and the smallest readable text size from `10_text`.
- For the animation (§8.10): the summary lines of `--mode full` and `--mode refresh`.
- For the sandbox (§8.11): the `systemctl status` output, whether the screen went dark on `systemctl stop`, and any log line with `os error 1`.
- For image retention (§8.12): brightness, time with the checkerboard, visibility of the ghost in the gray fill, the control with the inverted checkerboard, and the time until the ghost was gone.
- For USB packets (§8.13): the list of URB lengths.
- For sustained load (§8.14): every change of power or brightness, and every area drawn wrong, with the time; for `17_command_codes`, the ticked bands that differ from the neighbor in the table.
- For the reset (§8.15): the log lines, the time, whether the tty name changed, whether drawing works afterwards, and what the display showed after resume with and without the reset.
- For the watchdog (§8.17): the `systemctl status` line `Status:`, `WatchdogTimestampMonotonic` before and after, `NRestarts`; the output of `lcdd usb-reset` for both methods and of the automatic recovery; for a display that stopped taking data, the log, the stacks and which re-enumeration helped.
- Whether the expectations marked "Expected" held, especially: no white flash at start, a complete frame appearing at once, correct recovery after replug, and how the splash screen looks on the panel (colors, text sharpness).
