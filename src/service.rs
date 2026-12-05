//! Service layer of the daemon: the display operations behind the REST API, independent
//! of HTTP. Also holds the types shared with the MCP bridge (`Error`, `Status`,
//! `DrawResult`) and the input helpers used by all front ends (`parse_rgb`, `sniff`).

use std::io::Cursor;
use std::sync::Arc;
use std::time::Instant;

use image::{ImageFormat, ImageReader, Limits};
use serde::{Deserialize, Serialize};

use crate::constants::{DISPLAY, ORIENTATION, WAIT_TIMEOUT};
use crate::proto::{Orientation, Rect, rgb565};
use crate::worker::{FlushReport, Power, Shared, State, Stats};

/// Upper bound for decoder allocations; a 320x480 RGBA image needs 600 KiB.
const MAX_DECODE_ALLOC: u64 = 16 * 1024 * 1024;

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

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::BadRequest(m) | Error::UnsupportedMedia(m) | Error::Unprocessable(m) => f.write_str(m),
            Error::Timeout => f.write_str("stored, but not flushed to the device in time (disconnected or busy)"),
            Error::Unavailable(m) => write!(f, "daemon unavailable: {m}"),
        }
    }
}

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
}

#[derive(Debug, Serialize, Deserialize)]
pub struct DrawResult {
    pub flushed: bool,
    /// Report of the flush that carried this change (only with `wait`).
    pub flush: Option<FlushReport>,
}

pub struct Service {
    shared: Arc<Shared>,
}

impl Service {
    pub fn new(shared: Arc<Shared>) -> Service {
        Service { shared }
    }

    pub fn status(&self) -> Status {
        let st = self.shared.lock();
        Status {
            connected: st.connected,
            sub_revision: st.sub_revision.map(str::to_string),
            width: DISPLAY.0,
            height: DISPLAY.1,
            orientation: match ORIENTATION {
                Orientation::Portrait => "portrait",
                Orientation::ReversePortrait => "reverse-portrait",
                Orientation::Landscape => "landscape",
                Orientation::ReverseLandscape => "reverse-landscape",
            }
            .to_string(),
            power: st.power,
            brightness: st.brightness,
            stats: st.stats.clone(),
        }
    }

    /// Waits until the command has been sent to the device.
    pub fn set_power(&self, on: bool) -> Result<Status, Error> {
        let generation = self.change(|st| st.power = if on { Power::On } else { Power::Off });
        self.wait_for(generation)?;
        Ok(self.status())
    }

    /// Waits until the command has been sent to the device.
    pub fn set_brightness(&self, level: u8) -> Result<Status, Error> {
        if level > 100 {
            return Err(Error::BadRequest(format!("brightness must be 0..100, got {level}")));
        }
        let generation = self.change(|st| st.brightness = level);
        self.wait_for(generation)?;
        Ok(self.status())
    }

    pub fn draw_image(&self, x: u16, y: u16, w: u16, h: u16, data: &[u8], wait: bool) -> Result<DrawResult, Error> {
        let rect = check_rect(x, y, w, h)?;
        let rgba = decode(data, w, h)?;
        let generation = self.change(|st| {
            st.desired.blend_rgba(rect, &rgba);
            first_content(&mut st.power);
        });
        self.finish(generation, wait)
    }

    pub fn fill_rect(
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
        self.finish(generation, wait)
    }

    /// Resend the whole framebuffer.
    pub fn refresh(&self, wait: bool) -> Result<DrawResult, Error> {
        let generation = self.change(|st| st.refresh = true);
        self.finish(generation, wait)
    }

    /// The desired framebuffer as PNG.
    pub fn screenshot_png(&self) -> Vec<u8> {
        let rgb = self.shared.lock().desired.to_rgb8();
        let mut out = Vec::new();
        let encoder = image::codecs::png::PngEncoder::new(&mut out);
        // encoding an in-memory RGB8 buffer of the right size cannot fail
        image::ImageEncoder::write_image(
            encoder,
            &rgb,
            u32::from(DISPLAY.0),
            u32::from(DISPLAY.1),
            image::ExtendedColorType::Rgb8,
        )
        .expect("PNG encoding of framebuffer");
        out
    }

    /// Applies `f` to the state as one change and wakes the worker. Returns the change's generation.
    fn change(&self, f: impl FnOnce(&mut State)) -> u64 {
        let mut st = self.shared.lock();
        f(&mut st);
        st.write_gen += 1;
        let generation = st.write_gen;
        drop(st);
        self.shared.cv.notify_all();
        generation
    }

    fn finish(&self, generation: u64, wait: bool) -> Result<DrawResult, Error> {
        if !wait {
            return Ok(DrawResult { flushed: false, flush: None });
        }
        let report = self.wait_for(generation)?;
        Ok(DrawResult { flushed: true, flush: Some(report) })
    }

    fn wait_for(&self, generation: u64) -> Result<FlushReport, Error> {
        let deadline = Instant::now() + WAIT_TIMEOUT;
        let mut st = self.shared.lock();
        while st.flushed_gen < generation {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(Error::Timeout);
            }
            st = self.shared.cv.wait_timeout(st, left).unwrap_or_else(|e| e.into_inner()).0;
        }
        Ok(st.stats.last_flush)
    }
}

fn first_content(power: &mut Power) {
    if *power == Power::OffUntilImage {
        *power = Power::On;
    }
}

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
fn decode(data: &[u8], w: u16, h: u16) -> Result<Vec<u8>, Error> {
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

    #[test]
    fn draw_without_wait_updates_framebuffer_and_power() {
        let s = service();
        let r = s.draw_image(10, 10, 2, 2, &png(2, 2, [255, 0, 0, 255]), false).unwrap();
        assert!(!r.flushed);
        let st = s.shared.lock();
        assert_eq!(st.desired.px[10 * 320 + 10], 0xF800);
        assert_eq!(st.write_gen, 1);
        assert_eq!(st.power, Power::On);
    }

    #[test]
    fn rejects_bad_requests() {
        let s = service();
        assert!(matches!(s.draw_image(319, 0, 2, 1, &png(2, 1, [0; 4]), false), Err(Error::BadRequest(_))));
        assert!(matches!(s.draw_image(0, 0, 0, 1, &png(1, 1, [0; 4]), false), Err(Error::BadRequest(_))));
        assert!(matches!(s.draw_image(0, 0, 3, 3, &png(2, 2, [0; 4]), false), Err(Error::Unprocessable(_))));
        assert!(matches!(s.draw_image(0, 0, 1, 1, b"GIF89a....", false), Err(Error::UnsupportedMedia(_))));
        assert!(matches!(s.draw_image(0, 0, 1, 1, b"\x89PNG\r\n\x1a\ngarbage", false), Err(Error::Unprocessable(_))));
        assert!(matches!(s.set_brightness(101), Err(Error::BadRequest(_))));
        // nothing was applied
        assert_eq!(s.shared.lock().write_gen, 0);
    }

    #[test]
    fn oversized_image_is_refused_by_decoder_limits() {
        let s = service();
        let r = s.draw_image(0, 0, 320, 480, &png(321, 1, [0; 4]), false);
        assert!(matches!(r, Err(Error::Unprocessable(_))));
    }

    #[test]
    fn wait_times_out_without_worker() {
        let s = service();
        let t0 = Instant::now();
        assert_eq!(s.fill_rect(0, 0, 1, 1, (1, 2, 3), true).unwrap_err(), Error::Timeout);
        assert!(t0.elapsed() >= WAIT_TIMEOUT);
    }

    #[test]
    fn screenshot_is_png() {
        let s = service();
        assert_eq!(sniff(&s.screenshot_png()), Some(ImageFormat::Png));
    }

    #[test]
    fn splash_fits_the_display() {
        let s = service();
        assert!(s.draw_image(0, 0, DISPLAY.0, DISPLAY.1, crate::constants::SPLASH_PNG, false).is_ok());
    }
}
