//! Software 3D renderer. The terrain is marched column by column into a cylindrical (azimuth, elevation) G-buffer, which is
//! re-projected to a pinhole camera and shaded per pixel for the visible, low-light, near-infrared, thermal, ultraviolet,
//! radar and lidar cameras, the false-colour multispectrum and triple thermal pictures, and the 3D views of the elevation and
//! slope maps. Sky, clouds, stars, Phobos and Deimos come from `sky`, human-made objects from their part lists.

use crate::bodies::{Band, Library};
use crate::env::{thermal_solve, Env, ThermalParams};
use crate::globe;
use crate::mapview::{local_elevation_colour, slope_colour};
use crate::objects::{Material, Part};
use crate::rayobj;
use crate::sky::{craft_in_front, mix3, Craft, Projector, Rgb, SkyModel, CRAFT_RADIUS_M};
use crate::stars::{MilkyWay, StarCatalog};
use crate::terrain::*;
use crate::util::*;
use rayon::prelude::*;

/// Radius of Mars in the renderer: the ground far away sinks by `d^2 / 2R` below the straight line of sight.
pub const PLANET_R: f64 = 3_396_190.0;

/// How far a round planet has sunk the ground at the horizontal distance `d` from the camera below the straight line of
/// sight. The ground, what stands on it and the marks on it are all drawn that much lower, so that they keep together.
pub fn sag(d: f64) -> f64 {
    d * d / (2.0 * PLANET_R)
}

const MAX_GBUF_PIXELS: usize = 900_000;
const SUN_PENUMBRA: f64 = 0.009;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CamMode {
    Visible,
    LowLight,
    Nir,
    Thermal,
    Uv,
    Radar,
    Lidar,
    /// Red is the near infrared, green the visible light and blue the ultraviolet.
    Multispectrum,
    /// Red is the thermal camera, green the daytime and blue the night-time infrared mosaic of the orbiter THEMIS.
    ThermalTriple,
    /// The ground in the colours of the elevation map, lit from the north-west like it.
    Elevation3d,
    /// The ground in the colours of the slope map.
    Slope3d,
}

impl CamMode {
    /// In the order of the keys 1 to 9 and 0 (the last two share the 0) and of Tab.
    pub const ALL: [CamMode; 11] = [
        CamMode::Visible,
        CamMode::LowLight,
        CamMode::Nir,
        CamMode::Thermal,
        CamMode::Uv,
        CamMode::Radar,
        CamMode::Lidar,
        CamMode::Multispectrum,
        CamMode::ThermalTriple,
        CamMode::Elevation3d,
        CamMode::Slope3d,
    ];
    pub fn label(self) -> &'static str {
        match self {
            CamMode::Visible => "VISIBLE",
            CamMode::LowLight => "LOW LIGHT",
            CamMode::Nir => "NEAR IR",
            CamMode::Thermal => "THERMAL IR",
            CamMode::Uv => "ULTRAVIOLET",
            CamMode::Radar => "RADAR",
            CamMode::Lidar => "LIDAR",
            CamMode::Multispectrum => "MULTISPECTRUM",
            CamMode::ThermalTriple => "THERMAL TRIPLE",
            CamMode::Elevation3d => "3D ELEVATION",
            CamMode::Slope3d => "3D SLOPE",
        }
    }
    /// What the three colours of a false-colour mode stand for, red first.
    pub fn bands(self) -> Option<[&'static str; 3]> {
        match self {
            CamMode::Multispectrum => Some(["R NEAR IR", "G VISIBLE", "B ULTRAVIOLET"]),
            CamMode::ThermalTriple => Some(["R THERMAL", "G IR DAY", "B IR NIGHT"]),
            _ => None,
        }
    }
    /// The name on a button, at most nine characters.
    pub fn short_label(self) -> &'static str {
        match self {
            CamMode::Visible => "VISIBLE",
            CamMode::LowLight => "LOW LIGHT",
            CamMode::Nir => "NEAR IR",
            CamMode::Thermal => "THERMAL",
            CamMode::Uv => "UV",
            CamMode::Radar => "RADAR",
            CamMode::Lidar => "LIDAR",
            CamMode::Multispectrum => "MULTISPEC",
            CamMode::ThermalTriple => "THERMAL 3",
            CamMode::Elevation3d => "3D ELEV",
            CamMode::Slope3d => "3D SLOPE",
        }
    }
    pub fn next(self) -> CamMode {
        let i = Self::ALL.iter().position(|m| *m == self).unwrap_or(0);
        Self::ALL[(i + 1) % Self::ALL.len()]
    }
    pub fn prev(self) -> CamMode {
        let i = Self::ALL.iter().position(|m| *m == self).unwrap_or(0);
        Self::ALL[(i + Self::ALL.len() - 1) % Self::ALL.len()]
    }
    /// The modes that show reflected light, and with it the stars, the planets and the Sun.
    pub fn is_light(self) -> bool {
        matches!(self, CamMode::Visible | CamMode::LowLight | CamMode::Nir | CamMode::Uv | CamMode::Multispectrum)
    }
    /// The two 3D views of the map layers: no sky, no weather, no pebbles, one fixed light.
    pub fn is_analysis(self) -> bool {
        matches!(self, CamMode::Elevation3d | CamMode::Slope3d)
    }
}

/// Exposure gain that brings the mean scene level to mid-grey; the long-exposure cameras may go much further.
pub fn auto_gain(sky: &SkyModel, mode: CamMode) -> f32 {
    // deep night: the exposure stops rising so the airglow stays dark and stars stand out against it
    let cap = 0.012 / NIGHT_SKY_RADIANCE;
    let g = 0.25 / sky.meter();
    match mode {
        // the sky must not be blown out in twilight, where the exposure meter (which looks at the ground) asks for far too much
        CamMode::LowLight => (g * 4.0).min(cap * 5.0).min(0.6 / sky.peak_radiance().max(1e-9)).clamp(1e-6, 6e5),
        _ => g.min(cap).min(sky.sky_exposure()).clamp(1e-6, 3e4),
    }
}

/// The exposure of the sky alone, as if no ground were in the picture (two exposures): the sky half way up at its display
/// level, and never more than the dark night allows (the airglow stays dark, the stars stand out).
pub fn sky_only_gain(sky: &SkyModel, mode: CamMode) -> f32 {
    let cap = 0.012 / NIGHT_SKY_RADIANCE;
    match mode {
        CamMode::LowLight => (cap * 5.0).min(0.6 / sky.peak_radiance().max(1e-9)).clamp(1e-6, 6e5),
        _ => cap.min(sky.sky_exposure()).clamp(1e-6, 3e4),
    }
}

/// Radiance (cd/m^2) of the airglow sky overhead on a moonless night.
pub(crate) const NIGHT_SKY_RADIANCE: f32 = 3.2e-5;

#[derive(Clone, Copy, Debug)]
pub struct Camera {
    pub x: f64,
    pub y: f64,
    /// Eye altitude, same datum as the terrain heights.
    pub z: f64,
    /// Clockwise from north, radians.
    pub yaw: f64,
    pub pitch: f64,
    /// Horizontal field of view.
    pub fov: f64,
}

/// A human-made object placed in the local world.
pub struct ObjInst<'a> {
    pub parts: &'a [Part],
    pub x: f64,
    pub y: f64,
    pub z: f64,
    /// Clockwise from north, radians.
    pub heading: f64,
    /// 0 clean .. 1 buried in dust.
    pub dust: f32,
    /// Still powered (warm).
    pub warm: bool,
}

/// Per-pixel temperature of the ground for the thermal camera.
pub struct ThermalLut {
    grid: [[f32; 5]; 5],
    shift: f32,
    pub t_air: f32,
    pub t_lo: f32,
    pub t_hi: f32,
}

const ALB_G: [f32; 5] = [0.08, 0.15, 0.22, 0.30, 0.40];
const TI_G: [f32; 5] = [60.0, 130.0, 250.0, 430.0, 700.0];

fn grid_pos(g: &[f32; 5], v: f32) -> (usize, f32) {
    let v = v.clamp(g[0], g[4]);
    let mut i = 0;
    while i < 3 && v > g[i + 1] {
        i += 1;
    }
    (i, (v - g[i]) / (g[i + 1] - g[i]))
}

impl ThermalLut {
    /// `anchor` = (albedo, thermal inertia, measured temperature in K) of the ground under the rover: the table is
    /// shifted so that this ground reads exactly the sensor value.
    #[allow(clippy::too_many_arguments)]
    pub fn new(lat_deg: f64, decl: f64, r_au: f64, tau: f64, pressure: f64, hour_now: f64, t_air_k: f32, anchor: Option<(f32, f32, f32)>) -> ThermalLut {
        let mut grid = [[0.0f32; 5]; 5];
        for (i, &a) in ALB_G.iter().enumerate() {
            for (j, &ti) in TI_G.iter().enumerate() {
                grid[i][j] = thermal_solve(&ThermalParams { lat_deg, decl, r_au, tau, albedo: a as f64, ti: ti as f64, pressure, hour_now, ice: 0.0 }).t_now;
            }
        }
        let mut lut = ThermalLut { grid, shift: 0.0, t_air: t_air_k, t_lo: 0.0, t_hi: 0.0 };
        if let Some((a, ti, t)) = anchor {
            lut.shift = t - lut.raw(a, ti);
        }
        // display range: the spread of ordinary ground (albedo 0.12..0.32, inertia 100..500) plus some headroom
        let (mut lo, mut hi) = (f32::MAX, f32::MIN);
        for a in [0.12f32, 0.32] {
            for ti in [100.0f32, 500.0] {
                let v = lut.at(a, ti);
                lo = lo.min(v);
                hi = hi.max(v);
            }
        }
        let mid = 0.5 * (lo + hi);
        let half = (0.5 * (hi - lo) * 1.3).max(8.0) + 4.0;
        lut.t_lo = mid - half;
        lut.t_hi = mid + half;
        lut
    }

    fn raw(&self, albedo: f32, ti: f32) -> f32 {
        let (i, fa) = grid_pos(&ALB_G, albedo);
        let (j, ft) = grid_pos(&TI_G, ti);
        let g = &self.grid;
        lerp(lerp(g[i][j], g[i][j + 1], ft), lerp(g[i + 1][j], g[i + 1][j + 1], ft), fa)
    }

    pub fn at(&self, albedo: f32, ti: f32) -> f32 {
        self.raw(albedo, ti) + self.shift
    }
}

pub struct Scene<'a> {
    pub terrain: &'a Terrain,
    pub sky: &'a SkyModel,
    pub stars: Option<&'a StarCatalog>,
    pub milky: Option<&'a MilkyWay>,
    pub objects: &'a [ObjInst<'a>],
    pub env: &'a Env,
    pub thermal: &'a ThermalLut,
    /// Metres (east, north) the wind has carried the clouds since the game began.
    pub cloud_shift: (f64, f64),
    /// The relay orbiters above the horizon, drawn as black spheres (`draw_crafts`); the sky model is too old for them by
    /// the time they have moved.
    pub crafts: Vec<Craft>,
    /// The maps of the Sun, the planets and their moons: with them, a body that the camera magnifies into a disc shows its
    /// surface; without them (`None`) it stays the plain disc or point of light of the sky model.
    pub bodies: Option<&'a Library>,
}

#[derive(Clone, Copy, Debug)]
pub struct Settings {
    pub w: usize,
    pub h: usize,
    pub mode: CamMode,
    pub gain: f32,
    /// Changes every frame: seeds the sensor noise of the radar speckle.
    pub frame: u32,
    /// How much of the speckle of the radar the picture gets (`radio::noise` of the radio level): 0 none, the backscatter
    /// as the data have it; 1 the four looks of a real radar, other in every frame.
    pub speckle: f32,
    pub max_range: f64,
    /// Two exposures in one picture (X on the camera page; on at first for the orbiters, off for the rover): the sky is
    /// exposed as if the planet were not in the picture (its own meter and the body the camera is pointed at) and the
    /// planet in its own exposure, as it is with one. Off, the picture is what it always was.
    pub two_exposures: bool,
}

pub struct Image {
    pub w: usize,
    pub h: usize,
    /// RGB bytes, row by row.
    pub rgb: Vec<u8>,
    /// Slant range of the nearest surface per pixel; infinite for the sky.
    pub depth: Vec<f32>,
    /// The mode the picture was made in.
    pub mode: CamMode,
    /// The elevations (m) that the colours of the ground in a 3D elevation picture are spread over (None when it shows none).
    pub range: Option<(f32, f32)>,
    /// The bodies whose discs a 3D elevation picture shows, each in the colours of its own heights, and those heights (m)
    /// (`globe::elevation_scales`).
    pub body_ranges: Vec<(&'static str, (f32, f32))>,
}

// ---------------------------------------------------------------------------------------------
// terrain access across the clipmap levels

struct TView<'a> {
    lv: &'a [Level],
}

impl TView<'_> {
    /// Finest usable level for a point at camera distance `d`, and the weight of the next coarser level (cross-fade).
    #[inline]
    fn pick(&self, x: f64, y: f64, d: f64) -> (usize, f32) {
        let mut k = Terrain::level_for_distance(d);
        let mut t = 0.0f32;
        if k + 1 < LEVELS {
            let b = USE_CELLS * CELL0 * (1u64 << k) as f64;
            let u = ((d - 0.8 * b) / (0.2 * b)).clamp(0.0, 1.0);
            t = (u * u * (3.0 - 2.0 * u)) as f32;
        }
        while k < LEVELS - 1 && !self.lv[k].covers(x, y) {
            k += 1;
            t = 0.0;
        }
        if t > 0.0 && !self.lv[k + 1].covers(x, y) {
            t = 0.0;
        }
        (k, t)
    }

    #[inline]
    fn height(&self, x: f64, y: f64, d: f64) -> f32 {
        let (k, t) = self.pick(x, y, d);
        let h0 = self.lv[k].height(x, y);
        if t > 0.0 {
            lerp(h0, self.lv[k + 1].height(x, y), t)
        } else {
            h0
        }
    }

    fn sample(&self, x: f64, y: f64, d: f64) -> (Sample, f64) {
        let (k, t) = self.pick(x, y, d);
        let a = self.lv[k].sample(x, y);
        if t <= 0.0 {
            return (a, self.lv[k].cell);
        }
        let b = self.lv[k + 1].sample(x, y);
        let mut s = a;
        s.h = lerp(a.h, b.h, t);
        for c in 0..3 {
            s.albedo[c] = lerp(a.albedo[c], b.albedo[c], t);
        }
        s.ti = lerp(a.ti, b.ti, t);
        s.rough = lerp(a.rough, b.rough, t);
        s.rock = lerp(a.rock, b.rock, t);
        s.dust = lerp(a.dust, b.dust, t);
        (s, self.lv[k].cell)
    }
}

// ---------------------------------------------------------------------------------------------
// G-buffer

#[derive(Clone, Copy)]
struct GPix {
    /// Slant range, negative for sky.
    depth: f32,
    n: [f32; 3],
    shadow: f32,
    alb: [f32; 3],
    ti: f32,
    rough: f32,
    rock: f32,
    /// Elevation of the ground (m).
    h: f32,
}

const SKY_PIX: GPix = GPix { depth: -1.0, n: [0.0, 0.0, 1.0], shadow: 1.0, alb: [0.0; 3], ti: 0.0, rough: 0.0, rock: 0.0, h: 0.0 };

struct GGeo {
    a_lo: f64,
    e_hi: f64,
    da: f64,
    gw: usize,
    gh: usize,
    full: bool,
}

fn wrap_pi(a: f64) -> f64 {
    let t = (a + std::f64::consts::PI).rem_euclid(TAU);
    t - std::f64::consts::PI
}

impl GGeo {
    fn new(p: &Projector, yaw: f64) -> GGeo {
        let (w, h) = (p.w as f64, p.h as f64);
        let (mut a_min, mut a_max, mut e_min, mut e_max) = (f64::MAX, f64::MIN, f64::MAX, f64::MIN);
        let n = 24;
        for i in 0..=n {
            let t = i as f64 / n as f64;
            for (x, y) in [(t * w, 0.0), (t * w, h), (0.0, t * h), (w, t * h)] {
                let d = p.dir(x, y);
                let a = wrap_pi(d.x.atan2(d.y) - yaw);
                let e = d.z.clamp(-1.0, 1.0).asin();
                a_min = a_min.min(a);
                a_max = a_max.max(a);
                e_min = e_min.min(e);
                e_max = e_max.max(e);
            }
        }
        let inside = |d: V3| p.project(d).is_some_and(|(x, y)| x >= 0.0 && x <= w && y >= 0.0 && y <= h);
        let zenith = inside(V3::new(0.0, 0.0, 1.0));
        let nadir = inside(V3::new(0.0, 0.0, -1.0));
        if zenith {
            e_max = std::f64::consts::FRAC_PI_2;
        }
        if nadir {
            e_min = -std::f64::consts::FRAC_PI_2;
        }
        let full = zenith || nadir || a_max - a_min > 3.0;
        let mut da = 0.9 / p.f;
        let margin = |da: f64| 3.0 * da;
        loop {
            let (a_lo, a_hi) = if full { (-std::f64::consts::PI, std::f64::consts::PI) } else { (a_min - margin(da), a_max + margin(da)) };
            let e_hi = (e_max + margin(da)).min(std::f64::consts::FRAC_PI_2);
            let e_lo = (e_min - margin(da)).max(-std::f64::consts::FRAC_PI_2);
            let gw = ((a_hi - a_lo) / da).ceil() as usize;
            let gh = ((e_hi - e_lo) / da).ceil() as usize;
            if gw * gh <= MAX_GBUF_PIXELS {
                return GGeo { a_lo, e_hi, da, gw: gw.max(2), gh: gh.max(2), full };
            }
            da *= 1.12;
        }
    }

    /// Whether the sky is what a direction looks at in the ground grid `g` made for a camera that looks towards `yaw` (the
    /// grid cell that holds it is not ground).
    fn sees_sky(&self, g: &[GPix], yaw: f64, dir: V3) -> bool {
        let az = wrap_pi(dir.x.atan2(dir.y) - yaw);
        let el = dir.z.clamp(-1.0, 1.0).asin();
        let x = ((az - self.a_lo) / self.da - 0.5).round() as i64;
        // above and below the grid the nearest row stands in (see `Frame::lookup`)
        let y = (((self.e_hi - el) / self.da - 0.5).round() as i64).clamp(0, self.gh as i64 - 1);
        let x = if self.full { x.rem_euclid(self.gw as i64) } else { x };
        x < 0 || x >= self.gw as i64 || g[x as usize * self.gh + y as usize].depth < 0.0
    }
}

struct March<'a> {
    tv: TView<'a>,
    cam: Camera,
    sun_up: bool,
    /// A 3D view of a map layer: the ground is as smooth as the map, without the pebbles that the pixels could resolve.
    plain: bool,
    sun_h: (f64, f64),
    sun_tan: f64,
    ceiling: f64,
    max_range: f64,
    geo: &'a GGeo,
}

impl March<'_> {
    fn column(&self, az: f64, col: &mut [GPix]) {
        let g = self.geo;
        let (sa, ca) = az.sin_cos();
        let (cx, cy, eye) = (self.cam.x, self.cam.y, self.cam.z);
        let mut r_top = g.gh as i64;
        let mut d = 0.3f64;
        let mut prev: Option<(f64, f64, f64)> = None;
        while d < self.max_range && r_top > 0 {
            let (x, y) = (cx + sa * d, cy + ca * d);
            let h = self.tv.height(x, y, d) as f64;
            let el = (h - eye - sag(d)).atan2(d);
            let r_new = (((g.e_hi - el) / g.da - 0.5).ceil() as i64).clamp(0, g.gh as i64);
            if r_new < r_top {
                for r in r_new..r_top {
                    let elr = g.e_hi - (r as f64 + 0.5) * g.da;
                    let (dr, hr) = match prev {
                        Some((pd, pel, ph)) => {
                            let den = el - pel;
                            let t = if den.abs() < 1e-12 { 1.0 } else { ((elr - pel) / den).clamp(0.0, 1.0) };
                            (pd + t * (d - pd), ph + t * (h - ph))
                        }
                        None => (d, h),
                    };
                    col[r as usize] = self.shade(sa, ca, dr, hr);
                }
                r_top = r_new;
            }
            prev = Some((d, el, h));
            let (k, _) = self.tv.pick(x, y, d);
            d += (0.6 * self.tv.lv[k].cell).max(0.002 * d);
            let el_top = g.e_hi - r_top as f64 * g.da;
            if (self.ceiling - eye).atan2(d) < el_top {
                break;
            }
        }
    }

    /// Surface attributes at ground distance `d` along an azimuth.
    fn shade(&self, sa: f64, ca: f64, d: f64, h_seg: f64) -> GPix {
        let (x, y) = (self.cam.x + sa * d, self.cam.y + ca * d);
        let (gx0, gy0) = (x, y);
        let (s, cell) = self.tv.sample(x, y, d);
        let e = cell.max(0.1);
        let hx = (self.tv.height(x + e, y, d) - self.tv.height(x - e, y, d)) as f64 / (2.0 * e);
        let hy = (self.tv.height(x, y + e, d) - self.tv.height(x, y - e, d)) as f64 / (2.0 * e);
        let (mut gx, mut gy) = (hx, hy);
        let mut alb = s.albedo;
        // sub-cell pebbles and grain, faded out where a pixel cannot resolve them
        let px_m = (d * self.geo.da).max(1e-4);
        // the noise is anchored in 3D so steep faces do not smear into vertical streaks
        let (x, y) = (x + 1.3 * h_seg, y + 0.9 * h_seg);
        if px_m < 0.25 && !self.plain {
            let strength = 0.35 + 0.5 * (s.rock + s.rough / 255.0).min(1.0);
            let mut dv = 0.0f32;
            for (i, lam) in [0.035f64, 0.11, 0.35].into_iter().enumerate() {
                let fade = smoothstep(0.8, 2.5, (lam / px_m) as f32);
                if fade <= 0.0 {
                    continue;
                }
                let seed = 0xA11 + i as u32 * 31;
                let step = lam * 0.25;
                let v0 = vnoise(x / lam, y / lam, seed);
                let vx = vnoise((x + step) / lam, y / lam, seed);
                let vy = vnoise(x / lam, (y + step) / lam, seed);
                let amp = (strength * fade) as f64 * 0.32;
                gx += amp * ((vx - v0) / 0.25) as f64;
                gy += amp * ((vy - v0) / 0.25) as f64;
                dv += 0.22 * fade * (v0 - 0.5);
            }
            for a in alb.iter_mut() {
                *a *= 1.0 + dv;
            }
        }
        let inv = 1.0 / (gx * gx + gy * gy + 1.0).sqrt();
        let n = [(-gx * inv) as f32, (-gy * inv) as f32, inv as f32];
        let shadow = if self.sun_up { self.shadow(gx0, gy0, s.h as f64 + 0.01, n, cell) } else { 0.0 };
        let eye_dz = h_seg - self.cam.z;
        GPix { depth: (d * d + eye_dz * eye_dz).sqrt() as f32, n, shadow, alb, ti: s.ti, rough: s.rough, rock: s.rock, h: h_seg as f32 }
    }

    /// Soft shadow of the terrain towards the Sun: 1 lit, 0 in shadow.
    fn shadow(&self, x: f64, y: f64, z: f64, n: [f32; 3], cell: f64) -> f32 {
        let (hx, hy) = self.sun_h;
        // a surface turned away from the Sun is dark whatever lies beyond
        if n[0] as f64 * hx + n[1] as f64 * hy + n[2] as f64 * self.sun_tan < 0.0 {
            return 0.0;
        }
        let mut t = (0.7 * cell).max(0.05);
        let mut occl = 0.0f32;
        let (cx, cy) = (self.cam.x, self.cam.y);
        for _ in 0..40 {
            let (qx, qy) = (x + hx * t, y + hy * t);
            let zr = z + self.sun_tan * t;
            if zr > self.ceiling {
                break;
            }
            let dcam = (qx - cx).hypot(qy - cy);
            let hh = self.tv.height(qx, qy, dcam) as f64;
            let o = (0.5 + (hh - zr) / (2.0 * SUN_PENUMBRA * t + 0.02)).clamp(0.0, 1.0) as f32;
            if o > occl {
                occl = o;
                if occl >= 1.0 {
                    break;
                }
            }
            let (k, _) = self.tv.pick(qx, qy, dcam);
            t += (0.5 * self.tv.lv[k].cell).max(0.28 * t);
            if t > 4000.0 {
                break;
            }
        }
        1.0 - occl
    }
}

// ---------------------------------------------------------------------------------------------
// final pixels

#[derive(Clone, Copy)]
struct Hit {
    depth: f32,
    n: [f32; 3],
    shadow: f32,
    alb: [f32; 3],
    ti: f32,
    rough: f32,
    rock: f32,
    h: f32,
}

struct Visible {
    obj: usize,
    x0: i64,
    x1: i64,
    y0: i64,
    y1: i64,
    /// Centre of the bounding sphere relative to the camera.
    rel: V3,
    rad: f64,
}

/// Where the ray of the pixel (i, j) in the direction `dir` meets the object of `v`, with the object's front and left.
fn cast_visible(objects: &[ObjInst], v: &Visible, dir: V3, i: i64, j: i64) -> Option<(rayobj::Hit, V3, V3)> {
    if i < v.x0 || i > v.x1 || j < v.y0 || j > v.y1 {
        return None;
    }
    // quick reject against the bounding sphere
    if !ray_may_hit(dir, v.rel, v.rad) {
        return None;
    }
    let ob = &objects[v.obj];
    let (sh, ch) = ob.heading.sin_cos();
    let fwd = V3::new(sh, ch, 0.0);
    let left = V3::new(-ch, sh, 0.0);
    // the camera as the object sees it: the object has sunk with the ground (the same `rel` as its sphere has)
    let rel = V3::new(-v.rel.x, -v.rel.y, -v.rel.z);
    let o = [rel.dot(fwd) as f32, rel.dot(left) as f32, rel.z as f32];
    let d = [dir.dot(fwd) as f32, dir.dot(left) as f32, dir.z as f32];
    rayobj::cast(ob.parts, o, d).map(|hit| (hit, fwd, left))
}

struct Frame<'a> {
    scene: &'a Scene<'a>,
    cam: &'a Camera,
    set: &'a Settings,
    proj: &'a Projector,
    geo: &'a GGeo,
    g: &'a [GPix],
    bodies: &'a [Rgb],
    /// The thermal camera's picture of the discs of the bodies: temperature, and what the day and the night side show, in K;
    /// empty when there is none (a pixel with 0 K is no body).
    tbodies: &'a [[f32; 3]],
    /// What the radar, the lidar and the 3D views make of the discs of the bodies (`globe::paint_active`); NaN where there is
    /// no body, empty when there is none.
    abodies: &'a [[f32; 3]],
    /// The temperatures (K) that the thermal camera's display runs from and to: the range of the ground of Mars, or that of the
    /// body that it is pointed at.
    t_range: (f32, f32),
    vis: &'a [Visible],
    beta: f64,
    stars_on: bool,
    /// The detailed maps of the sky behind the stars in the band of the picture (`skymaps`), when it needs them.
    deep: Option<&'a crate::skymaps::View<'a>>,
    /// The elevations that the colours of the 3D elevation view are spread over.
    elev: (f32, f32),
    /// What the light of the ground and the objects is multiplied by to be shown at the exposure of the sky: their own
    /// exposure over that of the sky with two exposures, else 1.
    ground_k: f32,
}

#[inline]
pub(crate) fn lum(c: Rgb) -> f32 {
    0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
}

/// The speckle of a radar at a pixel, about 1 on average: the mean of four looks, other in every frame, `strength` of it
/// (0 none: exactly 1).
pub(crate) fn speckle(strength: f32, frame: u32, i: usize, j: usize) -> f32 {
    if strength <= 0.0 {
        return 1.0;
    }
    let mut sp = 0.0f32;
    for look in 0..4u32 {
        // a seed of its own for every look of every frame (frame * 7 ^ look gave some frames the same four looks)
        sp -= hash2f(i as i64, j as i64, frame.wrapping_mul(4).wrapping_add(look) ^ 0x5EC1E).max(1e-4).ln();
    }
    1.0 + strength.min(1.0) * (sp / 4.0 - 1.0)
}

#[inline]
/// What the radar shows of the sky, where no echo comes back: the noise of the radio sky of temperature `kelvin` (from
/// about 15 K far from the Milky Way to some hundreds towards its centre and on the strongest radio sources), faint green
/// on a logarithmic scale; the darkest where it is not known (0).
pub fn radio_sky(kelvin: f32) -> Rgb {
    if kelvin <= 0.0 {
        return [0.0, 0.02, 0.0];
    }
    let y = 0.03 + 0.37 * ((kelvin.log10() - 1.0) / 2.0).clamp(0.0, 1.0);
    [0.2 * y, y, 0.35 * y]
}

pub(crate) fn tone(v: f32) -> f32 {
    let v = v.max(0.0);
    (v / (1.0 + v)).powf(1.0 / 2.2)
}

pub(crate) fn ironbow(t: f32) -> Rgb {
    const STOPS: [(f32, [f32; 3]); 7] = [
        (0.00, [0.0, 0.0, 0.02]),
        (0.18, [0.12, 0.0, 0.45]),
        (0.38, [0.65, 0.0, 0.50]),
        (0.55, [0.95, 0.15, 0.15]),
        (0.72, [1.0, 0.55, 0.0]),
        (0.88, [1.0, 0.92, 0.2]),
        (1.00, [1.0, 1.0, 0.95]),
    ];
    let t = t.clamp(0.0, 1.0);
    for w in STOPS.windows(2) {
        if t <= w[1].0 {
            let f = (t - w[0].0) / (w[1].0 - w[0].0);
            return mix3(w[0].1, w[1].1, f);
        }
    }
    STOPS[6].1
}

pub(crate) fn rainbow(t: f32) -> Rgb {
    let t = t.rem_euclid(1.0) * 5.0;
    let (i, f) = (t.floor() as i32, t - t.floor());
    match i {
        0 => [1.0, f, 0.0],
        1 => [1.0 - f, 1.0, 0.0],
        2 => [0.0, 1.0, f],
        3 => [0.0, 1.0 - f, 1.0],
        _ => [f, 0.0, 1.0],
    }
}

/// The direction towards the light of the 3D views of the map layers: the light of the elevation map, from the north-west
/// and 38 degrees up (east, north, up).
const ANALYSIS_LIGHT: [f32; 3] = [-0.557_196, 0.557_196, 0.615_661];

/// How bright that light makes a surface of the normal `n`, as the elevation map shades its relief: 1.2 for flat ground.
pub(crate) fn hillshade(n: [f32; 3]) -> f32 {
    let l = ANALYSIS_LIGHT;
    let dot = n[0] * l[0] + n[1] * l[1] + n[2] * l[2];
    (0.45 + 0.75 * (dot / l[2]).clamp(0.0, 1.6)).clamp(0.25, 1.4)
}

/// The lidar's colour of a body (`globe::paint_active`): its depth behind its nearest point in the colours of range, shaded
/// by how squarely each point is seen.
pub(crate) fn lidar_body(v: [f32; 3]) -> Rgb {
    let c = rainbow(0.78 * v[0].clamp(0.0, 1.0));
    let s = 0.25 + 0.75 * v[1].clamp(0.0, 1.0);
    [c[0] * s, c[1] * s, c[2] * s]
}

/// The kind of picture `globe::paint_active` makes of the bodies for a mode that does not take the light of the Sun.
pub(crate) fn active_of(mode: CamMode) -> Option<globe::Active> {
    match mode {
        CamMode::Radar => Some(globe::Active::Radar),
        CamMode::Lidar => Some(globe::Active::Lidar),
        CamMode::Elevation3d => Some(globe::Active::Elevation),
        CamMode::Slope3d => Some(globe::Active::Slope),
        _ => None,
    }
}

/// The sky behind a 3D view of a map layer: a plain dark one, a little lighter at the horizon.
pub(crate) fn analysis_sky(dir: V3) -> [f32; 3] {
    mix3([0.17, 0.18, 0.22], [0.03, 0.04, 0.07], (dir.z.max(0.0) as f32).sqrt())
}

/// The elevations between which the colours of the 3D elevation view are spread: from the 2nd to the 98th percentile of the
/// ground in the buffer, so that one far peak does not use up the colours the ground around the rover needs (what lies
/// beyond them has the colour of the end), and 2 m at least.
fn elevation_range(g: &[GPix]) -> (f32, f32) {
    let mut v: Vec<f32> = g.iter().step_by(5).filter(|p| p.depth >= 0.0).map(|p| p.h).collect();
    if v.len() < 2 {
        return (0.0, 2.0);
    }
    let at = |q: f64| ((v.len() - 1) as f64 * q).round() as usize;
    let (i_lo, i_hi) = (at(0.02), at(0.98));
    v.select_nth_unstable_by(i_lo, f32::total_cmp);
    let lo = v[i_lo];
    v.select_nth_unstable_by(i_hi, f32::total_cmp);
    let hi = v[i_hi];
    let mid = 0.5 * (lo + hi);
    let half = (0.5 * (hi - lo)).max(1.0);
    (mid - half, mid + half)
}

impl Frame<'_> {
    /// Nearest-cell attributes blended by the bilinear weights; coverage tells how much of the pixel is ground.
    fn lookup(&self, dir: V3) -> (Option<Hit>, f32) {
        let g = self.geo;
        let az = wrap_pi(dir.x.atan2(dir.y) - self.cam.yaw);
        let el = dir.z.clamp(-1.0, 1.0).asin();
        let fx = (az - g.a_lo) / g.da - 0.5;
        let fy = (g.e_hi - el) / g.da - 0.5;
        let (x0, y0) = (fx.floor(), fy.floor());
        let (tx, ty) = ((fx - x0) as f32, (fy - y0) as f32);
        let (x0, y0) = (x0 as i64, y0 as i64);
        let idx = |x: i64, y: i64| -> Option<usize> {
            let x = if g.full { x.rem_euclid(g.gw as i64) } else { x };
            if x < 0 || x >= g.gw as i64 {
                return None;
            }
            // above and below the buffer the nearest row stands in
            let y = y.clamp(0, g.gh as i64 - 1);
            Some(x as usize * g.gh + y as usize)
        };
        let w = [(1.0 - tx) * (1.0 - ty), tx * (1.0 - ty), (1.0 - tx) * ty, tx * ty];
        let pts = [(x0, y0), (x0 + 1, y0), (x0, y0 + 1), (x0 + 1, y0 + 1)];
        let mut px = [None; 4];
        let mut best = (0.0f32, usize::MAX);
        let mut cover = 0.0f32;
        for (i, (x, y)) in pts.iter().enumerate() {
            if let Some(k) = idx(*x, *y) {
                let p = &self.g[k];
                if p.depth >= 0.0 {
                    px[i] = Some(p);
                    cover += w[i];
                    if w[i] > best.0 {
                        best = (w[i], i);
                    }
                }
            }
        }
        if best.1 == usize::MAX || cover < 0.01 {
            return (None, 0.0);
        }
        let reference = px[best.1].unwrap().depth;
        let mut acc = Hit { depth: 0.0, n: [0.0; 3], shadow: 0.0, alb: [0.0; 3], ti: 0.0, rough: 0.0, rock: 0.0, h: 0.0 };
        let mut wsum = 0.0f32;
        for i in 0..4 {
            let Some(p) = px[i] else { continue };
            if (p.depth - reference).abs() > 0.12 * reference + 0.4 {
                continue;
            }
            let wi = w[i];
            wsum += wi;
            acc.depth += p.depth * wi;
            for (n, pn) in acc.n.iter_mut().zip(p.n) {
                *n += pn * wi;
            }
            for (a, pa) in acc.alb.iter_mut().zip(p.alb) {
                *a += pa * wi;
            }
            acc.shadow += p.shadow * wi;
            acc.ti += p.ti * wi;
            acc.rough += p.rough * wi;
            acc.rock += p.rock * wi;
            acc.h += p.h * wi;
        }
        let k = 1.0 / wsum.max(1e-6);
        acc.depth *= k;
        acc.shadow *= k;
        acc.ti *= k;
        acc.rough *= k;
        acc.rock *= k;
        acc.h *= k;
        for v in acc.n.iter_mut().chain(acc.alb.iter_mut()) {
            *v *= k;
        }
        let nl = (acc.n[0] * acc.n[0] + acc.n[1] * acc.n[1] + acc.n[2] * acc.n[2]).sqrt().max(1e-6);
        for v in &mut acc.n {
            *v /= nl;
        }
        (Some(acc), cover.min(1.0))
    }

    fn light_albedo(&self, a: [f32; 3]) -> [f32; 3] {
        match self.set.mode {
            CamMode::Nir => {
                let r = (1.35 * a[0]).min(0.9);
                [r, r, r]
            }
            CamMode::Uv => {
                let u = (0.28 * a[2] + 0.02).min(0.5);
                [u, u, u]
            }
            _ => a,
        }
    }

    /// Radiance of lit ground (cd/m^2) with aerial perspective.
    fn ground_light(&self, h: &Hit, dir: V3, albedo: [f32; 3], extra_dir: f32) -> Rgb {
        let sky = self.scene.sky;
        let n = V3::new(h.n[0] as f64, h.n[1] as f64, h.n[2] as f64);
        let cs = (n.dot(sky.sun) as f32).max(0.0) * h.shadow * extra_dir;
        let vis = 0.5 + 0.5 * h.n[2];
        let (sl, kl) = (sky.sun_light(), sky.sky_light());
        let bounce = sky.lux_total * 0.04 * (1.0 - vis);
        let mut l = [0.0f32; 3];
        for c in 0..3 {
            let e = sl[c] * cs + kl[c] * vis + bounce * sky.dif_col[c];
            l[c] = albedo[c] / std::f32::consts::PI * e;
        }
        // aerial perspective: the air in between glows with sky light
        let tr = (-self.beta * h.depth as f64).exp() as f32;
        let air = self.sky_atm(V3::new(dir.x, dir.y, dir.z.max(0.0)));
        for c in 0..3 {
            l[c] = l[c] * tr + air[c] * (1.0 - tr) * 0.85;
        }
        l
    }

    fn sky_atm(&self, d: V3) -> Rgb {
        let r = self.scene.sky.radiance(d);
        match self.set.mode {
            CamMode::Nir => {
                let y = lum(r) * 0.33;
                [y, y, y]
            }
            CamMode::Uv => {
                let y = lum(r) * 1.7;
                [y * 0.8, y * 0.9, y]
            }
            _ => r,
        }
    }

    fn sky_pixel(&self, dir: V3, idx: usize) -> Rgb {
        let sky = self.scene.sky;
        let mut l = self.sky_atm(dir);
        if self.stars_on && dir.z > -0.1 {
            if let Some(mw) = self.scene.milky {
                let m = sky.milky_way_in(mw, self.deep, dir);
                for c in 0..3 {
                    l[c] += m[c];
                }
            }
        }
        let b = self.bodies[idx];
        for c in 0..3 {
            l[c] += b[c];
        }
        let depth = sky.cloud_depth(dir, self.scene.cloud_shift);
        if depth > 0.003 {
            let tc = (-depth).exp();
            let mut cl = sky.cloud_radiance(dir);
            if self.set.mode == CamMode::Nir {
                let y = lum(cl) * 0.8;
                cl = [y, y, y];
            } else if self.set.mode == CamMode::Uv {
                let y = lum(cl) * 0.7;
                cl = [y * 0.8, y * 0.9, y];
            }
            for c in 0..3 {
                l[c] = l[c] * tc + cl[c] * (1.0 - tc);
            }
        }
        l
    }

    /// The temperature (K) of the ground that the thermal camera sees.
    fn thermal_ground(&self, h: &Hit) -> f32 {
        let sky = self.scene.sky;
        let lut = self.scene.thermal;
        let a = (lum(h.alb) * 1.15).clamp(0.05, 0.45);
        let t0 = lut.at(a, h.ti.max(40.0));
        let t = if sky.sun_el > 0.0 {
            let n = V3::new(h.n[0] as f64, h.n[1] as f64, h.n[2] as f64);
            let flat = (sky.sun.z as f32).max(0.15);
            let q = ((n.dot(sky.sun) as f32).max(0.0) * h.shadow / flat).clamp(0.0, 1.6);
            lut.t_air + (t0 - lut.t_air) * (0.35 + 0.65 * q)
        } else {
            t0
        };
        // frost holds the ground at its freezing point whatever the Sun does
        let c = self.frost_cover(h);
        if c > 0.0 {
            lerp(t, crate::env::frost_point_k(self.scene.env.pressure_pa as f64) as f32, c)
        } else {
            t
        }
    }

    /// How much of the ground at a hit is under frost. The season gives the place a share of frost (`Env::ice_cover`);
    /// it is lost first where the Sun faces the ground, on rock and on the darkest ground, and held longest on flat, shaded,
    /// bright, fine ground, so that a thin slab is patchy and a thick one covers everything.
    fn frost_cover(&self, h: &Hit) -> f32 {
        let base = self.scene.env.ice_cover;
        if base <= 0.0 {
            return 0.0;
        }
        let sun = self.scene.sky.sun;
        let facing = if sun.z > 0.0 { ((h.n[0] as f64 * sun.x + h.n[1] as f64 * sun.y + h.n[2] as f64 * sun.z) / sun.z.max(0.1)).clamp(0.0, 1.0) as f32 } else { 0.0 };
        let dark = (1.0 - lum(h.alb) / 0.3).clamp(0.0, 1.0);
        let keeps = (0.3 + 0.3 * (1.0 - facing) + 0.25 * (1.0 - h.rock.min(1.0)) + 0.15 * (1.0 - dark)).clamp(0.0, 1.0);
        let need = 0.85 * (1.0 - keeps);
        smoothstep(need - 0.12, need + 0.12, base)
    }

    /// The albedo of the ground at a hit with its frost.
    fn frosted(&self, h: &Hit) -> [f32; 3] {
        let c = self.frost_cover(h);
        if c <= 0.0 {
            return h.alb;
        }
        let f = crate::polar::FROST_RGB;
        [lerp(h.alb[0], f[0], c), lerp(h.alb[1], f[1], c), lerp(h.alb[2], f[2], c)]
    }

    /// The temperature (K) of the sky that the thermal camera sees.
    fn thermal_sky(&self, dir: V3) -> f32 {
        let el = dir.z.max(0.0) as f32;
        let tau = self.scene.sky.tau;
        150.0 + 22.0 * tau.min(2.0) + 55.0 * (-el / 0.2).exp() + self.scene.thermal.t_air * 0.0
    }

    /// A temperature as a brightness from 0 to 1 over the display range of the thermal camera.
    fn thermal_level(&self, t: f32) -> f32 {
        ((t - self.t_range.0) / (self.t_range.1 - self.t_range.0)).clamp(0.0, 1.0)
    }

    /// What the thermal camera sees of a body at a pixel (see `tbodies`), if there is one.
    fn thermal_body(&self, idx: usize) -> Option<[f32; 3]> {
        self.tbodies.get(idx).copied().filter(|b| b[0] > 0.0)
    }

    /// What the radar, the lidar or a 3D view sees of a body at a pixel (see `abodies`), if there is one.
    fn active_body(&self, idx: usize) -> Option<[f32; 3]> {
        self.abodies.get(idx).copied().filter(|b| b[0].is_finite())
    }

    /// The daytime and the night-time infrared brightness (0 to 1, as the map layers show it) that the orbiter THEMIS
    /// measured at the place of a hit; 0 where its mosaics have no data.
    fn themis(&self, h: &Hit, dir: V3) -> [f32; 2] {
        let gen = &self.scene.terrain.gen;
        let (x, y) = (self.cam.x + dir.x * h.depth as f64, self.cam.y + dir.y * h.depth as f64);
        let (lon, lat) = gen.world.to_lonlat(x, y);
        let reg = &gen.region;
        let level = |near: &Option<crate::region::Layer>, far: &Option<crate::region::Layer>| {
            let v = [near, far].into_iter().flatten().find(|l| l.contains(lon, lat)).map_or(f32::NAN, |l| l.sample(0, lon, lat));
            if v.is_nan() {
                0.0
            } else {
                ((v - 30.0) / 205.0).clamp(0.0, 1.0).powf(0.9)
            }
        };
        [level(&reg.day_near, &reg.day_far), level(&reg.night_near, &reg.night_far)]
    }

    /// The colour of the ground in the 3D views of the map layers: the colour of the layer, lit like the map.
    fn analysis_colour(&self, h: &Hit) -> [f32; 3] {
        let shade = hillshade(h.n);
        let (base, k) = if self.set.mode == CamMode::Elevation3d {
            let (lo, hi) = self.elev;
            (local_elevation_colour((h.h - lo) / (hi - lo).max(1.0)), shade)
        } else {
            // the colours carry the slope: the light only shows the shape
            (slope_colour(h.n[2].clamp(-1.0, 1.0).acos().to_degrees()), 1.0 + 0.5 * (shade - 1.0))
        };
        [0, 1, 2].map(|c| (base[c] as f32 / 255.0 * k).clamp(0.0, 1.0))
    }

    fn ground_value(&self, h: &Hit, dir: V3) -> [f32; 3] {
        match self.set.mode {
            CamMode::Thermal => [self.thermal_ground(h), 0.0, 0.0],
            CamMode::ThermalTriple => {
                let [day, night] = self.themis(h, dir);
                [self.thermal_level(self.thermal_ground(h)), day, night]
            }
            CamMode::Elevation3d | CamMode::Slope3d => self.analysis_colour(h),
            CamMode::Radar => {
                let cos_i = -(h.n[0] as f64 * dir.x + h.n[1] as f64 * dir.y + h.n[2] as f64 * dir.z);
                let cos_i = cos_i.max(0.02) as f32;
                let rough = 0.12 + h.rough / 255.0 + 1.6 * h.rock;
                let sigma = rough * cos_i.powf(1.2) + 0.8 * h.rock * h.rock;
                [sigma * (1.0 + (h.depth / 60.0).min(4.0)).powf(-0.35), 0.0, 0.0]
            }
            CamMode::Lidar => {
                let cos_i = -(h.n[0] as f64 * dir.x + h.n[1] as f64 * dir.y + h.n[2] as f64 * dir.z);
                [h.depth, cos_i.max(0.0) as f32, 0.0]
            }
            _ => {
                let alb = self.light_albedo(self.frosted(h));
                self.ground_light(h, dir, alb, 1.0)
            }
        }
    }

    fn sky_value(&self, dir: V3, idx: usize) -> [f32; 3] {
        match self.set.mode {
            CamMode::Thermal => [self.thermal_body(idx).map_or_else(|| self.thermal_sky(dir), |b| b[0]), 0.0, 0.0],
            CamMode::ThermalTriple => match self.thermal_body(idx) {
                Some(b) => [self.thermal_level(b[0]), self.thermal_level(b[1]), self.thermal_level(b[2])],
                None => [self.thermal_level(self.thermal_sky(dir)), 0.0, 0.0],
            },
            CamMode::Elevation3d | CamMode::Slope3d => self.active_body(idx).unwrap_or_else(|| analysis_sky(dir)),
            CamMode::Radar => self.active_body(idx).unwrap_or_else(|| [0.0, self.scene.sky.radio_kelvin(self.deep, dir).unwrap_or(0.0), -1.0]),
            CamMode::Lidar => self.active_body(idx).unwrap_or([0.0, 0.0, -1.0]),
            _ => self.sky_pixel(dir, idx),
        }
    }

    /// Display colour of a mode value.
    fn finish(&self, v: [f32; 3], i: usize, j: usize) -> Rgb {
        let g = self.set.gain;
        match self.set.mode {
            CamMode::Visible | CamMode::Multispectrum => [tone(v[0] * g), tone(v[1] * g), tone(v[2] * g)],
            CamMode::ThermalTriple | CamMode::Elevation3d | CamMode::Slope3d => [v[0].clamp(0.0, 1.0), v[1].clamp(0.0, 1.0), v[2].clamp(0.0, 1.0)],
            CamMode::LowLight => {
                let y = tone(lum(v) * g);
                [y * 0.35, y, y * 0.42]
            }
            CamMode::Nir => {
                let y = tone(lum(v) * g);
                [y, y * 0.96, y * 0.90]
            }
            CamMode::Uv => {
                let y = tone(lum(v) * g);
                [y * 0.72, y * 0.58, y]
            }
            CamMode::Thermal => ironbow((v[0] - self.t_range.0) / (self.t_range.1 - self.t_range.0)),
            CamMode::Radar => {
                // speckle, then a logarithmic amber display
                let sp = speckle(self.set.speckle, self.set.frame, i, j);
                let db = 10.0 * (v[0].max(1e-4) * sp).log10();
                let y = ((db + 22.0) / 24.0).clamp(0.0, 1.0);
                if v[2] < 0.0 {
                    radio_sky(v[1])
                } else {
                    [y * 1.0, y * 0.78, y * 0.18]
                }
            }
            CamMode::Lidar => {
                if v[2] > 1.5 {
                    return lidar_body(v);
                }
                if v[2] < 0.0 || v[0] > 400.0 {
                    return [0.0, 0.0, 0.03];
                }
                let range_t = 1.0 - (-v[0] / 70.0).exp();
                let c = rainbow(0.78 * range_t);
                let s = (0.25 + 0.75 * v[1].clamp(0.0, 1.0)) * (1.0 - 0.6 * range_t);
                let ring = if (i + j) % 2 == 0 { 1.0 } else { 0.8 };
                [c[0] * s * ring, c[1] * s * ring, c[2] * s * ring]
            }
        }
    }

    fn object_pixel(&self, dir: V3, i: i64, j: i64, ground_depth: f32) -> Option<(f32, [f32; 3])> {
        let mut best: Option<(f32, [f32; 3])> = None;
        for v in self.vis {
            let Some((hit, fwd, left)) = cast_visible(self.scene.objects, v, dir, i, j) else { continue };
            if best.is_some_and(|b| b.0 <= hit.t) || hit.t >= ground_depth {
                continue;
            }
            let ob = &self.scene.objects[v.obj];
            let part = &ob.parts[hit.part];
            let nw = fwd * hit.n[0] as f64 + left * hit.n[1] as f64 + V3::new(0.0, 0.0, hit.n[2] as f64);
            let hit_d = hit.t;
            let dust = (ob.dust * 0.85).clamp(0.0, 1.0);
            let dust_col = [0.30, 0.17, 0.11];
            let mut alb = [0.0f32; 3];
            for c in 0..3 {
                alb[c] = part.color[c] * (1.0 - dust) + dust_col[c] * dust;
            }
            let value = self.object_value(ob, part.mat, part.heat, alb, nw, dir, hit_d);
            best = Some((hit.t, value));
        }
        best
    }

    #[allow(clippy::too_many_arguments)]
    fn object_value(&self, ob: &ObjInst, mat: Material, heat: f32, alb: [f32; 3], nw: V3, dir: V3, depth: f32) -> [f32; 3] {
        let sky = self.scene.sky;
        let cs = (nw.dot(sky.sun) as f32).max(0.0);
        // the temperature of a part: the air, what it keeps warm, what the Sun heats
        let temperature = || {
            let warm = if ob.warm { heat } else { 0.0 };
            let sun = if sky.sun_el > 0.0 { 14.0 * cs * (1.0 - 0.6 * lum(alb).min(1.0)) } else { 0.0 };
            self.scene.thermal.t_air + warm + sun
        };
        match self.set.mode {
            CamMode::Thermal => [temperature(), 0.0, 0.0],
            CamMode::ThermalTriple => {
                // no mosaic of the orbiter has the machine in it: grey, hotter is lighter
                let t = self.thermal_level(temperature());
                [t, t, t]
            }
            CamMode::Elevation3d | CamMode::Slope3d => {
                let k = 0.72 * hillshade([nw.x as f32, nw.y as f32, nw.z as f32]);
                [k, k, k * 1.03]
            }
            CamMode::Radar => {
                let cos_i = (-(nw.dot(dir))).max(0.0) as f32;
                [mat.radar() * (0.25 + 1.5 * cos_i.powi(2)) * 2.0, 0.0, 0.0]
            }
            CamMode::Lidar => [depth, (-(nw.dot(dir))).max(0.0) as f32, 0.0],
            _ => {
                let a = self.light_albedo(alb);
                let vis = 0.5 + 0.5 * nw.z as f32;
                let (sl, kl) = (sky.sun_light(), sky.sky_light());
                let spec = if matches!(mat, Material::Metal | Material::Foil) {
                    let hv = (sky.sun - dir).unit();
                    (nw.dot(hv) as f32).max(0.0).powi(24) * 0.5
                } else {
                    0.0
                };
                let mut l = [0.0f32; 3];
                for c in 0..3 {
                    let e = sl[c] * (cs + spec) + kl[c] * vis + sky.lux_total * 0.03 * sky.dif_col[c];
                    l[c] = a[c] / std::f32::consts::PI * e;
                }
                let tr = (-self.beta * depth as f64).exp() as f32;
                let air = self.sky_atm(V3::new(dir.x, dir.y, dir.z.max(0.0)));
                for c in 0..3 {
                    l[c] = l[c] * tr + air[c] * (1.0 - tr) * 0.85;
                }
                l
            }
        }
    }

    fn pixel(&self, i: usize, j: usize) -> (Rgb, f32) {
        let dir = self.proj.dir(i as f64 + 0.5, j as f64 + 0.5);
        let idx = j * self.set.w + i;
        let (hit, cover) = self.lookup(dir);
        let mut depth = f32::INFINITY;
        let mut v = match hit {
            Some(h) => {
                depth = h.depth;
                let gv = self.ground_value(&h, dir);
                let gv = if self.ground_k != 1.0 { gv.map(|x| x * self.ground_k) } else { gv };
                if cover >= 0.995 {
                    gv
                } else {
                    let sv = self.sky_value(dir, idx);
                    if sv[2] > 1.5 && self.set.mode == CamMode::Lidar {
                        // a body behind the edge of the ground: the one that covers more of the pixel
                        if cover >= 0.5 { gv } else { sv }
                    } else {
                        [gv[0] * cover + sv[0] * (1.0 - cover), gv[1] * cover + sv[1] * (1.0 - cover), if self.set.mode == CamMode::Radar || self.set.mode == CamMode::Lidar { gv[2].max(sv[2]) } else { gv[2] * cover + sv[2] * (1.0 - cover) }]
                    }
                }
            }
            None => self.sky_value(dir, idx),
        };
        if !self.vis.is_empty() {
            if let Some((t, ov)) = self.object_pixel(dir, i as i64, j as i64, depth) {
                v = if self.ground_k != 1.0 { ov.map(|x| x * self.ground_k) } else { ov };
                depth = t;
            }
        }
        (self.finish(v, i, j), depth)
    }
}

/// The band of the maps of the bodies that a camera sees them in: the near infrared, the ultraviolet, or the visible light
/// (also for the low-light camera and the temperature cameras, which have no map of their own).
pub(crate) fn band_of(mode: CamMode) -> Band {
    match mode {
        CamMode::Nir => Band::Nir,
        CamMode::Uv => Band::Uv,
        _ => Band::Vis,
    }
}

fn haze_beta(env: &Env, mode: CamMode) -> f64 {
    let mut beta = env.tau as f64 / 11_000.0;
    let c = &env.clouds;
    if c.kind == crate::env::CloudKind::Fog {
        beta += (c.tau * c.cover) as f64 / (c.base_m.max(150.0) as f64);
    }
    match mode {
        CamMode::Nir => beta * 0.5,
        CamMode::Uv => beta * 1.8,
        _ => beta,
    }
}

/// Renders one frame.
pub fn render(scene: &Scene, cam: &Camera, set: &Settings) -> Image {
    let (w, h) = (set.w, set.h);
    let proj = Projector::new(cam.yaw, cam.pitch, cam.fov, w, h);
    let geo = GGeo::new(&proj, cam.yaw);
    let sky = scene.sky;

    // ground
    let sun_h = {
        let hl = (sky.sun.x * sky.sun.x + sky.sun.y * sky.sun.y).sqrt().max(1e-9);
        (sky.sun.x / hl, sky.sun.y / hl)
    };
    let analysis = set.mode.is_analysis();
    let march = March {
        tv: TView { lv: &scene.terrain.levels },
        cam: *cam,
        // the 3D views of the map layers have a light of their own, and no shadows
        sun_up: sky.sun.z > 0.0 && sky.e_dir_n > 0.0 && !analysis,
        plain: analysis,
        sun_h,
        sun_tan: sky.sun.z / (sky.sun.x * sky.sun.x + sky.sun.y * sky.sun.y).sqrt().max(1e-9),
        ceiling: scene.terrain.h_ceiling as f64,
        max_range: set.max_range,
        geo: &geo,
    };
    let mut g = vec![SKY_PIX; geo.gw * geo.gh];
    g.par_chunks_mut(geo.gh).enumerate().for_each(|(j, col)| {
        let az = cam.yaw + geo.a_lo + (j as f64 + 0.5) * geo.da;
        march.column(az, col);
    });
    let elev = if set.mode == CamMode::Elevation3d { elevation_range(&g) } else { (0.0, 1.0) };
    let ground_seen = g.iter().step_by(5).filter(|p| p.depth >= 0.0).nth(1).is_some();

    // the bodies that the camera magnifies into discs with a face (see `globe.rs`); the others stay points of light
    let lib = scene.bodies;
    let resolved = lib.map(|l| sky.resolved(&proj, l)).unwrap_or_default();

    // objects in view
    let mut vis = Vec::new();
    for (k, ob) in scene.objects.iter().enumerate() {
        let r = ob.parts.iter().map(|p| {
            let c = p.shape.centre();
            ((c[0] * c[0] + c[1] * c[1] + c[2] * c[2]).sqrt() + p.shape.extent()) as f64
        }).fold(0.5f64, f64::max);
        // an object stands on the ground, which a round planet has sunk below the straight line of sight at its distance
        let (dx, dy) = (ob.x - cam.x, ob.y - cam.y);
        let rel = V3::new(dx, dy, ob.z - cam.z - sag(dx.hypot(dy)));
        let dist = rel.norm();
        if dist < 0.5 || dist > 20_000.0 {
            continue;
        }
        let Some((bx0, bx1, by0, by1)) = object_box(&proj, rel.unit(), dist, r, w as f64, h as f64) else { continue };
        vis.push(Visible { obj: k, x0: (bx0 - 2.0).floor() as i64, x1: (bx1 + 2.0).ceil() as i64, y0: (by0 - 2.0).floor() as i64, y1: (by1 + 2.0).ceil() as i64, rel, rad: r });
    }

    // the body that the camera is pointed at, judged by what the picture shows of it: a body that the ground or an object
    // hides (the Sun behind a ridge or a lander, a moon that has not risen) does not set the exposure or the range of the
    // thermal camera, and one that fills the picture does wherever its centre is
    let sees = |dir: V3, x: f64, y: f64| {
        let (i, j) = (x.floor() as i64, y.floor() as i64);
        geo.sees_sky(&g, cam.yaw, dir) && !vis.iter().any(|v| cast_visible(scene.objects, v, dir, i, j).is_some())
    };
    let subject = lib.and_then(|l| globe::subject(&resolved, &proj, l, &sees));
    // spot metering: the exposure follows that body, which is a thousand times brighter than the night around it and has to
    // be photographed as it is; with two exposures it moves only that of the sky, which starts from the sky's own meter, and
    // the ground keeps the exposure it is given
    let ground_gain = set.gain;
    let mut metered = if set.two_exposures && set.mode.is_light() { Settings { gain: sky_only_gain(sky, set.mode), ..*set } } else { *set };
    if let Some((spot, weight)) = lib.filter(|_| set.mode.is_light()).zip(subject).and_then(|(l, s)| sky.spot(s, l, band_of(set.mode))) {
        metered.gain = (metered.gain.max(1e-30).ln() * (1.0 - weight) + spot.ln() * weight).exp();
    }
    let set = &metered;
    let ground_k = if set.two_exposures && set.mode.is_light() { ground_gain / set.gain.max(1e-30) } else { 1.0 };

    // stars, planets, moons and the Sun
    let mut bodies = vec![[0.0f32; 3]; if set.mode.is_light() { w * h } else { 0 }];
    let night = sky.sun_el < (-3.0f32).to_radians();
    if set.mode.is_light() {
        let cap = if set.mode == CamMode::LowLight { 9.0 } else { 7.8 };
        sky.draw_bodies_with(&mut bodies, &proj, if night || sky.lux_total < 400.0 { scene.stars } else { None }, set.gain, cap, &resolved);
    } else {
        bodies.clear();
    }
    if bodies.is_empty() {
        bodies = vec![[0.0f32; 3]; w * h];
    }
    // the discs, painted in the maps of each band that the picture is made in
    let mut by_band: Vec<(Band, Vec<Rgb>)> = Vec::new();
    if let (Some(l), true) = (lib, set.mode.is_light() && !resolved.is_empty()) {
        for band in if set.mode == CamMode::Multispectrum { vec![Band::Nir, Band::Vis, Band::Uv] } else { vec![band_of(set.mode)] } {
            let mut buf = bodies.clone();
            sky.paint_globes(&mut buf, &proj, &resolved, l, band);
            by_band.push((band, buf));
        }
    }
    // and for the thermal camera: temperatures, shown over the range of the body that it is pointed at
    let mut tbodies: Vec<[f32; 3]> = Vec::new();
    let mut t_range = (scene.thermal.t_lo, scene.thermal.t_hi);
    if let (Some(l), true) = (lib, matches!(set.mode, CamMode::Thermal | CamMode::ThermalTriple) && !resolved.is_empty()) {
        tbodies = vec![[0.0f32; 3]; w * h];
        sky.paint_thermal_globes(&mut tbodies, &proj, &resolved, l);
        if let Some((g, weight)) = subject {
            let (lo, hi) = globe::thermal_range(g);
            t_range = (lerp(t_range.0, lo, weight), lerp(t_range.1, hi, weight));
        }
    }
    // and for the radar, the lidar and the 3D views: what they make of the discs
    let mut abodies: Vec<[f32; 3]> = Vec::new();
    if let (Some(l), Some(kind), false) = (lib, active_of(set.mode), resolved.is_empty()) {
        abodies = vec![[f32::NAN; 3]; w * h];
        for g in &resolved {
            globe::paint_active(g, &mut abodies, &proj, l, kind);
        }
    }

    // the multispectrum picture is three pictures of one scene in one: the near infrared is its red, the visible light its
    // green and the ultraviolet its blue
    let sets: Vec<Settings> = if set.mode == CamMode::Multispectrum { [CamMode::Nir, CamMode::Visible, CamMode::Uv].map(|mode| Settings { mode, ..*set }).to_vec() } else { vec![*set] };
    // the sky behind the stars in the most detailed maps of the bands of the picture that its pixels need
    // (the radar hears the radio sky by day as well; the air is too warm for the thermal camera to see the sky beyond it)
    let sky_bands: Vec<crate::skymaps::SkyBand> = sets.iter().filter(|s| (night && scene.stars.is_some() && s.mode.is_light()) || s.mode == CamMode::Radar).filter_map(|s| crate::skymaps::band_of_mode(s.mode)).collect();
    let views = sky.sky_views(scene.milky, scene.stars, &proj, &sky_bands);
    let frames: Vec<Frame> = sets
        .iter()
        .map(|s| Frame {
            scene,
            cam,
            set: s,
            proj: &proj,
            geo: &geo,
            g: &g,
            bodies: by_band.iter().find(|(b, _)| *b == band_of(s.mode)).map_or(&bodies[..], |(_, v)| &v[..]),
            tbodies: &tbodies,
            abodies: &abodies,
            t_range,
            vis: &vis,
            beta: haze_beta(scene.env, s.mode),
            stars_on: night && scene.stars.is_some() && s.mode.is_light(),
            deep: crate::skymaps::band_of_mode(s.mode).and_then(|b| views.iter().find(|(v, _)| *v == b)).map(|(_, v)| v),
            elev,
            ground_k,
        })
        .collect();

    let mut rgb = vec![0u8; w * h * 3];
    let mut depth = vec![f32::INFINITY; w * h];
    rgb.par_chunks_mut(w * 3).zip(depth.par_chunks_mut(w)).enumerate().for_each(|(j, (row, drow))| {
        for i in 0..w {
            let (c, d) = match frames.as_slice() {
                [nir, visible, uv] => {
                    let (r, v, b) = (nir.pixel(i, j), visible.pixel(i, j), uv.pixel(i, j));
                    ([r.0[0], lum(v.0), b.0[2]], v.1)
                }
                _ => frames[0].pixel(i, j),
            };
            drow[i] = d;
            // dither so that dark gradients do not band
            let n = hash2f(i as i64, j as i64, 0xD17) - 0.5;
            for k in 0..3 {
                row[i * 3 + k] = (c[k] * 255.0 + n + 0.5).clamp(0.0, 255.0) as u8;
            }
        }
    });
    draw_crafts(&mut rgb, &craft_occluders(&depth, &proj, &resolved, &scene.crafts), &proj, &scene.crafts);
    let elevation = set.mode == CamMode::Elevation3d;
    let body_ranges = match lib {
        Some(l) if elevation => globe::elevation_scales(&resolved, &proj, l, &depth),
        _ => Vec::new(),
    };
    Image { w, h, rgb, depth, mode: set.mode, range: (elevation && ground_seen).then_some(elev), body_ranges }
}

/// Draws the vehicles of `crafts` into a finished picture as the black spheres they are shown as (`sky::Craft`), in every
/// kind of picture: over the sky and whatever is behind them, behind the ground that is nearer (`depth`, metres, infinite
/// where the picture shows the sky). A sphere smaller than a pixel darkens the pixel by the share of it that it covers.
/// What hides a vehicle at each pixel (m): the ground and the objects (`depth`, the depth of the picture, which stays theirs
/// alone) or a body of the sky whose disc is drawn there (Phobos with a relay behind it), whichever is nearer.
pub(crate) fn craft_occluders(depth: &[f32], proj: &Projector, resolved: &[&crate::globe::Globe], crafts: &[Craft]) -> Vec<f32> {
    let mut near = depth.to_vec();
    if !crafts.is_empty() {
        for g in resolved {
            crate::globe::mark_disc(g, &mut near, proj);
        }
    }
    near
}

pub fn draw_crafts(rgb: &mut [u8], depth: &[f32], proj: &Projector, crafts: &[Craft]) {
    let (w, h) = (proj.w, proj.h);
    let angle = |a: V3, b: V3| a.cross(b).norm().atan2(a.dot(b));
    for c in crafts {
        let u = c.dir.unit();
        let rho = c.angular_radius();
        if outside_view(proj, u, rho.sin()) {
            continue;
        }
        let Some((x0, x1, y0, y1)) = cone_box(proj, u, rho.sin()) else { continue };
        let (i0, i1) = ((x0 - 2.0).floor().max(0.0) as usize, ((x1 + 2.0).ceil().max(0.0) as usize).min(w));
        let (j0, j1) = ((y0 - 2.0).floor().max(0.0) as usize, ((y1 + 2.0).ceil().max(0.0) as usize).min(h));
        if i0 >= i1 || j0 >= j1 {
            continue;
        }
        let range_m = c.range_km * 1000.0;
        // how far the ray `d` meets the sphere (m), None when it misses it
        let meets = |d: V3| {
            let a = angle(d, u);
            let b = range_m * a.sin();
            (b <= CRAFT_RADIUS_M && a < std::f64::consts::FRAC_PI_2).then(|| range_m * a.cos() - (CRAFT_RADIUS_M * CRAFT_RADIUS_M - b * b).sqrt())
        };
        let (mx, my) = (0.5 * (i0 + i1) as f64, 0.5 * (j0 + j1) as f64);
        let px = angle(proj.dir(mx, my), proj.dir(mx + 1.0, my)).max(1e-15);
        let r_px = rho / px;
        let mut darken = |i: usize, j: usize, cover: f64| {
            let k = (j * w + i) * 3;
            for v in &mut rgb[k..k + 3] {
                *v = (*v as f64 * (1.0 - cover.clamp(0.0, 1.0))).round() as u8;
            }
        };
        if r_px < 0.5 {
            // a dot: the pixel it is in, by the share of it that the disc covers
            let Some((x, y)) = proj.project(u) else { continue };
            if x < 0.0 || y < 0.0 || x >= w as f64 || y >= h as f64 {
                continue;
            }
            let (i, j) = (x as usize, y as usize);
            if craft_in_front(range_m - CRAFT_RADIUS_M, depth[j * w + i] as f64) {
                darken(i, j, std::f64::consts::PI * r_px * r_px);
            }
            continue;
        }
        // a few pixels across: 4 x 4 rays a pixel; larger: the edge smoothed over a pixel
        let n = if r_px < 6.0 { 4 } else { 1 };
        for j in j0..j1 {
            for i in i0..i1 {
                let far = depth[j * w + i] as f64;
                let cover = if n == 1 {
                    let d = proj.dir(i as f64 + 0.5, j as f64 + 0.5);
                    let inside = ((rho - angle(d, u)) / px + 0.5).clamp(0.0, 1.0);
                    let near = meets(d).unwrap_or(range_m - CRAFT_RADIUS_M);
                    if craft_in_front(near, far) {
                        inside
                    } else {
                        0.0
                    }
                } else {
                    let hits = (0..n * n)
                        .filter(|s| {
                            let d = proj.dir(i as f64 + ((s % n) as f64 + 0.5) / n as f64, j as f64 + ((s / n) as f64 + 0.5) / n as f64);
                            meets(d).is_some_and(|t| craft_in_front(t, far))
                        })
                        .count();
                    hits as f64 / (n * n) as f64
                };
                if cover > 0.0 {
                    darken(i, j, cover);
                }
            }
        }
    }
}

/// Whether a sphere seen under the half-angle `asin(sin_a)` around the unit direction `u` lies wholly outside the view
/// cone, the cone of the corner angle of the picture, so that it cannot show in it.
fn outside_view(proj: &Projector, u: V3, sin_a: f64) -> bool {
    u.dot(proj.fwd).clamp(-1.0, 1.0).acos() > proj.corner_angle() + sin_a.min(1.0).asin() + 0.02
}

/// The pixel box in which the bounding sphere of an object (radius `r`, its centre at the distance `dist` in the direction
/// `u`) can show in a picture of w by h pixels, None when it cannot show at all. A camera inside the sphere sees parts of
/// the object in any direction, so the whole picture is the box then.
fn object_box(proj: &Projector, u: V3, dist: f64, r: f64, w: f64, h: f64) -> Option<(f64, f64, f64, f64)> {
    let all = (0.0, w, 0.0, h);
    if dist <= r {
        return Some(all);
    }
    if outside_view(proj, u, r / dist) {
        return None;
    }
    let (x0, x1, y0, y1) = cone_box(proj, u, r / dist).unwrap_or(all);
    (x1 >= 0.0 && x0 <= w && y1 >= 0.0 && y0 <= h).then_some((x0, x1, y0, y1))
}

/// Whether a ray from the camera in the direction `dir` can meet the bounding sphere of an object (its centre `rel`
/// from the camera, its radius `rad`): a ray that starts inside the sphere always can.
fn ray_may_hit(dir: V3, rel: V3, rad: f64) -> bool {
    let d2 = rel.dot(rel);
    if d2 <= rad * rad {
        return true;
    }
    let along = dir.dot(rel);
    along > 0.0 && d2 - along * along <= rad * rad
}

/// Pixel box that holds a sphere seen under the half-angle `asin(sin_a)` around the unit direction `u`. A sphere is
/// stretched towards the edges of a wide picture, so its outline is found by projecting points all round the cone;
/// None when part of it is behind the camera.
fn cone_box(proj: &Projector, u: V3, sin_a: f64) -> Option<(f64, f64, f64, f64)> {
    let a = (sin_a * 1.05).min(1.0).asin();
    let (sa, ca) = a.sin_cos();
    let axis = if u.z.abs() < 0.9 { V3::new(0.0, 0.0, 1.0) } else { V3::new(1.0, 0.0, 0.0) };
    let e1 = u.cross(axis).unit();
    let e2 = u.cross(e1);
    let (mut x0, mut x1, mut y0, mut y1) = (f64::MAX, f64::MIN, f64::MAX, f64::MIN);
    for k in 0..16 {
        let (s, c) = (k as f64 * TAU / 16.0).sin_cos();
        let (px, py) = proj.project(u * ca + (e1 * c + e2 * s) * sa)?;
        x0 = x0.min(px);
        x1 = x1.max(px);
        y0 = y0.min(py);
        y1 = y1.max(py);
    }
    Some((x0, x1, y0, y1))
}

/// Colour of the ground for a mode-independent quick look (map layers): linear albedo to sRGB.
pub fn albedo_to_srgb(a: [f32; 3]) -> [u8; 3] {
    let f = |v: f32| ((v * 2.4).clamp(0.0, 1.0).powf(1.0 / 2.2) * 255.0) as u8;
    [f(a[0]), f(a[1]), f(a[2])]
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    #[test]
    fn the_radar_speckle_is_other_in_every_frame_and_none_at_strength_0() {
        let field = |frame: u32| (0..64).map(|i| speckle(1.0, frame, i, 7)).collect::<Vec<f32>>();
        let frames: Vec<Vec<f32>> = (0..300).map(field).collect();
        for a in 0..frames.len() {
            for b in a + 1..frames.len() {
                // the same four looks in another order differ only in the last bits of the sum
                let apart = frames[a].iter().zip(&frames[b]).map(|(x, y)| (x - y).abs()).fold(0.0f32, f32::max);
                assert!(apart > 0.01, "frames {} and {} have the same speckle", a, b);
            }
        }
        let mean = frames.iter().flatten().map(|&v| v as f64).sum::<f64>() / (300.0 * 64.0);
        assert!((mean - 1.0).abs() < 0.03, "about 1 on average: {}", mean);
        assert!((0..300).all(|f| speckle(0.0, f, 3, 5) == 1.0));
    }

    #[test]
    fn a_vehicle_is_a_black_sphere_2_m_across_in_front_of_what_is_farther_and_behind_the_nearer_ground() {
        use std::f64::consts::PI;
        let (w, h) = (640, 480);
        let fov = DEG / 3600.0;
        let proj = Projector::new(0.3, 40.0 * DEG, fov, w, h);
        let lmo = Craft { name: crate::sky::RELAY_NAME, dir: proj.dir(proj.cx, proj.cy), range_km: 1200.0 };
        let px = |c: &Craft| c.angular_radius() / (fov / w as f64);
        let sky = vec![200u8; w * h * 3];
        let open = vec![f32::INFINITY; w * h];
        let drawn = |c: &Craft, depth: &[f32], proj: &Projector| {
            let mut rgb = sky.clone();
            draw_crafts(&mut rgb, depth, proj, std::slice::from_ref(c));
            rgb
        };
        // the share of a pixel that the darkening stands for, summed over the picture
        let covered = |rgb: &[u8]| rgb.chunks(3).map(|p| (200.0 - p[1] as f64) / 200.0).sum::<f64>();
        let big = drawn(&lmo, &open, &proj);
        let r = px(&lmo);
        let dark = big.chunks(3).filter(|p| p[1] < 100).count() as f64;
        assert!((dark / (PI * r * r) - 1.0).abs() < 0.02, "{} dark pixels for a disc of {:.1} pixels radius", dark, r);
        let centre = ((h / 2) * w + w / 2) * 3;
        assert_eq!((big[centre], big[centre + 1], big[centre + 2]), (0, 0, 0), "black");
        assert_eq!(&big[..3], &[200, 200, 200], "the corner keeps the sky");
        // the ground in front hides it, the ground behind it does not
        assert_eq!(drawn(&lmo, &vec![900_000.0; w * h], &proj), sky);
        assert_eq!(drawn(&lmo, &vec![1_300_000.0; w * h], &proj), big);
        // a few pixels across: the share of each pixel it covers; smaller than a pixel: the pixel it is in, by that share
        for range_km in [40_000.0, 400_000.0] {
            let c = Craft { range_km, ..lmo };
            let (got, want) = (covered(&drawn(&c, &open, &proj)), PI * px(&c) * px(&c));
            assert!((got / want - 1.0).abs() < 0.06, "{} km: {:.3} pixels darkened, {:.3} covered", range_km, got, want);
        }
        // in a wide picture the sphere 400 km away is a thousandth of a pixel: nothing shows
        let wide = Projector::new(0.3, 40.0 * DEG, 60.0 * DEG, w, h);
        assert_eq!(drawn(&Craft { range_km: 400.0, dir: wide.dir(wide.cx, wide.cy), ..lmo }, &open, &wide), sky);
    }

    #[test]
    fn an_object_in_the_picture_is_never_left_out_even_at_the_corner_of_a_fish_eye() {
        for fov_deg in [1.0, 70.0, 110.0, 150.0, 180.0] {
            let proj = Projector::new(0.6, 0.2, fov_deg * DEG, 640, 352);
            for i in 0..=32 {
                let t = i as f64 / 32.0;
                for (x, y) in [(t * 640.0, 0.0), (t * 640.0, 352.0), (0.0, t * 352.0), (640.0, t * 352.0)] {
                    assert!(!outside_view(&proj, proj.dir(x, y), 0.0), "{} degrees: the pixel ({}, {}) is in the picture", fov_deg, x, y);
                }
            }
            // a point well beyond the corner is out, unless the sphere around it is big enough to reach in
            let beyond = proj.corner_angle() + 0.3;
            let u = proj.fwd * beyond.cos() + proj.right * beyond.sin();
            assert!(outside_view(&proj, u, 0.0), "{} degrees", fov_deg);
            assert!(!outside_view(&proj, u, 0.5), "{} degrees", fov_deg);
        }
    }

    #[test]
    fn a_camera_inside_the_sphere_of_an_object_can_see_its_parts_in_any_direction() {
        // the origin of the object 1 m behind the camera, a part of it 1 m ahead on the line of sight
        let rel = V3::new(0.0, -1.0, -2.0);
        assert!(ray_may_hit(V3::new(0.0, 1.0, 0.0), rel, 2.5), "the ray starts inside the sphere");
        // from outside the sphere only the rays that pass through it can hit
        let far = V3::new(0.0, 10.0, 0.0);
        assert!(ray_may_hit(V3::new(0.0, 1.0, 0.0), far, 2.0));
        assert!(!ray_may_hit(V3::new(0.0, -1.0, 0.0), far, 2.0), "the sphere is behind");
        assert!(!ray_may_hit(V3::new(1.0, 0.0, 0.0), far, 2.0), "the sphere is to the side");
        for fov_deg in [1.0, 70.0, 110.0, 150.0, 180.0] {
            let proj = Projector::new(0.0, 0.0, fov_deg * DEG, 640, 352);
            let behind = proj.fwd * -1.0;
            assert_eq!(object_box(&proj, behind, 1.0, 2.5, 640.0, 352.0), Some((0.0, 640.0, 0.0, 352.0)), "{} degrees: inside the sphere", fov_deg);
            assert_eq!(object_box(&proj, behind, 10.0, 2.5, 640.0, 352.0), None, "{} degrees: a sphere behind the camera", fov_deg);
            assert!(object_box(&proj, proj.fwd, 10.0, 2.5, 640.0, 352.0).is_some(), "{} degrees: a sphere ahead", fov_deg);
        }
    }

    #[test]
    fn the_object_box_holds_the_whole_sphere_even_far_off_axis() {
        let mut rng = Rng::new(3);
        // a pinhole up to 110 degrees, a lens beyond; the sphere sits up to the edge of the picture
        for fov_deg in [110.0, 150.0, 180.0] {
            let proj = Projector::new(0.0, 0.0, fov_deg * DEG, 640, 352);
            for theta_deg in [0.0, 20.0, 40.0, 50.0, 55.0, 75.0, 90.0] {
                if theta_deg > fov_deg / 2.0 {
                    continue;
                }
                let th = theta_deg * DEG;
                let u = V3::new(th.sin(), th.cos(), 0.0);
                let e1 = u.cross(V3::new(0.0, 0.0, 1.0)).unit();
                let e2 = u.cross(e1);
                for sin_a in [0.02, 0.1, 0.3] {
                    let (x0, x1, y0, y1) = cone_box(&proj, u, sin_a).expect("the sphere is in front of the camera");
                    let alpha = f64::asin(sin_a);
                    for _ in 0..2000 {
                        let (b, phi) = (alpha * rng.f64(), TAU * rng.f64());
                        let (px, py) = proj.project(u * b.cos() + (e1 * phi.cos() + e2 * phi.sin()) * b.sin()).unwrap();
                        assert!(px >= x0 && px <= x1 && py >= y0 && py <= y1, "{} view, {} deg, sin {}: ({}, {}) outside {:?}", fov_deg, theta_deg, sin_a, px, py, (x0, x1, y0, y1));
                    }
                }
            }
        }
        // a sphere that reaches behind the camera has no finite box
        let pinhole = Projector::new(0.0, 0.0, 110f64.to_radians(), 640, 352);
        assert!(cone_box(&pinhole, V3::new(1.0, 0.0, 0.0), 0.5).is_none());
        let fish_eye = Projector::new(0.0, 0.0, 180f64.to_radians(), 640, 352);
        assert!(cone_box(&fish_eye, V3::new(0.0, -1.0, 0.0), 0.3).is_none());
    }

    /// A wall `height` metres tall, 2 m wide and a tenth of a metre thick, its face to a camera in the south.
    pub(crate) fn wall(height: f32) -> Vec<Part> {
        vec![Part { shape: crate::objects::Shape::Box { c: [0.0, 0.0, height / 2.0], h: [0.05, 1.0, height / 2.0] }, color: [0.8; 3], mat: Material::Metal, heat: 0.0 }]
    }

    /// A world of the ground `ground(x, y)` with its sky, photographed from its origin looking north.
    pub(crate) struct Lookout {
        terrain: Terrain,
        sky: SkyModel,
        env: Env,
        thermal: ThermalLut,
    }

    impl Lookout {
        pub(crate) fn new(ground: impl Fn(f64, f64) -> f32) -> Lookout {
            Lookout { terrain: Terrain::from_fn(0.0, 0.0, ground), sky: crate::sky::tests::model(30.0, 0.5), env: Env::default(), thermal: ThermalLut::new(0.0, 0.0, 1.52, 0.0, 600.0, 0.0, 230.0, None) }
        }

        /// The height of the ground `north` metres from the origin.
        pub(crate) fn ground(&self, north: f64) -> f64 {
            self.terrain.height(0.0, north) as f64
        }

        /// The 3D elevation picture (640 by 336) from `eye` metres above the ground at the origin, the camera `pitch` degrees
        /// up and `fov` degrees wide, with each `(parts, north)` standing on the ground `north` metres from the origin.
        pub(crate) fn picture(&self, things: &[(&[Part], f64)], eye: f64, pitch: f64, fov: f64) -> Image {
            let objects: Vec<ObjInst> = things.iter().map(|&(parts, y)| ObjInst { parts, x: 0.0, y, z: self.terrain.height(0.0, y) as f64, heading: 0.0, dust: 0.0, warm: false }).collect();
            let scene = Scene { terrain: &self.terrain, sky: &self.sky, stars: None, milky: None, objects: &objects, env: &self.env, thermal: &self.thermal, cloud_shift: (0.0, 0.0), crafts: vec![], bodies: None };
            let cam = Camera { x: 0.0, y: 0.0, z: self.terrain.height(0.0, 0.0) as f64 + eye, yaw: 0.0, pitch: pitch * DEG, fov: fov * DEG };
            render(&scene, &cam, &Settings { w: 640, h: 336, mode: CamMode::Elevation3d, gain: 1.0, frame: 1, speckle: 1.0, max_range: 80_000.0, two_exposures: false })
        }

        /// A picture (640 by 336) in `mode` from 2 m above the ground at the origin, the camera `yaw` and `pitch` degrees
        /// from the north and the horizon and `fov` degrees wide, with the discs of the bodies of `lib` (if any).
        fn photograph(&self, lib: Option<&Library>, mode: CamMode, aim: (f64, f64, f64)) -> Image {
            self.photograph_among(lib, mode, aim, &[])
        }

        /// `photograph` with `objects` standing about.
        fn photograph_among(&self, lib: Option<&Library>, mode: CamMode, (yaw, pitch, fov): (f64, f64, f64), objects: &[ObjInst]) -> Image {
            let scene = Scene { terrain: &self.terrain, sky: &self.sky, stars: None, milky: None, objects, env: &self.env, thermal: &self.thermal, cloud_shift: (0.0, 0.0), crafts: vec![], bodies: lib };
            let cam = Camera { x: 0.0, y: 0.0, z: self.terrain.height(0.0, 0.0) as f64 + 2.0, yaw: yaw * DEG, pitch: pitch * DEG, fov: fov * DEG };
            render(&scene, &cam, &Settings { w: 640, h: 336, mode, gain: 1.0, frame: 1, speckle: 1.0, max_range: 80_000.0, two_exposures: false })
        }
    }

    /// The pixels in which two pictures differ: what an object makes of a picture of its place.
    pub(crate) fn changed(a: &Image, b: &Image) -> Vec<(usize, usize)> {
        (0..a.depth.len()).filter(|&k| a.depth[k] != b.depth[k] || a.rgb[3 * k..3 * k + 3] != b.rgb[3 * k..3 * k + 3]).map(|k| (k % a.w, k / a.w)).collect()
    }

    /// How many degrees up the camera has to point to see a place `up` metres above the level ground, `north` metres
    /// away, from an eye `eye` metres above the ground: the round planet has sunk the ground by d^2 / 2R by then.
    pub(crate) fn look_at(up: f64, eye: f64, north: f64) -> f64 {
        (up - eye - north * north / (2.0 * PLANET_R)).atan2(north) / DEG
    }

    #[test]
    fn the_box_of_the_audit_is_not_left_floating_in_the_sky_ten_kilometres_away() {
        // the audit case: a 2 m box 10 km away, the camera 2 m above level ground, a field of view of 0.1 degrees
        let world = Lookout::new(|_, _| 0.0);
        let empty = world.picture(&[], 2.0, 0.0, 0.1);
        assert!(empty.depth.iter().all(|d| d.is_infinite()), "there is only sky in this picture");
        let boxed = wall(2.0);
        let with = world.picture(&[(&boxed, 10_000.0)], 2.0, 0.0, 0.1);
        let seen = changed(&with, &empty);
        assert!(seen.is_empty(), "{} pixels of a box that the curved ground hides float in the sky", seen.len());
    }

    #[test]
    fn what_the_curved_ground_hides_is_hidden_and_what_rises_above_it_is_seen() {
        let level = Lookout::new(|_, _| 0.0);
        // a ramp that rises 2 m in 100 m from 3 km on: 140 m at 10 km, 320 m at 19 km
        let ramp = Lookout::new(|_, y| (0.02 * (y - 3000.0)).max(0.0) as f32);
        // (the world, the eye above the ground, the height of the wall, its distance, whether the camera sees it)
        let cases: [(&Lookout, f64, f32, f64, bool); 15] = [
            // from an eye 2 m high the horizon is 3.7 km away and the top of a 2 m wall shows over it up to 7.4 km
            (&level, 2.0, 2.0, 1000.0, true),
            (&level, 2.0, 2.0, 5000.0, true),
            (&level, 2.0, 2.0, 7000.0, true),
            (&level, 2.0, 2.0, 7800.0, false),
            (&level, 2.0, 2.0, 10_000.0, false),
            (&level, 2.0, 2.0, 19_000.0, false),
            (&level, 2.0, 2.0, 19_900.0, false),
            // a 10 m tower shows over it up to 11.9 km
            (&level, 2.0, 10.0, 11_000.0, true),
            (&level, 2.0, 10.0, 13_000.0, false),
            // from a mast 150 m high the horizon is 32 km away
            (&level, 150.0, 2.0, 5000.0, true),
            (&level, 150.0, 2.0, 10_000.0, true),
            (&level, 150.0, 2.0, 19_000.0, true),
            // the wall that the level ground hides 10 km away stands in the open on the ramp
            (&ramp, 2.0, 2.0, 10_000.0, true),
            (&ramp, 2.0, 2.0, 12_000.0, true),
            (&ramp, 2.0, 2.0, 19_000.0, true),
        ];
        for (world, eye, height, north, visible) in cases {
            let parts = wall(height);
            let pitch = look_at(world.ground(north) + height as f64 / 2.0, eye, north);
            let empty = world.picture(&[], eye, pitch, 1.0);
            let with = world.picture(&[(&parts, north)], eye, pitch, 1.0);
            let seen = changed(&with, &empty);
            if visible {
                assert!(seen.len() >= 6, "eye {} m: a wall of {} m at {} m is seen over the horizon, but only {} pixels of it are", eye, height, north, seen.len());
                // what is seen of it is the wall, nearer than what is behind it, at about its distance (the slant is a bit longer)
                assert!(seen.iter().all(|&(x, y)| {
                    let k = y * with.w + x;
                    with.depth[k] < empty.depth[k] && (with.depth[k] as f64 - north).abs() < 2.0 + 0.001 * north
                }), "eye {} m, {} m: pixels that are not of the wall", eye, north);
            } else {
                assert!(seen.is_empty(), "eye {} m: a wall of {} m at {} m is hidden by the curved ground, yet {} pixels of it are drawn", eye, height, north, seen.len());
            }
        }
    }

    #[test]
    fn a_body_that_the_ground_hides_does_not_set_the_exposure_or_the_thermal_range_of_the_picture() {
        use crate::bodies::{Body, Map, Meta};
        // the Sun is 30 degrees up in the east of the fixture; a rise of 80 m, 100 m east of the camera, is 38 degrees up
        let hidden = Lookout::new(|x, _| if x > 100.0 { 80.0 } else { 0.0 });
        let open = Lookout::new(|_, _| 0.0);
        let meta = Meta { file: String::new(), rmax: 2.0, kmin: 0.0, kmax: 1.0, mean: [1.0; 3], k: None, real: true };
        let sun = Library::from_maps(vec![(Body::Sun, Band::Vis, meta, Map::new(2, 1, 1, vec![188, 188], true, 2.0, 0.0))]);
        // two degrees wide, the Sun is a disc of 50 pixels in the middle of the picture
        let aim = (90.0, 30.0, 2.0);
        for mode in [CamMode::Visible, CamMode::Thermal] {
            let plain = hidden.photograph(None, mode, aim);
            let with = hidden.photograph(Some(&sun), mode, aim);
            let seen = changed(&with, &plain);
            assert!(seen.is_empty(), "{:?}: the Sun behind the rise changes {} pixels of the picture of the rise", mode, seen.len());
            // the same Sun in the open sky is photographed as itself, and that is another picture
            let free = open.photograph(None, mode, aim);
            let shown = open.photograph(Some(&sun), mode, aim);
            assert!(changed(&shown, &free).len() > 1000, "{:?}: the Sun in the open sky changes the picture", mode);
        }
    }

    /// The Sun of the fixture as a uniform disc (its picture is two texels of 1.0, the mean of a picture of the Sun).
    fn uniform_sun() -> Library {
        use crate::bodies::{Body, Map, Meta};
        let meta = Meta { file: String::new(), rmax: 2.0, kmin: 0.0, kmax: 1.0, mean: [1.0; 3], k: None, real: true };
        Library::from_maps(vec![(Body::Sun, Band::Vis, meta, Map::new(2, 1, 1, vec![188, 188], true, 2.0, 0.0))])
    }

    fn mean_level(img: &Image) -> f64 {
        img.rgb.iter().map(|&v| v as f64).sum::<f64>() / img.rgb.len() as f64
    }

    #[test]
    fn a_sun_that_fills_the_picture_keeps_its_exposure_and_thermal_range_while_the_camera_pans_across_it() {
        // the review's case: the Sun (0.003 radians) 30 degrees up in the east, a field of view of 0.01 degrees: the disc is
        // 11000 pixels wide and fills the picture until the camera has turned about 0.19 degrees off its centre
        let open = Lookout::new(|_, _| 0.0);
        let sun = uniform_sun();
        for mode in [CamMode::Visible, CamMode::Thermal] {
            let centred = open.photograph(Some(&sun), mode, (90.0, 30.0, 0.01));
            let level = mean_level(&centred);
            assert!(level > 20.0 && level < 235.0, "{:?}: the Sun at the centre is photographed as itself ({})", mode, level);
            let mut last = level;
            for off in [0.002, 0.003, 0.006, 0.05, 0.1, 0.15] {
                let img = open.photograph(Some(&sun), mode, (90.0 + off, 30.0, 0.01));
                let white = img.rgb.chunks_exact(3).filter(|p| p.iter().all(|&v| v == 255)).count();
                let black = img.rgb.chunks_exact(3).filter(|p| p.iter().all(|&v| v == 0)).count();
                let m = mean_level(&img);
                assert!(white * 100 < img.depth.len() && black * 100 < img.depth.len(), "{:?}, {} degrees off: {} white and {} black pixels", mode, off, white, black);
                // darker towards the limb at most, never another exposure
                assert!(m > 0.6 * level && m < 1.1 * level && (m - last).abs() < 0.12 * level, "{:?}, {} degrees off: mean level {} (centred {}, before {})", mode, off, m, level, last);
                last = m;
            }
        }
    }

    #[test]
    fn a_body_that_an_object_hides_does_not_change_a_pixel_of_the_picture_or_its_thermal_range() {
        // the review's case: a warm box 4 m wide, standing 10 m from the camera, 12 m tall, hides the Sun 30 degrees up in the
        // east from a camera of 2 degrees pointed at it
        let open = Lookout::new(|_, _| 0.0);
        let sun = uniform_sun();
        let parts = [Part { shape: crate::objects::Shape::Box { c: [0.0, 0.0, 6.0], h: [2.0, 0.5, 6.0] }, color: [0.8; 3], mat: Material::Metal, heat: 60.0 }];
        let boxed = [ObjInst { parts: &parts, x: 10.0, y: 0.0, z: 0.0, heading: 0.0, dust: 0.0, warm: true }];
        let aim = (90.0, 30.0, 2.0);
        for mode in [CamMode::Visible, CamMode::Thermal, CamMode::ThermalTriple] {
            let plain = open.photograph_among(None, mode, aim, &boxed);
            let with = open.photograph_among(Some(&sun), mode, aim, &boxed);
            // every pixel is the box (the depth says so): nothing of the Sun is in the picture
            assert!(with.depth.iter().all(|&d| (9.0..16.0).contains(&d)), "{:?}: depths {:?}", mode, with.depth.iter().fold((f32::INFINITY, 0.0f32), |(a, b), &d| (a.min(d), b.max(d))));
            let seen = changed(&with, &plain);
            assert!(seen.is_empty(), "{:?}: the Sun behind the box changes {} pixels of the picture of the box", mode, seen.len());
            // without the box the Sun is photographed as itself
            let free = open.photograph(None, mode, aim);
            let shown = open.photograph(Some(&sun), mode, aim);
            assert!(changed(&shown, &free).len() > 1000, "{:?}: the Sun in the open sky changes the picture", mode);
        }
    }
}
