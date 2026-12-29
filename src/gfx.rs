//! Software canvas for the 800x600 user interface: pixels, text from the baked bitmap fonts, lines, discs and picture blits.
//! A window larger than 800x600 gets a canvas of its own pixels (`Canvas::set_scale`): the layout stays the 800x600 one,
//! and everything is drawn at the finer pixels, the text in an outline font and the camera picture at its own pixels.

use crate::font_data as fd;
use std::collections::HashMap;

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

pub(crate) struct Tint([Color; 256]);

impl Tint {
    pub fn new(c: Color, a: f32) -> Self {
        Self(std::array::from_fn(|i| mix(rgb(i as u8, i as u8, i as u8), c, a)))
    }

    fn apply(&self, pixels: &mut [Color]) {
        for p in pixels {
            let [r, g, b] = unpack(*p);
            *p = (self.0[r as usize] & 0xff) | (self.0[g as usize] & 0xff00) | (self.0[b as usize] & 0xffff0000);
        }
    }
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

struct Scaled {
    dims: (usize, usize, usize, usize),
    input: Vec<u8>,
    pixels: Vec<Color>,
}

pub struct Canvas {
    /// The size of the layout: everything is drawn in its pixels.
    pub w: usize,
    pub h: usize,
    /// The pixels of the canvas, `pw` x `ph` (`w` x `h` times `scale`).
    pub px: Vec<Color>,
    _memory: crate::memcap::Hold,
    scaled: Option<crate::memcap::Cached<Scaled>>,
    pub pw: usize,
    pub ph: usize,
    scale: f32,
    clip: [i32; 4],
    /// The clip in the pixels of the canvas.
    pclip: [i32; 4],
    /// The characters of the outline font drawn so far: by character, cell width of the layout and cell width in sixteenths
    /// of a pixel of the canvas (`None`: the font does not have it).
    glyphs: HashMap<(char, u16, u32), Option<Glyph>>,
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

/// The outline font of the text of a canvas drawn at more pixels than its layout (`Canvas::set_scale`): DejaVu Sans Mono
/// (Bitstream Vera licence, `src/fonts/DejaVu-LICENSE.txt`), rasterised at the size of the cells of the bitmap fonts.
fn outline_font() -> Option<&'static fontdue::Font> {
    static FONT: std::sync::OnceLock<Option<fontdue::Font>> = std::sync::OnceLock::new();
    FONT.get_or_init(|| fontdue::Font::from_bytes(&include_bytes!("fonts/DejaVuSansMono.ttf")[..], fontdue::FontSettings::default()).ok()).as_ref()
}

/// A character of the outline font at one size: its coverage (0..255) and where it lies against the top left of its cell.
struct Glyph {
    w: usize,
    h: usize,
    dx: i32,
    dy: i32,
    cover: Vec<u8>,
}

/// The ascent of the cell of a bitmap font (rows above its baseline): 11 of the 13 of the small one, 16 of the 20 of the
/// large one (the X11 misc-fixed 6x13 and 10x20).
fn ascent_of(font: &Font) -> f32 {
    if font.h >= 20 {
        16.0
    } else {
        11.0
    }
}

impl Canvas {
    pub fn new(w: usize, h: usize) -> Canvas {
        let memory = crate::memcap::reserve(crate::memcap::Work::Frame, w * h * 4);
        Canvas { w, h, _memory: memory, scaled: None, px: vec![pal::BG; w * h], pw: w, ph: h, scale: 1.0, clip: [0, 0, w as i32, h as i32], pclip: [0, 0, w as i32, h as i32], glyphs: HashMap::new(), marks: None }
    }

    /// How many pixels a pixel of the layout has (1 at first). Everything is laid out on the `w` x `h` canvas as before, and
    /// drawn at `scale` times its pixels: boxes, lines and discs at the finer pixels, text in an outline font of that size
    /// and pictures at as many of their pixels as the canvas has. At 1 it is the canvas it always was.
    pub fn set_scale(&mut self, scale: f32) {
        let scale = if scale.is_finite() { scale.clamp(0.5, 8.0) } else { 1.0 };
        let (pw, ph) = ((self.w as f32 * scale).round() as usize, (self.h as f32 * scale).round() as usize);
        if scale == self.scale && (pw, ph) == (self.pw, self.ph) {
            return;
        }
        (self.scale, self.pw, self.ph) = (scale, pw, ph);
        self.scaled = None;
        let memory = crate::memcap::reserve(crate::memcap::Work::Frame, pw * ph * 4);
        self.px = vec![pal::BG; pw * ph];
        self._memory = memory;
        self.glyphs.clear();
        let c = self.clip;
        self.set_clip(c[0], c[1], c[2] - c[0], c[3] - c[1]);
    }

    pub fn scale(&self) -> f32 {
        self.scale
    }

    /// The pixel column of the canvas where column `x` of the layout begins.
    #[inline]
    pub fn sx(&self, x: i32) -> i32 {
        if self.scale == 1.0 {
            x
        } else {
            (x as f32 * self.scale).round() as i32
        }
    }

    /// The pixel row of the canvas where row `y` of the layout begins.
    #[inline]
    pub fn sy(&self, y: i32) -> i32 {
        if self.scale == 1.0 {
            y
        } else {
            (y as f32 * self.scale).round() as i32
        }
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

    /// The pixels as bytes, R G B A, `pw` x `ph` of them.
    pub fn bytes(&self) -> &[u8] {
        // SAFETY: a Vec<u32> is contiguous and every byte pattern is a valid u8.
        unsafe { std::slice::from_raw_parts(self.px.as_ptr() as *const u8, self.px.len() * 4) }
    }

    pub(crate) fn bytes_mut(&mut self) -> &mut [u8] {
        // SAFETY: the exclusive slice covers exactly the initialized u32 pixels, which allow every bit pattern.
        unsafe { std::slice::from_raw_parts_mut(self.px.as_mut_ptr().cast(), self.px.len() * 4) }
    }

    pub fn clear(&mut self, c: Color) {
        self.px.fill(c);
    }

    pub fn set_clip(&mut self, x: i32, y: i32, w: i32, h: i32) {
        self.clip = [x.max(0), y.max(0), (x + w).min(self.w as i32), (y + h).min(self.h as i32)];
        self.pclip = [self.sx(self.clip[0]), self.sy(self.clip[1]), self.sx(self.clip[2]), self.sy(self.clip[3])];
    }

    pub fn reset_clip(&mut self) {
        self.set_clip(0, 0, self.w as i32, self.h as i32);
    }

    /// Fills the pixels of the canvas (not of the layout) x0..x1, y0..y1 inside the clip.
    fn fill_px(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, c: Color) {
        let (x0, y0, x1, y1) = (x0.max(self.pclip[0]), y0.max(self.pclip[1]), x1.min(self.pclip[2]), y1.min(self.pclip[3]));
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        for yy in y0..y1 {
            let row = yy as usize * self.pw;
            self.px[row + x0 as usize..row + x1 as usize].fill(c);
        }
    }

    /// Blends colour `c` over the pixels of the canvas x0..x1, y0..y1 inside the clip.
    fn blend_px(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, c: Color, a: f32) {
        let (x0, y0, x1, y1) = (x0.max(self.pclip[0]), y0.max(self.pclip[1]), x1.min(self.pclip[2]), y1.min(self.pclip[3]));
        if x1 <= x0 || y1 <= y0 { return; }
        let rows = self.px[y0 as usize * self.pw..y1 as usize * self.pw].chunks_exact_mut(self.pw);
        let x = x0 as usize..x1 as usize;
        if x.len() * rows.len() >= 4096 {
            let tint = Tint::new(c, a);
            for row in rows { tint.apply(&mut row[x.clone()]); }
        } else {
            for row in rows {
                for p in &mut row[x.clone()] { *p = mix(*p, c, a); }
            }
        }
    }

    pub(crate) fn tint_span(&mut self, x0: i32, x1: i32, y: i32, tint: &Tint) {
        let (x0, x1) = (x0.max(self.clip[0]), x1.min(self.clip[2]));
        if x1 <= x0 || y < self.clip[1] || y >= self.clip[3] { return; }
        let x = self.sx(x0) as usize..self.sx(x1) as usize;
        for yy in self.sy(y)..self.sy(y + 1) {
            let row = yy as usize * self.pw;
            tint.apply(&mut self.px[row + x.start..row + x.end]);
        }
    }

    #[inline]
    pub fn put(&mut self, x: i32, y: i32, c: Color) {
        if x >= self.clip[0] && y >= self.clip[1] && x < self.clip[2] && y < self.clip[3] {
            if self.scale == 1.0 {
                self.px[y as usize * self.w + x as usize] = c;
            } else {
                self.fill_px(self.sx(x), self.sy(y), self.sx(x + 1), self.sy(y + 1), c);
            }
        }
    }

    /// The colour of a pixel of the layout (the first pixel of the canvas in it).
    pub fn get(&self, x: i32, y: i32) -> Color {
        if x < 0 || y < 0 || x >= self.w as i32 || y >= self.h as i32 {
            return 0;
        }
        self.px[(self.sy(y) as usize).min(self.ph - 1) * self.pw + (self.sx(x) as usize).min(self.pw - 1)]
    }

    /// Alpha blend (`a` in 0..1) of colour `c` over the pixel.
    #[inline]
    pub fn blend(&mut self, x: i32, y: i32, c: Color, a: f32) {
        if x >= self.clip[0] && y >= self.clip[1] && x < self.clip[2] && y < self.clip[3] {
            if self.scale == 1.0 {
                let i = y as usize * self.w + x as usize;
                self.px[i] = mix(self.px[i], c, a);
            } else {
                self.blend_px(self.sx(x), self.sy(y), self.sx(x + 1), self.sy(y + 1), c, a);
            }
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
        self.fill_px(self.sx(x0), self.sy(y0), self.sx(x1), self.sy(y1), c);
    }

    pub fn fill_rect_alpha(&mut self, x: i32, y: i32, w: i32, h: i32, c: Color, a: f32) {
        if x <= 0 && y <= 0 && x + w >= self.w as i32 && y + h >= self.h as i32 {
            self.overlay();
        }
        let (x0, y0) = (x.max(self.clip[0]), y.max(self.clip[1]));
        let (x1, y1) = ((x + w).min(self.clip[2]), (y + h).min(self.clip[3]));
        self.blend_px(self.sx(x0), self.sy(y0), self.sx(x1), self.sy(y1), c, a);
    }

    pub fn frame(&mut self, x: i32, y: i32, w: i32, h: i32, c: Color) {
        self.hline(x, y, w, c);
        self.hline(x, y + h - 1, w, c);
        self.vline(x, y, h, c);
        self.vline(x + w - 1, y, h, c);
    }

    pub fn hline(&mut self, x: i32, y: i32, w: i32, c: Color) {
        if w <= 0 { return; }
        if self.scale < 1.0 {
            self.fine_line(x, y, x + w - 1, y, c);
        } else {
            self.fill_rect(x, y, w, 1, c);
        }
    }

    pub fn vline(&mut self, x: i32, y: i32, h: i32, c: Color) {
        if h <= 0 { return; }
        if self.scale < 1.0 {
            self.fine_line(x, y, x, y + h - 1, c);
        } else {
            self.fill_rect(x, y, 1, h, c);
        }
    }

    pub fn line(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, c: Color) {
        if self.scale != 1.0 {
            return self.fine_line(x0, y0, x1, y1, c);
        }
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

    /// A line of the layout at the finer pixels of a scaled canvas: from the middle of its first pixel to the middle of its
    /// last, as thick as a pixel of the layout, with steps of the pixels of the canvas.
    fn fine_line(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, c: Color) {
        let s = self.scale;
        let brush = (s.round() as i32).max(1);
        let mid = |v: i32| ((v as f32 + 0.5) * s).floor() as i32;
        let (ax, ay, bx, by) = (mid(x0), mid(y0), mid(x1), mid(y1));
        let (dx, dy) = ((bx - ax).abs(), -(by - ay).abs());
        let (stx, sty) = (if ax < bx { 1 } else { -1 }, if ay < by { 1 } else { -1 });
        let (mut x, mut y, mut err) = (ax, ay, dx + dy);
        let half = brush / 2;
        loop {
            self.fill_px(x - half, y - half, x - half + brush, y - half + brush, c);
            if x == bx && y == by {
                break;
            }
            let e2 = 2 * err;
            if e2 >= dy {
                err += dy;
                x += stx;
            }
            if e2 <= dx {
                err += dx;
                y += sty;
            }
        }
    }

    pub fn polyline(&mut self, pts: &[(i32, i32)], c: Color) {
        for w in pts.windows(2) {
            self.line(w[0].0, w[0].1, w[1].0, w[1].1, c);
        }
    }

    pub fn disc(&mut self, cx: i32, cy: i32, r: i32, c: Color) {
        if self.scale != 1.0 {
            let s = self.scale;
            let (pcx, pcy, rr) = ((cx as f32 + 0.5) * s, (cy as f32 + 0.5) * s, (r.max(0) as f32 + 0.5) * s);
            for py in (pcy - rr).floor() as i32..=(pcy + rr).ceil() as i32 {
                for px in (pcx - rr).floor() as i32..=(pcx + rr).ceil() as i32 {
                    let (ex, ey) = (px as f32 + 0.5 - pcx, py as f32 + 0.5 - pcy);
                    if ex * ex + ey * ey <= rr * rr {
                        self.fill_px(px, py, px + 1, py + 1, c);
                    }
                }
            }
            return;
        }
        for y in -r..=r {
            for x in -r..=r {
                if x * x + y * y <= r * r {
                    self.put(cx + x, cy + y, c);
                }
            }
        }
    }

    pub fn ring(&mut self, cx: i32, cy: i32, r: i32, c: Color) {
        if self.scale != 1.0 {
            let s = self.scale;
            let (pcx, pcy, rr, half) = ((cx as f32 + 0.5) * s, (cy as f32 + 0.5) * s, r.max(0) as f32 * s, s * 0.5);
            let out = rr + half + 1.0;
            for py in (pcy - out).floor() as i32..=(pcy + out).ceil() as i32 {
                for px in (pcx - out).floor() as i32..=(pcx + out).ceil() as i32 {
                    let (ex, ey) = (px as f32 + 0.5 - pcx, py as f32 + 0.5 - pcy);
                    if ((ex * ex + ey * ey).sqrt() - rr).abs() <= half {
                        self.fill_px(px, py, px + 1, py + 1, c);
                    }
                }
            }
            return;
        }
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
            if self.scale == 1.0 || !self.outline_char(cx, y, ch, c, font, scale) {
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
            }
            cx += font.w as i32 * scale;
        }
        self.marks = marks;
        cx
    }

    /// A character in the outline font, in the cell of the bitmap font at (x, y) of the layout; false when the outline font
    /// does not have it (the bitmap font draws it then, its pixels made larger).
    fn outline_char(&mut self, x: i32, y: i32, ch: char, c: Color, font: &Font, scale: i32) -> bool {
        if ch == ' ' {
            return true;
        }
        let cell_w = (font.w as i32 * scale) as f32 * self.scale;
        let key = (ch, font.w as u16 * scale as u16, (cell_w * 16.0).round() as u32);
        if let std::collections::hash_map::Entry::Vacant(slot) = self.glyphs.entry(key) {
            let Some(f) = outline_font() else { return false };
            if f.lookup_glyph_index(ch) == 0 {
                slot.insert(None);
            } else {
                // a size where the advance of the font is the width of the cell, and the baseline where the bitmap font has it
                let px = cell_w / 0.602;
                let (m, cover) = f.rasterize(ch, px);
                let base = ascent_of(font) * scale as f32 * self.scale;
                let dx = ((cell_w - m.advance_width) * 0.5 + m.xmin as f32).round() as i32;
                let dy = (base - m.ymin as f32 - m.height as f32).round() as i32;
                slot.insert(Some(Glyph { w: m.width, h: m.height, dx, dy, cover }));
            }
        }
        let Some(Some(g)) = self.glyphs.get(&key) else { return false };
        let (ox, oy) = (self.sx(x) + g.dx, self.sy(y) + g.dy);
        let clip = self.pclip;
        static INK: std::sync::LazyLock<[f32; 256]> = std::sync::LazyLock::new(|| std::array::from_fn(|a| (a as f32 / 255.0).powf(0.8)));
        let ink = &*INK;
        for j in 0..g.h {
            let py = oy + j as i32;
            if py < clip[1] || py >= clip[3] {
                continue;
            }
            for i in 0..g.w {
                let a = g.cover[j * g.w + i];
                let px = ox + i as i32;
                if a == 0 || px < clip[0] || px >= clip[2] {
                    continue;
                }
                let k = py as usize * self.pw + px as usize;
                // a little more ink than the coverage, as light text on a dark ground wants
                self.px[k] = if a == 255 { c } else { mix(self.px[k], c, ink[a as usize]) };
            }
        }
        true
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

    pub(crate) fn blit_canvas(&mut self, dx: i32, dy: i32, image: &Canvas) {
        let size = (image.pw as i32, image.ph as i32);
        self.blit_packed((dx, dy), size, size, (0, 0), &image.px);
    }

    pub(crate) fn blit_packed(&mut self, pos: (i32, i32), size: (i32, i32), source: (i32, i32), offset: (i32, i32), pixels: &[Color]) {
        let (x, y) = (self.sx(pos.0), self.sy(pos.1));
        let (sx, sy) = offset;
        let (x0, x1) = (x.max(self.pclip[0]).max(x - sx), (x + size.0).min(self.pclip[2]).min(x + source.0 - sx));
        let (y0, y1) = (y.max(self.pclip[1]).max(y - sy), (y + size.1).min(self.pclip[3]).min(y + source.1 - sy));
        if x1 <= x0 || y1 <= y0 { return; }
        let n = (x1 - x0) as usize;
        for row in y0..y1 {
            let from = (row - y + sy) as usize * source.0 as usize + (x0 - x + sx) as usize;
            let to = row as usize * self.pw + x0 as usize;
            self.px[to..to + n].copy_from_slice(&pixels[from..from + n]);
        }
    }

    pub(crate) fn blit_camera(&mut self, dx: i32, dy: i32, dw: i32, dh: i32, sw: usize, sh: usize, src: &[u8]) {
        let (x, y, x1, y1) = (self.sx(dx), self.sy(dy), self.sx(dx + dw), self.sy(dy + dh));
        let (w, h) = ((x1 - x) as usize, (y1 - y) as usize);
        if x < self.pclip[0] || y < self.pclip[1] || x1 > self.pclip[2] || y1 > self.pclip[3] || w == 0 || h == 0
            || src.len() != sw * sh * 3 || sw == 0 || sh == 0 {
            self.blit_rgb_scaled(dx, dy, dw, dh, sw, sh, src);
            return;
        }
        let dims = (sw, sh, w, h);
        if let Some(old) = self.scaled.as_ref().and_then(|c| c.get()).filter(|old| old.dims == dims && old.input == src) {
            for (j, row) in old.pixels.chunks_exact(w).enumerate() {
                let start = (y as usize + j) * self.pw + x as usize;
                self.px[start..start + w].copy_from_slice(row);
            }
            return;
        }
        self.blit_rgb_scaled(dx, dy, dw, dh, sw, sh, src);
        let mut pixels = Vec::with_capacity(w * h);
        for j in y..y1 {
            let start = j as usize * self.pw + x as usize;
            pixels.extend_from_slice(&self.px[start..start + w]);
        }
        let scaled = std::sync::Arc::new(Scaled { dims, input: src.to_vec(), pixels });
        self.scaled = Some(crate::memcap::Cached::new(&scaled, src.len() + w * h * 4));
    }

    pub(crate) fn camera(size: (usize, usize), w: usize, h: usize, rgb: &[u8]) -> Self {
        let mut screen = Self::new(size.0, size.1);
        screen.scaled_rgb((0, 0), (size.0 as i32, size.1 as i32), (w, h), rgb, true);
        screen
    }

    /// Copies an RGB picture (`sw` x `sh` bytes) scaled to the rectangle (dx, dy, dw, dh) of the layout with bilinear
    /// filtering, at as many pixels as the canvas has there (a picture of 2048 columns fills a canvas of scale 2.56 pixel
    /// for pixel).
    pub fn blit_rgb_scaled(&mut self, dx: i32, dy: i32, dw: i32, dh: i32, sw: usize, sh: usize, src: &[u8]) {
        self.scaled_rgb((dx, dy), (dw, dh), (sw, sh), src, false);
    }

    fn scaled_rgb(&mut self, (dx, dy): (i32, i32), (dw, dh): (i32, i32), (sw, sh): (usize, usize), src: &[u8], parallel: bool) {
        if sw == 0 || sh == 0 || dw <= 0 || dh <= 0 || src.len() < sw * sh * 3 {
            return;
        }
        let (dx, dy, dw, dh) = (self.sx(dx), self.sy(dy), self.sx(dx + dw) - self.sx(dx), self.sy(dy + dh) - self.sy(dy));
        let fx = sw as f32 / dw as f32;
        let fy = sh as f32 / dh as f32;
        let (x0, x1) = (dx.max(self.pclip[0]), (dx + dw).min(self.pclip[2]));
        let (y0, y1) = (dy.max(self.pclip[1]), (dy + dh).min(self.pclip[3]));
        if x0 >= x1 || y0 >= y1 { return; }
        if (dw, dh) == (sw as i32, sh as i32) {
            self.copy_rgb(x0, y0, x1, y1, x0 - dx, y0 - dy, sw, src);
            return;
        }
        let columns: Vec<_> = (x0..x1).map(|x| {
            let sx = ((x - dx) as f32 + 0.5) * fx - 0.5;
            let (ix, tx) = (sx.floor(), sx - sx.floor());
            ((ix as i32).clamp(0, sw as i32 - 1) as usize, (ix as i32 + 1).clamp(0, sw as i32 - 1) as usize, tx)
        }).collect();
        let expand = |y: usize, line: &mut [[f32; 3]]| {
            let row = &src[y * sw * 3..][..sw * 3];
            for (dst, &(xa, xb, tx)) in line.iter_mut().zip(&columns) {
                for (k, out) in dst.iter_mut().enumerate() {
                    let a = row[xa * 3 + k] as f32;
                    *out = a + (row[xb * 3 + k] as f32 - a) * tx;
                }
            }
        };
        // Enlarging a small camera or the menu reuses the same two horizontal interpolations for many rows.
        let stride = self.pw;
        let draw = |first: usize, band: &mut [Color]| {
            let mut top = vec![[0.0; 3]; columns.len()];
            let mut bottom = vec![[0.0; 3]; columns.len()];
            let mut last = None;
            for (offset, row) in band.chunks_exact_mut(stride).enumerate() {
                let y = y0 + (first + offset) as i32;
                let sy = ((y - dy) as f32 + 0.5) * fy - 0.5;
                let (iy, ty) = (sy.floor(), sy - sy.floor());
                let (ya, yb) = ((iy as i32).clamp(0, sh as i32 - 1) as usize, (iy as i32 + 1).clamp(0, sh as i32 - 1) as usize);
                if last != Some((ya, yb)) {
                    if last.is_some_and(|(_, prev)| prev == ya) {
                        std::mem::swap(&mut top, &mut bottom);
                    } else {
                        expand(ya, &mut top);
                    }
                    expand(yb, &mut bottom);
                    last = Some((ya, yb));
                }
                for ((dst, a), b) in row[x0 as usize..x1 as usize].iter_mut().zip(&top).zip(&bottom) {
                    let channel = |k: usize| (a[k] + (b[k] - a[k]) * ty + 0.5) as u8;
                    *dst = rgb(channel(0), channel(1), channel(2));
                }
            }
        };
        let rows = &mut self.px[y0 as usize * stride..y1 as usize * stride];
        if parallel {
            use rayon::prelude::*;
            rows.par_chunks_mut(stride * 32).enumerate().for_each(|(i, band)| draw(i * 32, band));
        } else {
            draw(0, rows);
        }
    }

    fn copy_rgb(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, sx: i32, sy: i32, sw: usize, src: &[u8]) {
        let n = (x1 - x0) as usize;
        for y in y0..y1 {
            let start = y as usize * self.pw + x0 as usize;
            let from = ((sy + y - y0) as usize * sw + sx as usize) * 3;
            let row = &src[from..from + 3 * n];
            for (dst, p) in self.px[start..start + n].iter_mut().zip(row.chunks_exact(3)) {
                *dst = rgb(p[0], p[1], p[2]);
            }
        }
    }

    pub(crate) fn blit_region(&mut self, dx: i32, dy: i32, size: (i32, i32), sw: usize, sh: usize, sx: i32, sy: i32, src: &[u8]) {
        let (x, y, w, h) = (self.sx(dx), self.sy(dy), size.0, size.1);
        let x0 = x.max(self.pclip[0]).max(x - sx);
        let y0 = y.max(self.pclip[1]).max(y - sy);
        let x1 = (x + w).min(self.pclip[2]).min(x + sw as i32 - sx);
        let y1 = (y + h).min(self.pclip[3]).min(y + sh as i32 - sy);
        if x0 < x1 && y0 < y1 {
            self.copy_rgb(x0, y0, x1, y1, x0 - x + sx, y0 - y + sy, sw, src);
        }
    }

    /// The pixels as RGB bytes, `pw` x `ph` of them.
    pub fn to_rgb(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.pw * self.ph * 3);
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
    fn large_overlays_and_scaled_camera_rows_match_per_pixel_blending() {
        let (w, h) = (31, 23);
        let source: Vec<u8> = (0..w * h * 3).map(|k| ((k * 73) ^ (k / 7)) as u8).collect();
        for (dw, dh) in [(321, 240), (127, 123), (98, 75), (13, 8)] {
            let mut frame = Canvas::camera((dw, dh), w, h, &source);
            let mut reference = frame.px.clone();
            for (i, dst) in reference.iter_mut().enumerate() {
                let axis = |x: usize, n: usize, m: usize| {
                    let pos = ((x as f32 + 0.5) * (n as f32 / m as f32) - 0.5).clamp(0.0, n as f32 - 1.0);
                    (pos as usize, (pos as usize + 1).min(n - 1), pos.fract())
                };
                let (xa, xb, tx) = axis(i % dw, w, dw);
                let (ya, yb, ty) = axis(i / dw, h, dh);
                let channel = |k: usize| {
                    let input = |x: usize, y: usize| source[(y * w + x) * 3 + k] as f32;
                    let blend = |y| input(xa, y) + (input(xb, y) - input(xa, y)) * tx;
                    (blend(ya) + (blend(yb) - blend(ya)) * ty + 0.5) as u8
                };
                *dst = rgb(channel(0), channel(1), channel(2));
            }
            assert!(reference == frame.px);
            for (colour, alpha) in [(pal::BLACK, 0.6), (pal::AMBER, 0.55), (pal::RED, 0.12)] {
                frame.fill_rect_alpha(0, 0, dw as i32, dh as i32, colour, alpha);
                for p in &mut reference { *p = mix(*p, colour, alpha); }
                assert!(reference == frame.px);
            }
        }
    }

    #[test]
    fn background_resizing_of_a_fixed_2048_camera_matches_the_fullscreen_pixels() {
        let (w, h) = (2048, 1075);
        let source: Vec<u8> = (0..w * h * 3).map(|k| ((k * 19) ^ ((k / w) * 55)) as u8).collect();
        for (dw, dh) in [(2400, 1260), (1440, 756), (2048, 1075), (801, 421)] {
            let frame = Canvas::camera((dw, dh), w, h, &source);
            let mut original = Canvas::new(dw, dh);
            original.blit_rgb_scaled(0, 0, dw as i32, dh as i32, w, h, &source);
            assert!(frame.px == original.px);
            assert_eq!(frame.px.len(), dw * dh);
        }
    }

    #[test]
    fn reusing_a_scaled_frame_matches_interpolation_and_honours_clipping_and_edits() {
        let mut input: Vec<u8> = (0..35 * 17 * 3).map(|k| (k * 73) as u8).collect();
        let mut cached = Canvas::new(240, 180);
        let mut fresh = Canvas::new(240, 180);
        for size in [1.0, 1.0, 1.28, 2.56] {
            for c in [&mut fresh, &mut cached] {
                c.set_scale(size);
                c.px.fill(0);
            }
            cached.blit_camera(3, 5, 200, 150, 35, 17, &input);
            fresh.blit_rgb_scaled(3, 5, 200, 150, 35, 17, &input);
            assert!(cached.px == fresh.px);
            cached.px.fill(0);
            cached.blit_camera(3, 5, 200, 150, 35, 17, &input);
            assert!(cached.px == fresh.px);
            input[400] ^= 128;
            cached.blit_camera(3, 5, 200, 150, 35, 17, &input);
            assert!(cached.px != fresh.px);
            fresh.blit_rgb_scaled(3, 5, 200, 150, 35, 17, &input);
            assert!(cached.px == fresh.px);
        }
        let mut clipped = Canvas::new(20, 12);
        clipped.set_clip(2, 1, 10, 7);
        clipped.blit_camera(-4, -2, 35, 17, 35, 17, &input);
        for y in 0..12 {
            for x in 0..20 {
                let k = ((y + 2) * 35 + x + 4) * 3;
                let value = if (2..12).contains(&x) && (1..8).contains(&y) { rgb(input[k], input[k + 1], input[k + 2]) } else { pal::BG };
                assert_eq!(clipped.px[y * 20 + x], value);
            }
        }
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

    /// A canvas of a window larger than the layout draws at its own pixels: boxes, lines and discs at the finer pixels, the
    /// layout (and what the tests of the layout see) as it was.
    #[test]
    fn a_scaled_canvas_draws_the_layout_at_its_own_pixels() {
        let mut c = Canvas::new(W, H);
        c.set_scale(2.0);
        assert_eq!((c.pw, c.ph, c.px.len(), c.bytes().len()), (1600, 1200, 1600 * 1200, 1600 * 1200 * 4));
        c.fill_rect(10, 10, 5, 5, pal::GREEN);
        let at = |c: &Canvas, x: usize, y: usize| c.px[y * c.pw + x];
        assert!(at(&c, 20, 20) == pal::GREEN && at(&c, 29, 29) == pal::GREEN && at(&c, 30, 30) != pal::GREEN && at(&c, 19, 19) != pal::GREEN);
        // a line is as thick as a pixel of the layout, and its steps are those of the canvas
        c.line(100, 100, 300, 101, pal::RED);
        let rows: Vec<usize> = (195..215).filter(|&y| at(&c, 400, y) == pal::RED).collect();
        assert_eq!(rows.len(), 2, "{:?}", rows);
        // the clip is the clip of the layout
        c.set_clip(50, 50, 10, 10);
        c.fill_rect(0, 0, 100, 100, pal::CYAN);
        assert!(at(&c, 100, 100) == pal::CYAN && at(&c, 119, 119) == pal::CYAN && at(&c, 120, 120) != pal::CYAN && at(&c, 99, 99) != pal::CYAN);
        c.reset_clip();
        c.disc(400, 300, 3, pal::AMBER);
        let lit = c.px.iter().filter(|p| **p == pal::AMBER).count();
        assert!((100..200).contains(&lit), "a disc of radius 3.5 pixels of the layout, 7 of the canvas: {}", lit);
        // back to the layout's own pixels
        c.set_scale(1.0);
        assert_eq!((c.pw, c.ph, c.px.len()), (W, H, W * H));
        c.set_scale(f32::NAN);
        assert_eq!(c.scale(), 1.0);
    }

    /// Text on a scaled canvas is drawn in the outline font inside the cells of the bitmap font, and the layout that the
    /// tests check is the same at every scale.
    #[test]
    fn text_on_a_scaled_canvas_is_drawn_in_the_outline_font_in_the_cells_of_the_layout() {
        let draw = |scale: f32| {
            let mut c = Canvas::new(W, H);
            c.set_scale(scale);
            c.marks = Some(Vec::new());
            c.text(100, 200, "Gale 13.5 km ΔT°", pal::TEXT, &SMALL, 1);
            c.text(100, 300, "MARS", pal::AMBER, &LARGE, 2);
            c
        };
        let (one, hd) = (draw(1.0), draw(2.56));
        assert_eq!(one.marks, hd.marks, "the same layout");
        let ink = |c: &Canvas, col: Color| {
            let mut b = [i32::MAX, i32::MAX, i32::MIN, i32::MIN];
            for (i, p) in c.px.iter().enumerate() {
                if *p != pal::BG && unpack(*p).iter().zip(unpack(col)).all(|(a, b)| (*a as i32 - b as i32).abs() < 120) {
                    let (x, y) = ((i % c.pw) as i32, (i / c.pw) as i32);
                    b = [b[0].min(x), b[1].min(y), b[2].max(x + 1), b[3].max(y + 1)];
                }
            }
            b
        };
        let small = ink(&hd, pal::TEXT);
        let cells = [hd.sx(100), hd.sy(200), hd.sx(100 + 16 * 6), hd.sy(200 + 13)];
        assert!(small[0] >= cells[0] && small[1] >= cells[1] - 2 && small[2] <= cells[2] && small[3] <= cells[3] + 2, "{:?} in {:?}", small, cells);
        assert!(small[2] - small[0] > 200, "the ink spans the text: {:?}", small);
        let large = ink(&hd, pal::AMBER);
        assert!(large[0] >= hd.sx(100) && large[2] <= hd.sx(100 + 4 * 20) && large[3] - large[1] > 60, "{:?}", large);
        // the outline font has more levels than on and off: its edges are smooth
        let levels: std::collections::HashSet<Color> = hd.px.iter().copied().filter(|p| *p != pal::BG).collect();
        assert!(levels.len() > 20, "{} colours", levels.len());
    }

    /// A camera picture of as many pixels as its place on a scaled canvas has is copied pixel for pixel: 2048x1075 into the
    /// 800x420 of the layout at the scale of a 2048x1536 window.
    #[test]
    fn a_picture_of_the_pixels_of_a_scaled_canvas_is_copied_pixel_for_pixel() {
        let mut c = Canvas::new(W, H);
        c.set_scale(2.56);
        let (pw, ph) = (2048usize, 1075usize);
        let src: Vec<u8> = (0..pw * ph * 3).map(|i| (i * 7 % 251) as u8).collect();
        c.blit_rgb_scaled(0, 42, 800, 420, pw, ph, &src);
        let (x0, y0) = (c.sx(0) as usize, c.sy(42) as usize);
        assert_eq!((c.sx(800) - c.sx(0), c.sy(462) - c.sy(42)), (2048, 1075));
        for (x, y) in [(0, 0), (1, 0), (2047, 1074), (1000, 500), (333, 777)] {
            let i = (y * pw + x) * 3;
            assert_eq!(unpack(c.px[(y0 + y) * c.pw + x0 + x]), [src[i], src[i + 1], src[i + 2]], "{} {}", x, y);
        }
    }
}
