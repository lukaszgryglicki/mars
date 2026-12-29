//! Map page: layers, zoom, the rover's track, planned and sent routes, other machines, a readout under the mouse
//! and the elevation/slope profile of the planned route. Clicking the map adds waypoints.

use crate::game::*;
use crate::gfx::*;
use crate::mapview::*;
use crate::orbview::FOOTPRINT_PER_SIDE;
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

/// The numbers of a graticule. One is kept inside the map and dropped when it would cover another (or the scale bar or the
/// north arrow), so that lines that lie close together never pile their numbers up.
struct Labels {
    taken: Vec<Rect>,
    texts: Vec<(i32, i32, String)>,
}

impl Labels {
    fn new(covered: Vec<Rect>) -> Labels {
        Labels { taken: covered, texts: Vec::new() }
    }

    fn put(&mut self, x: i32, y: i32, text: &str) {
        let (w, h) = (SMALL.width_of(text, 1) as i32 + 1, SMALL.h as i32 + 1);
        let x = x.clamp(MAP.x + 1, (MAP.right() - 1 - w).max(MAP.x + 1));
        let y = y.clamp(MAP.y + 1, (MAP.bottom() - 1 - h).max(MAP.y + 1));
        let r = Rect::new(x - 2, y - 1, w + 4, h + 2);
        if self.taken.iter().any(|t| t.x < r.right() && r.x < t.right() && t.y < r.bottom() && r.y < t.bottom()) {
            return;
        }
        self.taken.push(r);
        self.texts.push((x, y, text.to_string()));
    }

    fn draw(&self, c: &mut Canvas) {
        for (x, y, t) in &self.texts {
            c.text_shadow(*x, *y, t, pal::WHITE, &SMALL);
        }
    }
}

/// The scale bar: its length in metres and in pixels.
fn scale_bar(view: &Geom) -> (f64, i32) {
    let mpp = view.m_per_px();
    let len = crate::charts::nice_step(110.0 * mpp);
    (len, (len / mpp) as i32)
}

/// What the scale bar and the north arrow cover of the map.
fn covered(view: &Geom, global: bool) -> Vec<Rect> {
    let mut r = vec![Rect::new(MAP.right() - 36, MAP.bottom() - 18, 34, 15)];
    if !global {
        r.push(Rect::new(MAP.x + 6, MAP.bottom() - 26, scale_bar(view).1 + 8, 22));
    }
    r
}

/// The part of the segment a-b inside the rectangle (and the pixel round it), or `None` when it misses it. It is done in
/// floating point, before the pixel arithmetic: close to the ground a waypoint 10 km away is 150 000 pixels from the middle
/// of the map, and the drawing of a line walks all the pixels between its ends.
fn clip_segment(a: (f64, f64), b: (f64, f64), r: Rect) -> Option<((f64, f64), (f64, f64))> {
    if ![a.0, a.1, b.0, b.1].iter().all(|v| v.is_finite()) {
        return None;
    }
    let (x0, y0, x1, y1) = (r.x as f64 - 1.0, r.y as f64 - 1.0, r.right() as f64, r.bottom() as f64);
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let (mut t0, mut t1) = (0.0f64, 1.0f64);
    for (p, q) in [(-dx, a.0 - x0), (dx, x1 - a.0), (-dy, a.1 - y0), (dy, y1 - a.1)] {
        if p == 0.0 {
            // parallel to this edge: outside it, the whole segment is
            if q < 0.0 {
                return None;
            }
        } else {
            let t = q / p;
            if p < 0.0 {
                if t > t1 {
                    return None;
                }
                t0 = t0.max(t);
            } else {
                if t < t0 {
                    return None;
                }
                t1 = t1.min(t);
            }
        }
    }
    // whatever the precision left of far-away coordinates, the cut lies on the map
    let cut = |t: f64| ((a.0 + t * dx).clamp(x0, x1), (a.1 + t * dy).clamp(y0, y1));
    Some((cut(t0), cut(t1)))
}

fn draw_line(c: &mut Canvas, a: (f64, f64), b: (f64, f64), col: Color, r: Rect) {
    if let Some((p, q)) = clip_segment(a, b, r) {
        c.line(p.0.round() as i32, p.1.round() as i32, q.0.round() as i32, q.1.round() as i32, col);
    }
}

/// A line of a track or route; a segment that wraps around the antimeridian (longer than half the world) is not drawn.
fn draw_seg(c: &mut Canvas, a: (f64, f64), b: (f64, f64), col: Color, r: Rect, half_world: f64) {
    if (a.0 - b.0).abs() <= half_world {
        draw_line(c, a, b, col, r);
    }
}

/// The map geometry for the current state (centred on the vehicle on show, the rover or the place under an orbiter, unless the
/// operator panned away).
pub fn view_geom(g: &mut Game) -> Geom {
    view_geom_px(g, MAP.w, MAP.h)
}

/// The map geometry for the current state at `w` x `h` pixels (those of the canvas on a scaled one).
fn view_geom_px(g: &mut Game, w: i32, h: i32) -> Geom {
    let (lon, lat) = match g.map.centre {
        Some(c) => c,
        None => g.vehicle_place(),
    };
    g.map.geom(lon, lat, w, h)
}

pub fn map(d: &mut Draw, g: &mut Game) {
    d.c.fill_rect(0, CONTENT_Y, W as i32, CONTENT_H, pal::BG);
    let view = view_geom(g);
    g.map.last = Some(view);
    let (ov, mid) = (g.assets.overview(), g.assets.mid());
    if ov.is_none() {
        g.assets.start_overview();
    }
    let pose = g.sim.view_pose();
    {
        // the map is made at the pixels that the canvas has for it (`Canvas::set_scale`), not made small and scaled up
        let (pw, ph) = (d.c.sx(MAP.right()) - d.c.sx(MAP.x), d.c.sy(MAP.bottom()) - d.c.sy(MAP.y));
        let mut fine = if (pw, ph) == (MAP.w, MAP.h) { view } else { view_geom_px(g, pw, ph) };
        g.map_detail(&mut fine, d.prefs);
        let data = MapInput { terrain: &g.terrain, overview: ov.clone(), mid, models: g.map_models() };
        if g.interactive() {
            g.map.draw_live(d.c, (MAP.x, MAP.y), fine, &data);
        } else {
            let src = data.sources();
            let raster = g.map.raster(fine, &src);
            blit_view(d.c, MAP.x, MAP.y, (MAP.w, MAP.h), &fine, raster);
        }
    }
    let c = &mut *d.c;
    c.set_clip(MAP.x, MAP.y, MAP.w, MAP.h);
    let to_screen = |lon: f64, lat: f64| {
        let (x, y) = view.to_px(lon, lat);
        (x + MAP.x as f64, y + MAP.y as f64)
    };
    // graticule
    let mut labels = Labels::new(covered(&view, g.map.is_global()));
    if view.pole != 0.0 {
        polar_graticule(c, &view, grid_step(1.0 / view.ppd), &mut labels);
    } else {
        plain_graticule(c, &view, &mut labels);
    }
    labels.draw(c);
    // the path driven so far (a map round a pole has no antimeridian to wrap around)
    let half_world = if view.pole != 0.0 { f64::MAX } else { 180.0 * view.cos_c * view.ppd };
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
    // where the camera on show looks (the picture of F1): the cone of the rover's view, or the ground in an orbiter's picture
    let orbiter = if g.on_orbiter() {
        let (w, h) = g.resolution(d.prefs);
        g.orbiter_on_map(w, h, ORBIT_TRACK_S, ORBIT_TRACK_STEP_S)
    } else {
        None
    };
    let reach = cone_reach(&view);
    match &orbiter {
        None => {
            let bearing = g.cam.az + g.grid_deg(pose.lon, pose.lat);
            draw_view_cone(c, &view, pose.lon, pose.lat, bearing, g.cam.fov, reach);
        }
        Some(o) => {
            let mut prev: Option<(f64, f64)> = None;
            for &(lo, la) in &o.track {
                let s = to_screen(lo, la);
                if let Some(q) = prev {
                    draw_seg(c, q, s, ORBIT_TRACK_COL, MAP, half_world);
                }
                prev = Some(s);
            }
            if o.outline.iter().any(|p| p.2) {
                draw_footprint(c, &view, &o.outline, (o.fix.lon, o.fix.lat));
            } else {
                // only the sky in its picture: which way it looks, from the place under it
                draw_view_cone(c, &view, o.fix.lon, o.fix.lat, g.cam.az, g.cam.fov, reach);
            }
        }
    }
    // the rover as the operator sees it: the sharp corner of its marker is where it heads
    let at = to_screen(pose.lon, pose.lat);
    draw_dart(c, at, view.bearing_dir(pose.lon, pose.lat, pose.heading as f64 + g.grid_deg(pose.lon, pose.lat)), pal::RED);
    // the orbiter on show, heading along its ground track
    if let Some(o) = &orbiter {
        let at = to_screen(o.fix.lon, o.fix.lat);
        draw_dart(c, at, view.bearing_dir(o.fix.lon, o.fix.lat, o.fix.heading_deg), pal::GREEN);
        let name = g.vehicle.short();
        let predicted = g.orbiter_unheard().then(|| format!("{name} (predicted)"));
        c.text_shadow(at.0 as i32 + 12, at.1 as i32 - 6, predicted.as_deref().unwrap_or(name), pal::GREEN, &SMALL);
    }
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
    if !g.map.is_global() {
        let (len, px) = scale_bar(&view);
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
    if view.pole != 0.0 {
        // north is not one direction round a pole: the arrow points where it is at the middle of the map
        let boxr = Rect::new(MAP.right() - 36, MAP.bottom() - 18, 34, 15);
        c.text(MAP.right() - 33, MAP.bottom() - 16, "N", pal::WHITE, &SMALL, 1);
        let (dx, dy) = view.bearing_dir(view.lon_c, view.lat_c, 0.0);
        let (cx, cy) = ((MAP.right() - 15) as f64, (MAP.bottom() - 11) as f64);
        let (tip, tail) = ((cx + 6.0 * dx, cy + 6.0 * dy), (cx - 6.0 * dx, cy - 6.0 * dy));
        draw_line(c, tail, tip, pal::WHITE, boxr);
        for a in [0.5f64, -0.5] {
            let (sa, ca) = a.sin_cos();
            draw_line(c, tip, (tip.0 + 4.0 * (-dx * ca + dy * sa), tip.1 + 4.0 * (-dx * sa - dy * ca)), pal::WHITE, boxr);
        }
    } else {
        c.text_aligned(MAP.right() - 6, MAP.bottom() - 16, "N \u{2191}", pal::WHITE, &SMALL, 1, Align::Right);
    }
    if g.assets.overview().is_none() {
        if let Some(st) = g.assets.overview_status() {
            c.text_shadow(MAP.x + 6, MAP.bottom() - 26, &st, pal::AMBER, &SMALL);
        }
    }
    d.ui.add(MAP, Act::Area(AREA_MAP));
    side(d, g, &pose);
    profile_strip(d, g, &pose, ov);
}

fn trim_deg(v: f64) -> String {
    let t = format!("{:.4}", v);
    let t = t.trim_end_matches('0').trim_end_matches('.');
    format!("{}\u{b0}", if t.is_empty() || t == "-" { "0" } else { t })
}

/// A faint one-pixel line over the map (light over dark ground, dark over bright ground such as a polar cap).
fn faint_line(c: &mut Canvas, a: (f64, f64), b: (f64, f64)) {
    let Some((a, b)) = clip_segment(a, b, MAP) else { return };
    let (mut x, mut y, x1, y1) = (a.0.round() as i32, a.1.round() as i32, b.0.round() as i32, b.1.round() as i32);
    let (dx, dy) = ((x1 - x).abs(), -(y1 - y).abs());
    let (sx, sy) = (if x < x1 { 1 } else { -1 }, if y < y1 { 1 } else { -1 });
    let mut err = dx + dy;
    loop {
        let [red, green, blue] = unpack(c.get(x, y));
        let bright = 0.299 * red as f32 + 0.587 * green as f32 + 0.114 * blue as f32 > 150.0;
        c.blend(x, y, if bright { pal::BLACK } else { pal::WHITE }, 0.22);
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

/// The part (distances from `o` along the unit vector `d`, from, to) of a ray that is inside a rectangle.
fn ray_in_rect(o: (f64, f64), d: (f64, f64), r: Rect) -> Option<(f64, f64)> {
    let (mut t0, mut t1) = (0.0f64, f64::MAX);
    for (o, d, lo, hi) in [(o.0, d.0, r.x as f64, r.right() as f64), (o.1, d.1, r.y as f64, r.bottom() as f64)] {
        if d.abs() < 1e-12 {
            if o < lo || o > hi {
                return None;
            }
        } else {
            let (a, b) = ((lo - o) / d, (hi - o) / d);
            t0 = t0.max(a.min(b));
            t1 = t1.min(a.max(b));
        }
    }
    (t0 <= t1).then_some((t0, t1))
}

/// The directions (radians, x = o.x + cos a, y = o.y + sin a) in which a rectangle is seen from `o`: the middle one and the
/// half-width of the view; from a point inside it, all round.
fn cone_to_rect(o: (f64, f64), r: Rect) -> (f64, f64) {
    let (x0, y0, x1, y1) = (r.x as f64, r.y as f64, r.right() as f64, r.bottom() as f64);
    if o.0 >= x0 && o.0 <= x1 && o.1 >= y0 && o.1 <= y1 {
        return (0.0, std::f64::consts::PI);
    }
    let base = ((y0 + y1) / 2.0 - o.1).atan2((x0 + x1) / 2.0 - o.0);
    let spread = [(x0, y0), (x1, y0), (x1, y1), (x0, y1)]
        .iter()
        .map(|c| {
            let d = (c.1 - o.1).atan2(c.0 - o.0) - base;
            (d - std::f64::consts::TAU * (d / std::f64::consts::TAU).round()).abs()
        })
        .fold(0.0, f64::max);
    (base, spread)
}

/// The step of the meridians of the usual map. A degree of longitude is only `cos_c` as wide on it as one of latitude, so
/// the meridians have a step of their own: with the step of the parallels their numbers would lie on each other at high
/// latitudes.
fn meridian_step(view: &Geom) -> f64 {
    grid_step(1.0 / (view.ppd * view.cos_c))
}

/// The graticule of the usual map.
fn plain_graticule(c: &mut Canvas, view: &Geom, labels: &mut Labels) {
    let to_screen = |lon: f64, lat: f64| {
        let (x, y) = view.to_px(lon, lat);
        (x + MAP.x as f64, y + MAP.y as f64)
    };
    let lon_step = meridian_step(view);
    let lon_half = MAP.w as f64 / 2.0 / (view.cos_c * view.ppd);
    let mut l = ((view.lon_c - lon_half) / lon_step).floor() * lon_step;
    while l <= view.lon_c + lon_half + lon_step {
        let (x, _) = to_screen(l, view.lat_c);
        if x >= MAP.x as f64 && x < MAP.right() as f64 {
            c.fill_rect_alpha(x as i32, MAP.y, 1, MAP.h, pal::WHITE, 0.18);
            labels.put(x as i32 + 2, MAP.y + 2, &trim_deg(wrap180(l)));
        }
        l += lon_step;
    }
    let lat_step = grid_step(1.0 / view.ppd);
    let lat_half = MAP.h as f64 / 2.0 / view.ppd;
    let mut a = ((view.lat_c - lat_half) / lat_step).floor() * lat_step;
    while a <= view.lat_c + lat_half + lat_step {
        let (_, y) = to_screen(view.lon_c, a);
        if y >= MAP.y as f64 && y < MAP.bottom() as f64 && a.abs() <= 90.0 {
            c.fill_rect_alpha(MAP.x, y as i32, MAP.w, 1, pal::WHITE, 0.18);
            labels.put(MAP.x + 2, y as i32 - 14, &trim_deg(a));
        }
        a += lat_step;
    }
}

/// The graticule of a map round a pole: circles of latitude every `step` degrees and rays of longitude.
fn polar_graticule(c: &mut Canvas, view: &Geom, step: f64, labels: &mut Labels) {
    let pole = view.to_px(view.lon_up, 90.0 * view.pole);
    let o = (pole.0 + MAP.x as f64, pole.1 + MAP.y as f64);
    let (x0, y0, x1, y1) = (MAP.x as f64, MAP.y as f64, MAP.right() as f64, MAP.bottom() as f64);
    let near = (o.0.clamp(x0, x1) - o.0).hypot(o.1.clamp(y0, y1) - o.1);
    let far = [(x0, y0), (x1, y0), (x1, y1), (x0, y1)].iter().map(|p| (p.0 - o.0).hypot(p.1 - o.1)).fold(0.0, f64::max);
    let (base, spread) = cone_to_rect(o, MAP);
    // circles of latitude: a polyline over the arc that is on the map
    let mut k = (near / (step * view.ppd)).ceil().max(1.0);
    while k * step * view.ppd <= far {
        let r = k * step * view.ppd;
        let n = (2.0 * spread / (6.0 / r).clamp(1e-4, 0.1)).ceil().max(1.0) as usize;
        let pts: Vec<(f64, f64)> = (0..=n).map(|i| base - spread + 2.0 * spread * i as f64 / n as f64).map(|a| (o.0 + r * a.cos(), o.1 + r * a.sin())).collect();
        for w in pts.windows(2) {
            faint_line(c, w[0], w[1]);
        }
        // named where it is nearest to the left edge of the map
        if let Some(p) = pts.iter().filter(|p| p.0 >= x0 && p.0 < x1 && p.1 >= y0 && p.1 < y1).min_by(|a, b| a.0.total_cmp(&b.0)) {
            labels.put(p.0 as i32 + 2, p.1 as i32 + 2, &trim_deg(view.pole * (90.0 - k * step)));
        }
        k += 1.0;
    }
    // rays of longitude, as far apart as the circles are, over the directions in which the map is seen from the pole: a ray
    // of longitude t from the meridian that leads up is in the direction -pi/2 - pole t
    let spacing = if near == 0.0 { 150.0 } else { (near + far) / 2.0 };
    let lstep = [0.0001, 0.0002, 0.0005, 0.001, 0.002, 0.005, 0.01, 0.02, 0.05, 0.1, 0.2, 0.5, 1.0, 2.0, 5.0, 10.0, 15.0, 30.0, 45.0, 90.0]
        .iter()
        .copied()
        .find(|s| spacing * s * DEG >= 90.0)
        .unwrap_or(90.0);
    let from_dir = |a: f64| view.lon_up - view.pole * (a + std::f64::consts::FRAC_PI_2) / DEG;
    let (l0, l1) = (from_dir(base - spread), from_dir(base + spread));
    let (lo, hi) = (l0.min(l1), l0.max(l1));
    let mut k = (lo / lstep).ceil();
    while k * lstep <= hi {
        let lon = k * lstep;
        let t = (lon - view.lon_up) * DEG;
        let d = (-view.pole * t.sin(), -t.cos());
        if let Some((t0, t1)) = ray_in_rect(o, d, MAP) {
            faint_line(c, (o.0 + d.0 * t0, o.1 + d.1 * t0), (o.0 + d.0 * t1, o.1 + d.1 * t1));
            // named at the far end of the part that is on the map
            let at = t1 - 16.0;
            if at > t0 + 4.0 {
                labels.put((o.0 + d.0 * at) as i32 + 2, (o.1 + d.1 * at) as i32 - 5, &trim_deg(wrap180(lon)));
            }
        }
        k += 1.0;
    }
}

/// The cone of the camera's view is drawn this transparent over the map, at least this many pixels long.
const CONE_ALPHA: f32 = 0.16;
const CONE_MIN_PX: f64 = 40.0;
/// The ground track of an orbiter on show is drawn from this long before its moment to this long after it (s), a point
/// every `ORBIT_TRACK_STEP_S`.
const ORBIT_TRACK_S: f64 = 600.0;
const ORBIT_TRACK_STEP_S: f64 = 20.0;
const ORBIT_TRACK_COL: Color = rgb(60, 150, 90);

/// Fills a polygon (given by its corners on the screen, any shape, even-odd) where it is inside `clip`, blended with `alpha`.
pub fn fill_poly(c: &mut Canvas, pts: &[(f64, f64)], col: Color, alpha: f32, clip: Rect) {
    if pts.len() < 3 || pts.iter().any(|p| !p.0.is_finite() || !p.1.is_finite()) {
        return;
    }
    let (lo, hi) = pts.iter().fold((f64::MAX, f64::MIN), |(a, b), p| (a.min(p.1), b.max(p.1)));
    let (y0, y1) = ((lo.floor() as i64).max(clip.y as i64), (hi.ceil() as i64).min(clip.bottom() as i64 - 1));
    let tint = if alpha >= 1.0 { None } else { Some(Tint::new(col, alpha)) };
    let mut xs: Vec<f64> = Vec::new();
    for y in y0..=y1 {
        let yc = y as f64 + 0.5;
        xs.clear();
        for k in 0..pts.len() {
            let (a, b) = (pts[k], pts[(k + 1) % pts.len()]);
            if (a.1 <= yc) != (b.1 <= yc) {
                xs.push(a.0 + (yc - a.1) / (b.1 - a.1) * (b.0 - a.0));
            }
        }
        xs.sort_by(f64::total_cmp);
        for span in xs.chunks_exact(2) {
            let (xa, xb) = ((span[0].round() as i64).max(clip.x as i64), (span[1].round() as i64).min(clip.right() as i64));
            if xb <= xa { continue; }
            if let Some(tint) = &tint {
                c.tint_span(xa as i32, xb as i32, y as i32, tint);
            } else {
                for x in xa..xb { c.put(x as i32, y as i32, col); }
            }
        }
    }
}

/// The corners of a vehicle's marker: a narrow triangle round its place `at` whose sharp corner (32 degrees, the other two 74)
/// points `fwd` (a unit vector on the screen: right, down), where the vehicle heads.
pub fn dart(at: (f64, f64), fwd: (f64, f64)) -> [(f64, f64); 3] {
    let side = (-fwd.1, fwd.0);
    let back = (at.0 - 7.0 * fwd.0, at.1 - 7.0 * fwd.1);
    [(at.0 + 14.0 * fwd.0, at.1 + 14.0 * fwd.1), (back.0 + 6.0 * side.0, back.1 + 6.0 * side.1), (back.0 - 6.0 * side.0, back.1 - 6.0 * side.1)]
}

/// A vehicle's marker, filled, with a white rim (the triangle shrunk round the centre of its inner circle by the width of the
/// rim, painted over the white one) and a black dot on its very place.
fn draw_dart(c: &mut Canvas, at: (f64, f64), fwd: (f64, f64), fill: Color) {
    let p = dart(at, fwd);
    fill_poly(c, &p, pal::WHITE, 1.0, MAP);
    let side = |a: (f64, f64), b: (f64, f64)| (a.0 - b.0).hypot(a.1 - b.1);
    let (la, lb, lc) = (side(p[1], p[2]), side(p[2], p[0]), side(p[0], p[1]));
    let per = la + lb + lc;
    let centre = ((la * p[0].0 + lb * p[1].0 + lc * p[2].0) / per, (la * p[0].1 + lb * p[1].1 + lc * p[2].1) / per);
    let area = ((p[1].0 - p[0].0) * (p[2].1 - p[0].1) - (p[2].0 - p[0].0) * (p[1].1 - p[0].1)).abs() / 2.0;
    let r = 2.0 * area / per;
    let k = ((r - 1.4) / r).max(0.0);
    let inner = p.map(|q| (centre.0 + (q.0 - centre.0) * k, centre.1 + (q.1 - centre.1) * k));
    fill_poly(c, &inner, fill, 1.0, MAP);
    if MAP.contains(at.0 as i32, at.1 as i32) {
        c.put(at.0 as i32, at.1 as i32, pal::BLACK);
    }
}

/// The cone of a camera's view on the map (pixels of the map): the camera's place, then the places `reach_m` away along the
/// bearings of its field of view (`fov` degrees round the true bearing `bearing`), the edges first and last and the arc
/// between them every 3 degrees or less.
pub fn cone(view: &Geom, lon: f64, lat: f64, bearing: f64, fov: f64, reach_m: f64) -> Vec<(f64, f64)> {
    let n = ((fov / 3.0).ceil() as usize).max(1);
    std::iter::once(view.to_px(lon, lat))
        .chain((0..=n).map(|i| {
            let (lo, la) = destination(lon, lat, bearing - fov / 2.0 + fov * i as f64 / n as f64, reach_m);
            view.to_px(lo, la)
        }))
        .collect()
}

/// A polygon of the map (pixels of the map) as it is drawn on a map of all the longitudes, whose edge it may cross: its corners
/// made continuous (a step of more than half the world across the edge is the same step the other way round), closed along
/// the top or the bottom of the map when it goes round a pole, and copies of it a whole world to either side, so that each
/// part of it is drawn where it lies (what is beyond the map is cut off). A map round a pole has no edge.
pub fn across_edge(view: &Geom, pts: &[(f64, f64)]) -> Vec<Vec<(f64, f64)>> {
    if view.pole != 0.0 || pts.len() < 2 {
        return vec![pts.to_vec()];
    }
    let world = 360.0 * view.cos_c * view.ppd;
    let mut one: Vec<(f64, f64)> = Vec::with_capacity(pts.len() + 2);
    for &(x, y) in pts {
        let x = match one.last() {
            Some(&(px, _)) => x + ((px - x) / world).round() * world,
            None => x,
        };
        one.push((x, y));
    }
    let (first, last) = (one[0], one[one.len() - 1]);
    let turns = ((last.0 - first.0) / world).round();
    if turns != 0.0 {
        // round a pole (the one on the side of the polygon): on to the first corner a world on, along the pole, and back
        let north = one.iter().map(|p| p.1).sum::<f64>() / (one.len() as f64) < view.to_px(view.lon_c, 0.0).1;
        let pole_y = view.to_px(view.lon_c, if north { 90.0 } else { -90.0 }).1;
        let round = first.0 + turns * world;
        one.extend([(round, first.1), (round, pole_y), (first.0, pole_y)]);
    }
    [-world, 0.0, world].iter().map(|s| one.iter().map(|&(x, y)| (x + s, y)).collect()).collect()
}

/// The cone of a camera's view (`cone`) on the map, across the edge of the map where it crosses it.
pub fn draw_view_cone(c: &mut Canvas, view: &Geom, lon: f64, lat: f64, bearing: f64, fov: f64, reach_m: f64) {
    for copy in across_edge(view, &cone(view, lon, lat, bearing, fov, reach_m)) {
        let pts: Vec<(f64, f64)> = copy.iter().map(|p| (p.0 + MAP.x as f64, p.1 + MAP.y as f64)).collect();
        draw_cone(c, &pts);
    }
}

/// The ground in the picture of an orbiter on the map (`orbview::footprint`; `under` is the place below the orbiter): filled
/// faintly, its outline white where it is ground and dim where it is the limb, and the edges of the view from the place below
/// to the corners of the picture; across the edge of the map where it crosses it.
pub fn draw_footprint(c: &mut Canvas, view: &Geom, outline: &[(f64, f64, bool)], under: (f64, f64)) {
    let pts: Vec<(f64, f64)> = outline.iter().map(|p| view.to_px(p.0, p.1)).collect();
    let below = view.to_px(under.0, under.1);
    let world = 360.0 * view.cos_c * view.ppd;
    let screen = |p: (f64, f64)| (p.0 + MAP.x as f64, p.1 + MAP.y as f64);
    for copy in across_edge(view, &pts) {
        let shown: Vec<(f64, f64)> = copy.iter().map(|&p| screen(p)).collect();
        fill_poly(c, &shown, pal::WHITE, CONE_ALPHA, MAP);
        for k in 0..outline.len() {
            let (a, b) = (k, (k + 1) % outline.len());
            draw_line(c, shown[a], shown[b], if outline[a].2 && outline[b].2 { pal::WHITE } else { pal::DIM }, MAP);
        }
        // the edges of the view, from the orbiter to the corners of its picture
        if outline.len() == 4 * FOOTPRINT_PER_SIDE {
            for k in 0..4 {
                let corner = copy[k * FOOTPRINT_PER_SIDE];
                let from = if view.pole != 0.0 { below } else { (below.0 + ((corner.0 - below.0) / world).round() * world, below.1) };
                draw_line(c, screen(from), screen(corner), pal::WHITE, MAP);
            }
        }
    }
}

/// How far the cone of the rover's view reaches on a map (m): as far as the camera draws the ground, or across the whole map
/// when that is nearer, and never shorter than `CONE_MIN_PX` (a map of the whole planet still shows which way it looks).
pub fn cone_reach(view: &Geom) -> f64 {
    let mpp = view.m_per_px();
    CAMERA_RANGE_M.min((view.w as f64).hypot(view.h as f64) * mpp).max(CONE_MIN_PX * mpp)
}

/// The cone (screen pixels, `cone`): filled faintly, its edges in white, the middle of the view dashed.
fn draw_cone(c: &mut Canvas, pts: &[(f64, f64)]) {
    if pts.len() < 3 {
        return;
    }
    fill_poly(c, pts, pal::WHITE, CONE_ALPHA, MAP);
    let (apex, last) = (pts[0], pts[pts.len() - 1]);
    draw_line(c, apex, pts[1], pal::WHITE, MAP);
    draw_line(c, apex, last, pal::WHITE, MAP);
    for w in pts[1..].windows(2) {
        faint_line(c, w[0], w[1]);
    }
    let arc = &pts[1..];
    let mid = if arc.len() % 2 == 1 { arc[arc.len() / 2] } else { let (a, b) = (arc[arc.len() / 2 - 1], arc[arc.len() / 2]); ((a.0 + b.0) / 2.0, (a.1 + b.1) / 2.0) };
    dashed_line(c, apex, mid, pal::WHITE);
}

/// A dashed line over the map: 4 pixels drawn, 4 left out.
fn dashed_line(c: &mut Canvas, a: (f64, f64), b: (f64, f64), col: Color) {
    let Some((p, q)) = clip_segment(a, b, MAP) else { return };
    let len = (q.0 - p.0).hypot(q.1 - p.1);
    let n = len.ceil() as usize;
    for i in 0..n {
        if (i / 4) % 2 == 0 {
            let t = i as f64 / len.max(1.0);
            c.put((p.0 + (q.0 - p.0) * t).round() as i32, (p.1 + (q.1 - p.1) * t).round() as i32, col);
        }
    }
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
    let data = MapInput { terrain: &g.terrain, overview: g.assets.overview(), mid: g.assets.mid(), models: g.map_models() };
    match g.map.cursor {
        Some((lon, lat)) => {
            txt(c, SIDE.x + 8, y, &d.prefs.units.coord(lon, false), pal::TEXT);
            txt(c, SIDE.x + 8, y + 14, &d.prefs.units.coord(lat, true), pal::TEXT);
            let read = g.map.read_at(&data, (lon, lat));
            let exact = if read.is_some() { "" } else { "~" };
            if let Some((h, sl)) = read.or_else(|| data.overview.as_ref().map(|o| (o.elevation(lon, lat), o.slope_deg(lon, lat)))) {
                txt(c, SIDE.x + 8, y + 28, &format!("elevation {exact}{}", d.prefs.units.fmt(Q::Length, h as f64)), pal::TEXT);
                let col = if sl > 25.0 { pal::RED } else if sl > 14.0 { pal::AMBER } else { pal::GREEN };
                txt(c, SIDE.x + 8, y + 42, &format!("slope {exact}{}", d.prefs.units.fmt(Q::Slope, sl as f64)), col);
            } else {
                txt(c, SIDE.x + 8, y + 28, "reading ground...", pal::DIM);
            }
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
    let here = data.sources().slope(pose.lon, pose.lat);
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

fn profile_strip(d: &mut Draw, g: &mut Game, pose: &crate::telemetry::Pose, ov: Option<std::sync::Arc<crate::overview::Overview>>) {
    let c = &mut *d.c;
    let mut route: Vec<(f64, f64)> = vec![(pose.lon, pose.lat)];
    route.extend(g.plan.iter().copied());
    if g.plan.is_empty() {
        if let Some(cur) = g.map.cursor {
            route.push(cur);
        }
    }
    let data = MapInput { terrain: &g.terrain, overview: ov, mid: g.assets.mid(), models: g.map_models() };
    let pts = if route.len() >= 2 { g.map.route(&data, &route) } else { Some(Vec::new()) };
    panel(c, PROF, if pts.is_some() { "ROUTE PROFILE" } else { "ROUTE PROFILE (PREVIEW)" });
    let pts = pts.unwrap_or_else(|| profile_with(&route, 200, |lon, lat| Some(data.overview.as_ref()?.elevation(lon, lat))));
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
            // the middle as drawn (a map round a pole keeps the exact centre, the pole itself included), where the cross is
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
    if !view.on_planet(px, py) {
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
    fn meridians_keep_their_numbers_clear_of_each_other_at_every_latitude() {
        for lat in [0.0, 30.0, 60.0, 70.0, 74.9, -74.9] {
            for km in [0.03, 0.3, 3.0, 12.0, 100.0, 1000.0, 4000.0] {
                let view = Geom::local(20.0, lat, km, MAP.w, MAP.h);
                let step = meridian_step(&view);
                assert!(step >= grid_step(1.0 / view.ppd), "never finer than the parallels");
                let gap = step * view.cos_c * view.ppd;
                let half = MAP.w as f64 / 2.0 / (view.cos_c * view.ppd);
                let (k0, k1) = (((view.lon_c - half) / step).floor() as i64, ((view.lon_c + half) / step).ceil() as i64);
                for k in k0..=k1 {
                    let width = SMALL.width_of(&trim_deg(wrap180(k as f64 * step)), 1) as f64;
                    assert!(gap >= width + 4.0, "lat {} extent {} km: meridians {:.1} px apart, number {:.0} px wide", lat, km, gap, width);
                }
            }
        }
    }

    #[test]
    fn the_meridian_numbers_of_a_map_near_a_pole_are_all_there() {
        // 12 km across at 74 degrees: a meridian every 0.2 degrees (the parallels have 0.05), not every 0.05 with the numbers
        // lying on each other
        let view = Geom::local(20.0, 74.0, 12.0, MAP.w, MAP.h);
        assert!(meridian_step(&view) >= 3.0 * grid_step(1.0 / view.ppd), "{} {}", meridian_step(&view), grid_step(1.0 / view.ppd));
        let mut labels = Labels::new(covered(&view, false));
        plain_graticule(&mut Canvas::new(800, 600), &view, &mut labels);
        let top: Vec<_> = labels.texts.iter().filter(|t| t.1 == MAP.y + 2).collect();
        assert!(top.len() >= 3, "{:?}", labels.texts);
        for w in top.windows(2) {
            assert!(w[1].0 - w[0].0 >= SMALL.width_of(&w[0].2, 1) as i32 + 4, "{:?} {:?}", w[0], w[1]);
        }
    }

    #[test]
    fn a_number_is_moved_into_the_map_and_dropped_when_it_would_cover_another() {
        let mut labels = Labels::new(vec![Rect::new(100, 100, 50, 20)]);
        labels.put(MAP.right() - 3, 200, "135\u{b0}");
        let (x, _, t) = labels.texts[0].clone();
        assert!(x + SMALL.width_of(&t, 1) as i32 <= MAP.right(), "cut by the edge of the map");
        labels.put(x + 8, 200, "136\u{b0}");
        labels.put(110, 105, "on the scale bar");
        assert_eq!(labels.texts.len(), 1, "{:?}", labels.texts);
        labels.put(300, 300, "far away");
        assert_eq!(labels.texts.len(), 2);
    }

    #[test]
    fn the_numbers_of_a_polar_graticule_stay_on_the_map_and_apart() {
        for lat in [75.0, 80.0, 85.0, 88.0, 89.5, 89.99, 90.0, -75.0, -89.9, -90.0] {
            for km in [0.03, 1.0, 12.0, 100.0, 1000.0, 4000.0] {
                let view = Geom::polar(20.0, 20.0, lat, km, MAP.w, MAP.h);
                let mut labels = Labels::new(covered(&view, false));
                polar_graticule(&mut Canvas::new(800, 600), &view, grid_step(1.0 / view.ppd), &mut labels);
                assert!(!labels.texts.is_empty(), "lat {} extent {} km: nothing is numbered", lat, km);
                let size = |t: &(i32, i32, String)| (t.0, t.1, t.0 + SMALL.width_of(&t.2, 1) as i32, t.1 + SMALL.h as i32);
                for (i, a) in labels.texts.iter().enumerate() {
                    let (ax, ay, ar, ab) = size(a);
                    assert!(ax >= MAP.x && ay >= MAP.y && ar <= MAP.right() && ab <= MAP.bottom(), "lat {} extent {} km: {:?} is cut", lat, km, a);
                    for b in &labels.texts[i + 1..] {
                        let (bx, by, br, bb) = size(b);
                        assert!(ar <= bx || br <= ax || ab <= by || bb <= ay, "lat {} extent {} km: {:?} on {:?}", lat, km, a, b);
                    }
                }
            }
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
    fn a_segment_is_cut_to_the_map_before_any_pixel_is_drawn() {
        // the map is the pixels 10..=109 across and 20..=99 down, and the cut keeps a pixel more all round
        let r = Rect::new(10, 20, 100, 80);
        let on_line = |p: (f64, f64), a: (f64, f64), b: (f64, f64)| ((b.0 - a.0) * (p.1 - a.1) - (b.1 - a.1) * (p.0 - a.0)).abs() <= 1e-6 * (1.0 + (b.0 - a.0).abs() + (b.1 - a.1).abs());
        // wholly on the map: as it is
        assert_eq!(clip_segment((20.0, 30.0), (90.0, 70.0), r), Some(((20.0, 30.0), (90.0, 70.0))));
        // one end on the map: the other is cut where the line leaves it, wherever that end is
        for far in [5_000_060.0, 146_947.0, 1e9] {
            let (a, b) = ((60.0, 50.0), (far, 50.0));
            let (p, q) = clip_segment(a, b, r).unwrap();
            assert_eq!(p, a);
            assert!((q.0 - 110.0).abs() < 1e-6 && q.1 == 50.0, "{:?}", q);
            let (p, q) = clip_segment(b, a, r).unwrap();
            assert!((p.0 - 110.0).abs() < 1e-6 && q == a, "{:?} {:?}", p, q);
        }
        let (p, q) = clip_segment((60.0, 50.0), (-1e6, -1e6), r).unwrap();
        assert!(p == (60.0, 50.0) && q.0 >= 9.0 && q.1 >= 19.0 && (q.0 - 9.0 < 1e-6 || q.1 - 19.0 < 1e-6) && on_line(q, (60.0, 50.0), (-1e6, -1e6)), "{:?}", q);
        // both ends outside, on opposite sides: the part across the map
        for (a, b) in [((-1e6, 50.0), (1e6, 50.0)), ((60.0, -1e7), (60.0, 1e7)), ((-1e6, -1e6), (1e6, 1e6)), ((1e5, 70.0), (-1e5, 30.0))] {
            let (p, q) = clip_segment(a, b, r).unwrap();
            assert!([p, q].iter().all(|v| v.0 >= 9.0 && v.0 <= 110.0 && v.1 >= 19.0 && v.1 <= 100.0 && on_line(*v, a, b)), "{:?} to {:?} gives {:?} {:?}", a, b, p, q);
            assert!((q.0 - p.0).abs() + (q.1 - p.1).abs() > 50.0, "{:?} {:?}", p, q);
        }
        // both ends outside, no part on the map: beside it, beyond a corner, parallel to an edge, or a point
        for (a, b) in [((-100.0, 0.0), (-50.0, 300.0)), ((0.0, 20.0), (20.0, 0.0)), ((-1e6, 10.0), (1e6, 10.0)), ((200.0, -1e6), (200.0, 1e6)), ((300.0, 300.0), (300.0, 300.0)), ((120.0, 40.0), (5.0e6, 40.0))] {
            assert_eq!(clip_segment(a, b, r), None, "{:?} to {:?}", a, b);
        }
        assert_eq!(clip_segment((50.0, 50.0), (50.0, 50.0), r), Some(((50.0, 50.0), (50.0, 50.0))));
        // no number, no line; and the far-away ends of an astronomical segment do not carry the cut off the map
        for bad in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(clip_segment((bad, 5.0), (50.0, 50.0), r), None);
            assert_eq!(clip_segment((5.0, 5.0), (50.0, bad), r), None);
        }
        let (p, q) = clip_segment((-1e300, 50.0), (1e300, 50.0), r).unwrap();
        assert!([p, q].iter().all(|v| v.0 >= 9.0 && v.0 <= 110.0 && v.1 == 50.0), "{:?} {:?}", p, q);
        assert_eq!(trim_deg(137.5), "137.5\u{b0}");
        assert_eq!(trim_deg(10.0), "10\u{b0}");
        assert_eq!(trim_deg(0.0), "0\u{b0}");
    }

    #[test]
    fn the_cut_of_a_segment_is_the_part_of_it_that_is_on_the_map() {
        let r = Rect::new(10, 20, 100, 80);
        let on = |p: (f64, f64)| p.0 >= 9.0 && p.0 <= 110.0 && p.1 >= 19.0 && p.1 <= 100.0;
        let mut seed = 0x2545_F491_4F6C_DD1Du64;
        let mut rnd = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            (seed >> 11) as f64 / (1u64 << 53) as f64
        };
        let (mut across, mut missed) = (0, 0);
        for _ in 0..3000 {
            let a = (rnd() * 600.0 - 250.0, rnd() * 500.0 - 200.0);
            let b = (rnd() * 600.0 - 250.0, rnd() * 500.0 - 200.0);
            // the same found by walking along the segment in steps of at most a fifth of a pixel
            let steps = ((b.0 - a.0).hypot(b.1 - a.1) * 5.0).ceil().max(1.0) as usize;
            let at = |k: usize| (a.0 + (b.0 - a.0) * k as f64 / steps as f64, a.1 + (b.1 - a.1) * k as f64 / steps as f64);
            let (first, last) = ((0..=steps).find(|k| on(at(*k))), (0..=steps).rev().find(|k| on(at(*k))));
            let step = (b.0 - a.0).hypot(b.1 - a.1) / steps as f64;
            match (clip_segment(a, b, r), first, last) {
                (Some((p, q)), Some(f), Some(l)) => {
                    across += 1;
                    let d = |u: (f64, f64), v: (f64, f64)| (u.0 - v.0).hypot(u.1 - v.1);
                    assert!(d(p, at(f)) <= 2.0 * step + 1e-6 && d(q, at(l)) <= 2.0 * step + 1e-6, "{:?} to {:?}: cut {:?} {:?}, walked {:?} {:?}", a, b, p, q, at(f), at(l));
                }
                (None, None, _) => {}
                // a corner that the line only grazes is seen by the cut and can fall between two steps of the walk
                (Some((p, q)), None, _) => {
                    missed += 1;
                    assert!((q.0 - p.0).hypot(q.1 - p.1) <= 2.0 * step + 1e-6, "{:?} to {:?}: {:?} {:?}", a, b, p, q);
                }
                (None, Some(f), _) => panic!("{:?} to {:?} has {:?} on the map and no cut", a, b, at(f)),
                (Some(_), Some(_), None) => unreachable!(),
            }
        }
        assert!(across > 500 && missed < 20, "{} across, {} grazing", across, missed);
    }

    /// The pixels of a colour that a canvas has in a rectangle.
    fn count(c: &Canvas, col: Color, x: std::ops::Range<i32>, y: std::ops::Range<i32>) -> usize {
        y.flat_map(|y| x.clone().map(move |x| (x, y))).filter(|(x, y)| c.get(*x, *y) == col).count()
    }

    #[test]
    fn a_route_stays_on_the_map_at_every_zoom_however_far_its_end_is() {
        // the evidence of the audit: a waypoint 10 km east of the rover at 18 degrees north, the same plan at three scales
        let (lon, lat) = (10.0, 18.0);
        let wp = destination(lon, lat, 90.0, 10_000.0);
        let (cx, cy) = (MAP.x + MAP.w / 2, MAP.y + MAP.h / 2);
        for km in [12.0, 0.12, 0.03] {
            let view = Geom::for_extent(km, lon, lat, MAP.w, MAP.h);
            let to_screen = |lo: f64, la: f64| {
                let (x, y) = view.to_px(lo, la);
                (x + MAP.x as f64, y + MAP.y as f64)
            };
            let half_world = 180.0 * view.cos_c * view.ppd;
            let (a, b) = (to_screen(lon, lat), to_screen(wp.0, wp.1));
            assert!(km > 1.0 || b.0 > 3e4, "at {} km the far end is {} pixels away", km, b.0);
            assert!(km != 0.03 || b.0 > 1e5, "at 30 m the far end is {} pixels away, beyond what the old guard allowed", b.0);
            let mut c = Canvas::new(W, H);
            c.set_clip(MAP.x, MAP.y, MAP.w, MAP.h);
            // the plan is drawn as two lines side by side, a sent route and the track as one
            draw_seg(&mut c, a, b, pal::AMBER, MAP, half_world);
            draw_seg(&mut c, (a.0 + 1.0, a.1), (b.0 + 1.0, b.1), pal::AMBER, MAP, half_world);
            // it runs east from the middle of the map to the edge of it, or to the waypoint when that is on the map
            let seen = count(&c, pal::AMBER, cx + 10..MAP.right(), cy - 2..cy + 3);
            let want = (b.0.min(MAP.right() as f64) - (cx + 10) as f64).max(0.0) as usize;
            assert!(want > 250 && seen + 4 >= want && seen <= want + 8, "{} km: {} route pixels to the right of the rover, {} expected", km, seen, want);
            // nothing outside the map is touched
            assert_eq!(c.px.iter().filter(|p| **p == pal::AMBER).count(), count(&c, pal::AMBER, MAP.x..MAP.right(), MAP.y..MAP.bottom()), "{} km", km);
            // a track or a sent route that runs the other way, or from far outside to far outside (across the map, or beside it)
            let s = 0.45 * half_world;
            for (from, to, col, across) in
                [(b, a, pal::CYAN, true), ((a.0 - s, a.1), (a.0 + s, a.1), pal::MAGENTA, true), ((a.0 - s, a.1 + 0.6 * s), (a.0 + s, a.1 - 0.6 * s), pal::GREEN, true), ((a.0 - s, a.1 + 5000.0), (a.0 + s, a.1 + 5000.0), pal::RED, false)]
            {
                let mut c = Canvas::new(W, H);
                c.set_clip(MAP.x, MAP.y, MAP.w, MAP.h);
                draw_seg(&mut c, from, to, col, MAP, half_world);
                let seen = count(&c, col, MAP.x..MAP.right(), MAP.y..MAP.bottom());
                assert!(if across { seen > 100 } else { seen == 0 }, "{} km {:?}: {}", km, col, seen);
            }
        }
        // the work is bounded by the map: the cut of any segment is no longer than the map is wide and tall
        let (p, q) = clip_segment((-1e9, -1e9), (1e9, 1e9), MAP).unwrap();
        assert!((q.0 - p.0).abs() <= MAP.w as f64 + 2.0 && (q.1 - p.1).abs() <= MAP.h as f64 + 2.0, "{:?} {:?}", p, q);
        // a segment that wraps round the antimeridian is still not drawn
        let mut c = Canvas::new(W, H);
        draw_seg(&mut c, (MAP.x as f64 + 10.0, MAP.y as f64 + 50.0), (MAP.x as f64 + 500.0, MAP.y as f64 + 50.0), pal::AMBER, MAP, 300.0);
        assert_eq!(count(&c, pal::AMBER, 0..W as i32, 0..H as i32), 0);
    }

    #[test]
    fn rays_and_circles_of_a_polar_graticule_are_cut_to_the_map() {
        let r = Rect::new(0, 0, 100, 80);
        // a ray from the middle of the map goes out to the edge in its direction, one that points away does not meet it
        assert_eq!(ray_in_rect((50.0, 40.0), (1.0, 0.0), r), Some((0.0, 50.0)));
        assert_eq!(ray_in_rect((50.0, 40.0), (0.0, -1.0), r), Some((0.0, 40.0)));
        assert_eq!(ray_in_rect((150.0, 40.0), (1.0, 0.0), r), None);
        let (t0, t1) = ray_in_rect((150.0, 40.0), (-1.0, 0.0), r).unwrap();
        assert!((t0 - 50.0).abs() < 1e-9 && (t1 - 150.0).abs() < 1e-9, "{} {}", t0, t1);
        assert_eq!(ray_in_rect((-10.0, 200.0), (1.0, 0.0), r), None, "a ray beside the map");
        // from a point inside the map it is seen all round, from one far outside in a narrow cone towards it
        assert_eq!(cone_to_rect((50.0, 40.0), r).1, std::f64::consts::PI);
        let (base, spread) = cone_to_rect((1_000_100.0, 40.0), r);
        assert!((base - std::f64::consts::PI).abs() < 1e-3 && spread > 0.0 && spread < 1e-3, "{} {}", base, spread);
    }

    /// The angle at the corner `p` of a triangle with the other corners `a` and `b` (degrees).
    fn corner(p: (f64, f64), a: (f64, f64), b: (f64, f64)) -> f64 {
        let (u, v) = ((a.0 - p.0, a.1 - p.1), (b.0 - p.0, b.1 - p.1));
        ((u.0 * v.0 + u.1 * v.1) / (u.0.hypot(u.1) * v.0.hypot(v.1))).clamp(-1.0, 1.0).acos() / DEG
    }

    /// The true bearing of a direction on a north-up screen (right, down), degrees.
    fn screen_bearing(d: (f64, f64)) -> f64 {
        wrap360(d.0.atan2(-d.1) / DEG)
    }

    #[test]
    fn the_marker_of_a_vehicle_has_one_sharp_corner_and_it_points_where_the_vehicle_heads() {
        let at = (MAP.x as f64 + 280.0, MAP.y as f64 + 220.0);
        for heading in [0.0, 21.0, 90.0, 137.0, 180.0, 245.0, 300.0] {
            let fwd = ((heading * DEG).sin(), -(heading * DEG).cos());
            let p = dart(at, fwd);
            let angles = [corner(p[0], p[1], p[2]), corner(p[1], p[2], p[0]), corner(p[2], p[0], p[1])];
            let sharp = (0..3).min_by(|a, b| angles[*a].total_cmp(&angles[*b])).unwrap();
            assert!(angles[sharp] < 35.0 && (0..3).filter(|k| *k != sharp).all(|k| angles[k] > 70.0), "{}: {:?}", heading, angles);
            let ahead = (p[sharp].0 - at.0, p[sharp].1 - at.1);
            assert!(wrap180(screen_bearing(ahead) - heading).abs() < 1e-6, "{}: the sharp corner is at {}", heading, screen_bearing(ahead));
            // drawn: the marker is ahead of the place (filled red, with a white rim) and not behind it, and the place is black
            let mut c = Canvas::new(W, H);
            draw_dart(&mut c, at, fwd, pal::RED);
            let px = |k: f64| c.get((at.0 + k * fwd.0).round() as i32, (at.1 + k * fwd.1).round() as i32);
            assert_eq!(px(5.0), pal::RED, "{}", heading);
            assert!([pal::RED, pal::WHITE].contains(&px(9.0)), "{}: the marker reaches far ahead", heading);
            let rim = (-16..=16).flat_map(|dx| (-16..=16).map(move |dy| (dx, dy))).filter(|(dx, dy)| c.get(at.0 as i32 + dx, at.1 as i32 + dy) == pal::WHITE).count();
            assert!(rim > 30, "{}: a white rim of {} pixels", heading, rim);
            assert_eq!(px(-10.0), Canvas::new(W, H).get(0, 0), "{}: nothing behind the base", heading);
            assert_eq!(c.get(at.0 as i32, at.1 as i32), pal::BLACK);
        }
    }

    #[test]
    fn the_cone_of_the_camera_spans_its_field_of_view_round_its_bearing_on_every_kind_of_map() {
        let mut polar = MapState::default();
        polar.extent_km = 12.0;
        let maps = [(Geom::local(137.44, -4.59, 12.0, MAP.w, MAP.h), 137.44, -4.59), (Geom::local(-20.0, 60.0, 200.0, MAP.w, MAP.h), -20.0, 60.0), (polar.geom(30.0, 86.0, MAP.w, MAP.h), 30.0, 86.0)];
        for (view, lon, lat) in maps {
            // (a cone of some tens of kilometres: a longer one bends on a map of longitudes and latitudes far from the equator)
            let reach = cone_reach(&view).min(80_000.0);
            for (bearing, fov) in [(60.0, 40.0), (350.0, 90.0), (180.0, 0.01), (0.0, 180.0), (270.0, 120.0)] {
                let pts = cone(&view, lon, lat, bearing, fov, reach);
                assert_eq!(pts[0], view.to_px(lon, lat), "the cone starts at the camera");
                assert!(pts.len() >= 3 && pts.len() <= (fov / 3.0).ceil() as usize + 3, "{} points for {} degrees", pts.len(), fov);
                for (edge, want) in [(pts[1], bearing - fov / 2.0), (pts[pts.len() - 1], bearing + fov / 2.0)] {
                    let got = { let d = (edge.0 - pts[0].0, edge.1 - pts[0].1); let n = d.0.hypot(d.1); (d.0 / n, d.1 / n) };
                    let expect = view.bearing_dir(lon, lat, want);
                    let off = (got.0 * expect.0 + got.1 * expect.1).clamp(-1.0, 1.0).acos() / DEG;
                    // the edge is a great circle: far from the equator it bends a little on a map of longitudes and latitudes
                    assert!(off < 2.0, "{:?} bearing {} fov {}: an edge is {} degrees off", view.pole, bearing, fov, off);
                    let px = (edge.0 - pts[0].0).hypot(edge.1 - pts[0].1);
                    assert!((px * view.m_per_px() / reach - 1.0).abs() < 0.03, "the edge is {} px long for {} m", px, reach);
                }
            }
        }
        // as far as the camera draws the ground, or across the whole map when that is nearer; never shorter than 40 pixels
        let near = Geom::local(0.0, 0.0, 12.0, MAP.w, MAP.h);
        assert!((cone_reach(&near) - (MAP.w as f64).hypot(MAP.h as f64) * near.m_per_px()).abs() < 1.0);
        assert_eq!(cone_reach(&Geom::local(0.0, 0.0, 500.0, MAP.w, MAP.h)), CAMERA_RANGE_M);
        let planet = Geom::global(MAP.w, MAP.h);
        assert!((cone_reach(&planet) / planet.m_per_px() - CONE_MIN_PX).abs() < 1e-6);
    }

    #[test]
    fn translucent_map_polygons_match_individual_pixels_at_every_scale() {
        let clip = Rect::new(4, 3, 92, 63);
        for w in [400, 512, 640, 800, 1024, 1600, 2048] {
            let canvas = || {
                let mut c = Canvas::new(105, 80);
                c.set_scale(w as f32 / W as f32);
                c.set_clip(8, 2, 92, 62);
                for (i, p) in c.px.iter_mut().enumerate() { *p = rgb(i as u8, (i >> 2) as u8, (i * 43) as u8); }
                c
            };
            let (mut got, mut want) = (canvas(), canvas());
            for (colour, alpha) in [(pal::WHITE, CONE_ALPHA), (pal::CYAN, 0.63)] {
                fill_poly(&mut got, &[(-1.0, -2.0), (111.0, -2.0), (111.0, 92.0), (-1.0, 92.0)], colour, alpha, clip);
                for y in clip.y..clip.bottom() {
                    for x in clip.x..clip.right() { want.blend(x, y, colour, alpha); }
                }
                assert!(got.px == want.px, "width {w}, alpha {alpha}");
            }
        }
    }

    #[test]
    fn a_polygon_is_filled_inside_its_edges_only_and_within_the_clip() {
        let mut c = Canvas::new(W, H);
        let clip = Rect::new(10, 10, 100, 100);
        fill_poly(&mut c, &[(0.0, 0.0), (60.0, 0.0), (60.0, 60.0), (0.0, 60.0)], pal::RED, 1.0, clip);
        assert_eq!(count(&c, pal::RED, 0..W as i32, 0..H as i32), 50 * 50, "only the part inside the clip");
        let mut c = Canvas::new(W, H);
        // a triangle: half of its square
        fill_poly(&mut c, &[(20.0, 20.0), (80.0, 20.0), (20.0, 80.0)], pal::RED, 1.0, clip);
        let n = count(&c, pal::RED, 0..W as i32, 0..H as i32) as f64;
        assert!((n / 1800.0 - 1.0).abs() < 0.05, "{}", n);
        // nothing for a degenerate or broken polygon
        let mut c = Canvas::new(W, H);
        fill_poly(&mut c, &[(20.0, 20.0), (80.0, 20.0)], pal::RED, 1.0, clip);
        fill_poly(&mut c, &[(20.0, 20.0), (f64::NAN, 20.0), (20.0, 80.0)], pal::RED, 1.0, clip);
        assert_eq!(count(&c, pal::RED, 0..W as i32, 0..H as i32), 0);
    }

    /// A black map with what `draw` draws over it.
    fn on_black(draw: impl FnOnce(&mut Canvas)) -> Canvas {
        let mut c = Canvas::new(W, H);
        c.fill_rect(MAP.x, MAP.y, MAP.w, MAP.h, pal::BLACK);
        draw(&mut c);
        c
    }

    fn drawn(c: &Canvas) -> usize {
        (MAP.y..MAP.bottom()).flat_map(|y| (MAP.x..MAP.right()).map(move |x| (x, y))).filter(|&(x, y)| c.get(x, y) != pal::BLACK).count()
    }

    fn shaded_at(c: &Canvas, view: &Geom, lon: f64, lat: f64) -> bool {
        let (x, y) = view.to_px(lon, lat);
        c.get(x as i32 + MAP.x, y as i32 + MAP.y) != pal::BLACK
    }

    #[test]
    fn the_cone_of_a_camera_is_drawn_where_it_lies_across_the_edge_of_the_map_either_way() {
        // a map of the whole planet: east from 0, east from 179 E and west from 179 W cover as much of it; the two across the
        // edge shade the ground ahead, on the other side of the map, and not the middle of the map
        let planet = Geom::global(MAP.w, MAP.h);
        let reach = cone_reach(&planet);
        let shot = |view: &Geom, lon: f64, bearing: f64| on_black(|c| draw_view_cone(c, view, lon, 0.0, bearing, 70.0, reach));
        let base = drawn(&shot(&planet, 0.0, 90.0));
        for (lon, bearing) in [(179.0, 90.0), (-179.0, 270.0)] {
            let c = shot(&planet, lon, bearing);
            let ahead = destination(lon, 0.0, bearing, reach / 2.0);
            assert!(ahead.0.signum() != lon.signum(), "the ground ahead is across the edge");
            assert!(shaded_at(&c, &planet, ahead.0, ahead.1) && shaded_at(&c, &planet, lon, 0.0), "{} {}: the camera and the ground ahead", lon, bearing);
            assert!(!shaded_at(&c, &planet, 0.0, 0.0) && !shaded_at(&c, &planet, wrap180(lon + 90.0), 0.0), "{} {}: nothing far away", lon, bearing);
            let n = drawn(&c);
            assert!((n as f64 / base as f64 - 1.0).abs() < 0.1, "{} {}: {} pixels for {}", lon, bearing, n, base);
        }
        // a map round a place on the edge: the cone across it is the cone round the prime meridian
        let (edge, zero) = (Geom::local(180.0, 0.0, 400.0, MAP.w, MAP.h), Geom::local(0.0, 0.0, 400.0, MAP.w, MAP.h));
        let reach = cone_reach(&edge);
        let a = on_black(|c| draw_view_cone(c, &edge, 179.9, 0.0, 90.0, 70.0, reach));
        let b = on_black(|c| draw_view_cone(c, &zero, -0.1, 0.0, 90.0, 70.0, reach));
        let ahead = destination(179.9, 0.0, 90.0, reach / 2.0);
        assert!(ahead.0 < 0.0 && shaded_at(&a, &edge, ahead.0, ahead.1));
        assert!((drawn(&a) as f64 / drawn(&b) as f64 - 1.0).abs() < 0.02, "{} and {}", drawn(&a), drawn(&b));
        // a polygon that goes round a pole is closed along the top of the map
        let ring: Vec<(f64, f64)> = (0..36).map(|k| planet.to_px(-180.0 + 10.0 * k as f64 + 5.0, 70.0)).collect();
        let c = on_black(|c| for copy in across_edge(&planet, &ring) { fill_poly(c, &copy.iter().map(|p| (p.0 + MAP.x as f64, p.1 + MAP.y as f64)).collect::<Vec<_>>(), pal::WHITE, 1.0, MAP) });
        assert!([-170.0, -60.0, 0.0, 90.0, 175.0].iter().all(|&lon| shaded_at(&c, &planet, lon, 80.0) && !shaded_at(&c, &planet, lon, 60.0)), "the cap round the north pole");
        // a map round a pole has no edge
        let polar = Geom::polar(0.0, 0.0, 88.0, 600.0, MAP.w, MAP.h);
        assert_eq!(across_edge(&polar, &ring), vec![ring.clone()]);
    }
}
