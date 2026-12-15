# Changelog

The project uses [semantic versioning](https://semver.org/). The public interface is the HTTP API ([docs/API.md](docs/API.md)), the command line of `lcdd` and `lcdd-mcp`, and the MCP tools.

## Unreleased

- The daemon notices when the display stops taking data while it stays on USB. Seen once after 13.5 h of operation (DESIGN §10.8, QUIRKS item 9): the firmware no longer took data and did not answer HELLO, so the serial worker blocked in `write()`/`tcdrain()` without a timeout. The daemon kept answering, `GET /status` showed `connected: true`, every `wait=1` request got `503`, a restart blocked again, and only a re-plug helped. The worker now records its progress; after 10 s without progress the daemon logs `serial worker stalled: no progress for N s in phase P` (and `serial worker resumed` when it ends). The message names `lcdd usb-reset`.
- `GET /status` has a new object `worker` with `phase` (`connect`, `idle`, `hello`, `write`, `drain`, `reset`, `stopped`), `last_progress_ms` and `stalled` (API §3.1). `lcdd-mcp` accepts the status of an older daemon without it.
- systemd notifications without libsystemd (std only, no unsafe code): with `$NOTIFY_SOCKET` the daemon sends `READY=1` once it listens, `STATUS=` with the device state (`connected (USBMONITOR_3_5)`, `waiting for the device`, `serial worker stalled in phase P: …`) and `STOPPING=1`; with `$WATCHDOG_USEC` it sends `WATCHDOG=1` at least four times per interval while the worker is not stalled. A `$NOTIFY_SOCKET` that cannot be used ends the daemon with exit status 1. Without these variables nothing changes.
- `contrib/lcdd.service`: `Type=notify` (was `Type=exec`), `WatchdogSec=20s` (systemd restarts the daemon at the latest 30 s after a stall began), and `AF_UNIX` in `RestrictAddressFamilies=` for the notifications. A unit copied from an earlier release keeps working with `Type=exec`; with `Type=notify` it needs `AF_UNIX`.
- At (re)connect HELLO is sent again when no reply arrives within 1 s, at most 3 times in all; the module was seen to leave a single HELLO unanswered after a re-enumeration and to answer the next one, which the daemon reported as `unknown` with a warning. An unexpected reply is logged in hex (`unexpected HELLO reply (2 B: 02 03)`), an answer after a miss as `HELLO answered at attempt 2 of 3`, no reply at all as `no reply to HELLO after 3 attempts`; the daemon then carries on as before. `GET /status` counts the misses in `stats.hello_unanswered`.
- New subcommand `lcdd usb-reset [--method port|authorized] DEVICE` (as root): re-enumerates the display's USB device through sysfs, without a re-plug, for a display whose firmware has stopped taking data. `port` (default) disables the USB port and its USB 3 peer for 2 s; `authorized` deconfigures the device for 2 s. It refuses any USB device but `1a86:5722` and waits up to 15 s for the device to appear again; the running daemon reconnects by itself. Whether it revives a display in that state is not known yet. In all builds; std only.
- Automatic recovery of a stalled display. New daemon option `--stall-file PATH`: the daemon creates `PATH`, holding the absolute device path, when the serial worker stalls and removes it when the worker makes progress again (also at start and stop). `lcdd usb-reset --stall-file PATH` takes the device from that file and removes it; without the file it does nothing and exits with 0. New units `contrib/lcdd-recover.path` (`PathExists=/run/lcdd/stalled`) and `contrib/lcdd-recover.service` (root, oneshot, at most 3 runs in 30 min) run it; `contrib/lcdd.service` adds `RuntimeDirectory=lcdd` and `--stall-file /run/lcdd/stalled`. The Arch package and the release archive include both units. The watchdog stays as a backstop. Not run on a stalled display yet.
- The end-to-end test receives the notifications on a datagram socket and checks the stall and the stall file with a simulated display that stops reading, the HELLO attempts with a simulated display that leaves HELLOs unanswered or answers them unexpectedly, and the refusals of `usb-reset`. DESIGN §4.3, §4.8 and §10.8, QUIRKS items 5 and 9, HW-TESTING §8.17, the README (systemd), the man page, API §3.1, `docs/openapi.yaml` and `docs/architecture.svg` describe it.
- `Cargo.toml` forbids unsafe code (`[lints.rust] unsafe_code = "forbid"`) in the library, both binaries and the tests, so a new `unsafe` block fails the build and CI. The crate had none before. No change in behavior.
- Consistency pass before the release, without a change in behavior: `GET /status` (API, `docs/openapi.yaml`), the man pages, the README and the `get_status` description of `lcdd-mcp` name `lcdd usb-reset` as a way out of a stall and the stall in `get_status`; the HELLO count is stated as "up to 3 times in all"; the unit tests share one temporary-directory helper; DESIGN §12 lists it.

## 2.3.0 – 2026-12-08

- Bitmaps whose payload ends in a short USB packet of 6, 12 or 16 bytes are drawn completely: the device leaves such a packet out, so a rectangle of 3, 6 or 8 pixels (whatever its shape) was not drawn at all and one of, e.g., 35 or 8×161 pixels lacked its last pixels, while the daemon recorded them as drawn; one-pixel steps of a progress bar and remnants of erased text stayed on the panel until their area changed again. The daemon now enlarges such a rectangle by up to two columns or rows (the extra pixels are sent with their desired values). Measured on hardware in DESIGN §10.7; `tools/short_bitmaps.py` (HW-TESTING §8.16) checks it. The end-to-end test fails if the daemon sends such a bitmap.
- Documentation: `SET_BRIGHTNESS` (110) switches the screen on, like `SCREEN_ON` (109), as the vendor's protocol description says; DESIGN §3.2–§3.4 and §10.5, the README and code comments describe it so. No change in behavior.
- `docs/QUIRKS.md` with `docs/quirks.svg`: the firmware quirks of the display and how lcdd works around them (combined writes, short last USB packets, lost bytes, `SET_BRIGHTNESS` as a wake command, no acknowledgements, state after power-up, framing, RESET), in one table with per-item descriptions, references to DESIGN and HW-TESTING, the cost of each workaround (time per bitmap, extra pixels of enlarged rectangles, colors sent one or two steps off) and the open points. The README links it. No change in behavior.
- `docs/diff-rects.svg`: the background grid is aligned with the pixel cells (it was offset by 8 px horizontally and 4 px vertically).
- `tools/airplay_lcd.py`: example client that shows what an AirPlay receiver plays. It reads the UDP metadata of shairport-sync (chunked items included) and draws title, artist, album, cover art, play state and progress, posting only the areas that changed over one keep-alive connection. With nothing playing it lowers the brightness and can switch the display off (`--off-after`); after a restart of lcdd it draws everything again.

## 2.2.0 – 2026-12-07

- `contrib/arch/PKGBUILD`: Arch Linux package for x86_64, built with `makepkg` from the latest release tag of the GitHub repository (highest `vX.Y.Z`, set as `pkgver`); the tag must have a good OpenPGP signature by a key in `validpgpkeys`, whose public keys are in `contrib/arch/keys/pgp/`. It installs the binaries to `/usr/bin`, the man pages, the bash completions and the unit file with `/usr/bin/lcdd`, the group `uucp` and access from `localhost` only (device and subnet are set in a drop-in); `--version` shows the commit hash of the tag. `contrib/arch/Makefile` has targets to build, install, write `.SRCINFO`, run `namcap` and clean up.
- The unit `contrib/lcdd.service` no longer passes `--initial-power splash`, which is the default.
- `tools/retention_exercise.sh` sends all fills on one keep-alive HTTP connection (bash `/dev/tcp`) and no longer needs `curl`; its options and output are unchanged. The end-to-end test also reuses one connection for its requests.
- Code and documentation cleanup without a change in behavior: constants grouped by subsystem and every item documented; the Python example in `docs/API.md` keeps one connection, as its §2.1 advises; `docs/openapi.yaml` lists `stats.resets` as required (the daemon always sends it); README release steps name every file that carries the version and the test commands match CI; DESIGN §4.2 names the reset and stop as worker wake-ups and §12 lists the unit and the Arch package; corrected diagrams (`architecture.svg`: reset and refresh flags; `power-states.svg`: the state names of `GET /status`, reset).

## 2.1.1 – 2026-12-07

- The default of `--initial-power` is `splash` (was `first-image`): after start the daemon shows the built-in splash screen. `--initial-power first-image` keeps the previous behavior.
- At connect, reconnect and after `POST /reset` the daemon sends `SET_MIRROR` with mode 0 (normal) between HELLO and the orientation, as the vendor's Studio does at every start, so a mirror mode left on the module by another program does not show lcdd's content mirrored. The end-to-end simulator decodes `SET_MIRROR`.
- Documentation: `docs/DESIGN.md` §3.4 compares the protocol with the vendor's description (TurzxOpenSource `docs/serial-protocol.md`) and its Windows implementation, and lists the open points: command code 255 is not avoided in pixel data, and whether the device answers it is not known.
- `lcdd-mcp` refuses `--daemon` given more than once (exit status 2), as `lcdd` refuses repeated options. Before, the last value was used.
- The modules of `lcdd-mcp` (`mcp`, `client`, `base64`) moved from the library to `src/bin/lcdd-mcp/`, so the daemon no longer compiles them.
- Code and documentation cleanup without a change in behavior: uniform doc comments and references to the documentation, one helper for the 16-byte commands, `docs/DESIGN.md` §6 refers to `docs/API.md` instead of repeating it, the README refers to `contrib/lcdd.service` instead of copying it, corrected diagrams (`architecture.svg`: order of the commands in a flush; `diff-rects.svg`: the rectangle cap).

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
