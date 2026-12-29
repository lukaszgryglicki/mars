//! A body of the sky painted as the disc it is when the camera magnifies it: an ellipsoid turned as the IAU says, lit by the
//! Sun and covered with its map in the band of the camera (the Sun with its picture, Saturn with its rings). A thermal
//! camera sees the same disc as a temperature.

use crate::bodies::{Band, Body, Library, Map};
use crate::chaos::Chaos;
use crate::sky::{Projector, Rgb};
use crate::util::*;
use rayon::prelude::*;
use std::f64::consts::{FRAC_PI_2, PI};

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
pub(crate) const SUN_PICTURE_REACH: f64 = 1.03;
/// The limb darkening of the Sun in the visible light and the near infrared (the picture of the ultraviolet has it already).
const SUN_LIMB: f64 = 0.6;
/// The limb darkening of the Sun in the thermal infrared (8 to 14 micrometres), far weaker than in the visible light.
const SUN_LIMB_IR: f64 = 0.12;
/// The granules of the photosphere: cells of rising gas about 1300 km across (in solar radii), bright in the middle and
/// parted by dark lanes. The pictures of the Sun (350 km a pixel) do not resolve them; a camera that does sees them painted.
const GRANULE_R: f64 = 1300.0 / 695_700.0;
/// The contrast of the granulation in the visible light where it is resolved (about 0.13 rms at the disc centre).
const GRANULE_CONTRAST: f64 = 0.5;
/// How much warmer than the mean a giant planet is in the thermal infrared per unit of its visible map darker than the mean
/// (the belts some 5 K warmer than the zones of Jupiter at 10 micrometres).
const BELT_WARMTH: f32 = 0.15;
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
        (self.lit || matches!(self.body, Body::Phobos | Body::Deimos)) && self.bounds(proj, true).is_some()
    }

    fn bounds(&self, proj: &Projector, rings: bool) -> Option<(usize, usize, usize, usize)> {
        let radius = if rings && self.body == Body::Saturn { RING_OUTER } else { self.body.axes_km()[0] };
        crate::render::disc_box(proj, self.dir, radius / self.dist_km)
    }
}

/// What the camera sees by: the maps, the band, and how much of the light the air lets through towards the body.
pub struct Look<'a> {
    pub lib: &'a Library,
    pub band: Band,
    pub extinction: f64,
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
    let Some((x0, x1, y0, y1)) = g.bounds(proj, true) else { return };
    let r_px = g.px_radius(proj) / proj.detail.body.scale;
    let axes = g.body.axes_km();
    let rings = g.body == Body::Saturn;

    let m = g.to_body;
    let mt = m.transpose();
    let vb = m.mulv(-g.dir);
    let sb = m.mulv(g.sun);
    let scaled = |v: V3| V3::new(v.x / axes[0], v.y / axes[1], v.z / axes[2]);
    let vs = scaled(vb);
    let aa = vs.dot(vs);
    let map = if g.lit { look.lib.surface(g.body, look.band, TAU * r_px) } else { None };
    let mean = look.lib.mean(g.body, look.band);
    let k = look.lib.meta(g.body, look.band).and_then(|m| m.k).unwrap_or(MINNAERT_K);
    let airless = g.body.airless();
    let fine = Fine::new(g.body, look.lib.chaos(), r_px);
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
            let cov = ((1.0 - d0) * g.px_radius(proj) + 0.5).clamp(0.0, 1.0) as f32;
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
                if g.lit && mu0 > 0.0 {
                    let rho = match &map {
                        Some(map) => {
                            let (rho, texel) = map.sample(n_body.y.atan2(n_body.x), n_body.z.atan2(n_body.x.hypot(n_body.y)));
                            let f = 1.0 + fine.amplitude(rho) * fine.at(n_body, texel, mu, 0.5).0;
                            rho.map(|c| c * f.max(0.0))
                        }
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

/// Marks the pixels of `near` (one for each pixel of the picture) that the disc of a body covers, its ellipsoid as the
/// active views draw it (more than half of the pixel in `paint`; its rings are left out), with its distance (m), where
/// nothing nearer is marked.
pub fn mark_disc(g: &Globe, near: &mut [f32], proj: &Projector) {
    let Some((x0, x1, y0, y1)) = g.bounds(proj, false) else { return };
    let axes = g.body.axes_km();
    let m = g.to_body;
    let scaled = |v: V3| V3::new(v.x / axes[0], v.y / axes[1], v.z / axes[2]);
    let vs = scaled(m.mulv(-g.dir));
    let aa = vs.dot(vs);
    let dist = (g.dist_km * 1000.0) as f32;
    for j in y0..y1 {
        for i in x0..x1 {
            let p = proj.dir(i as f64 + 0.5, j as f64 + 0.5);
            let qs = scaled(m.mulv((p - g.dir * p.dot(g.dir)) * g.dist_km));
            let (bb, cc) = (qs.dot(vs), qs.dot(qs) - 1.0);
            let k = j * proj.w + i;
            if bb * bb - aa * cc > 0.0 && dist < near[k] {
                near[k] = dist;
            }
        }
    }
}

/// The bodies whose discs a 3D elevation picture shows in the colours of their heights, with the heights (m) those colours
/// are spread over (the ends of the map of each, `paint_active`): a disc counts where a pixel of it is of the sky in `depth`
/// (no ground and no object in front of it) and no nearer disc covers it. The Sun and a body without a map of its relief
/// have one plain colour and no scale.
pub fn elevation_scales(globes: &[&Globe], proj: &Projector, lib: &Library, depth: &[f32]) -> Vec<(&'static str, (f32, f32))> {
    let mut near = vec![f32::INFINITY; depth.len()];
    for g in globes {
        mark_disc(g, &mut near, proj);
    }
    globes
        .iter()
        .filter(|g| g.body != Body::Sun)
        .filter_map(|g| {
            let m = lib.meta(g.body, Band::Elev)?;
            let d = (g.dist_km * 1000.0) as f32;
            near.iter().zip(depth).any(|(&n, &z)| n == d && z.is_infinite()).then_some((g.name, (m.kmin, m.kmax)))
        })
        .collect()
}

/// The Sun with its picture: the disc of the Sun in the band of the camera (the same limb darkening as the plain disc
/// of the sky model), turned so that the solar north is up as it is in the picture. `l0` is the mean radiance of the
/// disc, `colour` the colour of its light.
pub fn paint_sun(g: &Globe, buf: &mut [Rgb], proj: &Projector, look: &Look, l0: f64, colour: Rgb) {
    let r_px = g.px_radius(proj) / proj.detail.body.scale;
    let Some((x0, x1, y0, y1)) = g.bounds(proj, false) else { return };
    let ang = g.angular_radius();
    // the picture has the solar north up and the west to the right, as the sky looks
    let up = (g.pole - g.dir * g.pole.dot(g.dir)).unit();
    let right = g.dir.cross(up);
    let map = look.lib.map_for(Body::Sun, look.band, 2.0 * SUN_PICTURE_REACH * r_px);
    let u = if look.band == Band::Uv { 0.0 } else { SUN_LIMB };
    // the ultraviolet picture (1700 A) is of a higher layer, where the granulation is fainter
    let grain = (if look.band == Band::Uv { 0.5 } else { 1.0 }) * sun_gain(&look.lib.chaos());
    let lod = map.as_ref().map_or(0.0, |m| Map::lod_for(m.size().0 as f64 / (2.0 * SUN_PICTURE_REACH * r_px).max(1.0)));
    let l0 = l0 / (1.0 - u / 3.0);
    buf.par_chunks_mut(proj.w).enumerate().skip(y0).take(y1 - y0).for_each(|(j, row)| {
        for (i, px) in row.iter_mut().enumerate().take(x1).skip(x0) {
            let p = proj.dir(i as f64 + 0.5, j as f64 + 0.5);
            let off = p - g.dir * p.dot(g.dir);
            let (x, y) = (off.dot(right) / ang, off.dot(up) / ang);
            let rho = x.hypot(y);
            let cov = ((1.0 - rho) * g.px_radius(proj) + 0.5).clamp(0.0, 1.0);
            if cov <= 0.0 {
                continue;
            }
            let mu = (1.0 - rho.min(1.0).powi(2)).sqrt();
            let pattern = map.as_ref().map_or(1.0, |m| m.lookup_uv(0.5 + x / (2.0 * SUN_PICTURE_REACH), 0.5 - y / (2.0 * SUN_PICTURE_REACH), lod, false)[0]);
            let pattern = pattern as f64 * granulation(x, y, mu, r_px, grain);
            let l = (l0 * (1.0 - u * (1.0 - mu)) * pattern * cov) as f32;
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
        // the cloud tops of Venus (225 to 250 K, the limb colder) and the bands of the giants
        Body::Venus => (205.0, 252.0),
        Body::Jupiter | Body::Saturn | Body::Uranus | Body::Neptune => (warm * 0.88, warm * 1.08),
        _ if warm - cold > 20.0 => (cold * 0.85, warm * 1.05),
        _ => (warm * 0.85, warm * 1.15),
    }
}

/// Paints the temperatures of a body into a buffer of (the temperature, the one the day side would show, the one the night
/// side would show), all in K; a pixel that is no part of a body has 0. The Earth is the measured infrared of the VIIRS
/// instrument (its maps of the day and of the night); the others are estimates.
pub fn paint_thermal(g: &Globe, buf: &mut [[f32; 3]], proj: &Projector, lib: &Library) {
    let Some((x0, x1, y0, y1)) = g.bounds(proj, false) else { return };
    let r_px = g.px_radius(proj) / proj.detail.body.scale;
    let axes = g.body.axes_km();
    let m = g.to_body;
    let mt = m.transpose();
    let vb = m.mulv(-g.dir);
    let scaled = |v: V3| V3::new(v.x / axes[0], v.y / axes[1], v.z / axes[2]);
    let vs = scaled(vb);
    let aa = vs.dot(vs);
    let (warm, cold) = estimate(g.body, g.sun_au());
    if g.body == Body::Sun {
        return paint_sun_thermal(g, buf, proj, lib, warm);
    }
    let (day_map, night_map) = (lib.map_for(g.body, Band::TDay, TAU * r_px), lib.map_for(g.body, Band::TNight, TAU * r_px));
    let lod = day_map.as_ref().map_or(0.0, |m| Map::lod_for(m.size().0 as f64 / (TAU * r_px)));
    let lod_n = night_map.as_ref().map_or(0.0, |m| Map::lod_for(m.size().0 as f64 / (TAU * r_px)));
    let giant = matches!(g.body, Body::Jupiter | Body::Saturn | Body::Uranus | Body::Neptune);
    let vis = if giant { lib.map_for(g.body, Band::Vis, TAU * r_px) } else { None };
    let vis_lod = vis.as_ref().map_or(0.0, |m| Map::lod_for(m.size().0 as f64 / (TAU * r_px)));
    let vis_mean = {
        let m = lib.mean(g.body, Band::Vis);
        (0.2126 * m[0] + 0.7152 * m[1] + 0.0722 * m[2]).max(1e-3)
    };
    // the made-up detail below the finest of the maps of the body (none for a body without maps)
    let fine = Fine::new(g.body, lib.chaos(), r_px);
    let texel = day_map.as_ref().or(vis.as_ref()).cloned().or_else(|| lib.map(g.body, Band::Vis)).map(|m| TAU / m.size().0 as f64);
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
            let lit = if g.lit { smoothstep(-0.08, 0.08, mu0 as f32) } else { 0.0 };
            let (mut day, mut night) = (cold + (warm - cold) * (mu0.max(0.0) as f32).powf(0.25), cold);
            let thick = matches!(g.body, Body::Venus | Body::Jupiter | Body::Saturn | Body::Uranus | Body::Neptune | Body::Titan);
            if thick {
                day = warm;
                night = warm;
            }
            let (lon, lat) = (n_body.y.atan2(n_body.x), n_body.z.atan2(n_body.x.hypot(n_body.y)));
            if day_map.is_some() || night_map.is_some() {
                if let Some(t) = &day_map {
                    day = t.lookup(lon, lat, lod)[0];
                }
                if let Some(t) = &night_map {
                    night = t.lookup(lon, lat, lod_n)[0];
                }
            } else if let (Some(v), true) = (&vis, giant) {
                // a giant planet in the thermal infrared: its dark belts are holes in the high clouds, warmer than the zones
                let c = v.lookup(lon, lat, vis_lod);
                let l = 0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2];
                day = warm * (1.0 + BELT_WARMTH * (vis_mean - l) / vis_mean).clamp(0.93, 1.07);
                night = day;
            }
            if thick {
                // the limb of a thick atmosphere is colder: the camera sees higher up there, at a slant
                let mu = n_body.dot(vb.unit()).max(0.0) as f32;
                let cool = if g.body == Body::Venus { 20.0 } else { 0.08 * warm };
                day -= cool * (1.0 - mu);
                night -= cool * (1.0 - mu);
            }
            if let Some(texel) = texel {
                let f = 1.0 + THERMAL_DETAIL * fine.gain() * fine.at(n_body, texel, n_body.dot(vb.unit()), 0.5).0;
                day *= f;
                night *= f;
            }
            let t = lerp(night, day, lit);
            *px = [t, day, night];
        }
    });
}

/// Where a direction of the picture falls on the disc of the Sun: (x, y) in solar radii, the solar north up and the west to
/// the right as in its pictures, for `sun_frame`.
fn sun_frame(g: &Globe) -> (V3, V3, f64) {
    let up = (g.pole - g.dir * g.pole.dot(g.dir)).unit();
    (g.dir.cross(up), up, g.angular_radius())
}

/// The granulation of the photosphere at (x, y) on the disc (solar radii, `mu` the cosine from the line of sight) as a factor
/// of the brightness of the picture, about 1 on average: cellular noise on the sphere (the distance to the nearest centre of
/// a cell and to the next one: bright cells, dark lanes where two meet, each cell a little brighter or darker than the next).
/// It is painted only where the camera resolves it (a granule of 1.5 pixels and more, `r_px` the radius of the disc), at
/// `weight` of its contrast in the visible light, fainter towards the limb.
pub fn granulation(x: f64, y: f64, mu: f64, r_px: f64, weight: f64) -> f64 {
    let a = weight * GRANULE_CONTRAST * smoothstep(1.5, 4.0, (GRANULE_R * r_px) as f32) as f64 * mu.max(0.0).sqrt();
    if a <= 0.0 {
        return 1.0;
    }
    // the cells lie on the sphere: a place on the visible half by its longitude from the middle of the disc and its latitude,
    // the longitude shortened as the circles of latitude are, so that a cell keeps its size and is foreshortened at the limb
    let lat = y.clamp(-1.0, 1.0).asin();
    let lon = x.atan2(mu.max(1e-9));
    let (mut px, mut py) = (lon * lat.cos() / GRANULE_R, lat / GRANULE_R);
    // the lanes are not straight: the cells are warped a little by a smooth noise
    let (wx, wy) = (vnoise(px * 1.3, py * 1.3, 0x57) as f64 - 0.5, vnoise(px * 1.3 + 17.0, py * 1.3, 0x58) as f64 - 0.5);
    px += WARP * wx;
    py += WARP * wy;
    let (cx, cy) = (px.floor() as i64, py.floor() as i64);
    let (mut f1, mut f2, mut cell) = (f64::MAX, f64::MAX, 0u32);
    for dy in -1..=1 {
        for dx in -1..=1 {
            let (ix, iy) = (cx + dx, cy + dy);
            let h = hash2(ix, iy, 0x50_4C);
            let (jx, jy) = ((h & 2047) as f64 / 2048.0, ((h >> 11) & 2047) as f64 / 2048.0);
            let d = (ix as f64 + jx - px).hypot(iy as f64 + jy - py);
            if d < f1 {
                (f2, f1, cell) = (f1, d, h);
            } else if d < f2 {
                f2 = d;
            }
        }
    }
    let lane = LANE_DARK + (1.0 - LANE_DARK) * smoothstep(0.0, LANE_W, (f2 - f1) as f32) as f64;
    let own = 0.85 + 0.3 * (cell >> 22) as f64 / 1024.0;
    // a granule is brightest in its middle, where the hot gas rises
    let v = lane * own * (1.0 - PILLOW * f1 * f1).max(0.0);
    1.0 + a * (v - GRANULE_MEAN)
}

/// The mean of the pattern of `granulation` before its contrast (a test measures it).
const GRANULE_MEAN: f64 = 0.64;
const WARP: f64 = 0.6;
const LANE_DARK: f64 = 0.35;
const LANE_W: f32 = 0.45;
const PILLOW: f64 = 0.45;

/// The Sun to a thermal camera: the brightness temperature of its photosphere, from the brightness of its picture (the
/// spots are a thousand and more kelvin cooler, the limb a little darker), T = T_eff (I / I_mean)^(1/4).
fn paint_sun_thermal(g: &Globe, buf: &mut [[f32; 3]], proj: &Projector, lib: &Library, t_eff: f32) {
    let r_px = g.px_radius(proj) / proj.detail.body.scale;
    let Some((x0, x1, y0, y1)) = g.bounds(proj, false) else { return };
    let (right, up, ang) = sun_frame(g);
    let map = lib.map_for(Body::Sun, Band::Vis, 2.0 * SUN_PICTURE_REACH * r_px);
    let lod = map.as_ref().map_or(0.0, |m| Map::lod_for(m.size().0 as f64 / (2.0 * SUN_PICTURE_REACH * r_px).max(1.0)));
    let grain = sun_gain(&lib.chaos());
    buf.par_chunks_mut(proj.w).enumerate().skip(y0).take(y1 - y0).for_each(|(j, row)| {
        for (i, px) in row.iter_mut().enumerate().take(x1).skip(x0) {
            let p = proj.dir(i as f64 + 0.5, j as f64 + 0.5);
            let off = p - g.dir * p.dot(g.dir);
            let (x, y) = (off.dot(right) / ang, off.dot(up) / ang);
            let rho = x.hypot(y);
            if rho >= 1.0 {
                continue;
            }
            let mu = (1.0 - rho * rho).sqrt();
            let pattern = map.as_ref().map_or(1.0, |m| m.lookup_uv(0.5 + x / (2.0 * SUN_PICTURE_REACH), 0.5 - y / (2.0 * SUN_PICTURE_REACH), lod, false)[0] as f64);
            // the granules differ by a few per cent of their temperature at most: a third of their contrast in the visible light
            let pattern = pattern * granulation(x, y, mu, r_px, 0.35 * grain);
            let i_rel = (1.0 - SUN_LIMB_IR * (1.0 - mu)) / (1.0 - SUN_LIMB_IR / 3.0) * pattern;
            let t = t_eff * i_rel.max(0.01).powf(0.25) as f32;
            *px = [t, t, t];
        }
    });
}

// ---------------------------------------------------------------------------------------------
// the radar, the lidar and the 3D views

/// What a camera that does not take the light of the Sun makes of a body (`paint_active`).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Active {
    /// The radar: the backscatter of the surface (a radar mosaic where there is one, else the radar albedo of the body and
    /// the slopes of its relief), weaker as the surface turns away from the camera; the Sun's own radio glow.
    Radar,
    /// The lidar: how far each point of the surface lies behind the nearest one (in radii of the body), and how squarely it
    /// is seen, its relief included.
    Lidar,
    /// The 3D views of the map layers: the relief of the body in the colours of the elevation map, or its slopes in those of
    /// the slope map, shaded.
    Elevation,
    Slope,
}

/// The third value of a lidar pixel that is a body (one of the ground has 0, one without an echo -1).
pub const LIDAR_BODY: f32 = 2.0;
/// How much the relief of a body is raised to shade it: the mountains of a planet are a thousandth of its radius, and a
/// disc of a few thousand pixels would not show them at their true height (the slope colours keep the true slopes).
const RELIEF_EXAGGERATION: f64 = 10.0;

/// The radar albedo of a body (both senses of the echo): rock a few hundredths to a tenth, the icy moons of Jupiter and
/// Saturn above 1 (Ostro et al. 1992, the Cassini RADAR); the giant planets give no echo, they have no surface.
pub fn radar_albedo(body: Body) -> f32 {
    match body {
        Body::Mercury => 0.06,
        Body::Venus => 0.12,
        Body::Earth => 0.10,
        Body::Moon => 0.07,
        Body::Phobos | Body::Deimos | Body::Phoebe => 0.08,
        Body::Io => 0.3,
        Body::Europa => 2.6,
        Body::Ganymede => 1.5,
        Body::Callisto => 0.7,
        Body::Titan => 0.4,
        Body::Ceres | Body::Vesta => 0.15,
        Body::Enceladus => 3.0,
        Body::Mimas | Body::Tethys | Body::Dione | Body::Rhea => 1.8,
        Body::Iapetus => 0.9,
        Body::Sun | Body::Jupiter | Body::Saturn | Body::Uranus | Body::Neptune => 0.0,
        Body::Pluto | Body::Charon | Body::Ariel | Body::Umbriel | Body::Titania | Body::Oberon | Body::Miranda | Body::Triton => 1.0,
    }
}

/// How the radar echo of a surface falls off as it turns away from the radar (`c` the cosine of the angle of incidence).
fn radar_law(c: f64) -> f32 {
    (0.1 + 0.9 * c.clamp(0.0, 1.0).powf(1.5)) as f32
}

/// How the 3D views and the lidar light a body: from the upper left of the picture, 1.2 where the surface faces the camera
/// squarely (as `render::hillshade` shades flat ground).
fn body_shade(n: V3, light: V3, facing: V3) -> f32 {
    let flat = facing.dot(light).max(1e-3);
    (0.45 + 0.75 * (n.dot(light) / flat).clamp(0.0, 1.6)) as f32
}

/// Paints what `kind` makes of a body into a buffer whose pixels that are no body hold NaN: the radar's backscatter `[sigma,
/// 0, 0]`, the lidar's `[depth in radii, shading, LIDAR_BODY]`, or the colour of a 3D view.
pub fn paint_active(g: &Globe, buf: &mut [[f32; 3]], proj: &Projector, lib: &Library, kind: Active) {
    let Some((x0, x1, y0, y1)) = g.bounds(proj, true) else { return };
    let r_px = g.px_radius(proj) / proj.detail.body.scale;
    if g.body == Body::Sun {
        // the Sun has no surface: the radar hears its radio glow, brighter over the active regions (the ultraviolet picture
        // shows them) and towards the limb; the lidar gets no echo from it, and the 3D views show a plain disc
        if kind == Active::Lidar {
            return;
        }
        let (right, up, ang) = sun_frame(g);
        let map = lib.map_for(Body::Sun, Band::Uv, 2.0 * SUN_PICTURE_REACH * r_px);
        let lod = map.as_ref().map_or(0.0, |m| Map::lod_for(m.size().0 as f64 / (2.0 * SUN_PICTURE_REACH * r_px).max(1.0)));
        buf.par_chunks_mut(proj.w).enumerate().skip(y0).take(y1 - y0).for_each(|(j, row)| {
            for (i, px) in row.iter_mut().enumerate().take(x1).skip(x0) {
                let p = proj.dir(i as f64 + 0.5, j as f64 + 0.5);
                let off = p - g.dir * p.dot(g.dir);
                let (x, y) = (off.dot(right) / ang, off.dot(up) / ang);
                let rho = x.hypot(y);
                if rho >= 1.0 {
                    continue;
                }
                *px = match kind {
                    Active::Radar => {
                        let pattern = map.as_ref().map_or(1.0, |m| m.lookup_uv(0.5 + x / (2.0 * SUN_PICTURE_REACH), 0.5 - y / (2.0 * SUN_PICTURE_REACH), lod, false)[0]);
                        let mu = (1.0 - rho * rho).sqrt() as f32;
                        [0.08 * pattern.max(0.0).powi(3) * (1.0 + 0.3 * (1.0 - mu)), 0.0, 0.0]
                    }
                    Active::Elevation => relief_colour(Active::Elevation, 0.5, 0.0, 1.0),
                    _ => relief_colour(Active::Slope, 0.5, 0.0, 1.0),
                };
            }
        });
        return;
    }
    let axes = g.body.axes_km();
    let rings = g.body == Body::Saturn && kind == Active::Radar;
    let m = g.to_body;
    let mt = m.transpose();
    let vb = m.mulv(-g.dir);
    let scaled = |v: V3| V3::new(v.x / axes[0], v.y / axes[1], v.z / axes[2]);
    let vs = scaled(vb);
    let aa = vs.dot(vs);
    let elev = lib.surface(g.body, Band::Elev, TAU * r_px);
    let (kmin, kmax) = lib.meta(g.body, Band::Elev).map_or((0.0, 1.0), |m| (m.kmin, m.kmax));
    let radar = if kind == Active::Radar { lib.surface(g.body, Band::Radar, TAU * r_px) } else { None };
    let radar_mean = lib.meta(g.body, Band::Radar).map_or(1.0, |m| { let v = m.mean; (0.2126 * v[0] + 0.7152 * v[1] + 0.0722 * v[2]).max(1e-4) });
    let albedo = radar_albedo(g.body);
    let r_mean_m = (axes[0] + axes[1] + axes[2]) / 3.0 * 1000.0;
    // one texel of the relief map at the level that is drawn, and never less than a pixel
    let step = elev.as_ref().map_or(0.0, |m| m.step()).max(1.0 / r_px.max(1.0));
    let fine = Fine::new(g.body, lib.chaos(), r_px);
    // the made-up relief: some hundredths of its size high (slopes of a few degrees)
    let relief_fine = RELIEF_DETAIL * fine.gain() as f64 * r_mean_m;
    let light = (-g.dir + (proj.up - proj.right) * 0.9).unit();
    buf.par_chunks_mut(proj.w).enumerate().skip(y0).take(y1 - y0).for_each(|(j, row)| {
        for (i, px) in row.iter_mut().enumerate().take(x1).skip(x0) {
            let p = proj.dir(i as f64 + 0.5, j as f64 + 0.5);
            let qb = m.mulv((p - g.dir * p.dot(g.dir)) * g.dist_km);
            let qs = scaled(qb);
            let (bb, cc) = (qs.dot(vs), qs.dot(qs) - 1.0);
            let disc = bb * bb - aa * cc;
            let ring = if rings { ring_hit(qb, vb) } else { None };
            let mut planet: Option<(f64, [f32; 3])> = None;
            if disc > 0.0 {
                let s = (-bb + disc.sqrt()) / aa;
                let x = qb + vb * s;
                let n_body = V3::new(x.x / (axes[0] * axes[0]), x.y / (axes[1] * axes[1]), x.z / (axes[2] * axes[2])).unit();
                let (lon, lat) = (n_body.y.atan2(n_body.x), n_body.z.atan2(n_body.x.hypot(n_body.y)));
                // the relief: the height, and the slope east and north from the neighbouring texels
                let east = V3::new(-lon.sin(), lon.cos(), 0.0);
                let north = V3::new(-lat.sin() * lon.cos(), -lat.sin() * lon.sin(), lat.cos());
                let mu = n_body.dot(vb.unit()).max(0.0);
                let (h, ge, gn) = match &elev {
                    Some(e) => {
                        let at = |lo: f64, la: f64| e.lookup(lo, la.clamp(-FRAC_PI_2, FRAC_PI_2))[0] as f64;
                        let cl = lat.cos().max(0.05);
                        let ge = (at(lon + step / cl, lat) - at(lon - step / cl, lat)) / (2.0 * step * r_mean_m);
                        let gn = (at(lon, lat + step) - at(lon, lat - step)) / (2.0 * step * r_mean_m);
                        let (h, texel) = e.sample(lon, lat);
                        let (mut h, mut ge, mut gn) = (h[0] as f64, ge, gn);
                        // the made-up relief and its slopes east and north
                        let (d, grad) = fine.at(n_body, texel, mu, 1.0);
                        let k = relief_fine * texel;
                        h += k * d as f64;
                        ge += k * grad.dot(east) / r_mean_m;
                        gn += k * grad.dot(north) / r_mean_m;
                        (h, ge, gn)
                    }
                    None => (0.5 * (kmin + kmax) as f64, 0.0, 0.0),
                };
                let bumped = |k: f64| mt.mulv((n_body - east * (ge * k) - north * (gn * k)).unit());
                let v = match kind {
                    Active::Radar => {
                        let c = bumped(1.0).dot(-g.dir);
                        let r = match &radar {
                            Some(map) => {
                                let (c, texel) = map.sample(lon, lat);
                                lum(c) / radar_mean * (1.0 + RADAR_DETAIL * fine.gain() * fine.at(n_body, texel, mu, 0.5).0).max(0.0)
                            }
                            None => 1.0,
                        };
                        if albedo <= 0.0 {
                            [1e-5, 0.0, 0.0]
                        } else {
                            [albedo * r * radar_law(c), 0.0, 0.0]
                        }
                    }
                    Active::Lidar => {
                        let depth = (axes[0] - s) / axes[0] - RELIEF_EXAGGERATION * h / r_mean_m;
                        let c = bumped(RELIEF_EXAGGERATION).dot(-g.dir).max(0.0);
                        [depth.clamp(0.0, 1.0) as f32, c as f32, LIDAR_BODY]
                    }
                    Active::Elevation | Active::Slope => {
                        let t = ((h as f32 - kmin) / (kmax - kmin).max(1e-3)).clamp(0.0, 1.0);
                        let slope = ge.hypot(gn).atan().to_degrees() as f32;
                        let shade = body_shade(bumped(RELIEF_EXAGGERATION), light, -g.dir);
                        relief_colour(kind, t, slope, shade)
                    }
                };
                planet = Some((s, v));
            }
            let sigma_ring = |r: &RingHit| 1.2 * r.bright * (1.0 - (-r.tau / vb.z.abs().max(0.02) as f32).exp());
            match (&ring, planet) {
                (Some(r), Some((s, v))) if r.s > s => {
                    let through = (-2.0 * r.tau / vb.z.abs().max(0.02) as f32).exp();
                    *px = [sigma_ring(r) + v[0] * through, 0.0, 0.0];
                }
                (_, Some((_, v))) => *px = v,
                (Some(r), None) => *px = [sigma_ring(r), 0.0, 0.0],
                (None, None) => {}
            }
        }
    });
}

/// The colour of a point of a body in a 3D view: `t` its height between the ends of the map's range (0..1), `slope` in degrees.
fn relief_colour(kind: Active, t: f32, slope: f32, shade: f32) -> [f32; 3] {
    let (base, k) = if kind == Active::Elevation {
        (crate::mapview::local_elevation_colour(t), shade)
    } else {
        (crate::mapview::slope_colour(slope), 1.0 + 0.5 * (shade - 1.0))
    };
    [0, 1, 2].map(|c| (base[c] as f32 / 255.0 * k).clamp(0.0, 1.0))
}

fn lum(c: [f32; 3]) -> f32 {
    0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
}

// ---------------------------------------------------------------------------------------------
// the detail below the maps

/// What the detail that a body is given below its finest map is like: craters and rough ground, clouds, a smooth haze, the
/// eddies of the belts of a giant planet (drawn out along the circles of latitude).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Grain {
    Solid,
    Clouds,
    Haze,
    Belts,
}

impl Grain {
    pub(crate) fn of(body: Body) -> Grain {
        match body {
            Body::Earth => Grain::Clouds,
            Body::Venus | Body::Titan => Grain::Haze,
            Body::Jupiter | Body::Saturn | Body::Uranus | Body::Neptune => Grain::Belts,
            _ => Grain::Solid,
        }
    }
}

/// The generator of the detail of the bodies (`Chaos::feature_seed`).
const DETAIL_TAG: u32 = 0x00B0_D1E5;
/// The most sizes of the detail, from a texel of the data down to two pixels (each half the one before).
const DETAIL_OCTAVES: usize = 10;
/// How much the detail changes the temperature of a body (a fraction of it: some tenths of a kelvin, which the readouts of the
/// thermal maps hardly feel) and its radar echo, at the default level.
const THERMAL_DETAIL: f32 = 0.002;
const RADAR_DETAIL: f32 = 0.25;
/// How high the made-up relief is, in its own size (a few degrees of slope).
const RELIEF_DETAIL: f64 = 0.05;

/// How strong the made-up detail is at a randomness level: as it is up to the default level, twice that at 1.95 and five
/// times at 2 (the extreme mode).
pub(crate) fn detail_gain(chaos: &Chaos) -> f32 {
    chaos.boost() * (1.0 + 1.5 * chaos.extreme())
}

/// The contrast of the granulation of the Sun at a randomness level: as the detail of the bodies, at most twice its own.
fn sun_gain(chaos: &Chaos) -> f64 {
    detail_gain(chaos).min(2.0) as f64
}

/// The detail of a body in a picture: where its data are coarser than the pixels, what they do not say is made up, the same
/// at the same place of the body every time (in its own axes), from the seed of the game as the level of randomness says,
/// and stronger at the higher levels.
pub(crate) struct Fine {
    grain: Grain,
    seed: u32,
    gain: f32,
    /// A pixel of the picture at the middle of the disc (radians of the body).
    pixel: f64,
}

impl Fine {
    pub(crate) fn new(body: Body, chaos: Chaos, r_px: f64) -> Fine {
        Fine { grain: Grain::of(body), seed: hash_u32(chaos.feature_seed(body as i64, DETAIL_TAG) ^ (body as u32 + 1).wrapping_mul(0x9E37_79B9)), gain: detail_gain(&chaos), pixel: 1.0 / r_px.max(1e-9) }
    }

    pub(crate) fn gain(&self) -> f32 {
        self.gain
    }

    /// The detail at the point `n` of the body (a unit vector in its axes) whose data are `texel` radians a texel, seen at
    /// `mu` (the cosine of the angle from the line of sight), and how fast it changes along the surface (a radian of it):
    /// `detail`.
    pub(crate) fn at(&self, n: V3, texel: f64, mu: f64, hurst: f32) -> (f32, V3) {
        detail(n, texel, self.pixel / mu.max(0.1), self.grain, self.seed, hurst)
    }

    /// How much the detail changes a reflectance `rho` (the clouds of the Earth more than its ground and its sea).
    pub(crate) fn amplitude(&self, rho: [f32; 3]) -> f32 {
        self.gain
            * match self.grain {
                Grain::Solid => 0.12,
                Grain::Clouds => 0.04 + 0.16 * smoothstep(0.15, 0.5, lum(rho)),
                Grain::Haze => 0.03,
                Grain::Belts => 0.08,
            }
    }
}

/// The made-up detail at `p` (a point of a body in its own axes, in its radii) where the data are `texel` radians a texel and
/// a pixel of the picture `pixel` radians, and its gradient (per radius): about -1 to 1 with a mean of 0, nothing where a
/// texel is no larger than a pixel, all of it where it is four pixels and more. It has parts of the sizes from a texel down
/// to two pixels (and to a 512th of a texel at most), the smaller ones `hurst` = 0.5 a little weaker (rough ground), 1 as
/// much weaker as they are smaller (a relief of even slopes).
pub(crate) fn detail(p: V3, texel: f64, pixel: f64, grain: Grain, seed: u32, hurst: f32) -> (f32, V3) {
    let fade = smoothstep(1.0, 4.0, (texel / pixel) as f32);
    if fade <= 0.0 {
        return (0.0, V3::new(0.0, 0.0, 0.0));
    }
    let finest = 2.0 * pixel;
    let (mut sum, mut grad, mut norm, mut wl, mut weight) = (0.0f32, V3::new(0.0, 0.0, 0.0), 0.0f32, texel, 1.0f32);
    let fall = 0.5f32.powf(hurst);
    // the sizes halve from a texel, the same at every zoom: a part smaller than two pixels would flicker, it fades out
    for o in 0..DETAIL_OCTAVES {
        let a = weight * smoothstep(0.5, 1.0, (wl / finest) as f32);
        if a <= 0.0 {
            break;
        }
        let (f, s) = (1.0 / wl, seed.wrapping_add(o as u32 * 0x9E37));
        // the value and its gradient in the cells of the part (`stretch` draws the belts out along the latitudes)
        let stretch = if grain == Grain::Belts { V3::new(0.3, 0.3, 1.5) } else { V3::new(1.0, 1.0, 1.0) };
        let q = V3::new(p.x * f * stretch.x, p.y * f * stretch.y, p.z * f * stretch.z);
        let (n, dn) = noise3(q, s);
        let (mut v, mut dv) = (2.0 * n - 1.0, dn * 2.0);
        if grain == Grain::Solid {
            let (c, dc) = crater(q, s);
            (v, dv) = (0.6 * v + c, dv * 0.6 + dc);
        }
        sum += a * v;
        grad = grad + V3::new(dv.x * stretch.x, dv.y * stretch.y, dv.z * stretch.z) * (a as f64 * f);
        norm += a;
        wl *= 0.5;
        weight *= fall;
    }
    let k = fade / norm.max(1e-6);
    (k * sum, grad * k as f64)
}

/// A lattice point of a field in 0..1 (one mixing of its three coordinates).
fn lattice(x: i64, y: i64, z: i64, seed: u32) -> f32 {
    let h = hash_u32((x as u32).wrapping_mul(0x8DA6_B343) ^ (y as u32).wrapping_mul(0xD816_3841) ^ (z as u32).wrapping_mul(0xCB1A_B31F) ^ seed);
    (h >> 8) as f32 / 16_777_216.0
}

/// Smooth value noise in 0..1 in three dimensions, and its gradient.
fn noise3(q: V3, seed: u32) -> (f32, V3) {
    let (fx, fy, fz) = (q.x.floor(), q.y.floor(), q.z.floor());
    let (ix, iy, iz) = (fx as i64, fy as i64, fz as i64);
    let (tx, ty, tz) = ((q.x - fx) as f32, (q.y - fy) as f32, (q.z - fz) as f32);
    let s = |t: f32| t * t * (3.0 - 2.0 * t);
    let ds = |t: f32| 6.0 * t * (1.0 - t);
    let (ux, uy, uz) = (s(tx), s(ty), s(tz));
    let c = |x: i64, y: i64, z: i64| lattice(ix + x, iy + y, iz + z, seed);
    let (c000, c100, c010, c110, c001, c101, c011, c111) = (c(0, 0, 0), c(1, 0, 0), c(0, 1, 0), c(1, 1, 0), c(0, 0, 1), c(1, 0, 1), c(0, 1, 1), c(1, 1, 1));
    let (k1, k2, k3) = (c100 - c000, c010 - c000, c001 - c000);
    let (k4, k5, k6) = (c000 - c100 - c010 + c110, c000 - c010 - c001 + c011, c000 - c100 - c001 + c101);
    let k7 = -c000 + c100 + c010 - c110 + c001 - c101 - c011 + c111;
    let v = c000 + k1 * ux + k2 * uy + k3 * uz + k4 * ux * uy + k5 * uy * uz + k6 * uz * ux + k7 * ux * uy * uz;
    let d = V3::new(
        (ds(tx) * (k1 + k4 * uy + k6 * uz + k7 * uy * uz)) as f64,
        (ds(ty) * (k2 + k5 * uz + k4 * ux + k7 * uz * ux)) as f64,
        (ds(tz) * (k3 + k6 * ux + k5 * uy + k7 * ux * uy)) as f64,
    );
    (v, d)
}

/// A crater in seven of ten cells of a lattice (`q` in its cells), and its gradient: a dark bowl with a faint bright rim, whose
/// shape has a mean of 0 over its cell, so that craters never darken or brighten a body as a whole.
fn crater(q: V3, seed: u32) -> (f32, V3) {
    let none = (0.0, V3::new(0.0, 0.0, 0.0));
    let (cx, cy, cz) = (q.x.floor(), q.y.floor(), q.z.floor());
    let h = hash_u32((cx as i64 as u32).wrapping_mul(0x8DA6_B343) ^ (cy as i64 as u32).wrapping_mul(0xD816_3841) ^ (cz as i64 as u32).wrapping_mul(0xCB1A_B31F) ^ seed ^ 0xC7A7_E125);
    if h % 10 >= 7 {
        return none;
    }
    let r = 0.15 + 0.17 * ((h >> 8) & 255) as f64 / 255.0;
    let j = |salt: u32| (hash_u32(h ^ salt) >> 8) as f64 / 16_777_216.0;
    // the crater with its rim (1.25 radii) lies inside its cell
    let m = 1.25 * r;
    let c = V3::new(cx + m + (1.0 - 2.0 * m) * j(1), cy + m + (1.0 - 2.0 * m) * j(2), cz + m + (1.0 - 2.0 * m) * j(3));
    let (e, b) = (q - c, 1.25 * 1.25);
    let d = e.norm() / r;
    if d >= 1.25 {
        return none;
    }
    // (a d^2 - 1)(1 - d^2 / b)^2 with a = 3 / b integrates to 0 over the ball
    let (a, t) = (3.0 / b, 1.0 - d * d / b);
    let v = (a * d * d - 1.0) * t * t;
    // its derivative in d is 2 a d t^2 - 4 (a d^2 - 1) t d / b, and d grows along e by 1 / r a unit
    let dv = 2.0 * a * d * t * t - 4.0 * (a * d * d - 1.0) * t * d / b;
    (v as f32, e * (dv / (d * r * r).max(1e-12)))
}

// ---------------------------------------------------------------------------------------------
// the exposure

/// The mean radiance (cd/m^2) of the disc of a body in a band, as an exposure meter that reads the disc would take it. `sun_l0`
/// is the mean radiance of the Sun's disc.
pub fn mean_radiance(g: &Globe, look: &Look, sun_l0: f64) -> f32 {
    if !g.lit {
        return 0.0;
    }
    if g.body == Body::Sun {
        return sun_l0 as f32;
    }
    let m = look.lib.mean(g.body, look.band);
    let rho = 0.2126 * m[0] + 0.7152 * m[1] + 0.0722 * m[2];
    // the mean of the shading over the lit part of a disc is about a half
    rho * (g.lux / PI * look.extinction) as f32 * 0.5 * if look.band == Band::Uv { UV_SUN } else { 1.0 }
}

/// The body that the camera is pointed at, and how much it counts, 0 to 1. Of the bodies with a map and a disc of a few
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
        if r < 2.0 || !lib.has(g.body) {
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
    fn both_moons_are_opaque_and_cold_in_shadow() {
        let proj = view(1.0);
        for body in [Body::Sun, Body::Phobos, Body::Deimos] {
            let mut g = globe(body, &proj, 30.0, -proj.fwd);
            g.lit = false;
            assert_eq!(g.in_picture(&proj), body != Body::Sun);
            if body == Body::Sun { continue; }
            let lib = Library::from_maps(vec![(body, Band::Vis, meta(1.0, 0.1), halves(false))]);
            let look = Look { lib: &lib, band: Band::Vis, extinction: 1.0 };
            let centre = proj.h / 2 * proj.w + proj.w / 2;
            let mut buf = vec![[1.0; 3]; proj.w * proj.h];
            paint(&g, &mut buf, &proj, &look);
            assert_eq!(buf[centre], [0.0; 3]);
            assert_eq!(buf[0], [1.0; 3]);
            assert_eq!(mean_radiance(&g, &look, 1.0), 0.0);
            paint_thermal(&g, &mut buf, &proj, &lib);
            let [actual, day, night] = buf[centre];
            assert!(day > night && night > 0.0 && actual == night);
        }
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
    fn a_disc_larger_than_its_map_is_painted_from_the_finer_copy_and_a_small_one_from_the_map() {
        // the map is bright and 64 texels round, its finer copy dark and 1024
        let proj = view(0.02);
        let lib = || Library::from_maps(vec![(Body::Moon, Band::Vis, meta(1.0, 0.5), Map::new(64, 32, 1, vec![255; 64 * 32], true, 1.0, 0.0))]);
        let centre = |lib: &Library, radius: f64| {
            let mut g = globe(Body::Moon, &proj, radius, -proj.fwd);
            g.sun = -proj.fwd;
            let mut buf = vec![[0.0f32; 3]; 200 * 100];
            paint(&g, &mut buf, &proj, &Look { lib, band: Band::Vis, extinction: 1.0 });
            lum(buf[50 * 200 + 100])
        };
        let both = lib().with_fine(Body::Moon, Band::Vis, Map::new(1024, 512, 1, vec![128; 1024 * 512], true, 1.0, 0.0));
        let (bright, dark) = (centre(&lib(), 40.0), centre(&both, 40.0));
        // 40 pixels across a radius is 251 round: more than the map has
        assert!(dark < 0.3 * bright, "a disc of 40 px: {} with the finer copy, {} without", dark, bright);
        // 8 pixels across is 50 round: the map is fine enough and the copy is left alone
        assert_eq!(centre(&both, 8.0), centre(&lib(), 8.0));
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

    /// The picture of the Sun is of its disc: a disc wider than the picture takes the finer copy of it in the visible light,
    /// in the thermal camera and in the radar (from the ultraviolet picture); a smaller one the picture.
    #[test]
    fn a_sun_wider_than_its_picture_is_painted_from_the_finer_copy_in_every_camera() {
        let proj = view(1.0);
        let even = || Map::new(64, 64, 1, vec![128; 64 * 64], true, 2.0, 0.0);
        let halves = || Map::new(1024, 1024, 1, (0..1024 * 1024).map(|i| if i % 1024 < 512 { 255 } else { 0 }).collect(), true, 2.0, 0.0);
        let lib = Library::from_maps(vec![(Body::Sun, Band::Vis, meta(2.0, 1.0), even()), (Body::Sun, Band::Uv, meta(2.0, 1.0), even())])
            .with_fine(Body::Sun, Band::Vis, halves())
            .with_fine(Body::Sun, Band::Uv, halves());
        // east (left in the picture, the solar west to the right) against west, in the three paints
        let sides = |radius: f64| {
            let mut g = globe(Body::Sun, &proj, radius, -proj.fwd);
            g.lux = 0.0;
            let r = g.px_radius(&proj);
            let at = |buf: &[[f32; 3]], s: f64| buf[50 * 200 + (100.0 + s * 0.5 * r) as usize][0];
            let mut v = vec![[0.0f32; 3]; 200 * 100];
            paint_sun(&g, &mut v, &proj, &Look { lib: &lib, band: Band::Vis, extinction: 1.0 }, 1000.0, [1.0, 1.0, 1.0]);
            let mut t = vec![[0.0f32; 3]; 200 * 100];
            paint_thermal(&g, &mut t, &proj, &lib);
            let mut a = vec![[f32::NAN; 3]; 200 * 100];
            paint_active(&g, &mut a, &proj, &lib, Active::Radar);
            [(at(&v, -1.0), at(&v, 1.0)), (at(&t, -1.0), at(&t, 1.0)), (at(&a, -1.0), at(&a, 1.0))]
        };
        // 40 pixels round its middle is a picture of 82 pixels across: more than the 64 of the picture
        for (k, (left, right)) in sides(40.0).into_iter().enumerate() {
            assert!(left > 1.5 * right.max(1e-3), "camera {}: the finer copy shows its halves ({} {})", k, left, right);
        }
        // 20 pixels: 41 across, the picture is fine enough
        for (k, (left, right)) in sides(20.0).into_iter().enumerate() {
            assert!((left - right).abs() <= 0.02 * left.abs().max(1e-3), "camera {}: the even picture ({} {})", k, left, right);
        }
    }

    #[test]
    fn the_granulation_of_the_sun_shows_only_where_the_camera_resolves_it_and_keeps_the_light() {
        let sample = |r_px: f64, mu: f64| {
            let (mut sum, mut sum2, n) = (0.0, 0.0, 200usize);
            for a in 0..n {
                for b in 0..n {
                    let (x, y) = (0.2 + a as f64 * 0.37 * GRANULE_R, -0.1 + b as f64 * 0.37 * GRANULE_R);
                    let v = granulation(x, y, mu, r_px, 1.0);
                    sum += v;
                    sum2 += v * v;
                }
            }
            let k = (n * n) as f64;
            (sum / k, (sum2 / k - (sum / k).powi(2)).sqrt())
        };
        // a disc of 10 000 pixels (0.01 degrees from Mars): granules of 19 pixels, the light of the picture kept on average
        let (mean, rms) = sample(10_000.0, 1.0);
        assert!((mean - 1.0).abs() < 0.01, "the mean is {}", mean);
        assert!((0.08..0.18).contains(&rms), "a contrast of {:.3} rms", rms);
        // fainter at a slant, none where a granule is smaller than a pixel
        assert!(sample(10_000.0, 0.2).1 < 0.6 * rms);
        assert_eq!(sample(500.0, 1.0), (1.0, 0.0));
        // a neighbourhood of cells: bright middles, dark lanes
        let line: Vec<f64> = (0..400).map(|k| granulation(0.3 + k as f64 * 0.02 * GRANULE_R, 0.1, 0.9, 10_000.0, 1.0)).collect();
        let (lo, hi) = line.iter().fold((f64::MAX, f64::MIN), |(lo, hi), v| (lo.min(*v), hi.max(*v)));
        assert!(hi - lo > 0.25, "{} .. {}", lo, hi);
    }

    #[test]
    fn a_giant_planet_shows_its_belts_warmer_than_its_zones_and_a_colder_limb_to_the_thermal_camera() {
        let proj = view(1.0);
        let g = globe(Body::Jupiter, &proj, 45.0, -proj.fwd);
        let lib = Library::from_maps(vec![(Body::Jupiter, Band::Vis, meta(1.0, 0.5), halves(true))]);
        let mut buf = vec![[0.0f32; 3]; proj.w * proj.h];
        paint_thermal(&g, &mut buf, &proj, &lib);
        let at = |dx: f64, dy: f64| buf[((proj.cy + dy) as usize) * proj.w + (proj.cx + dx) as usize][0];
        let (north, south) = (at(0.0, -20.0), at(0.0, 20.0));
        assert!(south > north + 15.0, "the dark half is warmer: {} against {}", south, north);
        assert!(at(43.0, 20.0) < south - 5.0, "the limb is colder: {} against {}", at(43.0, 20.0), south);
        let (lo, hi) = thermal_range(&g);
        assert!(lo < north.min(south) && hi > north.max(south) && hi - lo < 40.0, "the display spans the planet: {} .. {}", lo, hi);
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

    /// A map of 64 x 64 heights: `lo` m on the west half of the body, `hi` m on the east half.
    fn step_relief(lo: f32, hi: f32) -> (Meta, Map) {
        let data = (0..64 * 64).map(|i| if i % 64 >= 32 { 65535 } else { 0 }).collect();
        (Meta { kmin: lo, kmax: hi, ..meta(1.0, 0.5) }, Map::new_wide(64, 64, data, hi - lo, lo))
    }

    #[test]
    fn an_eclipsed_phobos_still_returns_echoes_and_heat_from_gale_and_both_orbiters() {
        use crate::astro::{enu, Astro};
        use crate::comms::Node;
        use crate::env::{Env, Site};
        use crate::orbview::{self, Ground, OrbitCam, OrbitScene, ThermalTable, Weather};
        use crate::render::{self, CamMode, Camera, Scene, Settings, ThermalLut};
        use crate::sky::SkyModel;

        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("data/spice");
        if !dir.join("de440s.bsp").exists() || !dir.join("mar099s.bsp").exists() {
            eprintln!("SKIP: SPICE kernels not downloaded");
            return;
        }
        let astro = Astro::open(&dir).unwrap();
        let (rm, relief) = step_relief(-500.0, 800.0);
        let lib = Library::from_maps(vec![
            (Body::Phobos, Band::Vis, meta(1.0, 0.08), Map::new(2, 1, 1, vec![128; 2], true, 0.08, 0.0)),
            (Body::Phobos, Band::Elev, rm, relief),
        ]);
        let no_maps = Library::from_maps(vec![]);
        let gale = Site { lon: 137.4417, lat: -4.5895, alt_m: 2.0 };
        let terrain = crate::terrain::Terrain::from_fn(gale.lon, gale.lat, |_, _| 0.0);
        let ground_t = ThermalLut::new(gale.lat, 0.0, 1.52, 0.0, 600.0, 0.0, 230.0, None);
        let stars = crate::stars::StarCatalog { stars: vec![], named: vec![] };
        let milky = crate::stars::MilkyWay::from_rgb(1, 1, vec![255; 3]);
        for node in Node::ALL {
            let unix = crate::clock::unix_from_ymdhms(2026, 11, 12, 21, if node == Node::Rover { 30 } else { 21 }, 0.0);
            let snap = astro.snapshot(crate::clock::et_from_unix(unix)).unwrap();
            let fix = (node != Node::Rover).then(|| crate::orbiter::fix(&astro, unix, node).unwrap());
            let site = fix.map_or(gale, |f| Site { lon: f.lon, lat: f.lat, alt_m: f.alt_m });
            let enu = enu(site.lon, site.lat);
            let mut sky = SkyModel::space(&site, &snap, &enu, fix.is_some_and(|f| f.sunlit), 7).without_air();
            sky.globes.retain(|g| g.body == Body::Phobos);
            let moon = &sky.globes[0];
            assert!(!moon.lit);
            let d = moon.dir;
            if let Some(f) = fix {
                assert!(!orbview::hidden_from(f.pos, enu.e * d.x + enu.n * d.y + enu.u * d.z, moon.dist_km));
            } else {
                assert!(d.z > 0.0);
            }
            let mut lit = sky.clone();
            lit.globes[0].lit = true;
            let mut empty = sky.clone();
            empty.globes.clear();
            empty.discs.clear();
            let (yaw, pitch, fov) = (d.x.atan2(d.y), d.z.asin(), 0.2 * DEG);
            let weather = Weather::new(&astro, &Chaos::deterministic(), unix, None).unwrap();
            let thermal = ThermalTable::new(weather.ls_deg, weather.sun_au, weather.mean_tau);
            for mode in CamMode::ALL {
                let set = Settings { w: 160, h: 84, mode, gain: 1.0, frame: 1, speckle: 0.0, max_range: 80_000.0, two_exposures: false };
                let shot = |sky: &SkyModel, maps: &Library| if let Some(ref fix) = fix {
                    let ground = Ground { overview: None, mid: None, regions: vec![], terrain: None, gens: vec![] };
                    let scene = OrbitScene { fix, enu, sky, stars: Some(&stars), milky: Some(&milky), bodies: Some(maps), crafts: vec![], ground, weather: &weather, thermal: &thermal, seed: 7 };
                    orbview::render(&scene, &OrbitCam { yaw, pitch, fov, roll: 0.0 }, &set)
                } else {
                    let scene = Scene { terrain: &terrain, sky, stars: Some(&stars), milky: Some(&milky), objects: &[], env: &Env::default(), thermal: &ground_t, cloud_shift: (0.0, 0.0), crafts: vec![], bodies: Some(maps) };
                    render::render(&scene, &Camera { x: 0.0, y: 0.0, z: 2.0, yaw, pitch, fov }, &set)
                };
                let (dark, day, absent) = (shot(&sky, &lib), shot(&lit, &lib), shot(&empty, &lib));
                let changed = dark.rgb.chunks_exact(3).zip(absent.rgb.chunks_exact(3)).filter(|(a, b)| a != b).count();
                assert!(changed > 100, "{node:?} {mode:?} changes {changed} pixels");
                if mode.is_light() {
                    let i = (set.h / 2 * set.w + set.w / 2) * 3;
                    assert_eq!(&dark.rgb[i..i + 3], &[0; 3], "{node:?} {mode:?}");
                    assert_eq!(&shot(&sky, &no_maps).rgb[i..i + 3], &[0; 3], "{node:?} {mode:?} without maps");
                    assert!(day.rgb[i] > 0 && absent.rgb[i] > 0, "{node:?} {mode:?}");
                } else {
                    assert_eq!(dark.rgb == day.rgb, render::active_of(mode).is_some(), "{node:?} {mode:?}");
                }
                if mode == CamMode::Elevation3d {
                    assert_eq!(dark.body_ranges, [("Phobos", (-500.0, 800.0))]);
                }
            }
        }
    }

    /// The radar, the lidar and the 3D views see a body too (`paint_active`): its radar mosaic (the east to the right, as the
    /// maps of light), the colours and the slopes of its relief, the depth of its sphere; a body without a radar map echoes by
    /// its radar albedo, brightest where it faces the radar, a giant planet does not echo; nothing is painted off the disc.
    #[test]
    fn the_radar_the_lidar_and_the_3d_views_see_the_maps_and_the_relief_of_a_body() {
        let proj = view(0.02);
        let fresh = || vec![[f32::NAN; 3]; 200 * 100];
        let at = |buf: &[[f32; 3]], dx: f64| buf[50 * 200 + (100.0 + dx) as usize];
        let g = globe(Body::Venus, &proj, 30.0, -proj.fwd);
        let r = g.px_radius(&proj);
        let (rm, relief) = step_relief(0.0, 2.0e6);
        let lib = Library::from_maps(vec![(Body::Venus, Band::Radar, meta(1.0, 0.5), halves(false)), (Body::Venus, Band::Elev, rm, relief)]);
        let mut buf = fresh();
        paint_active(&g, &mut buf, &proj, &lib, Active::Radar);
        let (west, east) = (at(&buf, -0.4 * r)[0], at(&buf, 0.4 * r)[0]);
        assert!(east > 0.01 && east > 20.0 * west, "the bright east of the radar mosaic: west {} east {}", west, east);
        assert!(buf[0][0].is_nan() && buf[99 * 200 + 199][0].is_nan(), "nothing off the disc");
        // the 3D elevation view: the low west and the high east in the two ends of the colours; the slope view: the step
        // between them is steep, the rest flat
        let mut buf = fresh();
        paint_active(&g, &mut buf, &proj, &lib, Active::Elevation);
        let (lo, hi) = (at(&buf, -0.4 * r), at(&buf, 0.4 * r));
        let base = |t: f32| crate::mapview::local_elevation_colour(t).map(|c| c as f32 / 255.0);
        let hue = |c: [f32; 3]| { let s = c[0] + c[1] + c[2]; [c[0] / s, c[1] / s, c[2] / s] };
        let near = |a: [f32; 3], b: [f32; 3]| (0..3).all(|k| (a[k] - b[k]).abs() < 0.03);
        assert!(near(hue(lo), hue(base(0.0))) && near(hue(hi), hue(base(1.0))), "west {:?} east {:?}", lo, hi);
        let mut buf = fresh();
        paint_active(&g, &mut buf, &proj, &lib, Active::Slope);
        let flat = crate::mapview::slope_colour(0.0).map(|c| c as f32 / 255.0);
        assert!(near(hue(at(&buf, -0.4 * r)), hue(flat)) && !near(hue(at(&buf, 0.0)), hue(flat)), "flat {:?} step {:?}", at(&buf, -0.4 * r), at(&buf, 0.0));
        // the lidar: the nearest point in the middle, deeper towards the limb
        let mut buf = fresh();
        paint_active(&g, &mut buf, &proj, &Library::from_maps(vec![]), Active::Lidar);
        let (mid, edge) = (at(&buf, 0.0), at(&buf, 0.9 * r));
        assert!(mid[2] == LIDAR_BODY && mid[0] < 0.01 && (edge[0] - (1.0 - (1.0f32 - 0.81).sqrt())).abs() < 0.05, "{:?} {:?}", mid, edge);
        // no radar map: the albedo of Mercury and its fall to the limb; Jupiter gives no echo
        let mut buf = fresh();
        paint_active(&globe(Body::Mercury, &proj, 30.0, -proj.fwd), &mut buf, &proj, &Library::from_maps(vec![]), Active::Radar);
        let (c, l) = (at(&buf, 0.0)[0], at(&buf, 0.9 * r)[0]);
        assert!((c - radar_albedo(Body::Mercury)).abs() < 0.005 && l < 0.5 * c, "{} {}", c, l);
        let mut buf = fresh();
        paint_active(&globe(Body::Jupiter, &proj, 30.0, -proj.fwd), &mut buf, &proj, &Library::from_maps(vec![]), Active::Radar);
        assert!(at(&buf, 0.0)[0] < 1e-4, "{:?}", at(&buf, 0.0));
    }

    /// The Sun to the thermal camera is its picture as a temperature (a dark half is far colder), to the radar the glow of
    /// its ultraviolet picture; the lidar gets nothing back from it. Venus' cloud tops come from its temperature maps.
    #[test]
    fn the_sun_and_venus_show_their_maps_to_the_thermal_camera_and_the_sun_to_the_radar() {
        let proj = view(0.02);
        let sun = globe(Body::Sun, &proj, 30.0, -proj.fwd);
        let r = sun.px_radius(&proj);
        let lib = Library::from_maps(vec![(Body::Sun, Band::Vis, meta(1.0, 1.0), halves(false)), (Body::Sun, Band::Uv, meta(1.0, 1.0), halves(false))]);
        let mut t = vec![[0.0f32; 3]; 200 * 100];
        paint_thermal(&sun, &mut t, &proj, &lib);
        let (west, east) = (t[50 * 200 + 100 - (0.4 * r) as usize][0], t[50 * 200 + 100 + (0.4 * r) as usize][0]);
        assert!(east > 5000.0 && west < 0.5 * east, "the dark west of the picture is colder: {} {}", west, east);
        let mut a = vec![[f32::NAN; 3]; 200 * 100];
        paint_active(&sun, &mut a, &proj, &lib, Active::Radar);
        let (west, east) = (a[50 * 200 + 100 - (0.4 * r) as usize][0], a[50 * 200 + 100 + (0.4 * r) as usize][0]);
        assert!(east > 0.05 && east > 20.0 * west, "{} {}", west, east);
        let mut a = vec![[f32::NAN; 3]; 200 * 100];
        paint_active(&sun, &mut a, &proj, &lib, Active::Lidar);
        assert!(a.iter().all(|p| p[0].is_nan()));
        let venus = globe(Body::Venus, &proj, 30.0, -proj.fwd);
        let kelvin = || Map::new(64, 64, 1, (0..64 * 64).map(|i| if i % 64 >= 32 { 255 } else { 0 }).collect(), false, 100.0, 200.0);
        let lib = Library::from_maps(vec![(Body::Venus, Band::TDay, meta(1.0, 250.0), kelvin()), (Body::Venus, Band::TNight, meta(1.0, 250.0), kelvin())]);
        let mut t = vec![[0.0f32; 3]; 200 * 100];
        paint_thermal(&venus, &mut t, &proj, &lib);
        let (west, east) = (t[50 * 200 + 100 - (0.4 * r) as usize][0], t[50 * 200 + 100 + (0.4 * r) as usize][0]);
        assert!((west - 200.0).abs() < 2.0 && (east - 300.0).abs() < 2.0, "{} {}", west, east);
    }

    /// Points spread over a sphere (a spiral), in its radii.
    fn spread(n: usize) -> Vec<V3> {
        (0..n)
            .map(|i| {
                let z = 1.0 - (2.0 * i as f64 + 1.0) / n as f64;
                let a = i as f64 * 2.399_963;
                let r = (1.0 - z * z).sqrt();
                V3::new(r * a.cos(), r * a.sin(), z)
            })
            .collect()
    }

    fn mean_rms(v: &[f32]) -> (f32, f32) {
        let m = v.iter().sum::<f32>() / v.len() as f32;
        (m, (v.iter().map(|x| (x - m) * (x - m)).sum::<f32>() / v.len() as f32).sqrt())
    }

    #[test]
    fn the_detail_below_the_maps_is_made_only_where_a_texel_is_larger_than_a_pixel_and_changes_smoothly_with_the_zoom() {
        let pts = spread(20_000);
        let texel = TAU / 1024.0;
        let at = |pixel: f64, grain: Grain| pts.iter().map(|&p| detail(p, texel, pixel, grain, 7, 0.5).0).collect::<Vec<_>>();
        // a texel no larger than a pixel: the data say it all
        assert!(at(texel, Grain::Solid).iter().chain(at(2.0 * texel, Grain::Clouds).iter()).all(|&v| v == 0.0));
        for grain in [Grain::Solid, Grain::Clouds, Grain::Haze, Grain::Belts] {
            // a texel of a hundred pixels: detail of a mean of 0, the same at the same place every time
            let (m, rms) = mean_rms(&at(texel / 100.0, grain));
            assert!(m.abs() < 0.02 && (0.08..0.6).contains(&rms), "{:?}: mean {} rms {}", grain, m, rms);
            assert_eq!(at(texel / 100.0, grain), at(texel / 100.0, grain));
            // it fades in as the texels grow from one pixel to four
            let (half, full) = (mean_rms(&at(texel / 2.0, grain)).1, mean_rms(&at(texel / 4.0, grain)).1);
            assert!(half > 0.0 && half < 0.7 * full, "{:?}: {} at 2 pixels a texel, {} at 4", grain, half, full);
        }
        // zooming in adds finer parts without moving the coarser ones: the detail never jumps from one zoom to the next
        let mut pixel = texel;
        while pixel > texel / 1000.0 {
            let (a, b) = (at(pixel, Grain::Solid), at(pixel / 1.03, Grain::Solid));
            let jump = a.iter().zip(&b).map(|(x, y)| (x - y).abs()).fold(0.0f32, f32::max);
            assert!(jump < 0.12, "a jump of {} at {:.1} pixels a texel", jump, texel / pixel);
            pixel /= 1.03;
        }
        // the gradient (which tilts the made-up relief) is that of the detail
        for grain in [Grain::Solid, Grain::Belts] {
            for &p in pts.iter().step_by(97) {
                let (pixel, h) = (texel / 100.0, texel * 1e-4);
                let (_, g) = detail(p, texel, pixel, grain, 7, 1.0);
                let num = |d: V3| (detail(p + d * h, texel, pixel, grain, 7, 1.0).0 - detail(p - d * h, texel, pixel, grain, 7, 1.0).0) as f64 / (2.0 * h);
                let want = V3::new(num(V3::new(1.0, 0.0, 0.0)), num(V3::new(0.0, 1.0, 0.0)), num(V3::new(0.0, 0.0, 1.0)));
                assert!((g - want).norm() < 0.02 * want.norm() + 0.5 / texel, "{:?}: {:?} against {:?}", grain, g, want);
            }
        }
        // the eddies of a giant planet are drawn out along the circles of latitude
        let step = texel / 50.0;
        let along = |d: V3| pts.iter().filter(|p| p.z.abs() < 0.3).map(|&p| (detail(p + d, texel, texel / 100.0, Grain::Belts, 7, 0.5).0 - detail(p, texel, texel / 100.0, Grain::Belts, 7, 0.5).0).abs()).sum::<f32>();
        assert!(along(V3::new(0.0, 0.0, step)) > 2.0 * along(V3::new(-step * 0.7, step * 0.7, 0.0)));
        // rough ground has more of its detail in the small parts than a relief of even slopes
        let fine_share = |hurst: f32| {
            let (pixel, d) = (texel / 200.0, V3::new(0.0, 0.0, texel / 50.0));
            let v: Vec<f32> = pts.iter().map(|&p| detail(p, texel, pixel, Grain::Solid, 7, hurst).0).collect();
            let near = pts.iter().zip(&v).map(|(&p, &x)| (detail(p + d, texel, pixel, Grain::Solid, 7, hurst).0 - x).powi(2)).sum::<f32>();
            near / v.iter().map(|x| x * x).sum::<f32>()
        };
        assert!(fine_share(0.5) > 1.5 * fine_share(1.0), "{} {}", fine_share(0.5), fine_share(1.0));
    }

    #[test]
    fn the_detail_below_the_maps_follows_the_randomness_level_and_its_seed() {
        let gain = |level: f32| detail_gain(&Chaos::new(level, 5));
        assert_eq!((gain(0.0), gain(1.0)), (1.0, 1.0));
        assert!((gain(2.0) - 5.0).abs() < 1e-6 && gain(1.5) == 1.5);
        let seed = |level: f32, s: u64| Fine::new(Body::Moon, Chaos::new(level, s), 100.0).seed;
        // the fixed world at level 0, another body of the same game another pattern, another game another pattern
        assert_eq!(seed(0.0, 1), seed(0.0, 2));
        assert_ne!(seed(1.0, 1), seed(1.0, 2));
        assert_eq!(seed(1.0, 1), seed(1.0, 1));
        assert_ne!(Fine::new(Body::Moon, Chaos::new(1.0, 1), 100.0).seed, Fine::new(Body::Ceres, Chaos::new(1.0, 1), 100.0).seed);
        // the granulation of the Sun is stronger too, at most twice
        assert!(sun_gain(&Chaos::new(1.0, 1)) == 1.0 && sun_gain(&Chaos::new(2.0, 1)) == 2.0);
        // the clouds of the Earth change more than its dark sea
        let earth = Fine::new(Body::Earth, Chaos::default(), 100.0);
        assert!(earth.amplitude([0.8; 3]) > 3.0 * earth.amplitude([0.05; 3]));
    }

    /// The lit disc of the Moon, 300 pixels round, from a map of one grey of `w` texels round, at a randomness level.
    fn grey_moon(w: usize, level: f32) -> Vec<f32> {
        let proj = view(0.02);
        let mut g = globe(Body::Moon, &proj, 48.0, -proj.fwd);
        g.sun = -proj.fwd;
        let lib = Library::from_maps(vec![(Body::Moon, Band::Vis, meta(1.0, 0.5), Map::new(w, w / 2, 1, vec![160; w * w / 2], true, 1.0, 0.0))]);
        lib.set_chaos(Chaos::new(level, 3));
        let mut buf = vec![[0.0f32; 3]; 200 * 100];
        paint(&g, &mut buf, &proj, &Look { lib: &lib, band: Band::Vis, extinction: 1.0 });
        // the middle of the disc, where every pixel is covered
        (0..100 * 200).filter(|i| ((i % 200) as f64 - 100.0).hypot((i / 200) as f64 - 50.0) < 30.0).map(|i| lum(buf[i])).collect()
    }

    #[test]
    fn a_disc_larger_than_its_map_is_given_detail_as_strong_as_the_level_says_that_keeps_its_light_and_a_fine_map_none() {
        // a map of 32 texels round on a disc of 300 pixels: the detail; one of 1024 texels: the map alone, at any level
        let (flat, _) = mean_rms(&grey_moon(1024, 1.0));
        assert_eq!(grey_moon(1024, 1.0), grey_moon(1024, 2.0), "the detail is made where the map is fine enough");
        let (m1, r1) = mean_rms(&grey_moon(32, 1.0));
        let (m2, r2) = mean_rms(&grey_moon(32, 2.0));
        let (_, r0) = mean_rms(&grey_moon(1024, 2.0));
        assert!((m1 - flat).abs() < 0.02 * flat && (m2 - flat).abs() < 0.06 * flat, "the mean {} and {} of {}", m1, m2, flat);
        assert!(r1 > 3.0 * r0 + 0.01 * flat && r2 > 3.0 * r1, "rms {} with the map alone, {} at the default level, {} at the extreme", r0, r1, r2);
    }

    #[test]
    fn the_made_up_relief_of_a_disc_larger_than_its_map_slopes_east_and_west_as_much_as_north_and_south() {
        let proj = view(0.02);
        let g = globe(Body::Moon, &proj, 48.0, -proj.fwd);
        let r = g.px_radius(&proj);
        // flat ground in a map of 64 texels round (the detail) and in one of 1024 (none)
        let radar = |w: usize| {
            let m = Map::new_wide(w, w / 2, vec![0; w * w / 2], 0.0, 0.0);
            let lib = Library::from_maps(vec![(Body::Moon, Band::Elev, Meta { kmin: 0.0, kmax: 0.0, ..meta(1.0, 0.5) }, m)]);
            let mut buf = vec![[0.0f32; 3]; 200 * 100];
            paint_active(&g, &mut buf, &proj, &lib, Active::Radar);
            buf
        };
        let (rough, smooth) = (radar(64), radar(1024));
        // the radar hears more or less from a slope that faces towards or away from the middle of the disc: the slopes east and
        // west at its sides, north and south above and below it
        let change = |dx: f64, dy: f64| {
            let (x, y) = (100.0 + dx * r, 50.0 + dy * r);
            let v: Vec<f32> = (0..200 * 100).filter(|i| ((i % 200) as f64 - x).hypot((i / 200) as f64 - y) < 6.0).map(|i| rough[i][0] / smooth[i][0] - 1.0).collect();
            mean_rms(&v).1
        };
        let rms = [change(-0.7, 0.0), change(0.7, 0.0), change(0.0, -0.7), change(0.0, 0.7)];
        let (lo, hi) = (rms.iter().copied().fold(f32::MAX, f32::min), rms.iter().copied().fold(0.0f32, f32::max));
        assert!(hi > 0.005 && lo > 0.3 * hi, "{:?}", rms);
    }

    /// How long the painting of a disc that fills a picture of 2048 by 1536 pixels at one arc second takes, with a map 100 times
    /// coarser than the pixels (all the detail made up), printed.
    #[test]
    fn the_detail_of_a_disc_at_the_narrowest_view_is_painted_in_a_frame() {
        let proj = Projector::new(std::f64::consts::PI, 30f64.to_radians(), (1.0f64 / 3600.0).to_radians(), 2048, 1536);
        let g = globe(Body::Moon, &proj, 30_000.0, -proj.fwd);
        let map = || Map::new(1024, 512, 3, vec![120; 1024 * 512 * 3], true, 1.0, 0.0);
        let lib = Library::from_maps(vec![(Body::Moon, Band::Vis, meta(1.0, 0.3), map()), (Body::Moon, Band::Radar, meta(1.0, 0.3), map()), (Body::Moon, Band::Elev, meta(1.0, 0.5), Map::new_wide(1024, 512, vec![30_000; 1024 * 512], 1.0, 0.0))]);
        let mut buf = vec![[0.0f32; 3]; 2048 * 1536];
        let mut times = Vec::new();
        for level in [1.0, 2.0] {
            lib.set_chaos(Chaos::new(level, 9));
            let t0 = std::time::Instant::now();
            paint(&g, &mut buf, &proj, &Look { lib: &lib, band: Band::Vis, extinction: 1.0 });
            let t1 = std::time::Instant::now();
            paint_active(&g, &mut buf, &proj, &lib, Active::Radar);
            let t2 = std::time::Instant::now();
            paint_thermal(&g, &mut buf, &proj, &lib);
            times.push(format!("level {}: lit {:.0} ms, radar {:.0} ms, thermal {:.0} ms", level, (t1 - t0).as_secs_f64() * 1e3, (t2 - t1).as_secs_f64() * 1e3, t2.elapsed().as_secs_f64() * 1e3));
        }
        // the same without maps (so without detail), and the detail alone, in one thread
        let bare = Library::from_maps(vec![]);
        let t0 = std::time::Instant::now();
        paint(&g, &mut buf, &proj, &Look { lib: &bare, band: Band::Vis, extinction: 1.0 });
        let t1 = std::time::Instant::now();
        paint_active(&g, &mut buf, &proj, &bare, Active::Radar);
        times.push(format!("no maps: lit {:.0} ms, radar {:.0} ms", (t1 - t0).as_secs_f64() * 1e3, t1.elapsed().as_secs_f64() * 1e3));
        let t0 = std::time::Instant::now();
        let n = 1_000_000;
        let sum: f32 = spread(n).into_iter().map(|p| detail(p, TAU / 1024.0, 1.0 / 30_000.0, Grain::Solid, 1, 0.5).0).sum();
        times.push(format!("detail alone: {:.0} ns a pixel ({})", t0.elapsed().as_secs_f64() * 1e9 / n as f64, sum));
        eprintln!("{}", times.join("\n"));
        assert!(buf.iter().all(|p| p[0].is_finite()));
    }
}
