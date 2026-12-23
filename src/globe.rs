//! A body of the sky painted as the disc it is when the camera magnifies it: an ellipsoid turned as the IAU says, lit by the
//! Sun and covered with its map in the band of the camera (the Sun with its picture, Saturn with its rings). A thermal
//! camera sees the same disc as a temperature.

use crate::bodies::{Band, Body, Library, Map};
use crate::sky::{Projector, Rgb};
use crate::util::*;
use rayon::prelude::*;
use std::f64::consts::PI;

/// A body of less than this radius in pixels stays the point of light of the sky model.
pub const MIN_PX: f64 = 0.9;
/// The sunlight of the ultraviolet camera relative to the light of the model (the ground's ultraviolet albedo has the same
/// weight in `light_albedo`).
const UV_SUN: f32 = 0.5;
/// Minnaert's exponent of a body with an atmosphere whose map does not say.
const MINNAERT_K: f32 = 0.9;
/// The radii (km) of the rings of Saturn.
const RING_INNER: f64 = 74_658.0;
const RING_OUTER: f64 = 136_775.0;
/// The picture of the Sun reaches this far (in solar radii) from its middle to its edge (`tools/make_bodies.py`).
const SUN_PICTURE_REACH: f64 = 1.03;
/// The limb darkening of the Sun in the visible light and the near infrared (the picture of the ultraviolet has it already).
const SUN_LIMB: f64 = 0.6;
const RING_TINT: Rgb = [1.0, 0.91, 0.76];

/// A body as seen from the rover: where it is, how it is turned and how it is lit.
#[derive(Clone, Debug)]
pub struct Globe {
    pub body: Body,
    pub name: &'static str,
    /// Unit vector from the camera to the centre of the body (east, north, up).
    pub dir: V3,
    pub dist_km: f64,
    /// East, north, up -> the body's own axes.
    pub to_body: M3,
    /// Unit vector from the body to the Sun.
    pub sun: V3,
    /// The north pole of the body.
    pub pole: V3,
    /// The sunlight at the body (lux).
    pub lux: f64,
    /// False while the body is in the shadow of Mars.
    pub lit: bool,
}

impl Globe {
    /// The angular radius of the body (radians): that of its equator.
    pub fn angular_radius(&self) -> f64 {
        (self.body.axes_km()[0] / self.dist_km).atan()
    }

    pub fn px_radius(&self, proj: &Projector) -> f64 {
        self.angular_radius() * proj.f
    }

    /// The distance of the body from the Sun (AU), from the sunlight that falls on it (1 for the Sun itself).
    pub fn sun_au(&self) -> f64 {
        if self.lux > 0.0 {
            (crate::env::SOLAR_CONST * crate::sky::LM_PER_W / self.lux).sqrt()
        } else {
            1.0
        }
    }

    /// Whether any of the disc of the body (its rings too) can be in the picture.
    pub fn in_picture(&self, proj: &Projector) -> bool {
        let Some((cx, cy)) = proj.project(self.dir) else { return false };
        clip(proj, cx, cy, self.reach(proj)).is_some()
    }

    fn reach(&self, proj: &Projector) -> f64 {
        self.px_radius(proj) * if self.body == Body::Saturn { RING_OUTER / self.body.axes_km()[0] } else { 1.0 } + 2.0
    }
}

/// What the camera sees by: the maps, the band, and how much of the light the air lets through towards the body.
pub struct Look<'a> {
    pub lib: &'a Library,
    pub band: Band,
    pub extinction: f64,
}

fn clip(proj: &Projector, cx: f64, cy: f64, reach: f64) -> Option<(usize, usize, usize, usize)> {
    let (x0, x1) = ((cx - reach).floor().max(0.0), (cx + reach).ceil().min(proj.w as f64));
    let (y0, y1) = ((cy - reach).floor().max(0.0), (cy + reach).ceil().min(proj.h as f64));
    (x0 < x1 && y0 < y1).then_some((x0 as usize, x1 as usize, y0 as usize, y1 as usize))
}

/// How the light of the Sun comes back: Lommel-Seeliger's law for bare rock and ice (the full Moon is flat to its edge),
/// Minnaert's for a body with clouds. 1 at normal incidence and emergence for both.
fn shading(airless: bool, k: f32, mu0: f64, mu: f64) -> f64 {
    let (mu0, mu) = (mu0.clamp(0.0, 1.0), mu.clamp(0.02, 1.0));
    if airless {
        2.0 * mu0 / (mu0 + mu)
    } else {
        let k = k as f64;
        mu0.powf(k) * mu.powf(k - 1.0)
    }
}

// ---------------------------------------------------------------------------------------------
// the rings of Saturn

/// The part of the rings at a radius: its optical depth and its relative brightness.
fn ring_at(r: f64) -> Option<(f32, f32)> {
    // (outer edge km, optical depth, brightness): the C ring, the B ring, the Cassini division, the A ring with the Encke gap
    const PARTS: [(f64, f32, f32); 6] = [(91_975.0, 0.09, 0.55), (117_507.0, 1.6, 1.0), (122_050.0, 0.06, 0.7), (133_380.0, 0.5, 0.85), (133_470.0, 0.02, 0.85), (RING_OUTER, 0.55, 0.85)];
    if !(RING_INNER..RING_OUTER).contains(&r) {
        return None;
    }
    let (_, tau, bright) = *PARTS.iter().find(|p| r < p.0)?;
    Some((tau, bright))
}

struct RingHit {
    /// How far along the line of sight (towards the camera) the ring plane is crossed.
    s: f64,
    point: V3,
    tau: f32,
    bright: f32,
}

fn ring_hit(qb: V3, vb: V3) -> Option<RingHit> {
    if vb.z.abs() < 1e-9 {
        return None;
    }
    let s = -qb.z / vb.z;
    let point = qb + vb * s;
    let (tau, bright) = ring_at(point.x.hypot(point.y))?;
    Some(RingHit { s, point, tau, bright })
}

/// The sunlight that reaches a point of the ring plane (1), or not (0): the planet is in the way.
fn ring_lit(axes: [f64; 3], p: V3, sun: V3) -> f32 {
    let s = |v: V3| V3::new(v.x / axes[0], v.y / axes[1], v.z / axes[2]);
    let (p, d) = (s(p), s(sun));
    let (a, b, c) = (d.dot(d), p.dot(d), p.dot(p) - 1.0);
    if b < 0.0 && b * b - a * c > 0.0 {
        0.0
    } else {
        1.0
    }
}

/// What of the sunlight comes through the rings to a point of the planet (1 .. 0).
fn ring_shadow(x: V3, sun: V3) -> f32 {
    if sun.z.abs() < 1e-6 || x.z * sun.z >= 0.0 {
        return 1.0;
    }
    let t = -x.z / sun.z;
    match ring_at((x.x + sun.x * t).hypot(x.y + sun.y * t)) {
        Some((tau, _)) => (-tau as f64 / sun.z.abs()).exp() as f32,
        None => 1.0,
    }
}

/// The rings over what is behind them: the single scattering of a flat layer, I/F = A mu0 / (mu + mu0) (1 - exp(-tau (1/mu +
/// 1/mu0))), with A about 1.2 (a thick B ring gives 0.6); on the far side of the layer from the Sun its light comes through
/// it. `sun_light` is the light that the planet's own disc is lit by.
fn ring_over(behind: Rgb, r: &RingHit, sb: V3, vb: V3, axes: [f64; 3], sun_light: f32, tint: Rgb) -> Rgb {
    let (mu0, mu) = (sb.z.abs().max(0.02) as f32, vb.z.abs().max(0.02) as f32);
    let (tau, a) = (r.tau, 1.2 * r.bright);
    let through = (-tau / mu).exp();
    let iof = if sb.z * vb.z > 0.0 {
        a * mu0 / (mu + mu0) * (1.0 - (-tau * (1.0 / mu + 1.0 / mu0)).exp())
    } else if (mu0 - mu).abs() < 1e-4 {
        0.7 * a * tau / mu0 * (-tau / mu0).exp()
    } else {
        0.7 * a * mu0 / (mu0 - mu) * ((-tau / mu0).exp() - (-tau / mu).exp())
    };
    let l = sun_light * iof.max(0.0) * ring_lit(axes, r.point, sb);
    [behind[0] * through + l * tint[0], behind[1] * through + l * tint[1], behind[2] * through + l * tint[2]]
}

// ---------------------------------------------------------------------------------------------
// reflected light

/// Paints a body of the sky into a radiance buffer (the pixels of the disc replace what was there).
pub fn paint(g: &Globe, buf: &mut [Rgb], proj: &Projector, look: &Look) {
    if !g.lit {
        return;
    }
    let Some((cx, cy)) = proj.project(g.dir) else { return };
    let Some((x0, x1, y0, y1)) = clip(proj, cx, cy, g.reach(proj)) else { return };
    let r_px = g.px_radius(proj);
    let axes = g.body.axes_km();
    let rings = g.body == Body::Saturn;

    let m = g.to_body;
    let mt = m.transpose();
    let vb = m.mulv(-g.dir);
    let sb = m.mulv(g.sun);
    let scaled = |v: V3| V3::new(v.x / axes[0], v.y / axes[1], v.z / axes[2]);
    let vs = scaled(vb);
    let aa = vs.dot(vs);
    let map = look.lib.map(g.body, look.band);
    let mean = look.lib.mean(g.body, look.band);
    let k = look.lib.meta(g.body, look.band).and_then(|m| m.k).unwrap_or(MINNAERT_K);
    let airless = g.body.airless();
    let lod = map.as_ref().map_or(0.0, |m| Map::lod_for(m.size().0 as f64 / (TAU * r_px)));
    let sun_light = (g.lux / PI * look.extinction) as f32 * if look.band == Band::Uv { UV_SUN } else { 1.0 };
    let ring_tint = if look.band == Band::Vis { RING_TINT } else { [0.9, 0.9, 0.9] };

    buf.par_chunks_mut(proj.w).enumerate().skip(y0).take(y1 - y0).for_each(|(j, row)| {
        for (i, px) in row.iter_mut().enumerate().take(x1).skip(x0) {
            let p = proj.dir(i as f64 + 0.5, j as f64 + 0.5);
            let qb = m.mulv((p - g.dir * p.dot(g.dir)) * g.dist_km);
            let qs = scaled(qb);
            let (bb, cc) = (qs.dot(vs), qs.dot(qs) - 1.0);
            let disc = bb * bb - aa * cc;
            // how near the line of sight comes to the middle of the body, in its radii: 1 at the edge
            let d0 = (1.0 - disc / aa).max(0.0).sqrt();
            let cov = ((1.0 - d0) * r_px + 0.5).clamp(0.0, 1.0) as f32;
            let ring = if rings { ring_hit(qb, vb) } else { None };
            let mut out = *px;
            let mut planet: Option<(f64, Rgb)> = None;
            if cov > 0.0 {
                let s = (-bb + disc.max(0.0).sqrt()) / aa;
                let x = qb + vb * s;
                let n_body = V3::new(x.x / (axes[0] * axes[0]), x.y / (axes[1] * axes[1]), x.z / (axes[2] * axes[2])).unit();
                let n = mt.mulv(n_body);
                let (mu0, mu) = (n.dot(g.sun), n.dot(-g.dir));
                let mut rgb = [0.0f32; 3];
                if mu0 > 0.0 {
                    let rho = match &map {
                        Some(map) => map.lookup(n_body.y.atan2(n_body.x), n_body.z.atan2(n_body.x.hypot(n_body.y)), lod),
                        None => mean,
                    };
                    let mut l = sun_light * shading(airless, k, mu0, mu) as f32;
                    if rings {
                        l *= ring_shadow(x, sb);
                    }
                    rgb = [rho[0] * l, rho[1] * l, rho[2] * l];
                }
                planet = Some((s, rgb));
            }
            // the rings behind the planet (or with none in front of them), the planet, the rings in front of it
            if let Some(r) = &ring {
                if planet.is_none_or(|(s, _)| r.s < s) {
                    out = ring_over(out, r, sb, vb, axes, sun_light, ring_tint);
                }
            }
            if let Some((_, rgb)) = planet {
                out = [out[0] * (1.0 - cov) + rgb[0] * cov, out[1] * (1.0 - cov) + rgb[1] * cov, out[2] * (1.0 - cov) + rgb[2] * cov];
            }
            if let (Some(r), Some((s, _))) = (&ring, planet) {
                if r.s > s {
                    out = ring_over(out, r, sb, vb, axes, sun_light, ring_tint);
                }
            }
            *px = out;
        }
    });
}

/// The Sun with its picture: the disc of the Sun in the band of the camera (the same limb darkening as the plain disc
/// of the sky model), turned so that the solar north is up as it is in the picture. `l0` is the mean radiance of the
/// disc, `colour` the colour of its light.
pub fn paint_sun(g: &Globe, buf: &mut [Rgb], proj: &Projector, look: &Look, l0: f64, colour: Rgb) {
    let Some((cx, cy)) = proj.project(g.dir) else { return };
    let r_px = g.px_radius(proj);
    let Some((x0, x1, y0, y1)) = clip(proj, cx, cy, r_px + 2.0) else { return };
    let ang = g.angular_radius();
    // the picture has the solar north up and the west to the right, as the sky looks
    let up = (g.pole - g.dir * g.pole.dot(g.dir)).unit();
    let right = g.dir.cross(up);
    let map = look.lib.map(Body::Sun, look.band);
    let u = if look.band == Band::Uv { 0.0 } else { SUN_LIMB };
    let lod = map.as_ref().map_or(0.0, |m| Map::lod_for(m.size().0 as f64 / (2.0 * SUN_PICTURE_REACH * r_px).max(1.0)));
    let l0 = l0 / (1.0 - u / 3.0);
    buf.par_chunks_mut(proj.w).enumerate().skip(y0).take(y1 - y0).for_each(|(j, row)| {
        for (i, px) in row.iter_mut().enumerate().take(x1).skip(x0) {
            let p = proj.dir(i as f64 + 0.5, j as f64 + 0.5);
            let off = p - g.dir * p.dot(g.dir);
            let (x, y) = (off.dot(right) / ang, off.dot(up) / ang);
            let rho = x.hypot(y);
            let cov = ((1.0 - rho) * r_px + 0.5).clamp(0.0, 1.0);
            if cov <= 0.0 {
                continue;
            }
            let mu = (1.0 - rho.min(1.0).powi(2)).sqrt();
            let pattern = map.as_ref().map_or(1.0, |m| m.lookup_uv(0.5 + x / (2.0 * SUN_PICTURE_REACH), 0.5 - y / (2.0 * SUN_PICTURE_REACH), lod, false)[0]);
            let l = (l0 * (1.0 - u * (1.0 - mu)) * pattern as f64 * cov) as f32;
            px[0] += l * colour[0];
            px[1] += l * colour[1];
            px[2] += l * colour[2];
        }
    });
}

// ---------------------------------------------------------------------------------------------
// the thermal camera

/// The temperatures (K) of a body without maps of its own, from its distance from the Sun: (the sunlit side at its
/// warmest, the night side), or one temperature for a body with an atmosphere that spreads the heat. An estimate (the
/// equilibrium of a dark surface, the cloud tops of the planets), not a measurement.
fn estimate(body: Body, sun_au: f64) -> (f32, f32) {
    let rock = (394.0 / sun_au.sqrt()) as f32;
    match body {
        Body::Sun => (5772.0, 5772.0),
        Body::Mercury | Body::Moon => (rock, 100.0),
        Body::Phobos | Body::Deimos => (rock, 120.0),
        Body::Io | Body::Europa | Body::Ganymede | Body::Callisto => (0.85 * rock, 0.5 * 0.85 * rock),
        Body::Venus => (230.0, 230.0),
        Body::Earth => (255.0, 255.0),
        Body::Jupiter => (140.0, 140.0),
        Body::Saturn => (105.0, 105.0),
        Body::Uranus => (76.0, 76.0),
        Body::Neptune => (72.0, 72.0),
        Body::Titan => (94.0, 94.0),
        // the ices of nitrogen hold Pluto and Triton near their frost point day and night
        Body::Pluto => (45.0, 38.0),
        Body::Triton => (38.0, 38.0),
        // the bright ices of the moons of Saturn and Uranus keep them colder than dark rock at their distance
        Body::Mimas | Body::Enceladus | Body::Tethys | Body::Dione | Body::Rhea => (0.80 * rock, 0.45 * 0.80 * rock),
        Body::Ceres | Body::Vesta | Body::Charon | Body::Iapetus | Body::Phoebe | Body::Ariel | Body::Umbriel | Body::Titania | Body::Oberon | Body::Miranda => {
            (0.95 * rock, 0.45 * 0.95 * rock)
        }
    }
}

/// The temperatures (K) that the display of a thermal camera spans to show a body: its night side or its cloud tops to its
/// warmest ground. A thermal camera rescales its display to what it looks at.
pub fn thermal_range(g: &Globe) -> (f32, f32) {
    let (warm, cold) = estimate(g.body, g.sun_au());
    match g.body {
        Body::Earth => (190.0, 320.0),
        Body::Sun => (5000.0, 6100.0),
        _ if warm - cold > 20.0 => (cold * 0.85, warm * 1.05),
        _ => (warm * 0.85, warm * 1.15),
    }
}

/// Paints the temperatures of a body into a buffer of (the temperature, the one the day side would show, the one the night
/// side would show), all in K; a pixel that is no part of a body has 0. The Earth is the measured infrared of the VIIRS
/// instrument (its maps of the day and of the night); the others are estimates.
pub fn paint_thermal(g: &Globe, buf: &mut [[f32; 3]], proj: &Projector, lib: &Library) {
    let Some((cx, cy)) = proj.project(g.dir) else { return };
    let Some((x0, x1, y0, y1)) = clip(proj, cx, cy, g.px_radius(proj) + 2.0) else { return };
    let r_px = g.px_radius(proj);
    let axes = g.body.axes_km();
    let m = g.to_body;
    let mt = m.transpose();
    let vb = m.mulv(-g.dir);
    let scaled = |v: V3| V3::new(v.x / axes[0], v.y / axes[1], v.z / axes[2]);
    let vs = scaled(vb);
    let aa = vs.dot(vs);
    let (warm, cold) = estimate(g.body, g.sun_au());
    let (day_map, night_map) = if g.body == Body::Earth { (lib.map(g.body, Band::TDay), lib.map(g.body, Band::TNight)) } else { (None, None) };
    let lod = day_map.as_ref().map_or(0.0, |m| Map::lod_for(m.size().0 as f64 / (TAU * r_px)));
    buf.par_chunks_mut(proj.w).enumerate().skip(y0).take(y1 - y0).for_each(|(j, row)| {
        for (i, px) in row.iter_mut().enumerate().take(x1).skip(x0) {
            let p = proj.dir(i as f64 + 0.5, j as f64 + 0.5);
            let qs = scaled(m.mulv((p - g.dir * p.dot(g.dir)) * g.dist_km));
            let (bb, cc) = (qs.dot(vs), qs.dot(qs) - 1.0);
            let disc = bb * bb - aa * cc;
            if disc <= 0.0 {
                continue;
            }
            // the point of the surface in the units of the radii, and its normal
            let x = qs + vs * ((-bb + disc.sqrt()) / aa);
            let n_body = V3::new(x.x / axes[0], x.y / axes[1], x.z / axes[2]).unit();
            let mu0 = mt.mulv(n_body).dot(g.sun);
            // the sunlit side is the warm one, the night side the cold one; they blend across the terminator
            let lit = smoothstep(-0.08, 0.08, mu0 as f32);
            let (mut day, mut night) = (cold + (warm - cold) * (mu0.max(0.0) as f32).powf(0.25), cold);
            if g.body == Body::Earth {
                let (lon, lat) = (n_body.y.atan2(n_body.x), n_body.z.atan2(n_body.x.hypot(n_body.y)));
                if let Some(t) = &day_map {
                    day = t.lookup(lon, lat, lod)[0];
                }
                if let Some(t) = &night_map {
                    night = t.lookup(lon, lat, lod)[0];
                }
            } else if matches!(g.body, Body::Sun | Body::Venus | Body::Jupiter | Body::Saturn | Body::Uranus | Body::Neptune | Body::Titan) {
                day = warm;
                night = warm;
            }
            let t = lerp(night, day, lit);
            *px = [t, day, night];
        }
    });
}

// ---------------------------------------------------------------------------------------------
// the exposure

/// The mean radiance (cd/m^2) of the disc of a body in a band, as an exposure meter that reads the disc would take it. `sun_l0`
/// is the mean radiance of the Sun's disc.
pub fn mean_radiance(g: &Globe, look: &Look, sun_l0: f64) -> f32 {
    if g.body == Body::Sun {
        return sun_l0 as f32;
    }
    let m = look.lib.mean(g.body, look.band);
    let rho = 0.2126 * m[0] + 0.7152 * m[1] + 0.0722 * m[2];
    // the mean of the shading over the lit part of a disc is about a half
    rho * (g.lux / PI * look.extinction) as f32 * 0.5 * if look.band == Band::Uv { UV_SUN } else { 1.0 }
}

/// The body that the camera is pointed at, and how much it counts, 0 to 1. Of the lit bodies with a map and a disc of a few
/// pixels, it is the one that shows the most of itself in the middle half of the picture (the metering area). What a disc shows
/// there is sampled over the part of it that lies in that area: a sample counts when the picture sees the sky in its direction
/// (`sees(dir, x, y)`: no ground and no object in front of it) and no nearer body covers it. The weight is that of the size (0
/// for a speck of 2 pixels, 1 for a disc of ten or more) times that of the part shown, measured against what the disc could
/// show at most (all of it, or all of the area for a disc bigger than the area): a body hidden behind the ground or an object
/// counts for nothing, one that fills the picture counts in full wherever its centre is, and one that leaves the area or goes
/// behind something fades out smoothly.
pub fn subject<'a>(globes: &[&'a Globe], proj: &Projector, lib: &Library, sees: &dyn Fn(V3, f64, f64) -> bool) -> Option<(&'a Globe, f32)> {
    const N: usize = 32;
    let (hw, hh) = (proj.w as f64 * 0.25, proj.h as f64 * 0.25);
    let (ax0, ax1, ay0, ay1) = (proj.cx - hw, proj.cx + hw, proj.cy - hh, proj.cy + hh);
    let mut best: Option<(&Globe, f64, f32)> = None;
    for g in globes.iter().copied() {
        let r = g.px_radius(proj);
        if r < 2.0 || !g.lit || !lib.has(g.body) {
            continue;
        }
        let Some((x, y)) = proj.project(g.dir) else { continue };
        // a box round the disc (a little wider: a wide lens bends it), within the area; the samples decide what is in the disc
        let reach = r * 1.2 + 1.0;
        let (x0, x1, y0, y1) = ((x - reach).max(ax0), (x + reach).min(ax1), (y - reach).max(ay0), (y + reach).min(ay1));
        if x0 >= x1 || y0 >= y1 {
            continue;
        }
        let rim = g.angular_radius().cos();
        let nearer: Vec<(V3, f64)> = globes.iter().filter(|o| o.dist_km < g.dist_km).map(|o| (o.dir, o.angular_radius().cos())).collect();
        let mut shown = 0usize;
        for a in 0..N {
            for b in 0..N {
                let (sx, sy) = (x0 + (a as f64 + 0.5) / N as f64 * (x1 - x0), y0 + (b as f64 + 0.5) / N as f64 * (y1 - y0));
                let d = proj.dir(sx, sy);
                if d.dot(g.dir) >= rim && nearer.iter().all(|&(od, orim)| d.dot(od) < orim) && sees(d, sx, sy) {
                    shown += 1;
                }
            }
        }
        let area = shown as f64 / (N * N) as f64 * (x1 - x0) * (y1 - y0);
        let share = (area / (PI * r * r).min((ax1 - ax0) * (ay1 - ay0))).min(1.0);
        let weight = smoothstep(2.0, 10.0, r as f32) * smoothstep(0.0, 0.5, share as f32);
        if weight > 0.0 && best.is_none_or(|(_, ba, _)| area > ba) {
            best = Some((g, area, weight));
        }
    }
    best.map(|(g, _, w)| (g, w))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bodies::Meta;

    /// A body whose x axis (longitude 0, the equator) faces the camera, the north up in the picture and the east to the
    /// right, seen at `dir`, with the Sun at `sun`, at the distance at which its equator has a radius of `radius_px`.
    fn globe(body: Body, proj: &Projector, radius_px: f64, sun: V3) -> Globe {
        let dir = proj.fwd;
        let (x, z) = (-dir, proj.up);
        let y = z.cross(x);
        let to_body = M3([[x.x, x.y, x.z], [y.x, y.y, y.z], [z.x, z.y, z.z]]);
        let dist_km = body.axes_km()[0] / (radius_px / proj.f).tan();
        Globe { body, name: body.name(), dir, dist_km, to_body, sun: sun.unit(), pole: proj.up, lux: 1e5, lit: true }
    }

    fn meta(rmax: f32, mean: f32) -> Meta {
        Meta { file: String::new(), rmax, kmin: 0.0, kmax: 1.0, mean: [mean; 3], k: None, real: true }
    }

    /// A map of 64 x 64 texels that is white on one half and black on the other: east of the prime meridian (`by_row` false) or
    /// north of the equator (`by_row` true).
    fn halves(by_row: bool) -> Map {
        let data = (0..64 * 64)
            .map(|i| {
                let white = if by_row { i / 64 < 32 } else { i % 64 >= 32 };
                if white {
                    255
                } else {
                    0
                }
            })
            .collect();
        Map::new(64, 64, 1, data, true, 1.0, 0.0)
    }

    fn lum(c: Rgb) -> f32 {
        0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
    }

    fn view(fov_deg: f64) -> Projector {
        // looking south over the horizon at 30 degrees up, a 200 x 100 picture
        Projector::new(std::f64::consts::PI, 30f64.to_radians(), fov_deg.to_radians(), 200, 100)
    }

    #[test]
    fn a_disc_has_the_size_the_distance_gives_and_is_lit_from_the_sun() {
        let proj = view(0.02);
        let mut g = globe(Body::Venus, &proj, 30.0, proj.fwd * -1.0);
        g.sun = -proj.fwd; // the Sun behind the camera: the disc is full
        let lib = Library::from_maps(vec![(Body::Venus, Band::Vis, meta(1.0, 0.5), Map::new(2, 1, 1, vec![255, 255], true, 0.5, 0.0))]);
        let mut buf = vec![[0.0f32; 3]; 200 * 100];
        paint(&g, &mut buf, &proj, &Look { lib: &lib, band: Band::Vis, extinction: 1.0 });
        let r = g.px_radius(&proj);
        let lit: f32 = buf.iter().map(|p| lum(*p)).filter(|l| *l > 0.0).map(|_| 1.0).sum();
        // the covered pixels (partly covered ones count once) are about the area of the disc
        assert!((lit as f64 - PI * r * r).abs() < 0.12 * PI * r * r, "{} px for a radius of {:.1}", lit, r);
        let centre = buf[50 * 200 + 100];
        // Minnaert's law with k = 0.9 at normal incidence is 1: radiance = rho / pi * E
        let want = 0.5 / PI as f32 * 1e5;
        assert!((centre[0] - want).abs() < 0.02 * want, "{} vs {}", centre[0], want);
        // nothing outside the disc
        assert_eq!(buf[0], [0.0; 3]);
        assert_eq!(buf[99 * 200 + 199], [0.0; 3]);
    }

    #[test]
    fn the_map_is_turned_east_to_the_right_with_the_north_up() {
        let proj = view(0.02);
        let mut g = globe(Body::Moon, &proj, 30.0, -proj.fwd);
        g.sun = -proj.fwd;
        let lib = Library::from_maps(vec![(Body::Moon, Band::Vis, meta(1.0, 0.5), halves(false))]);
        let mut buf = vec![[0.0f32; 3]; 200 * 100];
        paint(&g, &mut buf, &proj, &Look { lib: &lib, band: Band::Vis, extinction: 1.0 });
        let r = g.px_radius(&proj);
        assert!(r > 20.0, "{}", r);
        let (west, east) = (lum(buf[50 * 200 + 100 - (r * 0.5) as usize]), lum(buf[50 * 200 + 100 + (r * 0.5) as usize]));
        assert!(east > 20.0 * west.max(1e-6), "east {} west {}", east, west);
        // and the pole: the map's top rows are the north, so an upper half that is white shows white at the top of the disc
        let lib = Library::from_maps(vec![(Body::Moon, Band::Vis, meta(1.0, 0.5), halves(true))]);
        let mut buf = vec![[0.0f32; 3]; 200 * 100];
        paint(&g, &mut buf, &proj, &Look { lib: &lib, band: Band::Vis, extinction: 1.0 });
        let (north, south) = (lum(buf[(50 - (r * 0.5) as usize) * 200 + 100]), lum(buf[(50 + (r * 0.5) as usize) * 200 + 100]));
        assert!(north > 20.0 * south.max(1e-6), "north {} south {}", north, south);
    }

    #[test]
    fn each_band_paints_its_own_map_and_the_ultraviolet_is_weaker() {
        let proj = view(0.02);
        let mut g = globe(Body::Moon, &proj, 30.0, -proj.fwd);
        g.sun = -proj.fwd;
        let lib = Library::from_maps(vec![
            (Body::Moon, Band::Vis, meta(1.0, 0.4), Map::new(2, 1, 1, vec![255, 255], true, 0.4, 0.0)),
            (Body::Moon, Band::Nir, meta(1.0, 0.8), Map::new(2, 1, 1, vec![255, 255], true, 0.8, 0.0)),
            (Body::Moon, Band::Uv, meta(1.0, 0.4), Map::new(2, 1, 1, vec![255, 255], true, 0.4, 0.0)),
        ]);
        let centre = |band| {
            let mut buf = vec![[0.0f32; 3]; 200 * 100];
            paint(&g, &mut buf, &proj, &Look { lib: &lib, band, extinction: 1.0 });
            buf[50 * 200 + 100][0]
        };
        let (vis, nir, uv) = (centre(Band::Vis), centre(Band::Nir), centre(Band::Uv));
        assert!((nir / vis - 2.0).abs() < 1e-3, "{} {}", nir, vis);
        assert!((uv / vis - UV_SUN).abs() < 1e-3, "{} {}", uv, vis);
    }

    #[test]
    fn rock_is_flat_to_its_edge_at_full_phase_and_a_cloudy_body_is_dark_there() {
        let proj = view(0.02);
        let sun_behind = -proj.fwd;
        let lib = Library::from_maps(vec![
            (Body::Moon, Band::Vis, meta(1.0, 0.5), Map::new(2, 1, 1, vec![255, 255], true, 0.5, 0.0)),
            (Body::Venus, Band::Vis, meta(1.0, 0.5), Map::new(2, 1, 1, vec![255, 255], true, 0.5, 0.0)),
        ]);
        for (body, flat) in [(Body::Moon, true), (Body::Venus, false)] {
            let mut g = globe(body, &proj, 30.0, sun_behind);
            g.sun = sun_behind;
            let mut buf = vec![[0.0f32; 3]; 200 * 100];
            paint(&g, &mut buf, &proj, &Look { lib: &lib, band: Band::Vis, extinction: 1.0 });
            let r = g.px_radius(&proj);
            let near_edge = lum(buf[50 * 200 + 100 + (r * 0.97) as usize]);
            let centre = lum(buf[50 * 200 + 100]);
            if flat {
                assert!(near_edge > 0.55 * centre, "{} {}", near_edge, centre);
            } else {
                assert!(near_edge < 0.4 * centre, "{} {}", near_edge, centre);
            }
        }
    }

    #[test]
    fn a_half_lit_body_has_its_dark_side_dark_and_the_terminator_is_straight() {
        let proj = view(0.02);
        // the Sun to the right of the camera: the right half of the disc is lit
        let right = proj.right;
        let g = globe(Body::Moon, &proj, 30.0, right);
        let lib = Library::from_maps(vec![(Body::Moon, Band::Vis, meta(1.0, 0.5), Map::new(2, 1, 1, vec![255, 255], true, 0.5, 0.0))]);
        let mut buf = vec![[0.0f32; 3]; 200 * 100];
        paint(&g, &mut buf, &proj, &Look { lib: &lib, band: Band::Vis, extinction: 1.0 });
        let r = g.px_radius(&proj);
        let d = (r * 0.5) as usize;
        let (left, rightside) = (lum(buf[50 * 200 + 100 - d]), lum(buf[50 * 200 + 100 + d]));
        assert!(left < 1.0 && rightside > 1000.0, "{} {}", left, rightside);
        // the same column above and below the middle: the terminator is the vertical line through the middle
        let (up, down) = (lum(buf[(50 - d) * 200 + 100 + 3]), lum(buf[(50 + d) * 200 + 100 + 3]));
        assert!(up > 100.0 && down > 100.0, "{} {}", up, down);
    }

    #[test]
    fn the_rings_of_saturn_reach_beyond_the_planet_have_their_division_and_pass_in_front_of_it() {
        let proj = view(0.02);
        let mut g = globe(Body::Saturn, &proj, 24.0, -proj.fwd);
        // the north pole leans 27 degrees towards the camera: the rings are seen from above, their near edge below the middle
        let (s, c) = 27f64.to_radians().sin_cos();
        let (x, y, z) = (-proj.fwd * c - proj.up * s, proj.right, proj.up * c - proj.fwd * s);
        g.to_body = M3([[x.x, x.y, x.z], [y.x, y.y, y.z], [z.x, z.y, z.z]]);
        g.pole = z;
        let lib = Library::from_maps(vec![(Body::Saturn, Band::Vis, meta(1.0, 0.5), Map::new(2, 1, 1, vec![255, 255], true, 0.5, 0.0))]);
        let mut buf = vec![[0.0f32; 3]; 200 * 100];
        paint(&g, &mut buf, &proj, &Look { lib: &lib, band: Band::Vis, extinction: 1.0 });
        let r = g.px_radius(&proj);
        assert!(r > 20.0 && r * 2.27 < 98.0, "{}", r);
        let at = |radii: f64, below: f64| lum(buf[(50.0 + below * r) as usize * 200 + (100.0 + radii * r) as usize]);
        let centre = at(0.0, 0.0);
        // beyond the planet, in the plane of the picture: the thick B ring (1.74 radii) is bright, the Cassini division
        // (1.98) is dark, and past the outer edge (2.27) there is nothing
        let (b_ring, division, outside) = (at(1.74, 0.0), at(1.98, 0.0), at(2.45, 0.0));
        assert!(b_ring > 0.5 * centre, "B ring {} against the planet {}", b_ring, centre);
        assert!(division < 0.4 * b_ring, "division {} against B ring {}", division, b_ring);
        assert_eq!(outside, 0.0, "beyond the rings");
        // the near part of the rings crosses the planet's disc (1.7 radii out, 0.77 radii below the middle) and is brighter
        // than the planet is at the mirror point above the middle, where the planet hides the far part of them
        let (front, hidden) = (at(0.0, 0.77), at(0.0, -0.77));
        assert!(front > 1.3 * hidden, "the ring in front {} against the planet {}", front, hidden);
    }

    #[test]
    fn the_sun_shows_the_pattern_of_its_picture_with_the_limb_darker_the_light_kept_and_the_north_where_its_pole_is() {
        let proj = view(1.0);
        let mut g = globe(Body::Sun, &proj, 40.0, -proj.fwd);
        g.lux = 0.0;
        // a picture of 64 x 64 pixels whose left half is bright (twice the mean) and whose right half is black
        let data = (0..64 * 64).map(|i| if i % 64 < 32 { 255 } else { 0 }).collect();
        let pattern = Map::new(64, 64, 1, data, true, 2.0, 0.0);
        let lib = Library::from_maps(vec![(Body::Sun, Band::Vis, meta(2.0, 1.0), pattern)]);
        let mut buf = vec![[0.0f32; 3]; 200 * 100];
        paint_sun(&g, &mut buf, &proj, &Look { lib: &lib, band: Band::Vis, extinction: 1.0 }, 1000.0, [1.0, 1.0, 1.0]);
        let r = g.px_radius(&proj);
        assert!(r > 30.0, "{}", r);
        let (left, right) = (buf[50 * 200 + 100 - (r * 0.5) as usize][0], buf[50 * 200 + 100 + (r * 0.5) as usize][0]);
        assert!(left > 50.0 * right.max(1e-3), "{} {}", left, right);
        // the limb is darker than the middle of the bright half
        let edge = buf[50 * 200 + 100 - (r * 0.98) as usize][0];
        assert!(edge < left, "the limb is darker: {} {}", edge, left);
        // the pattern has the mean of the disc (1), so the light of the whole disc is the light that was asked for
        let total: f64 = buf.iter().map(|p| p[0] as f64).sum();
        let want = 1000.0 * PI * r * r;
        assert!((total / want - 1.0).abs() < 0.05, "{} against {}", total, want);
        // outside the disc there is nothing
        assert_eq!(buf[0], [0.0; 3]);
        // the solar north is where the pole of the Sun is in the sky: turned to the right, a picture whose upper half is
        // bright (the north) is bright on the right
        g.pole = proj.right;
        let rows = (0..64 * 64).map(|i| if i / 64 < 32 { 255 } else { 0 }).collect();
        let lib = Library::from_maps(vec![(Body::Sun, Band::Vis, meta(2.0, 1.0), Map::new(64, 64, 1, rows, true, 2.0, 0.0))]);
        let mut buf = vec![[0.0f32; 3]; 200 * 100];
        paint_sun(&g, &mut buf, &proj, &Look { lib: &lib, band: Band::Vis, extinction: 1.0 }, 1000.0, [1.0, 1.0, 1.0]);
        let (left, right) = (buf[50 * 200 + 100 - (r * 0.5) as usize][0], buf[50 * 200 + 100 + (r * 0.5) as usize][0]);
        assert!(right > 50.0 * left.max(1e-3), "{} {}", left, right);
    }

    #[test]
    fn the_thermal_camera_sees_the_measured_earth_and_the_estimated_rest() {
        let proj = view(0.02);
        let mut g = globe(Body::Earth, &proj, 30.0, -proj.fwd);
        g.lux = 1.27e5;
        let day = Map::new(2, 1, 1, vec![255, 255], false, 150.0, 180.0);
        let night = Map::new(2, 1, 1, vec![0, 0], false, 150.0, 180.0);
        let lib = Library::from_maps(vec![(Body::Earth, Band::TDay, meta(1.0, 300.0), day), (Body::Earth, Band::TNight, meta(1.0, 200.0), night)]);
        let mut buf = vec![[0.0f32; 3]; 200 * 100];
        paint_thermal(&g, &mut buf, &proj, &lib);
        let c = buf[50 * 200 + 100];
        assert!((c[0] - 330.0).abs() < 1.0 && (c[1] - 330.0).abs() < 1.0 && (c[2] - 180.0).abs() < 1.0, "{:?}", c);
        assert_eq!(buf[0], [0.0; 3]);
        // the Moon is an estimate: about 390 K under the Sun at one astronomical unit
        let mut moon = globe(Body::Moon, &proj, 30.0, -proj.fwd);
        moon.lux = 1.27e5;
        let mut buf = vec![[0.0f32; 3]; 200 * 100];
        paint_thermal(&moon, &mut buf, &proj, &lib);
        let t = buf[50 * 200 + 100][0];
        assert!((370.0..410.0).contains(&t), "{}", t);
    }

    #[test]
    fn the_exposure_follows_the_body_in_the_middle_and_only_a_resolved_one() {
        let proj = view(0.02);
        let lib = Library::from_maps(vec![(Body::Earth, Band::Vis, meta(1.0, 0.35), Map::new(2, 1, 1, vec![255, 255], true, 0.35, 0.0))]);
        let mut earth = globe(Body::Earth, &proj, 30.0, -proj.fwd);
        earth.lux = 5.6e4;
        let globes = [&earth];
        let all = |_: V3, _: f64, _: f64| true;
        let (g, w) = subject(&globes, &proj, &lib, &all).expect("Earth is the subject");
        assert_eq!(g.name, "Earth");
        assert!(w > 0.9, "{}", w);
        // the same body far away is a speck: no subject
        let mut far = earth.clone();
        far.dist_km = 1.0e10;
        assert!(subject(&[&far], &proj, &lib, &all).is_none());
        // a body that leaves the middle of the picture counts less and less: the camera turned 0.008 degrees away leaves a rim
        // of it in the metering area (it moves 69 pixels), at 0.01 degrees none
        let side = Projector::new(PI + 0.008 * DEG, 30f64.to_radians(), 0.02f64.to_radians(), 200, 100);
        let rim = subject(&globes, &side, &lib, &all).map_or(0.0, |(_, w)| w);
        assert!(rim > 0.0 && rim < 0.5, "{}", rim);
        let away = Projector::new(PI + 0.01 * DEG, 30f64.to_radians(), 0.02f64.to_radians(), 200, 100);
        assert!(subject(&globes, &away, &lib, &all).is_none());
        let look = Look { lib: &lib, band: Band::Vis, extinction: 1.0 };
        let l = mean_radiance(&earth, &look, 1e9);
        assert!((l - 0.35 * 5.6e4 / PI as f32 * 0.5).abs() < 1.0, "{}", l);
    }

    #[test]
    fn a_disc_bigger_than_the_picture_is_metered_wherever_its_centre_is_and_what_hides_it_takes_its_weight_away_smoothly() {
        let lib = Library::from_maps(vec![
            (Body::Moon, Band::Vis, meta(1.0, 0.12), Map::new(2, 1, 1, vec![30, 30], true, 0.12, 0.0)),
            (Body::Phobos, Band::Vis, meta(1.0, 0.07), Map::new(2, 1, 1, vec![18, 18], true, 0.07, 0.0)),
        ]);
        let all = |_: V3, _: f64, _: f64| true;
        // a disc of 2000 pixels in radius in a picture of 200 x 100: the camera turns from its centre to beyond its limb, 2
        // pixels at a time (a turn of the yaw moves the picture by its cosine of the elevation of 30 degrees)
        let proj = view(0.02);
        let moon = globe(Body::Moon, &proj, 2000.0, -proj.fwd);
        let mut last = 1.0f32;
        for k in 0..=1120 {
            let px = 2.0 * k as f64;
            let turned = Projector::new(PI + px / (proj.f * 30f64.to_radians().cos()), 30f64.to_radians(), 0.02f64.to_radians(), 200, 100);
            let w = subject(&[&moon], &turned, &lib, &all).map_or(0.0, |(_, w)| w);
            if px <= 1900.0 {
                // its surface fills the middle of the picture: it is the subject in full, wherever its centre is
                assert!(w > 0.999, "{} pixels off its centre: weight {}", px, w);
            }
            if px >= 2120.0 {
                assert_eq!(w, 0.0, "{} pixels off its centre the disc has left the middle of the picture", px);
            }
            assert!((w - last).abs() < 0.15, "{} pixels off its centre the weight jumps from {} to {}", px, last, w);
            last = w;
        }
        // what hides a part of the disc takes away its share, and the weight follows the part that shows: an edge that uncovers
        // it from the left lets it count more and more, without a jump
        let centre = proj.cx;
        let mut last = 0.0f32;
        for k in 0..=50 {
            let edge = centre - 50.0 + 2.0 * k as f64;
            let w = subject(&[&moon], &proj, &lib, &|_, x, _| x < edge).map_or(0.0, |(_, w)| w);
            assert!(w >= last - 1e-6 && w - last < 0.15, "a hiding edge at x {}: weight {} after {}", edge, w, last);
            last = w;
        }
        assert!(last > 0.999, "{}", last);
        let half = subject(&[&moon], &proj, &lib, &|_, x, _| x < centre).map_or(0.0, |(_, w)| w);
        let sliver = subject(&[&moon], &proj, &lib, &|_, x, _| x > centre + 45.0).map_or(0.0, |(_, w)| w);
        assert!(half > 0.95 && sliver > 0.0 && sliver < 0.1, "half shown {}, a sliver {}", half, sliver);
        assert!(subject(&[&moon], &proj, &lib, &|_, _, _| false).is_none(), "a disc that is hidden all over is no subject");
        // a nearer body in front of it: what shows is the nearer one
        let phobos = globe(Body::Phobos, &proj, 400.0, -proj.fwd);
        let (g, w) = subject(&[&moon, &phobos], &proj, &lib, &all).expect("a subject");
        assert!(g.body == Body::Phobos && w > 0.999, "{:?} {}", g.body, w);
    }
}
