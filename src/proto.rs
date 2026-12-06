//! Wire protocol of Turing Smart Screen rev. A / UsbMonitor 3.5" (encoding only).
//!
//! Every command starts with a 6-byte header: four 10-bit coordinates
//! (x, y, ex, ey) packed big-endian into 40 bits, followed by the command code.

/// Largest value representable in a 10-bit header coordinate.
pub const COORD_MAX: u16 = 1023;

/// Native panel size in portrait orientation.
pub const PANEL_WIDTH: u16 = 320;
pub const PANEL_HEIGHT: u16 = 480;

/// Answer of a UsbMonitor 3.5" to HELLO.
pub const HELLO_USBMONITOR_3_5: [u8; 6] = [0x01; 6];

mod cmd {
    pub const HELLO: u8 = 69;
    pub const RESET: u8 = 101;
    pub const SCREEN_OFF: u8 = 108;
    pub const SCREEN_ON: u8 = 109;
    pub const SET_BRIGHTNESS: u8 = 110;
    pub const SET_ORIENTATION: u8 = 121;
    pub const DISPLAY_BITMAP: u8 = 197;
}

/// All values of the protocol; the daemon uses only `constants::ORIENTATION`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Orientation {
    Portrait = 0,
    ReversePortrait = 1,
    Landscape = 2,
    ReverseLandscape = 3,
}

impl Orientation {
    /// Logical (width, height) of the display in this orientation.
    pub const fn size(self) -> (u16, u16) {
        match self {
            Orientation::Portrait | Orientation::ReversePortrait => (PANEL_WIDTH, PANEL_HEIGHT),
            Orientation::Landscape | Orientation::ReverseLandscape => (PANEL_HEIGHT, PANEL_WIDTH),
        }
    }
}

/// Rectangle in logical display coordinates: non-empty and fully inside the display it was
/// checked against. `Rect::new` is the only way to build one, so the encoders and the
/// framebuffer can rely on it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    x: u16,
    y: u16,
    w: u16,
    h: u16,
}

impl Rect {
    /// Returns `None` if the rectangle is empty or does not fit into `display` (width, height).
    pub fn new(x: u16, y: u16, w: u16, h: u16, display: (u16, u16)) -> Option<Rect> {
        // u32 arithmetic: the sums cannot overflow
        let fits_x = u32::from(x) + u32::from(w) <= u32::from(display.0);
        let fits_y = u32::from(y) + u32::from(h) <= u32::from(display.1);
        if w == 0 || h == 0 || !fits_x || !fits_y {
            return None;
        }
        Some(Rect { x, y, w, h })
    }

    pub const fn x(&self) -> u16 {
        self.x
    }

    pub const fn y(&self) -> u16 {
        self.y
    }

    pub const fn w(&self) -> u16 {
        self.w
    }

    pub const fn h(&self) -> u16 {
        self.h
    }

    pub const fn pixels(&self) -> usize {
        self.w as usize * self.h as usize
    }

    /// Size of the RGB565 payload that follows the DISPLAY_BITMAP header.
    #[cfg(test)]
    pub const fn payload_len(&self) -> usize {
        self.pixels() * 2
    }

    /// DISPLAY_BITMAP header; the end coordinates are inclusive. Cannot underflow:
    /// `w` and `h` are at least 1.
    pub fn bitmap_header(&self) -> [u8; 6] {
        header(cmd::DISPLAY_BITMAP, self.x, self.y, self.x + self.w - 1, self.y + self.h - 1)
    }
}

fn header(code: u8, x: u16, y: u16, ex: u16, ey: u16) -> [u8; 6] {
    debug_assert!(x <= COORD_MAX && y <= COORD_MAX && ex <= COORD_MAX && ey <= COORD_MAX);
    [
        (x >> 2) as u8,
        (((x & 3) << 6) | (y >> 4)) as u8,
        (((y & 15) << 4) | (ex >> 6)) as u8,
        (((ex & 63) << 2) | (ey >> 8)) as u8,
        (ey & 255) as u8,
        code,
    ]
}

pub fn hello() -> [u8; 6] {
    [cmd::HELLO; 6]
}

/// Restarts the device; it disconnects from USB and enumerates again.
pub fn reset() -> [u8; 6] {
    header(cmd::RESET, 0, 0, 0, 0)
}

pub fn screen_off() -> [u8; 6] {
    header(cmd::SCREEN_OFF, 0, 0, 0, 0)
}

pub fn screen_on() -> [u8; 6] {
    header(cmd::SCREEN_ON, 0, 0, 0, 0)
}

/// Brightness in percent (0..=100). The device uses 0 = brightest, 255 = darkest.
/// Integer form of Python's `int(255 - level / 100 * 255)`, without its float rounding
/// artifacts (Python gives 203 for level 20, this gives the exact 204).
pub fn brightness(level: u8) -> Option<[u8; 6]> {
    if level > 100 {
        return None;
    }
    let absolute = 255 * (100 - u16::from(level)) / 100;
    Some(header(cmd::SET_BRIGHTNESS, absolute, 0, 0, 0))
}

/// SET_ORIENTATION is a 16-byte command: header, orientation + 100,
/// logical width and height (big-endian), zero padding.
pub fn set_orientation(o: Orientation) -> [u8; 16] {
    let (w, h) = o.size();
    let mut buf = [0u8; 16];
    buf[..6].copy_from_slice(&header(cmd::SET_ORIENTATION, 0, 0, 0, 0));
    buf[6] = o as u8 + 100;
    buf[7..9].copy_from_slice(&w.to_be_bytes());
    buf[9..11].copy_from_slice(&h.to_be_bytes());
    buf
}

/// RGB888 -> RGB565 by truncation (same as the Python implementation).
pub const fn rgb565(r: u8, g: u8, b: u8) -> u16 {
    ((r as u16 >> 3) << 11) | ((g as u16 >> 2) << 5) | (b as u16 >> 3)
}

#[cfg(test)]
mod tests {
    use super::*;

    const P: (u16, u16) = Orientation::Portrait.size();

    #[test]
    fn full_screen_bitmap_header() {
        let r = Rect::new(0, 0, 320, 480, P).unwrap();
        assert_eq!(r.bitmap_header(), [0x00, 0x00, 0x04, 0xFD, 0xDF, 0xC5]);
        assert_eq!(r.payload_len(), 307_200);
    }

    #[test]
    fn header_packs_all_bits() {
        // all coordinates at the 10-bit maximum
        assert_eq!(header(0xAB, 1023, 1023, 1023, 1023), [0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xAB]);
        // single bits land in the expected places
        assert_eq!(header(0, 1, 0, 0, 0), [0x00, 0x40, 0, 0, 0, 0]);
        assert_eq!(header(0, 0, 1, 0, 0), [0, 0x00, 0x10, 0, 0, 0]);
        assert_eq!(header(0, 0, 0, 1, 0), [0, 0, 0, 0x04, 0, 0]);
        assert_eq!(header(0, 0, 0, 0, 1), [0, 0, 0, 0, 0x01, 0]);
    }

    #[test]
    fn simple_commands() {
        assert_eq!(hello(), [0x45; 6]);
        assert_eq!(screen_off(), [0, 0, 0, 0, 0, 0x6C]);
        assert_eq!(screen_on(), [0, 0, 0, 0, 0, 0x6D]);
        assert_eq!(reset(), [0, 0, 0, 0, 0, 0x65]);
    }

    #[test]
    fn brightness_values() {
        // 50 % -> absolute 127
        assert_eq!(brightness(50).unwrap(), [0x1F, 0xC0, 0, 0, 0, 0x6E]);
        // 100 % -> 0 (brightest), 0 % -> 255 (darkest)
        assert_eq!(brightness(100).unwrap(), [0, 0, 0, 0, 0, 0x6E]);
        assert_eq!(brightness(0).unwrap(), header(110, 255, 0, 0, 0));
        assert_eq!(brightness(101), None);
    }

    #[test]
    fn orientation_portrait() {
        assert_eq!(
            set_orientation(Orientation::Portrait),
            [0, 0, 0, 0, 0, 0x79, 0x64, 0x01, 0x40, 0x01, 0xE0, 0, 0, 0, 0, 0]
        );
    }

    #[test]
    fn orientation_landscape() {
        assert_eq!(
            set_orientation(Orientation::Landscape),
            [0, 0, 0, 0, 0, 0x79, 0x66, 0x01, 0xE0, 0x01, 0x40, 0, 0, 0, 0, 0]
        );
    }

    #[test]
    fn rect_validation() {
        assert!(Rect::new(0, 0, 0, 1, P).is_none());
        assert!(Rect::new(0, 0, 1, 0, P).is_none());
        assert!(Rect::new(319, 479, 1, 1, P).is_some());
        assert!(Rect::new(320, 0, 1, 1, P).is_none());
        assert!(Rect::new(0, 470, 10, 11, P).is_none());
        assert!(Rect::new(u16::MAX, u16::MAX, u16::MAX, u16::MAX, P).is_none());
    }

    #[test]
    fn rgb565_conversion() {
        assert_eq!(rgb565(255, 0, 0), 0xF800);
        assert_eq!(rgb565(0, 255, 0), 0x07E0);
        assert_eq!(rgb565(0, 0, 255), 0x001F);
        assert_eq!(rgb565(255, 255, 255), 0xFFFF);
        assert_eq!(rgb565(7, 3, 7), 0x0000);
    }
}
