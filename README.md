# lcdd

<p align="center">
  <img src="docs/hero.png" width="360" alt="Rendering of a 3.5-inch USB LCD module showing the lcdd splash screen">
</p>

<p align="center">
  <b>Drive a cheap 3.5" USB LCD from anything that speaks HTTP, or let an AI agent draw on it over MCP.</b><br>
  Rust · fixed number of threads · only changed pixels go over the wire · hardened systemd unit
</p>

HTTP daemon in Rust, with an optional MCP bridge, for the UsbMonitor 3.5" / Turing Smart Screen rev. A display, a 320×480 IPS LCD on USB CDC ACM (`/dev/ttyACM*`, VID `1a86`, PID `5722`).

What it does:

- turns the display on and off,
- sets the brightness,
- draws PNG or JPEG images at a given position (`x`, `y`, `w`, `h`), with PNG transparency,
- fills rectangles and returns a screenshot of the current content,
- offers the same as MCP tools through the separate bridge `lcdd-mcp`, for Claude, GitHub Copilot and other MCP clients,
- optionally shows a built-in splash screen right after start,
- recovers by itself when the USB cable is unplugged and plugged back in,
- restarts the device on request (`POST /reset`) and redraws it, for example after a system resume.

The daemon keeps the display content in memory and sends only the pixels that changed over the serial line.

## Supported hardware

Small 3.5" USB displays of this kind are sold in large numbers online, for example on AliExpress, usually as a "3.5 inch IPS USB mini screen" or "computer case secondary monitor", sometimes branded Turing Smart Screen or UsbMonitor. Modules that look the same can use different controllers and protocols. lcdd supports only the rev. A protocol. Check the device before buying or using it:

- `lsusb` shows `1a86:5722`,
- the device appears as `/dev/ttyACM*`,
- `lcdd probe` (build with `--features hw-tests`) reports the HELLO reply `01 01 01 01 01 01` (`USBMONITOR_3_5`).

Tested on four modules of this type (320×480, portrait); all behaved the same.

The technical analysis, protocol description and diagrams are in [docs/DESIGN.md](docs/DESIGN.md). The firmware quirks that lcdd works around are summarized in [docs/QUIRKS.md](docs/QUIRKS.md).

## Status

Version 2.3.0, see [CHANGELOG.md](CHANGELOG.md). `lcdd --version` and `lcdd-mcp --version` print it.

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

The hardware tools `lcdd bench` and `lcdd probe` are left out of the default build. Build them with the cargo feature `hw-tests`:

```bash
cargo build --release --features hw-tests
```

The binaries are `target/release/lcdd` (daemon; with `hw-tests` also bench and probe) and `target/release/lcdd-mcp` (MCP bridge). Their only runtime dependency is the C library. The release profile is tuned for size (about 1.2 MB and 0.48 MB, [docs/DESIGN.md §9.1](docs/DESIGN.md#91-release-profile)).

### Prebuilt binaries

Every version tag (`v2.1.0`, …) builds a GitHub release with static binaries (musl, no runtime dependencies) for `amd64` (x86_64), `arm64` (AArch64, e.g. Raspberry Pi OS 64-bit) and `armv7` (32-bit ARM with hard float, e.g. Raspberry Pi OS 32-bit): `lcdd-VERSION-linux-ARCH.tar.gz` with `lcdd`, `lcdd-mcp`, the unit file, the man pages (`man/`) and the bash completions (`bash-completion/`), and a SHA-256 checksum. The workflow is [.github/workflows/release.yml](.github/workflows/release.yml); it also runs the lints, unit tests and the end-to-end test. These builds do not include `hw-tests`.

To publish a release, set the version in `Cargo.toml` (and `Cargo.lock`), in the `.TH` lines of both man pages (`cargo test` checks that they match), in `info.version` of `docs/openapi.yaml`, in the API version of `docs/API.md` and in the [Status](#status) section above, and turn `## Unreleased` in `CHANGELOG.md` into the section of the version. Then sign and push the tag as described in [Signed release tags](#signed-release-tags); the release workflow refuses a tag that differs from the version in `Cargo.toml`.

### Install

```bash
sudo install -m 0755 target/release/lcdd target/release/lcdd-mcp /usr/local/bin/
```

Man pages, `lcdd(8)` and `lcdd-mcp(1)`:

```bash
sudo install -D -m 0644 contrib/man/lcdd.8 /usr/local/share/man/man8/lcdd.8
```

```bash
sudo install -D -m 0644 contrib/man/lcdd-mcp.1 /usr/local/share/man/man1/lcdd-mcp.1
```

Bash completions for both commands. They need the `bash-completion` package, which loads them from this directory on first use:

```bash
sudo install -D -m 0644 -t /usr/local/share/bash-completion/completions contrib/bash-completion/lcdd contrib/bash-completion/lcdd-mcp
```

They complete the options and their fixed values (`--initial-power` and `--on-exit` modes, `--brightness` steps, the default `--listen` and `--daemon` addresses), the subcommands `bench` and `probe`, and the device: with nothing typed, the existing `/dev/serial/by-path/*`, `/dev/serial/by-id/*` and `/dev/ttyACM*` names, otherwise file names. Names with `:`, such as by-path names, complete as one word. In a release archive the files are in `man/` and `bash-completion/`.

### Arch Linux

[contrib/arch/PKGBUILD](contrib/arch/PKGBUILD) builds an x86_64 package of the latest release with `makepkg`: it clones the GitHub repository, takes the highest tag `vX.Y.Z` as `pkgver` and builds that tag. It runs the unit tests and installs the binaries to `/usr/bin`, the man pages, the bash completions, the unit files and the license. In the packaged unit the binary path is `/usr/bin/lcdd`, the group is `uucp` and `IPAddressAllow=` lists only `localhost`. The device and the network are set in a drop-in, which an upgrade keeps:

```bash
cd contrib/arch && make install
```

```bash
sudo systemctl edit lcdd.service
```

```ini
[Unit]
After=dev-serial-by\x2dpath-pci\x2d0000:00:14.0\x2dusb\x2d0:4:1.0.device

[Service]
ExecStart=
ExecStart=/usr/bin/lcdd --listen 0.0.0.0:8523 --brightness 30 --stall-file /run/lcdd/stalled /dev/serial/by-path/pci-0000:00:14.0-usb-0:4:1.0
IPAddressAllow=192.168.1.0/24

[Install]
WantedBy=
WantedBy=dev-serial-by\x2dpath-pci\x2d0000:00:14.0\x2dusb\x2d0:4:1.0.device
```

Use your device path and its device unit (see [Install the unit](#install-the-unit), steps 1 and 2) and your subnet. `IPAddressAllow=` adds to `localhost`; the empty `ExecStart=` and `WantedBy=` clear the values of the packaged unit. For local use only, leave out `IPAddressAllow=` and set `--listen 127.0.0.1:8523`. Then:

```bash
sudo systemctl enable --now lcdd.service
```

For the [automatic recovery](#automatic-recovery):

```bash
sudo systemctl enable --now lcdd-recover.path
```

[contrib/arch/Makefile](contrib/arch/Makefile) wraps the commands: `make` builds the package, `make install` builds and installs it, `make srcinfo` writes `.SRCINFO` for the AUR, `make lint` runs `namcap`, `make clean` removes `build/` and `.SRCINFO`. makepkg runs in `build/` on a copy of the PKGBUILD, because it writes the `pkgver` of the release back into the file; the clone in `build/lcdd` is fetched again by the next build. After a new release, `make install` upgrades the package.

#### Signed release tags

The PKGBUILD builds the highest tag `vX.Y.Z` only if it is an annotated tag of that name with a good OpenPGP signature by a key in `validpgpkeys`; otherwise `prepare()` stops with an error. It verifies against a keyring in `build/src/gnupg` that holds only the public keys in `contrib/arch/keys/pgp/<fingerprint>.asc`, so keys in your own keyring do not count. Tags up to `v2.1.0` are not signed.

Once, on the machine that creates the tags:

1. Create a signing key, unless you have one, and note its fingerprint (40 hex digits):

   ```bash
   gpg --quick-gen-key 'Your Name <you@example.com>' ed25519 sign 2y
   ```

   ```bash
   gpg --list-secret-keys --with-colons | awk -F: '$1 == "fpr" { print $10; exit }'
   ```

2. Let git sign tags with it:

   ```bash
   git config user.signingkey FINGERPRINT
   ```

   ```bash
   git config tag.gpgSign true
   ```

3. Put the public key and the fingerprint into the package, and commit both:

   ```bash
   mkdir -p contrib/arch/keys/pgp && gpg --armor --export FINGERPRINT > contrib/arch/keys/pgp/FINGERPRINT.asc
   ```

   In `contrib/arch/PKGBUILD`: `validpgpkeys=('FINGERPRINT')`.

4. Optionally add the public key to GitHub (Settings, SSH and GPG keys), which then marks the tags as verified.

For each release, sign and check the tag before pushing it:

```bash
git tag -s -m v2.2.0 v2.2.0
```

```bash
git verify-tag v2.2.0 && git push origin v2.2.0
```

When the key expires, extend it (`gpg --quick-set-expire FINGERPRINT 2y`) and export it to `keys/pgp/` again; a new key needs its own file and fingerprint in `validpgpkeys`.

## Usage

```
lcdd [OPTIONS] <DEVICE>
lcdd usb-reset [--method port|authorized] <DEVICE | --stall-file PATH>
lcdd bench [--brightness 0..100] <DEVICE>     (feature hw-tests)
lcdd probe [--brightness 0..100] <DEVICE>     (feature hw-tests)
```

| Option | Default | Meaning |
|---|---|---|
| `<DEVICE>` | required | serial device, e.g. `/dev/ttyACM0`, `/dev/serial/by-path/...` or `/dev/serial/by-id/...` (see [Device path](#device-path)) |
| `--listen ADDR:PORT` | `127.0.0.1:8523` | HTTP listen address |
| `--brightness 0..100` | `50` | brightness after start |
| `--background RRGGBB` | `000000` | initial framebuffer color |
| `--initial-power MODE` | `splash` | power after start: `off`, `on`, `first-image` (off until the first `/image` or `/fill` is drawn) or `splash` (on with the built-in splash screen) |
| `--on-exit MODE` | `off` | power when the daemon stops on `SIGTERM` or `SIGINT`: `off` (finish the transfer in progress, switch the screen and backlight off) or `keep` (leave the last content on) |
| `--stall-file PATH` | none | create `PATH`, holding the device path, while the serial worker is stalled; read by `lcdd usb-reset --stall-file` ([Automatic recovery](#automatic-recovery)) |

The same reference, with exit codes, is in the man pages `lcdd(8)` and `lcdd-mcp(1)` ([contrib/man/](contrib/man/), see [Install](#install)).

All configuration comes from the command line. The daemon reads no configuration file; the only environment variables it reads are those of systemd (`NOTIFY_SOCKET`, `WATCHDOG_USEC`, `WATCHDOG_PID`, see [Readiness and watchdog](#readiness-and-watchdog)). At runtime it opens only the serial device, the listening socket and, under systemd, the notification socket.

### USB reset

```bash
sudo lcdd usb-reset /dev/serial/by-path/pci-0000:00:14.0-usb-0:4:1.0
```

For a display whose firmware has stopped taking data while it stays on USB ([docs/QUIRKS.md](docs/QUIRKS.md) item 9): re-enumerates its USB device through sysfs, without a re-plug. `--method port` (default) disables the USB port and enables it again after 2 s; `--method authorized` deconfigures and configures the device. It needs root, refuses any USB device but `1a86:5722` and waits up to 15 s for the device to appear again. A running daemon notices the hang-up and reconnects by itself. Tested on hardware only on a working display; whether it revives a display in that state is not known yet ([docs/DESIGN.md §4.8](docs/DESIGN.md#48-watchdog)).

With `--stall-file PATH` instead of `DEVICE` it takes the device path from the daemon's stall file and removes the file; without the file it does nothing and exits with 0. systemd runs it this way in the [automatic recovery](#automatic-recovery).

### Benchmark

Needs a build with `--features hw-tests`.

```bash
./target/release/lcdd bench /dev/ttyACM0
```

The benchmark draws test patterns in portrait and in landscape. For each one it prints throughput, time per operation and the fixed per-command overhead. It tests two write modes:

- **split**: header and payload in separate `write()` calls, the way the Python implementation does it,
- **combined**: header and payload in a single `write()`.

Its results set three constants in the code: the per-command overhead, the orientation and the write mode ([docs/DESIGN.md §10](docs/DESIGN.md#10-measurement-lcdd-bench)).

Step-by-step instructions for testing on the real device: [docs/HW-TESTING.md](docs/HW-TESTING.md).

Panel test patterns (geometry, RGB565 bit order, ramps, gamma, black and white levels, fine detail, text sizes, uniformity, command code replacement) are in `assets/testpat_rgb565/`, generated by `tools/testpat.py` and `tools/codeshift.py`; what to look for on each is in [docs/HW-TESTING.md §8.9](docs/HW-TESTING.md#89-panel-test-patterns). Checkerboards for the image retention test are in `assets/retention/`, the clearing script is `tools/retention_exercise.sh` ([docs/HW-TESTING.md §8.12](docs/HW-TESTING.md#812-image-retention)).

### Hardware probe

Needs a build with `--features hw-tests`.

```bash
./target/release/lcdd probe /dev/ttyACM0
```

Watch the display and answer each question. The probe checks behavior that the protocol source does not document:

- whether `SCREEN_OFF` switches the backlight off completely,
- whether a bitmap sent while the screen is off is kept and shown after `SCREEN_ON`,
- whether brightness 0 % is dark or only dim,
- whether a bitmap is drawn when its payload, or header and payload together, are written in one `write()`.

The answers determined how the daemon turns the display on without showing the white power-up screen or a partly drawn frame (see [docs/DESIGN.md](docs/DESIGN.md#44-power-states)).

### Power after start

After USB is plugged in, the display shows a white screen. With `--initial-power first-image`, the daemon switches the screen off while initializing the device, right after opening the port. It switches it on only once the first drawing request (`/image` or `/fill`) has been drawn, so the first visible content is the background with that drawing.

With the default `--initial-power splash` the daemon draws the built-in splash screen while the screen is off and then switches it on. The first drawing from a client (`/image` or `/fill`) is drawn over it; only that rectangle changes. The splash is compiled into the binary from `assets/splash.png` (source `assets/splash.svg`, see [docs/DESIGN.md §4.5](docs/DESIGN.md#45-splash-screen)).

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
| `POST` | `/reset[?wait=0]` | – | restart the device (it re-enumerates), then a full redraw |
| `GET` | `/framebuffer` | – | current framebuffer as PNG |

Rules:
- The rectangle must fit on the display (400). The image must be exactly `w`×`h` pixels (422). Images are never scaled.
- Bodies need the matching `Content-Type`: `application/json`, `image/png` or `image/jpeg`.
- Requests with an `Origin` header, or with a `Host` that is not an IP literal or `localhost`, are refused (403). This protects against web pages and DNS rebinding.
- Bodies are limited to 2 MiB for images and 4 KiB for JSON (413).
- Connections stay open for further requests (HTTP/1.1 keep-alive) and are closed after 10 s without a request; at most 32 connections are open at a time ([docs/API.md §2.1](docs/API.md#21-connections)).
- By default (`wait=1`) a drawing request returns once the data has been handed to the device (200). With `wait=0` it returns at once (202). A disconnected device gives 503 after 5 s; the change is kept and drawn after reconnect.
- PNG transparency is composited over the current content.
- `POST /brightness` while the display is off only stores the level; it is sent when the display is switched on. The device's brightness command also switches the screen on ([docs/DESIGN.md §3.3](docs/DESIGN.md#33-properties-relevant-to-the-design), item 7).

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

### Example: AirPlay now-playing screen

[tools/airplay_lcd.py](tools/airplay_lcd.py) shows what an AirPlay receiver plays: title, artist, album, cover art, play state and progress. It listens for the UDP metadata of [shairport-sync](https://github.com/mikebrady/shairport-sync) and posts only the screen areas that changed, over one keep-alive connection. Its only dependency is Pillow; text uses DejaVu Sans (`--font` for another TrueType font), because Pillow's built-in font has no glyphs beyond ASCII. In `shairport-sync.conf`:

```
metadata = {
    enabled = "yes";
    include_cover_art = "yes";
    socket_address = "127.0.0.1";
    socket_port = 5555;
    socket_msglength = 65000;
    progress_interval = 1.0;
};
```

```bash
uv run tools/airplay_lcd.py --brightness 50 --idle-brightness 15 --off-after 600
```

With nothing playing it shows "Nothing playing" at `--idle-brightness` and switches the display off after `--off-after` seconds. `--dump` prints every received metadata item. If lcdd restarts, the script draws the whole screen again.

## Tests

The checks of the CI workflow ([.github/workflows/ci.yml](.github/workflows/ci.yml)). Formatting rules are in `rustfmt.toml`:

```bash
cargo fmt --check
```

```bash
cargo clippy --locked --all-targets --features hw-tests -- -D warnings
```

```bash
cargo test --locked --release
```

Man pages and bash completions (need `mandoc` and `bash-completion`):

```bash
mandoc -T lint -W warning contrib/man/lcdd.8 contrib/man/lcdd-mcp.1
```

```bash
bash tests/completion.sh
```

End-to-end test:

```bash
cargo build --locked --release && uv run tests/e2e.py target/release/lcdd
```

`tests/completion.sh` calls the completion functions with prepared command lines, without a terminal. `cargo test` checks that every option in `--help` appears in the man page and the completion of each binary, and that the man pages carry the crate version.

The end-to-end test starts the daemon against a simulated display on a pseudo-terminal. The simulated display decodes the protocol and keeps its own framebuffer. The test checks pixel equality with `/framebuffer`, command order around power on/off, the error codes, the HTTP connection limits (keep-alive, timeouts, body and header sizes, connection count), the MCP bridge (`lcdd-mcp`, which must be next to `lcdd`), reconnect after a simulated unplug, the splash screen, `POST /reset` with a simulated re-enumeration, what the daemon sends when it stops (`--on-exit`), and the systemd notifications (`READY=1`, `STATUS=`, `WATCHDOG=1`, `STOPPING=1`) with a simulated display that stops reading, which must stall the worker, stop the keep-alives and create the stall file (`--stall-file`) until it reads again.

## MCP

The separate binary `lcdd-mcp` is an MCP server that bridges MCP clients to the daemon: MCP over stdio on one side, the REST API on the other (specification 2025-11-25; 2025-06-18 and 2025-03-26 accepted). The daemon itself contains no MCP code. Tools:

| Tool | Purpose |
|---|---|
| `get_status` | connection, power, brightness, statistics, stall of the serial worker |
| `get_screenshot` | current content as a PNG image, so the model can see the display |
| `set_power`, `set_brightness` | on/off, brightness 0..100 |
| `draw_image` | base64 PNG/JPEG into `x, y, w, h` (exact size, no scaling) |
| `fill_rect` | rectangle in one color `RRGGBB` |
| `refresh` | full redraw |

There is no text tool: the client renders text into a PNG. `POST /reset` has no MCP tool.

Usage: `lcdd-mcp [--daemon ADDR:PORT]` (default `127.0.0.1:8523`; also `--help`, `--version`; man page `lcdd-mcp(1)`). The MCP client starts it as a local process.

Claude Code:

```bash
claude mcp add lcd -- /usr/local/bin/lcdd-mcp --daemon 127.0.0.1:8523
```

Claude Desktop (`claude_desktop_config.json`) and other clients with the `mcpServers` format:

```json
{ "mcpServers": { "lcd": { "command": "/usr/local/bin/lcdd-mcp", "args": ["--daemon", "127.0.0.1:8523"] } } }
```

VS Code / GitHub Copilot (`.vscode/mcp.json`):

```json
{ "servers": { "lcd": { "type": "stdio", "command": "/usr/local/bin/lcdd-mcp", "args": ["--daemon", "127.0.0.1:8523"] } } }
```

Details, error handling and a message trace for an in-house client: [docs/DESIGN.md §11](docs/DESIGN.md#11-mcp-bridge-lcdd-mcp).

## systemd

The unit file is [contrib/lcdd.service](contrib/lcdd.service); its comments name each setting that depends on the system. It runs `lcdd --listen 0.0.0.0:8523 --brightness 30` on the display's `/dev/serial/by-path/` name in a hardened sandbox, and is started when that device appears. Installation steps are in [Install the unit](#install-the-unit) below; the subsections explain the settings.

### What differs from the daemon defaults

| Setting | Daemon default | Unit |
|---|---|---|
| `--listen` | `127.0.0.1:8523` | `0.0.0.0:8523` (all IPv4 interfaces) |
| `--brightness` | `50` | `30` |

### Network access

The HTTP API has **no authentication and no TLS**. With this unit, every host in `192.168.0.0/16` can draw on the display, switch it off and read its content.

- `IPAddressDeny=any` with the two `IPAddressAllow=` lines limits traffic to loopback and `192.168.0.0/16`. Change the subnet to match your network, as narrow as possible.
- For local use only, set `--listen 127.0.0.1:8523` and remove `IPAddressAllow=192.168.0.0/16`.
- Remote clients must address the daemon by IP, e.g. `http://192.168.1.10:8523/status`. A host name other than `localhost` in the `Host` header is refused (403).

### Start and device binding

- `After=` orders the service after the serial device unit when both are being started.
- `After=network.target` makes systemd stop the daemon before the network at shutdown, so open connections are closed by the daemon. `network-online.target` is not needed: binding `0.0.0.0` works before any interface is configured. With `--listen` on a specific LAN address the bind fails until that address exists; the daemon then exits and `Restart=always` retries it every 2 s.
- `WantedBy=` the device unit makes systemd start the service when the display appears, at boot or on plug-in. It is not started with `multi-user.target`.
- Unplugging does not stop the service. The daemon keeps running and reopens the device after a replug.
- `systemctl stop`, a restart and the shutdown of the computer send `SIGTERM`. With the default `--on-exit off` the daemon then switches the screen off and exits with status 0, within about 4 s at most (requests in progress get 1 s, a full frame in progress is completed). Many computers keep USB powered while off (standby power), so without this the display would stay lit with its last content.
- `Restart=always` with `RestartSec=2` restarts the daemon if the process exits.

### Readiness and watchdog

- `Type=notify`: the daemon reports to systemd when it listens (`READY=1`) and shows the device state in `systemctl status` (`Status: "connected (USBMONITOR_3_5)"`, `"waiting for the device"`).
- `WatchdogSec=20s`: the display's firmware can stop taking data while it stays on USB ([docs/QUIRKS.md](docs/QUIRKS.md) item 9). The daemon then blocks in a write without a timeout. It logs `serial worker stalled` after 10 s, `GET /status` reports `"stalled": true` in `worker`, and the keep-alives to systemd stop, so systemd aborts and restarts the daemon at the latest 30 s after the stall began.
- A restart alone does not revive such a display; it needs a re-plug, or try [`lcdd usb-reset`](#usb-reset) ([docs/DESIGN.md §4.8](docs/DESIGN.md#48-watchdog)), which the [automatic recovery](#automatic-recovery) runs. The old process may take up to 30 s to end, because closing the tty waits for the data the device does not take.

### Automatic recovery

Optional, with the units [contrib/lcdd-recover.path](contrib/lcdd-recover.path) and [contrib/lcdd-recover.service](contrib/lcdd-recover.service):

- `lcdd.service` runs the daemon with `--stall-file /run/lcdd/stalled` in `RuntimeDirectory=lcdd`. The file exists while the serial worker is stalled.
- `lcdd-recover.path` starts `lcdd-recover.service` when the file appears. It runs `lcdd usb-reset --stall-file /run/lcdd/stalled` as root, which removes the file and re-enumerates the display's USB device; the daemon reconnects by itself, before the watchdog would restart it.
- A display that is still stalled after a reset is not reset again at once; the next attempt follows the next stall, e.g. after the watchdog has restarted the daemon. After 3 runs in 30 min `lcdd-recover.path` fails and stops watching until `sudo systemctl reset-failed lcdd-recover.service lcdd-recover.path && sudo systemctl start lcdd-recover.path`.
- The service runs as root with `CAP_DAC_OVERRIDE` only, no network and a read-only file system apart from `/sys`, `/dev`, `/proc` and `/run/lcdd`. Leave out `ProtectKernelTunables=` and `PrivateDevices=`: they hide what it writes and reads.
- Whether a re-enumeration revives a display in this state is not known yet (HW-TESTING §8.17). Without these units nothing changes; the watchdog still restarts the daemon.

### After a system resume

If the display shows wrong content after suspend or hibernation while the daemon keeps running (the device stayed on USB), a sleep hook can restart it with `POST /reset`; the daemon then reconnects and redraws everything. Not tested on hardware yet (HW-TESTING §8.15). Install as `/usr/lib/systemd/system-sleep/lcdd` and make it executable:

```sh
#!/bin/sh
# systemd-sleep(8) runs this with "pre" before and "post" after suspend/hibernation
[ "$1" = post ] && curl -s -o /dev/null -X POST 'http://127.0.0.1:8523/reset?wait=0'
exit 0
```

`POST /reset` is not sent automatically, because some modules ignore drawing after a reset until they are replugged ([docs/DESIGN.md §4.7](docs/DESIGN.md#47-reset)).

### Sandbox

- `DynamicUser=yes` runs the daemon as a temporary unprivileged user. `SupplementaryGroups=` gives it access to the serial device: `dialout` on Debian, Ubuntu and Fedora, `uucp` on Arch.
- `DevicePolicy=closed` with `DeviceAllow=char-ttyACM rw` permits ttyACM devices in addition to the standard pseudo-devices such as `/dev/null`.
- `RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6`: TCP for the API, `AF_UNIX` only for the notifications to systemd. Without `AF_UNIX` the daemon cannot report `READY=1` and exits with an error.
- The `Protect*`, `Restrict*`, capability and system call settings limit access to the file system and the kernel.
- `TasksMax=16` and `MemoryMax=128M` limit resources. The daemon has a fixed number of threads: 4, and at most 8 while images are decoded, independent of the number of connections. At most 32 connections are open at a time, each with a request body of at most 2 MiB, so request bodies take at most 64 MiB.

### Device path

udev creates two stable names for the display, both symbolic links to the current `/dev/ttyACM*`:

| Path | Identifies | Example |
|---|---|---|
| `/dev/serial/by-path/...` | the USB port the display is plugged into (controller and hub chain) | `/dev/serial/by-path/pci-0000:00:14.0-usb-0:4:1.0` |
| `/dev/serial/by-id/...` | the device: manufacturer, product and serial number | `/dev/serial/by-id/usb-2017-2-25_UsbMonitor_USB35INCHIPSV2-if00` |

Both stay the same when the device re-enumerates as `ttyACM1` after a replug. The unit uses the by-path name:

- All modules of this type report the same serial number (`USB35INCHIPSV2`). With two displays connected, the by-id link points to only one of them; the by-path links tell them apart.
- A by-path name changes when the cable is moved to another port or behind another hub, and on a PC also when the PCI address of the USB controller changes (for example after adding a PCIe card). The daemon then keeps trying to open the old path, and the unit is no longer started on plug-in.
- For a single display that may move between ports, use the by-id name instead.

udev also creates a by-path name with the USB revision (`...-usbv2-0:4:1.0`); the unit uses the name without it, which older udev versions also create.

### Install the unit

1. Find the device path (see [Device path](#device-path)):

   ```bash
   ls -l /dev/serial/by-path/
   ```

2. Get the name of its device unit (use your path):

   ```bash
   systemd-escape -p --suffix=device /dev/serial/by-path/pci-0000:00:14.0-usb-0:4:1.0
   ```

3. Copy the unit file. In a release archive it is `lcdd.service` in the top directory.

   ```bash
   sudo install -m 0644 contrib/lcdd.service /etc/systemd/system/lcdd.service
   ```

4. Edit `/etc/systemd/system/lcdd.service` if your path differs from the one in the unit:

   - in `ExecStart=`, the device path,
   - in `After=` and `WantedBy=`, the device unit from step 2, with the `\x2d` sequences as printed,
   - the group and the subnet.

5. Check, enable and start:

   ```bash
   sudo systemd-analyze verify /etc/systemd/system/lcdd.service
   sudo systemctl daemon-reload
   sudo systemctl enable --now lcdd
   journalctl -u lcdd -f
   ```

6. Optional, the [automatic recovery](#automatic-recovery): copy the two units (in a release archive in the top directory) and enable the path unit. In `lcdd-recover.service` change the binary path if yours differs.

   ```bash
   sudo install -m 0644 contrib/lcdd-recover.path contrib/lcdd-recover.service /etc/systemd/system/
   sudo systemd-analyze verify /etc/systemd/system/lcdd-recover.path /etc/systemd/system/lcdd-recover.service
   sudo systemctl daemon-reload
   sudo systemctl enable --now lcdd-recover.path
   ```

After changing `WantedBy=` in an already enabled unit, run `sudo systemctl daemon-reload && sudo systemctl reenable lcdd`.

## Dependencies

- `rustix` (termios, fcntl, poll), `hyper` with `hyper-util` and `http-body-util` (HTTP/1.1 server), `tokio` (async runtime for HTTP), `image` (PNG and JPEG only), `serde`, `serde_json`
- test only: Python with Pillow (via `uv`); `mandoc` and `bash-completion` for the man page and completion checks
- MCP bridge: no additional crates

## License

MIT, see [LICENSE](LICENSE).

The protocol was analyzed from [turing-smart-screen-python](https://github.com/mathoudebine/turing-smart-screen-python) (GPL-3.0-or-later). No code was copied from it.
