//! Software canvas for the 800x600 user interface: pixels, text from the baked bitmap fonts, lines, discs and picture blits.

use crate::font_data as fd;

pub const W: usize = 800;
pub const H: usize = 600;

/// Packed pixel: bytes R, G, B, A in memory (little endian `0xAABBGGRR`).
pub type Color = u32;

pub const fn rgb(r: u8, g: u8, b: u8) -> Color {
    0xFF00_0000 | (b as u32) << 16 | (g as u32) << 8 | r as u32
}

pub fn unpack(c: Color) -> [u8; 3] {
    [c as u8, (c >> 8) as u8, (c >> 16) as u8]
}

pub fn mix(a: Color, b: Color, t: f32) -> Color {
    let (a, b) = (unpack(a), unpack(b));
    let t = t.clamp(0.0, 1.0);
    let f = |i: usize| (a[i] as f32 + (b[i] as f32 - a[i] as f32) * t + 0.5) as u8;
    rgb(f(0), f(1), f(2))
}

pub mod pal {
    use super::{rgb, Color};
    pub const BG: Color = rgb(5, 9, 13);
    pub const PANEL: Color = rgb(12, 19, 27);
    pub const PANEL2: Color = rgb(20, 30, 42);
    pub const BORDER: Color = rgb(52, 76, 98);
    pub const TEXT: Color = rgb(206, 224, 232);
    pub const DIM: Color = rgb(112, 134, 150);
    pub const AMBER: Color = rgb(255, 178, 20);
    pub const GREEN: Color = rgb(90, 245, 130);
    pub const RED: Color = rgb(255, 80, 66);
    pub const CYAN: Color = rgb(90, 205, 255);
    pub const MAGENTA: Color = rgb(235, 110, 235);
    pub const WHITE: Color = rgb(255, 255, 255);
    pub const BLACK: Color = rgb(0, 0, 0);
}

pub struct Font {
    pub w: usize,
    pub h: usize,
    codes: &'static [u32],
    rows: &'static [u16],
}

pub static SMALL: Font = Font { w: fd::SMALL_W, h: fd::SMALL_H, codes: &fd::SMALL_CODES, rows: &fd::SMALL_ROWS };
pub static LARGE: Font = Font { w: fd::LARGE_W, h: fd::LARGE_H, codes: &fd::LARGE_CODES, rows: &fd::LARGE_ROWS };

impl Font {
    /// Glyph rows (top to bottom, bit x = pixel x); unknown characters show as `?`.
    pub fn glyph(&self, c: char) -> &'static [u16] {
        let find = |code: u32| self.codes.binary_search(&code).ok();
        let i = find(c as u32).or_else(|| find('?' as u32)).unwrap_or(0);
        &self.rows[i * self.h..(i + 1) * self.h]
    }

    pub fn has(&self, c: char) -> bool {
        self.codes.binary_search(&(c as u32)).is_ok()
    }

    pub fn width_of(&self, s: &str, scale: usize) -> usize {
        s.chars().count() * self.w * scale
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Align {
    Left,
    Center,
    Right,
}

pub struct Canvas {
    pub w: usize,
    pub h: usize,
    pub px: Vec<Color>,
    clip: [i32; 4],
    /// What is drawn, while it is `Some` (the tests of the layout turn it on): the texts and the filled boxes.
    pub marks: Option<Vec<Mark>>,
}

/// A text (the box of its ink) or a filled box as drawn, clipped: x0, y0, x1, y1 (the last two not included).
#[derive(Clone, Debug, PartialEq)]
pub struct Mark {
    pub text: Option<String>,
    pub r: [i32; 4],
    /// Some of it is beyond the edge of the canvas.
    pub cut: bool,
}

/// The text of the mark of an overlay (`Canvas::overlay`, and a dimming of the whole canvas): what is drawn after it is a
/// dialog or a message over what was drawn before.
pub const LAYER: &str = "\u{0}layer";

/// What is wrong with a layout that was drawn with `Canvas::marks` on: a text drawn over another (a shadow, the same text
/// up to two pixels away, is not), a text that a box drawn after it hides, and a text that runs off the canvas; a dialog or
/// a message over the rest (what follows a `Canvas::overlay`) is checked alone, and so is what lies under it.
#[cfg(test)]
pub fn layout_faults(marks: &[Mark]) -> Vec<String> {
    let meet = |a: &[i32; 4], b: &[i32; 4]| a[0] < b[2] && b[0] < a[2] && a[1] < b[3] && b[1] < a[3];
    let mut faults = Vec::new();
    for layer in marks.split(|m| m.text.as_deref() == Some(LAYER)) {
        faults.extend(layer_faults(layer, meet));
    }
    faults
}

#[cfg(test)]
fn layer_faults(marks: &[Mark], meet: impl Fn(&[i32; 4], &[i32; 4]) -> bool) -> Vec<String> {
    let mut faults = Vec::new();
    for (i, a) in marks.iter().enumerate() {
        let Some(ta) = &a.text else { continue };
        if a.cut {
            faults.push(format!("{:?} at {:?} runs off the screen", ta, a.r));
        }
        for b in &marks[i + 1..] {
            if !meet(&a.r, &b.r) {
                continue;
            }
            match &b.text {
                Some(tb) if tb == ta && (a.r[0] - b.r[0]).abs() <= 2 && (a.r[1] - b.r[1]).abs() <= 2 => {}
                Some(tb) => faults.push(format!("{:?} at {:?} and {:?} at {:?} are drawn over each other", ta, a.r, tb, b.r)),
                None => faults.push(format!("{:?} at {:?} is hidden by a box at {:?} drawn after it", ta, a.r, b.r)),
            }
        }
    }
    faults
}

impl Canvas {
    pub fn new(w: usize, h: usize) -> Canvas {
        Canvas { w, h, px: vec![pal::BG; w * h], clip: [0, 0, w as i32, h as i32], marks: None }
    }

    fn mark(&mut self, text: Option<&str>, r: [i32; 4]) {
        let cut = r[0] < 0 || r[1] < 0 || r[2] > self.w as i32 || r[3] > self.h as i32;
        let r = [r[0].max(self.clip[0]), r[1].max(self.clip[1]), r[2].min(self.clip[2]), r[3].min(self.clip[3])];
        if let Some(m) = self.marks.as_mut() {
            if r[2] > r[0] && r[3] > r[1] {
                m.push(Mark { text: text.map(String::from), r, cut });
            }
        }
    }

    /// What is drawn from now on is over the rest (a dialog, a message of a few seconds): `layout_faults` checks it alone.
    pub fn overlay(&mut self) {
        if self.marks.is_some() {
            self.mark(Some(LAYER), [0, 0, self.w as i32, self.h as i32]);
        }
    }

    pub fn bytes(&self) -> &[u8] {
        // SAFETY: a Vec<u32> is contiguous and every byte pattern is a valid u8.
        unsafe { std::slice::from_raw_parts(self.px.as_ptr() as *const u8, self.px.len() * 4) }
    }

    pub fn clear(&mut self, c: Color) {
        self.px.fill(c);
    }

    pub fn set_clip(&mut self, x: i32, y: i32, w: i32, h: i32) {
        self.clip = [x.max(0), y.max(0), (x + w).min(self.w as i32), (y + h).min(self.h as i32)];
    }

    pub fn reset_clip(&mut self) {
        self.clip = [0, 0, self.w as i32, self.h as i32];
    }

    #[inline]
    pub fn put(&mut self, x: i32, y: i32, c: Color) {
        if x >= self.clip[0] && y >= self.clip[1] && x < self.clip[2] && y < self.clip[3] {
            self.px[y as usize * self.w + x as usize] = c;
        }
    }

    pub fn get(&self, x: i32, y: i32) -> Color {
        if x < 0 || y < 0 || x >= self.w as i32 || y >= self.h as i32 {
            return 0;
        }
        self.px[y as usize * self.w + x as usize]
    }

    /// Alpha blend (`a` in 0..1) of colour `c` over the pixel.
    #[inline]
    pub fn blend(&mut self, x: i32, y: i32, c: Color, a: f32) {
        if x >= self.clip[0] && y >= self.clip[1] && x < self.clip[2] && y < self.clip[3] {
            let i = y as usize * self.w + x as usize;
            self.px[i] = mix(self.px[i], c, a);
        }
    }

    pub fn fill_rect(&mut self, x: i32, y: i32, w: i32, h: i32, c: Color) {
        if self.marks.is_some() {
            self.mark(None, [x, y, x + w, y + h]);
        }
        let (x0, y0) = (x.max(self.clip[0]), y.max(self.clip[1]));
        let (x1, y1) = ((x + w).min(self.clip[2]), (y + h).min(self.clip[3]));
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        for yy in y0..y1 {
            let row = yy as usize * self.w;
            self.px[row + x0 as usize..row + x1 as usize].fill(c);
        }
    }

    pub fn fill_rect_alpha(&mut self, x: i32, y: i32, w: i32, h: i32, c: Color, a: f32) {
        if x <= 0 && y <= 0 && x + w >= self.w as i32 && y + h >= self.h as i32 {
            self.overlay();
        }
        let (x0, y0) = (x.max(self.clip[0]), y.max(self.clip[1]));
        let (x1, y1) = ((x + w).min(self.clip[2]), (y + h).min(self.clip[3]));
        for yy in y0..y1 {
            for xx in x0..x1 {
                let i = yy as usize * self.w + xx as usize;
                self.px[i] = mix(self.px[i], c, a);
            }
        }
    }

    pub fn frame(&mut self, x: i32, y: i32, w: i32, h: i32, c: Color) {
        self.hline(x, y, w, c);
        self.hline(x, y + h - 1, w, c);
        self.vline(x, y, h, c);
        self.vline(x + w - 1, y, h, c);
    }

    pub fn hline(&mut self, x: i32, y: i32, w: i32, c: Color) {
        self.fill_rect(x, y, w, 1, c);
    }

    pub fn vline(&mut self, x: i32, y: i32, h: i32, c: Color) {
        self.fill_rect(x, y, 1, h, c);
    }

    pub fn line(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, c: Color) {
        let (dx, dy) = ((x1 - x0).abs(), -(y1 - y0).abs());
        let (sx, sy) = (if x0 < x1 { 1 } else { -1 }, if y0 < y1 { 1 } else { -1 });
        let (mut x, mut y, mut err) = (x0, y0, dx + dy);
        loop {
            self.put(x, y, c);
            if x == x1 && y == y1 {
                break;
            }
            let e2 = 2 * err;
            if e2 >= dy {
                err += dy;
                x += sx;
            }
            if e2 <= dx {
                err += dx;
                y += sy;
            }
        }
    }

    pub fn polyline(&mut self, pts: &[(i32, i32)], c: Color) {
        for w in pts.windows(2) {
            self.line(w[0].0, w[0].1, w[1].0, w[1].1, c);
        }
    }

    pub fn disc(&mut self, cx: i32, cy: i32, r: i32, c: Color) {
        for y in -r..=r {
            for x in -r..=r {
                if x * x + y * y <= r * r {
                    self.put(cx + x, cy + y, c);
                }
            }
        }
    }

    pub fn ring(&mut self, cx: i32, cy: i32, r: i32, c: Color) {
        let (mut x, mut y, mut d) = (r, 0, 1 - r);
        while x >= y {
            for (px, py) in [(x, y), (y, x), (-x, y), (-y, x), (x, -y), (y, -x), (-x, -y), (-y, -x)] {
                self.put(cx + px, cy + py, c);
            }
            y += 1;
            if d < 0 {
                d += 2 * y + 1;
            } else {
                x -= 1;
                d += 2 * (y - x) + 1;
            }
        }
    }

    /// Draws text with its top-left corner at (x, y); returns the x position after the last character.
    pub fn text(&mut self, x: i32, y: i32, s: &str, c: Color, font: &Font, scale: i32) -> i32 {
        // the box of the ink: from the first character that has some to the last, from its highest row to its lowest
        if self.marks.is_some() {
            let mut ink: Option<[i32; 4]> = None;
            for (k, ch) in s.chars().enumerate() {
                let rows = font.glyph(ch);
                let (Some(top), Some(bottom)) = (rows.iter().position(|r| *r != 0), rows.iter().rposition(|r| *r != 0)) else { continue };
                let cx = x + (k * font.w) as i32 * scale;
                let b = [cx, y + top as i32 * scale, cx + font.w as i32 * scale, y + (bottom as i32 + 1) * scale];
                ink = Some(ink.map_or(b, |a| [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])]));
            }
            if let Some(b) = ink {
                self.mark(Some(s), b);
            }
        }
        // the pixels of a large text are small boxes: not boxes of the layout
        let marks = self.marks.take();
        let mut cx = x;
        for ch in s.chars() {
            let rows = font.glyph(ch);
            for (j, bits) in rows.iter().enumerate() {
                if *bits == 0 {
                    continue;
                }
                for i in 0..font.w {
                    if bits >> i & 1 != 0 {
                        if scale == 1 {
                            self.put(cx + i as i32, y + j as i32, c);
                        } else {
                            self.fill_rect(cx + i as i32 * scale, y + j as i32 * scale, scale, scale, c);
                        }
                    }
                }
            }
            cx += font.w as i32 * scale;
        }
        self.marks = marks;
        cx
    }

    pub fn text_aligned(&mut self, x: i32, y: i32, s: &str, c: Color, font: &Font, scale: i32, align: Align) -> i32 {
        let w = font.width_of(s, scale as usize) as i32;
        let x0 = match align {
            Align::Left => x,
            Align::Center => x - w / 2,
            Align::Right => x - w,
        };
        self.text(x0, y, s, c, font, scale)
    }

    /// Small text shadowed for legibility over pictures.
    pub fn text_shadow(&mut self, x: i32, y: i32, s: &str, c: Color, font: &Font) {
        self.text(x + 1, y + 1, s, pal::BLACK, font, 1);
        self.text(x, y, s, c, font, 1);
    }

    /// Copies an RGB picture (`sw` x `sh` bytes) scaled to the rectangle (dx, dy, dw, dh) with bilinear filtering.
    pub fn blit_rgb_scaled(&mut self, dx: i32, dy: i32, dw: i32, dh: i32, sw: usize, sh: usize, src: &[u8]) {
        if sw == 0 || sh == 0 || dw <= 0 || dh <= 0 || src.len() < sw * sh * 3 {
            return;
        }
        let fx = sw as f32 / dw as f32;
        let fy = sh as f32 / dh as f32;
        let (x0, x1) = (dx.max(self.clip[0]), (dx + dw).min(self.clip[2]));
        let (y0, y1) = (dy.max(self.clip[1]), (dy + dh).min(self.clip[3]));
        for y in y0..y1 {
            let sy = ((y - dy) as f32 + 0.5) * fy - 0.5;
            let (iy, ty) = (sy.floor(), sy - sy.floor());
            let (ya, yb) = ((iy as i32).clamp(0, sh as i32 - 1) as usize, (iy as i32 + 1).clamp(0, sh as i32 - 1) as usize);
            for x in x0..x1 {
                let sx = ((x - dx) as f32 + 0.5) * fx - 0.5;
                let (ix, tx) = (sx.floor(), sx - sx.floor());
                let (xa, xb) = ((ix as i32).clamp(0, sw as i32 - 1) as usize, (ix as i32 + 1).clamp(0, sw as i32 - 1) as usize);
                let mut out = [0u8; 3];
                for (k, o) in out.iter_mut().enumerate() {
                    let p = |xx: usize, yy: usize| src[(yy * sw + xx) * 3 + k] as f32;
                    let top = p(xa, ya) + (p(xb, ya) - p(xa, ya)) * tx;
                    let bot = p(xa, yb) + (p(xb, yb) - p(xa, yb)) * tx;
                    *o = (top + (bot - top) * ty + 0.5) as u8;
                }
                self.px[y as usize * self.w + x as usize] = rgb(out[0], out[1], out[2]);
            }
        }
    }

    pub fn to_rgb(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.w * self.h * 3);
        for &p in &self.px {
            out.extend_from_slice(&unpack(p));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fonts_cover_latin1_greek_and_symbols() {
        for f in [&SMALL, &LARGE] {
            for c in "AZaz09 !~°µ±×ÄÖÜß½ΩΔλπ→←↑↓│█▲▼".chars() {
                assert!(f.has(c), "missing {:?}", c);
            }
            assert!(!f.has('\u{4E2D}'));
            // an unknown glyph falls back to '?'
            assert_eq!(f.glyph('\u{4E2D}'), f.glyph('?'));
            // letters have ink, the space does not
            assert!(f.glyph('A').iter().any(|r| *r != 0));
            assert!(f.glyph(' ').iter().all(|r| *r == 0));
        }
        assert_eq!((SMALL.w, SMALL.h, LARGE.w, LARGE.h), (6, 13, 10, 20));
    }

    #[test]
    fn every_baked_glyph_is_found_by_its_own_code_and_what_is_not_baked_is_a_question_mark() {
        for (name, f) in [("small", &SMALL), ("large", &LARGE)] {
            // the lookup is a binary search: the codes have to be in strictly increasing order, and a glyph is a cell of rows
            assert!(f.codes.windows(2).all(|w| w[0] < w[1]), "{}: the codes are not strictly increasing", name);
            assert_eq!(f.rows.len(), f.codes.len() * f.h, "{}: rows and codes do not fit", name);
            assert!(f.rows.iter().all(|&r| (r as u32) < (1u32 << f.w)), "{}: a row is wider than the cell", name);
            for (i, &code) in f.codes.iter().enumerate() {
                let c = char::from_u32(code).expect("a character");
                assert!(f.has(c), "{}: {:?} is baked but not found", name, c);
                assert_eq!(f.glyph(c), &f.rows[i * f.h..(i + 1) * f.h], "{}: {:?} shows the bitmap of another", name, c);
            }
            // anything else is a question mark, near the baked ones as well as far from them
            for c in ['\u{0}', '\u{7F}', '\u{9F}', '\u{2027}', '\u{2263}', '\u{4E2D}', '\u{1F600}'] {
                assert!(!f.has(c), "{}: {:?}", name, c);
                assert_eq!(f.glyph(c), f.glyph('?'), "{}: {:?}", name, c);
            }
        }
    }

    #[test]
    fn the_symbols_that_a_binary_search_of_unsorted_codes_used_to_lose_show_their_own_pictures() {
        let rows = |f: &Font, c: char| f.glyph(c).iter().map(|&r| r as u32).collect::<Vec<u32>>();
        let ink = |f: &Font, c: char| -> (usize, usize) {
            let r = rows(f, c);
            (r.iter().position(|&v| v != 0).expect("ink"), r.iter().rposition(|&v| v != 0).unwrap())
        };
        for f in [&SMALL, &LARGE] {
            let all = ['≈', '≤', '≥', '∞', '•', '…'];
            for (i, &a) in all.iter().enumerate() {
                assert!(f.has(a), "{:?}", a);
                assert_ne!(f.glyph(a), f.glyph('?'), "{:?} is the question mark", a);
                for &b in &all[i + 1..] {
                    assert_ne!(f.glyph(a), f.glyph(b), "{:?} and {:?} look the same", a, b);
                }
            }
            // >= is <= seen in a mirror, the arms of the first open to the right, those of the second to the left
            let mirror = |v: u32| (0..f.w - 1).fold(0u32, |m, x| m | (((v >> x) & 1) << (f.w - 2 - x)));
            let (le, ge) = (rows(f, '≤'), rows(f, '≥'));
            assert!(le.iter().zip(&ge).all(|(&l, &g)| mirror(l) == g), "{}x{}: the two are not each other's mirror image", f.w, f.h);
            assert!(le.iter().enumerate().any(|(y, &l)| l & 1 != 0 && ge[y] & 1 == 0), "<= points to the left");
            // the dots of the ellipsis are in the lower third of the cell, the bullet and the infinity in the middle of it
            assert!(ink(f, '…').0 >= f.h * 2 / 3, "{}: the ellipsis rises to row {}", f.h, ink(f, '…').0);
            for c in ['•', '∞'] {
                let (top, bottom) = ink(f, c);
                assert!(top >= f.h / 4 && bottom < f.h * 3 / 4, "{}: {:?} is on the rows {}..{}", f.h, c, top, bottom);
            }
        }
    }

    #[test]
    fn text_lines_and_clipping_draw_where_expected() {
        let mut c = Canvas::new(64, 40);
        c.clear(pal::BLACK);
        let end = c.text(2, 2, "Hi", pal::WHITE, &SMALL, 1);
        assert_eq!(end, 2 + 12);
        assert!((2..14).any(|x| c.get(x, 6) == pal::WHITE));
        assert_eq!(c.get(30, 30), pal::BLACK);

        let mut c = Canvas::new(20, 20);
        c.clear(pal::BLACK);
        c.line(0, 0, 19, 19, pal::RED);
        assert_eq!(c.get(0, 0), pal::RED);
        assert_eq!(c.get(10, 10), pal::RED);
        assert_eq!(c.get(19, 19), pal::RED);
        c.set_clip(5, 5, 5, 5);
        c.fill_rect(0, 0, 20, 20, pal::GREEN);
        assert_eq!(c.get(4, 4), pal::RED, "outside the clip rectangle nothing is drawn");
        assert_eq!(c.get(6, 7), pal::GREEN);
        assert_ne!(c.get(12, 12), pal::GREEN);
        c.reset_clip();
        c.ring(10, 10, 4, pal::CYAN);
        assert_eq!(c.get(14, 10), pal::CYAN);
        assert_eq!(c.get(10, 14), pal::CYAN);
    }

    #[test]
    fn scaled_blit_keeps_colours_and_interpolates() {
        let mut c = Canvas::new(8, 8);
        let src = [255u8, 0, 0, 0, 0, 255];
        c.blit_rgb_scaled(0, 0, 4, 1, 2, 1, &src);
        assert_eq!(unpack(c.get(0, 0)), [255, 0, 0]);
        assert_eq!(unpack(c.get(3, 0)), [0, 0, 255]);
        let mid = unpack(c.get(1, 0));
        assert!(mid[0] > 100 && mid[2] > 20, "{:?}", mid);
        assert_eq!(c.bytes().len(), 8 * 8 * 4);
        assert_eq!(&c.bytes()[0..4], &[255, 0, 0, 255]);
        let m = mix(rgb(0, 0, 0), rgb(200, 100, 50), 0.5);
        assert_eq!(unpack(m), [100, 50, 25]);
    }
}
