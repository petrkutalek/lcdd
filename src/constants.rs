//! Fixed parameters of the daemon. The transfer constants come from measurements on a
//! UsbMonitor 3.5" (docs/DESIGN.md §10).

use std::time::Duration;

use crate::proto::Orientation;

/// Orientation used by the daemon. Throughput is the same in portrait and landscape
/// (246.9 vs 246.0 kB/s), so the panel's native orientation is used.
pub const ORIENTATION: Orientation = Orientation::Portrait;

/// Logical display size in `ORIENTATION`.
pub const DISPLAY: (u16, u16) = ORIENTATION.size();

/// Pause after opening the port, before the first command (TURZX Studio waits 100 ms).
pub const OPEN_DELAY: Duration = Duration::from_millis(100);

/// Pause after every batch sent to the device, once the driver has handed it over: after
/// each command, after a bitmap header and after its payload (TURZX Studio waits 10 ms
/// around each bitmap; docs/DESIGN.md §3.4).
pub const SEND_GAP: Duration = Duration::from_millis(10);

/// Measured throughput of bitmap payload in bytes per second (docs/DESIGN.md §10.2).
const THROUGHPUT_BPS: u128 = 246_900;

/// Fixed cost of one DISPLAY_BITMAP command, in payload-byte equivalents, including
/// the 6-byte header. Measured with the split write (header in its own write()):
/// 1x1 px takes 0.118 ms, of which 0.033 ms is transfer -> 0.085 ms ~ 21 B, + 6 B header,
/// rounded up to 32 B; plus the two `SEND_GAP` pauses of a bitmap (header, payload)
/// at the measured throughput: 2 x 10 ms x 246.9 kB/s = 4938 B.
pub const CMD_OVERHEAD_BYTES: usize = 32 + (2 * SEND_GAP.as_micros() * THROUGHPUT_BPS / 1_000_000) as usize;

const _: () = assert!(CMD_OVERHEAD_BYTES == 4970);

/// Bitmap payload is written in pieces of this size, after the header in its own write(),
/// as the Python implementation does. The device does not draw a header + payload written
/// in one write() (video of `lcdd bench`, docs/DESIGN.md §10.3).
///
/// Must be a multiple of `USB_PACKET`: cdc-acm turns every write() into whole packets
/// plus at most one short packet at its end, and the firmware is reported to process
/// pixel data per packet (docs/DESIGN.md §3.3).
pub const BITMAP_CHUNK: usize = DISPLAY.0 as usize * 8;

/// Size of a full-speed USB bulk packet, the unit in which the firmware is reported to
/// process pixel data.
pub const USB_PACKET: usize = 64;

const _: () = assert!(BITMAP_CHUNK.is_multiple_of(USB_PACKET), "BITMAP_CHUNK must be whole USB packets");

/// More rectangles than this in one flush are replaced by coarser ones.
pub const MAX_RECTS: usize = 64;

/// How long a `wait=1` request waits for its flush. A full frame takes ~1.25 s.
pub const WAIT_TIMEOUT: Duration = Duration::from_secs(5);

/// How long the daemon waits for the serial worker when it stops: a flush in progress
/// is completed (a full frame ~1.25 s; with `MAX_RECTS` rectangles up to ~1.3 s more for
/// the `SEND_GAP` pauses), then SCREEN_OFF is sent.
pub const STOP_TIMEOUT: Duration = Duration::from_secs(5);

/// How long a `wait=1` reset waits: the device leaves USB, enumerates again, the daemon
/// reopens it (retrying every `POLL_INTERVAL`) and redraws the full frame (~1.25 s).
pub const RESET_WAIT_TIMEOUT: Duration = Duration::from_secs(15);

/// After RESET the worker waits up to this long for the device to leave USB (hang-up)
/// before it closes the port. The Python implementation waits 5 s before reopening.
pub const RESET_HANGUP_TIMEOUT: Duration = Duration::from_secs(5);

/// How often the worker checks the port for hang-up while idle, and retries opening it.
pub const POLL_INTERVAL: Duration = Duration::from_secs(1);

/// Splash screen for `--initial-power splash`: exactly DISPLAY in size, embedded at build
/// time so the daemon needs no file access. Source: assets/splash.svg.
pub const SPLASH_PNG: &[u8] = include_bytes!("../assets/splash.png");

/// Number of recent flushes remembered for reporting to `wait=1` requests. A request finds
/// the flush that carried its change here, even if later flushes finished before it woke up.
pub const FLUSH_HISTORY: usize = 16;

/// Largest accepted image body. The largest valid 320x480 image without metadata is a
/// 16-bit RGBA PNG with stored (uncompressed) data: 1 229 443 bytes; the rest is room
/// for metadata (docs/DESIGN.md §6.3).
pub const MAX_IMAGE_BODY: usize = 2 * 1024 * 1024;

/// Largest accepted JSON body; the largest valid one (`/fill`) is below 100 bytes.
pub const MAX_JSON_BODY: usize = 4 * 1024;

/// How long the whole request body may take to arrive.
pub const BODY_READ_TIMEOUT: Duration = Duration::from_secs(30);

/// Largest request head (request line and headers); larger heads get 431.
pub const MAX_HEADER_BYTES: usize = 16 * 1024;

/// A request head must arrive completely within this time. The same limit closes an idle
/// keep-alive connection: it applies from the end of the previous response.
pub const HEADER_READ_TIMEOUT: Duration = Duration::from_secs(10);

/// Most simultaneously open HTTP connections; further connections are closed at once.
/// With `MAX_IMAGE_BODY` this bounds the memory held by request bodies to 64 MiB.
pub const MAX_CONNECTIONS: usize = 32;

/// Threads of the async runtime that serve HTTP connections.
pub const HTTP_WORKER_THREADS: usize = 2;

/// How long stopping the HTTP server waits for blocking work in progress (image decoding,
/// PNG encoding) before it goes on without it.
pub const HTTP_STOP_TIMEOUT: Duration = Duration::from_secs(1);

/// Threads for blocking work of HTTP requests (image decoding, PNG encoding).
pub const HTTP_BLOCKING_THREADS: usize = 4;
