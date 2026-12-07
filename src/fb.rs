//! RGB565 framebuffer with alpha compositing.

use crate::proto::{Rect, rgb565};

/// RGB565 pixels of a `width` x `height` display, row-major.
#[derive(Clone, PartialEq, Eq, Debug)]
pub struct Framebuffer {
    pub width: u16,
    pub height: u16,
    pub px: Vec<u16>,
}

impl Framebuffer {
    /// A framebuffer filled with `color`.
    pub fn new(width: u16, height: u16, color: u16) -> Framebuffer {
        Framebuffer { width, height, px: vec![color; usize::from(width) * usize::from(height)] }
    }

    /// Panics if `r` is not inside this framebuffer. A `Rect` is checked against a display
    /// size when it is built; this catches one used with a framebuffer of another size.
    fn check(&self, r: Rect) {
        let inside = u32::from(r.x()) + u32::from(r.w()) <= u32::from(self.width)
            && u32::from(r.y()) + u32::from(r.h()) <= u32::from(self.height);
        assert!(inside, "{r:?} is outside the {}x{} framebuffer", self.width, self.height);
    }

    /// Indices of the first pixel of each row of `r`. The iterator does not borrow the
    /// framebuffer, so the pixels can be modified while iterating.
    fn rows(&self, r: Rect) -> impl Iterator<Item = usize> + use<> {
        self.check(r);
        let (width, x) = (usize::from(self.width), usize::from(r.x()));
        (usize::from(r.y())..usize::from(r.y()) + usize::from(r.h())).map(move |y| y * width + x)
    }

    /// Sets every pixel of `r` to `color`.
    pub fn fill_rect(&mut self, r: Rect, color: u16) {
        let w = usize::from(r.w());
        for start in self.rows(r) {
            self.px[start..start + w].fill(color);
        }
    }

    /// Composites straight-alpha RGBA8 pixels (`r.w * r.h * 4` bytes, row-major) onto the rectangle.
    pub fn blend_rgba(&mut self, r: Rect, rgba: &[u8]) {
        assert_eq!(rgba.len(), r.pixels() * 4, "RGBA buffer does not match rectangle");
        let w = usize::from(r.w());
        for (start, src) in self.rows(r).zip(rgba.chunks_exact(w * 4)) {
            let (pixels, _) = src.as_chunks::<4>();
            for (dst, &[r, g, b, a]) in self.px[start..start + w].iter_mut().zip(pixels) {
                *dst = blend(*dst, r, g, b, a);
            }
        }
    }

    /// Copies the pixels of `r` row by row.
    pub fn read_rect(&self, r: Rect) -> Vec<u16> {
        let w = usize::from(r.w());
        let mut out = Vec::with_capacity(r.pixels());
        for start in self.rows(r) {
            out.extend_from_slice(&self.px[start..start + w]);
        }
        out
    }

    /// Writes `pixels` (row-major, `r.w * r.h`) into `r`.
    pub fn write_rect(&mut self, r: Rect, pixels: &[u16]) {
        assert_eq!(pixels.len(), r.pixels(), "pixel buffer does not match rectangle");
        let w = usize::from(r.w());
        for (start, src) in self.rows(r).zip(pixels.chunks_exact(w)) {
            self.px[start..start + w].copy_from_slice(src);
        }
    }

    /// RGB888 copy of the whole buffer (for PNG export).
    pub fn to_rgb8(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.px.len() * 3);
        for &p in &self.px {
            let (r, g, b) = expand(p);
            out.extend_from_slice(&[r, g, b]);
        }
        out
    }
}

/// RGB565 -> RGB888 with bit replication (0x1F -> 0xFF).
pub const fn expand(p: u16) -> (u8, u8, u8) {
    let r = ((p >> 11) & 0x1F) as u8;
    let g = ((p >> 5) & 0x3F) as u8;
    let b = (p & 0x1F) as u8;
    ((r << 3) | (r >> 2), (g << 2) | (g >> 4), (b << 3) | (b >> 2))
}

/// `dst` with the straight-alpha color (`r`, `g`, `b`, `a`) composited over it.
fn blend(dst: u16, r: u8, g: u8, b: u8, a: u8) -> u16 {
    match a {
        255 => rgb565(r, g, b),
        0 => dst,
        _ => {
            let (dr, dg, db) = expand(dst);
            let mix = |s: u8, d: u8| -> u8 {
                let a = u16::from(a);
                // rounded (s*a + d*(255-a)) / 255
                ((u16::from(s) * a + u16::from(d) * (255 - a) + 127) / 255) as u8
            };
            rgb565(mix(r, dr), mix(g, dg), mix(b, db))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const D: (u16, u16) = (4, 3);

    fn rect(x: u16, y: u16, w: u16, h: u16) -> Rect {
        Rect::new(x, y, w, h, D).unwrap()
    }

    #[test]
    fn expand_extremes() {
        assert_eq!(expand(0xFFFF), (255, 255, 255));
        assert_eq!(expand(0x0000), (0, 0, 0));
        assert_eq!(expand(0xF800), (255, 0, 0));
    }

    #[test]
    fn fill_and_read() {
        let mut fb = Framebuffer::new(4, 3, 0);
        fb.fill_rect(rect(1, 1, 2, 2), 7);
        assert_eq!(fb.px, vec![0, 0, 0, 0, 0, 7, 7, 0, 0, 7, 7, 0]);
        assert_eq!(fb.read_rect(rect(1, 0, 2, 2)), vec![0, 0, 7, 7]);
    }

    #[test]
    fn write_rect_roundtrip() {
        let mut fb = Framebuffer::new(4, 3, 0);
        fb.write_rect(rect(2, 1, 2, 2), &[1, 2, 3, 4]);
        assert_eq!(fb.read_rect(rect(2, 1, 2, 2)), vec![1, 2, 3, 4]);
        assert_eq!(fb.px[0..6], [0, 0, 0, 0, 0, 0]);
    }

    #[test]
    #[should_panic(expected = "outside the 4x3 framebuffer")]
    fn rect_of_a_larger_display_is_refused() {
        let mut fb = Framebuffer::new(4, 3, 0);
        fb.fill_rect(Rect::new(2, 0, 3, 1, (320, 480)).unwrap(), 1);
    }

    #[test]
    fn blend_alpha() {
        let mut fb = Framebuffer::new(4, 3, rgb565(0, 0, 0));
        // opaque, transparent, half
        fb.blend_rgba(rect(0, 0, 3, 1), &[255, 255, 255, 255, 255, 0, 0, 0, 255, 255, 255, 128]);
        assert_eq!(fb.px[0], 0xFFFF);
        assert_eq!(fb.px[1], 0);
        assert_eq!(expand(fb.px[2]), expand(rgb565(128, 128, 128)));
    }
}
