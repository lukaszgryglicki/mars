//! The pages of the operator console: shared drawing helpers, the frame (top bar, tabs, message line), the camera
//! page and the sensors page. The other pages live in `charts`, `mappage` and `panels`.

use crate::clock;
use crate::comms::LinkKind;
use crate::env::dust_class;
use crate::fx;
use crate::game::*;
use crate::gfx::*;
use crate::prefs::Prefs;
use crate::render::CamMode;
use crate::sim::Level;
use crate::telemetry::{ch, Reading, CHANNELS, NCH};
use crate::ui::*;
use crate::units::fmt_duration;
use crate::util::*;

pub const LIST_SENS: u16 = 1;
pub const LIST_CHART: u16 = 2;
pub const LIST_CMD: u16 = 3;
pub const LIST_OBJ: u16 = 4;
pub const LIST_SET: u16 = 5;
pub const LIST_PLAN: u16 = 6;
pub const AREA_CAMERA: u16 = 1;
pub const AREA_MAP: u16 = 2;
pub const AREA_CHART: u16 = 3;
pub const AREA_PROFILE: u16 = 4;

pub const TOP_H: i32 = 20;
pub const TAB_Y: i32 = 20;
pub const CONTENT_Y: i32 = 42;
pub const CONTENT_H: i32 = 516;
pub const LOG_Y: i32 = 560;
pub const CAM_H: i32 = 440;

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
        LinkKind::None => pal::RED,
    }
}

/// Value of a telemetry channel as text in the operator's units (longitude and latitude in the chosen style).
pub fn channel_text(prefs: &Prefs, i: usize, v: f64) -> String {
    match i {
        ch::LON => prefs.units.coord(v, false),
        ch::LAT => prefs.units.coord(v, true),
        ch::WIND_DIR => format!("{:03.0}\u{b0} {}", v, compass_point(v)),
        ch::CLOUDS | ch::HUMIDITY | ch::HEALTH | ch::LINK_Q => format!("{:.0} %", v),
        ch::LIGHT_TIME => fmt_duration(v),
        _ => CHANNELS[i].format(&prefs.units, v),
    }
}

// ---------------------------------------------------------------------------------------------
// the frame around every page

pub fn frame(d: &mut Draw, g: &mut Game) {
    let reading = g.reading().cloned();
    let c = &mut *d.c;
    c.fill_rect(0, 0, W as i32, TOP_H, pal::PANEL2);
    c.hline(0, TOP_H - 1, W as i32, pal::BORDER);
    // the rows between the tabs, the page and the message line are not owned by any page
    c.fill_rect(0, TAB_Y + 20, W as i32, CONTENT_Y - TAB_Y - 20, pal::BG);
    c.fill_rect(0, CONTENT_Y + CONTENT_H, W as i32, LOG_Y - CONTENT_Y - CONTENT_H, pal::BG);
    let earth = g.sim.earth_time();
    let view = g.sim.view_time();
    txt(c, 6, 3, &format!("EARTH {}", utc(earth)), pal::TEXT);
    txt(c, 196, 3, &format!("ROVER {}", utc(view)), pal::AMBER);
    if let Some(r) = &reading {
        let lc = link_colour(r.link.kind);
        let kind = match r.link.kind {
            LinkKind::Direct => "DIRECT",
            LinkKind::Relay => "VIA RELAY",
            LinkKind::None => "NO LINK",
        };
        txt(c, 396, 3, &format!("{} {:.0}%", kind, r.link.quality * 100.0), lc);
        txt(c, 500, 3, &format!("LIGHT {}", fmt_duration(g.sim.owlt())), pal::CYAN);
        txt_r(c, W as i32 - 6, 3, &format!("RTG {:.7}%", r.rtg_frac * 100.0), pal::GREEN);
    }
    // page tabs
    for (i, p) in Page::ALL.iter().enumerate() {
        let r = Rect::new(i as i32 * 100, TAB_Y, 100, 20);
        d.ui.button(c, r, &format!("F{} {}", p.number(), p.label()), Act::Key(Key::F(p.number()), Mods::NONE), *p == g.page);
    }
    // message line
    c.fill_rect(0, LOG_Y, W as i32, H as i32 - LOG_Y, pal::PANEL);
    c.hline(0, LOG_Y, W as i32, pal::BORDER);
    let lines = g.sim.log_recent(3);
    for (i, l) in lines.iter().rev().enumerate() {
        let text = format!("{} {}", &utc(l.t)[11..], l.v.text);
        txt(c, 6, LOG_Y + 2 + i as i32 * 13, &ellipsize(&text, 130), level_colour(l.v.level));
    }
    if g.paused {
        big(c, W as i32 - 8, LOG_Y + 8, "PAUSED", pal::AMBER, 2, Align::Right);
    } else if g.rebuilding() {
        txt_r(c, W as i32 - 8, LOG_Y + 26, "re-centring the 3D terrain...", pal::DIM);
    }
    if let Some(t) = g.toast_text() {
        let w = SMALL.width_of(t, 1) as i32 + 16;
        let x = (W as i32 - w) / 2;
        c.fill_rect(x, LOG_Y - 24, w, 20, pal::PANEL2);
        c.frame(x, LOG_Y - 24, w, 20, pal::AMBER);
        txt(c, x + 8, LOG_Y - 20, t, pal::AMBER);
    }
}

// ---------------------------------------------------------------------------------------------
// camera

const CAM_MODE_KEYS: [char; 7] = ['1', '2', '3', '4', '5', '6', '7'];

pub fn camera(d: &mut Draw, g: &mut Game) {
    let pic = Rect::new(0, CONTENT_Y, W as i32, CAM_H);
    let blackout = g.sim.blackout().is_some();
    let lost = g.sim.game_over().is_some();
    if !blackout && !lost && !g.paused && g.render_due() {
        g.render_camera(d.prefs);
    }
    let reading = g.reading().cloned();
    let quality = reading.as_ref().map_or(1.0, |r| r.link.quality);
    let tv = fx::Tv { quality: d.prefs.picture_quality(quality).unwrap_or(1.0), frame: d.frame, t: d.t as f32, scanlines: d.prefs.scanlines };
    match &g.picture {
        Some(img) if !lost => {
            let mut rgb = img.rgb.clone();
            if d.prefs.tv != 0 {
                fx::apply(&mut rgb, img.w, img.h, &tv);
            }
            d.c.blit_rgb_scaled(pic.x, pic.y, pic.w, pic.h, img.w, img.h, &rgb);
        }
        _ => {
            let (w, h) = (200usize, 110usize);
            let mut rgb = vec![0u8; w * h * 3];
            fx::static_screen(&mut rgb, w, h, d.frame, if lost { 0.7 } else { 0.35 });
            d.c.blit_rgb_scaled(pic.x, pic.y, pic.w, pic.h, w, h, &rgb);
            if !lost {
                big(d.c, pic.x + pic.w / 2, pic.y + pic.h / 2 - 10, "WAITING FOR PICTURE", pal::TEXT, 2, Align::Center);
            }
        }
    }
    d.ui.add(pic, Act::Area(AREA_CAMERA));
    camera_overlay(d, g, &reading, pic);
    camera_controls(d, g, &reading);
}

fn camera_overlay(d: &mut Draw, g: &mut Game, reading: &Option<Reading>, pic: Rect) {
    let c = &mut *d.c;
    // compass tape
    let (az, fov) = (g.cam.az, g.cam.fov);
    c.fill_rect_alpha(pic.x, pic.y, pic.w, 18, pal::BLACK, 0.55);
    let (lo, hi) = (az - fov / 2.0, az + fov / 2.0);
    let step = if fov > 60.0 { 10 } else if fov > 25.0 { 5 } else { 1 };
    let mut a = (lo / step as f64).ceil() as i64 * step;
    while (a as f64) <= hi {
        let x = pic.x + ((a as f64 - lo) / fov * pic.w as f64) as i32;
        let d360 = (a as f64).rem_euclid(360.0);
        let major = (d360 as i64) % (step * 3) == 0;
        c.vline(x, pic.y + if major { 11 } else { 14 }, if major { 7 } else { 4 }, pal::TEXT);
        if major {
            let label = match d360 as i64 {
                0 => "N".to_string(),
                90 => "E".to_string(),
                180 => "S".to_string(),
                270 => "W".to_string(),
                v => format!("{}", v),
            };
            c.text_aligned(x, pic.y + 1, &label, if matches!(d360 as i64, 0 | 90 | 180 | 270) { pal::AMBER } else { pal::TEXT }, &SMALL, 1, Align::Center);
        }
        a += step;
    }
    c.fill_rect(pic.x + pic.w / 2 - 1, pic.y + 14, 3, 5, pal::AMBER);
    // crosshair
    let (cx, cy) = (pic.x + pic.w / 2, pic.y + pic.h / 2);
    c.hline(cx - 9, cy, 6, pal::WHITE);
    c.hline(cx + 4, cy, 6, pal::WHITE);
    c.vline(cx, cy - 9, 6, pal::WHITE);
    c.vline(cx, cy + 4, 6, pal::WHITE);
    // timestamps like a camera feed
    let rec = (d.t * 1.5) as i64 % 2 == 0;
    if rec && !g.paused {
        c.disc(pic.x + 12, pic.y + 30, 4, pal::RED);
    }
    c.text_shadow(pic.x + 22, pic.y + 24, &format!("{}  {}", g.cam.mode.label(), utc(g.sim.view_time())), pal::WHITE, &SMALL);
    let delay = g.sim.owlt();
    c.text_shadow(pic.x + 22, pic.y + 37, &format!("LIVE - SHOWS {} AGO", fmt_duration(delay)), pal::AMBER, &SMALL);
    if let Some(r) = reading {
        let sun = r.sky.sun_el.to_degrees();
        c.text_aligned(pic.right() - 8, pic.y + 24, &format!("SUN {:+.0}\u{b0}  LTST {}", sun, hms(r.sky.ltst_h)), pal::WHITE, &SMALL, 1, Align::Right);
        let cloud = r.env.clouds.kind.label();
        c.text_aligned(pic.right() - 8, pic.y + 37, &format!("DUST {}  CLOUDS {}", dust_class(r.env.tau), cloud), pal::AMBER, &SMALL, 1, Align::Right);
    }
    // waypoints and other machines in view
    let waypoints = waypoint_marks(g);
    for (n, (lon, lat, col)) in waypoints.iter().enumerate() {
        if let Some((x, y, dist)) = project(g, *lon, *lat, pic) {
            c.line(x, y - 14, x, y, *col);
            c.disc(x, y - 16, 5, *col);
            c.text_aligned(x, y - 22, &format!("{} {:.0} m", n + 1, dist), *col, &SMALL, 1, Align::Center);
        }
    }
    let view = g.sim.view_pose();
    let tv = g.sim.view_time();
    for p in g.sim.catalog.near(tv, view.lon, view.lat, 20_000.0) {
        if let Some((x, y, dist)) = project(g, p.lon, p.lat, pic) {
            let o = &g.sim.catalog.items[p.idx];
            c.frame(x - 6, y - 24, 12, 12, pal::CYAN);
            c.text_aligned(x, y - 23, &o.kind.glyph().to_string(), pal::CYAN, &SMALL, 1, Align::Center);
            c.text_aligned(x, y - 38, &format!("{} {:.0} m", o.name, dist), pal::CYAN, &SMALL, 1, Align::Center);
        }
    }
}

/// Plan waypoints (amber) and the waypoints of commands that are still being driven (green).
fn waypoint_marks(g: &Game) -> Vec<(f64, f64, Color)> {
    let mut v: Vec<(f64, f64, Color)> = g.plan.iter().map(|(lon, lat)| (*lon, *lat, pal::AMBER)).collect();
    let e = g.sim.earth_time();
    for cmd in &g.sim.cmds {
        if let crate::sim::CmdKind::Drive { wps, .. } = &cmd.kind {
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

/// Screen position and distance of a map point seen from the camera, if it is in front of it.
fn project(g: &Game, lon: f64, lat: f64, pic: Rect) -> Option<(i32, i32, f64)> {
    let p = g.sim.view_pose();
    let world = g.terrain.gen.world;
    let (cx, cy) = world.to_xy(p.lon, p.lat);
    let cz = g.terrain.height(cx, cy) as f64 + EYE_M;
    let (px, py) = world.to_xy(lon, lat);
    let pz = g.terrain.height(px, py) as f64;
    let (dx, dy, dz) = (px - cx, py - cy, pz - cz);
    let (yaw, pitch) = (g.cam.az * DEG, g.cam.el * DEG);
    let fwd = (yaw.sin() * pitch.cos(), yaw.cos() * pitch.cos(), pitch.sin());
    let right = (yaw.cos(), -yaw.sin(), 0.0);
    let up = (-yaw.sin() * pitch.sin(), -yaw.cos() * pitch.sin(), pitch.cos());
    let dot = |a: (f64, f64, f64)| a.0 * dx + a.1 * dy + a.2 * dz;
    let depth = dot(fwd);
    let dist = (dx * dx + dy * dy + dz * dz).sqrt();
    if depth < 1.0 || dist < 3.0 {
        return None;
    }
    let tan_half = (g.cam.fov * DEG / 2.0).tan();
    let sx = pic.x as f64 + pic.w as f64 / 2.0 + dot(right) / depth / tan_half * pic.w as f64 / 2.0;
    let sy = pic.y as f64 + pic.h as f64 / 2.0 - dot(up) / depth / tan_half * pic.w as f64 / 2.0;
    if sx < pic.x as f64 || sx >= pic.right() as f64 || sy < (pic.y + 40) as f64 || sy >= pic.bottom() as f64 {
        return None;
    }
    Some((sx as i32, sy as i32, dist))
}

fn camera_controls(d: &mut Draw, g: &mut Game, reading: &Option<Reading>) {
    let y0 = CONTENT_Y + CAM_H + 2;
    let c = &mut *d.c;
    c.fill_rect(0, y0, W as i32, LOG_Y - y0, pal::PANEL);
    for (i, m) in CamMode::ALL.iter().enumerate() {
        let r = Rect::new(2 + i as i32 * 78, y0 + 1, 76, 17);
        let label = match m {
            CamMode::LowLight => "LOW LIGHT".to_string(),
            CamMode::Thermal => "THERMAL".to_string(),
            CamMode::Nir => "NEAR IR".to_string(),
            CamMode::Uv => "UV".to_string(),
            m => m.label().to_string(),
        };
        d.ui.button(c, r, &format!("{} {}", i + 1, label), Act::Key(Key::Char(CAM_MODE_KEYS[i]), Mods::NONE), g.cam.mode == *m);
    }
    let bx = 2 + 7 * 78 + 6;
    for (i, (label, key)) in [("-", '-'), ("+", '+'), ("HOME", 'h'), ("N", 'n')].iter().enumerate() {
        let w = if *label == "HOME" { 44 } else { 24 };
        let x = bx + [0, 26, 52, 98][i];
        d.ui.button(c, Rect::new(x, y0 + 1, w, 17), label, Act::Key(Key::Char(*key), Mods::NONE), false);
    }
    let p = g.sim.view_pose();
    let line1 = format!(
        "AZ {:05.1}\u{b0} {}  EL {:+.0}\u{b0}  FOV {:.0}\u{b0}   ROVER HDG {:03.0}\u{b0}  PITCH {:+.1}\u{b0}  ROLL {:+.1}\u{b0}  SPEED {}",
        g.cam.az,
        compass_point(g.cam.az),
        g.cam.el,
        g.cam.fov,
        p.heading,
        p.pitch,
        p.roll,
        d.prefs.units.fmt(crate::units::Quantity::RoverSpeed, p.speed as f64)
    );
    txt(c, 6, y0 + 22, &line1, pal::TEXT);
    if let Some(r) = reading {
        let e = &r.env;
        let u = &d.prefs.units;
        use crate::units::Quantity as Q;
        let line2 = format!(
            "AIR {}  GROUND {}  PRESSURE {}  WIND {}  LIGHT {}  UV {}  RADIATION {}",
            u.fmt(Q::Temperature, e.air_temp_c as f64 + 273.15),
            u.fmt(Q::Temperature, e.ground_temp_c as f64 + 273.15),
            u.fmt(Q::Pressure, e.pressure_pa as f64),
            u.fmt(Q::WindSpeed, e.wind_ms as f64),
            u.fmt(Q::Illuminance, e.lux as f64),
            u.fmt(Q::Irradiance, e.uv_wm2 as f64),
            u.fmt(Q::DoseRate, e.dose_usv_h as f64 * 1e-6)
        );
        txt(c, 6, y0 + 35, &ellipsize(&line2, 132), pal::DIM);
    }
    let ahead = AHEAD_M[g.cam.ahead];
    let w = 214;
    d.ui.button(c, Rect::new(2, y0 + 49, w, 16), &format!("W add waypoint {:.0} m ahead", ahead), Act::Key(Key::Char('w'), Mods::NONE), false);
    d.ui.button(c, Rect::new(2 + w + 4, y0 + 49, 150, 16), &format!("D distance {:.0} m", ahead), Act::Key(Key::Char('d'), Mods::NONE), false);
    d.ui.button(c, Rect::new(2 + w + 158, y0 + 49, 110, 16), "SEND  (ENTER)", Act::Key(Key::Enter, Mods::NONE), !g.plan.is_empty());
    d.ui.button(c, Rect::new(2 + w + 272, y0 + 49, 100, 16), "STOP  (S)", Act::Key(Key::Char('s'), Mods::NONE), false);
    txt(c, 2 + w + 380, y0 + 52, &format!("plan {} / {}", g.plan.len(), crate::sim::MAX_WAYPOINTS), pal::DIM);
}

pub fn camera_key(g: &mut Game, k: Key, m: Mods) -> bool {
    let fine = g.cam.fov / 14.0;
    let step = if m.shift { fine * 4.0 } else { fine };
    match k {
        Key::Left => g.cam.turn(-step, 0.0),
        Key::Right => g.cam.turn(step, 0.0),
        Key::Up => g.cam.turn(0.0, step),
        Key::Down => g.cam.turn(0.0, -step),
        Key::PageUp | Key::Char('+') | Key::Char('=') => g.cam.zoom(0.85),
        Key::PageDown | Key::Char('-') | Key::Char('_') => g.cam.zoom(1.0 / 0.85),
        Key::Tab => g.cam.mode = if m.shift { g.cam.mode.prev() } else { g.cam.mode.next() },
        Key::Char(c @ '1'..='7') => g.cam.mode = CamMode::ALL[c as usize - '1' as usize],
        Key::Char('h') | Key::Home => {
            g.cam.az = g.sim.view_pose().heading as f64;
            g.cam.el = 0.0;
            g.cam.fov = 70.0;
        }
        Key::Char('n') => g.cam.az = 0.0,
        Key::Char('b') => g.cam.az = wrap360(g.sim.view_pose().heading as f64 + 180.0),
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
    g.dirty = true;
    true
}

/// Dragging on the picture turns the camera; the wheel zooms.
pub fn camera_drag(g: &mut Game, dx: i32, dy: i32) {
    let per_px = g.cam.fov / W as f64;
    g.cam.turn(-dx as f64 * per_px, dy as f64 * per_px);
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
    panel(c, left, "SENSOR READINGS (as received)");
    let row_h = 14;
    for i in 0..NCH {
        let y = left.y + 8 + i as i32 * row_h;
        let rect = Rect::new(left.x + 2, y - 1, left.w - 4, row_h);
        if i == g.sens_sel {
            c.fill_rect(rect.x, rect.y, rect.w, rect.h, pal::PANEL2);
        }
        d.ui.add(rect, Act::Row(LIST_SENS, i));
        txt(c, left.x + 8, y, CHANNELS[i].name, if i == g.sens_sel { pal::WHITE } else { pal::DIM });
        let text = channel_text(d.prefs, i, values[i] as f64);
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
    }
    if r.env.dust_devil {
        say!("dust devil passing the rover", pal::AMBER);
    }
    if r.env.frost {
        say!("frost on the ground", pal::CYAN);
    }
    if r.env.tau > 3.0 {
        say!(&format!("DUST STORM: opacity {:.1}, the sun is dim", r.env.tau), pal::AMBER);
    }
    say!(&format!("Clouds: {} (cover {:.0} %)", r.env.clouds.kind.label(), r.env.clouds.cover * 100.0), pal::TEXT);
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
        Key::Char('u') | Key::Enter | Key::Space => {
            if let Some(q) = CHANNELS[g.sens_sel].q {
                prefs.units.cycle(q);
            }
        }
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
                if let Some(q) = CHANNELS[i].q {
                    prefs.units.cycle(q);
                }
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
    }
}
