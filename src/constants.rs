//! Fixed parameters of the daemon. The transfer constants come from measurements on a
//! UsbMonitor 3.5" (docs/DESIGN.md §10).

use std::time::Duration;

use crate::proto::Orientation;

/// Orientation used by the daemon. Throughput is the same in portrait and landscape
/// (246.9 vs 246.0 kB/s), so the panel's native orientation is used.
pub const ORIENTATION: Orientation = Orientation::Portrait;

/// Logical display size in `ORIENTATION`.
pub const DISPLAY: (u16, u16) = ORIENTATION.size();

/// Fixed cost of one DISPLAY_BITMAP command, in payload-byte equivalents, including
/// the 6-byte header. Measured with the split write (header in its own write()):
/// 1x1 px takes 0.118 ms, of which 0.033 ms is transfer -> 0.085 ms ~ 21 B, + 6 B header;
/// rounded up for margin.
pub const CMD_OVERHEAD_BYTES: usize = 32;

/// Bitmap payload is written in pieces of this size, after the header in its own write(),
/// as the Python implementation does. The device does not draw a header + payload written
/// in one write() (video of `lcdd bench`, docs/DESIGN.md §10.3).
pub const BITMAP_CHUNK: usize = DISPLAY.0 as usize * 8;

/// More rectangles than this in one flush are replaced by coarser ones.
pub const MAX_RECTS: usize = 64;

/// How long a `wait=1` request waits for its flush. A full frame takes ~1.25 s.
pub const WAIT_TIMEOUT: Duration = Duration::from_secs(5);

/// How often the worker checks the port for hang-up while idle, and retries opening it.
pub const POLL_INTERVAL: Duration = Duration::from_secs(1);

/// Splash screen for `--initial-power splash`: exactly DISPLAY in size, embedded at build
/// time so the daemon needs no file access. Source: assets/splash.svg.
pub const SPLASH_PNG: &[u8] = include_bytes!("../assets/splash.png");

/// Number of threads serving HTTP requests.
pub const HTTP_THREADS: usize = 4;
