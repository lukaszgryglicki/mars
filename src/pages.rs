//! The pages of the operator console: shared drawing helpers, the frame (top bar, tabs, message line), the camera
//! page and the sensors page. The other pages live in `charts`, `mappage` and `panels`.

use crate::clock;
use crate::comms::LinkKind;
use crate::ctx::{Progress, Stage, TileId};
use crate::env::{dust_class, Env};
use crate::fx;
use crate::game::*;
use crate::gfx::*;
use crate::polar;
use crate::prefs::Prefs;
use crate::render::{sag, CamMode};
use crate::sim::Level;
use crate::sky::{craft_in_front, Projector, CRAFT_RADIUS_M, ROVER_NAME};
use crate::telemetry::{ch, Pose, Reading, CHANNELS, NCH};
use crate::ui::*;
use crate::units::{fmt_duration, Quantity as Q, Units};
use crate::util::*;
use std::sync::Arc;

pub const LIST_SENS: u16 = 1;
pub const LIST_CHART: u16 = 2;
pub const LIST_CMD: u16 = 3;
pub const LIST_OBJ: u16 = 4;
pub const LIST_SET: u16 = 5;
pub const LIST_PLAN: u16 = 6;
/// The fields of the dialog that types a number, and the small buttons of a number in the settings (row * 3 + the button:
/// 0 smaller, 1 larger, 2 type).
pub const LIST_ENTRY: u16 = 7;
pub const LIST_SET_BTN: u16 = 8;
/// A button (or a part of a line) that opens the dialog of E for its page (`entry::Target::of_page`) with the focus on one of
/// its numbers: the index of the field.
pub const LIST_TYPE: u16 = 9;
pub const AREA_CAMERA: u16 = 1;
pub const AREA_MAP: u16 = 2;
pub const AREA_CHART: u16 = 3;
pub const AREA_PROFILE: u16 = 4;

pub const TOP_H: i32 = 20;
pub const TAB_Y: i32 = 20;
pub const CONTENT_Y: i32 = 42;
pub const CONTENT_H: i32 = 516;
pub const LOG_Y: i32 = 560;
pub const CAM_H: i32 = 420;

/// Everything a page needs to draw itself.
pub struct Draw<'a> {
    pub c: &'a mut Canvas,
    pub ui: &'a mut Ui,
    pub prefs: &'a Prefs,
    /// Counts drawn frames (drives the noise).
    pub frame: u32,
    /// Real seconds since the program started.
    pub t: f64,
}

pub fn txt(c: &mut Canvas, x: i32, y: i32, s: &str, col: Color) -> i32 {
    c.text(x, y, s, col, &SMALL, 1)
}

pub fn txt_r(c: &mut Canvas, x: i32, y: i32, s: &str, col: Color) {
    c.text_aligned(x, y, s, col, &SMALL, 1, Align::Right);
}

pub fn big(c: &mut Canvas, x: i32, y: i32, s: &str, col: Color, scale: i32, align: Align) {
    c.text_aligned(x, y, s, col, &LARGE, scale, align);
}

pub fn utc(t: f64) -> String {
    clock::format_utc(t)
}

/// Hours as hh:mm:ss.
pub fn hms(h: f64) -> String {
    let s = (h.rem_euclid(24.0) * 3600.0).floor() as u64;
    format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

pub fn compass_point(deg: f64) -> &'static str {
    const P: [&str; 16] = ["N", "NNE", "NE", "ENE", "E", "ESE", "SE", "SSE", "S", "SSW", "SW", "WSW", "W", "WNW", "NW", "NNW"];
    P[((wrap360(deg) / 22.5).round() as usize) % 16]
}

pub fn level_colour(l: Level) -> Color {
    match l {
        Level::Info => pal::TEXT,
        Level::Warn => pal::AMBER,
        Level::Alert => pal::RED,
    }
}

pub fn state_colour(label: &str) -> Color {
    match label {
        "COMPLETED" => pal::GREEN,
        "EXECUTING" => pal::CYAN,
        "RECEIVED" => pal::TEXT,
        "IN FLIGHT" => pal::MAGENTA,
        "CANCELLED" => pal::DIM,
        _ => pal::RED,
    }
}

pub fn link_colour(kind: LinkKind) -> Color {
    match kind {
        LinkKind::Direct => pal::GREEN,
        LinkKind::Relay => pal::CYAN,
        LinkKind::Relay2 => pal::MAGENTA,
        LinkKind::ViaRover => pal::AMBER,
        LinkKind::Chain => pal::WHITE,
        LinkKind::None => pal::RED,
    }
}

/// Value of a telemetry channel as text in the operator's units (longitude and latitude in the chosen style, the field of
/// view too); "-" for one that has no value (the mast of an orbiter).
pub fn channel_text(prefs: &Prefs, i: usize, v: f64) -> String {
    match i {
        _ if v.is_nan() => "-".to_string(),
        ch::CAM_FOV => prefs.units.fov(v),
        ch::CAM_AZ | ch::CAM_EL => aim_text(i, v, 4),
        ch::LON => prefs.units.coord(v, false),
        ch::LAT => prefs.units.coord(v, true),
        ch::WIND_DIR => format!("{:03.0}\u{b0} {}", v, compass_point(v)),
        ch::CLOUDS | ch::HUMIDITY | ch::HEALTH | ch::LINK_Q => format!("{:.0} %", v),
        ch::LIGHT_TIME => fmt_duration(v),
        ch::POWER_RTG => prefs.units.fmt_sig(crate::units::Quantity::Power, v, crate::telemetry::RTG_OUTPUT_SIG),
        _ => CHANNELS[i].format(&prefs.units, v),
    }
}

/// The heading (with its point of the compass) or the tilt of a camera, with `dec` decimals.
fn aim_text(i: usize, v: f64, dec: usize) -> String {
    if i == ch::CAM_AZ {
        format!("{:.*}\u{b0} {}", dec, v, compass_point(v))
    } else {
        format!("{:+.*}\u{b0}", dec, v)
    }
}

/// The next unit of a reading (U on the sensors page): of its quantity, or the style of the field of view.
fn next_unit(prefs: &mut Prefs, i: usize) {
    if let Some(q) = CHANNELS[i].q {
        prefs.units.cycle(q);
    } else if i == ch::CAM_FOV {
        prefs.units.cycle_fov_style();
    }
}

// ---------------------------------------------------------------------------------------------
// the frame around every page

/// Where the rover clock starts in the top bar (the blackout screen has the same bar).
pub const ROVER_CLOCK_X: i32 = 166;
/// Where the buttons of `system_pad` start in the top bar.
const PAD_X: i32 = 500;

/// The volume as the top bar writes it, and whether it is muted.
fn volume_readout(prefs: &Prefs) -> (String, bool) {
    if prefs.no_sound {
        ("OFF".to_string(), false)
    } else if prefs.muted {
        ("MUTE".to_string(), true)
    } else {
        (format!("{}%", trim_num(prefs.volume as f64 * 100.0, 1)), false)
    }
}

/// The top-bar buttons of what has no page of its own: the menu (Esc), the pause (P), the volume (`,` and `.`; the readout
/// between them mutes, `/`) and a screenshot (F12). `paused` is None where the game cannot be paused (a blackout).
pub fn system_pad(c: &mut Canvas, ui: &mut Ui, prefs: &Prefs, paused: Option<bool>) {
    let key = |ch: char| Act::Key(Key::Char(ch), Mods::NONE);
    ui.button(c, Rect::new(PAD_X, 2, 32, 16), "MENU", Act::Key(Key::Escape, Mods::NONE), false);
    if let Some(on) = paused {
        ui.button(c, Rect::new(PAD_X + 34, 2, 38, 16), "PAUSE", key('p'), on);
    }
    ui.button(c, Rect::new(PAD_X + 78, 2, 16, 16), "-", key(','), false);
    let (readout, muted) = volume_readout(prefs);
    ui.button(c, Rect::new(PAD_X + 96, 2, 36, 16), &readout, key('/'), muted);
    ui.button(c, Rect::new(PAD_X + 134, 2, 16, 16), "+", key('.'), false);
    ui.button(c, Rect::new(PAD_X + 156, 2, 32, 16), "SHOT", Act::Key(Key::F(12), Mods::NONE), false);
}

/// Where the top bar draws the clock of the vehicle on show as the button that turns to the next vehicle (O).
pub fn vehicle_button(clock: &str) -> Rect {
    Rect::new(ROVER_CLOCK_X - 3, 1, SMALL.width_of(clock, 1) as i32 + 6, TOP_H - 2)
}

/// What the message line says of the data made in the background, with how far the first job is (None when nothing
/// runs): "DATA: CTX E136_N-08 downloading 42% +1" (the tile that goes first, its stage, and how many more there are).
pub fn busy_badge(jobs: &[(TileId, Arc<Progress>)]) -> Option<(String, f32)> {
    let (t, p) = jobs.first()?;
    let what = match p.stage() {
        Stage::Download => "downloading",
        Stage::Extract => "unpacking",
        Stage::Convert => "converting",
        _ => "queued",
    };
    let more = if jobs.len() > 1 { format!(" +{}", jobs.len() - 1) } else { String::new() };
    Some((format!("DATA: CTX {} {} {:.0}%{}", t.name(), what, p.fraction() * 100.0, more), p.fraction()))
}

/// The badge of the tiles of the maps of the sky that are being downloaded (no share of the work is known).
pub fn sky_badge(a: &crate::skymaps::Activity) -> (String, f32) {
    (format!("DATA: SKY {} {} tile{}", a.what, a.tiles, if a.tiles == 1 { "" } else { "s" }), 0.0)
}

/// What the badge of the background work says: the CTX tiles first, else the tiles of the sky.
pub fn badge_of(g: &Game) -> Option<(String, f32)> {
    busy_badge(&g.background_jobs()).or_else(|| g.sky_downloads().map(|a| sky_badge(&a)))
}

/// The badge of the background work at the right of the first message line, left of "PAUSED" when the game is paused.
pub fn busy_rect(paused: bool) -> Rect {
    let w = 244;
    let right = if paused { W as i32 - 88 } else { W as i32 - 6 };
    Rect::new(right - w, LOG_Y + 2, w, 15)
}

/// Clears the rows between the tabs, the page and the message line, which no page owns, before a page is drawn: the titles of
/// the boxes at the top of a page reach up into them.
pub fn clear_gaps(c: &mut Canvas) {
    c.fill_rect(0, TAB_Y + 20, W as i32, CONTENT_Y - TAB_Y - 20, pal::BG);
    c.fill_rect(0, CONTENT_Y + CONTENT_H, W as i32, LOG_Y - CONTENT_Y - CONTENT_H, pal::BG);
}

pub fn frame(d: &mut Draw, g: &mut Game) {
    let reading = g.reading().cloned();
    let c = &mut *d.c;
    c.fill_rect(0, 0, W as i32, TOP_H, pal::PANEL2);
    c.hline(0, TOP_H - 1, W as i32, pal::BORDER);
    let earth = g.sim.earth_time();
    let (view, live) = g.view();
    txt(c, 6, 3, &format!("EARTH {}", utc(earth)), pal::TEXT);
    // the clock of the vehicle on show is a button on every page: a click on it (or O) turns to the next vehicle
    let clock = if !live && reading.is_none() { format!("{} ----/--/-- --:--:--", g.vehicle.short()) } else { format!("{} {}", g.vehicle.short(), utc(view)) };
    let r = vehicle_button(&clock);
    c.fill_rect(r.x, r.y, r.w, r.h, if d.ui.hovered(r) { pal::BORDER } else { pal::PANEL });
    c.frame(r.x, r.y, r.w, r.h, pal::BORDER);
    txt(c, ROVER_CLOCK_X, 3, &clock, if g.on_orbiter() { pal::GREEN } else { pal::AMBER });
    d.ui.add(r, Act::Key(Key::Char('o'), Mods::NONE));
    if !live {
        txt(c, 324, 3, "NO LINK", pal::RED);
        txt(c, 414, 3, if reading.is_some() { "DATA HELD" } else { "NO DATA" }, pal::AMBER);
    } else if let Some(r) = &reading {
        if r.link.up() {
            let rq = g.radio_of(d.prefs, r.link.quality);
            txt(c, 324, 3, &format!("{} {:.0}%", r.link.route.bar_text(), rq * 100.0), link_colour(r.link.kind));
        } else {
            txt(c, 324, 3, "NO LINK", pal::RED);
        }
        txt(c, 414, 3, &format!("LIGHT {}", fmt_duration(g.owlt())), pal::CYAN);
    }
    if let Some(r) = &reading {
        txt_r(c, W as i32 - 6, 3, &format!("RTG {:.7}%", r.rtg_frac * 100.0), pal::GREEN);
    }
    system_pad(c, d.ui, d.prefs, Some(g.paused));
    // page tabs
    for (i, p) in Page::ALL.iter().enumerate() {
        let r = Rect::new(i as i32 * 100, TAB_Y, 100, 20);
        d.ui.button(c, r, &format!("F{} {}", p.number(), p.label()), Act::Key(Key::F(p.number()), Mods::NONE), *p == g.page);
    }
    // message line
    c.fill_rect(0, LOG_Y, W as i32, H as i32 - LOG_Y, pal::PANEL);
    c.hline(0, LOG_Y, W as i32, pal::BORDER);
    // data made in the background (a CTX tile downloaded or converted, tiles of the sky downloaded): a badge on every page, a
    // click shows the list (F6)
    let busy = badge_of(g).map(|b| (b, busy_rect(g.paused)));
    let lines = g.sim.log_recent(3);
    for (i, l) in lines.iter().rev().enumerate() {
        let text = format!("{} {}", &utc(l.t)[11..], l.v.text);
        let chars = match &busy {
            Some((_, r)) if i == 0 => ((r.x - 14) / SMALL.w as i32) as usize,
            _ => 130,
        };
        txt(c, 6, LOG_Y + 2 + i as i32 * 13, &ellipsize(&text, chars), level_colour(l.v.level));
    }
    if let Some(((text, done), r)) = busy {
        c.fill_rect(r.x, r.y, r.w, r.h, if d.ui.hovered(r) { pal::BORDER } else { pal::PANEL2 });
        c.fill_rect(r.x + 1, r.y + r.h - 3, ((r.w - 2) as f32 * done) as i32, 2, pal::CYAN);
        // the frame pulses while the work goes on, so that a stalled percentage still shows that something runs
        c.frame(r.x, r.y, r.w, r.h, if (d.t * 2.0) as i64 % 2 == 0 { pal::CYAN } else { pal::BORDER });
        txt(c, r.x + 4, r.y + 1, &ellipsize(&text, ((r.w - 8) / SMALL.w as i32) as usize), pal::CYAN);
        d.ui.add(r, Act::Key(Key::F(6), Mods::NONE));
    }
    if g.paused {
        big(c, W as i32 - 8, LOG_Y + 8, "PAUSED", pal::AMBER, 2, Align::Right);
    } else if g.rebuilding() {
        txt_r(c, W as i32 - 8, LOG_Y + 26, "re-centring the 3D terrain...", pal::DIM);
    }
    // a slope has stopped the rover and Earth knows it: the panic button is one click away on every page, over the page
    let alarm = g.sim.slope_fault_known();
    if alarm {
        c.overlay();
        let text = "R  RECOVER: A SLOPE STOPPED THE ROVER";
        let w = SMALL.width_of(text, 1) as i32 + 16;
        let r = Rect::new(W as i32 - 6 - w, LOG_Y - 24, w, 20);
        let hot = d.ui.hovered(r);
        c.fill_rect(r.x, r.y, r.w, r.h, if hot { pal::AMBER } else { pal::RED });
        c.frame(r.x, r.y, r.w, r.h, pal::WHITE);
        txt(c, r.x + 8, r.y + 4, text, if hot { pal::BLACK } else { pal::WHITE });
        d.ui.add(r, Act::Key(Key::Char('r'), Mods::NONE));
    }
    // a message of a few seconds over the page (above the panic button when that is there), in lines that fit the screen
    if let Some(t) = g.toast_text() {
        c.overlay();
        let lines = wrap(t, (W - 32) / SMALL.w);
        let w = lines.iter().map(|l| SMALL.width_of(l, 1) as i32).max().unwrap_or(0) + 16;
        let h = 7 + 13 * lines.len() as i32;
        let (x, y) = ((W as i32 - w) / 2, LOG_Y - 4 - h - if alarm { 24 } else { 0 });
        c.fill_rect(x, y, w, h, pal::PANEL2);
        c.frame(x, y, w, h, pal::AMBER);
        for (i, l) in lines.iter().enumerate() {
            txt(c, x + 8, y + 4 + 13 * i as i32, l, pal::AMBER);
        }
    }
}

// ---------------------------------------------------------------------------------------------
// camera

/// The key of each camera mode, in the order of `CamMode::ALL`: 1 to 9, and 0 for the two 3D views (0 goes from one to the
/// other; the buttons say which they mean with Ctrl+0 and Shift+0).
const CAM_MODE_KEYS: [char; 11] = ['1', '2', '3', '4', '5', '6', '7', '8', '9', '0', '0'];

/// What a button of a camera mode sends: its key, with the modifier that tells the two 3D views apart.
fn mode_key(i: usize) -> (char, Mods) {
    match CamMode::ALL[i] {
        CamMode::Elevation3d => ('0', Mods::CTRL),
        CamMode::Slope3d => ('0', Mods::SHIFT),
        _ => (CAM_MODE_KEYS[i], Mods::NONE),
    }
}

pub fn camera(d: &mut Draw, g: &mut Game) {
    let pic = Rect::new(0, CONTENT_Y, W as i32, CAM_H);
    let blackout = g.sim.blackout().is_some();
    let lost = g.sim.game_over().is_some();
    let reading = g.reading().cloned();
    let rq = g.radio_of(d.prefs, reading.as_ref().map_or(1.0, |r| r.link.quality));
    // a link that loses frames holds the last picture (never before there is one)
    let held = g.picture.is_some() && crate::radio::held(d.prefs.radio, rq, &g.sim.chaos, g.real_t);
    let noise = crate::radio::noise(d.prefs.radio);
    let tv = fx::Tv { quality: d.prefs.picture_quality(rq).unwrap_or(1.0), frame: d.frame, t: d.t as f32, scanlines: d.prefs.scanlines, noise: noise * d.prefs.tv_floor() };
    let storm = crate::env::solar_storm(g.view_time(), &g.sim.chaos);
    let signal = fx::Signal { tv, enabled: d.prefs.tv != 0 && d.prefs.radio > 0.0, particles: fx::particle_rate(storm.mag, g.on_orbiter(), noise) };
    let size = ((d.c.sx(pic.x + pic.w) - d.c.sx(pic.x)) as usize, (d.c.sy(pic.y + pic.h) - d.c.sy(pic.y)) as usize);
    let filtered = signal.active() && !lost;
    g.camera_tick(d.prefs, !blackout && !lost && !g.paused && !held, (!lost).then_some((signal, size)));
    match &g.picture {
        Some(_) if !lost && g.signal_picture().is_some() => d.c.blit_canvas(pic.x, pic.y, g.signal_picture().unwrap()),
        Some(img) if !lost && (!filtered || g.signal_pending()) => {
            d.c.blit_camera(pic.x, pic.y, pic.w, pic.h, img.w, img.h, g.signal_rgb().unwrap_or(&img.rgb));
        }
        Some(img) if !lost => {
            let mut rgb = img.rgb.clone();
            signal.paint(&mut rgb, img.w, img.h);
            d.c.blit_rgb_scaled(pic.x, pic.y, pic.w, pic.h, img.w, img.h, &rgb);
        }
        _ => {
            if noise == 0.0 {
                d.c.fill_rect(pic.x, pic.y, pic.w, pic.h, crate::gfx::rgb(0, 0, 0));
            } else {
                let (w, h) = (200usize, 110usize);
                let mut rgb = vec![0u8; w * h * 3];
                fx::static_screen(&mut rgb, w, h, d.frame, if lost { 0.7 } else { 0.35 } * noise);
                d.c.blit_rgb_scaled(pic.x, pic.y, pic.w, pic.h, w, h, &rgb);
            }
            if !lost {
                big(d.c, pic.x + pic.w / 2, pic.y + pic.h / 2 - 10, "WAITING FOR PICTURE", pal::TEXT, 2, Align::Center);
            }
        }
    }
    d.ui.add(pic, Act::Area(AREA_CAMERA));
    // in a rescue mode the weak signal is said on the picture
    let signal = (d.prefs.radio > 1.0 && rq < 0.4).then_some((rq, held));
    camera_overlay(d, g, pic, signal);
    camera_controls(d, g, &reading);
}

/// Degrees between two ticks of the compass tape: wider apart for a wide view, down to a tenth of a degree for a narrow
/// one. A long tick is every third, and 3 steps always divide 90, so N, E, S and W are always on one.
fn tape_step(fov: f64) -> f64 {
    match fov {
        f if f > 110.0 => 15.0,
        f if f > 60.0 => 10.0,
        f if f > 25.0 => 5.0,
        f if f > 6.0 => 1.0,
        f if f > 3.0 => 0.5,
        f if f > 1.5 => 0.2,
        // narrower: 1, 2 or 5 of a power of ten, a tenth to a twenty-fifth of the view (down to the one second view)
        f => {
            let top = f / 10.0;
            let p = 10f64.powf(top.log10().floor());
            [5.0, 2.0, 1.0].into_iter().map(|m| m * p).find(|s| *s <= top * (1.0 + 1e-9)).unwrap_or(p)
        }
    }
}

/// A tick of the compass tape: how far across the picture, which bearing it stands for, and whether it is a long one.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Tick {
    x: i32,
    bearing: f64,
    major: bool,
}

/// The ticks of the compass tape over a picture `width` pixels wide, for a camera looking at bearing `az` with the field
/// of view `fov`. A bearing sits where the camera shows the point of the horizon that far off its axis.
fn tape_ticks(az: f64, fov: f64, width: usize) -> Vec<Tick> {
    let step = tape_step(fov);
    let lens = Projector::new(0.0, 0.0, fov * DEG, width, 1);
    let (first, last) = (((az - fov / 2.0) / step).ceil() as i64, ((az + fov / 2.0) / step).floor() as i64);
    (first..=last)
        .filter_map(|k| {
            let bearing = k as f64 * step;
            let t = (bearing - az) * DEG;
            let (x, _) = lens.project(V3::new(t.sin(), t.cos(), 0.0))?;
            Some(Tick { x: x as i32, bearing, major: k % 3 == 0 })
        })
        .collect()
}

/// The text of a long tick, and whether it is a compass point: N, E, S and W, else the bearing in degrees (to a tenth
/// when the tape is fine).
fn tape_label(bearing: f64, fov: f64) -> (String, bool) {
    let quarter = (bearing / 90.0).round();
    if (bearing - quarter * 90.0).abs() < 1e-6 {
        return (["N", "E", "S", "W"][quarter.rem_euclid(4.0) as usize].to_string(), true);
    }
    let b = bearing.rem_euclid(360.0);
    let step = tape_step(fov);
    let decimals = if step < 1.0 { (-(step.log10() + 1e-9).floor()) as usize } else { 0 };
    (format!("{:.*}", decimals, b), false)
}

fn camera_overlay(d: &mut Draw, g: &Game, pic: Rect, signal: Option<(f32, bool)>) {
    let c = &mut *d.c;
    let (az, fov) = g.sky_shot.as_ref().map_or((g.cam.az, g.cam.fov), |s| (s.az, s.fov));
    let mode = g.picture.as_ref().map_or(g.cam.mode, |img| img.mode);
    // compass tape
    c.fill_rect_alpha(pic.x, pic.y, pic.w, 18, pal::BLACK, 0.55);
    for t in tape_ticks(az, fov, pic.w as usize) {
        let x = pic.x + t.x;
        c.vline(x, pic.y + if t.major { 11 } else { 14 }, if t.major { 7 } else { 4 }, pal::TEXT);
        if t.major {
            let (label, compass) = tape_label(t.bearing, fov);
            // a label centred on a tick at the edge would run off the picture: the tick alone says where it is
            let w = SMALL.width_of(&label, 1) as i32;
            if x - w / 2 >= pic.x && x - w / 2 + w <= pic.x + pic.w {
                c.text_aligned(x, pic.y + 1, &label, if compass { pal::AMBER } else { pal::TEXT }, &SMALL, 1, Align::Center);
            }
        }
    }
    c.fill_rect(pic.x + pic.w / 2 - 1, pic.y + 14, 3, 5, pal::AMBER);
    if g.orbiter_unheard() {
        c.text_shadow(pic.x + 22, pic.y + 24, g.cam.mode.label(), pal::WHITE, &SMALL);
        c.text_shadow(pic.x + 22, pic.y + 37, &format!("NOTHING FROM {} HAS COME YET", g.vehicle.short()), pal::RED, &SMALL);
        return;
    }
    // crosshair
    let (cx, cy) = (pic.x + pic.w / 2, pic.y + pic.h / 2);
    c.hline(cx - 9, cy, 6, pal::WHITE);
    c.hline(cx + 4, cy, 6, pal::WHITE);
    c.vline(cx, cy - 9, 6, pal::WHITE);
    c.vline(cx, cy + 4, 6, pal::WHITE);
    // timestamps like a camera feed
    let Some(marks) = g.picture_marks() else { return };
    let live = g.view().1;
    let mut readings = Vec::new();
    let mut left = |c: &mut Canvas, y: i32, text: &str, col: Color| {
        c.text_shadow(pic.x + 22, y, text, col, &SMALL);
        if g.on_orbiter() {
            readings.push(Rect::new(pic.x + 22, y, SMALL.width_of(text, 1) as i32, SMALL.h as i32));
        }
    };
    let rec = (d.t * 1.5) as i64 % 2 == 0;
    if live && rec && !g.paused {
        c.disc(pic.x + 12, pic.y + 30, 4, pal::RED);
    }
    left(c, pic.y + 24, &format!("{}  {}", mode.label(), utc(marks.time)), pal::WHITE);
    let now = g.sim.earth_time();
    // A subsecond tick can otherwise flip the rounded light time twice per exposure.
    let clock = if live && now - marks.earth < 0.5 { marks.earth } else { now };
    let age = fmt_duration((clock - marks.time).max(0.0));
    if live {
        left(c, pic.y + 37, &format!("LIVE - SHOWS {} AGO", age), pal::AMBER);
    } else {
        left(c, pic.y + 37, &format!("NO WAY TO EARTH: DATA KEPT ON BOARD - LAST FRAME {} OLD", age), pal::RED);
    }
    if let Some((q, held)) = signal {
        let text = format!("WEAK SIGNAL {:.0}%{}", q * 100.0, if held { "  FRAME HELD" } else { "" });
        left(c, pic.y + 50, &text, if q < 0.2 { pal::RED } else { pal::AMBER });
    }
    let mut line = pic.y + 63;
    if marks.no_air {
        left(c, line, "NO ATMOSPHERE: THE VIEW LEAVES OUT THE AIR (SETTINGS)", pal::AMBER);
        line += 13;
    }
    if g.auto.on {
        let status = if g.following().is_some() { "WAITS WHILE THE CAMERA FOLLOWS ITS TARGET".to_string() } else { g.auto.status() };
        left(c, line, &format!("AUTO CAMERA: {}", status), pal::CYAN);
        line += 13;
    }
    if let Some(f) = g.cam.forward {
        let mut side = if f.offset.abs() < 0.05 { String::new() } else { format!(", {:.1}\u{b0} {}", f.offset.abs(), if f.offset > 0.0 { "RIGHT" } else { "LEFT" }) };
        if f.offset_el.abs() >= 0.05 {
            side += &format!(", {:.1}\u{b0} {}", f.offset_el.abs(), if f.offset_el > 0.0 { "UP" } else { "DOWN" });
        }
        left(c, line, &format!("FORWARD: LOOKS THE WAY {} GOES{}  (G STOPS)", if g.on_orbiter() { g.vehicle.short() } else { "THE ROVER" }, side), pal::CYAN);
        line += 13;
    }
    if let Some(t) = g.target() {
        let (text, col) = match g.following() {
            Some(_) => (format!("FOLLOWING {}  (F STOPS)", g.target_label(t)), pal::CYAN),
            None => (format!("TARGET {}  (F FOLLOWS IT)", g.target_label(t)), pal::TEXT),
        };
        left(c, line, &text, col);
    }
    target_mark(c, g, pic);
    if g.on_orbiter() {
        orbit_overlay(c, g, pic, &d.prefs.units, readings);
        picture_key(c, g, pic);
        if g.cam.labels && mode.is_light() {
            sky_labels(c, g, pic, &d.prefs.units);
        }
        return;
    }
    if let Some((sky, tau, clouds)) = marks.weather {
        c.text_aligned(pic.right() - 8, pic.y + 24, &format!("SUN {:+.0}\u{b0}  LTST {}", sky.sun_el.to_degrees(), hms(sky.ltst_h)), pal::WHITE, &SMALL, 1, Align::Right);
        c.text_aligned(pic.right() - 8, pic.y + 37, &format!("DUST {}  CLOUDS {}", dust_class(tau), clouds.label()), pal::AMBER, &SMALL, 1, Align::Right);
    }
    picture_key(c, g, pic);
    // waypoints and other machines in view
    let waypoints = waypoint_marks(g);
    for (n, (lon, lat, col)) in waypoints.iter().enumerate() {
        if let Some((x, y, dist)) = project(g, *lon, *lat, pic) {
            c.line(x, y - 14, x, y, *col);
            c.disc(x, y - 16, 5, *col);
            let label = format!("{} {:.0} m", n + 1, dist);
            c.text_aligned(inside(x, &label, pic), y - 22, &label, *col, &SMALL, 1, Align::Center);
        }
    }
    let Some(SkyShot { eye: Eye::Rover { lon, lat, .. }, .. }) = &g.sky_shot else { return };
    for p in g.sim.catalog.near(g.picture_time(), *lon, *lat, 20_000.0) {
        if let Some((x, y, dist)) = project(g, p.lon, p.lat, pic) {
            let o = &g.sim.catalog.items[p.idx];
            c.frame(x - 6, y - 24, 12, 12, pal::CYAN);
            c.text_aligned(x, y - 23, &o.kind.glyph().to_string(), pal::CYAN, &SMALL, 1, Align::Center);
            let label = format!("{} {:.0} m", o.name, dist);
            c.text_aligned(inside(x, &label, pic), y - 38, &label, pal::CYAN, &SMALL, 1, Align::Center);
        }
    }
    if g.cam.labels && mode.is_light() {
        sky_labels(c, g, pic, &d.prefs.units);
    }
}

/// The target (C, K) where it is in the picture: the corners of a square round it.
fn target_mark(c: &mut Canvas, g: &Game, pic: Rect) {
    let (Some(dir), Some(shot)) = (g.picture_target(), g.sky_shot.as_ref()) else { return };
    let proj = shot.projector(pic.w as usize, pic.h as usize);
    let Some((x, y)) = proj.project(dir) else { return };
    if x < 0.0 || y < 40.0 || x >= pic.w as f64 || y >= pic.h as f64 {
        return;
    }
    let (x, y) = (pic.x + x.round() as i32, pic.y + y.round() as i32);
    for (sx, sy) in [(-1, -1), (1, -1), (1, 1), (-1, 1)] {
        c.hline(if sx < 0 { x - 12 } else { x + 8 }, y + 12 * sy, 5, pal::MAGENTA);
        c.vline(x + 12 * sx, if sy < 0 { y - 12 } else { y + 8 }, 5, pal::MAGENTA);
    }
}

/// What an orbiter's picture says besides the rover's: where it is and what lies below, where the camera looks, and the
/// rover, the plan and the landers of the catalogue where they are in the picture.
fn orbit_overlay(c: &mut Canvas, g: &Game, pic: Rect, u: &Units, mut readings: Vec<Rect>) {
    // over bright ground the lines need their shadow
    let mut right = |c: &mut Canvas, row: i32, text: &str, col: Color| {
        let w = SMALL.width_of(text, 1) as i32;
        let r = Rect::new(pic.right() - 8 - w, pic.y + 24 + 13 * row, w, SMALL.h as i32);
        c.text_shadow(r.x, r.y, text, col, &SMALL);
        readings.push(r);
    };
    let Some(marks) = g.picture_marks() else { return };
    if let Some(f) = marks.fix {
        right(c, 0, &format!("{} ALT {}  {:.2} KM/S  TRACK {:03.0}\u{b0}", g.vehicle.short(), u.fmt(Q::Length, f.alt_m), f.speed_kms, f.heading_deg), pal::WHITE);
        let below = format!("BELOW {} {}", u.coord(f.lat, true), u.coord(f.lon, false));
        let sun = marks.weather.map_or(String::new(), |(sky, ..)| format!("  SUN THERE {:+.0}\u{b0}  LTST {}", sky.sun_el.to_degrees(), hms(sky.ltst_h)));
        right(c, 1, &format!("{}{}", below, sun), pal::AMBER);
        if !f.sunlit {
            right(c, 2, "IN THE SHADOW OF MARS", pal::CYAN);
        }
    }
    if let Some((lon, lat, fp)) = g.orbit_aim() {
        let text = format!("AIM {} {}  {} A PIXEL{}", u.coord(lat, true), u.coord(lon, false), u.fmt(Q::Length, fp), if g.reading_patch() { "  READING CLOSE MAPS..." } else { "" });
        right(c, 3, &text, pal::TEXT);
    }
    let (w, h) = (pic.w as usize, pic.h as usize);
    let height = |lon: f64, lat: f64| g.overview_map().map_or(0.0, |o| o.elevation(lon, lat) as f64);
    let at = |lon: f64, lat: f64, h_m: f64| g.orbit_project(lon, lat, h_m, w, h).filter(|(_, y, _)| *y >= 40.0).map(|(x, y, d)| (pic.x + x as i32, pic.y + y as i32, d));
    for (n, (lon, lat, col)) in waypoint_marks(g).iter().enumerate() {
        if let Some((x, y, _)) = at(*lon, *lat, height(*lon, *lat)) {
            c.disc(x, y, 3, *col);
            c.text_aligned(x, y - 13, &format!("{}", n + 1), *col, &SMALL, 1, Align::Center);
        }
    }
    let Some(shot) = &g.sky_shot else { return };
    let tv = g.picture_time();
    // a name is written where no other is: the rover's first, then the landers nearest the middle of the picture
    let mut taken: Vec<Rect> = Vec::new();
    let mut label = |c: &mut Canvas, x: i32, y: i32, gap: i32, text: &str, col: Color| {
        let w = SMALL.width_of(text, 1) as i32;
        for left in [x + gap, x - gap - w] {
            let r = Rect::new(left - 1, y - 1, w + 2, SMALL.h as i32 + 2);
            let clear = |t: &Rect| r.x >= t.right() || t.x >= r.right() || r.y >= t.bottom() || t.y >= r.bottom();
            if r.x < pic.x || r.right() > pic.right() || !readings.iter().all(clear) {
                continue;
            }
            if taken.iter().all(clear) {
                c.text_shadow(left, y, text, col, &SMALL);
                taken.push(r);
            }
            break;
        }
    };
    if let Some(rover) = shot.bodies.iter().find(|b| b.name == ROVER_NAME) {
        if let (Some((px, py)), Some(d)) = (shot.projector(w, h).project(rover.dir), rover.range_km) {
            if px >= 0.0 && py >= 40.0 && px < w as f64 && py < h as f64 {
                let (x, y) = (pic.x + px as i32, pic.y + py as i32);
                c.ring(x, y, 8, pal::GREEN);
                label(c, x, y - 6, 11, &format!("ROVER {}", u.fmt(Q::Length, d * 1000.0)), pal::GREEN);
            }
        }
    }
    if let Some((lon, lat, fp)) = g.orbit_aim() {
        let reach = (fp * w as f64).clamp(5_000.0, 4_000_000.0);
        let mut seen: Vec<(i32, i32, usize)> = g.sim.catalog.near(tv, lon, lat, reach).iter().filter_map(|p| at(p.lon, p.lat, height(p.lon, p.lat)).map(|(x, y, _)| (x, y, p.idx))).collect();
        let (cx, cy) = (pic.x + pic.w / 2, pic.y + pic.h / 2);
        seen.sort_by_key(|(x, y, _)| (x - cx).pow(2) + (y - cy).pow(2));
        for (x, y, idx) in seen {
            c.frame(x - 5, y - 5, 10, 10, pal::CYAN);
            label(c, x, y - 6, 8, &g.sim.catalog.items[idx].name, pal::CYAN);
        }
    }
}

/// What the colours of the picture stand for, when they are not those of the scene: the three bands of a false-colour
/// picture, and the scale of a 3D view of a map layer. It says it of the picture on show, not of the camera controls.
fn picture_key(c: &mut Canvas, g: &Game, pic: Rect) {
    use crate::mapview::{canvas_colour, legend, local_elevation_colour, Layer};
    let Some(img) = g.picture.as_ref() else { return };
    if let Some(bands) = img.mode.bands() {
        let mut x = pic.right() - 8;
        for (text, col) in bands.iter().zip([rgb(255, 120, 120), rgb(120, 255, 130), rgb(130, 165, 255)]).rev() {
            let w = SMALL.width_of(text, 1) as i32;
            c.text_shadow(x - w, pic.y + 50, text, col, &SMALL);
            x -= w + 14;
        }
    }
    let (layer, caption) = match img.mode {
        CamMode::Elevation3d => (Layer::Elevation, "ELEVATION IN THE VIEW, METRES".to_string()),
        CamMode::Slope3d => (Layer::Slope, format!("SLOPE   THE ROVER CLIMBS {}\u{b0} ON LOOSE SAND", trim_num(g.sim.max_slope(), 1))),
        _ => return,
    };
    // the elevation view has a scale for each thing coloured by heights of its own: the ground in the view, and every body
    // whose disc it shows (the ends of the map of its relief); with none of them there are no heights to tell
    let keys: Vec<(String, Vec<([u8; 3], String)>)> = match layer {
        Layer::Elevation => {
            let scale = |(lo, hi): (f32, f32)| -> Vec<([u8; 3], String)> {
                let decimals = if hi - lo < 12.0 { 1 } else { 0 };
                (0..5).map(|i| i as f32 / 4.0).map(|t| (local_elevation_colour(t), format!("{:+.*}", decimals, lo + (hi - lo) * t))).collect()
            };
            let mut keys: Vec<(String, Vec<([u8; 3], String)>)> = img.body_ranges.iter().take(2).map(|(name, r)| (format!("ELEVATION OF {}, METRES", name.to_uppercase()), scale(*r))).collect();
            if let Some(r) = img.range {
                keys.push((if keys.is_empty() { caption } else { "ELEVATION OF THE GROUND IN THE VIEW, METRES".to_string() }, scale(r)));
            }
            keys
        }
        _ => vec![(caption, legend(layer, None))],
    };
    let cell = 48;
    for (k, (caption, entries)) in keys.iter().rev().enumerate() {
        let w = (entries.len() as i32 * cell).max(SMALL.width_of(caption, 1) as i32) + 12;
        let (x, y) = (pic.x + 6, pic.bottom() - 46 - 44 * k as i32);
        c.fill_rect_alpha(x, y, w, 40, pal::BLACK, 0.6);
        c.text(x + 6, y + 3, caption, pal::WHITE, &SMALL, 1);
        for (i, (col, label)) in entries.iter().enumerate() {
            let sx = x + 6 + i as i32 * cell;
            c.fill_rect(sx, y + 18, cell - 2, 7, canvas_colour(*col));
            c.text_aligned(sx + cell / 2 - 1, y + 26, label, pal::WHITE, &SMALL, 1, Align::Center);
        }
    }
}

/// The top of a label of width `w` that would like to start at `y`, inside the picture (rows `top` to `bottom`): moved down
/// while it would print over a label that is already there (the Earth and its Moon are in the same place), or up when
/// there is no room below. It stays where it is if the picture has no free row for it.
fn free_row(placed: &[Rect], x: i32, y: i32, w: i32, top: i32, bottom: i32) -> i32 {
    let hit = |y: i32| placed.iter().any(|r| x < r.right() && x + w > r.x && y < r.bottom() && y + 13 > r.y);
    let mut down = y;
    while hit(down) && down + 26 <= bottom {
        down += 13;
    }
    if !hit(down) {
        return down;
    }
    let mut up = y;
    while hit(up) && up - 13 >= top {
        up -= 13;
    }
    if hit(up) {
        y
    } else {
        up
    }
}

/// A ring and the name of every body that is in the picture against the sky: the Sun, Phobos, Deimos, planets, and the
/// other vehicles with their distances (the rover in an orbiter's picture has its own mark, `orbit_overlay`). Anything behind
/// a hill is left out. The sky is that of the picture, not of the camera controls.
fn sky_labels(c: &mut Canvas, g: &Game, pic: Rect, u: &Units) {
    let (Some(img), Some(shot)) = (g.picture.as_ref(), g.sky_shot.as_ref()) else { return };
    let proj = shot.projector(pic.w as usize, pic.h as usize);
    let mut placed: Vec<Rect> = Vec::new();
    for b in shot.bodies.iter().filter(|b| b.name != ROVER_NAME) {
        let Some((px, py)) = proj.project(b.dir) else { continue };
        if px < 0.0 || py < 40.0 || px >= pic.w as f64 || py >= pic.h as f64 {
            continue;
        }
        let (ix, iy) = ((px / pic.w as f64 * img.w as f64) as usize, (py / pic.h as f64 * img.h as f64) as usize);
        // a vehicle in front of the ground of the picture is in sight
        let ground = img.depth[iy * img.w + ix] as f64;
        if ground.is_finite() && b.range_km.is_none_or(|d| !craft_in_front(d * 1000.0 - CRAFT_RADIUS_M, ground)) {
            continue;
        }
        let (x, y) = (pic.x + px as i32, pic.y + py as i32);
        let col = if b.range_km.is_some() { pal::GREEN } else { pal::WHITE };
        let text = match b.range_km {
            Some(d) => format!("{} {}", b.name, u.fmt(Q::Length, d * 1000.0)),
            None if b.name == "Sun" => b.name.to_string(),
            None => format!("{} {:+.1}", b.name, b.mag),
        };
        let width = SMALL.width_of(&text, 1) as i32;
        let tx = if x + 14 + width < pic.right() { x + 14 } else { x - 14 - width };
        let ty = free_row(&placed, tx, (y - 6).clamp(pic.y + 40, pic.bottom() - 13), width, pic.y + 40, pic.bottom());
        placed.push(Rect::new(tx, ty, width, 13));
        c.ring(x, y, 9, col);
        c.text_shadow(tx, ty, &text, col, &SMALL);
    }
}

/// A distance in the sky (km) in a few figures: "412.3 km", "35786 km", "227.94 million km".
pub fn sky_distance(km: f64) -> String {
    if km < 1000.0 {
        format!("{:.1} km", km)
    } else if km < 1e6 {
        format!("{:.0} km", km)
    } else {
        format!("{:.2} million km", km / 1e6)
    }
}

/// Plan waypoints (amber) and the waypoints of commands that are still being driven (green).
fn waypoint_marks(g: &Game) -> Vec<(f64, f64, Color)> {
    let mut v: Vec<(f64, f64, Color)> = g.plan.iter().map(|(lon, lat)| (*lon, *lat, pal::AMBER)).collect();
    let e = g.sim.earth_time();
    for cmd in &g.sim.cmds {
        let wps = cmd.route_at(e);
        if !wps.is_empty() {
            let st = cmd.state_at(e).label();
            if matches!(st, "IN FLIGHT" | "RECEIVED" | "EXECUTING") {
                let done = cmd.reached_at(e);
                for (lon, lat) in wps.iter().skip(done) {
                    v.push((*lon, *lat, if st == "EXECUTING" { pal::GREEN } else { pal::MAGENTA }));
                }
            }
        }
    }
    v
}

/// Screen position and distance of a map point seen from the camera, if it is in the picture.
/// Where to centre a label of a mark at `x` so that all of it is in the picture (a mark at its edge has its label moved in).
fn inside(x: i32, text: &str, pic: Rect) -> i32 {
    let half = SMALL.width_of(text, 1) as i32 / 2 + 1;
    x.clamp(pic.x + half, (pic.right() - half).max(pic.x + half))
}

fn project(g: &Game, lon: f64, lat: f64, pic: Rect) -> Option<(i32, i32, f64)> {
    let shot = g.sky_shot.as_ref()?;
    let Eye::Rover { lon: x, lat: y, z } = shot.eye else { return None };
    let world = g.terrain.gen.world;
    let (cx, cy) = world.to_xy(x, y);
    let (px, py) = world.to_xy(lon, lat);
    let pz = g.terrain.height(px, py) as f64;
    let cam = CameraView { az: shot.az, el: shot.el, fov: shot.fov, roll: shot.roll, ..g.cam };
    mark_at(&cam, V3::new(px - cx, py - cy, pz - z), pic)
}

/// Where a point `rel` metres from the camera (east, north, up) falls in the picture and how far it is, if the camera
/// shows it there (and it is not right at the camera).
fn mark_at(cam: &CameraView, rel: V3, pic: Rect) -> Option<(i32, i32, f64)> {
    let dist = rel.norm();
    if dist < 3.0 {
        return None;
    }
    // the picture is drawn on a round planet: far ground, and a mark on it, sinks below the straight line
    let seen = V3::new(rel.x, rel.y, rel.z - sag(rel.x.hypot(rel.y)));
    let proj = Projector::new(cam.az * DEG, cam.el * DEG, cam.fov * DEG, pic.w as usize, pic.h as usize).rolled(cam.roll * DEG);
    let (x, y) = proj.project(seen.unit())?;
    let (sx, sy) = (pic.x as f64 + x, pic.y as f64 + y);
    if sx < pic.x as f64 || sx >= pic.right() as f64 || sy < (pic.y + 40) as f64 || sy >= pic.bottom() as f64 {
        return None;
    }
    Some((sx as i32, sy as i32, dist))
}

/// The first line under the rover's picture: where its camera points, how the rover stands (its heading, pitch and roll) and
/// moves, how high the ground is and how high the point of view of the cameras is above it on the mast (`mast_m`, as the
/// pictures show it), in the chosen units. The aim has the decimals that the field of view needs: a narrow view moves in
/// tiny steps.
fn pose_line(cam: &CameraView, p: &Pose, mast_m: f64, u: &Units) -> String {
    let dec = cam.aim_decimals();
    format!(
        "AZ {:0w$.d$}\u{b0} {}  EL {:+.d$}\u{b0}  FOV {}  HDG {:03.0}\u{b0}  PITCH {:+.1}\u{b0}  ROLL {:+.1}\u{b0}  SPEED {}  ALT {}  POV {}",
        cam.az,
        compass_point(cam.az),
        cam.el,
        u.fov(cam.fov),
        p.heading,
        p.pitch,
        p.roll,
        u.fmt(Q::RoverSpeed, p.speed as f64),
        u.fmt(Q::Length, p.alt as f64),
        u.fmt(Q::Length, mast_m),
        w = 4 + dec,
        d = dec
    )
}

/// The first line under an orbiter's picture: where its camera points, where it is and how fast it moves (the picture
/// itself shows its ground track).
fn orbit_direction(cam: &CameraView, u: &Units) -> String {
    let dec = cam.aim_decimals();
    format!(
        "AZ {:0w$.d$}\u{b0} {}  EL {:+.d$}\u{b0}  ROLL {:+.0}\u{b0}  FOV {}",
        cam.az, compass_point(cam.az), cam.el, cam.roll, u.fov(cam.fov), w = 4 + dec, d = dec
    )
}

fn orbit_line(cam: &CameraView, name: &str, f: &crate::orbiter::Fix, u: &Units) -> String {
    format!(
        "{}  {} AT {} {}  ALT {}  {:.3} KM/S",
        orbit_direction(cam, u), name, u.coord(f.lat, true), u.coord(f.lon, false), u.fmt(Q::Length, f.alt_m), f.speed_kms
    )
}

/// The second line: the air, the ground, the light (as lux and as the photographer's light value, LV) and the radiation.
fn air_line(e: &Env, u: &Units) -> String {
    format!(
        "AIR {}  GROUND {}  PRESSURE {}  WIND {}  LIGHT {}  LV {:.1}  UV {}  RADIATION {}",
        u.fmt(Q::Temperature, e.air_temp_c as f64 + 273.15),
        u.fmt(Q::Temperature, e.ground_temp_c as f64 + 273.15),
        u.fmt(Q::Pressure, e.pressure_pa as f64),
        u.fmt(Q::WindSpeed, e.wind_ms as f64),
        u.fmt(Q::Illuminance, e.lux as f64),
        e.lv,
        u.fmt(Q::Irradiance, e.uv_wm2 as f64),
        u.fmt(Q::DoseRate, e.dose_usv_h as f64 * 1e-6)
    )
}

fn camera_controls(d: &mut Draw, g: &mut Game, reading: &Option<Reading>) {
    let y0 = CONTENT_Y + CAM_H + 2;
    let c = &mut *d.c;
    c.fill_rect(0, y0 - 2, W as i32, LOG_Y - y0 + 2, pal::PANEL);
    for (i, m) in CamMode::ALL.iter().enumerate() {
        let r = Rect::new(2 + i as i32 * 72, y0 + 1, 70, 17);
        let (key, mods) = mode_key(i);
        d.ui.button(c, r, &format!("{} {}", CAM_MODE_KEYS[i], m.short_label()), Act::Key(Key::Char(key), mods), g.cam.mode == *m);
    }
    // Shift and Ctrl held while clicking make the coarse and the finest step, like the keys
    let mut x = 2;
    for (label, key, w) in [("-", '-', 24), ("+", '+', 24), ("HOME", 'h', 44), ("N", 'n', 24), ("BACK", 'b', 40), ("E TYPE", 'e', 50), ("A AUTO", 'a', 50)] {
        d.ui.button(c, Rect::new(x, y0 + 19, w, 16), label, Act::Key(Key::Char(key), Mods::NONE), key == 'a' && g.auto.on);
        x += w + 2;
    }
    // the vehicle the operator looks through, on every vehicle: the rover and the two relay orbiters
    d.ui.button(c, Rect::new(x, y0 + 19, 64, 16), "O NEXT VEH", Act::Key(Key::Char('o'), Mods::NONE), false);
    d.ui.button(c, Rect::new(x + 66, y0 + 19, 54, 16), "PREV VEH", Act::Key(Key::Char('o'), Mods::SHIFT), false);
    x += 122;
    // the target: what is under the cross, and whether the camera follows it
    d.ui.button(c, Rect::new(x, y0 + 19, 64, 16), "C TARGET", Act::Key(Key::Char('c'), Mods::NONE), false);
    d.ui.button(c, Rect::new(x + 66, y0 + 19, 64, 16), "F FOLLOW", Act::Key(Key::Char('f'), Mods::NONE), g.following().is_some());
    x += 132;
    // whether the rover and the orbiters share their target, following, map, charts and units
    d.ui.button(c, Rect::new(x, y0 + 19, 64, 16), "^O SHARE", Act::Key(Key::Char('o'), Mods::CTRL), g.shared_views);
    x += 66;
    // two exposures: the sky as if the planet were not in the picture, the planet in its own
    d.ui.button(c, Rect::new(x, y0 + 19, 64, 16), "X 2 EXPO", Act::Key(Key::Char('x'), Mods::NONE), g.cam.two_exposures);
    x += 66;
    // the forward view: the camera looks the way the vehicle goes
    d.ui.button(c, Rect::new(x, y0 + 19, 64, 16), "G FORWARD", Act::Key(Key::Char('g'), Mods::NONE), g.cam.forward.is_some());
    x += 66;
    txt(c, x + 4, y0 + 22, "Shift/Ctrl", pal::DIM);
    let u = &d.prefs.units;
    let line = if g.on_orbiter() {
        match g.orbiter_fix() {
            Some(f) => orbit_line(&g.cam, g.vehicle.short(), f, u),
            None => orbit_direction(&g.cam, u),
        }
    } else {
        pose_line(&g.cam, &g.sim.view_pose(), g.sim.view_mast(), u)
    };
    let line = ellipsize(&line, 132);
    // a click on the line types the aim, with the focus on the number clicked: the azimuth, the elevation or the field of view
    let at = |key: &str| line.find(key).map_or(W as i32, |i| 6 + SMALL.width_of(&line[..i], 1) as i32);
    let (el_x, fov_x) = (at("EL "), at("FOV "));
    let fov_end = fov_x + SMALL.width_of(&format!("FOV {}", d.prefs.units.fov(g.cam.fov)), 1) as i32 + 4;
    d.ui.add(Rect::new(0, y0 + 38, W as i32, 14), Act::Row(LIST_TYPE, 0));
    d.ui.add(Rect::new(el_x - 4, y0 + 38, (fov_x.min(at("ROLL ")) - el_x).max(0), 14), Act::Row(LIST_TYPE, 1));
    d.ui.add(Rect::new(fov_x - 4, y0 + 38, (fov_end - fov_x).max(0), 14), Act::Row(LIST_TYPE, 2));
    txt(c, 6, y0 + 40, &line, pal::TEXT);
    if let Some(r) = reading {
        txt(c, 6, y0 + 53, &ellipsize(&air_line(&r.env, &d.prefs.units), 132), pal::DIM);
    }
    let ahead = AHEAD_M[g.cam.ahead];
    let (w, wd) = (176, 116);
    let by = y0 + 67;
    if g.on_orbiter() {
        let text = format!("VIEWER ONLY: {} KEEPS TO ITS ORBIT, TAKES NO COMMANDS (O: NEXT VEHICLE)", g.vehicle.short());
        txt(c, 6, by + 3, &text, pal::GREEN);
    } else {
        d.ui.button(c, Rect::new(2, by, w, 16), &format!("W add waypoint {:.0} m ahead", ahead), Act::Key(Key::Char('w'), Mods::NONE), false);
        d.ui.button(c, Rect::new(2 + w + 4, by, wd, 16), &format!("D distance {:.0} m", ahead), Act::Key(Key::Char('d'), Mods::NONE), false);
        d.ui.button(c, Rect::new(2 + w + wd + 8, by, 86, 16), "SEND  (ENTER)", Act::Key(Key::Enter, Mods::NONE), !g.plan.is_empty());
        d.ui.button(c, Rect::new(2 + w + wd + 98, by, 62, 16), "STOP  (S)", Act::Key(Key::Char('s'), Mods::NONE), false);
        txt(c, 2 + w + wd + 166, by + 3, &format!("plan {} / {}", g.plan.len(), crate::sim::MAX_WAYPOINTS), pal::DIM);
    }
    // the sky: the previous and the next body, names on the picture, straight up and straight down (Shift+U)
    d.ui.button(c, Rect::new(536, by, 30, 16), "PREV", Act::Key(Key::Char('k'), Mods::SHIFT), false);
    d.ui.button(c, Rect::new(568, by, 72, 16), "K NEXT BODY", Act::Key(Key::Char('k'), Mods::NONE), false);
    d.ui.button(c, Rect::new(644, by, 54, 16), "L LABELS", Act::Key(Key::Char('l'), Mods::NONE), g.cam.labels);
    d.ui.button(c, Rect::new(702, by, 54, 16), "U ZENITH", Act::Key(Key::Char('u'), Mods::NONE), g.cam.el >= CameraView::EL_MAX);
    d.ui.button(c, Rect::new(760, by, 38, 16), "NADIR", Act::Key(Key::Char('u'), Mods::SHIFT), g.cam.el <= g.cam.el_min);
}

pub fn camera_key(g: &mut Game, k: Key, m: Mods) -> bool {
    let pace = m.pace();
    let step = g.cam.turn_step(pace);
    let direction = (g.cam.az, g.cam.el, g.cam.roll, g.cam.fov);
    match k {
        Key::Left => g.cam.steer(-step, 0.0),
        Key::Right => g.cam.steer(step, 0.0),
        Key::Up => g.cam.steer(0.0, step),
        Key::Down => g.cam.steer(0.0, -step),
        Key::PageUp | Key::Char('+') | Key::Char('=') => g.cam.zoom(CameraView::zoom_factor(pace, false)),
        Key::PageDown | Key::Char('-') | Key::Char('_') => g.cam.zoom(1.0 / CameraView::zoom_factor(pace, false)),
        Key::Tab => g.cam.mode = if m.shift { g.cam.mode.prev() } else { g.cam.mode.next() },
        Key::Char(c @ '1'..='9') => g.cam.mode = CamMode::ALL[c as usize - '1' as usize],
        // 0 goes from the 3D elevation to the 3D slope and back; with Ctrl or Shift it means one of them (the buttons)
        Key::Char('0') => {
            g.cam.mode = match (m.shift, m.ctrl, g.cam.mode) {
                (true, _, _) | (_, false, CamMode::Elevation3d) => CamMode::Slope3d,
                _ => CamMode::Elevation3d,
            }
        }
        Key::Char('h') | Key::Home if g.on_orbiter() => {
            // an orbiter looks straight down, north at the top
            g.cam.az = 0.0;
            g.cam.el = -90.0;
            g.cam.roll = 0.0;
            g.cam.fov = CameraView::ORBIT_FOV;
        }
        Key::Char('h') | Key::Home => {
            g.cam.az = g.sim.view_pose().heading as f64;
            g.cam.el = 0.0;
            g.cam.fov = 70.0;
        }
        Key::Char('n') => (g.cam.az, g.cam.roll) = (0.0, 0.0),
        // Shift+U is the other way: straight down (an orbiter's nadir), or as far down as the rover's mast turns
        Key::Char('u') if m.shift => (g.cam.el, g.cam.roll) = (g.cam.el_min, 0.0),
        Key::Char('u') => (g.cam.el, g.cam.roll) = (CameraView::EL_MAX, 0.0),
        Key::Char('c') => match g.lock_target() {
            Ok(t) => g.say(&format!("target {}: the camera follows it (F stops and starts it; + and - zoom as usual)", g.target_label(t))),
            Err(e) => g.say(&e),
        },
        Key::Char('f') => g.toggle_follow(),
        Key::Char('g') => g.toggle_forward(),
        Key::Char('x') => {
            g.cam.two_exposures = !g.cam.two_exposures;
            g.say(if g.cam.two_exposures {
                "two exposures on: the sky as if the planet were not in the picture (its stars, Milky Way and surveys), the planet in its own exposure (X switches it off)"
            } else {
                "two exposures off: one exposure for the whole picture"
            });
        }
        Key::Char('l') => {
            g.cam.labels = !g.cam.labels;
            g.say(if g.cam.labels { "sky labels on: names of the Sun, moons, planets and the other vehicles with their distances" } else { "sky labels off" });
        }
        Key::Char('k') => match g.point_at_body(if m.shift { -1 } else { 1 }) {
            Some((name, el, mag, range)) => {
                // a vehicle is a black sphere: it has a distance and no magnitude
                let light = if mag.is_finite() { format!(", magnitude {:+.1}", mag) } else { String::new() };
                let far = range.map_or(String::new(), |d| format!(", {} away", sky_distance(d)));
                g.say(&format!("{}: elevation {:+.0}\u{b0}{}{} (K next, Shift+K previous; the camera follows it until you turn it or press F)", name, el, light, far))
            }
            None => g.say("no sky yet"),
        },
        Key::Char('b') => {
            // behind: the rover's back, or where an orbiter has come from along its ground track
            g.cam.az = wrap360(g.travel_heading() + 180.0);
        }
        Key::Char('w') | Key::Char('d') if g.on_orbiter() => g.say(&g.viewer_only_text()),
        Key::Char('a') => {
            let on = !g.auto.on;
            g.auto.set_on(on);
            if on {
                g.stop_tracking();
                g.cam.forward = None;
            }
            g.say(&if on {
                format!("auto camera on: it looks around by itself, a key, a drag or the wheel holds it for {:.0} s (A switches it off)", crate::autocam::HOLD_S)
            } else {
                "auto camera off".to_string()
            });
        }
        Key::Char('d') => g.cam.ahead = (g.cam.ahead + 1) % AHEAD_M.len(),
        Key::Char('w') => match g.add_waypoint_ahead() {
            Ok(()) => {
                let n = g.plan.len();
                g.say(&format!("waypoint {} added {:.0} m ahead: Enter sends the plan", n, AHEAD_M[g.cam.ahead]))
            }
            Err(e) => g.say(&e),
        },
        _ => return false,
    }
    if matches!(k, Key::Home | Key::Char('b' | 'g' | 'h' | 'n' | 'u')) && direction != (g.cam.az, g.cam.el, g.cam.roll, g.cam.fov) {
        g.aim_entered();
    }
    g.dirty = true;
    true
}

/// Dragging on the picture turns the camera; the wheel zooms.
pub fn camera_drag(g: &mut Game, dx: i32, dy: i32) {
    camera_motion(g, dx as f64, dy as f64);
}

pub(crate) fn camera_motion(g: &mut Game, dx: f64, dy: f64) {
    if dx == 0.0 && dy == 0.0 { return; }
    let per_px = g.cam.fov / W as f64;
    g.cam.steer(-dx * per_px, dy * per_px);
    g.dirty = true;
}

// ---------------------------------------------------------------------------------------------
// sensors

pub fn sensors(d: &mut Draw, g: &mut Game) {
    let reading = g.reading().cloned();
    let c = &mut *d.c;
    c.fill_rect(0, CONTENT_Y, W as i32, CONTENT_H, pal::BG);
    let Some(r) = reading else {
        txt(c, 20, CONTENT_Y + 20, "no telemetry yet", pal::DIM);
        return;
    };
    let values = r.values();
    let left = Rect::new(4, CONTENT_Y + 6, 400, 508);
    panel(c, left, &format!("{} SENSOR READINGS (as received)", g.vehicle.short()));
    let row_h = ((left.h - 12) / NCH as i32).min(14);
    for i in 0..NCH {
        let y = left.y + 8 + i as i32 * row_h;
        let rect = Rect::new(left.x + 2, y - 1, left.w - 4, row_h);
        if i == g.sens_sel {
            c.fill_rect(rect.x, rect.y, rect.w, rect.h, pal::PANEL2);
        }
        d.ui.add(rect, Act::Row(LIST_SENS, i));
        let name = match i {
            ch::HEALTH if g.on_orbiter() => format!("{} health", g.vehicle.short()),
            _ => CHANNELS[i].name.to_string(),
        };
        txt(c, left.x + 8, y, &name, if i == g.sens_sel { pal::WHITE } else { pal::DIM });
        // the RTG readings are shown at full precision, as on the system page: the stored sample would round their decay away;
        // the camera is the one of the pictures: its height on the mast as they show it, and where it looks now
        let v = match i {
            ch::POWER_RTG => r.rtg_w,
            ch::RTG_PCT => r.rtg_frac * 100.0,
            ch::CAM_MAST if !g.on_orbiter() => g.sim.view_mast(),
            ch::CAM_FOV => g.cam.fov,
            ch::CAM_AZ => g.cam.az,
            ch::CAM_EL => g.cam.el,
            _ => values[i] as f64,
        };
        let text = match i {
            ch::CAM_AZ | ch::CAM_EL => aim_text(i, v, g.cam.aim_decimals()),
            _ => channel_text(d.prefs, i, v),
        };
        let colour = match i {
            ch::RADIATION if r.env.sep_event => pal::RED,
            ch::HEALTH if values[i] < 60.0 => pal::RED,
            ch::LINK_Q if values[i] < 35.0 => pal::AMBER,
            _ => pal::TEXT,
        };
        txt(c, left.x + 170, y, &text, colour);
    }
    // right column
    let right = Rect::new(412, CONTENT_Y + 6, 384, 250);
    panel(c, right, "MARS TIME");
    let unix = r.t;
    let lon = r.pose.lon;
    let astro = &g.assets.astro;
    let mut y = right.y + 10;
    let lmst = crate::astro::lmst_hours(unix, lon);
    label_value(c, right.x + 8, y, "Local mean solar time", &hms(lmst), pal::TEXT, 160);
    y += 14;
    label_value(c, right.x + 8, y, "Local true solar time", &hms(r.sky.ltst_h), pal::TEXT, 160);
    y += 14;
    if let Some(md) = astro.mars_date(unix, lon) {
        label_value(c, right.x + 8, y, "Mars date", &format!("{} {:02}, MY {}", md.month_name, md.sol, md.year), pal::AMBER, 160);
        y += 14;
        label_value(c, right.x + 8, y, "Sol of the year", &format!("{}   Ls {:.1}\u{b0}", md.sol_of_year, md.ls), pal::TEXT, 160);
        y += 14;
        label_value(c, right.x + 8, y, "Time zone", &format!("MTC{:+}  (15\u{b0} wide zones)", md.zone), pal::TEXT, 160);
        y += 14;
        label_value(c, right.x + 8, y, "Sol clock (zone time)", &hms(md.zone_hours), pal::TEXT, 160);
        y += 14;
    }
    let since = elapsed_since_start(&g.sim);
    let sols = (since / SOL_S).floor();
    let rem = (since - sols * SOL_S).floor() as u64;
    label_value(c, right.x + 8, y, "Since game start", &format!("{:.0} sols {:02} h {:02} m {:02} s", sols, rem / 3600, rem / 60 % 60, rem % 60), pal::GREEN, 160);
    y += 14;
    label_value(c, right.x + 8, y, "  = Earth time", &fmt_duration(since), pal::DIM, 160);
    y += 14;
    label_value(c, right.x + 8, y, "One-way light time", &fmt_duration(r.link.owlt_s), pal::CYAN, 160);
    y += 14;
    label_value(c, right.x + 8, y, "Round trip", &fmt_duration(2.0 * r.link.owlt_s), pal::CYAN, 160);
    y += 14;
    let u = &d.prefs.units;
    use crate::units::Quantity as Q;
    label_value(c, right.x + 8, y, "Distance to Earth", &u.fmt(Q::Distance, r.earth_km * 1000.0), pal::TEXT, 160);
    y += 14;
    label_value(c, right.x + 8, y, "Distance to Sun", &format!("{}  ({:.3} AU)", u.fmt(Q::Distance, r.sky.sun_au * AU_KM * 1000.0), r.sky.sun_au), pal::TEXT, 160);

    let alerts = Rect::new(412, CONTENT_Y + 262, 384, 252);
    panel(c, alerts, "KEYS AND ALERTS");
    let mut y = alerts.y + 10;
    macro_rules! say {
        ($s:expr, $col:expr) => {{
            txt(c, alerts.x + 8, y, $s, $col);
            y += 14;
        }};
    }
    say!("Up/Down or click: choose a reading", pal::DIM);
    say!("U (or second click): next unit of that reading", pal::DIM);
    say!("S: metric / imperial / plain SI   C: coordinate style", pal::DIM);
    say!(&format!("Units now: {}, coordinates {}", d.prefs.units.system().name(), d.prefs.units.coord_style().name()), pal::TEXT);
    y += 6;
    if r.env.sep_event {
        say!("SOLAR PARTICLE EVENT: radiation is elevated", pal::RED);
        let storm = crate::env::solar_storm(r.t, &g.sim.chaos);
        if let Some(name) = storm.name {
            say!(&ellipsize(&format!("  the {}", name.to_lowercase()), 60), pal::RED);
        }
        if storm.blind {
            say!("  the relays are blinded: only the direct link to Earth", pal::RED);
        }
    }
    if r.env.dust_devil {
        say!("dust devil passing the rover", pal::AMBER);
    }
    if let Some(s) = ice_line(&r.env) {
        say!(&s, pal::CYAN);
    } else if r.env.frost {
        say!("frost on the ground", pal::CYAN);
    }
    if let Some(s) = thaw_line(&r.env) {
        say!(&s, if r.env.outburst >= 0.05 && (r.env.outburst_m as f64) < polar::JET_BLAST_M { pal::RED } else { pal::AMBER });
    }
    if r.env.tau > 3.0 {
        say!(&format!("DUST STORM: opacity {:.1}, the sun is dim", r.env.tau), pal::AMBER);
    }
    say!(&format!("Clouds: {} (cover {:.0} %)", r.env.clouds.kind.label(), r.env.clouds.cover * 100.0), pal::TEXT);
    say!(&water_line(&r.env), match r.env.water {
        polar::Water::Ice => pal::DIM,
        polar::Water::Vapour => pal::TEXT,
        polar::Water::Liquid => pal::GREEN,
        polar::Water::Boils => pal::AMBER,
    });
    txt(c, alerts.x + 8, y, &format!("Sound speed {:.0} m/s   air density {:.4} kg/m3", r.env.sound_speed, r.env.density), pal::DIM);
    for (i, b) in [("U", 'u'), ("S", 's'), ("C", 'c')].iter().enumerate() {
        d.ui.button(c, Rect::new(alerts.x + 8 + i as i32 * 60, alerts.bottom() - 24, 54, 18), b.0, Act::Key(Key::Char(b.1), Mods::NONE), false);
    }
}

pub fn sensors_key(g: &mut Game, prefs: &mut Prefs, k: Key) -> bool {
    match k {
        Key::Up => g.sens_sel = (g.sens_sel + NCH - 1) % NCH,
        Key::Down => g.sens_sel = (g.sens_sel + 1) % NCH,
        Key::Home => g.sens_sel = 0,
        Key::End => g.sens_sel = NCH - 1,
        Key::Char('u') | Key::Enter | Key::Space => next_unit(prefs, g.sens_sel),
        Key::Char('s') => prefs.units.cycle_system(),
        Key::Char('c') => prefs.units.cycle_coord_style(),
        _ => return false,
    }
    true
}

pub fn row_click(g: &mut Game, prefs: &mut Prefs, list: u16, i: usize) -> bool {
    match list {
        LIST_SENS => {
            if g.sens_sel == i {
                next_unit(prefs, i);
            }
            g.sens_sel = i;
            true
        }
        _ => false,
    }
}

/// How long the game has been going on, in Earth seconds: from the start moment, not from when its light has reached Earth.
fn elapsed_since_start(sim: &crate::sim::Sim) -> f64 {
    (sim.earth_time() - sim.start_e).max(0.0)
}

/// The slab of dry ice at the rover, on one line of the alerts panel (none where the ground has none).
fn ice_line(e: &Env) -> Option<String> {
    if e.ice_cover <= 0.05 {
        return None;
    }
    let thick = if e.ice_m < 1.0 { format!("{:.0} cm", e.ice_m * 100.0) } else { format!("{:.1} m", e.ice_m) };
    let mm_h = e.sublimation as f64 / polar::RHO_ICE * 1000.0;
    let flux = if mm_h > 0.005 {
        format!("sublimating {:.2} mm/h", mm_h)
    } else if mm_h < -0.005 {
        format!("freezing out {:.2} mm/h", -mm_h)
    } else {
        "holding".to_string()
    };
    Some(format!("CO2 ICE: slab {}, covers {:.0} %, {}", thick, e.ice_cover * 100.0, flux))
}

/// What the thaw does at the rover now: the wind of the gas leaving the ice, and a jet breaking out of it.
fn thaw_line(e: &Env) -> Option<String> {
    let wind = e.thaw_wind_ms >= 1.0;
    let jet = e.outburst >= 0.05;
    match (wind, jet) {
        (false, false) => None,
        (true, false) => Some(format!("THAW WIND: gas leaving the ice blows {:.0} m/s", e.thaw_wind_ms)),
        (false, true) => Some(format!("GAS JET breaking out of the ice {:.0} m away", e.outburst_m)),
        (true, true) => Some(format!("THAW WIND {:.0} m/s   GAS JET {:.0} m away", e.thaw_wind_ms, e.outburst_m)),
    }
}

/// What water would do on the ground here: it is liquid only between the triple point and the boiling point.
fn water_line(e: &Env) -> String {
    let why = match e.water {
        polar::Water::Ice => format!("ground colder than 273 K, {:.0} Pa", e.pressure_pa),
        _ if e.boil_k <= 0.0 => format!("{:.0} Pa, below the 612 Pa triple point", e.pressure_pa),
        _ => format!("{:.0} Pa, boils above {:.0} K", e.pressure_pa, e.boil_k),
    };
    format!("Water: {} - {}", e.water.label(), why)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_elapsed_time_starts_counting_at_the_start() {
        use crate::chaos::Chaos;
        use crate::sim::tests::*;
        let Some(a) = astro() else { return };
        let (lon, lat) = (77.0, 0.0);
        let start = linked_start(&a, lon, lat, clock::unix_from_ymdhms(2021, 3, 10, 0, 0, 0.0), 10);
        let mut sim = flat_sim(&a, lon, lat, start, Chaos::deterministic());
        assert_eq!(elapsed_since_start(&sim), 0.0);
        for _ in 0..20 {
            sim.update(0.5);
        }
        assert!(sim.owlt() > 100.0, "the light needs minutes to arrive");
        let e = elapsed_since_start(&sim);
        assert!((e - 10.0).abs() < 0.2, "ten seconds of game, not {} (the rover clock is {} s behind Earth's)", e, sim.owlt());
    }

    #[test]
    fn clock_and_compass_text() {
        assert_eq!(hms(13.5), "13:30:00");
        assert_eq!(hms(24.0), "00:00:00");
        assert_eq!(hms(-0.5), "23:30:00");
        assert_eq!(compass_point(0.0), "N");
        assert_eq!(compass_point(359.0), "N");
        assert_eq!(compass_point(91.0), "E");
        assert_eq!(compass_point(225.0), "SW");
    }

    #[test]
    fn colours_follow_state_names() {
        assert_eq!(state_colour("COMPLETED"), pal::GREEN);
        assert_eq!(state_colour("ABORTED: SLIPPING"), pal::RED);
        assert_eq!(link_colour(LinkKind::None), pal::RED);
    }

    #[test]
    fn labels_of_bodies_in_the_same_place_are_written_one_below_the_other() {
        let (top, bottom) = (60, 480);
        let first = Rect::new(100, 200, 60, 13);
        assert_eq!(free_row(&[], 100, 200, 60, top, bottom), 200);
        assert_eq!(free_row(&[first], 100, 200, 60, top, bottom), 213, "the Moon under the Earth");
        assert_eq!(free_row(&[first], 130, 205, 40, top, bottom), 218, "partly overlapping counts");
        assert_eq!(free_row(&[first], 161, 200, 60, top, bottom), 200, "next to it is free");
        assert_eq!(free_row(&[first], 100, 214, 60, top, bottom), 214, "below it is free");
        assert_eq!(free_row(&[first, Rect::new(100, 213, 60, 13)], 100, 200, 60, top, bottom), 226);
        // at the bottom of the picture there is no room below: the label goes above
        assert_eq!(free_row(&[Rect::new(100, 466, 60, 13)], 100, 466, 60, top, bottom), 453);
        // and a picture without a free row keeps the label where it wants to be
        assert_eq!(free_row(&[Rect::new(100, 60, 60, 420)], 100, 200, 60, top, bottom), 200);
    }

    #[test]
    fn the_camera_page_reports_the_altitude_after_the_speed_and_the_light_value_after_the_light() {
        let metric = Units::new();
        let cam = CameraView::new(144.0);
        let pose = Pose { t: 0.0, lon: 137.4417, lat: -4.5895, alt: -4469.0, heading: 144.0, pitch: 6.8, roll: 3.3, speed: 0.0, link_up: true };
        let line = pose_line(&cam, &pose, 0.0, &metric);
        eprintln!("{}", line);
        assert!(line.contains("SPEED 0 km/h  ALT -4.469 km  POV 0 m"), "{}", line);
        assert!(pose_line(&cam, &pose, 5.1, &metric).ends_with("ALT -4.469 km  POV 5.100 m"), "the height of the cameras on the mast: {}", pose_line(&cam, &pose, 5.1, &metric));
        let moving = Pose { speed: 2.5, alt: 20_900.0, ..pose };
        assert!(pose_line(&cam, &moving, 0.0, &metric).contains("SPEED 9.00 km/h  ALT 20.90 km"), "{}", pose_line(&cam, &moving, 0.0, &metric));

        // a sunny day at Gale: 21.5 klx is LV 13.1 (the scale of a camera at ISO 100, where full sun on Earth is about 15)
        let noon = Env { lux: 21_500.0, lv: crate::env::light_value(21_500.0), ..Env::default() };
        let line = air_line(&noon, &metric);
        eprintln!("{}", line);
        assert!(line.contains("LIGHT 21.5 klx  LV 13.1  UV "), "{}", line);
        let earth_sun = Env { lux: 100_000.0, lv: crate::env::light_value(100_000.0), ..Env::default() };
        assert!(air_line(&earth_sun, &metric).contains("LIGHT 100 klx  LV 15.3  UV "), "{}", air_line(&earth_sun, &metric));
        let night = Env { lux: 0.001, lv: crate::env::light_value(0.001), ..Env::default() };
        assert!(air_line(&night, &metric).contains("LV -11.3  UV "), "{}", air_line(&night, &metric));

        // the units follow the settings, and the longest lines still fit the 132 characters of the page
        let mut imperial = Units::new();
        imperial.cycle_system();
        let worst = Env { air_temp_c: -123.4, ground_temp_c: -123.4, pressure_pa: 1234.5, wind_ms: 99.9, lux: 123_456.0, lv: 15.6, uv_wm2: 99.9, dose_usv_h: 99_999.0, ..Env::default() };
        let high = Pose { speed: 25.0 / 3.6, alt: -21_999.0, heading: 359.9, pitch: -45.0, roll: -45.0, ..pose };
        for u in [&metric, &imperial] {
            assert!(air_line(&worst, u).chars().count() <= 132, "{}", air_line(&worst, u));
            assert!(pose_line(&cam, &high, 150.0, u).chars().count() <= 132, "{}", pose_line(&cam, &high, 150.0, u));
        }
        assert!(pose_line(&cam, &pose, 0.0, &imperial).contains("SPEED 0 mph  ALT -2.777 mi"), "{}", pose_line(&cam, &pose, 0.0, &imperial));
    }

    #[test]
    fn the_field_of_view_is_written_in_the_chosen_style_and_the_line_keeps_its_length_at_one_second() {
        let mut cam = CameraView::new(0.0);
        cam.fov = 1.0;
        let pose = Pose { t: 0.0, lon: 0.0, lat: 0.0, alt: 0.0, heading: 0.0, pitch: 0.0, roll: 0.0, speed: 0.0, link_up: true };
        let mut u = Units::new();
        assert!(pose_line(&cam, &pose, 0.0, &u).contains("FOV 1\u{b0}00'00.0\"  HDG"), "{}", pose_line(&cam, &pose, 0.0, &u));
        u.cycle_fov_style();
        assert!(pose_line(&cam, &pose, 0.0, &u).contains("FOV 1.00000\u{b0}  HDG"), "{}", pose_line(&cam, &pose, 0.0, &u));
        // the narrowest view: the aim to ten-millionths of a degree (a pixel is four of them), the lines still fit
        cam.fov = CameraView::FOV_MIN;
        let (az, el) = (359.999_999_9, -45.0);
        let (cam, high) = (CameraView { az, el, ..cam }, Pose { speed: 25.0 / 3.6, alt: -21_999.0, heading: 359.9, pitch: -45.0, roll: -45.0, ..pose });
        let fix = crate::orbiter::Fix { pos: crate::util::V3::new(0.0, 0.0, 3700.0), speed_kms: 3.456, lon: -179.999_99, lat: -89.999_99, alt_m: 412_345.0, heading_deg: 359.0, sunlit: true, sun: crate::util::V3::new(0.0, 0.0, 1.0) };
        let mut imperial = Units::new();
        imperial.cycle_system();
        for u in [&u, &Units::new(), &imperial] {
            let (line, orbit) = (pose_line(&cam, &high, 150.0, u), orbit_line(&CameraView { roll: -179.0, ..cam }, "MPO", &fix, u));
            assert!(line.contains(".0000000\u{b0}") || line.contains("0000000\u{b0}"), "{}", line);
            assert!(line.chars().count() <= 132 && orbit.chars().count() <= 132, "{} chars: {}\n{} chars: {}", line.chars().count(), line, orbit.chars().count(), orbit);
        }
    }

    #[test]
    fn the_compass_tape_follows_the_lens_and_stays_readable_from_one_degree_to_the_whole_sky() {
        // the ticks are never crowded nor far apart, and the four compass points always land on a long tick
        let mut fov = 1.0 / 3600.0;
        while fov <= 180.0 {
            let step = tape_step(fov);
            let apart = step * Projector::new(0.0, 0.0, fov * DEG, 800, 1).f * DEG;
            assert!((30.0..=170.0).contains(&apart), "{} degrees: the ticks are {} pixels apart", fov, apart);
            let long = 90.0 / (3.0 * step);
            assert!((long - long.round()).abs() < 1e-9 * long.max(1.0), "{} degrees: step {}", fov, step);
            fov = if fov < 1.0 { fov * 1.13 } else { fov + 0.37 };
        }

        // 70 degrees, as the game starts: a tick every 10 degrees, a long one every 30, north in the middle
        let ticks = tape_ticks(0.0, 70.0, 800);
        let bearings: Vec<f64> = ticks.iter().map(|t| t.bearing).collect();
        assert_eq!(bearings, [-30.0, -20.0, -10.0, 0.0, 10.0, 20.0, 30.0]);
        assert_eq!(ticks.iter().filter(|t| t.major).map(|t| t.bearing).collect::<Vec<_>>(), [-30.0, 0.0, 30.0]);
        assert_eq!(ticks[3].x, 400);
        assert!(ticks[0].x.abs_diff(70) <= 1 && ticks[6].x.abs_diff(729) <= 1, "{:?}", ticks);
        assert_eq!(tape_label(0.0, 70.0), ("N".to_string(), true));
        assert_eq!(tape_label(-30.0, 70.0), ("330".to_string(), false));
        assert_eq!(tape_label(450.0, 70.0), ("E".to_string(), true));

        // the whole sky: the fish-eye puts the bearings where the horizon is, so the ticks are in order inside the picture
        let ticks = tape_ticks(350.0, 180.0, 800);
        assert_eq!(ticks.len(), 12, "{:?}", ticks);
        assert!(ticks.windows(2).all(|p| p[0].x < p[1].x) && ticks.iter().all(|t| (0..800).contains(&t.x)), "{:?}", ticks);
        let north = ticks.iter().find(|t| t.bearing == 360.0).expect("north is in view");
        assert!(north.major && tape_label(north.bearing, 180.0).1);
        assert!(north.x.abs_diff(430) <= 1, "10 degrees to the right of the middle, squeezed by the lens: {}", north.x);

        // one degree: a tick every tenth, the long ones labelled to a tenth
        let ticks = tape_ticks(137.44, 1.0, 800);
        assert_eq!(ticks.len(), 10, "{:?}", ticks);
        let long: Vec<String> = ticks.iter().filter(|t| t.major).map(|t| tape_label(t.bearing, 1.0).0).collect();
        assert_eq!(long, ["137.1", "137.4", "137.7"]);
    }

    #[test]
    fn waypoint_marks_follow_the_lens() {
        let pic = Rect::new(0, CONTENT_Y, W as i32, CAM_H);
        let mut cam = CameraView::new(0.0);
        let at = |deg: f64| V3::new((deg * DEG).sin(), (deg * DEG).cos(), 0.0) * 100.0;
        let on_the_horizon = |m: Option<(i32, i32, f64)>, x: i32| m.is_some_and(|(mx, my, d)| mx == x && my == pic.y + pic.h / 2 && (d - 100.0).abs() < 1e-9);
        // a pinhole: 50 degrees off the axis is 400 tan 50 / tan 55 pixels to the right of the middle; 60 is outside the picture
        cam.fov = 110.0;
        assert!(on_the_horizon(mark_at(&cam, at(50.0), pic), 733), "{:?}", mark_at(&cam, at(50.0), pic));
        assert_eq!(mark_at(&cam, at(60.0), pic), None);
        // a fish-eye bends its edge in: 80 degrees off the axis is 280 tan 48.9 pixels from the middle; 100 is outside, behind is nowhere
        cam.fov = 180.0;
        assert!(on_the_horizon(mark_at(&cam, at(80.0), pic), 720), "{:?}", mark_at(&cam, at(80.0), pic));
        assert_eq!(mark_at(&cam, at(100.0), pic), None);
        assert_eq!(mark_at(&cam, at(180.0), pic), None);
        assert_eq!(mark_at(&cam, V3::new(0.0, 2.0, 0.0), pic), None, "close to the camera there is nothing to mark");

        // whatever the field of view, the point the camera is aimed at is in the middle of the picture
        for rel in [V3::new(30.0, 80.0, -5.0), V3::new(-50.0, 20.0, 10.0), V3::new(0.0, -40.0, 3.0)] {
            cam.az = wrap360(rel.x.atan2(rel.y) / DEG);
            cam.el = (rel.z / rel.norm()).asin() / DEG;
            for fov in [1.0, 6.0, 70.0, 110.0, 111.0, 150.0, 180.0] {
                cam.fov = fov;
                let (x, y, d) = mark_at(&cam, rel, pic).unwrap_or_else(|| panic!("{:?} at {} degrees", rel, fov));
                assert!((x - 400).abs() <= 1 && (y - (pic.y + pic.h / 2)).abs() <= 1 && (d - rel.norm()).abs() < 1e-9, "{:?} at {} degrees: ({}, {})", rel, fov, x, y);
            }
        }
    }

    #[test]
    fn a_far_mark_sinks_with_the_curvature_of_the_planet_like_the_ground_it_stands_on() {
        let pic = Rect::new(0, CONTENT_Y, W as i32, CAM_H);
        let mut cam = CameraView::new(0.0);
        (cam.az, cam.el, cam.fov) = (0.0, 0.0, 1.0);
        // 20 km ahead and 60 m above the eye: the straight line says 0.17 degrees up, 137 pixels at one degree in 800, but
        // the ground that the renderer draws has sunk 59 m by then, so the mark is at the level of the eye
        let rel = V3::new(0.0, 20_000.0, 60.0);
        let (_, y, d) = mark_at(&cam, rel, pic).expect("in the picture");
        assert!((y - (pic.y + pic.h / 2)).abs() <= 4, "{}", y);
        assert!((d - rel.norm()).abs() < 1e-9, "the distance is the straight one");
    }

    #[test]
    fn a_far_object_stands_on_its_mark_and_on_the_ground_that_is_drawn() {
        use crate::render::tests::{changed, look_at, wall, Lookout};
        let world = Lookout::new(|_, _| 0.0);
        let parts = wall(2.0);
        let pic = Rect::new(0, 0, 640, 336);
        // near from the ground and far from a mast that sees the ground there (the horizon from the ground is at 3.7 km)
        for (eye, north) in [(2.0, 30.0), (2.0, 300.0), (2.0, 1000.0), (150.0, 5000.0), (150.0, 10_000.0), (150.0, 19_000.0)] {
            // the camera looks at the foot of the wall, and a field of view that makes the wall a fortieth of the picture wide
            let pitch = look_at(0.0, eye, north);
            let fov = (2.0 / north / DEG * 40.0).min(30.0);
            let empty = world.picture(&[], eye, pitch, fov);
            let with = world.picture(&[(&parts, north)], eye, pitch, fov);
            let seen = changed(&with, &empty);
            assert!(seen.len() > 50, "{} m away from {} m: {} pixels of the wall", north, eye, seen.len());
            let (foot_x, foot_y) = *seen.iter().max_by_key(|p| p.1).unwrap();
            let (left, right) = (seen.iter().map(|p| p.0).min().unwrap() as i32, seen.iter().map(|p| p.0).max().unwrap() as i32);
            // the mark of the foot of the wall is where the foot is
            let mut cam = CameraView::new(0.0);
            (cam.az, cam.el, cam.fov) = (0.0, pitch, fov);
            let (mx, my, _) = mark_at(&cam, V3::new(0.0, north, -eye), pic).expect("the mark is in the picture");
            assert!((foot_y as i32 - my).abs() <= 2, "{} m away from {} m: the wall ends on the row {}, its mark is on {}", north, eye, foot_y, my);
            assert!(mx >= left && mx <= right, "{} m away from {} m: the mark is at {}, the wall spans {}..{}", north, eye, mx, left, right);
            // and the wall stands on the ground that is drawn: behind its foot the ground is at the distance of the wall, to the
            // pixel (a pixel of ground is d^2 * pixel angle / height of the eye above the ground long, a lot at grazing views)
            let behind = empty.depth[foot_y * with.w + foot_x] as f64;
            let wall_at = with.depth[foot_y * with.w + foot_x] as f64;
            let pixel_of_ground = north * north * (fov * DEG / 640.0) / (eye + crate::render::sag(north));
            assert!((behind - wall_at).abs() < 2.0 * pixel_of_ground + 0.5, "{} m away from {} m: the ground behind the foot of the wall is {} m away, the wall {} m (a pixel of ground is {} m)", north, eye, behind, wall_at, pixel_of_ground);
        }
    }

    #[test]
    fn the_top_bar_buttons_fit_between_the_light_time_and_the_rtg_readout() {
        let mut c = Canvas::new(W, H);
        let mut ui = Ui::default();
        let prefs = Prefs::default();
        system_pad(&mut c, &mut ui, &prefs, Some(false));
        let acts: Vec<Act> = ui.hits.iter().map(|h| h.act).collect();
        for k in [Key::Escape, Key::Char('p'), Key::Char(','), Key::Char('/'), Key::Char('.'), Key::F(12)] {
            assert!(acts.contains(&Act::Key(k, Mods::NONE)), "a button for {:?}", k);
        }
        // a blackout cannot be paused
        let mut blackout = Ui::default();
        system_pad(&mut c, &mut blackout, &prefs, None);
        assert_eq!(blackout.hits.len(), acts.len() - 1);
        assert!(!blackout.hits.iter().any(|h| h.act == Act::Key(Key::Char('p'), Mods::NONE)));

        // nothing in the bar covers anything else, with the widest text each part can have
        let width = |s: &str| SMALL.width_of(s, 1) as i32;
        assert!(6 + width("EARTH 2021-03-10 20:42:00") < ROVER_CLOCK_X);
        assert!(ROVER_CLOCK_X + width("ROVER 2021-03-10 20:42:00") < 324);
        // the widest way to Earth: two relays, the rover's name the longest of the three
        let widest = ["VIA LMO 100%", "VIA MPO 100%", "VIA ROVER 100%", "ROVER+MPO 100%", "ROVER+LMO 100%", "MPO+ROVER 100%", "LMO+ROVER 100%", "NO LINK"].iter().map(|s| width(s)).max().unwrap();
        assert!(324 + widest < 414, "{}", widest);
        assert!(414 + width("LIGHT 22m 59s") < PAD_X);
        let (first, last) = (ui.hits.iter().map(|h| h.rect.x).min().unwrap(), ui.hits.iter().map(|h| h.rect.right()).max().unwrap());
        assert_eq!(first, PAD_X);
        assert!(last < W as i32 - 6 - width("RTG 100.0000000%"), "the pad ends at {}", last);
        assert!(ui.hits.iter().all(|h| h.rect.y >= 0 && h.rect.bottom() <= TOP_H));
        for (i, a) in ui.hits.iter().enumerate() {
            assert!(ui.hits.iter().skip(i + 1).all(|b| a.rect.right() <= b.rect.x || b.rect.right() <= a.rect.x), "{:?} overlaps another button", a.act);
        }
    }

    #[test]
    fn the_volume_readout_says_the_volume_the_mute_or_that_there_is_no_sound() {
        let mut p = Prefs { volume: 0.7, ..Prefs::default() };
        assert_eq!(volume_readout(&p), ("70%".to_string(), false));
        p.volume = 1.0;
        assert_eq!(volume_readout(&p).0, "100%");
        p.muted = true;
        assert_eq!(volume_readout(&p), ("MUTE".to_string(), true));
        p.no_sound = true;
        assert_eq!(volume_readout(&p), ("OFF".to_string(), false), "no sound at all is not a mute that a click could end");
    }

    #[test]
    fn channel_text_uses_the_chosen_units() {
        let mut prefs = Prefs::default();
        let t = channel_text(&prefs, ch::AIR_TEMP, 273.15 - 23.4);
        assert!(t.contains("-23.4") && t.contains("°C"), "{}", t);
        prefs.units.cycle_system();
        let imperial = channel_text(&prefs, ch::AIR_TEMP, 273.15 - 23.4);
        assert!(imperial.contains("°F"), "{}", imperial);
        assert!(channel_text(&prefs, ch::LON, 137.4417).contains('E'));
        assert!(channel_text(&prefs, ch::WIND_DIR, 91.0).contains("E"));
        let metric = Prefs::default();
        assert!(channel_text(&metric, ch::RADIATION, 5e-8).contains("nSv"), "{}", channel_text(&metric, ch::RADIATION, 5e-8));
        // the RTG output shows its decay as the system page does: a minute of it (52 kW when new)
        assert_eq!(channel_text(&metric, ch::POWER_RTG, 51_999.999_218_6), "51.99999922 kW");
        assert_eq!(channel_text(&metric, ch::POWER_USE, 21_600.0), "21.60 kW");
    }

    #[test]
    fn the_ice_thaw_and_water_lines_tell_the_state_of_the_ground_and_fit_the_alerts_panel() {
        use polar::Water;
        let room = 384 - 16;
        let fits = |s: &str| assert!(SMALL.width_of(s, 1) <= room as usize, "{:?} is {} px wide, the panel has {}", s, SMALL.width_of(s, 1), room);
        let bare = Env::default();
        assert_eq!(ice_line(&bare), None, "no slab, no line");
        assert_eq!(thaw_line(&bare), None);
        let slab = Env { ice_cover: 0.87, ice_m: 0.31, sublimation: 0.74, thaw_wind_ms: 12.4, ..Env::default() };
        let line = ice_line(&slab).unwrap();
        assert!(line.contains("31 cm") && line.contains("87 %") && line.contains("sublimating 0.49 mm/h"), "{}", line);
        let frozen = ice_line(&Env { ice_cover: 1.0, ice_m: 2.54, sublimation: -0.4, ..Env::default() }).unwrap();
        assert!(frozen.contains("2.5 m") && frozen.contains("freezing out 0.27 mm/h"), "{}", frozen);
        assert!(ice_line(&Env { ice_cover: 1.0, ice_m: 1.0, ..Env::default() }).unwrap().contains("holding"));
        assert!(thaw_line(&slab).unwrap().contains("12 m/s"));
        let jet = Env { outburst: 0.8, outburst_m: 215.0, ..Env::default() };
        assert!(thaw_line(&jet).unwrap().contains("215 m away"));
        let both = thaw_line(&Env { outburst: 0.8, outburst_m: 215.0, thaw_wind_ms: 30.0, ..Env::default() }).unwrap();
        assert!(both.contains("30 m/s") && both.contains("215 m away"), "{}", both);
        let worst = Env { ice_cover: 1.0, ice_m: 0.99, sublimation: -20.0, ..Env::default() };
        fits(&ice_line(&worst).unwrap());
        fits(&ice_line(&Env { ice_cover: 1.0, ice_m: 2.9, sublimation: 1.0, ..Env::default() }).unwrap());
        fits(&both);
        fits(&thaw_line(&Env { thaw_wind_ms: 36.0, ..Env::default() }).unwrap());
        for (water, boil_k, p) in [(Water::Ice, 0.0, 1020.0), (Water::Vapour, 0.0, 340.0), (Water::Liquid, 281.0, 1020.0), (Water::Boils, 281.0, 1020.0)] {
            let e = Env { water, boil_k, pressure_pa: p, ..Env::default() };
            let w = water_line(&e);
            assert!(w.contains(water.label()) && w.contains(&format!("{:.0} Pa", p)), "{}", w);
            fits(&w);
        }
        assert!(water_line(&Env { water: Water::Vapour, pressure_pa: 340.0, ..Env::default() }).contains("below the 612 Pa triple point"));
        assert!(water_line(&Env { water: Water::Liquid, boil_k: 281.4, pressure_pa: 1020.0, ..Env::default() }).contains("boils above 281 K"));
    }
}
