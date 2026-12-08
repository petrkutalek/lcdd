//! Changed pixels -> list of rectangles to send.
//!
//! Cost model: sending a rectangle costs `c + 2*w*h` bytes, where `c` is the fixed
//! per-command overhead (see `constants::CMD_OVERHEAD_BYTES`).
//!   1. row spans: first/last changed pixel of every row
//!   2. bands: consecutive changed rows
//!   3. split each band at unchanged column gaps wider than c / (2*band_height),
//!      then trim each piece to the rows that really changed
//!   4. greedy merge of pairs whose bounding box is not more expensive than both
//!   5. more than `max_rects` -> one rectangle per band -> one bounding box

use crate::fb::Framebuffer;
use crate::proto::{Rect, ignored_tail};

/// Inclusive pixel box.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Box2 {
    x0: usize,
    y0: usize,
    x1: usize,
    y1: usize,
}

impl Box2 {
    fn area(&self) -> usize {
        (self.x1 - self.x0 + 1) * (self.y1 - self.y0 + 1)
    }

    fn union(&self, o: &Box2) -> Box2 {
        Box2 { x0: self.x0.min(o.x0), y0: self.y0.min(o.y0), x1: self.x1.max(o.x1), y1: self.y1.max(o.y1) }
    }

    /// Boxes come from coordinates inside `fb`, so they always form a valid rectangle.
    fn to_rect(self, fb: &Framebuffer) -> Rect {
        let to_u16 = |v: usize| u16::try_from(v).expect("framebuffer coordinates fit in u16");
        Rect::new(
            to_u16(self.x0),
            to_u16(self.y0),
            to_u16(self.x1 - self.x0 + 1),
            to_u16(self.y1 - self.y0 + 1),
            (fb.width, fb.height),
        )
        .expect("diff rectangle inside the framebuffer")
    }
}

/// `r`, or the smallest rectangle around it whose payload the device draws completely.
/// The device leaves out a last USB packet of 6, 12 or 16 bytes (`proto::IGNORED_TAIL_LENS`,
/// docs/DESIGN.md §3.3 item 10), i.e. the end of a rectangle whose pixel count modulo 32
/// is 3, 6 or 8. Such a rectangle grows by up to two columns or rows, to the right and
/// down where it fits, otherwise to the left and up. The extra pixels are sent with their
/// desired values, which the panel shows or will show anyway.
pub fn drawable(r: Rect, display: (u16, u16)) -> Rect {
    if !ignored_tail(r.pixels() * 2) {
        return r;
    }
    let mut best: Option<Rect> = None;
    for dh in 0..=2u16 {
        for dw in 0..=2u16 {
            let (w, h) = (r.w() + dw, r.h() + dh);
            if w > display.0 || h > display.1 || ignored_tail(usize::from(w) * usize::from(h) * 2) {
                continue;
            }
            let x = r.x().min(display.0 - w);
            let y = r.y().min(display.1 - h);
            let candidate = Rect::new(x, y, w, h, display).expect("candidate fits the display");
            if best.is_none_or(|b| candidate.pixels() < b.pixels()) {
                best = Some(candidate);
            }
        }
    }
    // on the 320x480 display every size has a candidate (checked for all sizes); a smaller
    // display might not, and the rectangle is kept then
    best.unwrap_or(r)
}

/// Rectangles covering every pixel where `desired` and `panel` differ.
/// `panel = None` means the panel content is unknown: the whole screen is returned.
pub fn diff(desired: &Framebuffer, panel: Option<&Framebuffer>, c: usize, max_rects: usize) -> Vec<Rect> {
    let (w, h) = (usize::from(desired.width), usize::from(desired.height));
    let Some(panel) = panel else {
        let all = Box2 { x0: 0, y0: 0, x1: w - 1, y1: h - 1 };
        return vec![all.to_rect(desired)];
    };
    assert_eq!(desired.px.len(), panel.px.len(), "framebuffer sizes differ");
    let changed = |x: usize, y: usize| desired.px[y * w + x] != panel.px[y * w + x];

    // 1. row spans
    let spans: Vec<Option<(usize, usize)>> = (0..h)
        .map(|y| {
            let row_d = &desired.px[y * w..(y + 1) * w];
            let row_p = &panel.px[y * w..(y + 1) * w];
            let first = row_d.iter().zip(row_p).position(|(a, b)| a != b)?;
            let last = w - 1 - row_d.iter().rev().zip(row_p.iter().rev()).position(|(a, b)| a != b)?;
            Some((first, last))
        })
        .collect();

    // 2. bands
    let mut bands: Vec<Box2> = Vec::new();
    for (y, span) in spans.iter().enumerate() {
        match (span, bands.last_mut()) {
            (Some((x0, x1)), Some(b)) if b.y1 + 1 == y => {
                b.x0 = b.x0.min(*x0);
                b.x1 = b.x1.max(*x1);
                b.y1 = y;
            }
            (Some((x0, x1)), _) => bands.push(Box2 { x0: *x0, y0: y, x1: *x1, y1: y }),
            (None, _) => {}
        }
    }
    if bands.is_empty() {
        return Vec::new();
    }

    // 3. column-gap split inside each band
    let mut rects: Vec<Box2> = Vec::new();
    for b in &bands {
        let band_h = b.y1 - b.y0 + 1;
        // a gap of g columns costs 2*g*band_h bytes if included, `c` if split
        let max_gap = c / (2 * band_h);
        let col_changed: Vec<bool> = (b.x0..=b.x1).map(|x| (b.y0..=b.y1).any(|y| changed(x, y))).collect();

        let mut seg_start: Option<usize> = None;
        let mut last_changed = 0;
        let mut segments: Vec<(usize, usize)> = Vec::new();
        for (i, &ch) in col_changed.iter().enumerate() {
            if !ch {
                continue;
            }
            match seg_start {
                Some(_) if i - last_changed - 1 <= max_gap => {}
                Some(s) => {
                    segments.push((s, last_changed));
                    seg_start = Some(i);
                }
                None => seg_start = Some(i),
            }
            last_changed = i;
        }
        if let Some(s) = seg_start {
            segments.push((s, last_changed));
        }

        for (s, e) in segments {
            let (x0, x1) = (b.x0 + s, b.x0 + e);
            let row_has = |y: usize| (x0..=x1).any(|x| changed(x, y));
            // segments contain at least one changed pixel, so both searches succeed
            let y0 = (b.y0..=b.y1).find(|&y| row_has(y)).expect("segment has a change");
            let y1 = (b.y0..=b.y1).rev().find(|&y| row_has(y)).expect("segment has a change");
            rects.push(Box2 { x0, y0, x1, y1 });
        }
    }

    // 4. greedy merge (bounded work: skipped when there are far too many pieces)
    let cost = |r: &Box2| c + 2 * r.area();
    if rects.len() <= 4 * max_rects {
        loop {
            let mut best: Option<(usize, usize, usize)> = None;
            for i in 0..rects.len() {
                for j in i + 1..rects.len() {
                    let separate = cost(&rects[i]) + cost(&rects[j]);
                    let merged = cost(&rects[i].union(&rects[j]));
                    if merged <= separate {
                        let saving = separate - merged;
                        if best.is_none_or(|(_, _, s)| saving > s) {
                            best = Some((i, j, saving));
                        }
                    }
                }
            }
            let Some((i, j, _)) = best else { break };
            rects[i] = rects[i].union(&rects[j]);
            rects.swap_remove(j);
        }
    }

    // 5. caps: one rectangle per band, else one bounding box
    if rects.len() > max_rects {
        rects = if bands.len() <= max_rects {
            bands
        } else {
            // `bands` is not empty (checked after step 2)
            vec![bands.iter().copied().reduce(|acc, b| acc.union(&b)).expect("at least one band")]
        };
    }
    rects.sort_by_key(|r| (r.y0, r.x0));
    rects.into_iter().map(|r| r.to_rect(desired)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const C: usize = 16;

    fn fb(w: u16, h: u16) -> Framebuffer {
        Framebuffer::new(w, h, 0)
    }

    fn set(f: &mut Framebuffer, x: usize, y: usize, v: u16) {
        let w = usize::from(f.width);
        f.px[y * w + x] = v;
    }

    fn rect(x: u16, y: u16, w: u16, h: u16) -> Rect {
        Rect::new(x, y, w, h, (320, 480)).unwrap()
    }

    fn covers(rects: &[Rect], x: usize, y: usize) -> bool {
        rects.iter().any(|r| {
            (usize::from(r.x())..usize::from(r.x() + r.w())).contains(&x)
                && (usize::from(r.y())..usize::from(r.y() + r.h())).contains(&y)
        })
    }

    #[test]
    fn drawable_keeps_other_sizes() {
        for (w, h) in [(1, 1), (1, 2), (2, 1), (2, 2), (3, 3), (2, 6), (1, 9), (1, 32), (1, 34), (310, 470)] {
            assert_eq!(drawable(rect(10, 10, w, h), (320, 480)), rect(10, 10, w, h));
        }
    }

    #[test]
    fn drawable_grows_ignored_sizes() {
        let display = (320, 480);
        // sizes that were not drawn completely on the device (DESIGN §3.3 item 10)
        let sizes = [(3, 1), (1, 3), (6, 1), (1, 6), (2, 3), (3, 2), (8, 1), (1, 8), (2, 4), (4, 2)];
        for (w, h) in sizes.into_iter().chain([(35, 1), (38, 1), (40, 1), (8, 161), (161, 8)]) {
            let r = rect(100, 100, w, h);
            let g = drawable(r, display);
            assert!(!ignored_tail(g.pixels() * 2), "{w}x{h} -> {g:?}");
            // contains the original and grows by at most two columns and two rows
            assert!(g.x() <= r.x() && g.y() <= r.y(), "{g:?}");
            assert!(g.x() + g.w() >= r.x() + r.w() && g.y() + g.h() >= r.y() + r.h(), "{g:?}");
            assert!(g.w() <= w + 2 && g.h() <= h + 2, "{g:?}");
        }
        assert_eq!(drawable(rect(100, 100, 1, 6), display), rect(100, 100, 1, 7));
        assert_eq!(drawable(rect(100, 100, 3, 1), display), rect(100, 100, 4, 1));
        assert_eq!(drawable(rect(100, 100, 40, 1), display), rect(100, 100, 41, 1));
    }

    #[test]
    fn drawable_finds_a_size_for_every_rectangle() {
        let display = (320, 480);
        for w in 1..=320 {
            for h in 1..=480 {
                let r = Rect::new(320 - w, 480 - h, w, h, display).unwrap();
                assert!(!ignored_tail(drawable(r, display).pixels() * 2), "{w}x{h}");
            }
        }
    }

    #[test]
    fn drawable_stays_on_the_display() {
        let display = (320, 480);
        assert_eq!(drawable(rect(319, 474, 1, 6), display), rect(319, 473, 1, 7));
        assert_eq!(drawable(rect(317, 479, 3, 1), display), rect(316, 479, 4, 1));
    }

    #[test]
    fn unknown_panel_is_full_screen() {
        let d = fb(320, 480);
        assert_eq!(diff(&d, None, C, 64), vec![rect(0, 0, 320, 480)]);
    }

    #[test]
    fn no_change() {
        let d = fb(320, 480);
        assert!(diff(&d, Some(&d.clone()), C, 64).is_empty());
    }

    #[test]
    fn single_pixel() {
        let p = fb(320, 480);
        let mut d = p.clone();
        set(&mut d, 10, 20, 1);
        assert_eq!(diff(&d, Some(&p), C, 64), vec![rect(10, 20, 1, 1)]);
    }

    #[test]
    fn distant_pixels_in_one_row_are_split() {
        let p = fb(320, 480);
        let mut d = p.clone();
        set(&mut d, 0, 5, 1);
        set(&mut d, 300, 5, 1);
        assert_eq!(diff(&d, Some(&p), C, 64), vec![rect(0, 5, 1, 1), rect(300, 5, 1, 1)]);
    }

    #[test]
    fn close_pixels_are_merged() {
        let p = fb(320, 480);
        let mut d = p.clone();
        // gap of 3 columns costs 6 B < C
        set(&mut d, 10, 5, 1);
        set(&mut d, 14, 5, 1);
        assert_eq!(diff(&d, Some(&p), C, 64), vec![rect(10, 5, 5, 1)]);
    }

    #[test]
    fn two_text_fields_and_a_bar() {
        let p = fb(320, 480);
        let mut d = p.clone();
        for y in 10..30 {
            for x in 5..65 {
                set(&mut d, x, y, 1);
            }
            for x in 250..310 {
                set(&mut d, x, y, 2);
            }
        }
        for y in 400..410 {
            for x in 0..320 {
                set(&mut d, x, y, 3);
            }
        }
        assert_eq!(diff(&d, Some(&p), C, 64), vec![rect(5, 10, 60, 20), rect(250, 10, 60, 20), rect(0, 400, 320, 10),]);
    }

    #[test]
    fn cap_falls_back_to_bounding_box() {
        let p = fb(64, 64);
        let mut d = p.clone();
        // isolated pixels on a coarse grid, every eighth row -> many bands
        for y in (0..64).step_by(8) {
            for x in (0..64).step_by(16) {
                set(&mut d, x, y, 1);
            }
        }
        let r = diff(&d, Some(&p), C, 4);
        assert!(r.len() <= 4);
        for y in (0..64).step_by(8) {
            for x in (0..64).step_by(16) {
                assert!(covers(&r, x, y));
            }
        }
    }

    #[test]
    fn random_changes_are_always_covered() {
        // xorshift, deterministic
        let mut s: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut rnd = move || {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            s
        };
        for round in 0..200 {
            let (w, h) = (1 + (rnd() % 60) as u16, 1 + (rnd() % 60) as u16);
            let p = fb(w, h);
            let mut d = p.clone();
            let n = rnd() % 40;
            for _ in 0..n {
                let (x, y) = ((rnd() % u64::from(w)) as usize, (rnd() % u64::from(h)) as usize);
                set(&mut d, x, y, 1 + (rnd() % 3) as u16);
            }
            let max = 1 + (round % 8);
            let rects = diff(&d, Some(&p), C, max);
            assert!(rects.len() <= max);
            for r in &rects {
                assert!(r.w() > 0 && r.h() > 0 && r.x() + r.w() <= w && r.y() + r.h() <= h);
            }
            for y in 0..usize::from(h) {
                for x in 0..usize::from(w) {
                    if d.px[y * usize::from(w) + x] != 0 {
                        assert!(covers(&rects, x, y), "round {round}: ({x},{y}) not covered");
                    }
                }
            }
        }
    }
}
