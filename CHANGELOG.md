# Changelog

The project uses [semantic versioning](https://semver.org/). The public interface is the HTTP API ([docs/API.md](docs/API.md)), the command line of `lcdd` and `lcdd-mcp`, and the MCP tools.

## Unreleased

- `lcdd`: the power state and the brightness are sent to the device again every 10 s (`--reassert SECONDS`, `0` = never). Under heavy use the display was seen switched off while the daemon took it to be on ([#9](https://github.com/petrkutalek/lcdd/issues/9)). `stats.flushes`, `stats.commands` and `stats.bytes` now also count these transfers.
- Serial port: RTS/CTS hardware handshake is no longer enabled, and is cleared if another program left it set; USB bulk transfers have their own flow control.
- Payload chunk size is checked at compile time to be a multiple of the 64-byte USB packet; `docs/DESIGN.md` §3.3 describes the per-packet processing reported in turing-smart-screen-python PR #1138.
- Image retention test (`docs/HW-TESTING.md` §8.12): 40 px checkerboards in `assets/retention/` and `tools/retention_exercise.sh`, which clears the ghost by filling the display with black and white in turn.
- Man pages `lcdd(8)` and `lcdd-mcp(1)` (`contrib/man/`) and bash completions for both commands (`contrib/bash-completion/`), included in the release archives.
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
