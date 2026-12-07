# Changelog

The project uses [semantic versioning](https://semver.org/). The public interface is the HTTP API ([docs/API.md](docs/API.md)), the command line of `lcdd` and `lcdd-mcp`, and the MCP tools.

## Unreleased

- At connect, reconnect and after `POST /reset` the daemon sends `SET_MIRROR` with mode 0 (normal) before the orientation, as the manufacturer's TURZX Studio does at every start. A mirror mode left on the module by another program no longer shows lcdd's content mirrored. The end-to-end simulator decodes `SET_MIRROR`.
- Pauses as in TURZX Studio: 100 ms after opening the port, and 10 ms after every batch sent to the device (each command, each bitmap header, each bitmap payload), counted from `tcdrain()`. Every rectangle now costs 20 ms more (a full frame about 1.27 s, a 100×20 field about 36 ms); the per-command overhead of the diff grows from 32 B to 4970 B accordingly, so changes are merged into fewer, larger rectangles. `STOP_TIMEOUT` grows from 3 s to 5 s. `lcdd bench` and `lcdd probe` are unchanged. The end-to-end test checks the pauses at INIT.
- `docs/DESIGN.md` §3.4 compares the protocol with the manufacturer's description (TurzxOpenSource `docs/serial-protocol.md`): the CDC ACM interface (not CH340), the full-frame time (1.25 s measured, not 27 s), the probe code 255, the start-up order and its delays.
- The screen is switched on with `SET_BRIGHTNESS` alone; `SCREEN_ON` is no longer sent. Measured by hand: brightness sent while the screen is off switches it on with the content visible, and a later `SCREEN_OFF` leaves it completely dark. `POST /power on` therefore sends the brightness also when the level did not change, and a full redraw with the screen on reports 307 212 B instead of 307 218 B.
- `docs/DESIGN.md` §10.5: measured separately, a brightness command sent while the screen is off switches the screen on again, backlight and content (register 110 "wake / backlight" in the manufacturer's document); an orientation command alone does not. No change of behavior: brightness is still sent only while the screen is on.
- `tools/stress.py`: sustained load for HW-TESTING §8.14 over one keep-alive connection with `wait=1`, random colors or the issue #9 color `70ec70`; replaces the `curl` loop, which left gaps between flushes.
- `tools/probe255.py` and HW-TESTING §8.15: the probe code 255 gets no reply and has no visible effect on the tested module, also with non-zero coordinates, so `0xFF` stays a plain pixel byte. The reset test is now §8.16.

## 2.1.0 – 2026-12-06

Features and fixes since 2.0.0, and a pre-release cleanup of code and documentation that changes no behavior of the daemon or the MCP bridge.

- `--on-exit off|keep` (default `off`): on `SIGTERM` or `SIGINT` the daemon completes the transfer in progress, switches the screen off, backlight included, and exits with status 0. Before, it ended at once and the display stayed lit with its last content. `--on-exit keep` keeps that behavior apart from the exit status.
- `POST /reset[?wait=0]`: sends RESET to the device. The device restarts and enumerates again; the daemon reconnects, initializes it and redraws the whole content with the current power state and brightness. `wait=1` waits up to 15 s for the redraw. New status field `stats.resets`.
- The daemon releases the exclusive mode of the serial port (`TIOCNXCL`) before closing it. Before, reopening a tty that outlived the close failed with `EBUSY` for an unprivileged daemon, so it could not reconnect.
- Serial port: no hardware flow control; RTS/CTS is cleared when the port is opened.
- Pixel bytes equal to a device command code are sent with red one step or blue up to two steps away, so pixel data the firmware parses as commands after losing bytes cannot switch the display off or change its brightness ([#9](https://github.com/petrkutalek/lcdd/issues/9)). `GET /framebuffer` keeps the exact colors. Test pattern `17_command_codes` (`tools/codeshift.py`, HW-TESTING §8.14) shows the shift.
- Payload chunk size is checked at compile time to be a multiple of the 64-byte USB packet; `docs/DESIGN.md` §3.3 describes the per-packet processing reported in turing-smart-screen-python PR #1138.
- Image retention test (`docs/HW-TESTING.md` §8.12): 40 px checkerboards in `assets/retention/` and `tools/retention_exercise.sh`, which clears the ghost by filling the display with black and white in turn.
- Man pages `lcdd(8)` and `lcdd-mcp(1)` (`contrib/man/`) and bash completions for both commands (`contrib/bash-completion/`), included in the release archives.
- `--version` of `lcdd` and `lcdd-mcp` shows the short git commit hash of the build, e.g. `lcdd 2.1.0 (b293799)`, with `-dirty` (`b293799-dirty`) when tracked files differ from that commit; untracked files do not count. `build.rs` reads it with `git rev-parse`; the environment variable `LCDD_GIT_HASH` overrides it, and without git or a `.git` directory only the version is shown.
- `tools/lcd_clock.py` shows English day names and the date as `YYYY-MM-DD`.
- Code and documentation cleanup: consistent Rust idioms and doc comments, context managers in the Python tools and tests, American spelling throughout, corrected statements in the README (tokio is used), DESIGN, HW-TESTING (Rust 1.88; the §8.13 `/fill` example lacked `Content-Type`) and the man page; the release workflow checks out without persisted credentials.
- HTTP API: `ms` in flush reports (`flush`, `stats.last_flush`) is an integer, the transfer duration rounded to the nearest millisecond (was a floating-point number).

## 2.0.0 – 2026-12-05

- `lcdd`: HTTP daemon for 3.5" USB LCD modules (Turing Smart Screen / UsbMonitor rev. A, 320×480).
  - REST API: `/status`, `/framebuffer`, `/power`, `/brightness`, `/image` (PNG/JPEG with alpha), `/fill`, `/refresh`.
  - HTTP/1.1 server on hyper and tokio with a fixed number of threads; the serial port is driven by its own thread.
  - Persistent connections (keep-alive) with a 10 s idle timeout, pipelining, at most 32 open connections.
  - Fixed request limits: image bodies 2 MiB, JSON bodies 4 KiB (`413`), request head 16 KiB (`431`), head timeout 10 s, body timeout 30 s (`408`).
  - Strict query parameters on every path; a panic while handling a request gives `500` and the daemon keeps serving.
  - `--listen`, `--brightness`, `--background`, `--initial-power off|on|first-image|splash`, built-in splash screen.
  - Only changed pixels are sent; reconnect after unplug with a full redraw.
- `lcdd-mcp`: MCP bridge (stdio ↔ REST API), MCP specification 2025-11-25 (2025-06-18 and 2025-03-26 accepted).
- `lcdd bench` and `lcdd probe` behind the cargo feature `hw-tests`.
- systemd unit (`contrib/lcdd.service`):
  - bound to the serial device by its USB port (`/dev/serial/by-path/...`), started when the device appears,
  - ordered after `network.target`,
  - listens on `0.0.0.0:8523`, access limited to loopback and `192.168.0.0/16`,
  - brightness 30, splash screen at start,
  - hardened sandbox, `TasksMax=16`, `MemoryMax=128M`.
- Documentation: README (installation, device path), HTTP API reference (`docs/API.md`, `docs/openapi.yaml`), design (`docs/DESIGN.md`), hardware testing (`docs/HW-TESTING.md`).

## 1.0.0 – 2026-12-05

First release.

- `lcdd`: HTTP daemon for 3.5" USB LCD modules (Turing Smart Screen / UsbMonitor rev. A, 320×480).
  - REST API: `/status`, `/framebuffer`, `/power`, `/brightness`, `/image` (PNG/JPEG with alpha), `/fill`, `/refresh`.
  - Only changed pixels are sent; reconnect after unplug with a full redraw.
  - `--initial-power off|on|first-image|splash`, built-in splash screen.
  - Power off keeps the backlight dark (brightness is sent only while the screen is on).
- `lcdd-mcp`: MCP bridge (stdio ↔ REST API), MCP specification 2025-11-25 (2025-06-18 and 2025-03-26 accepted).
- `lcdd bench` and `lcdd probe` behind the cargo feature `hw-tools`.
- Hardened systemd unit (`contrib/lcdd.service`), HTTP API reference (`docs/API.md`, `docs/openapi.yaml`).
