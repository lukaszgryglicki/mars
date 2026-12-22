//! Map page: layers, zoom, the rover's track, planned and sent routes, other machines, a readout under the mouse
//! and the elevation/slope profile of the planned route. Clicking the map adds waypoints.

use crate::game::*;
use crate::gfx::*;
use crate::mapview::*;
use crate::pages::*;
use crate::ui::*;
use crate::units::{fmt_duration, Quantity as Q};
use crate::util::*;

pub const MAP: Rect = Rect::new(0, CONTENT_Y, 560, 440);
const SIDE: Rect = Rect::new(564, CONTENT_Y + 2, 234, 438);
const PROF: Rect = Rect::new(4, CONTENT_Y + 446, 792, 68);

fn grid_step(deg_per_px: f64) -> f64 {
    let raw = 90.0 * deg_per_px;
    [0.0001, 0.0002, 0.0005, 0.001, 0.002, 0.005, 0.01, 0.02, 0.05, 0.1, 0.2, 0.5, 1.0, 2.0, 5.0, 10.0, 15.0, 30.0].iter().copied().find(|s| *s >= raw).unwrap_or(30.0)
}

/// Whether a segment can touch the rectangle (both ends outside on the same side means it cannot).
fn near_rect(a: (f64, f64), b: (f64, f64), r: Rect) -> bool {
    let (x0, y0, x1, y1) = (r.x as f64, r.y as f64, r.right() as f64, r.bottom() as f64);
    !((a.0 < x0 && b.0 < x0) || (a.0 > x1 && b.0 > x1) || (a.1 < y0 && b.1 < y0) || (a.1 > y1 && b.1 > y1))
}

fn draw_line(c: &mut Canvas, a: (f64, f64), b: (f64, f64), col: Color, r: Rect) {
    if near_rect(a, b, r) && a.0.abs() < 1e5 && a.1.abs() < 1e5 && b.0.abs() < 1e5 && b.1.abs() < 1e5 {
        c.line(a.0.round() as i32, a.1.round() as i32, b.0.round() as i32, b.1.round() as i32, col);
    }
}

/// A line of a track or route; a segment that wraps around the antimeridian (longer than half the world) is not drawn.
fn draw_seg(c: &mut Canvas, a: (f64, f64), b: (f64, f64), col: Color, r: Rect, half_world: f64) {
    if (a.0 - b.0).abs() <= half_world {
        draw_line(c, a, b, col, r);
    }
}

/// The map geometry for the current state (centred on the rover unless the operator panned away).
pub fn view_geom(g: &mut Game) -> Geom {
    let (lon, lat) = match g.map.centre {
        Some(c) => c,
        None => {
            let p = g.sim.view_pose();
            (p.lon, p.lat)
        }
    };
    Geom::for_extent(g.map.extent_km, lon, lat, MAP.w, MAP.h)
}

pub fn map(d: &mut Draw, g: &mut Game) {
    d.c.fill_rect(0, CONTENT_Y, W as i32, CONTENT_H, pal::BG);
    let view = view_geom(g);
    g.map.last = Some(view);
    let ov = g.assets.overview();
    if ov.is_none() {
        g.assets.start_overview();
    }
    let pose = g.sim.view_pose();
    let src = Sources { terrain: &g.terrain, overview: ov.as_deref() };
    {
        let raster = g.map.raster(view, &src);
        blit_view(d.c, MAP.x, MAP.y, &view, raster);
    }
    let c = &mut *d.c;
    c.set_clip(MAP.x, MAP.y, MAP.w, MAP.h);
    let to_screen = |lon: f64, lat: f64| {
        let (x, y) = view.to_px(lon, lat);
        (x + MAP.x as f64, y + MAP.y as f64)
    };
    // graticule
    let step = grid_step(1.0 / view.ppd);
    let lon_half = MAP.w as f64 / 2.0 / (view.cos_c * view.ppd);
    let mut l = ((view.lon_c - lon_half) / step).floor() * step;
    while l <= view.lon_c + lon_half + step {
        let (x, _) = to_screen(l, view.lat_c);
        if x >= MAP.x as f64 && x < MAP.right() as f64 {
            c.fill_rect_alpha(x as i32, MAP.y, 1, MAP.h, pal::WHITE, 0.18);
            c.text_shadow(x as i32 + 2, MAP.y + 2, &trim_deg(wrap180(l)), pal::WHITE, &SMALL);
        }
        l += step;
    }
    let lat_half = MAP.h as f64 / 2.0 / view.ppd;
    let mut a = ((view.lat_c - lat_half) / step).floor() * step;
    while a <= view.lat_c + lat_half + step {
        let (_, y) = to_screen(view.lon_c, a);
        if y >= MAP.y as f64 && y < MAP.bottom() as f64 && a.abs() <= 90.0 {
            c.fill_rect_alpha(MAP.x, y as i32, MAP.w, 1, pal::WHITE, 0.18);
            c.text_shadow(MAP.x + 2, y as i32 - 14, &trim_deg(a), pal::WHITE, &SMALL);
        }
        a += step;
    }
    // the path driven so far
    let half_world = 180.0 * view.cos_c * view.ppd;
    let mut prev: Option<(f64, f64)> = None;
    for p in g.sim.track_visible() {
        let s = to_screen(p.v.lon, p.v.lat);
        if let Some(q) = prev {
            draw_seg(c, q, s, pal::CYAN, MAP, half_world);
        }
        prev = Some(s);
    }
    // routes: sent commands, then the plan
    let e = g.sim.earth_time();
    for cmd in &g.sim.cmds {
        let wps = cmd.route_at(e);
        if !wps.is_empty() {
            let st = cmd.state_at(e).label();
            if matches!(st, "IN FLIGHT" | "RECEIVED" | "EXECUTING") {
                let col = if st == "EXECUTING" { pal::GREEN } else { pal::MAGENTA };
                let done = cmd.reached_at(e);
                let mut from = if done == 0 { (pose.lon, pose.lat) } else { wps[done - 1] };
                for (n, w) in wps.iter().enumerate().skip(done) {
                    let (a, b) = (to_screen(from.0, from.1), to_screen(w.0, w.1));
                    draw_seg(c, a, b, col, MAP, half_world);
                    marker(c, b, col, n + 1);
                    from = *w;
                }
            }
        }
    }
    let mut from = (pose.lon, pose.lat);
    for (n, w) in g.plan.iter().enumerate() {
        let (a, b) = (to_screen(from.0, from.1), to_screen(w.0, w.1));
        draw_seg(c, a, b, pal::AMBER, MAP, half_world);
        draw_seg(c, (a.0 + 1.0, a.1), (b.0 + 1.0, b.1), pal::AMBER, MAP, half_world);
        marker(c, b, pal::AMBER, n + 1);
        from = *w;
    }
    // other machines (a name is written only where it does not cover an earlier one)
    let tv = g.sim.view_time();
    let mut taken: Vec<Rect> = Vec::new();
    for p in g.sim.catalog.all_at(tv, pose.lon, pose.lat) {
        let (x, y) = to_screen(p.lon, p.lat);
        if x > MAP.x as f64 - 20.0 && x < MAP.right() as f64 + 20.0 && y > MAP.y as f64 - 20.0 && y < MAP.bottom() as f64 + 20.0 {
            let o = &g.sim.catalog.items[p.idx];
            let (xi, yi) = (x as i32, y as i32);
            c.fill_rect(xi - 6, yi - 6, 13, 13, pal::BLACK);
            c.frame(xi - 6, yi - 6, 13, 13, if p.active { pal::GREEN } else { pal::DIM });
            c.text_aligned(xi, yi - 6, &o.kind.glyph().to_string(), if p.active { pal::GREEN } else { pal::TEXT }, &SMALL, 1, Align::Center);
            if !g.map.is_global() && g.map.extent_km <= EXTENTS_KM[9] {
                let label = Rect::new(xi - 7, yi - 7, 18 + SMALL.width_of(&o.name, 1) as i32, 15);
                if !taken.iter().any(|t| t.x < label.right() && label.x < t.right() && t.y < label.bottom() && label.y < t.bottom()) {
                    c.text_shadow(xi + 9, yi - 6, &o.name, pal::WHITE, &SMALL);
                    taken.push(label);
                }
            }
        }
    }
    // the rover as the operator sees it
    let (rx, ry) = to_screen(pose.lon, pose.lat);
    let th = (pose.heading as f64 + g.grid_deg(pose.lon, pose.lat)) * DEG;
    let (s, co) = (th.sin(), th.cos());
    let tip = (rx + 11.0 * s, ry - 11.0 * co);
    let (l1, l2) = ((rx - 7.0 * co - 6.0 * s, ry - 7.0 * s + 6.0 * co), (rx + 7.0 * co - 6.0 * s, ry + 7.0 * s + 6.0 * co));
    for (a, b) in [(tip, l1), (l1, l2), (l2, tip)] {
        draw_line(c, a, b, pal::WHITE, MAP);
        draw_line(c, (a.0 + 1.0, a.1), (b.0 + 1.0, b.1), pal::RED, MAP);
    }
    c.disc(rx as i32, ry as i32, 2, pal::RED);
    // the mouse
    if let Some((lon, lat)) = g.map.cursor {
        let (x, y) = to_screen(lon, lat);
        c.hline(x as i32 - 8, y as i32, 6, pal::AMBER);
        c.hline(x as i32 + 3, y as i32, 6, pal::AMBER);
        c.vline(x as i32, y as i32 - 8, 6, pal::AMBER);
        c.vline(x as i32, y as i32 + 3, 6, pal::AMBER);
    }
    // the middle of a map that was moved away from the rover: where the key W puts a waypoint (a global map has no middle)
    if g.map.centre.is_some() && !g.map.is_global() {
        let (x, y) = to_screen(view.lon_c, view.lat_c);
        c.hline(x as i32 - 12, y as i32, 8, pal::CYAN);
        c.hline(x as i32 + 5, y as i32, 8, pal::CYAN);
        c.vline(x as i32, y as i32 - 12, 8, pal::CYAN);
        c.vline(x as i32, y as i32 + 5, 8, pal::CYAN);
    }
    // scale bar and north
    let mpp = view.m_per_px();
    if !g.map.is_global() {
        let len = crate::charts::nice_step(110.0 * mpp);
        let px = (len / mpp) as i32;
        let (bx, by) = (MAP.x + 10, MAP.bottom() - 14);
        c.fill_rect(bx - 4, by - 12, px + 8, 22, pal::BLACK);
        c.hline(bx, by, px, pal::WHITE);
        c.vline(bx, by - 4, 8, pal::WHITE);
        c.vline(bx + px, by - 4, 8, pal::WHITE);
        c.text(bx + 2, by - 12, &d.prefs.units.fmt(Q::Length, len), pal::WHITE, &SMALL, 1);
    }
    c.reset_clip();
    c.frame(MAP.x, MAP.y, MAP.w, MAP.h, pal::BORDER);
    c.fill_rect(MAP.right() - 36, MAP.bottom() - 18, 34, 15, pal::BLACK);
    c.text_aligned(MAP.right() - 6, MAP.bottom() - 16, "N \u{2191}", pal::WHITE, &SMALL, 1, Align::Right);
    if g.assets.overview().is_none() {
        if let Some(st) = g.assets.overview_status() {
            c.text_shadow(MAP.x + 6, MAP.bottom() - 26, &st, pal::AMBER, &SMALL);
        }
    }
    d.ui.add(MAP, Act::Area(AREA_MAP));
    side(d, g, &pose);
    profile_strip(d, g, &pose, ov.as_deref());
}

fn trim_deg(v: f64) -> String {
    let t = format!("{:.4}", v);
    let t = t.trim_end_matches('0').trim_end_matches('.');
    format!("{}\u{b0}", if t.is_empty() || t == "-" { "0" } else { t })
}

fn marker(c: &mut Canvas, at: (f64, f64), col: Color, n: usize) {
    let (x, y) = (at.0 as i32, at.1 as i32);
    c.disc(x, y, 7, col);
    c.text_aligned(x, y - 6, &format!("{}", n), pal::BLACK, &SMALL, 1, Align::Center);
}

fn side(d: &mut Draw, g: &mut Game, pose: &crate::telemetry::Pose) {
    let c = &mut *d.c;
    panel(c, SIDE, "MAP");
    let mut y = SIDE.y + 10;
    for (i, l) in Layer::ALL.iter().enumerate() {
        let (col, row) = (i % 2, i / 2);
        d.ui.button(c, Rect::new(SIDE.x + 6 + col as i32 * 110, y + row as i32 * 20, 106, 18), &format!("{} {}", i + 1, l.label()), Act::Key(Key::Char(char::from(b'1' + i as u8)), Mods::NONE), g.map.layer == *l);
    }
    y += 62;
    d.ui.button(c, Rect::new(SIDE.x + 6, y, 52, 18), "ZOOM +", Act::Key(Key::Char('+'), Mods::NONE), false);
    d.ui.button(c, Rect::new(SIDE.x + 62, y, 52, 18), "ZOOM -", Act::Key(Key::Char('-'), Mods::NONE), false);
    d.ui.button(c, Rect::new(SIDE.x + 118, y, 52, 18), "GLOBAL", Act::Key(Key::Char('g'), Mods::NONE), g.map.is_global());
    d.ui.button(c, Rect::new(SIDE.x + 174, y, 54, 18), "FOLLOW", Act::Key(Key::Char('c'), Mods::NONE), g.map.centre.is_none());
    y += 24;
    let extent = g.map.extent_km;
    let extent_text = if extent <= 0.0 { "whole planet".to_string() } else { format!("{} across", d.prefs.units.fmt(Q::Length, extent * 1000.0)) };
    txt(c, SIDE.x + 8, y, &format!("scale: {}", extent_text), pal::DIM);
    d.ui.button(c, Rect::new(SIDE.x + 174, y - 3, 54, 16), "E TYPE", Act::Key(Key::Char('e'), Mods::NONE), false);
    y += 16;

    // under the mouse
    txt(c, SIDE.x + 8, y, "UNDER THE MOUSE", pal::CYAN);
    y += 14;
    let ov = g.assets.overview();
    let src = Sources { terrain: &g.terrain, overview: ov.as_deref() };
    match g.map.cursor {
        Some((lon, lat)) => {
            txt(c, SIDE.x + 8, y, &d.prefs.units.coord(lon, false), pal::TEXT);
            txt(c, SIDE.x + 8, y + 14, &d.prefs.units.coord(lat, true), pal::TEXT);
            let h = src.elevation(lon, lat);
            let sl = src.slope(lon, lat);
            txt(c, SIDE.x + 8, y + 28, &format!("elevation {}", d.prefs.units.fmt(Q::Length, h as f64)), pal::TEXT);
            let col = if sl > 25.0 { pal::RED } else if sl > 14.0 { pal::AMBER } else { pal::GREEN };
            txt(c, SIDE.x + 8, y + 42, &format!("slope {}", d.prefs.units.fmt(Q::Slope, sl as f64)), col);
            let (dist, brg) = dist_bearing(pose.lon, pose.lat, lon, lat);
            let brg = wrap360(brg - g.grid_deg(pose.lon, pose.lat));
            txt(c, SIDE.x + 8, y + 56, &format!("from rover {} at {:03.0}\u{b0}", d.prefs.units.fmt(Q::Length, dist), brg), pal::DIM);
        }
        None => {
            txt(c, SIDE.x + 8, y, "move the mouse over the map", pal::DIM);
        }
    }
    y += 76;
    // the rover
    txt(c, SIDE.x + 8, y, "ROVER (as last reported)", pal::CYAN);
    y += 14;
    let here = src.slope(pose.lon, pose.lat);
    txt(c, SIDE.x + 8, y, &format!("slope here {}", d.prefs.units.fmt(Q::Slope, here as f64)), if here > 20.0 { pal::AMBER } else { pal::TEXT });
    txt(c, SIDE.x + 8, y + 14, &format!("pitch {:+.1}\u{b0}  roll {:+.1}\u{b0}", pose.pitch, pose.roll), pal::TEXT);
    txt(c, SIDE.x + 8, y + 28, &format!("heading {:03.0}\u{b0} {}", pose.heading, compass_point(pose.heading as f64)), pal::TEXT);
    y += 46;
    // the plan
    txt(c, SIDE.x + 8, y, &format!("PLAN {} / {} waypoints", g.plan.len(), crate::sim::MAX_WAYPOINTS), pal::AMBER);
    y += 14;
    let (total, _) = route_length(pose.lon, pose.lat, &g.plan);
    if !g.plan.is_empty() {
        let eta = total / (g.speed_kmh / 3.6);
        txt(c, SIDE.x + 8, y, &format!("{} at {:.0} km/h: {}", d.prefs.units.fmt(Q::Length, total), g.speed_kmh, fmt_duration(eta)), pal::TEXT);
    } else {
        txt(c, SIDE.x + 8, y, "click the map to add waypoints", pal::DIM);
    }
    y += 18;
    d.ui.button(c, Rect::new(SIDE.x + 6, y, 52, 18), "SEND", Act::Key(Key::Enter, Mods::NONE), !g.plan.is_empty());
    d.ui.button(c, Rect::new(SIDE.x + 62, y, 52, 18), "UNDO", Act::Key(Key::Backspace, Mods::NONE), false);
    d.ui.button(c, Rect::new(SIDE.x + 118, y, 52, 18), "CLEAR", Act::Key(Key::Delete, Mods::NONE), false);
    d.ui.button(c, Rect::new(SIDE.x + 174, y, 54, 18), "STOP", Act::Key(Key::Char('s'), Mods::NONE), false);
    d.ui.button(c, Rect::new(SIDE.x + 6, y + 22, 222, 18), "W  WAYPOINT AT THE CROSS", Act::Key(Key::Char('w'), Mods::NONE), false);
    // legend
    let legend = legend(g.map.layer, g.map.range());
    if !legend.is_empty() {
        let ly = SIDE.bottom() - 18;
        let n = legend.len() as i32;
        let w = (SIDE.w - 12) / n;
        if g.map.layer == Layer::Elevation {
            txt(c, SIDE.x + 8, ly - 22, &format!("elevation in metres{}", if g.map.range().is_some() { " (this view)" } else { "" }), pal::DIM);
        }
        for (i, (col, label)) in legend.iter().enumerate() {
            let x = SIDE.x + 6 + i as i32 * w;
            c.fill_rect(x, ly - 8, w - 1, 8, canvas_colour(*col));
            c.text_aligned(x + w / 2, ly + 1, label, pal::DIM, &SMALL, 1, Align::Center);
        }
    }
}

/// Length of a route from a start through waypoints, and the number of legs.
pub fn route_length(lon: f64, lat: f64, wps: &[(f64, f64)]) -> (f64, usize) {
    let mut from = (lon, lat);
    let mut total = 0.0;
    for w in wps {
        total += dist_bearing(from.0, from.1, w.0, w.1).0;
        from = *w;
    }
    (total, wps.len())
}

fn profile_strip(d: &mut Draw, g: &mut Game, pose: &crate::telemetry::Pose, ov: Option<&crate::overview::Overview>) {
    let c = &mut *d.c;
    panel(c, PROF, "ROUTE PROFILE");
    let mut route: Vec<(f64, f64)> = vec![(pose.lon, pose.lat)];
    route.extend(g.plan.iter().copied());
    if g.plan.is_empty() {
        if let Some(cur) = g.map.cursor {
            route.push(cur);
        }
    }
    let src = Sources { terrain: &g.terrain, overview: ov };
    let pts = if route.len() >= 2 { profile(&src, &route, 200) } else { Vec::new() };
    if pts.len() < 2 {
        txt(c, PROF.x + 10, PROF.y + 28, "Click the map: the elevation and slope along the planned route appear here.", pal::DIM);
        return;
    }
    let (lo, hi) = pts.iter().fold((f32::MAX, f32::MIN), |(a, b), p| (a.min(p.h), b.max(p.h)));
    let span = (hi - lo).max(20.0);
    let (px, py, pw, ph) = (PROF.x + 8, PROF.y + 10, PROF.w - 250, PROF.h - 16);
    let total = pts.last().map_or(1.0, |p| p.dist_m).max(1.0);
    let xm = |dm: f64| px + (dm / total * (pw - 1) as f64) as i32;
    let ym = |h: f32| py + ph - 1 - (((h - lo) / span) * (ph - 2) as f32) as i32;
    for w in pts.windows(2) {
        let col = canvas_colour(slope_colour(w[1].slope_deg.abs()));
        let (x0, x1) = (xm(w[0].dist_m), xm(w[1].dist_m).max(xm(w[0].dist_m) + 1));
        let top = ym(w[1].h);
        c.fill_rect(x0, top, x1 - x0 + 1, py + ph - top, col);
        c.line(x0, ym(w[0].h), x1, top, pal::WHITE);
    }
    let climb: f32 = pts.windows(2).map(|w| (w[1].h - w[0].h).max(0.0)).sum();
    let drop: f32 = pts.windows(2).map(|w| (w[0].h - w[1].h).max(0.0)).sum();
    let max_up = pts.iter().map(|p| p.slope_deg).fold(0.0f32, f32::max);
    let max_down = pts.iter().map(|p| p.slope_deg).fold(0.0f32, f32::min);
    let tx = px + pw + 10;
    let u = &d.prefs.units;
    txt(c, tx, PROF.y + 8, &format!("route {}", u.fmt(Q::Length, total)), pal::TEXT);
    txt(c, tx, PROF.y + 21, &format!("climb {}  drop {}", u.fmt(Q::Length, climb as f64), u.fmt(Q::Length, drop as f64)), pal::TEXT);
    txt(c, tx, PROF.y + 34, &format!("steepest up {:.0}\u{b0}  down {:.0}\u{b0}", max_up, -max_down), if max_up > 24.0 || -max_down > 24.0 { pal::RED } else if max_up > 14.0 || -max_down > 14.0 { pal::AMBER } else { pal::GREEN });
    txt(c, tx, PROF.y + 47, &format!("elevation {} .. {}", u.fmt(Q::Length, lo as f64), u.fmt(Q::Length, hi as f64)), pal::DIM);
}

// ---------------------------------------------------------------------------------------------
// input

pub fn map_key(g: &mut Game, k: Key, m: Mods) -> bool {
    let view = view_geom(g);
    let pace = m.pace();
    // an arrow key moves the map by a fortieth of the view, with Shift by a quarter (as a plain key did before), with Ctrl by 1/400
    let frac = pace.pick(0.0025, 0.025, 0.25);
    let pan = |g: &mut Game, dx: f64, dy: f64| {
        if g.map.is_global() {
            return;
        }
        let (lon, lat) = view.to_lonlat(view.w as f64 / 2.0 + dx * view.w as f64 * frac, view.h as f64 / 2.0 + dy * view.h as f64 * frac);
        g.map.centre = Some((lon, lat));
    };
    match k {
        Key::Left => pan(g, -1.0, 0.0),
        Key::Right => pan(g, 1.0, 0.0),
        Key::Up => pan(g, 0.0, -1.0),
        Key::Down => pan(g, 0.0, 1.0),
        Key::Char('+') | Key::Char('=') | Key::PageUp => g.map.zoom_in(pace),
        Key::Char('-') | Key::Char('_') | Key::PageDown => g.map.zoom_out(pace),
        Key::Char('g') => {
            g.map.extent_km = 0.0;
            g.map.centre = None;
        }
        Key::Char('c') | Key::Home => g.map.centre = None,
        Key::Tab | Key::Char('l') => g.map.layer = if m.shift { Layer::ALL[(Layer::ALL.iter().position(|l| *l == g.map.layer).unwrap_or(0) + 4) % 5] } else { g.map.layer.next() },
        Key::Char(c @ '1'..='5') => g.map.layer = Layer::ALL[c as usize - '1' as usize],
        Key::Backspace => {
            g.plan.pop();
        }
        Key::Delete | Key::Char('x') => g.plan.clear(),
        // the keyboard's way to what a click does: the arrow keys move the map, W puts a waypoint at its middle
        Key::Char('w') => match g.map.centre {
            _ if g.map.is_global() => g.say("zoom in first: W adds a waypoint at the cross in the middle of a map that is not global"),
            // the middle as drawn (near a pole it is kept 2 degrees short of it), where the cross is
            Some(_) => match g.add_waypoint(view.lon_c, view.lat_c) {
                Ok(()) => {
                    let n = g.plan.len();
                    g.say(&format!("waypoint {} added at the middle of the map: Enter sends the plan", n));
                }
                Err(e) => g.say(&e),
            },
            None => g.say("move the map first (arrow keys, or drag it): W adds a waypoint at the cross in its middle"),
        },
        _ => return false,
    }
    true
}

/// Position of a canvas point on the last drawn map (None outside the map or in the black margin beyond a pole).
pub fn place_at(g: &Game, x: i32, y: i32) -> Option<(f64, f64)> {
    let view = g.map.last?;
    if !MAP.contains(x, y) {
        return None;
    }
    let (px, py) = ((x - MAP.x) as f64 + 0.5, (y - MAP.y) as f64 + 0.5);
    if (view.lat_c - (py - view.h as f64 / 2.0) / view.ppd).abs() > 90.0 {
        return None;
    }
    Some(view.to_lonlat(px, py))
}

pub fn map_move(g: &mut Game, x: i32, y: i32, buttons_down: bool) {
    g.map.cursor = place_at(g, x, y);
    if let (Some(from), true) = (g.map.drag_from, buttons_down) {
        let (dx, dy) = (x - from.0, y - from.1);
        if dx.abs() + dy.abs() > 4 || g.map.drag_moved {
            g.map.drag_moved = true;
            // the view of the current centre, not the last drawn one: several moves can arrive between two frames; a
            // global map shows the same whole planet wherever its centre is, so it has nothing to move
            if !g.map.is_global() {
                let view = view_geom(g);
                let (lon, lat) = view.to_lonlat(view.w as f64 / 2.0 - dx as f64, view.h as f64 / 2.0 - dy as f64);
                g.map.centre = Some((lon, lat));
            }
            g.map.drag_from = Some((x, y));
        }
    }
}

pub fn map_press(g: &mut Game, x: i32, y: i32, button: u8) {
    if button == 1 {
        g.map.drag_from = Some((x, y));
        g.map.drag_moved = false;
    } else if button == 3 {
        // remove the waypoint nearest to the click, or the last one
        if let (Some(view), true) = (g.map.last, !g.plan.is_empty()) {
            let near = g
                .plan
                .iter()
                .enumerate()
                .map(|(i, w)| {
                    let (px, py) = view.to_px(w.0, w.1);
                    (i, ((px + MAP.x as f64 - x as f64).powi(2) + (py + MAP.y as f64 - y as f64).powi(2)).sqrt())
                })
                .min_by(|a, b| a.1.total_cmp(&b.1));
            if let Some((i, dist)) = near {
                g.plan.remove(if dist < 14.0 { i } else { g.plan.len() - 1 });
            }
        }
    }
}

pub fn map_release(g: &mut Game, x: i32, y: i32, button: u8) {
    if button == 1 {
        let moved = g.map.drag_moved;
        g.map.drag_from = None;
        g.map.drag_moved = false;
        if !moved {
            if let Some((lon, lat)) = place_at(g, x, y) {
                match g.add_waypoint(lon, lat) {
                    Ok(()) => {
                        let n = g.plan.len();
                        g.say(&format!("waypoint {} added: Enter sends the plan", n));
                    }
                    Err(e) => g.say(&e),
                }
            }
        }
    }
}

pub fn map_wheel(g: &mut Game, dy: i32, pace: Pace) {
    if dy > 0 {
        g.map.zoom_in(pace);
    } else if dy < 0 {
        g.map.zoom_out(pace);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grid_steps_grow_with_the_scale() {
        assert!(grid_step(1.0 / 2000.0) <= 0.05);
        assert_eq!(grid_step(1.0 / 2.0), 30.0);
        let mut last = 0.0;
        for ppd in [4000.0, 400.0, 40.0, 4.0, 1.0] {
            let s = grid_step(1.0 / ppd);
            assert!(s >= last);
            last = s;
        }
    }

    #[test]
    fn route_lengths_add_up() {
        let (d, n) = route_length(0.0, 0.0, &[(0.0, 1.0), (1.0, 1.0)]);
        assert_eq!(n, 2);
        let one_deg = M_PER_DEG;
        assert!((d - 2.0 * one_deg).abs() < 200.0, "{}", d);
        assert_eq!(route_length(10.0, 10.0, &[]).0, 0.0);
    }

    #[test]
    fn segments_far_outside_the_map_are_skipped() {
        let r = MAP;
        assert!(!near_rect((-100.0, 100.0), (-50.0, 300.0), r));
        assert!(near_rect((-100.0, 100.0), (50.0, 100.0), r));
        assert!(near_rect((-1e6, 200.0), (1e6, 200.0), r));
        assert_eq!(trim_deg(137.5), "137.5\u{b0}");
        assert_eq!(trim_deg(10.0), "10\u{b0}");
        assert_eq!(trim_deg(0.0), "0\u{b0}");
    }
}
