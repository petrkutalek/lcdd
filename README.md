# lcdd

<p align="center">
  <img src="docs/hero.png" width="360" alt="Rendering of a 3.5-inch USB LCD module showing the lcdd splash screen">
</p>

<p align="center">
  <b>Drive a cheap 3.5" USB LCD from anything that speaks HTTP, or let an AI agent draw on it over MCP.</b><br>
  Rust · no async runtime · only changed pixels go over the wire · hardened systemd unit
</p>

HTTP daemon in Rust, with an optional MCP bridge, for the UsbMonitor 3.5" / Turing Smart Screen rev. A display, a 320×480 IPS LCD on USB CDC ACM (`/dev/ttyACM*`, VID `1a86`, PID `5722`).

What it does:

- turns the display on and off,
- sets the brightness,
- draws PNG or JPEG images at a given position (`x`, `y`, `w`, `h`), with PNG transparency,
- fills rectangles and returns a screenshot of the current content,
- offers the same as MCP tools through the separate bridge `lcdd-mcp`, for Claude, GitHub Copilot and other MCP clients,
- optionally shows a built-in splash screen right after start,
- recovers by itself when the USB cable is unplugged and plugged back in.

The daemon keeps the display content in memory and sends only the pixels that changed over the serial line.

## Supported hardware

Small 3.5" USB displays of this kind are sold in large numbers online, for example on AliExpress, usually as a "3.5 inch IPS USB mini screen" or "computer case secondary monitor", sometimes branded Turing Smart Screen or UsbMonitor. Modules that look the same can use different controllers and protocols. lcdd supports only the rev. A protocol. Check the device before buying or using it:

- `lsusb` shows `1a86:5722`,
- the device appears as `/dev/ttyACM*`,
- `lcdd probe` (build with `--features hw-tools`) reports the HELLO reply `01 01 01 01 01 01` (`USBMONITOR_3_5`).

Tested on four modules of this type (320×480, portrait); all behaved the same.

The technical analysis, protocol description and diagrams are in [docs/DESIGN.md](docs/DESIGN.md).

## Status

Version 1.0.0, see [CHANGELOG.md](CHANGELOG.md). `lcdd --version` and `lcdd-mcp --version` print it.

| Part | State |
|---|---|
| Protocol, serial port, CLI | done, unit-tested |
| `lcdd bench`, `lcdd probe` | done, run on real hardware (results in [docs/DESIGN.md §10.2](docs/DESIGN.md#102-results-usbmonitor-35-2026-12-05)) |
| Framebuffer, diff, serial worker, reconnect | done, unit-tested and end-to-end tested against a simulated display |
| REST API | done |
| Daemon on real hardware | tested ([docs/DESIGN.md §10.4](docs/DESIGN.md#104-daemon-on-real-hardware-2026-12-05)) |
| MCP bridge `lcdd-mcp` | done, unit- and end-to-end tested; not yet tried with real MCP clients |

## Build

```bash
cargo build --release
```

The hardware tools `lcdd bench` and `lcdd probe` are left out of the default build. Build them with the cargo feature `hw-tools`:

```bash
cargo build --release --features hw-tools
```

```bash
cargo test
```

The binaries are `target/release/lcdd` (daemon; with `hw-tools` also bench and probe) and `target/release/lcdd-mcp` (MCP bridge). Their only runtime dependency is the C library. The release profile is tuned for size (about 0.96 MB and 0.48 MB, [docs/DESIGN.md §9.1](docs/DESIGN.md#91-release-profile)).

### Prebuilt binaries

Every version tag (`v1.0.0`, …) builds a GitHub release with static binaries (musl, no runtime dependencies) for `amd64` (x86_64), `arm64` (AArch64, e.g. Raspberry Pi OS 64-bit) and `armv7` (32-bit ARM with hard float, e.g. Raspberry Pi OS 32-bit): `lcdd-VERSION-linux-ARCH.tar.gz` with `lcdd`, `lcdd-mcp`, the unit file and a SHA-256 checksum. The workflow is [.github/workflows/release.yml](.github/workflows/release.yml); it also runs the lints, unit tests and the end-to-end test. These builds do not include `hw-tools`.

To publish a release, set the version in `Cargo.toml`, add its section to `CHANGELOG.md`, then:

```bash
git tag v1.0.0 && git push origin v1.0.0
```

### Install

```bash
sudo install -m 0755 target/release/lcdd target/release/lcdd-mcp /usr/local/bin/
```

## Usage

```
lcdd [OPTIONS] <DEVICE>
lcdd bench [--brightness 0..100] <DEVICE>     (feature hw-tools)
lcdd probe [--brightness 0..100] <DEVICE>     (feature hw-tools)
```

| Option | Default | Meaning |
|---|---|---|
| `<DEVICE>` | required | serial device, e.g. `/dev/ttyACM0` or `/dev/serial/by-id/...` |
| `--listen ADDR:PORT` | `127.0.0.1:8523` | HTTP listen address |
| `--brightness 0..100` | `50` | brightness after start |
| `--background RRGGBB` | `000000` | initial framebuffer color |
| `--initial-power MODE` | `first-image` | power after start: `off`, `on`, `first-image` (off until the first `/image` or `/fill` is drawn) or `splash` (on with the built-in splash screen) |
| `--max-body BYTES` | `4194304` | max HTTP request body |

All configuration comes from the command line. The daemon reads no configuration file and no environment variables. At runtime it opens only the serial device and the listening socket.

### Benchmark

Needs a build with `--features hw-tools`.

```bash
./target/release/lcdd bench /dev/ttyACM0
```

The benchmark draws test patterns in portrait and in landscape. For each one it prints throughput, time per operation and the fixed per-command overhead. It tests two write modes:

- **split**: header and payload in separate `write()` calls, the way the Python implementation does it,
- **combined**: header and payload in a single `write()`.

Its results set three constants in the code: the per-command overhead, the orientation and the write mode ([docs/DESIGN.md §10](docs/DESIGN.md#10-measurement-lcdd-bench)).

Step-by-step instructions for testing on the real device: [docs/HW-TESTING.md](docs/HW-TESTING.md).

Panel test patterns (geometry, RGB565 bit order, ramps, gamma, black and white levels, fine detail, text sizes, uniformity) are in `assets/testpat_rgb565/`, generated by `tools/testpat.py`; what to look for on each is in [docs/HW-TESTING.md §8.9](docs/HW-TESTING.md#89-panel-test-patterns).

### Hardware probe

Needs a build with `--features hw-tools`.

```bash
./target/release/lcdd probe /dev/ttyACM0
```

Watch the display and answer each question. The probe checks three things that the protocol source does not document:

- whether `SCREEN_OFF` switches the backlight off completely,
- whether a bitmap sent while the screen is off is kept and shown after `SCREEN_ON`,
- whether brightness 0 % is dark or only dim.

The answers determined how the daemon turns the display on without showing the white power-up screen or a partly drawn frame (see [docs/DESIGN.md](docs/DESIGN.md#44-power-states)).

### Power after start

After USB is plugged in, the display shows a white screen. With the default `--initial-power first-image`, the daemon switches the screen off while initializing the device, right after opening the port. It switches it on only once the first drawing request (`/image` or `/fill`) has been drawn, so the first visible content is the background with that drawing.

With `--initial-power splash` the daemon draws the built-in splash screen while the screen is off and then switches it on. The first drawing from a client (`/image` or `/fill`) is drawn over it; only that rectangle changes. The splash is compiled into the binary from `assets/splash.png` (source `assets/splash.svg`, see [docs/DESIGN.md §4.5](docs/DESIGN.md#45-splash-screen)).

## HTTP API

Full reference for client authors (people or LLMs): [docs/API.md](docs/API.md). Machine-readable: [docs/openapi.yaml](docs/openapi.yaml) (OpenAPI 3.1).

| Method | Path | Body | Purpose |
|---|---|---|---|
| `GET` | `/status` | – | connection, power, brightness, statistics (JSON) |
| `POST` | `/power` | `{"on": true}` | display on/off |
| `POST` | `/brightness` | `{"level": 0..100}` | brightness |
| `POST` | `/image?x=&y=&w=&h=[&wait=0]` | raw PNG or JPEG | draw an image |
| `POST` | `/fill[?wait=0]` | `{"x":0,"y":0,"w":10,"h":10,"color":"ff0000"}` | fill a rectangle |
| `POST` | `/refresh[?wait=0]` | – | force a full redraw |
| `GET` | `/framebuffer` | – | current framebuffer as PNG |

Rules:
- The rectangle must fit on the display (400). The image must be exactly `w`×`h` pixels (422). Images are never scaled.
- Bodies need the matching `Content-Type`: `application/json`, `image/png` or `image/jpeg`.
- Requests with an `Origin` header, or with a `Host` that is not an IP literal or `localhost`, are refused (403). This protects against web pages and DNS rebinding.
- By default (`wait=1`) a drawing request returns once the data has been handed to the device (200). With `wait=0` it returns at once (202). A disconnected device gives 503 after 5 s; the change is kept and drawn after reconnect.
- PNG transparency is composited over the current content.
- `POST /brightness` while the display is off only stores the level; it is sent when the display is switched on. A brightness command sent to the device while its screen is off switches the backlight on again ([docs/DESIGN.md §10.5](docs/DESIGN.md#105-power-off-with-the-backlight-lit-2026-12-05)).

Examples:

```bash
curl --data-binary @clock.png -H 'Content-Type: image/png' 'http://127.0.0.1:8523/image?x=0&y=0&w=320&h=60'
```

```bash
curl -H 'Content-Type: application/json' -d '{"level": 30}' http://127.0.0.1:8523/brightness
```

```bash
curl -s http://127.0.0.1:8523/framebuffer -o screen.png
```

A full redraw takes 1.25 s; a 100×20 px text field takes about 16 ms. Only changed pixels are sent.

## Tests

```bash
cargo test
```

Style and lints (formatting rules in `rustfmt.toml`):

```bash
cargo fmt --check && cargo clippy --all-targets --features hw-tools
```

```bash
cargo build --release && uv run tests/e2e.py target/release/lcdd
```

The end-to-end test starts the daemon against a simulated display on a pseudo-terminal. The simulated display decodes the protocol and keeps its own framebuffer. The test checks pixel equality with `/framebuffer`, command order around power on/off, the error codes, the MCP bridge (`lcdd-mcp`, which must be next to `lcdd`) and reconnect after a simulated unplug.

## MCP

The separate binary `lcdd-mcp` is an MCP server that bridges MCP clients to the daemon: MCP over stdio on one side, the REST API on the other (specification 2025-11-25; 2025-06-18 and 2025-03-26 accepted). The daemon itself contains no MCP code. Tools:

| Tool | Purpose |
|---|---|
| `get_status` | connection, power, brightness, statistics |
| `get_screenshot` | current content as a PNG image, so the model can see the display |
| `set_power`, `set_brightness` | on/off, brightness 0..100 |
| `draw_image` | base64 PNG/JPEG into `x, y, w, h` (exact size, no scaling) |
| `fill_rect` | rectangle in one color `RRGGBB` |
| `refresh` | full redraw |

There is no text tool: the client renders text into a PNG.

Usage: `lcdd-mcp [--daemon ADDR:PORT]` (default `127.0.0.1:8523`; also `--help`, `--version`). The MCP client starts it as a local process.

Claude Code:

```bash
claude mcp add lcd -- /usr/local/bin/lcdd-mcp --daemon 127.0.0.1:8523
```

Claude Desktop and other clients with the `mcpServers` format:

```json
{ "mcpServers": { "lcd": { "command": "/usr/local/bin/lcdd-mcp", "args": ["--daemon", "127.0.0.1:8523"] } } }
```

VS Code / GitHub Copilot (`.vscode/mcp.json`):

```json
{ "servers": { "lcd": { "type": "stdio", "command": "/usr/local/bin/lcdd-mcp", "args": ["--daemon", "127.0.0.1:8523"] } } }
```

Details, error handling and a message trace for an in-house client: [docs/DESIGN.md §11](docs/DESIGN.md#11-mcp-bridge-lcdd-mcp).

## systemd

The unit file is [contrib/lcdd.service](contrib/lcdd.service). Install it as `/etc/systemd/system/lcdd.service`:

```ini
[Unit]
Description=USB LCD display daemon (lcdd)
# Find the device unit with: systemd-escape -p --suffix=device /dev/serial/by-id/usb-REPLACE_ME-if00
After=dev-serial-by\x2did-usb\x2dREPLACE_ME\x2dif00.device

[Service]
Type=exec
# Find the device path with: ls -l /dev/serial/by-id/
ExecStart=/usr/local/bin/lcdd --listen 0.0.0.0:8523 --brightness 30 --initial-power splash /dev/serial/by-id/usb-REPLACE_ME-if00
Restart=always
RestartSec=2

DynamicUser=yes
# group that owns /dev/ttyACM* (Debian/Ubuntu/Fedora: dialout, Arch: uucp)
SupplementaryGroups=dialout
DevicePolicy=closed
DeviceAllow=char-ttyACM rw

ProtectSystem=strict
ProtectHome=yes
PrivateTmp=yes
ProtectProc=invisible
ProcSubset=pid
UMask=0077

ProtectKernelTunables=yes
ProtectKernelModules=yes
ProtectKernelLogs=yes
ProtectControlGroups=yes
ProtectClock=yes
ProtectHostname=yes
RestrictNamespaces=yes
RestrictRealtime=yes
RestrictSUIDSGID=yes
LockPersonality=yes
MemoryDenyWriteExecute=yes
NoNewPrivileges=yes
CapabilityBoundingSet=
AmbientCapabilities=
SystemCallArchitectures=native
SystemCallFilter=@system-service
SystemCallFilter=~@privileged @resources
SystemCallErrorNumber=EPERM

# network: TCP on loopback and the local subnet; narrow the subnet to match yours
RestrictAddressFamilies=AF_INET AF_INET6
IPAddressDeny=any
IPAddressAllow=localhost
IPAddressAllow=192.168.0.0/16

# resources: 11 threads when idle, more with concurrent connections; decoder limit 16 MiB per request
TasksMax=64
MemoryMax=128M

[Install]
WantedBy=dev-serial-by\x2did-usb\x2dREPLACE_ME\x2dif00.device
```

### What differs from the daemon defaults

| Setting | Daemon default | Unit |
|---|---|---|
| `--listen` | `127.0.0.1:8523` | `0.0.0.0:8523` (all IPv4 interfaces) |
| `--brightness` | `50` | `30` |
| `--initial-power` | `first-image` | `splash` |

### Network access

The HTTP API has **no authentication and no TLS**. With this unit, every host in `192.168.0.0/16` can draw on the display, switch it off and read its content.

- `IPAddressDeny=any` with the two `IPAddressAllow=` lines limits traffic to loopback and `192.168.0.0/16`. Change the subnet to match your network, as narrow as possible.
- For local use only, set `--listen 127.0.0.1:8523` and remove `IPAddressAllow=192.168.0.0/16`.
- Remote clients must address the daemon by IP, e.g. `http://192.168.1.10:8523/status`. A host name other than `localhost` in the `Host` header is refused (403).

### Start and device binding

- `After=` orders the service after the serial device unit when both are being started.
- `WantedBy=` the device unit makes systemd start the service when the display appears, at boot or on plug-in. It is not started with `multi-user.target`.
- Unplugging does not stop the service. The daemon keeps running and reopens the device after a replug.
- `Restart=always` with `RestartSec=2` restarts the daemon if the process exits.

### Sandbox

- `DynamicUser=yes` runs the daemon as a temporary unprivileged user. `SupplementaryGroups=` gives it access to the serial device: `dialout` on Debian, Ubuntu and Fedora, `uucp` on Arch.
- `DevicePolicy=closed` with `DeviceAllow=char-ttyACM rw` permits ttyACM devices in addition to the standard pseudo-devices such as `/dev/null`.
- The `Protect*`, `Restrict*`, capability and system call settings limit access to the file system and the kernel.
- `TasksMax=64` and `MemoryMax=128M` limit resources. An idle daemon already has 11 threads, and the HTTP library adds threads for concurrent connections. When the limit is reached, the daemon can stop accepting connections while the process stays alive, so `Restart=` does not help. Raise `TasksMax=` if several clients connect at once.

### Install

Use the `/dev/serial/by-id/...` path. It stays the same when the device re-enumerates as `ttyACM1` after a replug.

1. Find the device path:

   ```bash
   ls -l /dev/serial/by-id/
   ```

2. Get the name of its device unit (use your path):

   ```bash
   systemd-escape -p --suffix=device /dev/serial/by-id/usb-REPLACE_ME-if00
   ```

3. Copy the unit file. In a release archive it is `lcdd.service` in the top directory.

   ```bash
   sudo install -m 0644 contrib/lcdd.service /etc/systemd/system/lcdd.service
   ```

4. Edit `/etc/systemd/system/lcdd.service`:

   - in `ExecStart=`, replace the device path,
   - in `After=` and `WantedBy=`, replace `dev-serial-by\x2did-usb\x2dREPLACE_ME\x2dif00.device` with the output of step 2, keeping the `\x2d` sequences as printed,
   - check the group and the subnet.

5. Check, enable and start:

   ```bash
   sudo systemd-analyze verify /etc/systemd/system/lcdd.service
   sudo systemctl daemon-reload
   sudo systemctl enable --now lcdd
   journalctl -u lcdd -f
   ```

After changing `WantedBy=` in an already enabled unit, run `sudo systemctl daemon-reload && sudo systemctl reenable lcdd`.

## Dependencies

- `rustix` (termios, fcntl, poll), `tiny_http`, `image` (PNG and JPEG only), `serde`, `serde_json`
- test only: Python with Pillow (via `uv`)
- MCP bridge: no additional crates

## License

MIT, see [LICENSE](LICENSE).

The protocol was analyzed from [turing-smart-screen-python](https://github.com/mathoudebine/turing-smart-screen-python) (GPL-3.0-or-later). No code was copied from it.
