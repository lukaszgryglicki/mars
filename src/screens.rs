//! The screens outside the console pages: main menu, new game, loading, saved games, help, and the overlays that cover
//! the console (pause menu, loss of the rover, blackout).

use crate::ctx::TileId;
use crate::fx;
use crate::gfx::*;
use crate::pages::{big, hms, txt, utc, ROVER_CLOCK_X};
use crate::rover::SLOPE_DEFAULT_DEG;
use crate::save::{self, SlotInfo, MAX_SLOT};
use crate::session::{Job, LOAD_STEPS};
use crate::setup::*;
use crate::sim::Blackout;
use crate::ui::*;
use crate::units::fmt_duration;
use crate::util::*;

pub const LIST_FIELD: u16 = 20;
pub const LIST_PRESET: u16 = 21;
pub const LIST_SLOT: u16 = 22;
pub const LIST_MENU: u16 = 23;
pub const LIST_WHEN: u16 = 24;

fn key(c: char) -> Act {
    Act::Key(Key::Char(c), Mods::NONE)
}

fn fkey(n: u8) -> Act {
    Act::Key(Key::F(n), Mods::NONE)
}

const BW: usize = 200;
const BH: usize = 150;

fn dusk() -> Vec<u8> {
    const HZ: usize = 98;
    let mut rgb = vec![0u8; BW * BH * 3];
    let (sun_x, sun_y) = (138.0f32, HZ as f32 - 5.0);
    for y in 0..BH {
        for x in 0..BW {
            let (xi, yi) = (x as i64, y as i64);
            let mut col: [f32; 3];
            if y < HZ {
                let f = y as f32 / HZ as f32;
                let k = f.powf(2.2);
                col = [lerp(9.0, 196.0, k), lerp(7.0, 126.0, k), lerp(20.0, 92.0, k)];
                let d2 = (x as f32 - sun_x).powi(2) + ((y as f32 - sun_y) * 1.7).powi(2);
                // the blue sunset aureole of the dusty Martian sky
                let glow = (-d2 / 700.0).exp();
                col = [col[0] * (1.0 - 0.55 * glow) + 30.0 * glow, col[1] * (1.0 - 0.3 * glow) + 85.0 * glow, col[2] + 175.0 * glow];
                if f < 0.6 && hash2f(xi, yi, 0x5747) > 0.987 {
                    let b = (1.0 - f / 0.6) * 255.0 * (0.45 + 0.55 * hash2f(xi, yi, 0x77));
                    col = [col[0] + b, col[1] + b, col[2] + b * 1.05];
                }
                if d2 < 12.0 {
                    col = [255.0, 246.0, 236.0];
                }
            } else {
                let g = (y - HZ) as f32 / (BH - HZ) as f32;
                let n = 0.8 + 0.3 * hash2f(xi / 2, yi, 0x6A1) + 0.25 * vnoise(x as f64 * 0.09, y as f64 * 0.31, 9);
                let shade = 1.0 - 0.55 * g;
                col = [118.0 * shade * n, 62.0 * shade * n, 40.0 * shade * n];
            }
            let i = (y * BW + x) * 3;
            for k in 0..3 {
                rgb[i + k] = col[k].clamp(0.0, 255.0) as u8;
            }
        }
    }
    let mut fill = |x0: i32, y0: i32, x1: i32, y1: i32, col: [u8; 3]| {
        for y in y0.max(0)..y1.min(BH as i32) {
            for x in x0.max(0)..x1.min(BW as i32) {
                let i = (y as usize * BW + x as usize) * 3;
                rgb[i..i + 3].copy_from_slice(&col);
            }
        }
    };
    // rocks on the plain
    for k in 0..26u32 {
        let (rx, ry) = (hash2f(k as i64, 1, 0x40) * BW as f32, HZ as f32 + 4.0 + hash2f(k as i64, 2, 0x40).powi(2) * 46.0);
        let s = 1.0 + (ry - HZ as f32) / 14.0;
        fill(rx as i32, ry as i32 - s as i32, (rx + s * 2.0) as i32, ry as i32 + 1, [58, 32, 24]);
    }
    // the rover, seen from behind-left, with a long shadow towards the dark side
    fill(10, 138, 98, 143, [66, 34, 24]);
    fill(34, 118, 82, 130, [34, 30, 32]);
    fill(38, 114, 78, 118, [52, 48, 50]);
    fill(24, 119, 34, 126, [26, 24, 26]);
    fill(66, 100, 69, 114, [60, 56, 58]);
    fill(62, 97, 74, 102, [44, 42, 44]);
    fill(64, 98, 66, 100, [200, 210, 220]);
    fill(70, 98, 72, 100, [200, 210, 220]);
    fill(44, 108, 56, 110, [80, 78, 80]);
    for wx in [34, 48, 62, 76] {
        for dy in -4i32..=4 {
            for dx in -4i32..=4 {
                if dx * dx + dy * dy <= 16 {
                    let (x, y) = (wx + dx, 133 + dy);
                    let i = (y as usize * BW + x as usize) * 3;
                    let v = if dx * dx + dy * dy <= 3 { 90 } else { 22 };
                    rgb[i..i + 3].copy_from_slice(&[v, v, v + 2]);
                }
            }
        }
    }
    rgb
}

fn backdrop_pixels(frame: u32, t: f64) -> Vec<u8> {
    static SKY: std::sync::LazyLock<Vec<u8>> = std::sync::LazyLock::new(dusk);
    let mut rgb = SKY.clone();
    let tv = fx::Tv { quality: 0.8 + 0.1 * (t * 0.4).sin() as f32, frame, t: t as f32, scanlines: true, noise: 1.0 };
    fx::apply(&mut rgb, BW, BH, &tv);
    rgb
}

/// A dusk scene on the Martian plain with the rover, drawn small and shown through the old-TV effect.
pub fn backdrop(c: &mut Canvas, frame: u32, t: f64) {
    let rgb = backdrop_pixels(frame, t);
    c.blit_rgb_scaled(0, 0, W as i32, H as i32, BW, BH, &rgb);
}

// ---------------------------------------------------------------------------------------------
// main menu

pub struct MenuItem {
    pub label: String,
    pub act: Act,
    pub enabled: bool,
}

pub fn menu(c: &mut Canvas, ui: &mut Ui, frame: u32, t: f64, sel: usize, items: &[MenuItem], info: &[String], notice: Option<&str>) {
    backdrop(c, frame, t);
    c.fill_rect_alpha(0, 0, W as i32, 190, pal::BLACK, 0.45);
    c.text_aligned(W as i32 / 2 + 2, 42, "MARS ROVER", pal::BLACK, &LARGE, 5, Align::Center);
    big(c, W as i32 / 2, 40, "MARS ROVER", pal::AMBER, 5, Align::Center);
    big(c, W as i32 / 2, 140, "OPERATOR CONSOLE", pal::TEXT, 2, Align::Center);
    c.text_aligned(400, 188, "real Mars data, real light-time delay, one second per second", pal::TEXT, &SMALL, 1, Align::Center);
    for (i, it) in items.iter().enumerate() {
        let r = Rect::new(240, 214 + i as i32 * 38, 320, 30);
        if it.enabled {
            ui.button(c, r, &it.label, it.act, i == sel);
        } else {
            c.fill_rect(r.x, r.y, r.w, r.h, pal::PANEL);
            c.frame(r.x, r.y, r.w, r.h, pal::BORDER);
            c.text_aligned(r.x + r.w / 2, r.y + 9, &it.label, pal::DIM, &SMALL, 1, Align::Center);
        }
    }
    let h = 12 + 13 * info.len() as i32;
    c.fill_rect_alpha(0, H as i32 - h - 8, W as i32, h + 8, pal::BLACK, 0.55);
    for (i, line) in info.iter().enumerate() {
        txt(c, 10, H as i32 - h + i as i32 * 13, &ellipsize(line, (W - 20) / SMALL.w), pal::DIM);
    }
    if let Some(n) = notice {
        // under the last item (which ends at 214 + 38 * len - 8)
        let w = SMALL.width_of(n, 1) as i32 + 20;
        c.fill_rect(400 - w / 2, 210 + 38 * items.len() as i32, w, 22, pal::PANEL2);
        c.frame(400 - w / 2, 210 + 38 * items.len() as i32, w, 22, pal::AMBER);
        c.text_aligned(400, 215 + 38 * items.len() as i32, n, pal::AMBER, &SMALL, 1, Align::Center);
    }
}

// ---------------------------------------------------------------------------------------------
// new game

const FIELD_HINTS: [&str; FIELDS] = [
    "137\u{b0}26'30\"E  or  137 26 30 E  or  137.4417 (negative = west)  or  random",
    "4\u{b0}35'22\"S  or  -4.5895 (north positive, up to 90\u{b0}: the poles)  or  random",
    "YYYY-MM-DD HH:MI:SS (UTC), 1970-01-01 .. today  or  random  or  best",
    "0 = deterministic, 1 = default, 2 = most random; any value, e.g. 0.755",
    "0 = ideal link, no quality loss, 1 = default, 2 = rescue mode; e.g. 0.5",
    "loose-sand climb, degrees: 4 (hard) .. 14 (default) .. 60 (extreme)",
    "camera mast, metres: 0 (on the rover) .. 150; later a command moves it",
    "a whole number repeats a game; empty = random",
    "minutes: 0 off, 10+",
];
const FIELD_NAMES: [&str; FIELDS] = ["Longitude", "Latitude", "Date and time", "Randomness", "Radio level", "Max slope", "Camera mast", "Random seed", "Autosave"];

/// The autosave field is beside the seed, at the right of the form, with its name before it and its hint under both.
const AUTOSAVE_LABEL_X: i32 = 480;

/// The rows of the form: a field, and under it its hint (`FIELD_HINTS`) before the next one.
pub fn field_rect(i: usize) -> Rect {
    if i == F_AUTOSAVE {
        return Rect::new(AUTOSAVE_LABEL_X + 54, field_rect(F_SEED).y, 52, 22);
    }
    Rect::new(170, 70 + i as i32 * 39, 300, 22)
}

/// The panel of what the choice means, the line of the message under it, the two lines of the keys and the buttons.
const PREVIEW: Rect = Rect::new(20, 388, 760, 96);
const MESSAGE_Y: i32 = 490;
const KEYS_Y: i32 = 507;
const BUTTONS_Y: i32 = 538;

/// Where the word for a level starts (after the - and + buttons); the longest word ends before the places panel at 616.
const LEVEL_WORD_X: i32 = 534;

/// Height of a row of the places and dates lists, and the most characters a row shows (the scroll bar is beside them).
const LIST_ROW_H: i32 = 15;
const LIST_ROW_CHARS: usize = 27;

/// The list of places on the right of the start form, and under it the list of dates.
pub fn places_rect() -> Rect {
    Rect::new(616, 84, 178, 14 + PLACE_ROWS as i32 * LIST_ROW_H)
}

pub fn when_rect() -> Rect {
    Rect::new(616, places_rect().bottom() + 14, 178, 14 + WHEN_ROWS as i32 * LIST_ROW_H)
}

/// A list in a panel: `window` is (the first row shown, the rows that fit, the rows there are); the selected row is marked, a
/// row is a click target (`Row(list, its number in the whole list)`) and a thin bar at the right edge shows where the window is.
fn list_panel(c: &mut Canvas, ui: &mut Ui, r: Rect, title: &str, list: u16, window: (usize, usize, usize), selected: Option<usize>, name: &dyn Fn(usize) -> &'static str) {
    let (top, rows, len) = window;
    panel(c, r, title);
    for k in 0..rows.min(len.saturating_sub(top)) {
        let i = top + k;
        let row = Rect::new(r.x + 2, r.y + 8 + k as i32 * LIST_ROW_H, r.w - 4, LIST_ROW_H);
        let on = selected == Some(i);
        if on {
            c.fill_rect(row.x, row.y, row.w, row.h, pal::PANEL2);
        }
        txt(c, row.x + 4, row.y + 1, &ellipsize(name(i), LIST_ROW_CHARS), if on { pal::AMBER } else { pal::TEXT });
        ui.add(row, Act::Row(list, i));
    }
    if len > rows {
        let track = Rect::new(r.right() - 5, r.y + 8, 3, rows as i32 * LIST_ROW_H);
        c.fill_rect(track.x, track.y, track.w, track.h, pal::BORDER);
        let h = ((track.h as f32 * rows as f32 / len as f32).round() as i32).max(6);
        let y = track.y + ((track.h - h) as f32 * top as f32 / (len - rows) as f32).round() as i32;
        c.fill_rect(track.x, y, track.w, h, pal::CYAN);
    }
}

/// What a randomness level is called beside its field.
fn level_word(lv: f32) -> &'static str {
    if lv == 0.0 {
        "deterministic"
    } else if lv < 1.0 {
        "calmer"
    } else if lv == 1.0 {
        "default"
    } else {
        "wilder"
    }
}

pub fn setup(c: &mut Canvas, ui: &mut Ui, s: &Setup, preview: Option<&Preview>, tile: Option<(TileId, bool)>) {
    c.clear(pal::BG);
    big(c, 20, 12, "NEW GAME", pal::AMBER, 2, Align::Left);
    txt(c, 20, 54, "Choose where and when the rover starts. Leave a field empty or type 'random' for a random choice.", pal::DIM);
    for i in 0..FIELDS {
        let r = field_rect(i);
        let (label_x, hint_x) = if i == F_AUTOSAVE { (AUTOSAVE_LABEL_X, AUTOSAVE_LABEL_X) } else { (20, r.x) };
        txt(c, label_x, r.y + 5, FIELD_NAMES[i], if s.focus == i { pal::AMBER } else { pal::TEXT });
        s.field_ref(i).draw(c, r, s.focus == i, s.valid(i));
        ui.add(r, Act::Row(LIST_FIELD, i));
        txt(c, hint_x, r.y + 25, FIELD_HINTS[i], if s.valid(i) { pal::DIM } else { pal::RED });
    }
    // buttons beside the fields
    ui.button(c, Rect::new(480, field_rect(F_LON).y, 120, 22), "F2 RANDOM PLACE", fkey(2), false);
    ui.button(c, Rect::new(480, field_rect(F_DATE).y, 66, 22), "F3 RANDOM", fkey(3), false);
    ui.button(c, Rect::new(550, field_rect(F_DATE).y, 50, 22), "F4 BEST", fkey(4), false);
    ui.button(c, Rect::new(480, field_rect(F_LEVEL).y, 22, 22), "-", fkey(5), false);
    ui.button(c, Rect::new(506, field_rect(F_LEVEL).y, 22, 22), "+", fkey(6), false);
    txt(c, LEVEL_WORD_X, field_rect(F_LEVEL).y + 5, level_word(s.level_value().unwrap_or(1.0)), pal::DIM);
    ui.button(c, Rect::new(480, field_rect(F_RADIO).y, 22, 22), "-", fkey(1), false);
    ui.button(c, Rect::new(506, field_rect(F_RADIO).y, 22, 22), "+", fkey(12), false);
    txt(c, LEVEL_WORD_X, field_rect(F_RADIO).y + 5, crate::radio::name(s.radio_value().unwrap_or(crate::radio::DEFAULT_LEVEL)), pal::DIM);
    ui.button(c, Rect::new(480, field_rect(F_SLOPE).y, 22, 22), "-", fkey(9), false);
    ui.button(c, Rect::new(506, field_rect(F_SLOPE).y, 22, 22), "+", fkey(10), false);
    txt(c, LEVEL_WORD_X, field_rect(F_SLOPE).y + 5, slope_name(s.slope_value().unwrap_or(SLOPE_DEFAULT_DEG)), pal::DIM);
    if let Ok(m) = s.mast_value() {
        let word = if m == 0.0 { "down".to_string() } else { format!("up {}", fmt_duration(m / crate::sim::MAST_SPEED_MS)) };
        txt(c, 480, field_rect(F_MAST).y + 5, &word, pal::DIM);
    }

    // the places and the dates: two lists that scroll
    let place = s.place_selected();
    let place_mark = place.map_or("-".to_string(), |i| (i + 1).to_string());
    list_panel(c, ui, places_rect(), &format!("PLACES {}/{}  F7/F8", place_mark, PRESETS.len()), LIST_PRESET, (s.place_top, PLACE_ROWS, PRESETS.len()), place, &|i| PRESETS[i].name);
    let when_mark = s.when_selected().map_or("-".to_string(), |i| (i + 1).to_string());
    list_panel(c, ui, when_rect(), &format!("WHEN {}/{}  Shift F7/F8", when_mark, WHENS.len()), LIST_WHEN, (s.when_top, WHEN_ROWS, WHENS.len()), s.when_selected(), &|i| WHENS[i].name);

    // what the choice means
    let pv = PREVIEW;
    panel(c, pv, "THIS START");
    let mut y = pv.y + 12;
    match preview {
        Some(p) => {
            let day = if p.sun_el_deg > 0.0 { format!("Sun {:.0}\u{b0} above the horizon", p.sun_el_deg) } else if p.sun_el_deg > -12.0 { format!("twilight, Sun {:.0}\u{b0} below the horizon", -p.sun_el_deg) } else { "night: the stars and the Milky Way are out".to_string() };
            txt(c, pv.x + 10, y, &format!("Local solar time {}  -  {}", hms(p.ltst_h), day), pal::TEXT);
            y += 15;
            txt(c, pv.x + 10, y, &format!("Mars date {}   season Ls {:.0}\u{b0}   Sun-Earth-Mars angle {:.1}\u{b0}", p.mars_date.clone().unwrap_or_default(), p.ls_deg, p.link.sep_deg), pal::TEXT);
            y += 15;
            let (text, col) = if p.link.up() {
                let path = if p.link.kind == crate::comms::LinkKind::Direct { "direct link to Earth".to_string() } else { format!("link {}", p.link.route.text()) };
                (format!("Radio: {} at {:.0} %, one-way light time {} ({:.0} million km)", path, p.link.quality * 100.0, fmt_duration(p.link.owlt_s), p.link.distance_km / 1e6), pal::GREEN)
            } else {
                (format!("Radio: NO LINK at this moment ({}): the game starts with a BLACKOUT", if p.link.reason.is_empty() { "no signal" } else { p.link.reason }), pal::AMBER)
            };
            txt(c, pv.x + 10, y, &text, col);
            y += 15;
        }
        None => {
            txt(c, pv.x + 10, y, "Fill in a place and a date to see the sky and the radio link of that moment.", pal::DIM);
            y += 15;
        }
    }
    match tile {
        Some((t, true)) => {
            txt(c, pv.x + 10, y, &format!("5 m imagery tile {}: on this computer, the game starts at once.", t.name()), pal::GREEN);
        }
        Some((t, false)) => {
            txt(c, pv.x + 10, y, &format!("5 m imagery tile {} is missing. Starting here online downloads about 2 GB.", t.name()), pal::AMBER);
            txt(c, pv.x + 10, y + 13, "Allow ten minutes or more. The game keeps the converted JPEG XL tiles for future visits.", pal::AMBER);
        }
        None if parse_lon(&s.lon.text).is_none() || parse_lat(&s.lat.text).is_none() => {
            txt(c, pv.x + 10, y, "Enter coordinates or choose a place to check 5 m imagery.", pal::DIM);
        }
        None => {
            txt(c, pv.x + 10, y, "No 5 m imagery covers this latitude: the game uses the Viking colour map and procedural detail.", pal::DIM);
        }
    }
    if !s.message.is_empty() {
        txt(c, 20, MESSAGE_Y, &ellipsize(&s.message, 128), pal::AMBER);
    }
    txt(c, 20, KEYS_Y, "Tab / Up / Down: field    Left / Right / Home / End: edit    F7 / F8 or PageUp / PageDown: places, with Shift: dates", pal::DIM);
    txt(c, 20, KEYS_Y + 13, "F5 / F6 randomness    F1 / F12 radio level    F9 / F10 max slope    (Shift: big steps, Ctrl: tiny steps)", pal::DIM);
    ui.button(c, Rect::new(20, BUTTONS_Y + 4, 120, 30), "ESC  BACK", Act::Key(Key::Escape, Mods::NONE), false);
    ui.button(c, Rect::new(270, BUTTONS_Y, 260, 36), "ENTER  START THE GAME", Act::Key(Key::Enter, Mods::NONE), true);
}

// ---------------------------------------------------------------------------------------------
// loading

fn loading_backdrop(c: &mut Canvas, frame: u32, t: f64, p: Rect) {
    let rgb = backdrop_pixels(frame, t);
    let (w, h) = (W as i32, H as i32);
    for r in [
        Rect::new(0, 0, w, p.y),
        Rect::new(0, p.y, p.x, p.h),
        Rect::new(p.right(), p.y, w - p.right(), p.h),
        Rect::new(0, p.bottom(), w, h - p.bottom()),
    ] {
        c.set_clip(r.x, r.y, r.w, r.h);
        c.blit_rgb_scaled(0, 0, w, h, BW, BH, &rgb);
        c.fill_rect_alpha(r.x, r.y, r.w, r.h, pal::BLACK, 0.55);
    }
    c.reset_clip();
    c.fill_rect(p.x, p.y, p.w, p.h, pal::PANEL);
}

pub fn loading(c: &mut Canvas, ui: &mut Ui, job: Option<&Job>, title: &str, frame: u32, t: f64, error: Option<&str>) {
    let p = Rect::new(80, 80, 640, 440);
    loading_backdrop(c, frame, t, p);
    c.frame(p.x, p.y, p.w, p.h, pal::BORDER);
    big(c, 400, p.y + 14, "PREPARING THE ROVER", pal::AMBER, 2, Align::Center);
    for (i, line) in title.lines().take(2).enumerate() {
        c.text_aligned(400, p.y + 54 + i as i32 * 14, &ellipsize(line, 100), pal::TEXT, &SMALL, 1, Align::Center);
    }
    if let Some(e) = error {
        c.text_aligned(400, p.y + 110, "COULD NOT START", pal::RED, &LARGE, 2, Align::Center);
        for (i, l) in wrap(e, 96).iter().take(6).enumerate() {
            c.text_aligned(400, p.y + 160 + i as i32 * 14, l, pal::TEXT, &SMALL, 1, Align::Center);
        }
        ui.button(c, Rect::new(340, p.bottom() - 44, 120, 28), "ESC  BACK", Act::Key(Key::Escape, Mods::NONE), true);
        return;
    }
    let Some(job) = job else { return };
    let step = job.step.load(std::sync::atomic::Ordering::Relaxed);
    txt(c, p.x + 20, p.y + 84, &job.status(), pal::CYAN);
    bar(c, Rect::new(p.x + 20, p.y + 104, p.w - 40, 14), step as f32 / LOAD_STEPS as f32, pal::CYAN);
    let ctx = job.ctx.lock().ok().and_then(|g| g.clone());
    let mut y = p.y + 134;
    if let Some((tile, progress)) = ctx {
        if !progress.is_finished() || progress.stage() == crate::ctx::Stage::Failed {
            c.text_aligned(400, y, "downloading data...", pal::AMBER, &LARGE, 2, Align::Center);
            y += 42;
            txt(c, p.x + 20, y, &format!("5 m CTX imagery, tile {} (4\u{b0} x 4\u{b0}):  {}", tile.name(), progress.label()), pal::TEXT);
            bar(c, Rect::new(p.x + 20, y + 18, p.w - 40, 14), progress.fraction(), pal::AMBER);
            y += 44;
            for l in wrap("The mosaic of this tile comes from the Murray Lab at Caltech. It is converted to a compressed JPEG XL file and the original is deleted. The next game at this place starts instantly. Esc cancels.", 96) {
                txt(c, p.x + 20, y, &l, pal::DIM);
                y += 13;
            }
        }
    }
    let warnings = job.warnings.lock().map(|w| w.clone()).unwrap_or_default();
    for w in warnings.iter().take(3) {
        for l in wrap(w, 96).iter().take(2) {
            txt(c, p.x + 20, y + 6, l, pal::AMBER);
            y += 13;
        }
    }
    let dots = ".".repeat(1 + (t * 2.0) as usize % 3);
    txt(c, p.x + 20, p.bottom() - 24, &format!("working{}", dots), pal::DIM);
    ui.button(c, Rect::new(p.right() - 140, p.bottom() - 34, 120, 24), "ESC  CANCEL", Act::Key(Key::Escape, Mods::NONE), false);
}

// ---------------------------------------------------------------------------------------------
// saved games

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SaveMode {
    Save,
    Load,
}

pub const SLOT_ROWS: usize = MAX_SLOT as usize + 1;

/// The rows of the saves screen, by slot: the autosaves there are (each game's and the old shared one, the newest first),
/// then the manual slots 1..=MAX_SLOT.
pub fn save_rows(slots: &[SlotInfo]) -> Vec<u32> {
    let mut autos: Vec<&SlotInfo> = slots.iter().filter(|s| save::is_auto(s.slot)).collect();
    autos.sort_by(|a, b| b.saved.cmp(&a.saved).then(a.slot.cmp(&b.slot)));
    autos.iter().map(|s| s.slot).chain(1..=MAX_SLOT).collect()
}

/// The first of the `rows` shown, so that the selected slot `sel` is on the screen (in the middle of a long list).
pub fn save_rows_top(rows: &[u32], sel: usize) -> usize {
    let pos = rows.iter().position(|r| *r as usize == sel).unwrap_or(0);
    pos.saturating_sub(SLOT_ROWS / 2).min(rows.len().saturating_sub(SLOT_ROWS))
}

pub fn saves(c: &mut Canvas, ui: &mut Ui, mode: SaveMode, slots: &[SlotInfo], sel: usize, message: &str, armed: bool) {
    c.clear(pal::BG);
    big(c, 12, 4, if mode == SaveMode::Save { "SAVE GAME" } else { "LOAD GAME" }, pal::AMBER, 2, Align::Left);
    for (x, head) in [(12, "SLOT"), (52, "NAME"), (202, "GAME TIME (UTC)"), (340, "PLACE"), (574, "DISTANCE"), (640, "HEALTH"), (690, "SAVED")] {
        txt(c, x, 41, head, pal::DIM);
    }
    let rows = save_rows(slots);
    let top = save_rows_top(&rows, sel);
    if rows.len() > SLOT_ROWS {
        c.text_aligned(794, 14, &format!("{}-{} of {} (Up, Down, PgUp, PgDn)", top + 1, top + SLOT_ROWS, rows.len()), pal::DIM, &SMALL, 1, Align::Right);
    }
    for (k, &slot) in rows.iter().enumerate().skip(top).take(SLOT_ROWS) {
        let y = 54 + (k - top) as i32 * 24;
        let r = Rect::new(6, y, 788, 22);
        let info = slots.iter().find(|s| s.slot == slot);
        if slot as usize == sel {
            c.fill_rect(r.x, r.y, r.w, r.h, pal::PANEL2);
            c.frame(r.x, r.y, r.w, r.h, pal::AMBER);
        } else {
            c.fill_rect(r.x, r.y, r.w, r.h, pal::PANEL);
        }
        ui.add(r, Act::Row(LIST_SLOT, slot as usize));
        let auto = save::is_auto(slot);
        let name = if auto { "auto".to_string() } else { slot.to_string() };
        txt(c, 12, y + 5, &format!("{:>4}", name), if auto { pal::CYAN } else { pal::TEXT });
        match info {
            Some(i) => {
                let col = if i.dead { pal::RED } else { pal::TEXT };
                txt(c, 52, y + 5, &ellipsize(&i.label, 22), col);
                txt(c, 202, y + 5, &i.game_time, pal::DIM);
                txt(c, 340, y + 5, &format!("{} {}", crate::setup::lat_text(i.lat), crate::setup::lon_text(i.lon)), pal::DIM);
                let distance = if i.odometer_km < 1.0 { format!("{:.0} m", i.odometer_km * 1000.0) } else { format!("{:.1} km", i.odometer_km) };
                txt(c, 574, y + 5, &distance, pal::DIM);
                txt(c, 640, y + 5, &if i.dead { "LOST".to_string() } else { format!("{:.0} %", i.health) }, if i.dead { pal::RED } else { pal::DIM });
                txt(c, 690, y + 5, i.saved.get(..16).unwrap_or(""), pal::DIM);
            }
            None => {
                txt(c, 52, y + 5, if mode == SaveMode::Save && !auto { "(empty)" } else { "-" }, pal::DIM);
            }
        }
    }
    if !message.is_empty() {
        txt(c, 12, 562, &ellipsize(message, 70), if armed { pal::RED } else { pal::AMBER });
    } else if let Some(game) = slots.iter().find(|s| s.slot as usize == sel).map(|s| &s.game).filter(|g| !g.is_empty()) {
        // the whole name of the game of the selected save, which the NAME column cuts short
        for (i, line) in wrap(&format!("game: {}", game), 74).iter().take(2).enumerate() {
            txt(c, 12, 561 + i as i32 * 15, line, pal::TEXT);
        }
    }
    let enter = if mode == SaveMode::Save { "ENTER  SAVE HERE" } else { "ENTER  LOAD" };
    ui.button(c, Rect::new(470, 558, 120, 20), enter, Act::Key(Key::Enter, Mods::NONE), true);
    if mode == SaveMode::Save {
        ui.button(c, Rect::new(594, 558, 70, 20), "N  NEW", key('n'), false);
    }
    ui.button(c, Rect::new(668, 558, 60, 20), "D  DEL", key('d'), armed);
    ui.button(c, Rect::new(732, 558, 60, 20), "ESC", Act::Key(Key::Escape, Mods::NONE), false);
}

// ---------------------------------------------------------------------------------------------
// help

const HELP: [(&str, &str); 10] = [
    ("PAGES", "F1 camera, F2 sensors, F3 map, F4 charts, F5 commands, F6 system, F7 objects, F8 settings (units, levels, save and load, window, sound). Esc opens the pause menu, P pauses, F9 quick save, F10 this help, F11 full screen, F12 screenshot. , and . change the volume, / mutes. Shift takes big steps, Ctrl tiny ones. E or TYPE enters a number. The buttons work with the mouse. Quitting during a 5 m download or sky transfer offers finish, resume or discard."),
    ("CAMERA F1", "Arrows or a drag turn the 360\u{b0} camera, + and - or the wheel zoom from one arc second to 180\u{b0} (F8: deg min sec or degrees). Tab, 1-9 and 0 pick one of 11 pictures: visible, night, near IR, thermal, UV, radar, lidar, multispectrum (R IR, G visible, B UV), thermal triple (R thermal, G IR day, B IR night), 3D elevation and 3D slope (0 toggles). H home, N north, B back, W waypoint ahead, D how far. U up, Shift+U down. K next body (vehicles first), star or galaxy (Shift+K back), L names them. C locks what is under the cross (ground, a body, the stars) and the camera follows it on every vehicle; F stops and starts it; a hand ends it, a zoom does not. G looks the way the vehicle goes (a hand turns it aside). A: the auto camera looks round by itself (a hand holds it 20 s). X: two exposures, the sky as if the planet were not in the picture (orbiters on, rover off)."),
    ("ORBITERS O", "O looks through the next vehicle: the rover, LMO (a low relay orbiter), MPO (a high polar one); Shift+O back, or click the clock. An orbiter is a viewer only on its fixed orbit: the rover's cameras, sensors and charts, no commands. Each vehicle keeps its own camera, target, map, charts and units; Ctrl+O shares them. It sees Mars in 3D (relief, limb, air, clouds, frost, night side) and its own sky; the vehicles see each other as black spheres 2 m across. Its data reach Earth straight or via the other orbiter or the rover (3 vehicles at most, each hop with its light time and losses), else they wait on board."),
    ("MAP F3", "Click the map to add a waypoint (up to 10 per command), drag or arrow keys pan (W: a waypoint at the cross in the middle), wheel or + and - zoom from the whole planet down to 30 m, right click removes one. 1-5 or L change the layer (colour, IR day, IR night, elevation, slope). G global view, C back to the rover, Backspace undoes, Delete clears the plan."),
    ("COMMANDS F5", "Enter sends the plan. Commands travel at light speed, wait for a link and run in order; AT ROVER and BACK TO OP count down to the rover and back to you. V sets the speed limit ([ and ] change it), S stops the rover and clears its queue, X cancels the selected one. T switches the reductor on or off: 10 degrees more climb, 5 km/h at most, one waypoint up to 1 km. R is the panic key, also a red button after a stop on a slope: it drops all commands and drives one way out, 1 km at most. ; and ' set the camera mast (0-150 m, Shift+E types it), M sends it; from 5 m up the camera looks straight down."),
    ("SENSORS F2, CHARTS F4", "Up and Down pick a reading, U changes its unit. The camera too: mast, FOV, heading, tilt. Sensors: S metric / imperial / SI, C coordinate style. Charts: 1-7 choose the window, + and - stretch it, Left and Right scroll back (Home: the start, End: live), L a log scale for readings never negative. The first two hours were recorded before you started."),
    ("TIME AND BLACKOUT", "One game second per real second; Earth time is the real one. You see what the rover did one light time ago. No path to Earth (behind the planet and out of reach of both relay orbiters, or the Sun in the way): BLACKOUT for up to a minute, then time skips to the link's return. Pictures of that time are lost; sensors and the track are sent later. No rewind."),
    ("DANGER", "Steep slopes, loose sand, cliffs and rock fields can stop or hurt the rover. A command can abort with a reason and the rover waits for orders. A fall from a cliff can end the mission. Rocks behind a ridge can surprise it."),
    ("OBJECTS F7", "Landers and rovers that reached Mars before the game date are listed with their landing dates. G sends the rover next to one, M shows it on the map, C looks at it with the camera. Clouds, dust devils and frost are real weather."),
    ("RANDOM LEVEL, RADIO LEVEL, MAX SLOPE", "Random level 0 is the same game every time, 1 the default, 2 the most random. Radio level 0 is an ideal link with no loss of quality, 1 the default, 2 a rescue mode. Max slope, 4 to 60 degrees (14 by default), is the steepest climb on loose sand. The new game form sets all three, a saved game keeps them, F8 changes them in the game only with --allow-params-edit. Above 1.95: the extreme mode. Solar particle storms speckle pictures, the worst blind relays."),
];

/// Columns of the help text: each heading starts the first line of its paragraph.
const HELP_COLS: usize = 128;
const HELP_GAP: i32 = 3;

/// The lines of the help: (y, the heading at the start of the line or "", the column the text starts at, the text).
fn help_lines() -> Vec<(i32, &'static str, usize, String)> {
    let mut out = Vec::new();
    let mut y = 44;
    for (head, body) in HELP.iter() {
        // a word as long as the heading and a space keeps its place on the first line
        let place = head.chars().count() + 1;
        for (i, line) in wrap(&format!("{} {}", "#".repeat(place), body), HELP_COLS).into_iter().enumerate() {
            out.push(if i == 0 { (y, *head, place, line.chars().skip(place).collect()) } else { (y, "", 0, line) });
            y += 13;
        }
        y += HELP_GAP;
    }
    out
}

pub fn help(c: &mut Canvas, ui: &mut Ui) {
    c.clear(pal::BG);
    big(c, 12, 10, "HELP", pal::AMBER, 2, Align::Left);
    for (y, head, col, text) in help_lines() {
        txt(c, 12, y, head, pal::CYAN);
        txt(c, 12 + (col * SMALL.w) as i32, y, &text, pal::TEXT);
    }
    ui.button(c, Rect::new(340, 566, 120, 24), "ESC  BACK", Act::Key(Key::Escape, Mods::NONE), true);
}

// ---------------------------------------------------------------------------------------------
// overlays over the console

pub struct PauseItem {
    pub label: &'static str,
    pub key: char,
}

pub const PAUSE_ITEMS: [PauseItem; 8] = [
    PauseItem { label: "R  RESUME", key: 'r' },
    PauseItem { label: "S  SAVE GAME", key: 's' },
    PauseItem { label: "L  LOAD GAME", key: 'l' },
    PauseItem { label: "H  HELP", key: 'h' },
    PauseItem { label: "N  NEW GAME", key: 'n' },
    PauseItem { label: "M  MAIN MENU", key: 'm' },
    PauseItem { label: "Q  SAVE AND QUIT", key: 'q' },
    PauseItem { label: "X  QUIT WITHOUT SAVING", key: 'x' },
];

pub fn pause_menu(c: &mut Canvas, ui: &mut Ui, sel: usize, msg: &str) {
    c.fill_rect_alpha(0, 0, W as i32, H as i32, pal::BLACK, 0.6);
    let p = Rect::new(250, 120, 300, 340);
    c.fill_rect(p.x, p.y, p.w, p.h, pal::PANEL);
    c.frame(p.x, p.y, p.w, p.h, pal::AMBER);
    big(c, 400, p.y + 14, "PAUSED", pal::AMBER, 2, Align::Center);
    for (i, it) in PAUSE_ITEMS.iter().enumerate() {
        ui.button(c, Rect::new(p.x + 30, p.y + 56 + i as i32 * 34, p.w - 60, 30), it.label, key(it.key), i == sel);
    }
    if !msg.is_empty() {
        let lines = wrap(msg, 90);
        c.fill_rect(120, p.y + p.h + 6, 560, 8 + 14 * lines.len().min(4) as i32, pal::PANEL);
        for (i, l) in lines.iter().take(4).enumerate() {
            c.text_aligned(400, p.y + p.h + 10 + i as i32 * 14, l, pal::RED, &SMALL, 1, Align::Center);
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub fn quit_dialog(c: &mut Canvas, ui: &mut Ui, q: crate::app::Quitting, tile: &str, label: &str, fraction: f32, waiting: usize, sky: usize) {
    let finishing = matches!(q, crate::app::Quitting::Finishing(_));
    c.fill_rect_alpha(0, 0, W as i32, H as i32, pal::BLACK, 0.6);
    let p = Rect::new(110, 150, 580, 290);
    c.fill_rect(p.x, p.y, p.w, p.h, pal::PANEL);
    c.frame(p.x, p.y, p.w, p.h, pal::AMBER);
    big(c, 400, p.y + 14, if finishing { "FINISHING, THEN QUITTING" } else { "QUIT NOW?" }, pal::AMBER, 2, Align::Center);
    let imagery = !tile.is_empty();
    let head = if imagery {
        format!("5 M IMAGERY {}   {}", tile, label)
    } else if sky > 0 {
        "DOWNLOADING A SKY SURVEY TILE".into()
    } else {
        "THE TRANSFER HAS ENDED".into()
    };
    c.text_aligned(400, p.y + 46, &ellipsize(&head, 92), pal::TEXT, &SMALL, 1, Align::Center);
    if imagery {
        bar(c, Rect::new(p.x + 20, p.y + 64, p.w - 40, 12), fraction, pal::AMBER);
    }
    let rest = if waiting == 0 { "No other download will start.".into() } else { format!("{} waiting. No other download will start.", waiting) };
    c.text_aligned(400, p.y + 84, &rest, pal::DIM, &SMALL, 1, Align::Center);
    let (bx, bw) = (p.x + 40, p.w - 80);
    if !finishing {
        ui.button(c, Rect::new(bx, p.y + 102, bw, 28), "1  ENTER  FINISH THIS TILE AND QUIT", Act::Key(Key::Enter, Mods::NONE), true);
    }
    ui.button(c, Rect::new(bx, p.y + 138, bw, 28), "2  S  STOP AND FINISH AT THE NEXT START", key('s'), false);
    if !finishing {
        ui.button(c, Rect::new(bx, p.y + 174, bw, 28), "3  D  DISCARD PARTIAL FILES AND QUIT", key('d'), false);
        ui.button(c, Rect::new(bx, p.y + 210, bw, 28), "ESC  BACK TO THE GAME", Act::Key(Key::Escape, Mods::NONE), false);
    }
    c.text_aligned(400, p.y + 248, quit_footer(imagery, sky), pal::DIM, &SMALL, 1, Align::Center);
    c.text_aligned(400, p.y + 264, "D removes unfinished files. It leaves completed tiles in place and schedules no retry.", pal::DIM, &SMALL, 1, Align::Center);
}

pub(crate) fn quit_footer(imagery: bool, sky: usize) -> &'static str {
    if imagery {
        "S keeps the CTX download. The next start finishes it before play."
    } else if sky > 0 {
        "S drops partial bytes. The next start fetches this sky tile again before play."
    } else {
        "Completed tiles stay installed."
    }
}

pub fn resume_panel(c: &mut Canvas, ui: &mut Ui, rows: &[(String, String, f32, bool)]) {
    let h = 30 + 18 * rows.len().min(3) as i32;
    let p = Rect::new(100, 448, 600, h);
    c.fill_rect(p.x, p.y, p.w, p.h, pal::PANEL2);
    c.frame(p.x, p.y, p.w, p.h, pal::CYAN);
    c.text_aligned(400, p.y + 6, "FINISHING INTERRUPTED DOWNLOADS BEFORE PLAY", pal::CYAN, &SMALL, 1, Align::Center);
    for (i, (tile, label, fraction, failed)) in rows.iter().take(3).enumerate() {
        let y = p.y + 24 + 18 * i as i32;
        txt(c, p.x + 10, y + 2, tile, pal::TEXT);
        if *failed {
            txt(c, p.x + 90, y + 2, &ellipsize(label, 58), pal::RED);
            ui.button(c, Rect::new(p.x + 450, y, 70, 16), "T TRY AGAIN", key('t'), false);
            ui.button(c, Rect::new(p.x + 524, y, 70, 16), "D DISCARD", key('d'), false);
        } else {
            bar(c, Rect::new(p.x + 90, y + 2, 200, 10), *fraction, pal::CYAN);
            txt(c, p.x + 300, y + 2, &ellipsize(label, 48), pal::DIM);
        }
    }
}

pub fn game_over(c: &mut Canvas, ui: &mut Ui, reason: &str, frame: u32) {
    c.fill_rect_alpha(0, 0, W as i32, H as i32, pal::BLACK, 0.5);
    let p = Rect::new(150, 130, 500, 310);
    c.fill_rect(p.x, p.y, p.w, p.h, pal::PANEL);
    c.frame(p.x, p.y, p.w, p.h, if frame / 20 % 2 == 0 { pal::RED } else { pal::BORDER });
    big(c, 400, p.y + 16, "ROVER LOST", pal::RED, 3, Align::Center);
    for (i, l) in wrap(reason, 70).iter().take(4).enumerate() {
        c.text_aligned(400, p.y + 84 + i as i32 * 14, l, pal::TEXT, &SMALL, 1, Align::Center);
    }
    c.text_aligned(400, p.y + 150, "The last telemetry has arrived. Nothing more will come back.", pal::DIM, &SMALL, 1, Align::Center);
    ui.button(c, Rect::new(p.x + 40, p.y + 186, 190, 30), "L  LOAD A SAVED GAME", key('l'), false);
    ui.button(c, Rect::new(p.x + 270, p.y + 186, 190, 30), "N  NEW GAME", key('n'), false);
    ui.button(c, Rect::new(p.x + 40, p.y + 232, 190, 30), "V  LOOK AT THE DATA", key('v'), false);
    ui.button(c, Rect::new(p.x + 270, p.y + 232, 190, 30), "M  MAIN MENU", key('m'), false);
}

/// The black screen with static that covers everything while the rover cannot be heard.
/// The blackout screen; `noise` is the noise of the radio level (`radio::noise`): at level 0 none, so the screen is black and
/// its words steady, however long the blackout lasts.
pub fn blackout(c: &mut Canvas, b: &Blackout, earth: f64, view: f64, frame: u32, noise: f32) {
    let (w, h) = (200usize, 150usize);
    let mut rgb = vec![0u8; w * h * 3];
    fx::static_screen(&mut rgb, w, h, frame, 0.16 * noise);
    c.blit_rgb_scaled(0, 0, W as i32, H as i32, w, h, &rgb);
    c.fill_rect(0, 0, W as i32, 20, pal::BLACK);
    txt(c, 6, 3, &format!("EARTH {}", utc(earth)), pal::TEXT);
    txt(c, ROVER_CLOCK_X, 3, &format!("ROVER {}", utc(view)), pal::AMBER);
    let flicker = if noise > 0.0 && frame / 7 % 5 == 0 { pal::DIM } else { pal::RED };
    big(c, 400, 188, "BLACKOUT", flicker, 6, Align::Center);
    c.text_aligned(400, 290, "NO SIGNAL FROM THE ROVER", pal::TEXT, &LARGE, 2, Align::Center);
    c.text_aligned(400, 326, b.reason, pal::AMBER, &LARGE, 1, Align::Center);
    let bar_r = Rect::new(200, 372, 400, 14);
    bar(c, bar_r, b.progress(), pal::RED);
    let left = (b.show_s() - b.shown_s).max(0.0);
    c.text_aligned(400, 394, &format!("the picture returns in {:.0} s   -   {} of rover time skipped so far", left.ceil(), fmt_duration(b.skipped_s)), pal::DIM, &SMALL, 1, Align::Center);
    for (i, l) in ["The rover keeps working and stores its readings and path.", "Camera pictures cannot be stored: this time is lost. You cannot rewind.", "When the link is back the stored readings and the track are sent to Earth."].iter().enumerate() {
        c.text_aligned(400, 440 + i as i32 * 14, l, pal::DIM, &SMALL, 1, Align::Center);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn count_non_bg(c: &Canvas) -> usize {
        c.px.iter().filter(|p| **p != pal::BG).count()
    }

    #[test]
    fn skipping_the_hidden_part_of_the_sky_preserves_every_loading_pixel() {
        let p = Rect::new(80, 80, 640, 440);
        let (mut reference, mut actual) = (Canvas::new(W, H), Canvas::new(W, H));
        for w in [400, 512, 640, 800, 1024, 1600, 2048] {
            for c in [&mut reference, &mut actual] { c.set_scale(w as f32 / W as f32); }
            backdrop(&mut reference, w, 1.7);
            reference.fill_rect_alpha(0, 0, W as i32, H as i32, pal::BLACK, 0.55);
            reference.fill_rect(p.x, p.y, p.w, p.h, pal::PANEL);
            loading_backdrop(&mut actual, w, 1.7, p);
            assert!(reference.px == actual.px, "loading screen at {w}");
        }
    }

    #[test]
    fn the_backdrop_and_the_menu_draw_something() {
        let mut c = Canvas::new(W, H);
        let mut ui = Ui::default();
        let items = vec![MenuItem { label: "N  NEW GAME".into(), act: key('n'), enabled: true }, MenuItem { label: "C  CONTINUE".into(), act: key('c'), enabled: false }];
        menu(&mut c, &mut ui, 3, 1.0, 0, &items, &["data ok".to_string()], Some("hello"));
        assert!(count_non_bg(&c) > W * H / 2);
        assert_eq!(ui.hits.len(), 1, "a disabled item is not clickable");
        // the sky is dark at the top and bright at the horizon, the ground is reddish brown
        let top = unpack(c.get(10, 2));
        let horizon = unpack(c.get(20, 290));
        let ground = unpack(c.get(700, 520));
        assert!(horizon[0] as u32 + horizon[1] as u32 > top[0] as u32 + top[1] as u32);
        assert!(ground[0] > ground[2], "{:?}", ground);
    }

    #[test]
    fn the_quit_dialog_explains_which_partial_files_are_kept() {
        assert!(quit_footer(true, 0).contains("next start") && quit_footer(true, 0).contains("keeps"));
        assert!(quit_footer(false, 1).contains("next start") && quit_footer(false, 1).contains("drops"));
    }

    fn layout_of(draw: impl FnOnce(&mut Canvas, &mut Ui)) -> Vec<String> {
        let mut c = Canvas::new(W, H);
        c.marks = Some(Vec::new());
        draw(&mut c, &mut Ui::default());
        crate::gfx::layout_faults(&c.marks.take().unwrap())
    }

    /// The menu (with a notice under all its items and the panel of the imagery stopped at the last quit), every state of the
    /// quit dialog, the pause menu with a long message and the lost rover write no text over another and hide none.
    #[test]
    fn no_text_of_the_menu_and_the_dialogs_is_written_over_another() {
        let item = |l: &str| MenuItem { label: l.into(), act: key('n'), enabled: true };
        let info: Vec<String> = (0..4).map(|i| format!("line {} of what the menu says about the data, the saves and the sources", i)).collect();
        let mut all = Vec::new();
        for n in [5, 6] {
            let items: Vec<MenuItem> = (0..n).map(|i| item(&format!("{}  ITEM", i))).collect();
            all.extend(layout_of(|c, ui| {
                menu(c, ui, 3, 1.0, 0, &items, &info, Some("volume 70.9 %"));
                if n == 5 {
                    let rows: Vec<(String, String, f32, bool)> = (0..3).map(|i| (format!("E13{}_N-08", i), "made 40 % of the tile".to_string(), 0.4, i == 1)).collect();
                    resume_panel(c, ui, &rows);
                }
            }));
        }
        let quits = [crate::app::Quitting::Ask, crate::app::Quitting::Finishing(None)];
        for (q, (tile, waiting, sky)) in quits.iter().flat_map(|q| [("E136_N-08", 0, 0), ("E136_N-08", 3, 2), ("E136_N-08", 1, 1), ("", 0, 4)].map(|v| (*q, v))) {
            all.extend(layout_of(|c, ui| quit_dialog(c, ui, q, tile, "downloading 128 of 4096 MB of the CTX strips", 0.3, waiting, sky)).into_iter().map(|f| format!("quit {:?} {} {} {}: {}", q, tile, waiting, sky, f)));
        }
        all.extend(layout_of(|c, ui| pause_menu(c, ui, 2, &"the game could not be saved: the disk is full. ".repeat(8))));
        for reason in ["EARTH BELOW HORIZON, NO RELAY IN VIEW", crate::comms::BLINDED_REASON] {
            let b = Blackout { from: 1.6e9, to: None, shown_s: 3.0, reason, skipped_s: 86_400.0 };
            all.extend(layout_of(|c, _| blackout(c, &b, 1.6e9 + 900.0, 1.6e9, 3, 1.0)).into_iter().map(|f| format!("blackout: {}", f)));
        }
        let job = Job::new();
        *job.ctx.lock().unwrap() = Some((TileId::containing(137.4, -4.6).unwrap(), std::sync::Arc::new(crate::ctx::Progress::new())));
        *job.warnings.lock().unwrap() = vec!["the sky survey tiles of this view are not on this computer yet: they are downloaded when the view needs them".repeat(2); 3];
        let title = "Gale crater 4\u{b0}35'22\"S 137\u{b0}26'30\"E\n2024-05-20 07:30:00 UTC, randomness 2, radio level 1, camera mast 150 m";
        all.extend(layout_of(|c, ui| loading(c, ui, Some(&job), title, 0, 0.0, None)).into_iter().map(|f| format!("loading: {}", f)));
        all.extend(layout_of(|c, ui| loading(c, ui, None, title, 0, 0.0, Some(&"no such file or directory: data/mola/megt90n000eb.img. ".repeat(8)))).into_iter().map(|f| format!("loading error: {}", f)));
        all.extend(layout_of(|c, ui| game_over(c, ui, &"the rover drove into a crater wall far steeper than its wheels can climb. ".repeat(5), 0)));
        // the new game form, with the longest autosave it takes and a wrong one
        for autosave in ["1000000", "5"] {
            let mut s = Setup::new(1.0, 1.6e9, None);
            s.autosave.set(autosave);
            s.seed.set("12345678901234567890");
            all.extend(layout_of(|c, ui| setup(c, ui, &s, None, None)).into_iter().map(|f| format!("setup {}: {}", autosave, f)));
        }
        assert!(all.is_empty(), "{} faults:\n{}", all.len(), all.join("\n"));
    }

    #[test]
    fn the_setup_screen_lists_fields_places_and_buttons() {
        let mut c = Canvas::new(W, H);
        let mut ui = Ui::default();
        let s = Setup::new(1.0, 1.6e9, None);
        setup(&mut c, &mut ui, &s, None, None);
        let rows = ui.hits.iter().filter(|h| matches!(h.act, Act::Row(LIST_FIELD, _))).count();
        assert_eq!(rows, FIELDS);
        let places = ui.hits.iter().filter(|h| matches!(h.act, Act::Row(LIST_PRESET, _))).count();
        assert_eq!(places, PLACE_ROWS.min(PRESETS.len()), "the places list shows a window of its rows");
        let whens = ui.hits.iter().filter(|h| matches!(h.act, Act::Row(LIST_WHEN, _))).count();
        assert_eq!(whens, WHEN_ROWS.min(WHENS.len()), "and so does the dates list");
        assert!(ui.hits.iter().any(|h| h.act == Act::Key(Key::Enter, Mods::NONE)));
        // clicking inside a field row finds that field
        let r = field_rect(F_DATE);
        assert_eq!(ui.at(r.x + 5, r.y + 5).map(|h| h.act), Some(Act::Row(LIST_FIELD, F_DATE)));
    }

    #[test]
    fn the_hints_beside_the_places_stop_before_them() {
        // the lists are drawn over whatever is at their right: a hint that runs into them is cut off
        let (places_x, places_bottom) = (places_rect().x, when_rect().bottom());
        for (i, hint) in FIELD_HINTS.iter().enumerate() {
            let r = field_rect(i);
            if r.y + 25 < places_bottom {
                let end = r.x + SMALL.width_of(hint, 1) as i32;
                assert!(end < places_x, "the hint of {} ends at {} where the places start at {}: {:?}", FIELD_NAMES[i], end, places_x, hint);
            }
        }
    }

    #[test]
    fn the_radio_level_has_a_row_with_buttons_and_every_word_beside_the_fields_stops_before_the_places() {
        let mut c = Canvas::new(W, H);
        let mut ui = Ui::default();
        let s = Setup::new(1.0, 1.6e9, None);
        setup(&mut c, &mut ui, &s, None, None);
        // the radio level has a row of its own between the randomness and the max slope, and so do its - and + buttons
        assert!(field_rect(F_LEVEL).y < field_rect(F_RADIO).y && field_rect(F_RADIO).y < field_rect(F_SLOPE).y);
        for (key, row) in [(5, F_LEVEL), (6, F_LEVEL), (1, F_RADIO), (12, F_RADIO), (9, F_SLOPE), (10, F_SLOPE)] {
            let h = ui.hits.iter().find(|h| h.act == fkey(key)).unwrap_or_else(|| panic!("F{} has a button", key));
            assert_eq!(h.rect.y, field_rect(row).y, "the button of F{} is beside the field {}", key, FIELD_NAMES[row]);
            assert!(h.rect.x >= 480 && h.rect.right() < LEVEL_WORD_X, "the button of F{} is between the field and its word", key);
        }
        // the buttons are clicked where they are drawn: the - of the radio level is not the - of another row
        let minus = ui.hits.iter().find(|h| h.act == fkey(1)).unwrap().rect;
        assert_eq!(ui.at(minus.x + 3, minus.y + 3).map(|h| h.act), Some(fkey(1)));
        // a word that is cut off by the places panel (it is drawn over the right of the form) is not a word
        let words = [0.0f32, 0.4, 1.0, 1.6, 2.0].map(level_word).into_iter().chain([0.0f32, 0.5, 1.0, 1.4, 2.0].map(crate::radio::name)).chain([4.0, 10.0, 14.0, 20.0, 45.0].map(slope_name)).collect::<Vec<_>>();
        for w in words {
            let end = LEVEL_WORD_X + SMALL.width_of(w, 1) as i32;
            assert!(end <= 616 - 2, "{:?} ends at {} where the places start at 616", w, end);
        }
    }

    #[test]
    fn the_help_ends_above_its_button() {
        let lines = help_lines();
        let y = lines.last().map_or(0, |l| l.0 + 13);
        assert!(y <= 566, "the help text ends at {} and the button starts at 566", y);
        for (_, head, col, text) in &lines {
            let end = 12 + ((col + text.chars().count()) * SMALL.w) as i32;
            assert!(end <= W as i32 - 4, "{:?} ends at {}", text, end);
            assert!(head.is_empty() || (*col == head.chars().count() + 1 && text.starts_with(' ')), "the heading {:?} keeps its place", head);
        }
        assert_eq!(lines.iter().filter(|l| !l.1.is_empty()).count(), HELP.len(), "every heading starts a line");
        let all = HELP.iter().map(|(h, b)| format!("{} {}", h, b)).collect::<Vec<_>>().join("\n");
        for word in ["reductor", "panic", "red button", "log scale", "Max slope", "--allow-params-edit", "Radio level", "multispectrum", "thermal triple", "3D slope", "BACK TO OP", "Ctrl", "one arc second", "deg min sec", "auto camera", "Shift+O", "viewer only", "3 vehicles at most", "galaxy", "Ctrl+O", "Quitting during a 5 m download", "camera mast", "Solar particle", "extreme mode"] {
            assert!(all.contains(word), "the help does not mention {:?}", word);
        }
    }

    /// The saves list has the autosave of every game, the newest first, then the manual slots; a list longer than the
    /// screen shows the part with the selected row, whose game is named in full under the list.
    #[test]
    fn the_saves_list_has_every_autosave_first_and_scrolls_to_the_selected_row() {
        let info = |slot: u32, saved: &str, game: &str| SlotInfo { slot, label: game.into(), game: game.into(), saved: saved.into(), game_time: "2021-03-10 12:00:00".into(), lon: 137.4, lat: -4.6, odometer_km: 0.0, health: 100.0, level: 1.0, dead: false };
        let mut slots = vec![info(0, "2026-12-01 10:00:00", ""), info(3, "2026-12-24 09:00:00", "Gale crater, Curiosity lands, started 2026-12-24 08:00:00.0 UTC")];
        for k in 0..30 {
            slots.push(info(save::AUTO_FIRST + k, &format!("2026-12-{:02} 10:00:00", 2 + k % 22), &format!("game {}", k)));
        }
        let long = crate::app::game_name("4°35'22.20\"S 137°26'30.12\"E", "2026-08-31 17:43:46 UTC", 1.65e9);
        slots[0].game.clone_from(&long);
        slots[0].odometer_km = 0.023;
        let rows = save_rows(&slots);
        assert_eq!(rows.len(), 31 + MAX_SLOT as usize, "every autosave, then the 20 slots");
        assert_eq!(rows[31..], (1..=MAX_SLOT).collect::<Vec<_>>()[..]);
        let saved = |slot: u32| slots.iter().find(|s| s.slot == slot).unwrap().saved.clone();
        assert!(rows[..31].windows(2).all(|w| saved(w[0]) >= saved(w[1])), "the newest autosave first");
        assert_eq!(*rows.get(30).unwrap(), 0, "the old shared autosave is the oldest here");
        let mut c = Canvas::new(W, H);
        for sel in [rows[0], 0, 3, MAX_SLOT] {
            let mut ui = Ui::default();
            c.marks = Some(Vec::new());
            saves(&mut c, &mut ui, SaveMode::Load, &slots, sel as usize, "", false);
            let shown: Vec<usize> = ui.hits.iter().filter_map(|h| match h.act { Act::Row(LIST_SLOT, s) => Some(s), _ => None }).collect();
            assert_eq!(shown.len(), SLOT_ROWS);
            assert!(shown.contains(&(sel as usize)), "slot {} is on the screen", sel);
            let marks = c.marks.take().unwrap();
            assert!(crate::gfx::layout_faults(&marks).is_empty(), "slot {}: {:?}", sel, crate::gfx::layout_faults(&marks));
            let texts: Vec<String> = marks.into_iter().filter_map(|m| m.text).collect();
            assert!(texts.iter().any(|t| t.contains(" of 51 ")), "the list says it scrolls: {:?}", texts);
            if sel == 0 {
                assert!(texts.join(" ").contains(&format!("game: {long}")), "{texts:?}");
                assert!(texts.iter().any(|t| t == "23 m"));
            }
            if sel == 3 {
                assert!(texts.iter().any(|t| t == "game: Gale crater, Curiosity lands, started 2026-12-24 08:00:00.0 UTC"), "{:?}", texts);
            }
        }
    }

    #[test]
    fn saves_and_help_and_overlays_draw() {
        let mut c = Canvas::new(W, H);
        let mut ui = Ui::default();
        let slots = vec![SlotInfo { slot: 0, label: "autosave".into(), game: String::new(), saved: "2026-12-21 20:00:00".into(), game_time: "2021-03-10 12:00:00".into(), lon: 137.4, lat: -4.6, odometer_km: 3.2, health: 99.0, level: 1.0, dead: false }];
        saves(&mut c, &mut ui, SaveMode::Load, &slots, 0, "", false);
        assert_eq!(ui.hits.iter().filter(|h| matches!(h.act, Act::Row(LIST_SLOT, _))).count(), SLOT_ROWS);
        ui.clear();
        help(&mut c, &mut ui);
        assert!(count_non_bg(&c) > 2000);
        let red_under_the_menu = |c: &Canvas| (466..500).any(|y| (120..680).any(|x| c.get(x, y) == pal::RED));
        c.clear(pal::BG);
        ui.clear();
        pause_menu(&mut c, &mut ui, 1, "");
        assert_eq!(ui.hits.len(), PAUSE_ITEMS.len());
        assert!(!red_under_the_menu(&c));
        c.clear(pal::BG);
        ui.clear();
        pause_menu(&mut c, &mut ui, 1, "NOT SAVED, SO NOT QUITTING: cannot create saves/slot0: File exists (os error 17)");
        assert!(red_under_the_menu(&c), "the reason is drawn under the menu");
        ui.clear();
        game_over(&mut c, &mut ui, "fell from a cliff", 0);
        assert_eq!(ui.hits.len(), 4);
        let b = Blackout { from: 0.0, to: None, shown_s: 12.0, reason: "FAR SIDE OF MARS", skipped_s: 4000.0 };
        blackout(&mut c, &b, 1.6e9, 1.6e9, 5, 1.0);
        assert!(count_non_bg(&c) > W * H / 2);
    }

    /// At radio level 0 the blackout is a black screen with steady words: no static and no flicker, frame after frame. At the
    /// other levels its static is as strong as the noise of the level.
    #[test]
    fn the_blackout_has_no_static_and_no_flicker_at_radio_level_0() {
        let b = Blackout { from: 0.0, to: None, shown_s: 12.0, reason: "FAR SIDE OF MARS", skipped_s: 4000.0 };
        let draw = |frame: u32, level: f32| {
            let mut c = Canvas::new(W, H);
            blackout(&mut c, &b, 1.6e9, 1.6e9, frame, crate::radio::noise(level));
            c
        };
        // the band between the clocks and the big word holds nothing but the static
        let static_of = |c: &Canvas| (30..150).flat_map(|y| (0..W as i32).map(move |x| (x, y))).map(|(x, y)| unpack(c.get(x, y)).iter().map(|&v| v as u32).sum::<u32>()).sum::<u32>();
        // frames 0 to 6 of every 35 are those of the flicker
        let (still, later) = (draw(10, 0.0), draw(3, 0.0));
        assert_eq!(static_of(&still), 0, "no static at level 0");
        assert!(still.px == later.px, "no flicker and no static at level 0: every frame is the same");
        let (half, full, next) = (static_of(&draw(10, 0.5)), static_of(&draw(10, 1.0)), draw(11, 1.0));
        assert!(half > 0 && full > 3 * half, "the static follows the level: {} at 0.5, {} at 1", half, full);
        assert!(next.px != draw(10, 1.0).px, "the static moves from frame to frame");
    }
}
