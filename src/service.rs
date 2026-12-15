//! Service layer of the daemon: the display operations behind the REST API, independent
//! of HTTP. Also holds the types shared with the MCP bridge (`Error`, `Status`,
//! `DrawResult`) and the input helpers used by all front ends (`parse_rgb`, `sniff`).
//!
//! Operations that wait for the device are async: a waiting request holds no thread.
//! CPU-bound work (image decoding, PNG encoding) runs on the runtime's blocking threads.

use std::fmt;
use std::io::Cursor;
use std::panic;
use std::sync::Arc;
use std::time::Duration;

use image::{ImageFormat, ImageReader, Limits};
use serde::{Deserialize, Serialize};

use crate::constants::{DISPLAY, ORIENTATION, RESET_WAIT_TIMEOUT, WAIT_TIMEOUT};
use crate::proto::{Orientation, Rect, rgb565};
use crate::worker::{FlushReport, Power, Shared, State, Stats, WorkerStatus};

/// Upper bound for decoder allocations; a 320x480 RGBA image needs 600 KiB.
const MAX_DECODE_ALLOC: u64 = 16 * 1024 * 1024;

/// Error of a display operation, with the HTTP status it maps to.
#[derive(Debug, PartialEq)]
pub enum Error {
    /// Invalid parameters (HTTP 400).
    BadRequest(String),
    /// Not a PNG or JPEG (HTTP 415).
    UnsupportedMedia(String),
    /// Undecodable image or wrong dimensions (HTTP 422).
    Unprocessable(String),
    /// The change is stored but was not flushed within the timeout (HTTP 503).
    Timeout,
    /// The daemon cannot be reached or answered unexpectedly (MCP bridge only).
    Unavailable(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::BadRequest(m) | Error::UnsupportedMedia(m) | Error::Unprocessable(m) => f.write_str(m),
            Error::Timeout => f.write_str("stored, but not flushed to the device in time (disconnected or busy)"),
            Error::Unavailable(m) => write!(f, "daemon unavailable: {m}"),
        }
    }
}

impl std::error::Error for Error {}

/// Response of `GET /status` and of the power and brightness operations.
#[derive(Debug, Serialize, Deserialize)]
pub struct Status {
    pub connected: bool,
    pub sub_revision: Option<String>,
    pub width: u16,
    pub height: u16,
    pub orientation: String,
    pub power: Power,
    pub brightness: u8,
    pub stats: Stats,
    /// Progress of the serial worker. Defaults when missing, so a newer `lcdd-mcp` reads
    /// the status of an older daemon.
    #[serde(default)]
    pub worker: WorkerStatus,
}

/// Response of the drawing operations.
#[derive(Debug, Serialize, Deserialize)]
pub struct DrawResult {
    pub flushed: bool,
    /// Report of the flush that carried this change (only with `wait`).
    pub flush: Option<FlushReport>,
}

/// The display operations, on the state shared with the serial worker.
pub struct Service {
    shared: Arc<Shared>,
}

impl Service {
    /// Service on the state shared with the serial worker.
    pub fn new(shared: Arc<Shared>) -> Service {
        Service { shared }
    }

    /// Current state; does not wait for the device.
    pub fn status(&self) -> Status {
        let st = self.shared.lock();
        Status {
            connected: st.connected,
            sub_revision: st.sub_revision.map(str::to_owned),
            width: DISPLAY.0,
            height: DISPLAY.1,
            orientation: match ORIENTATION {
                Orientation::Portrait => "portrait",
                Orientation::ReversePortrait => "reverse-portrait",
                Orientation::Landscape => "landscape",
                Orientation::ReverseLandscape => "reverse-landscape",
            }
            .to_owned(),
            power: st.power,
            brightness: st.brightness,
            stats: st.stats.clone(),
            worker: self.shared.worker_status(),
        }
    }

    /// Switches the screen on or off; returns once the command has been sent to the device.
    pub async fn set_power(&self, on: bool) -> Result<Status, Error> {
        let generation = self.change(|st| st.power = if on { Power::On } else { Power::Off });
        self.wait_for(generation, WAIT_TIMEOUT).await?;
        Ok(self.status())
    }

    /// Sets the brightness (0..=100); returns once the command has been sent to the device.
    /// While the screen is off, the level is only stored and is sent after SCREEN_ON.
    pub async fn set_brightness(&self, level: u8) -> Result<Status, Error> {
        if level > 100 {
            return Err(Error::BadRequest(format!("brightness must be 0..100, got {level}")));
        }
        let generation = self.change(|st| st.brightness = level);
        self.wait_for(generation, WAIT_TIMEOUT).await?;
        Ok(self.status())
    }

    /// Draws a PNG or JPEG file of exactly `w` x `h` pixels at (`x`, `y`).
    pub async fn draw_image<D>(&self, x: u16, y: u16, w: u16, h: u16, data: D, wait: bool) -> Result<DrawResult, Error>
    where
        D: AsRef<[u8]> + Send + 'static,
    {
        let rect = check_rect(x, y, w, h)?;
        let rgba = blocking(move || decode(data.as_ref(), w, h)).await?;
        let generation = self.change(|st| {
            st.desired.blend_rgba(rect, &rgba);
            first_content(&mut st.power);
        });
        self.finish(generation, wait, WAIT_TIMEOUT).await
    }

    /// Fills the rectangle of `w` x `h` pixels at (`x`, `y`) with one color.
    pub async fn fill_rect(
        &self,
        x: u16,
        y: u16,
        w: u16,
        h: u16,
        rgb: (u8, u8, u8),
        wait: bool,
    ) -> Result<DrawResult, Error> {
        let rect = check_rect(x, y, w, h)?;
        let generation = self.change(|st| {
            st.desired.fill_rect(rect, rgb565(rgb.0, rgb.1, rgb.2));
            first_content(&mut st.power);
        });
        self.finish(generation, wait, WAIT_TIMEOUT).await
    }

    /// Sends the whole framebuffer to the device again.
    pub async fn refresh(&self, wait: bool) -> Result<DrawResult, Error> {
        let generation = self.change(|st| st.refresh = true);
        self.finish(generation, wait, WAIT_TIMEOUT).await
    }

    /// Restarts the device (RESET). It leaves USB and enumerates again; the worker reopens
    /// it, runs INIT and redraws the full frame with the current power and brightness.
    /// `wait` returns after that redraw, or with `Timeout` after `RESET_WAIT_TIMEOUT`.
    /// While the device is disconnected nothing is sent: the next connect re-initializes it.
    pub async fn reset(&self, wait: bool) -> Result<DrawResult, Error> {
        let generation = self.change(|st| st.reset = true);
        self.finish(generation, wait, RESET_WAIT_TIMEOUT).await
    }

    /// The desired framebuffer as PNG.
    pub async fn screenshot_png(&self) -> Vec<u8> {
        let rgb = self.shared.lock().desired.to_rgb8();
        blocking(move || encode_png(&rgb)).await
    }

    /// Applies `f` to the state as one change and wakes the worker. Returns the change's generation.
    fn change(&self, f: impl FnOnce(&mut State)) -> u64 {
        let mut st = self.shared.lock();
        f(&mut st);
        st.write_gen += 1;
        let generation = st.write_gen;
        drop(st);
        self.shared.notify_worker();
        generation
    }

    /// Result of a drawing operation: with `wait`, after the change `generation` has been
    /// flushed (at most `timeout`), otherwise at once.
    async fn finish(&self, generation: u64, wait: bool, timeout: Duration) -> Result<DrawResult, Error> {
        if !wait {
            return Ok(DrawResult { flushed: false, flush: None });
        }
        let report = self.wait_for(generation, timeout).await?;
        Ok(DrawResult { flushed: true, flush: Some(report) })
    }

    /// Waits up to `timeout` until the change `generation` has been handed to the device and
    /// returns the report of the flush that carried it.
    async fn wait_for(&self, generation: u64, timeout: Duration) -> Result<FlushReport, Error> {
        let mut flushes = self.shared.subscribe_flushes();
        let waited = tokio::time::timeout(timeout, flushes.wait_for(|log| log.generation() >= generation)).await;
        match waited {
            Ok(Ok(log)) => Ok(log.report_for(generation)),
            // the worker never drops its sender; treat it like a device that does not answer
            Ok(Err(_)) | Err(_) => Err(Error::Timeout),
        }
    }
}

/// Runs CPU-bound `f` on a blocking thread. A panic in `f` continues in the caller.
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    match tokio::task::spawn_blocking(f).await {
        Ok(v) => v,
        Err(e) => panic::resume_unwind(e.into_panic()),
    }
}

/// The first drawing request ends `Power::OffUntilImage`.
fn first_content(power: &mut Power) {
    if *power == Power::OffUntilImage {
        *power = Power::On;
    }
}

/// The rectangle, if it is not empty and lies on the display.
fn check_rect(x: u16, y: u16, w: u16, h: u16) -> Result<Rect, Error> {
    Rect::new(x, y, w, h, DISPLAY).ok_or_else(|| {
        Error::BadRequest(format!(
            "rectangle x={x} y={y} w={w} h={h} is empty or outside the {}x{} display",
            DISPLAY.0, DISPLAY.1
        ))
    })
}

/// Parses an `RRGGBB` hex color (no leading '#').
pub fn parse_rgb(v: &str) -> Option<(u8, u8, u8)> {
    if v.len() != 6 || !v.bytes().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let byte = |i: usize| u8::from_str_radix(&v[i..i + 2], 16).ok();
    Some((byte(0)?, byte(2)?, byte(4)?))
}

/// Detects PNG or JPEG from the file signature.
pub fn sniff(data: &[u8]) -> Option<ImageFormat> {
    if data.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some(ImageFormat::Png)
    } else if data.starts_with(&[0xFF, 0xD8, 0xFF]) {
        Some(ImageFormat::Jpeg)
    } else {
        None
    }
}

/// Decodes PNG/JPEG into RGBA8 and checks that it is exactly `w` x `h`.
pub fn decode(data: &[u8], w: u16, h: u16) -> Result<Vec<u8>, Error> {
    let format = sniff(data).ok_or_else(|| Error::UnsupportedMedia("body is neither PNG nor JPEG".into()))?;
    let mut reader = ImageReader::with_format(Cursor::new(data), format);
    let mut limits = Limits::default();
    // nothing larger than the display can be valid; refuse before allocating
    limits.max_image_width = Some(u32::from(DISPLAY.0));
    limits.max_image_height = Some(u32::from(DISPLAY.1));
    limits.max_alloc = Some(MAX_DECODE_ALLOC);
    reader.limits(limits);
    let img = reader.decode().map_err(|e| Error::Unprocessable(format!("cannot decode image: {e}")))?;
    if img.width() != u32::from(w) || img.height() != u32::from(h) {
        return Err(Error::Unprocessable(format!(
            "image is {}x{}, expected w x h = {w}x{h}",
            img.width(),
            img.height()
        )));
    }
    Ok(img.into_rgba8().into_raw())
}

/// Encodes a framebuffer-sized RGB8 buffer as PNG.
fn encode_png(rgb: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    // encoding an in-memory RGB8 buffer of the right size cannot fail
    image::ImageEncoder::write_image(
        image::codecs::png::PngEncoder::new(&mut out),
        rgb,
        u32::from(DISPLAY.0),
        u32::from(DISPLAY.1),
        image::ExtendedColorType::Rgb8,
    )
    .expect("PNG encoding of framebuffer");
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fb::Framebuffer;

    fn service() -> Service {
        let desired = Framebuffer::new(DISPLAY.0, DISPLAY.1, 0);
        Service::new(Arc::new(Shared::new(State::new(desired, Power::OffUntilImage, 50))))
    }

    fn png(w: u32, h: u32, rgba: [u8; 4]) -> Vec<u8> {
        let buf: Vec<u8> = rgba.repeat((w * h) as usize);
        let mut out = Vec::new();
        image::ImageEncoder::write_image(
            image::codecs::png::PngEncoder::new(&mut out),
            &buf,
            w,
            h,
            image::ExtendedColorType::Rgba8,
        )
        .unwrap();
        out
    }

    #[tokio::test]
    async fn draw_without_wait_updates_framebuffer_and_power() {
        let s = service();
        let r = s.draw_image(10, 10, 2, 2, png(2, 2, [255, 0, 0, 255]), false).await.unwrap();
        assert!(!r.flushed);
        let st = s.shared.lock();
        assert_eq!(st.desired.px[10 * 320 + 10], 0xF800);
        assert_eq!(st.write_gen, 1);
        assert_eq!(st.power, Power::On);
    }

    #[tokio::test]
    async fn rejects_bad_requests() {
        let s = service();
        let draw = |x, y, w, h, data: Vec<u8>| s.draw_image(x, y, w, h, data, false);
        assert!(matches!(draw(319, 0, 2, 1, png(2, 1, [0; 4])).await, Err(Error::BadRequest(_))));
        assert!(matches!(draw(0, 0, 0, 1, png(1, 1, [0; 4])).await, Err(Error::BadRequest(_))));
        assert!(matches!(draw(0, 0, 3, 3, png(2, 2, [0; 4])).await, Err(Error::Unprocessable(_))));
        assert!(matches!(draw(0, 0, 1, 1, b"GIF89a....".to_vec()).await, Err(Error::UnsupportedMedia(_))));
        assert!(matches!(draw(0, 0, 1, 1, b"\x89PNG\r\n\x1a\ngarbage".to_vec()).await, Err(Error::Unprocessable(_))));
        assert!(matches!(s.set_brightness(101).await, Err(Error::BadRequest(_))));
        // nothing was applied
        assert_eq!(s.shared.lock().write_gen, 0);
    }

    #[tokio::test]
    async fn oversized_image_is_refused_by_decoder_limits() {
        let s = service();
        let r = s.draw_image(0, 0, 320, 480, png(321, 1, [0; 4]), false).await;
        assert!(matches!(r, Err(Error::Unprocessable(_))));
    }

    #[tokio::test(start_paused = true)]
    async fn wait_times_out_without_worker() {
        let s = service();
        let t0 = tokio::time::Instant::now();
        assert_eq!(s.fill_rect(0, 0, 1, 1, (1, 2, 3), true).await.unwrap_err(), Error::Timeout);
        assert!(t0.elapsed() >= WAIT_TIMEOUT);
    }

    #[tokio::test(start_paused = true)]
    async fn wait_reports_the_flush_that_carried_the_change() {
        let s = Arc::new(service());
        let waiter = {
            let s = Arc::clone(&s);
            tokio::spawn(async move { s.fill_rect(0, 0, 1, 1, (1, 2, 3), true).await })
        };
        // let the request apply its change (generation 1), then play the worker
        while s.shared.lock().write_gen == 0 {
            tokio::task::yield_now().await;
        }
        s.shared.publish_flush(0, 1, FlushReport { rects: 7, bytes: 6, ms: 1 });
        s.shared.publish_flush(1, 2, FlushReport { rects: 9, bytes: 6, ms: 1 });
        let r = waiter.await.unwrap().unwrap();
        assert!(r.flushed);
        assert_eq!(r.flush.unwrap().rects, 7);
    }

    #[tokio::test]
    async fn screenshot_is_png() {
        let s = service();
        assert_eq!(sniff(&s.screenshot_png().await), Some(ImageFormat::Png));
    }

    #[test]
    fn splash_fits_the_display() {
        let rgba = decode(crate::constants::SPLASH_PNG, DISPLAY.0, DISPLAY.1).unwrap();
        assert_eq!(rgba.len(), usize::from(DISPLAY.0) * usize::from(DISPLAY.1) * 4);
    }
}
