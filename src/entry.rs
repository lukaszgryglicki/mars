//! Typed entry of numbers. The keys and the buttons of the console change a value by tiny steps (the game is slow, so a step
//! is small), which is a long way to a value that is far off: this dialog takes the value as text instead. It opens with E
//! on the camera (the aim and the field of view), the map (its scale and centre), the commands (the speed limit) and the
//! charts (the window), and on a number of the settings (E, Enter or its TYPE button). The parameters of the world (random
//! level, radio level, max slope) open only in a game that was started with `--allow-params-edit`, like every other way
//! of changing them.

use crate::chaos::{Chaos, MAX_LEVEL};
use crate::game::{CameraView, Game, Page, CHART_WINDOW_MAX_S, CHART_WINDOW_MIN_S, MAX_SPEED_KMH, MIN_SPEED_KMH};
use crate::gfx::*;
use crate::mapview::{MAX_EXTENT_KM, MIN_EXTENT_KM};
use crate::pages::{big, txt, txt_r, LIST_ENTRY};
use crate::panels::{LOCKED_TEXT, ROW_DETAIL, ROW_RADIO, ROW_RANDOM, ROW_SLOPE, ROW_VOLUME};
use crate::prefs::{level_text, Prefs};
use crate::radio;
use crate::rover::{SLOPE_MAX_DEG, SLOPE_MIN_DEG};
use crate::ui::*;
use crate::util::*;

/// Characters of a typed number.
const FIELD_CHARS: usize = 24;
const BOX_W: i32 = 460;
/// The height of a field with its label.
const FIELD_H: i32 = 42;
/// What a message about the way to type says when the page has nothing to type.
pub const NOTHING_TO_TYPE: &str = "E types a value: on the camera, the map, the commands, the charts, and on a number of the settings";

/// What a dialog types.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    Random,
    Radio,
    Slope,
    Detail,
    Volume,
    /// The azimuth, the elevation and the field of view of the camera.
    Aim,
    /// The speed limit of the next drive.
    Speed,
    /// The scale of the map and the place at its centre.
    Map,
    /// The length of the time that a chart shows.
    Window,
}

impl Target {
    pub fn title(self) -> &'static str {
        match self {
            Target::Random => "RANDOM LEVEL",
            Target::Radio => "RADIO LEVEL",
            Target::Slope => "MAX SLOPE",
            Target::Detail => "USEFUL VIEW TIME",
            Target::Volume => "SOUND VOLUME",
            Target::Aim => "CAMERA AIM",
            Target::Speed => "SPEED LIMIT AND CAMERA MAST",
            Target::Map => "MAP SCALE AND CENTRE",
            Target::Window => "CHART WINDOW",
        }
    }

    fn note(self) -> &'static str {
        match self {
            Target::Random => "0 is the same world every time, 1 the default, 2 the most random.",
            Target::Radio => "0 is an ideal link, 1 the game as it was made, 2 a rescue mode.",
            Target::Slope => "The steepest climb on loose sand: 4 hard, 14 default, 60 extreme.",
            Target::Detail => "0 draws every frame at full detail. Longer times filter more motion. Default 2 seconds.",
            Target::Volume => "Percent of the full volume.",
            Target::Aim => "Where the camera looks and how wide: a narrow view is a telescope.",
            Target::Speed => "The limit of the next drive command (V sends it), the height of the next mast command (M).",
            Target::Map => "Kilometres across the height of the map, and the place at its centre.",
            Target::Window => "How much time the chart shows, and how far before the newest sample it ends.",
        }
    }

    /// What the number of a row of the settings types, if it is one that can be typed.
    pub fn of_row(row: usize) -> Option<Target> {
        match row {
            ROW_RANDOM => Some(Target::Random),
            ROW_RADIO => Some(Target::Radio),
            ROW_SLOPE => Some(Target::Slope),
            ROW_DETAIL => Some(Target::Detail),
            ROW_VOLUME => Some(Target::Volume),
            _ => None,
        }
    }

    /// What E types on a page (`row` is the selected row of the settings).
    pub fn of_page(page: Page, row: usize) -> Option<Target> {
        match page {
            Page::Camera => Some(Target::Aim),
            Page::Map => Some(Target::Map),
            Page::Commands => Some(Target::Speed),
            Page::Charts => Some(Target::Window),
            Page::Settings => Target::of_row(row),
            _ => None,
        }
    }
}

/// A typed number: digits with a point (or a comma), a sign and an exponent, and nothing else, so no NaN or infinity.
pub fn parse_number(text: &str) -> Option<f64> {
    let t = text.trim().replace(',', ".");
    if t.is_empty() || !t.chars().all(|c| c.is_ascii_digit() || matches!(c, '.' | '-' | '+' | 'e' | 'E')) {
        return None;
    }
    t.parse::<f64>().ok().filter(|v| v.is_finite())
}

/// One number of a dialog.
#[derive(Clone, Debug)]
pub struct Field {
    pub label: &'static str,
    pub unit: &'static str,
    /// What the number can be, in words: "from 0 to 2".
    pub range: String,
    pub text: TextField,
    /// The text it had when the dialog opened.
    start: String,
    /// The value it had, unrounded: what a field that was not touched keeps.
    base: f64,
    /// The numbers that are accepted.
    lo: f64,
    hi: f64,
    /// Zero is accepted besides the range (the whole planet, all the history).
    zero_ok: bool,
    /// The first key that is typed replaces the text, as if it were selected.
    pub fresh: bool,
    /// An angle: degrees, minutes and seconds with their marks may be typed besides a number (`units::parse_angle`).
    angle: bool,
}

impl Field {
    fn with_text(label: &'static str, unit: &'static str, start: String, base: f64, lo: f64, hi: f64) -> Field {
        let range = format!("from {} to {}", trim_num(lo, 4), trim_num(hi, 4));
        Field { label, unit, range, text: TextField::new(&start, FIELD_CHARS), start, base, lo, hi, zero_ok: false, fresh: false, angle: false }
    }

    /// An angle in degrees, written in the style of the field of view (`Units::fov`); it takes a number of degrees or
    /// degrees, minutes and seconds ("36\"", "0 0 36", "1'30\"").
    fn angle(label: &'static str, base: f64, lo: f64, hi: f64, u: &crate::units::Units) -> Field {
        let unit = if u.fov_style() == crate::units::FovStyle::Dms { "deg min sec, or degrees" } else { "degrees, or deg min sec" };
        let mut f = Field::with_text(label, unit, u.fov(base), base, lo, hi);
        f.range = format!("from {} to {}", u.fov(lo), u.fov(hi));
        f.angle = true;
        f
    }

    /// A number that is shown with up to `decimals` decimals.
    fn number(label: &'static str, unit: &'static str, base: f64, decimals: usize, lo: f64, hi: f64) -> Field {
        Field::with_text(label, unit, trim_num(base, decimals), base, lo, hi)
    }

    /// A level, as the settings show it.
    fn level(label: &'static str, level: f32) -> Field {
        Field::with_text(label, "", level_text(level), level as f64, 0.0, MAX_LEVEL as f64)
    }

    /// Zero is a value too, and means `what`.
    fn or_zero(mut self, what: &str) -> Field {
        self.zero_ok = true;
        self.range = format!("0 ({}) or {}", what, self.range);
        self
    }

    /// The range is said in other words than the numbers that are accepted.
    fn said(mut self, range: &str) -> Field {
        self.range = range.to_string();
        self
    }

    pub fn changed(&self) -> bool {
        self.text.text.trim() != self.start
    }

    /// The typed value, or why it cannot be used. A field that was not touched is the value it had.
    pub fn value(&self) -> Result<f64, String> {
        if !self.changed() {
            return Ok(self.base);
        }
        let typed = if self.angle { crate::units::parse_angle(&self.text.text) } else { parse_number(&self.text.text) };
        typed
            .filter(|v| (self.lo..=self.hi).contains(v) || (self.zero_ok && *v == 0.0))
            .ok_or_else(|| format!("{}: type a number {}", self.label, self.range))
    }
}

/// What a key did to the dialog.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// It stays open.
    Open,
    /// The values are fine: apply them.
    Apply,
    Cancel,
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub target: Target,
    pub fields: Vec<Field>,
    pub focus: usize,
    /// Why the last Enter did not apply the values.
    pub error: Option<String>,
}

impl Entry {
    fn new(target: Target, fields: Vec<Field>) -> Entry {
        let mut e = Entry { target, fields, focus: 0, error: None };
        e.set_focus(0);
        e
    }

    /// Moves the focus to a field; what it holds is selected, so the next key typed replaces it.
    pub fn set_focus(&mut self, i: usize) {
        self.focus = i.min(self.fields.len().saturating_sub(1));
        if let Some(f) = self.fields.get_mut(self.focus) {
            f.fresh = !f.text.text.is_empty();
        }
    }

    /// Typed characters: only those of a number are taken (a comma is a decimal point), and in an angle the marks of
    /// degrees, minutes and seconds and the spaces between them.
    pub fn text(&mut self, s: &str) {
        let angle = self.fields.get(self.focus).is_some_and(|f| f.angle);
        let mark = |c: char| angle && matches!(c, ' ' | ':' | '\u{b0}' | '\'' | '"' | '\u{2032}' | '\u{2033}' | 'd' | 'D' | 'm' | 'M' | 's' | 'S');
        let clean: String = s.chars().filter(|&c| c.is_ascii_digit() || matches!(c, '.' | ',' | '-' | '+' | 'e' | 'E') || mark(c)).collect();
        let Some(f) = self.fields.get_mut(self.focus).filter(|_| !clean.is_empty()) else { return };
        if f.fresh {
            f.text.set("");
            f.fresh = false;
        }
        f.text.insert(&clean);
        self.error = None;
    }

    /// The values of all the fields, or the reason that one cannot be used.
    pub fn values(&self) -> Result<Vec<f64>, String> {
        self.fields.iter().map(Field::value).collect()
    }

    pub fn key(&mut self, k: Key, m: Mods) -> Outcome {
        let n = self.fields.len().max(1);
        match k {
            Key::Escape => return Outcome::Cancel,
            Key::Enter => match self.values() {
                Ok(_) => return Outcome::Apply,
                Err(e) => self.error = Some(e),
            },
            Key::Tab if m.shift => self.set_focus((self.focus + n - 1) % n),
            Key::Tab | Key::Down => self.set_focus((self.focus + 1) % n),
            Key::Up => self.set_focus((self.focus + n - 1) % n),
            Key::Backspace | Key::Delete | Key::Left | Key::Right | Key::Home | Key::End => {
                if let Some(f) = self.fields.get_mut(self.focus) {
                    // what is selected goes whole; moving the caret keeps the text
                    if f.fresh && matches!(k, Key::Backspace | Key::Delete) {
                        f.text.set("");
                    } else {
                        f.text.key(k);
                    }
                    f.fresh = false;
                }
                self.error = None;
            }
            _ => {}
        }
        Outcome::Open
    }
}

/// Opens the dialog for a target with the values the game has now. The parameters of the world say that they are locked
/// unless the game allows editing them, and there is no volume to type when there is no sound.
pub fn open(target: Target, g: &Game, prefs: &Prefs) -> Result<Entry, String> {
    let fields = match target {
        Target::Random | Target::Radio | Target::Slope | Target::Detail if !prefs.params_edit => return Err(LOCKED_TEXT.to_string()),
        Target::Volume if prefs.no_sound => return Err("there is no sound: the game was started with --no-sound".to_string()),
        Target::Random => vec![Field::level("RANDOM LEVEL", g.sim.chaos.level())],
        Target::Radio => vec![Field::level("RADIO LEVEL", prefs.radio)],
        Target::Slope => vec![Field::number("MAX SLOPE", "degrees", g.sim.max_slope(), 4, SLOPE_MIN_DEG, SLOPE_MAX_DEG)],
        Target::Detail => vec![Field::number("VIEW TIME", "seconds", prefs.detail_use_time_s, 2, 0.0, 60.0)],
        Target::Volume => vec![Field::number("SOUND VOLUME", "%", prefs.volume as f64 * 100.0, 1, 0.0, 100.0)],
        Target::Aim => {
            // as many decimals as the view needs: a pixel of the one second view is 0.0000004 degree
            let dec = g.cam.aim_decimals().max(5);
            vec![
                Field::number("AZIMUTH", "degrees", g.cam.az, dec, -3600.0, 3600.0).said("from 0 to 360, north is 0, east 90"),
                Field::number("ELEVATION", "degrees", g.cam.el, dec, g.cam.el_min, CameraView::EL_MAX),
                Field::angle("FIELD OF VIEW", g.cam.fov, CameraView::FOV_MIN, CameraView::FOV_MAX, &prefs.units),
            ]
        }
        Target::Speed => vec![
            Field::number("SPEED LIMIT", "km/h", g.speed_kmh, 2, MIN_SPEED_KMH, MAX_SPEED_KMH),
            Field::number("CAMERA MAST", "metres", g.mast_m, 2, 0.0, crate::sim::MAST_MAX_M),
        ],
        Target::Map => {
            let (lon, lat) = g.map.centre.unwrap_or_else(|| {
                let p = g.sim.view_pose();
                (p.lon, p.lat)
            });
            vec![
                Field::number("SCALE", "km across", g.map.extent_km, 4, MIN_EXTENT_KM, MAX_EXTENT_KM).or_zero("the whole planet"),
                Field::number("CENTRE LONGITUDE", "degrees east", wrap180(lon), 7, -360.0, 360.0).said("from -180 to 180"),
                Field::number("CENTRE LATITUDE", "degrees north", lat, 7, -90.0, 90.0),
            ]
        }
        Target::Window => {
            let all = crate::charts::history_s(g);
            let whole = g.chart.custom_s <= 0.0 && g.chart.window == crate::game::CHART_WINDOWS_S.len() - 1;
            let minutes = if whole { 0.0 } else { g.chart.window_s(all) / 60.0 };
            // the window ends this far back (0: at the newest sample); a moment before the oldest shows the oldest window
            let back_days = crate::charts::visible_span(g).map_or(0.0, |(_, end, _, last)| (last - end).max(0.0) / 86_400.0);
            vec![
                Field::number("WINDOW LENGTH", "minutes", minutes, 4, CHART_WINDOW_MIN_S / 60.0, CHART_WINDOW_MAX_S / 60.0).or_zero("all the history"),
                Field::number("BACK FROM THE NEWEST", "days", back_days, 4, 0.0, (all / 86_400.0).ceil().max(1.0)).said(&format!("from 0 (the newest) to {} (the oldest)", trim_num((all / 86_400.0).ceil().max(1.0), 0))),
            ]
        }
    };
    Ok(Entry::new(target, fields))
}

/// Applies the values of a dialog that `key` has accepted, and says what was done. A parameter of the world is refused again
/// when the game does not allow editing them (the dialog could have been opened before).
pub fn apply(e: &Entry, g: &mut Game, prefs: &mut Prefs) -> Result<String, String> {
    let v = e.values()?;
    if matches!(e.target, Target::Random | Target::Radio | Target::Slope | Target::Detail) && !prefs.params_edit {
        return Err(LOCKED_TEXT.to_string());
    }
    Ok(match e.target {
        Target::Random => {
            g.set_random_level(v[0] as f32);
            let level = g.sim.chaos.level();
            format!("random level {} ({})", level_text(level), Chaos::level_name(level))
        }
        Target::Radio => {
            prefs.radio = radio::clamp_level(v[0] as f32);
            format!("radio level {} ({})", level_text(prefs.radio), radio::name(prefs.radio))
        }
        Target::Slope => {
            g.set_max_slope(v[0]);
            format!("max slope {}\u{b0}", trim_num(g.sim.max_slope(), 4))
        }
        Target::Detail => {
            prefs.detail_use_time_s = v[0];
            format!("useful view time {:.2} seconds", v[0])
        }
        Target::Volume => {
            prefs.set_volume((v[0] / 100.0) as f32);
            if prefs.volume > 0.0 {
                prefs.muted = false;
            }
            format!("volume {}", prefs.volume_text())
        }
        Target::Aim => {
            // The camera can keep following a moving target while the dialog is open.
            let old = (g.cam.az, g.cam.el, g.cam.fov);
            if e.fields[0].changed() { g.cam.az = wrap360(v[0]); }
            if e.fields[1].changed() { g.cam.el = v[1].clamp(g.cam.el_min, CameraView::EL_MAX); }
            if e.fields[2].changed() { g.cam.fov = v[2].clamp(CameraView::FOV_MIN, CameraView::FOV_MAX); }
            if old != (g.cam.az, g.cam.el, g.cam.fov) { g.aim_entered(); }
            g.dirty = true;
            let dec = g.cam.aim_decimals();
            format!("camera AZ {}\u{b0} EL {}\u{b0} FOV {}", trim_num(g.cam.az, dec), trim_num(g.cam.el, dec), prefs.units.fov(g.cam.fov))
        }
        Target::Speed => {
            g.set_speed(v[0]);
            if e.fields[1].changed() {
                g.set_mast(v[1]);
                format!("camera mast {} m: M sends it to the rover", trim_num(g.mast_m, 2))
            } else {
                format!("speed limit {} km/h: V sends it to the rover", trim_num(g.speed_kmh, 2))
            }
        }
        Target::Map => {
            g.map.set_extent(v[0]);
            if e.fields[1].changed() || e.fields[2].changed() {
                g.map.centre = Some((wrap180(v[1]), v[2].clamp(-90.0, 90.0)));
            }
            if g.map.is_global() {
                "map: the whole planet".to_string()
            } else {
                format!("map {} km across", trim_num(g.map.extent_km, 4))
            }
        }
        Target::Window => {
            g.chart.set_window_s(v[0] * 60.0);
            g.chart.back_s = v[1] * 86_400.0;
            if g.chart.custom_s <= 0.0 && g.chart.window == crate::game::CHART_WINDOWS_S.len() - 1 {
                "chart window: all the history".to_string()
            } else {
                let back = crate::charts::visible_span(g).map_or(0.0, |(_, end, _, last)| last - end);
                let when = if back < 1.0 { "the newest samples".to_string() } else { format!("{} back", crate::units::fmt_duration(back)) };
                format!("chart window {}, ending {}", crate::units::fmt_duration(g.chart.window_s(0.0)), when)
            }
        }
    })
}

/// The dialog over the console, and its buttons and fields as regions to click.
pub fn draw(c: &mut Canvas, ui: &mut Ui, e: &Entry) {
    c.fill_rect_alpha(0, 0, W as i32, H as i32, pal::BLACK, 0.6);
    let n = e.fields.len() as i32;
    let b = Rect::new((W as i32 - BOX_W) / 2, (H as i32 - (128 + n * FIELD_H)) / 2 - 24, BOX_W, 128 + n * FIELD_H);
    c.fill_rect(b.x, b.y, b.w, b.h, pal::PANEL);
    c.frame(b.x, b.y, b.w, b.h, pal::AMBER);
    big(c, b.x + 14, b.y + 10, e.target.title(), pal::AMBER, 1, Align::Left);
    txt(c, b.x + 14, b.y + 30, e.target.note(), pal::DIM);
    for (i, f) in e.fields.iter().enumerate() {
        let y = b.y + 52 + i as i32 * FIELD_H;
        ui.add(Rect::new(b.x + 6, y - 2, b.w - 12, FIELD_H - 2), Act::Row(LIST_ENTRY, i));
        let focused = i == e.focus;
        txt(c, b.x + 14, y, f.label, if focused { pal::AMBER } else { pal::DIM });
        txt_r(c, b.right() - 14, y, &f.range, pal::DIM);
        let r = Rect::new(b.x + 14, y + 14, 200, 20);
        f.text.draw(c, r, focused, f.value().is_ok());
        if focused && f.fresh {
            let w = SMALL.width_of(&f.text.text, 1) as i32;
            c.fill_rect_alpha(r.x + 4, r.y + 3, w.min(r.w - 12), r.h - 6, pal::AMBER, 0.35);
        }
        txt(c, r.right() + 8, y + 18, f.unit, pal::TEXT);
    }
    let y = b.y + 52 + n * FIELD_H;
    if let Some(err) = &e.error {
        txt(c, b.x + 14, y, &ellipsize(err, 72), pal::RED);
    }
    txt(c, b.x + 14, y + 15, "Enter applies   Esc cancels   Tab: next value   a typed key replaces", pal::DIM);
    ui.button(c, Rect::new(b.x + 14, b.bottom() - 32, 120, 22), "APPLY  Enter", Act::Key(Key::Enter, Mods::NONE), false);
    ui.button(c, Rect::new(b.x + 140, b.bottom() - 32, 120, 22), "CANCEL  Esc", Act::Key(Key::Escape, Mods::NONE), false);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn typed(e: &mut Entry, s: &str) {
        e.text(s);
    }

    fn levels() -> Entry {
        Entry::new(Target::Radio, vec![Field::level("RADIO LEVEL", 1.0)])
    }

    #[test]
    fn a_typed_number_is_digits_a_point_or_comma_a_sign_and_an_exponent() {
        for (text, v) in [("0.002", 0.002), ("  7 ", 7.0), ("-12.5", -12.5), ("+3", 3.0), ("1,5", 1.5), ("2e-3", 0.002), ("1E2", 100.0), (".5", 0.5), ("5.", 5.0), ("0", 0.0)] {
            assert_eq!(parse_number(text), Some(v), "{:?}", text);
        }
        for text in ["", " ", "abc", "1.2.3", "--1", "e", "NaN", "inf", "infinity", "1e999", "1 2", "0x10", "12a", "\u{b0}", "1;2"] {
            assert_eq!(parse_number(text), None, "{:?}", text);
        }
    }

    #[test]
    fn typing_replaces_the_value_and_a_wrong_value_stays_in_the_dialog_with_the_reason() {
        let mut e = levels();
        assert_eq!((e.fields[0].text.text.as_str(), e.fields[0].fresh), ("1.000", true), "the value that is there is selected");
        typed(&mut e, "0,002");
        assert_eq!(e.fields[0].text.text, "0,002", "a comma is kept as typed and read as a decimal point");
        assert_eq!(e.key(Key::Enter, Mods::NONE), Outcome::Apply);
        assert_eq!(e.values(), Ok(vec![0.002]));

        // letters and other characters are not taken
        let mut e = levels();
        typed(&mut e, "ab c%");
        assert_eq!((e.fields[0].text.text.as_str(), e.fields[0].fresh), ("1.000", true), "nothing was typed, the selection stays");
        typed(&mut e, "1x.y5");
        assert_eq!(e.fields[0].text.text, "1.5");

        // far above the range (1.5e3): refused, with what the range is
        typed(&mut e, "e3");
        assert_eq!(e.key(Key::Enter, Mods::NONE), Outcome::Open);
        assert_eq!(e.error.as_deref(), Some("RADIO LEVEL: type a number from 0 to 2"));
        // typing goes on from the text and clears the complaint
        e.key(Key::Backspace, Mods::NONE);
        e.key(Key::Backspace, Mods::NONE);
        assert!(e.error.is_none());
        assert_eq!(e.key(Key::Enter, Mods::NONE), Outcome::Apply);
        assert_eq!(e.values(), Ok(vec![1.5]));
        // other nonsense
        for bad in ["-0.1", "2.0001", "1e3", "-", "e", ".", "1..2"] {
            let mut e = levels();
            typed(&mut e, bad);
            assert_eq!(e.key(Key::Enter, Mods::NONE), Outcome::Open, "{:?}", bad);
            assert!(e.error.is_some(), "{:?}", bad);
        }
        // both ends are in
        for good in ["0", "2", "2.000", "0.0", "1e-3"] {
            let mut e = levels();
            typed(&mut e, good);
            assert_eq!(e.key(Key::Enter, Mods::NONE), Outcome::Apply, "{:?}", good);
        }
        // escape cancels, whatever is typed
        let mut e = levels();
        typed(&mut e, "7");
        assert_eq!(e.key(Key::Escape, Mods::NONE), Outcome::Cancel);
    }

    #[test]
    fn the_selected_text_goes_whole_and_the_caret_keys_edit_what_is_there() {
        // Backspace on the selection clears it
        let mut e = levels();
        e.key(Key::Backspace, Mods::NONE);
        assert_eq!((e.fields[0].text.text.as_str(), e.fields[0].fresh), ("", false));
        typed(&mut e, "5");
        assert_eq!(e.fields[0].text.text, "5");
        // an arrow key keeps it, and edits are made in the middle
        let mut e = levels();
        e.key(Key::Left, Mods::NONE);
        assert_eq!((e.fields[0].text.text.as_str(), e.fields[0].fresh), ("1.000", false));
        e.key(Key::Home, Mods::NONE);
        e.key(Key::Delete, Mods::NONE);
        typed(&mut e, "0");
        assert_eq!(e.fields[0].text.text, "0.000");
        assert_eq!(e.values(), Ok(vec![0.0]));
        // a value that was not touched is the exact value that it had, not the rounded text
        let e = Entry::new(Target::Aim, vec![Field::number("FIELD OF VIEW", "degrees", 0.012345678, 5, 0.01, 180.0)]);
        assert_eq!(e.fields[0].text.text, "0.01235");
        assert_eq!(e.values(), Ok(vec![0.012345678]));
    }

    #[test]
    fn tab_moves_between_the_values_and_only_the_touched_ones_change() {
        let fields = vec![
            Field::number("AZIMUTH", "degrees", 123.456789, 5, -3600.0, 3600.0),
            Field::number("ELEVATION", "degrees", 12.5, 5, -45.0, 90.0),
            Field::number("FIELD OF VIEW", "degrees", 70.0, 5, 0.01, 180.0),
        ];
        let mut e = Entry::new(Target::Aim, fields);
        assert_eq!(e.focus, 0);
        e.key(Key::Tab, Mods::NONE);
        e.key(Key::Down, Mods::NONE);
        assert_eq!(e.focus, 2);
        e.key(Key::Tab, Mods::NONE);
        assert_eq!(e.focus, 0, "it goes round");
        e.key(Key::Tab, Mods::SHIFT);
        e.key(Key::Up, Mods::NONE);
        assert_eq!(e.focus, 1);
        typed(&mut e, "30");
        assert_eq!(e.fields.iter().map(Field::changed).collect::<Vec<_>>(), [false, true, false]);
        assert_eq!(e.values(), Ok(vec![123.456789, 30.0, 70.0]), "the others are as they were, to the last digit");
        // the value of another field is in range or not on its own: -50 is not an elevation
        e.set_focus(1);
        typed(&mut e, "-50");
        assert_eq!(e.key(Key::Enter, Mods::NONE), Outcome::Open);
        assert_eq!(e.error.as_deref(), Some("ELEVATION: type a number from -45 to 90"));
        // the value of the field that was left is still there when the focus comes back to it
        e.key(Key::Tab, Mods::NONE);
        e.key(Key::Tab, Mods::NONE);
        e.key(Key::Tab, Mods::NONE);
        assert_eq!(e.fields[1].text.text, "-50");
        assert!(e.fields[1].fresh, "and is selected again, to be replaced");
        // the focus never leaves the fields
        e.set_focus(99);
        assert_eq!(e.focus, 2);
    }

    #[test]
    fn the_field_of_view_is_typed_in_degrees_minutes_and_seconds_or_in_degrees_down_to_one_second() {
        let mut u = crate::units::Units::new();
        let aim = |u: &crate::units::Units| Entry::new(Target::Aim, vec![Field::number("AZIMUTH", "degrees", 10.0, 5, -3600.0, 3600.0), Field::angle("FIELD OF VIEW", 0.01, CameraView::FOV_MIN, CameraView::FOV_MAX, u)]);
        let e = aim(&u);
        assert_eq!(e.fields[1].text.text, "0\u{b0}00'36.0\"", "the field of view is written as the readouts write it");
        assert_eq!(e.fields[1].range, "from 0\u{b0}00'01.0\" to 180\u{b0}00'00.0\"");
        assert_eq!(e.values(), Ok(vec![10.0, 0.01]), "untouched, it keeps its exact value");
        for (text, want) in [("2\"", 2.0 / 3600.0), ("0 0 1.5", 1.5 / 3600.0), ("1'30\"", 1.5 / 60.0), ("1d 30m", 1.5), ("0.5", 0.5), ("1s", 1.0 / 3600.0), ("180", 180.0)] {
            let mut e = aim(&u);
            e.set_focus(1);
            typed(&mut e, text);
            assert_eq!(e.fields[1].text.text, text, "the marks and the spaces are taken in an angle");
            assert_eq!(e.key(Key::Enter, Mods::NONE), Outcome::Apply, "{:?}", text);
            assert!((e.values().unwrap()[1] - want).abs() < 1e-12, "{:?}", text);
        }
        // narrower than a second, wider than the whole sky, or the units out of order: refused, with the range
        for bad in ["0.9\"", "0.0002", "181", "30\" 1'", "s", "1'2'"] {
            let mut e = aim(&u);
            e.set_focus(1);
            typed(&mut e, bad);
            assert_eq!(e.key(Key::Enter, Mods::NONE), Outcome::Open, "{:?}", bad);
            assert!(e.error.as_deref().is_some_and(|m| m.contains("FIELD OF VIEW") && m.contains("0\u{b0}00'01.0\"")), "{:?}: {:?}", bad, e.error);
        }
        // the marks are not taken in a plain number
        let mut e = aim(&u);
        typed(&mut e, "12\" 5'");
        assert_eq!(e.fields[0].text.text, "125");
        // in decimal degrees the field shows decimals and still takes the marks
        u.cycle_fov_style();
        let mut e = aim(&u);
        assert_eq!(e.fields[1].text.text, "0.01000\u{b0}");
        assert_eq!(e.fields[1].range, "from 0.0002778\u{b0} to 180.00000\u{b0}");
        e.set_focus(1);
        typed(&mut e, "3\"");
        assert_eq!(e.key(Key::Enter, Mods::NONE), Outcome::Apply);
        assert!((e.values().unwrap()[1] - 3.0 / 3600.0).abs() < 1e-12);
    }

    #[test]
    fn zero_is_a_value_where_it_means_something() {
        let f = Field::number("SCALE", "km across", 12.0, 4, MIN_EXTENT_KM, MAX_EXTENT_KM).or_zero("the whole planet");
        assert_eq!(f.range, "0 (the whole planet) or from 0.03 to 4000");
        let mut e = Entry::new(Target::Map, vec![f]);
        for (typed_text, ok) in [("0", true), ("0.03", true), ("4000", true), ("0.029", false), ("4000.1", false), ("-1", false), ("0.0", true)] {
            e.fields[0].text.set(typed_text);
            e.fields[0].fresh = false;
            assert_eq!(e.fields[0].value().is_ok(), ok, "{:?}", typed_text);
        }
        let e = levels();
        assert!(e.fields[0].range == "from 0 to 2", "{}", e.fields[0].range);
    }

    #[test]
    fn what_a_page_types_and_which_rows_of_the_settings_are_numbers() {
        use crate::panels::*;
        assert_eq!([Page::Camera, Page::Map, Page::Commands, Page::Charts].map(|p| Target::of_page(p, 0)), [Some(Target::Aim), Some(Target::Map), Some(Target::Speed), Some(Target::Window)]);
        assert_eq!([Page::Sensors, Page::System, Page::Objects].map(|p| Target::of_page(p, 0)), [None, None, None]);
        let typed_rows: Vec<usize> = (0..SETTING_ROWS).filter(|r| Target::of_page(Page::Settings, *r).is_some()).collect();
        assert_eq!(typed_rows, [ROW_RANDOM, ROW_RADIO, ROW_SLOPE, ROW_VOLUME]);
        assert_eq!([ROW_RANDOM, ROW_RADIO, ROW_SLOPE, ROW_VOLUME].map(Target::of_row), [Some(Target::Random), Some(Target::Radio), Some(Target::Slope), Some(Target::Volume)]);
        assert!(NOTHING_TO_TYPE.contains("camera") && NOTHING_TO_TYPE.contains("settings"));
    }

    #[test]
    fn the_dialog_is_drawn_inside_the_screen_with_a_region_for_each_field_and_the_two_buttons() {
        let fields = vec![
            Field::number("AZIMUTH", "degrees", 10.0, 5, -3600.0, 3600.0),
            Field::number("ELEVATION", "degrees", 0.0, 5, -45.0, 90.0),
            Field::number("FIELD OF VIEW", "degrees", 70.0, 5, 0.01, 180.0),
        ];
        let mut e = Entry::new(Target::Aim, fields);
        e.error = Some("ELEVATION: type a number from -45 to 90".to_string());
        let mut c = Canvas::new(W, H);
        c.clear(pal::BG);
        let mut ui = Ui::default();
        draw(&mut c, &mut ui, &e);
        let rows: Vec<usize> = ui.hits.iter().filter_map(|h| if let Act::Row(LIST_ENTRY, i) = h.act { Some(i) } else { None }).collect();
        assert_eq!(rows, [0, 1, 2]);
        assert!(ui.hits.iter().any(|h| h.act == Act::Key(Key::Enter, Mods::NONE)) && ui.hits.iter().any(|h| h.act == Act::Key(Key::Escape, Mods::NONE)));
        assert!(ui.hits.iter().all(|h| h.rect.x >= 0 && h.rect.y >= 0 && h.rect.right() <= W as i32 && h.rect.bottom() <= H as i32));
        // the rows do not overlap, and the buttons are below the last of them
        let last = ui.hits.iter().filter(|h| matches!(h.act, Act::Row(..))).map(|h| h.rect.bottom()).max().unwrap();
        assert!(ui.hits.iter().filter(|h| matches!(h.act, Act::Key(..))).all(|h| h.rect.y >= last), "the buttons are under the fields");
        assert!(ui.hits.windows(2).filter(|w| matches!((w[0].act, w[1].act), (Act::Row(..), Act::Row(..)))).all(|w| w[0].rect.bottom() <= w[1].rect.y));
    }
}
