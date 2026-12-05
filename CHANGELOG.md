# Changelog

The project uses [semantic versioning](https://semver.org/). The public interface is the HTTP API ([docs/API.md](docs/API.md)), the command line of `lcdd` and `lcdd-mcp`, and the MCP tools.

## Unreleased

- systemd unit (`contrib/lcdd.service`):
  - listens on `0.0.0.0:8523`, access limited to loopback and `192.168.0.0/16`,
  - brightness 30, splash screen at start,
  - started by the serial device unit instead of `multi-user.target`,
  - `TasksMax` raised from 16 to 64.
- README: systemd section rewritten to match the unit.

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
