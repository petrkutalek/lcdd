//! Wire protocol of Turing Smart Screen rev. A / UsbMonitor 3.5" (encoding only).
//!
//! Every command starts with a 6-byte header: four 10-bit coordinates
//! (x, y, ex, ey) packed big-endian into 40 bits, followed by the command code.

use crate::constants::USB_PACKET;

/// Largest value representable in a 10-bit header coordinate.
pub const COORD_MAX: u16 = 1023;

/// Length of the command header; most commands consist of the header alone.
pub const HEADER_LEN: usize = 6;

/// Length of SET_ORIENTATION and SET_MIRROR: the header followed by data and zero padding.
pub const LONG_COMMAND_LEN: usize = 16;

/// Lengths of a short USB packet at the end of a bitmap payload that the device does not
/// draw: one or two short commands, or one long command (docs/DESIGN.md §3.3 item 10).
/// The payload goes out as full 64-byte packets and one short packet of `len % 64` bytes.
pub const IGNORED_TAIL_LENS: [usize; 3] = [HEADER_LEN, 2 * HEADER_LEN, LONG_COMMAND_LEN];

/// Whether the device would leave out the end of a bitmap payload of `len` bytes.
pub fn ignored_tail(len: usize) -> bool {
    IGNORED_TAIL_LENS.contains(&(len % USB_PACKET))
}

/// Native panel size in portrait orientation.
pub const PANEL_WIDTH: u16 = 320;
pub const PANEL_HEIGHT: u16 = 480;

/// Answer of a UsbMonitor 3.5" to HELLO.
pub const HELLO_USBMONITOR_3_5: [u8; HEADER_LEN] = [0x01; HEADER_LEN];

/// Sub-revision named by a HELLO reply; `None` for an unknown or incomplete reply.
pub fn sub_revision(reply: &[u8]) -> Option<&'static str> {
    (reply == HELLO_USBMONITOR_3_5).then_some("USBMONITOR_3_5")
}

/// Command codes.
mod cmd {
    pub const HELLO: u8 = 69;
    pub const RESET: u8 = 101;
    pub const SCREEN_OFF: u8 = 108;
    pub const SCREEN_ON: u8 = 109;
    pub const SET_BRIGHTNESS: u8 = 110;
    pub const SET_ORIENTATION: u8 = 121;
    pub const SET_MIRROR: u8 = 122;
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
    pub fn bitmap_header(&self) -> [u8; HEADER_LEN] {
        header(cmd::DISPLAY_BITMAP, self.x, self.y, self.x + self.w - 1, self.y + self.h - 1)
    }
}

/// The 6-byte command header: four 10-bit coordinates, then the command code.
fn header(code: u8, x: u16, y: u16, ex: u16, ey: u16) -> [u8; HEADER_LEN] {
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

/// Asks the device to identify itself; it answers with 6 bytes (`HELLO_USBMONITOR_3_5`).
pub fn hello() -> [u8; HEADER_LEN] {
    [cmd::HELLO; HEADER_LEN]
}

/// Restarts the device; it disconnects from USB and enumerates again.
pub fn reset() -> [u8; HEADER_LEN] {
    header(cmd::RESET, 0, 0, 0, 0)
}

/// Switches the screen off; the panel keeps the pixels sent while it is off.
pub fn screen_off() -> [u8; HEADER_LEN] {
    header(cmd::SCREEN_OFF, 0, 0, 0, 0)
}

/// Switches the screen on.
pub fn screen_on() -> [u8; HEADER_LEN] {
    header(cmd::SCREEN_ON, 0, 0, 0, 0)
}

/// Brightness in percent (0..=100). The device uses 0 = brightest, 255 = darkest.
/// Integer form of Python's `int(255 - level / 100 * 255)`, without its float rounding
/// artifacts (Python gives 203 for level 20, this gives the exact 204).
pub fn brightness(level: u8) -> Option<[u8; HEADER_LEN]> {
    if level > 100 {
        return None;
    }
    let absolute = 255 * (100 - u16::from(level)) / 100;
    Some(header(cmd::SET_BRIGHTNESS, absolute, 0, 0, 0))
}

/// Sets the orientation: header, orientation + 100, logical width and height
/// (big-endian), zero padding.
pub fn set_orientation(o: Orientation) -> [u8; LONG_COMMAND_LEN] {
    let (w, h) = o.size();
    let mut buf = long_command(cmd::SET_ORIENTATION);
    buf[HEADER_LEN] = o as u8 + 100;
    buf[7..9].copy_from_slice(&w.to_be_bytes());
    buf[9..11].copy_from_slice(&h.to_be_bytes());
    buf
}

/// Sets mirror mode 0 (normal, not mirrored): header, mode, zero padding. The vendor's
/// Studio sends it at every start before the orientation, so a mode left by another
/// host program does not persist into lcdd.
pub fn set_mirror_normal() -> [u8; LONG_COMMAND_LEN] {
    long_command(cmd::SET_MIRROR)
}

/// A 16-byte command: the header with zero coordinates, data from byte 6 on.
fn long_command(code: u8) -> [u8; LONG_COMMAND_LEN] {
    let mut buf = [0u8; LONG_COMMAND_LEN];
    buf[..HEADER_LEN].copy_from_slice(&header(code, 0, 0, 0, 0));
    buf
}

/// Command codes of the rev. A firmware: the ones lcdd sends and the others the Python
/// implementation defines (CLEAR, TO_BLACK, DISPLAY_PIXELS and two unnamed ones). When the
/// firmware loses bytes, it parses the following pixel data as 6-byte commands (issue #9),
/// so no pixel byte sent may have one of these values.
pub const COMMAND_CODES: [u8; 13] = [40, 41, 69, 101, 102, 103, 108, 109, 110, 121, 122, 195, 197];

/// Whether `b` is one of `COMMAND_CODES`.
const fn is_command_code(b: u8) -> bool {
    let mut i = 0;
    while i < COMMAND_CODES.len() {
        if COMMAND_CODES[i] == b {
            return true;
        }
        i += 1;
    }
    false
}

/// High byte of an RGB565 pixel (`rrrrrggg`) as sent: a command code becomes the value
/// with red one step lower, or one step higher where that is not safe. Green is unchanged.
const fn safe_high(b: u8) -> u8 {
    if !is_command_code(b) {
        b
    } else if b >= 8 && !is_command_code(b - 8) {
        b - 8
    } else if b <= 0xF7 && !is_command_code(b + 8) {
        b + 8
    } else {
        panic!("no safe high byte")
    }
}

/// Low byte of an RGB565 pixel (`gggbbbbb`) as sent: a command code becomes the nearest
/// value with blue at most two steps away (lower first). Green is unchanged.
const fn safe_low(b: u8) -> u8 {
    if !is_command_code(b) {
        return b;
    }
    let blue = (b & 0x1F) as i16;
    let deltas = [-1i16, 1, -2, 2];
    let mut k = 0;
    while k < deltas.len() {
        let nb = blue + deltas[k];
        if nb >= 0 && nb <= 31 {
            let c = (b & 0xE0) | nb as u8;
            if !is_command_code(c) {
                return c;
            }
        }
        k += 1;
    }
    panic!("no safe low byte")
}

/// `safe_high` of every byte value, computed at compile time.
const SAFE_HIGH: [u8; 256] = {
    let mut t = [0u8; 256];
    let mut i = 0;
    while i < 256 {
        t[i] = safe_high(i as u8);
        i += 1;
    }
    t
};

/// `safe_low` of every byte value, computed at compile time.
const SAFE_LOW: [u8; 256] = {
    let mut t = [0u8; 256];
    let mut i = 0;
    while i < 256 {
        t[i] = safe_low(i as u8);
        i += 1;
    }
    t
};

/// The two bytes sent for an RGB565 pixel (little-endian). Neither is a command code; the
/// color differs from `p` by at most one step of red and two steps of blue, and only for
/// pixels whose bytes are command codes.
pub const fn wire_pixel(p: u16) -> [u8; 2] {
    let [lo, hi] = p.to_le_bytes();
    [SAFE_LOW[lo as usize], SAFE_HIGH[hi as usize]]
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
    fn mirror_normal() {
        // example "Mirror normal" of the vendor's serial-protocol.md
        assert_eq!(set_mirror_normal(), [0, 0, 0, 0, 0, 0x7A, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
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
    fn wire_pixels_carry_no_command_code() {
        for p in 0..=u16::MAX {
            let w = wire_pixel(p);
            assert!(!is_command_code(w[0]) && !is_command_code(w[1]), "{p:04x}");
            let q = u16::from_le_bytes(w);
            let (r, g, b) = (p >> 11, (p >> 5) & 0x3F, p & 0x1F);
            let (qr, qg, qb) = (q >> 11, (q >> 5) & 0x3F, q & 0x1F);
            assert_eq!(g, qg, "{p:04x}: green changed");
            assert!(r.abs_diff(qr) <= 1 && b.abs_diff(qb) <= 2, "{p:04x} -> {q:04x}");
            let safe = !is_command_code(p as u8) && !is_command_code((p >> 8) as u8);
            assert_eq!(safe, p == q, "{p:04x}: only pixels with a command-code byte change");
        }
        // examples from issue #9: 0x776E and 0x106E carried SET_BRIGHTNESS
        assert_eq!(wire_pixel(0x776E), [0x6F, 0x77]);
        assert_eq!(wire_pixel(0x106E), [0x6F, 0x10]);
        assert_eq!(wire_pixel(0x6C09), [0x09, 0x64]);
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
