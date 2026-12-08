# Firmware quirks and their workarounds

The firmware of the UsbMonitor 3.5" (Turing Smart Screen rev. A, `1a86:5722`, [README](../README.md)) has defects and undocumented behavior that lcdd has to work around. This document lists them in one place. The measurements, the reasoning and the history are in [DESIGN.md](DESIGN.md), referenced per item; the hardware checks are in [HW-TESTING.md](HW-TESTING.md).

![firmware quirks](quirks.svg)

## Overview

| # | Quirk | Effect without a workaround | Workaround in lcdd | Code | Details |
|---|---|---|---|---|---|
| 1 | A bitmap whose header and payload are sent in one `write()` is not drawn | the display does not change; the device consumes the data at full speed and does not hang | header in its own `write()`, payload in chunks of 2 560 B (40 whole 64-byte USB packets, checked at compile time) | `worker::Worker::send`, `constants::BITMAP_CHUNK`, `constants::USB_PACKET` | DESIGN §3.3 item 3, §10.3 |
| 2 | A last short USB packet of 6, 12 or 16 bytes is left out | a bitmap of 3, 6 or 8 pixels is not drawn at all; one of 35, 38 or 40 pixels, or 8×161, lacks its last 3, 6 or 8 pixels | a rectangle whose pixel count modulo 32 is 3, 6 or 8 is enlarged by up to two columns or rows | `proto::IGNORED_TAIL_LENS`, `proto::ignored_tail`, `diff::drawable` | DESIGN §3.3 item 10, §10.7 |
| 3 | Under sustained load the firmware loses bytes that USB delivered and acknowledged | the pixel counter gets out of step and later pixel data is parsed as 6-byte commands, e.g. `SET_BRIGHTNESS` | no pixel byte sent equals a command code; about 10 % of the colors are sent one or two steps off | `proto::COMMAND_CODES`, `proto::wire_pixel` | DESIGN §3.3 item 9, [issue #9](https://github.com/petrkutalek/lcdd/issues/9) |
| 4 | `SET_BRIGHTNESS` (110) switches the screen on, like `SCREEN_ON` | after `SCREEN_OFF` the screen is black with the backlight lit | brightness is sent only while the screen is to be on, right after `SCREEN_ON`; INIT sends mirror and orientation before `SCREEN_OFF` | `worker::Worker::send`, `worker::Worker::has_work`, `worker::init`, `worker::Worker::stop` | DESIGN §3.3 item 7, §4.4, §10.5 |
| 5 | No acknowledgements; only HELLO answers | items 1–3 cannot be detected at run time | prevention instead of detection; `POST /reset` as a manual recovery | `worker::Worker::reset_device` | DESIGN §3.3 item 1, §4.7 |
| 6 | Undefined state after power-up: white screen, orientation and mirror mode unknown | white flash, partly drawn frame, lost orientation after a system resume | INIT at every (re)connect, full frame drawn while the screen is off, then `SCREEN_ON` | `worker::Worker::connect`, `worker::init` | DESIGN §4.3, §4.4, §10.2 |
| 7 | Commands are not framed: the firmware counts bytes | a command inside bitmap payload, or a 16-byte command split into two writes, puts the following commands out of step | one thread owns the port; 16-byte commands are one `write()`; RESET only between flushes; a stop completes the flush in progress | `proto::long_command`, `worker` | DESIGN §3.3 item 2, §3.4, §4.6, §4.7 |
| 8 | RESET (101) is reported to leave some modules unusable until replugged | the display ignores drawing | no automatic reset; RESET only on `POST /reset` | `worker::Worker::reset_device` | DESIGN §4.7 |

## 1. Combined writes are not drawn

The Python implementation writes the 6-byte header on its own and the payload in chunks of `width·8` bytes. When lcdd wrote header and payload in one `write()`, nothing was drawn, while 6-byte commands (power, brightness) worked. A filmed `lcdd bench` run showed no change on the display during all combined cases in both orientations; the next split command after each combined phase was drawn normally. The timings of both modes are equal, so the device reads the combined data at full speed and discards it.

A likely explanation (upstream [mathoudebine/turing-smart-screen-python#1138](https://github.com/mathoudebine/turing-smart-screen-python/pull/1138)): the firmware processes data per 64-byte USB packet, and a combined write puts the header and the first 58 payload bytes into one packet. This is not verified; one observation does not fit it (probe step 5, a single combined full frame, was reported as drawn).

On Linux, cdc-acm sends every `write()` as whole 64-byte packets plus at most one short packet at its end, and no zero-length packet. With the header in its own `write()` (one 6-byte packet) and payload chunks that are a multiple of 64 bytes, the only short packet of a bitmap is its last one. A compile-time assertion checks that `BITMAP_CHUNK` (320 · 8 = 2 560 B) is a multiple of `USB_PACKET` (64 B). `usbmon` can confirm the packet sizes (HW-TESTING §8.13).

The vendor's Windows program also writes the header on its own and the payload in a separate write, with a 10 ms pause after each (DESIGN §3.4). lcdd sends without the pauses.

## 2. Last short packet of 6, 12 or 16 bytes

A bitmap payload of `2·w·h` bytes goes out as full 64-byte packets and one short packet of `len % 64` bytes. If that short packet has 6, 12 or 16 bytes, the device leaves it out:

| Pixels | Payload (B) | Last packet (B) | Drawn |
|---|---|---|---|
| 3 (3×1, 1×3) | 6 | 6 | nothing |
| 6 (1×6, 6×1, 2×3, 3×2) | 12 | 12 | nothing |
| 8 (2×4, 4×2) | 16 | 16 | nothing |
| 35, 38, 40 | 70, 76, 80 | 6, 12, 16 | all but the last 3, 6, 8 pixels |
| 8×161, 161×8 | 2 576 | 16 | all but the last 8 pixels |
| any other size | | 0, 2–4, 8–10, 14, 18–62 | completely |

The shape does not matter, only the pixel count; the timing does not matter either. The three lengths are those of one short command, two short commands and one long command, so the firmware may take such a packet for commands; its code is not available. Short packets of other lengths are drawn, and the following commands are not affected.

Splitting the payload into other `write()` calls does not help as long as the pieces are whole packets, because the packets on the bus stay the same. A first fix that changed only the write split had no effect (DESIGN §10.7).

Seen in practice: a progress bar growing by one 1×6 px step per second stayed mostly empty, and erased text left remnants, while `GET /framebuffer` was correct.

**Workaround.** `diff::drawable` checks every rectangle of a flush. If its pixel count modulo 32 is 3, 6 or 8, it is replaced by the smallest rectangle around it, at most two columns and two rows larger, whose payload ends otherwise. It grows to the right and down where it fits, otherwise to the left and up. The extra pixels are sent with their desired values, which the panel shows or will show anyway. On the 320×480 display every size has such a rectangle; the largest addition is 478 pixels. The end-to-end test fails if the daemon sends a bitmap with such a last packet; `tools/short_bitmaps.py` checks it on the hardware (HW-TESTING §8.16).

## 3. Lost bytes turn pixel data into commands

Under sustained load the firmware loses bytes that USB has delivered and acknowledged; `usbmon` shows a correct stream from the host. The pixel counter of the bitmap then runs into the following bytes, and the firmware parses later pixel data as 6-byte commands, with the command code in byte 5 of each group.

Captured case: one byte lost in a rectangle of color `0x776E` (wire bytes `6E 77`) gave `SET_BRIGHTNESS` (110 = `0x6E`) with values 278 and 477, and the display became much brighter.

**Workaround.** No pixel byte sent may equal one of the 13 command codes in `proto::COMMAND_CODES`:

| Code | Hex | Command |
|---|---|---|
| 40, 41 | `28`, `29` | unnamed codes of the Python implementation |
| 69 | `45` | HELLO |
| 101 | `65` | RESET |
| 102 | `66` | CLEAR |
| 103 | `67` | TO_BLACK |
| 108 | `6C` | SCREEN_OFF |
| 109 | `6D` | SCREEN_ON |
| 110 | `6E` | SET_BRIGHTNESS |
| 121 | `79` | SET_ORIENTATION |
| 122 | `7A` | SET_MIRROR |
| 195 | `C3` | DISPLAY_PIXELS |
| 197 | `C5` | DISPLAY_BITMAP |

`proto::wire_pixel` replaces a pixel byte that equals a code, using two tables computed at compile time:

- high byte (`rrrrrggg`): red one step down, or one step up where that is not safe;
- low byte (`gggbbbbb`): blue at most two steps away, lower first;
- green never changes.

6 487 of the 65 536 RGB565 colors (9.9 %) are affected. The desired FB, the panel FB and `GET /framebuffer` keep the exact values; only the bytes on the wire change. On the display a changed color takes the color of a neighboring step, so in a ramp two or three neighboring steps merge. The test pattern `assets/testpat_rgb565/17_command_codes_320x480.png` shows the effect (HW-TESTING §8.9, §8.14).

Limits: the loss itself is not prevented, and a shifted bitmap stays wrong until its area changes again. Header bytes are not changed. Firmware commands that the Python implementation does not list are not covered, among them code 255 of the vendor's description (see [Open points](#open-points)).

## 4. SET_BRIGHTNESS switches the screen on

`SCREEN_OFF` (108) switches the screen off completely, backlight included, and bitmaps sent afterwards do not switch it on. `SET_BRIGHTNESS` (110), however, switches it on, as `SCREEN_ON` (109) does; the vendor's description lists both as wake commands. When lcdd sent the brightness while the screen was off, the screen was black with the backlight lit (DESIGN §10.5).

**Workaround.** Every flush is ordered like this:

1. `SCREEN_OFF`, if the screen should be off and is not.
2. All bitmaps, then `tcdrain()`.
3. `SCREEN_ON`, if the screen should be on and is not.
4. `SET_BRIGHTNESS`, if the screen is on and the level changed or is unknown, then `tcdrain()`.

`POST /brightness` while the screen is off only stores the level; it is sent right after the next `SCREEN_ON`. INIT sends `SET_MIRROR` and `SET_ORIENTATION` before `SCREEN_OFF`, so nothing but bitmaps follows `SCREEN_OFF` while the screen is to stay off. On stop with `--on-exit off`, `SCREEN_OFF` is the last command sent, so the backlight goes off on hosts that keep USB powered (DESIGN §4.6).

## 5. No acknowledgements

The device answers only HELLO (`01 01 01 01 01 01`). Nothing confirms that a bitmap was drawn or a command was executed. The panel FB therefore holds what was sent, not what the panel shows, and quirks 1–3 cannot be detected at run time. lcdd relies on prevention. If the panel content is wrong, a client can redraw everything with `POST /refresh`, or restart the module with `POST /reset` (§8 below).

## 6. Unknown state after power-up

After USB power-up the display shows a white screen. Whether it keeps an orientation or mirror mode set by another program cannot be read. The upstream project reports lost orientation and corrupted content after a system resume while the device stayed on USB.

**Workaround.** At start and after every reconnect lcdd sends HELLO, `SET_MIRROR` (normal), `SET_ORIENTATION` (portrait) and `SCREEN_OFF`, marks the panel FB invalid and draws the full frame while the screen is off. The panel keeps pixels sent while it is off (`lcdd probe`, DESIGN §10.2), so the screen only shows a complete frame when it is switched on. A full frame takes about 1.25 s.

## 7. Commands are not framed

The firmware has no framing: it counts bytes. A command written into the middle of bitmap payload is taken as pixels, and the pixel counter then swallows the following data. A code comment in the vendor's program says that sending a 16-byte command as 6 + 16 bytes makes the firmware read 6 extra bytes and puts the following commands out of step.

**Workaround.**

- A single thread owns the serial port, so commands and payload cannot interleave.
- `SET_ORIENTATION` and `SET_MIRROR` are built as one 16-byte buffer (`proto::long_command`) and written with one `write()`.
- RESET is sent only between flushes.
- On stop, the worker completes the flush in progress before it closes the port, so the firmware never waits for pixel data that does not come.

## 8. RESET may leave the module unusable

Reports in turing-smart-screen-python say that RESET (101) can leave some modules ignoring drawing until they are replugged (issue #562, PR #1138). lcdd never resets on its own. `POST /reset` sends RESET, waits up to 5 s for the device to leave USB, and the normal reconnect then runs INIT and redraws the full frame (DESIGN §4.7). Not yet tested on the module used for lcdd (HW-TESTING §8.15).

## Open points

1. **Code 255.** The vendor's description lists 255 as a command (connection check, DESIGN §3.4). It is not in `proto::COMMAND_CODES`, so pixel bytes `0xFF` are sent unchanged and could be read as that command after a byte loss. Adding it would change both bytes of white (`0xFFFF`). What the firmware does with 255 is not known.
2. **Pauses.** The vendor's program pauses 10 ms after the header and after the payload; lcdd does not. Whether the pauses would prevent the byte loss of quirk 3 is not known.
3. **Probe step 5.** A single combined full frame was reported as drawn, which does not fit quirk 1 (DESIGN §10.3).
4. **RESET** on the tested module (HW-TESTING §8.15).
