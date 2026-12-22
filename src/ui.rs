//! Input events and small widgets of the user interface. Nothing here knows about SDL, so every screen can be driven by
//! scripted events and drawn into an off-screen canvas (headless screenshots and tests).

use crate::gfx::{pal, Align, Canvas, Color, SMALL};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Up,
    Down,
    Left,
    Right,
    PageUp,
    PageDown,
    Home,
    End,
    Enter,
    Escape,
    Tab,
    Backspace,
    Delete,
    Space,
    F(u8),
    /// A printable key, lower case ("a", "5", "+", "[").
    Char(char),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mods {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
}

impl Mods {
    pub const NONE: Mods = Mods { shift: false, ctrl: false, alt: false };
    pub const SHIFT: Mods = Mods { shift: true, ctrl: false, alt: false };
    pub const CTRL: Mods = Mods { shift: false, ctrl: true, alt: false };

    /// These modifiers and those that are held down as well.
    pub fn with(self, held: Mods) -> Mods {
        Mods { shift: self.shift || held.shift, ctrl: self.ctrl || held.ctrl, alt: self.alt || held.alt }
    }

    /// How far a step of a key or a click goes: Shift is the coarse step, Ctrl the finest, no modifier the fine one.
    pub fn pace(self) -> Pace {
        if self.shift {
            Pace::Coarse
        } else if self.ctrl {
            Pace::Fine
        } else {
            Pace::Normal
        }
    }
}

/// The size of one step of a value that is adjusted by keys or clicks. The plain step is small, since the game is slow
/// anyway (the light needs minutes to cross to Earth); Shift makes the coarse step, which is what a plain key made before,
/// and Ctrl one that is a tenth of the plain one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pace {
    Fine,
    Normal,
    Coarse,
}

impl Pace {
    /// One of three values, by the pace: `fine`, `normal` or `coarse`.
    pub fn pick<T>(self, fine: T, normal: T, coarse: T) -> T {
        match self {
            Pace::Fine => fine,
            Pace::Normal => normal,
            Pace::Coarse => coarse,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Ev {
    /// The modifier keys that are held down now (a click or the wheel has no modifiers of its own).
    Mods(Mods),
    Key(Key, Mods),
    /// Typed characters (used while a text field has the focus).
    Text(String),
    /// `button`: 1 left, 2 middle, 3 right.
    Click { x: i32, y: i32, button: u8 },
    Release { x: i32, y: i32, button: u8 },
    Move { x: i32, y: i32 },
    Wheel { x: i32, y: i32, dy: i32 },
    Quit,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Rect {
        Rect { x, y, w, h }
    }

    pub fn contains(&self, px: i32, py: i32) -> bool {
        px >= self.x && py >= self.y && px < self.x + self.w && py < self.y + self.h
    }

    pub fn inset(&self, d: i32) -> Rect {
        Rect { x: self.x + d, y: self.y + d, w: (self.w - 2 * d).max(0), h: (self.h - 2 * d).max(0) }
    }

    pub fn right(&self) -> i32 {
        self.x + self.w
    }

    pub fn bottom(&self) -> i32 {
        self.y + self.h
    }
}

/// What a click on a registered region does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Act {
    /// Behaves exactly like pressing the key.
    Key(Key, Mods),
    /// A row of a list: (list id, index).
    Row(u16, usize),
    /// A drawing area (map, chart, picture) that wants the click position.
    Area(u16),
}

#[derive(Clone, Copy, Debug)]
pub struct Hit {
    pub rect: Rect,
    pub act: Act,
}

/// The clickable regions of the frame being drawn, rebuilt on every draw.
#[derive(Default)]
pub struct Ui {
    pub hits: Vec<Hit>,
    pub mouse: (i32, i32),
}

impl Ui {
    pub fn clear(&mut self) {
        self.hits.clear();
    }

    pub fn add(&mut self, rect: Rect, act: Act) {
        self.hits.push(Hit { rect, act });
    }

    /// The topmost region under a point.
    pub fn at(&self, x: i32, y: i32) -> Option<Hit> {
        self.hits.iter().rev().find(|h| h.rect.contains(x, y)).copied()
    }

    pub fn hovered(&self, r: Rect) -> bool {
        r.contains(self.mouse.0, self.mouse.1)
    }

    /// A push button; `active` shows it as selected.
    pub fn button(&mut self, c: &mut Canvas, r: Rect, label: &str, act: Act, active: bool) {
        let hot = self.hovered(r);
        let (bg, fg) = if active {
            (pal::AMBER, pal::BLACK)
        } else if hot {
            (pal::BORDER, pal::WHITE)
        } else {
            (pal::PANEL2, pal::TEXT)
        };
        c.fill_rect(r.x, r.y, r.w, r.h, bg);
        c.frame(r.x, r.y, r.w, r.h, if active { pal::AMBER } else { pal::BORDER });
        let cols = ((r.w - 4) / SMALL.w as i32).max(1) as usize;
        let text = ellipsize(label, cols);
        c.text_aligned(r.x + r.w / 2, r.y + (r.h - SMALL.h as i32) / 2, &text, fg, &SMALL, 1, Align::Center);
        self.add(r, act);
    }
}

/// Fits text into `cols` characters, ending with "~" when it was cut.
pub fn ellipsize(s: &str, cols: usize) -> String {
    if s.chars().count() <= cols {
        return s.to_string();
    }
    let mut out: String = s.chars().take(cols.saturating_sub(1)).collect();
    out.push('~');
    out
}

/// Word-wraps text to lines of at most `cols` characters (long words are cut).
pub fn wrap(text: &str, cols: usize) -> Vec<String> {
    let cols = cols.max(1);
    let mut lines = Vec::new();
    let mut cur = String::new();
    for word in text.split_whitespace() {
        let mut word: String = word.to_string();
        while word.chars().count() > cols {
            if !cur.is_empty() {
                lines.push(std::mem::take(&mut cur));
            }
            let head: String = word.chars().take(cols).collect();
            word = word.chars().skip(cols).collect();
            lines.push(head);
        }
        let need = if cur.is_empty() { 0 } else { 1 } + word.chars().count();
        if cur.chars().count() + need > cols && !cur.is_empty() {
            lines.push(std::mem::take(&mut cur));
        }
        if !cur.is_empty() {
            cur.push(' ');
        }
        cur.push_str(&word);
    }
    if !cur.is_empty() {
        lines.push(cur);
    }
    lines
}

pub fn panel(c: &mut Canvas, r: Rect, title: &str) {
    c.fill_rect(r.x, r.y, r.w, r.h, pal::PANEL);
    c.frame(r.x, r.y, r.w, r.h, pal::BORDER);
    if !title.is_empty() {
        let w = SMALL.width_of(title, 1) as i32 + 8;
        c.fill_rect(r.x + 6, r.y - 1, w, 3, pal::PANEL);
        c.text(r.x + 10, r.y - 6, title, pal::CYAN, &SMALL, 1);
    }
}

/// A horizontal bar filled to `frac` (0..1).
pub fn bar(c: &mut Canvas, r: Rect, frac: f32, col: Color) {
    c.fill_rect(r.x, r.y, r.w, r.h, pal::BG);
    c.frame(r.x, r.y, r.w, r.h, pal::BORDER);
    let fw = ((r.w - 2) as f32 * frac.clamp(0.0, 1.0)).round() as i32;
    c.fill_rect(r.x + 1, r.y + 1, fw, r.h - 2, col);
}

/// A line of text: dim label on the left, value on the right of the label column.
pub fn label_value(c: &mut Canvas, x: i32, y: i32, label: &str, value: &str, value_col: Color, label_w: i32) {
    c.text(x, y, label, pal::DIM, &SMALL, 1);
    c.text(x + label_w, y, value, value_col, &SMALL, 1);
}

/// A single-line editable text.
#[derive(Clone, Debug, Default)]
pub struct TextField {
    pub text: String,
    /// Caret position in characters.
    pub cursor: usize,
    pub max: usize,
}

impl TextField {
    pub fn new(text: &str, max: usize) -> TextField {
        let mut t = TextField { text: String::new(), cursor: 0, max };
        t.set(text);
        t
    }

    pub fn set(&mut self, text: &str) {
        self.text = text.chars().filter(|c| !c.is_control()).take(self.max).collect();
        self.cursor = self.text.chars().count();
    }

    fn byte_at(&self, chars: usize) -> usize {
        self.text.char_indices().nth(chars).map_or(self.text.len(), |(i, _)| i)
    }

    pub fn insert(&mut self, s: &str) {
        for ch in s.chars().filter(|c| !c.is_control()) {
            if self.text.chars().count() >= self.max {
                break;
            }
            let at = self.byte_at(self.cursor);
            self.text.insert(at, ch);
            self.cursor += 1;
        }
    }

    /// Editing keys; true when the key was used.
    pub fn key(&mut self, k: Key) -> bool {
        let len = self.text.chars().count();
        match k {
            Key::Left => self.cursor = self.cursor.saturating_sub(1),
            Key::Right => self.cursor = (self.cursor + 1).min(len),
            Key::Home => self.cursor = 0,
            Key::End => self.cursor = len,
            Key::Backspace => {
                if self.cursor > 0 {
                    let at = self.byte_at(self.cursor - 1);
                    self.text.remove(at);
                    self.cursor -= 1;
                }
            }
            Key::Delete => {
                if self.cursor < len {
                    let at = self.byte_at(self.cursor);
                    self.text.remove(at);
                }
            }
            _ => return false,
        }
        true
    }

    pub fn draw(&self, c: &mut Canvas, r: Rect, focused: bool, valid: bool) {
        let border = if focused { pal::AMBER } else if valid { pal::BORDER } else { pal::RED };
        c.fill_rect(r.x, r.y, r.w, r.h, pal::BG);
        c.frame(r.x, r.y, r.w, r.h, border);
        let cols = ((r.w - 8) / SMALL.w as i32).max(1) as usize;
        let total = self.text.chars().count();
        // keep the caret visible by scrolling the text
        let first = if self.cursor >= cols { self.cursor + 1 - cols } else { 0 };
        let shown: String = self.text.chars().skip(first).take(cols).collect();
        let ty = r.y + (r.h - SMALL.h as i32) / 2;
        c.text(r.x + 4, ty, &shown, if valid { pal::TEXT } else { pal::RED }, &SMALL, 1);
        if focused {
            let cx = r.x + 4 + (self.cursor.saturating_sub(first)) as i32 * SMALL.w as i32;
            c.fill_rect(cx, ty - 1, 2, SMALL.h as i32 + 1, pal::AMBER);
        }
        if first > 0 || total > first + cols {
            c.text(r.right() - 8, ty, if total > first + cols { ">" } else { "<" }, pal::DIM, &SMALL, 1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rect_contains_is_half_open() {
        let r = Rect::new(10, 20, 5, 4);
        assert!(r.contains(10, 20) && r.contains(14, 23));
        assert!(!r.contains(15, 20) && !r.contains(10, 24) && !r.contains(9, 20));
        assert_eq!(r.inset(1), Rect::new(11, 21, 3, 2));
        assert_eq!(r.inset(10).w, 0);
    }

    #[test]
    fn the_topmost_hit_wins() {
        let mut ui = Ui::default();
        ui.add(Rect::new(0, 0, 100, 100), Act::Area(1));
        ui.add(Rect::new(10, 10, 20, 20), Act::Key(Key::Enter, Mods::NONE));
        assert_eq!(ui.at(15, 15).unwrap().act, Act::Key(Key::Enter, Mods::NONE));
        assert_eq!(ui.at(50, 50).unwrap().act, Act::Area(1));
        assert!(ui.at(150, 50).is_none());
        ui.clear();
        assert!(ui.at(15, 15).is_none());
    }

    #[test]
    fn text_field_edits_by_characters() {
        let mut t = TextField::new("12°30'", 10);
        assert_eq!(t.cursor, 6);
        t.key(Key::Left);
        t.key(Key::Left);
        t.insert("5");
        assert_eq!(t.text, "12°350'");
        t.key(Key::Backspace);
        t.key(Key::Backspace);
        assert_eq!(t.text, "12°0'");
        t.key(Key::Home);
        t.key(Key::Delete);
        assert_eq!(t.text, "2°0'");
        t.key(Key::End);
        t.insert("\n\t7");
        assert_eq!(t.text, "2°0'7");
        t.insert("0123456789");
        assert_eq!(t.text.chars().count(), 10);
        assert!(!t.key(Key::Enter));
        t.set("long long long long");
        assert_eq!(t.text.chars().count(), 10);
    }

    #[test]
    fn wrapping_and_ellipsis() {
        assert_eq!(wrap("aaa bbb ccc", 7), vec!["aaa bbb", "ccc"]);
        assert_eq!(wrap("abcdefghij", 4), vec!["abcd", "efgh", "ij"]);
        assert!(wrap("", 5).is_empty());
        assert_eq!(ellipsize("short", 10), "short");
        assert_eq!(ellipsize("a long sentence", 6), "a lon~");
    }

    #[test]
    fn widgets_draw_inside_their_rectangles() {
        let mut c = Canvas::new(200, 100);
        let mut ui = Ui::default();
        let r = Rect::new(10, 10, 60, 16);
        ui.button(&mut c, r, "Send", Act::Key(Key::Enter, Mods::NONE), false);
        assert_eq!(ui.hits.len(), 1);
        assert_ne!(c.get(12, 12), pal::BG);
        assert_eq!(c.get(100, 80), pal::BG);
        bar(&mut c, Rect::new(10, 40, 100, 8), 0.5, pal::GREEN);
        assert_eq!(c.get(30, 44), pal::GREEN);
        assert_eq!(c.get(90, 44), pal::BG);
    }
}
