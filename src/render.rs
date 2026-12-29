//! Software 3D renderer. The terrain is marched column by column into a cylindrical (azimuth, elevation) G-buffer, which is
//! re-projected to a pinhole camera and shaded per pixel for the visible, low-light, near-infrared, thermal, ultraviolet,
//! radar and lidar cameras, the false-colour multispectrum and triple thermal pictures, and the 3D views of the elevation and
//! slope maps. Sky, clouds, stars, Phobos and Deimos come from `sky`, human-made objects from their part lists.

use crate::bodies::{Band, Library};
use crate::ctx::Sampler;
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
use std::sync::Arc;

mod overlap;

/// Radius of Mars in the renderer: the ground far away sinks by `d^2 / 2R` below the straight line of sight.
pub const PLANET_R: f64 = 3_396_190.0;

/// How far a round planet has sunk the ground at the horizontal distance `d` from the camera below the straight line of
/// sight. The ground, what stands on it and the marks on it are all drawn that much lower, so that they keep together.
pub fn sag(d: f64) -> f64 {
    d * d / (2.0 * PLANET_R)
}

const MAX_GBUF_PIXELS: usize = 900_000;
/// How many ground samples per pixel of the picture the buffer may hold beyond `MAX_GBUF_PIXELS`: enough for a sample per
/// pixel in every view up to the largest picture.
const GBUF_PER_PIXEL: usize = 2;
const SUN_PENUMBRA: f64 = 0.009;
const SUN_GROUP: usize = 16;
const SUN_STEPS: u8 = 40;
const SUN_DRIFT: f64 = 0.002;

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

#[derive(Clone, Copy, Debug, PartialEq)]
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
#[derive(Clone, Copy, PartialEq)]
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

#[derive(Clone, Copy, Default)]
pub(crate) struct Centre {
    pub depth: Option<f64>,
    pub object: Option<(usize, V3)>,
}

impl Image {
    pub(crate) fn centre_pixels(&self) -> [usize; 4] {
        let (x, y) = ((self.w - 1) / 2, (self.h - 1) / 2);
        let (u, v) = (self.w / 2, self.h / 2);
        [y * self.w + x, y * self.w + u, v * self.w + x, v * self.w + u]
    }
}

// ---------------------------------------------------------------------------------------------
// terrain access across the clipmap levels

pub(crate) fn camera_height(terrain: &Terrain, x: f64, y: f64, distance: f64) -> Option<f64> {
    let tv = TView { covered: false, lv: &terrain.levels };
    let (k, _) = tv.pick(x, y, distance);
    tv.lv[k].covers(x, y).then(|| tv.precise_height(x, y, distance))
}

struct TView<'a> {
    lv: &'a [Level],
    covered: bool,
}

impl<'a> TView<'a> {
    fn at(lv: &'a [Level], cam: &Camera) -> Self {
        let covered = lv.iter().enumerate().all(|(k, l)| {
            let r = Terrain::level_reach(k) + 2.0 * l.cell;
            l.covers(cam.x - r, cam.y - r) && l.covers(cam.x + r, cam.y + r)
        });
        Self { lv, covered }
    }

    /// Finest usable level for a point at camera distance `d`, and the weight of the next coarser level (cross-fade).
    #[inline]
    fn pick(&self, x: f64, y: f64, d: f64) -> (usize, f64) {
        self.pick_level(x, y, d, Terrain::level_for_distance(d))
    }

    #[inline(always)]
    fn pick_level(&self, x: f64, y: f64, d: f64, mut k: usize) -> (usize, f64) {
        let mut t = 0.0;
        if k + 1 < LEVELS {
            let b = Terrain::level_reach(k);
            let u = ((d - 0.8 * b) / (0.2 * b)).clamp(0.0, 1.0);
            t = u * u * (3.0 - 2.0 * u);
        }
        if self.covered { return (k, t); }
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
        self.height_cell(x, y, d).0
    }

    #[inline]
    fn height_cell(&self, x: f64, y: f64, d: f64) -> (f32, f64) {
        let (k, t) = self.pick(x, y, d);
        let h0 = self.lv[k].height(x, y);
        let h = if t > 0.0 { lerp(h0, self.lv[k + 1].height(x, y), t as f32) } else { h0 };
        (h, self.lv[k].cell)
    }

    #[inline]
    fn precise_height(&self, x: f64, y: f64, d: f64) -> f64 {
        let (k, t) = self.pick(x, y, d);
        let a = self.lv[k].precise_height(x, y);
        if t > 0.0 { a + t * (self.lv[k + 1].precise_height(x, y) - a) } else { a }
    }

    #[cfg(test)]
    fn sample(&self, x: f64, y: f64, d: f64) -> (Sample, f64) {
        let (k, t) = self.pick(x, y, d);
        self.sample_level(x, y, k, t)
    }

    fn stencil(&self, x: f64, y: f64, d: f64) -> (Sample, f64, [f32; 4]) {
        let k0 = Terrain::level_for_distance(d);
        let (k, t) = self.pick_level(x, y, d, k0);
        let (s, step) = self.sample_level(x, y, k, t);
        let e = step.max(0.1);
        let pair = [(x + e, y), (x - e, y), (x, y + e), (x, y - e)];
        let inside = |l: &Level| l.covers(x - e, y - e) && l.covers(x + e, y + e);
        let side = if self.covered || k == k0 && inside(&self.lv[k]) && (k + 1 >= LEVELS || d <= 0.8 * Terrain::level_reach(k) || inside(&self.lv[k + 1])) {
            let at = |l: &Level| pair.map(|(x, y)| l.height(x, y));
            let a = at(&self.lv[k]);
            if t > 0.0 {
                let b = at(&self.lv[k + 1]);
                std::array::from_fn(|i| lerp(a[i], b[i], t as f32))
            } else {
                a
            }
        } else {
            pair.map(|(x, y)| self.height(x, y, d))
        };
        (s, step, side)
    }

    fn sample_level(&self, x: f64, y: f64, k: usize, t: f64) -> (Sample, f64) {
        let a = self.lv[k].sample(x, y);
        if t <= 0.0 {
            return (a, self.lv[k].cell);
        }
        let t = t as f32;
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

#[derive(Clone, Copy, Default)]
struct GPix {
    surface_h: f32,
    cell: f32,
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

#[derive(Clone, Copy)]
struct Surface {
    depth: f64,
    h: f32,
    cover: f32,
}

#[derive(Clone, Copy, PartialEq)]
struct GroundKey {
    camera: Camera,
    size: (usize, usize),
    range: f64,
    analysis: bool,
    scale: f64,
}

#[derive(PartialEq)]
struct Exposure {
    mode: CamMode,
    light: (V3, [f32; 9], [Rgb; 3]),
    gain: f32,
    ground_k: f32,
    haze: [f64; 3],
    ice: f32,
    thermal: Option<(ThermalLut, (f32, f32), f32)>,
}

struct GroundColours {
    exposure: Exposure,
    objects: Vec<(usize, usize)>,
    rgb: Vec<u8>,
}

struct Sunlight {
    horizontal: (f64, f64),
    min_tan: f64,
    steps: Vec<u8>,
}

struct GroundPass {
    preview: bool,
    stamp: Stamp,
    key: GroundKey,
    centre_depth: Option<f64>,
    surfaces: Vec<Surface>,
    material: Vec<GPix>,
    ground_seen: bool,
    sky_seen: bool,
    sky_grid: crate::sky::SkyGrid,
    sun: Option<(f64, f64, f64)>,
    colours: std::sync::Mutex<Vec<crate::memcap::Cached<GroundColours>>>,
    sunlight: std::sync::Mutex<Option<Arc<Sunlight>>>,
    shadows: std::sync::Mutex<Option<crate::memcap::Cached<overlap::Shadows>>>,
}

#[derive(Default)]
pub(crate) struct GroundCache {
    rays: std::sync::Mutex<Option<crate::memcap::Cached<WideAngle>>>,
    recent: std::sync::Mutex<Vec<crate::memcap::Cached<GroundPass>>>,
}

impl GroundCache {
    fn find(&self, ground: &Terrain, key: GroundKey) -> Option<Arc<GroundPass>> {
        let mut recent = self.recent.lock().unwrap_or_else(|e| e.into_inner());
        recent.retain(|entry| entry.present());
        let (at, pass) = recent.iter().enumerate().find_map(|(i, entry)| {
            let frame = entry.get()?;
            (!frame.preview && frame.key == key && frame.stamp.matches(ground)).then_some((i, frame))
        })?;
        let entry = recent.remove(at);
        recent.insert(0, entry);
        Some(pass)
    }

    fn recycle(&self, size: (usize, usize), full: bool) -> Option<(Vec<Surface>, Vec<GPix>)> {
        let mut recent = self.recent.lock().unwrap_or_else(|e| e.into_inner());
        let first = recent.first()?.get()?;
        let (index, old) = if first.preview || first.key.scale > 1.0 {
            (0, first)
        } else if full && recent.len() >= 3 {
            (recent.len() - 1, recent.last()?.get()?)
        } else {
            return None;
        };
        if old.key.size != size || Arc::strong_count(&old) > 2 { return None; }
        recent.remove(index);
        drop(recent);
        let pass = Arc::try_unwrap(old).ok()?;
        Some((pass.surfaces, pass.material))
    }

    fn keep(&self, pass: &Arc<GroundPass>) {
        let n = std::mem::size_of_val(pass.surfaces.as_slice()) + std::mem::size_of_val(pass.material.as_slice());
        let sky = if pass.sky_seen { crate::sky::SkyGrid::max_bytes(pass.key.size) } else { 0 };
        let entry = crate::memcap::Cached::new(pass, n + sky + pass.key.size.0.div_ceil(SUN_GROUP) * pass.key.size.1);
        let mut recent = self.recent.lock().unwrap_or_else(|e| e.into_inner());
        recent.retain(|v| v.get().is_some_and(|p| !p.preview && p.key.scale == 1.0));
        recent.insert(0, entry);
        recent.truncate(if pass.preview || pass.key.scale > 1.0 { 4 } else { 3 });
    }
}

// Lens coefficients are symmetric in both axes and independent of camera orientation.
struct WideAngle {
    key: (usize, usize, f64, f64),
    grid: Vec<[f64; 4]>,
}

#[derive(Default)]
pub(crate) struct PixelRays(Option<Arc<WideAngle>>);

impl GroundCache {
    pub(crate) fn pixel_rays(&self, p: &Projector) -> PixelRays {
        if p.s == 1.0 { return PixelRays::default(); }
        let key = (p.w, p.h, p.f, p.s);
        if let Some(old) = self.rays.lock().unwrap_or_else(|e| e.into_inner()).as_ref().and_then(|v| v.get()).filter(|v| v.key == key) {
            return PixelRays(Some(old));
        }
        let w = p.w.div_ceil(2);
        let count = w * p.h.div_ceil(2);
        let bytes = count * std::mem::size_of::<[f64; 4]>();
        let buffer = crate::memcap::reserve(crate::memcap::Work::Frame, bytes);
        let grid = (0..count).into_par_iter().map(|k| {
            let (x, y) = (p.cx - ((k % w) as f64 + 0.5), p.cy - ((k / w) as f64 + 0.5));
            let r = x.hypot(y);
            if r == 0.0 { return [0.0; 4]; }
            let (st, ct) = ((r * p.s / p.f).atan() / p.s).sin_cos();
            [x / r, y / r, st, ct]
        }).collect();
        let rays = Arc::new(WideAngle { key, grid });
        drop(buffer);
        *self.rays.lock().unwrap_or_else(|e| e.into_inner()) = Some(crate::memcap::Cached::new(&rays, bytes));
        PixelRays(Some(rays))
    }
}

impl PixelRays {
    #[inline]
    pub(crate) fn dir(&self, p: &Projector, i: usize, j: usize) -> V3 {
        if let Some(rays) = &self.0 {
            if rays.key == (p.w, p.h, p.f, p.s) {
                let (x, y) = (p.w - i - 1, p.h - j - 1);
                let [a, b, st, ct] = rays.grid[j.min(y) * p.w.div_ceil(2) + i.min(x)];
                if st == 0.0 { return p.fwd; }
                let dx = if i < x { -a } else { a };
                let dy = if j < y { -b } else { b };
                return (p.fwd * ct + (p.right * dx - p.up * dy) * st).unit();
            }
        }
        p.dir(i as f64 + 0.5, j as f64 + 0.5)
    }
}

impl March<'_> {
    fn sun(&self) -> Option<(f64, f64, f64)> {
        self.sun_up.then_some((self.sun_h.0, self.sun_h.1, self.sun_tan))
    }

    fn pass(&self, ground: &Terrain, proj: &Projector, key: GroundKey, cancel: &crate::detail::Cancel) -> Option<Arc<GroundPass>> {
        if let Some(frame) = ground.camera_cache.find(ground, key) { return Some(frame); }
        let stamp = ground.stamp();
        let (w, h) = key.size;
        let geo = self.geo;
        let moving = crate::detail::Grid::moving(w, h, key.scale);
        let mut overlap = ground.camera_cache.overlap(ground, key, proj);
        if let Some(old) = &mut overlap {
            old.relight(self, cancel)?;
        }
        let sun = if moving.is_some() || overlap.is_some() { self.sun() } else { None };
        let preview = overlap.is_some();
        let buffers = ground.camera_cache.recycle(key.size, moving.is_none() && !preview);
        let grid_memory = crate::memcap::reserve(crate::memcap::Work::Frame, geo.cells * 4);
        let memory = crate::memcap::reserve(crate::memcap::Work::Frame, w * h * (std::mem::size_of::<Surface>() + std::mem::size_of::<GPix>()));
        let mut grid = vec![-1.0f32; geo.cells];
        let mut columns = Vec::with_capacity(geo.cols.len());
        let mut rest = &mut grid[..];
        for b in &geo.bands {
            for (j, c) in geo.cols[b.col0..b.col0 + b.gw].iter().enumerate() {
                let (col, tail) = std::mem::take(&mut rest).split_at_mut(c.r1 - c.r0);
                rest = tail;
                if !col.is_empty() {
                    columns.push((self.cam.yaw + b.a_lo + (j as f64 + 0.5) * b.da, c.r0, col));
                }
            }
        }
        columns.into_par_iter().for_each(|(az, r0, col)| {
            if !cancel.stopped() { self.column(az, r0, col); }
        });
        cancel.check()?;
        let (surfaces, material, ground_seen) = if let Some(nodes) = moving {
            let (surfaces, material) = self.moving(proj, &grid, nodes, cancel, buffers.unwrap_or_default(), overlap.as_ref());
            let ground_seen = surfaces.par_iter().any(|s| s.depth >= 0.0);
            (surfaces, material, ground_seen)
        } else if let Some(old) = &overlap {
            let (mut surfaces, mut material) = buffers.unwrap_or_default();
            (0..w * h).into_par_iter().map_init(|| self.gen.sampler(), |sm, k| {
                if cancel.stopped() { return (Surface::SKY, GPix::default()); }
                if let Some(sample) = old.sample(proj, &self.rays, k) { return sample; }
                let d = self.rays.dir(proj, k % w, k / w);
                let s = self.intersect(d, &grid);
                let mut hit = self.material(proj, k, s, key.scale, Some(d), sm);
                if s.depth >= 0.0 && self.sun_up { hit.shadow = -1.0; }
                (s, hit)
            }).unzip_into_vecs(&mut surfaces, &mut material);
            self.light_samples(proj, &mut material, |k| k, cancel);
            let ground_seen = surfaces.par_iter().any(|s| s.depth >= 0.0);
            (surfaces, material, ground_seen)
        } else {
            let (mut surfaces, mut material) = buffers.unwrap_or_default();
            (0..w * h).into_par_iter().map(|k| {
                if cancel.stopped() { return Surface::SKY; }
                let dir = self.rays.dir(proj, k % w, k / w);
                self.intersect(dir, &grid)
            }).collect_into_vec(&mut surfaces);
            cancel.check()?;
            let ground_seen = surfaces.par_iter().any(|s| s.depth >= 0.0);
            if ground_seen {
                surfaces.par_iter().enumerate().map_init(|| self.gen.sampler(), |sm, (k, s)| {
                    if cancel.stopped() { return GPix::default(); }
                    self.material(proj, k, *s, key.scale, None, sm)
                }).collect_into_vec(&mut material);
            } else {
                material = Vec::new();
            }
            (surfaces, material, ground_seen)
        };
        cancel.check()?;
        let centre_depth = ground_seen.then(|| self.intersect(proj.fwd, &grid).depth).filter(|&t| t >= 0.0);
        drop(grid);
        drop(grid_memory);
        let sky_seen = surfaces.par_iter().any(|s| s.cover < 0.995);
        let mut pass = GroundPass { preview, stamp, key, centre_depth, surfaces, material, ground_seen, sky_seen, sky_grid: Default::default(), sun, colours: Default::default(), sunlight: Default::default(), shadows: Default::default() };
        if !preview && key.scale == 1.0 && ground_seen && self.sun_up {
            let light = self.sunlight(proj, &pass);
            let groups = w.div_ceil(SUN_GROUP);
            pass.material.par_chunks_mut(w).enumerate().for_each(|(j, row)| {
                if cancel.stopped() { return; }
                for (i, h) in row.iter_mut().enumerate() {
                    if pass.surfaces[j * w + i].depth >= 0.0 {
                        *h = self.light(*h, || self.rays.dir(proj, i, j), light.steps[j * groups + i / SUN_GROUP]);
                    }
                }
            });
            cancel.check()?;
            pass.sun = self.sun();
        }
        let pass = Arc::new(pass);
        drop(memory);
        ground.camera_cache.keep(&pass);
        Some(pass)
    }

    fn sunlight(&self, proj: &Projector, pass: &GroundPass) -> Arc<Sunlight> {
        if let Some(sun) = pass.sunlight.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            if (self.sun_h.0 - sun.horizontal.0).abs() <= SUN_DRIFT && (self.sun_h.1 - sun.horizontal.1).abs() <= SUN_DRIFT && self.sun_tan >= sun.min_tan {
                return sun.clone();
            }
        }
        let groups = proj.w.div_ceil(SUN_GROUP);
        let steps = (0..groups * proj.h).into_par_iter().map(|k| {
            let (row, first) = (k / groups, (k % groups) * SUN_GROUP);
            let start = row * proj.w + first;
            let n = SUN_GROUP.min(proj.w - first);
            self.shadow_steps(&pass.material[start..start + n], |i| self.rays.dir(proj, first + i, row))
        }).collect();
        let sun = Arc::new(Sunlight { horizontal: self.sun_h, min_tan: self.sun_tan - SUN_DRIFT, steps });
        *pass.sunlight.lock().unwrap_or_else(|e| e.into_inner()) = Some(sun.clone());
        sun
    }

    fn light_samples(&self, proj: &Projector, samples: &mut [GPix], index: impl Fn(usize) -> usize + Sync, cancel: &crate::detail::Cancel) {
        if !self.sun_up { return; }
        samples.par_chunks_mut(SUN_GROUP).enumerate().for_each(|(group, span)| {
            if cancel.stopped() || span.iter().all(|hit| hit.shadow >= 0.0) { return; }
            let direction = |i| {
                let k = index(group * SUN_GROUP + i);
                self.rays.dir(proj, k % proj.w, k / proj.w)
            };
            let steps = self.shadow_steps(span, direction);
            for (i, hit) in span.iter_mut().enumerate() {
                if hit.shadow < 0.0 {
                    *hit = self.light(*hit, || direction(i), steps);
                }
            }
        });
    }

    // Only skip the tail where every supporting terrain vertex clears every ray's penumbra.
    fn shadow_steps(&self, span: &[GPix], direction: impl Fn(usize) -> V3) -> u8 {
        let hit = span[0];
        if hit.cell == 0.0 { return SUN_STEPS; }
        let mut lo = [f64::MAX; 3];
        let mut hi = [f64::MIN; 2];
        for (i, p) in span.iter().enumerate() {
            if hit.cell != p.cell { return SUN_STEPS; }
            let dir = direction(i);
            let (x, y) = (self.cam.x + dir.x * p.depth as f64, self.cam.y + dir.y * p.depth as f64);
            lo[0] = lo[0].min(x);
            lo[1] = lo[1].min(y);
            lo[2] = lo[2].min(p.surface_h as f64);
            hi[0] = hi[0].max(x);
            hi[1] = hi[1].max(y);
        }
        let mut t = (0.7 * hit.cell as f64).max(0.05);
        let mut steps = 0;
        for step in 1..=SUN_STEPS {
            let z = lo[2] + t * (self.sun_tan - SUN_DRIFT);
            if z > self.ceiling { break; }
            let (dx, dy) = (self.sun_h.0 * t, self.sun_h.1 * t);
            let padding = 1e-5 + t * SUN_DRIFT;
            let (x0, x1) = (lo[0] + dx - padding, hi[0] + dx + padding);
            let (y0, y1) = (lo[1] + dy - padding, hi[1] + dy + padding);
            let (cx, cy) = (self.cam.x, self.cam.y);
            let near = ((cx - cx.clamp(x0, x1)).powi(2) + (cy - cy.clamp(y0, y1)).powi(2)).sqrt();
            let far = ((cx - x0).abs().max((cx - x1).abs()).powi(2) + (cy - y0).abs().max((cy - y1).abs()).powi(2)).sqrt();
            let k = Terrain::level_for_distance(near);
            let last = Terrain::level_for_distance(far);
            let dt = (0.5 * self.tv.lv[k].cell).max(0.28 * t);
            if dt != (0.5 * self.tv.lv[last].cell).max(0.28 * t) { return SUN_STEPS; }
            let end = if last + 1 < LEVELS && far > Terrain::level_reach(last) * 0.8 { last + 1 } else { last };
            let limit = z - SUN_PENUMBRA * t - 0.02;
            for lv in &self.tv.lv[k..=end] {
                if !lv.covers(x0, y0) || !lv.covers(x1, y1) { return SUN_STEPS; }
                let index = |v: f64| (v / lv.cell - 0.5).floor() as i64;
                let (left, top, right, bottom) = (index(x0), index(y0), index(x1) + 1, index(y1) + 1);
                let vertices = (right + 1 - left) * (bottom + 1 - top);
                if vertices > 10 * SUN_GROUP as i64 || (top..=bottom).any(|j| {
                    (left..=right).any(|i| lv.cells[lv.idx(i, j)].h as f64 >= limit)
                }) { steps = step; }
            }
            t += dt;
            if t > 4000.0 { break; }
        }
        steps
    }

    fn light(&self, mut hit: GPix, dir: impl FnOnce() -> V3, steps: u8) -> GPix {
        hit.shadow = if !self.sun_up {
            0.0
        } else if steps == 0 {
            if self.faces_sun(hit.n) { 1.0 } else { 0.0 }
        } else {
            let dir = dir();
            let horizontal = (dir.x * dir.x + dir.y * dir.y).sqrt().max(1e-12);
            let d = horizontal * hit.depth as f64;
            let x = self.cam.x + dir.x / horizontal * d;
            let y = self.cam.y + dir.y / horizontal * d;
            self.shadow(x, y, hit.surface_h as f64 + 0.01, hit.n, hit.cell as f64, steps)
        };
        hit
    }
}

impl March<'_> {
    fn material(&self, proj: &Projector, k: usize, s: Surface, scale: f64, ray: Option<V3>, sm: &mut Sampler) -> GPix {
        if s.depth < 0.0 { return GPix::default(); }
        let (x, y) = ((k % proj.w) as f64 + 0.5, (k / proj.w) as f64 + 0.5);
        let dir = ray.unwrap_or_else(|| self.rays.dir(proj, k % proj.w, k / proj.w));
        let h = (dir.x * dir.x + dir.y * dir.y).sqrt().max(1e-12);
        let d = h * s.depth;
        let z = if self.fine_rays() { self.cam.z + dir.z * s.depth + sag(d) } else { s.h as f64 };
        let mut hit = self.shade(dir.x / h, dir.y / h, d, z, proj.footprint(x, y) * scale, sm);
        hit.depth = s.depth as f32;
        hit
    }

    fn moving(&self, proj: &Projector, depth: &[f32], grid: crate::detail::Grid, cancel: &crate::detail::Cancel,
              (mut surfaces, mut material): (Vec<Surface>, Vec<GPix>), overlap: Option<&overlap::Overlap>) -> (Vec<Surface>, Vec<GPix>) {
        let n = grid.len();
        let _memory = crate::memcap::reserve(crate::memcap::Work::Frame, n * std::mem::size_of::<(Surface, GPix)>());
        let sample = |k: usize, sm: &mut Sampler| {
            if cancel.stopped() { return (Surface::SKY, GPix::default()); }
            if let Some(hit) = overlap.and_then(|old| old.sample(proj, &self.rays, k)) { return hit; }
            let d = self.rays.dir(proj, k % proj.w, k / proj.w);
            let surface = self.intersect(d, depth);
            let mut hit = self.material(proj, k, surface, proj.detail.ground.scale, Some(d), sm);
            if surface.depth >= 0.0 && self.sun_up { hit.shadow = -1.0; }
            (surface, hit)
        };
        let (mut points, mut hits) = (Vec::new(), Vec::new());
        (0..n).into_par_iter().map_init(|| self.gen.sampler(), |sm, i| sample(grid.index(i), sm)).unzip_into_vecs(&mut points, &mut hits);
        self.light_samples(proj, &mut hits, |k| grid.index(k), cancel);
        (0..proj.w * proj.h).into_par_iter().map(|k| {
            if cancel.stopped() { return (Surface::SKY, GPix::default()); }
            let (idx, blend) = grid.corners(k);
            if let Some(corner) = blend.knot() {
                return (points[idx[corner]], hits[idx[corner]]);
            }
            if let Some(hit) = overlap.and_then(|old| old.sample(proj, &self.rays, k)) { return hit; }
            let points = idx.map(|i| points[i]);
            let weights = blend.weights();
            let covered: [f32; 4] = std::array::from_fn(|i| weights[i] * points[i].cover);
            let cover = covered.iter().sum::<f32>();
            if cover <= 0.001 { return (Surface::SKY, GPix::default()); }
            // Inverse range interpolates a slanting ground plane. Sky samples affect only coverage.
            let weighted = |a: [f32; 4]| {
                (covered[0] * a[0] + covered[1] * a[1] + covered[2] * a[2] + covered[3] * a[3]) / cover
            };
            let depth = 1.0 / weighted(points.map(|p| (p.depth as f32).max(1e-6).recip()));
            let surface = Surface { depth: depth as f64, h: weighted(points.map(|p| p.h)), cover: cover.min(1.0) };
            let hits = idx.map(|i| hits[i]);
            let mut normal: [f32; 3] = std::array::from_fn(|c| weighted(hits.map(|a| a.n[c])));
            let mag = (normal[0].powi(2) + normal[1].powi(2) + normal[2].powi(2)).sqrt().max(1e-6);
            normal.iter_mut().for_each(|c| *c /= mag);
            let hit = GPix {
                depth, h: surface.h, n: normal,
                surface_h: weighted(hits.map(|a| a.surface_h)), cell: weighted(hits.map(|a| a.cell)),
                alb: std::array::from_fn(|c| weighted(hits.map(|a| a.alb[c]))),
                shadow: weighted(hits.map(|a| a.shadow)), ti: weighted(hits.map(|a| a.ti)),
                rough: weighted(hits.map(|a| a.rough)), rock: weighted(hits.map(|a| a.rock)),
            };
            (surface, hit)
        }).unzip_into_vecs(&mut surfaces, &mut material);
        (surfaces, material)
    }
}

impl Surface {
    const SKY: Self = Self { depth: -1.0, h: 0.0, cover: 0.0 };
}

/// The ground buffer: rows a fixed angle `da` apart in elevation, grouped into bands that each have columns of their own
/// azimuths, so that near the zenith and the nadir the columns are no closer together on the sky than the rows. Each column
/// holds only the rows that the picture needs at its azimuth.
struct GGeo {
    slopes: Vec<(f64, f64)>,
    e_hi: f64,
    /// The angle between two rows, and the most there is between two columns: the size of a sample on the sky.
    da: f64,
    gh: usize,
    bands: Vec<GBand>,
    band_of_row: Vec<u32>,
    cols: Vec<GCol>,
    /// The samples of all the columns.
    cells: usize,
}

/// The columns of a band of rows.
struct GBand {
    a_lo: f64,
    da: f64,
    gw: usize,
    full: bool,
    /// Its first column in `GGeo::cols`.
    col0: usize,
}

/// The rows `r0..r1` of a column, stored from `off` on in the buffer.
#[derive(Clone, Copy)]
struct GCol {
    r0: usize,
    r1: usize,
    off: usize,
}

fn wrap_pi(a: f64) -> f64 {
    let t = (a + std::f64::consts::PI).rem_euclid(TAU);
    t - std::f64::consts::PI
}

impl GGeo {
    fn new(p: &Projector, yaw: f64) -> GGeo {
        let (w, h) = (p.w as f64, p.h as f64);
        // the outline of the picture, a point about every two pixels, in order around it
        let (nx, ny) = (((w / 2.0).ceil() as usize).max(24), ((h / 2.0).ceil() as usize).max(24));
        let mut outline = Vec::with_capacity(2 * (nx + ny));
        for i in 0..nx {
            outline.push((i as f64 / nx as f64 * w, 0.0));
        }
        for i in 0..ny {
            outline.push((w, i as f64 / ny as f64 * h));
        }
        for i in 0..nx {
            outline.push((w - i as f64 / nx as f64 * w, h));
        }
        for i in 0..ny {
            outline.push((0.0, h - i as f64 / ny as f64 * h));
        }
        let (mut a_min, mut a_max, mut e_min, mut e_max) = (f64::MAX, f64::MIN, f64::MAX, f64::MIN);
        let pts: Vec<(f64, f64)> = outline
            .iter()
            .map(|&(x, y)| {
                let d = p.dir(x, y);
                let (a, e) = (wrap_pi(d.x.atan2(d.y) - yaw), d.z.clamp(-1.0, 1.0).asin());
                a_min = a_min.min(a);
                a_max = a_max.max(a);
                e_min = e_min.min(e);
                e_max = e_max.max(e);
                (a, e)
            })
            .collect();
        let within = |d: V3, m: f64| p.project(d).is_some_and(|(x, y)| x >= -m && x <= w + m && y >= -m && y <= h + m);
        let (up, down) = (V3::new(0.0, 0.0, 1.0), V3::new(0.0, 0.0, -1.0));
        let (zenith, nadir) = (within(up, 0.0), within(down, 0.0));
        if zenith {
            e_max = std::f64::consts::FRAC_PI_2;
        }
        if nadir {
            e_min = -std::f64::consts::FRAC_PI_2;
        }
        let full = zenith || nadir || a_max - a_min > 3.0;
        // a pole on or just beyond the edge: every column reaches it
        let poles = (within(up, 8.0), within(down, 8.0));
        let cap = MAX_GBUF_PIXELS.max(GBUF_PER_PIXEL * p.w * p.h);
        let mut da = 0.9 / p.f * crate::detail::Grid::spacing(p.w, p.h, p.detail.ground.scale) as f64;
        loop {
            let g = GGeo::layout(&pts, da, (a_min, a_max), (e_min, e_max), full, poles);
            if g.cells <= cap {
                return g;
            }
            da *= 1.12;
        }
    }

    /// The buffer with rows `da` apart for the picture of the outline `pts` (azimuth, elevation).
    fn layout(pts: &[(f64, f64)], da: f64, (a_min, a_max): (f64, f64), (e_min, e_max): (f64, f64), full: bool, (zenith, nadir): (bool, bool)) -> GGeo {
        use std::f64::consts::{FRAC_PI_2, PI};
        let margin = 3.0 * da;
        let e_hi = (e_max + margin).min(FRAC_PI_2);
        let e_lo = (e_min - margin).max(-FRAC_PI_2);
        let gh = (((e_hi - e_lo) / da).ceil() as usize).max(2);
        // how wide a row is on the sky: the cosine of its elevation nearest the horizon
        let width = |r: usize| {
            let (top, bottom) = (e_hi - r as f64 * da, e_hi - (r + 1) as f64 * da);
            let e = if top >= 0.0 && bottom <= 0.0 { 0.0 } else { top.abs().min(bottom.abs()).min(FRAC_PI_2) };
            e.cos().max(0.25 * da)
        };
        let widest = (0..gh).map(width).fold(0.0, f64::max);
        // rows within a factor of the square root of 2 in width share their columns
        let octave = |r: usize| (2.0 * (widest / width(r)).log2()).floor() as i32;
        let mut bands = Vec::new();
        let mut band_of_row = Vec::with_capacity(gh);
        let mut r = 0;
        while r < gh {
            let k = octave(r);
            let mut end = r;
            let mut wide = 0.0f64;
            while end < gh && octave(end) == k {
                wide = wide.max(width(end));
                band_of_row.push(bands.len() as u32);
                end += 1;
            }
            let step = da / wide;
            let (a_lo, step, gw) = if full {
                let gw = ((TAU / step).ceil() as usize).max(3);
                (-PI, TAU / gw as f64, gw)
            } else {
                let a_lo = a_min - 3.0 * step;
                (a_lo, step, (((a_max + 3.0 * step - a_lo) / step).ceil() as usize).max(2))
            };
            bands.push((r, end, GBand { a_lo, da: step, gw, full, col0: 0 }));
            r = end;
        }
        // the elevations each column needs: those of the outline within a column and a half of it, and the poles
        let mut col0 = 0;
        for (_, _, b) in &mut bands {
            b.col0 = col0;
            col0 += b.gw;
        }
        let mut lo = vec![if nadir { -FRAC_PI_2 } else { f64::MAX }; col0];
        let mut hi = vec![if zenith { FRAC_PI_2 } else if nadir { -FRAC_PI_2 } else { f64::MIN }; col0];
        if zenith && !nadir {
            lo.fill(FRAC_PI_2);
        }
        for (i, &(a1, e1)) in pts.iter().enumerate() {
            let (a2, e2) = pts[(i + 1) % pts.len()];
            let turn = wrap_pi(a2 - a1);
            let (s_lo, s_hi) = (a1 + turn.min(0.0), a1 + turn.max(0.0));
            let (el_lo, el_hi) = (e1.min(e2), e1.max(e2));
            for (_, _, b) in &bands {
                let j0 = ((s_lo - 1.5 * b.da - b.a_lo) / b.da - 0.5).ceil() as i64;
                let j1 = ((s_hi + 1.5 * b.da - b.a_lo) / b.da - 0.5).floor() as i64;
                for j in j0..=j1.min(j0 + b.gw as i64 - 1) {
                    let j = if b.full { j.rem_euclid(b.gw as i64) } else { j };
                    if j < 0 || j >= b.gw as i64 {
                        continue;
                    }
                    let k = b.col0 + j as usize;
                    lo[k] = lo[k].min(el_lo);
                    hi[k] = hi[k].max(el_hi);
                }
            }
        }
        let mut cols = Vec::with_capacity(col0);
        let mut off = 0;
        for (br0, br1, b) in &bands {
            for k in b.col0..b.col0 + b.gw {
                let (r0, r1) = if lo[k] > hi[k] {
                    (*br0, *br0)
                } else {
                    let r0 = (((e_hi - hi[k] - margin) / da - 0.5).ceil().max(0.0) as usize).clamp(*br0, *br1);
                    let r1 = ((((e_hi - lo[k] + margin) / da - 0.5).floor() + 1.0).max(0.0) as usize).clamp(r0, *br1);
                    (r0, r1)
                };
                cols.push(GCol { r0, r1, off });
                off += r1 - r0;
            }
        }
        let slope = |e: f64| if e <= -FRAC_PI_2 { f64::NEG_INFINITY } else if e >= FRAC_PI_2 { f64::INFINITY } else { e.tan() };
        let slopes = (0..=gh).map(|row| (slope(e_hi - (row as f64 - 0.5) * da), slope(e_hi - row as f64 * da))).collect();
        GGeo { e_hi, da, gh, slopes, bands: bands.into_iter().map(|(_, _, b)| b).collect(), band_of_row, cols, cells: off }
    }

    /// The band of the row `y`.
    fn band(&self, y: usize) -> &GBand {
        &self.bands[self.band_of_row[y] as usize]
    }

    /// Where the sample of the column `x` of the band `b` in the row `y` is in the buffer, if it has one.
    fn cell(&self, b: &GBand, x: i64, y: usize) -> Option<usize> {
        let x = if b.full { x.rem_euclid(b.gw as i64) } else { x };
        if x < 0 || x >= b.gw as i64 {
            return None;
        }
        let c = self.cols[b.col0 + x as usize];
        (c.r0..c.r1).contains(&y).then(|| c.off + y - c.r0)
    }

    /// The four samples around the azimuth `az` (from the camera's) and the elevation `el`, two in each of the rows above
    /// and below it, and their bilinear weights.
    fn corners(&self, az: f64, el: f64) -> ([Option<usize>; 4], [f32; 4]) {
        let fy = (self.e_hi - el) / self.da - 0.5;
        let y0 = fy.floor();
        let ty = (fy - y0) as f32;
        // each of the two rows has the columns of its band
        let mut w = [0.0f32; 4];
        let mut cells = [None; 4];
        for (r, (y, wy)) in [(y0 as i64, 1.0 - ty), (y0 as i64 + 1, ty)].into_iter().enumerate() {
            // above and below the buffer the nearest row stands in
            let y = y.clamp(0, self.gh as i64 - 1) as usize;
            let b = self.band(y);
            let fx = (az - b.a_lo) / b.da - 0.5;
            let x0 = fx.floor();
            let tx = (fx - x0) as f32;
            w[2 * r] = (1.0 - tx) * wy;
            w[2 * r + 1] = tx * wy;
            cells[2 * r] = self.cell(b, x0 as i64, y);
            cells[2 * r + 1] = self.cell(b, x0 as i64 + 1, y);
        }
        (cells, w)
    }
}

/// How far a column is marched on from `d` metres out over cells of `cell` metres: never more than a cell, so that no
/// crest of the distant ground falls between two samples.
fn march_step(cell: f64, d: f64) -> f64 {
    (0.6 * cell).max(0.002 * d).min(cell)
}

// A ridge can be as narrow as one post of the bilinear height grid.
fn next_post(x: f64, dx: f64, cell: f64) -> f64 {
    if dx.abs() < 1e-12 {
        return f64::INFINITY;
    }
    let u = (x / cell - 0.5) * dx.signum();
    let ahead = (u + 1e-8).floor() + 1.0 - u;
    ahead * cell / dx.abs()
}

struct March<'a> {
    rays: PixelRays,
    tv: TView<'a>,
    /// The ground model of the terrain, for what a pixel finer than its cells shows (`Generator::detail`).
    gen: &'a Generator,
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
    /// Marches the column at the azimuth `az` that holds the rows from `r0` on.
    fn column(&self, az: f64, r0: usize, col: &mut [f32]) {
        let g = self.geo;
        let (sa, ca) = az.sin_cos();
        let (cx, cy, eye) = (self.cam.x, self.cam.y, self.cam.z);
        let (r_lo, r_hi) = (r0 as i64, (r0 + col.len()) as i64);
        let mut r_top = r_hi;
        let mut d = 0.0f64;
        let mut prev: Option<(f64, f64, f64)> = None;
        let mut slopes = g.slopes[r_top as usize];
        let mut level = 0;
        let mut reach = Terrain::level_reach(level);
        while d < self.max_range && r_top > r_lo {
            let (x, y) = (cx + sa * d, cy + ca * d);
            while d > reach && level + 1 < LEVELS {
                level += 1;
                reach = Terrain::level_reach(level);
            }
            let (k, mix) = self.tv.pick_level(x, y, d, level);
            let lv = &self.tv.lv[k];
            let (height, next) = lv.height_step(x, y, sa, ca);
            let height = if mix > 0.0 { lerp(height, self.tv.lv[k + 1].height(x, y), mix as f32) } else { height };
            let h = height as f64;
            let z = h - eye - sag(d);
            if d == 0.0 || z >= slopes.0 * d {
                let el = z.atan2(d);
                let r_new = (((g.e_hi - el) / g.da - 0.5).ceil() as i64).clamp(r_lo, r_top);
                let prev = prev.map(|(pd, pz, ph)| (pd, pz.atan2(pd), ph));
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
                    col[(r - r_lo) as usize] = (dr * dr + (hr - sag(dr) - eye).powi(2)).sqrt() as f32;
                }
                r_top = r_new;
                slopes = g.slopes[r_top as usize];
            }
            prev = Some((d, z, h));
            d += march_step(lv.cell, d).min(next);
            // nothing farther rises into the rows that are left: the highest ground there is, sunk as the planet curves
            if self.ceiling - eye - sag(d) < slopes.1 * d {
                break;
            }
        }
    }

    // At high magnification one f32 step in altitude can move a grazing ray by hundreds of pixels.
    fn fine_rays(&self) -> bool {
        self.geo.da < 8e-5
    }

    fn intersect(&self, dir: V3, grid: &[f32]) -> Surface {
        let az = wrap_pi(dir.x.atan2(dir.y) - self.cam.yaw);
        let el = dir.z.clamp(-1.0, 1.0).asin();
        let (cells, weights) = self.geo.corners(az, el);
        let (mut near, mut far, mut depth, mut cover) = (f32::INFINITY, 0.0f32, 0.0, 0.0);
        for (c, weight) in cells.into_iter().zip(weights) {
            if let Some(t) = c.map(|k| grid[k]).filter(|t| *t >= 0.0) {
                near = near.min(t);
                far = far.max(t);
                depth += t * weight;
                cover += weight;
            }
        }
        if !near.is_finite() {
            return Surface::SKY;
        }
        let horizontal = (dir.x * dir.x + dir.y * dir.y).sqrt();
        let eye = self.cam.z;
        let gap = |t: f64| {
            let d = t * horizontal;
            let (x, y) = (self.cam.x + dir.x * t, self.cam.y + dir.y * t);
            let h = if self.fine_rays() { self.tv.precise_height(x, y, d) } else { self.tv.height(x, y, d) as f64 };
            (eye + dir.z * t + sag(d) - h, h as f32)
        };
        let (near, far) = (near as f64, far as f64);
        let cell = self.tv.lv[Terrain::level_for_distance(near * horizontal)].cell;
        let pad = 2.0 * cell + near * self.geo.da * 2.0;
        let start = (near - pad).max(0.0);
        let end = (far + pad).min(self.max_range / horizontal.max(1e-12));
        let eps = if self.fine_rays() { (near * self.geo.da * 0.0001).clamp(1e-10, 1e-6) } else { (cell * 0.0005).max(0.00001) };
        let hit = |t: f64, h| Surface { depth: if self.fine_rays() { t } else { t as f32 as f64 }, h, cover: cover.clamp(0.5, 1.0) };
        if cover >= 0.999 && far - near < pad * 2.0 {
            let mut t = (depth / cover) as f64;
            let mut slope = dir.z + t * horizontal * horizontal / PLANET_R;
            let (mut prev, mut old) = (t, 0.0);
            for k in 0..6 {
                let (err, h) = gap(t);
                if err.abs() <= eps && t <= end {
                    return hit(t, h);
                }
                if k > 0 {
                    slope = (err - old) / (t - prev);
                }
                if slope.abs() < 1e-7 {
                    break;
                }
                let next = t - err / slope;
                if !(start..=end).contains(&next) {
                    break;
                }
                (prev, old, t) = (t, err, next);
            }
        }
        // Depth jumps and silhouettes need the first crossing on this ray.
        let mut lo = start;
        let mut above = gap(lo).0;
        if above <= 0.0 {
            lo = 0.0;
            above = gap(lo).0;
        }
        let limit = self.max_range / horizontal.max(1e-12);
        while lo < limit {
            let d = lo * horizontal;
            if lo >= end && dir.z + d * horizontal / PLANET_R >= 0.0 && eye + dir.z * lo + sag(d) > self.ceiling {
                break;
            }
            let k = Terrain::level_for_distance(d);
            let cell = self.tv.lv[k].cell;
            let step = (cell / horizontal.max(1e-12)).min(limit - lo)
                .min(next_post(self.cam.x + dir.x * lo, dir.x, cell))
                .min(next_post(self.cam.y + dir.y * lo, dir.y, cell));
            let mut hi = lo + step;
            if hi <= lo {
                break;
            }
            let (mut below, mut h) = gap(hi);
            if below <= 0.0 {
                for _ in 0..12 {
                    if below.abs() < eps {
                        break;
                    }
                    let f = (above / (above - below)).clamp(0.1, 0.9);
                    let mid = lo + f * (hi - lo);
                    let (err, z) = gap(mid);
                    if err.abs() <= eps {
                        return hit(mid, z);
                    }
                    if err > 0.0 {
                        (lo, above) = (mid, err);
                    } else {
                        (hi, below, h) = (mid, err, z);
                    }
                }
                return hit(hi, h);
            }
            (lo, above) = (hi, below);
        }
        Surface::SKY
    }

    /// Surface attributes at ground distance `d` along an azimuth.
    fn shade(&self, sa: f64, ca: f64, d: f64, h_seg: f64, angle: f64, sm: &mut Sampler) -> GPix {
        let (x, y) = (self.cam.x + sa * d, self.cam.y + ca * d);
        let (s, cell, [xp, xm, yp, ym]) = self.tv.stencil(x, y, d);
        let e = cell.max(0.1);
        let hx = (xp - xm) as f64 / (2.0 * e);
        let hy = (yp - ym) as f64 / (2.0 * e);
        let (mut gx, mut gy) = (hx, hy);
        let mut alb = s.albedo;
        let eye_dz = h_seg - sag(d) - self.cam.z;
        let depth = (d * d + eye_dz * eye_dz).sqrt();
        let px_m = (depth * angle).max(1e-4);
        // the imagery and the detail below it that the pixel resolves and the cells (the ground the rover drives on) do not
        if !self.plain {
            let sub = self.gen.detail(x, y, cell, px_m, hx.hypot(hy), sm);
            for a in alb.iter_mut() {
                *a *= sub.shade;
            }
            gx += sub.gx;
            gy += sub.gy;
        }
        // sub-cell pebbles and grain, faded out where a pixel cannot resolve them
        // the noise is anchored in 3D so steep faces do not smear into vertical streaks
        let (x, y) = (x + 1.3 * h_seg, y + 0.9 * h_seg);
        if px_m < 0.25 && !self.plain {
            // stronger the higher the randomness level, as the rest of the detail below the data
            let gain = self.gen.detail_gain();
            let strength = (0.35 + 0.5 * (s.rock + s.rough / 255.0).min(1.0)) * gain.sqrt();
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
                dv += 0.22 * gain * fade * (v0 - 0.5);
            }
            for a in alb.iter_mut() {
                *a *= (1.0 + dv).max(0.2);
            }
        }
        let inv = 1.0 / (gx * gx + gy * gy + 1.0).sqrt();
        let n = [(-gx * inv) as f32, (-gy * inv) as f32, inv as f32];
        GPix { surface_h: s.h, cell: cell as f32, depth: depth as f32, n, shadow: 0.0, alb, ti: s.ti, rough: s.rough, rock: s.rock, h: h_seg as f32 }
    }

    fn faces_sun(&self, n: [f32; 3]) -> bool {
        n[0] as f64 * self.sun_h.0 + n[1] as f64 * self.sun_h.1 + n[2] as f64 * self.sun_tan >= 0.0
    }

    /// Soft shadow of the terrain towards the Sun: 1 lit, 0 in shadow.
    fn shadow(&self, x: f64, y: f64, z: f64, n: [f32; 3], cell: f64, steps: u8) -> f32 {
        let (hx, hy) = self.sun_h;
        // a surface turned away from the Sun is dark whatever lies beyond
        if !self.faces_sun(n) {
            return 0.0;
        }
        let mut t = (0.7 * cell).max(0.05);
        let mut occl = 0.0f32;
        let (cx, cy) = (self.cam.x, self.cam.y);
        for _ in 0..steps {
            let (qx, qy) = (x + hx * t, y + hy * t);
            let zr = z + self.sun_tan * t;
            if zr > self.ceiling {
                break;
            }
            let dcam = ((qx - cx).powi(2) + (qy - cy).powi(2)).sqrt();
            let (height, step) = self.tv.height_cell(qx, qy, dcam);
            let hh = height as f64;
            let o = (0.5 + (hh - zr) / (2.0 * SUN_PENUMBRA * t + 0.02)).clamp(0.0, 1.0) as f32;
            if o > occl {
                occl = o;
                if occl >= 1.0 {
                    break;
                }
            }
            t += (0.5 * step).max(0.28 * t);
            if t > 4000.0 {
                break;
            }
        }
        1.0 - occl
    }
}

// ---------------------------------------------------------------------------------------------
// final pixels

type Hit = GPix;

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

/// Local hit, front and left of the object, and the distance already travelled by the ray.
fn cast_visible(objects: &[ObjInst], v: &Visible, dir: V3, i: i64, j: i64) -> Option<(rayobj::Hit, V3, V3, f64)> {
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
    // Move along the ray in double precision before intersecting centimetre-scale parts on distant ground.
    let advance = (dir.dot(v.rel) - v.rad - 1.0).max(0.0);
    let rel = dir * advance - v.rel;
    let o = [rel.dot(fwd) as f32, rel.dot(left) as f32, rel.z as f32];
    let d = [dir.dot(fwd) as f32, dir.dot(left) as f32, dir.z as f32];
    rayobj::cast(ob.parts, o, d).map(|hit| (hit, fwd, left, advance))
}

struct Frame<'a> {
    scene: &'a Scene<'a>,
    cam: &'a Camera,
    set: &'a Settings,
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
    /// The temperatures that the sky of a view without air is spread over where it has a display of its own beside the
    /// ground's (two exposures, `sky_kelvin`); None where it is shown over `t_range` as it is.
    sky_range: Option<(f32, f32)>,
    vis: &'a [Visible],
    beta: f64,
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

pub(crate) struct Tone([f32; 0x7f81]);

impl Tone {
    pub(crate) fn table() -> &'static Self {
        static TABLE: std::sync::LazyLock<Tone> = std::sync::LazyLock::new(|| Tone(std::array::from_fn(|i| {
            let v = f32::from_bits((i as u32) << 16).min(f32::MAX);
            tone(v) * 255.0
        })));
        &TABLE
    }

    pub(crate) fn rgb(&self, v: Rgb, gain: f32, n: f32) -> [u8; 3] {
        v.map(|c| self.byte(c * gain, n))
    }

    #[inline]
    fn byte(&self, v: f32, n: f32) -> u8 {
        if v.max(0.0) == 0.0 { return (n + 0.5) as u8; }
        let bits = v.to_bits();
        let k = (bits >> 16) as usize;
        if (0x80..0x7f80).contains(&k) {
            let frac = (bits & 65535) as f32 * (1.0 / 65536.0);
            let level = lerp(self.0[k], self.0[k + 1], frac) + n + 0.5;
            // Each interval spans at most 1/128 of its input. Use the curve near a rounding boundary.
            if (level - level.floor() - 0.5).abs() < 0.499 { return level as u8; }
        }
        (tone(v) * 255.0 + n + 0.5) as u8
    }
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
fn elevation_range(g: &[Surface]) -> (f32, f32) {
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

/// The temperature (K) that a thermal camera sees of the sky where no air is before it (`SkyModel::without_air`), as an
/// orbiter's does (`orbview`): that of the warm dust of the Milky Way where the maps of `view` are here
/// (`SkyModel::infrared_kelvin`), else the 3 K of open space.
fn space_kelvin(sky: &SkyModel, view: Option<&crate::skymaps::View>, dir: V3) -> f32 {
    sky.infrared_kelvin(view, dir).unwrap_or(3.0)
}

/// The temperatures between which the display of the thermal camera is spread for such a sky, as an orbiter's is for open
/// space: from the 2nd to the 98th percentile of the sky at every fourth pixel across and down that looks at it (`seen`),
/// and half a kelvin either side of their middle at least; None when none of them does.
fn space_range(sky: &SkyModel, view: Option<&crate::skymaps::View>, proj: &Projector, seen: impl Fn(V3, f64, f64) -> bool + Sync) -> Option<(f32, f32)> {
    let (nx, ny) = (proj.w.div_ceil(4), proj.h.div_ceil(4));
    let mut v: Vec<f32> = (0..nx * ny).into_par_iter().filter_map(|k| {
        let (x, y) = ((4 * (k % nx)) as f64 + 0.5, (4 * (k / nx)) as f64 + 0.5);
        let d = proj.dir(x, y);
        seen(d, x, y).then(|| space_kelvin(sky, view, d))
    }).collect();
    if v.is_empty() {
        return None;
    }
    let at = |q: f64| ((v.len() - 1) as f64 * q).round() as usize;
    let (i_lo, i_hi) = (at(0.02), at(0.98));
    v.select_nth_unstable_by(i_lo, f32::total_cmp);
    let lo = v[i_lo];
    v.select_nth_unstable_by(i_hi, f32::total_cmp);
    let hi = v[i_hi];
    let mid = 0.5 * (lo + hi);
    let half = (0.5 * (hi - lo)).max(0.5);
    Some((mid - half, mid + half))
}

impl Frame<'_> {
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

    #[inline]
    fn reflected(&self, h: &Hit, albedo: Rgb, extra_dir: f32) -> Rgb {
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
        l
    }

    /// Radiance of lit ground (cd/m^2) with aerial perspective.
    fn ground_light(&self, h: &Hit, dir: V3, albedo: [f32; 3], extra_dir: f32) -> Rgb {
        let mut l = self.reflected(h, albedo, extra_dir);
        // aerial perspective: the air in between glows with sky light
        if self.beta == 0.0 { return l; }
        let tr = (-self.beta * h.depth as f64).exp() as f32;
        if tr == 1.0 { return l; }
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

    /// The temperature (K) of the sky that the thermal camera sees: the glow of the air, or without the air what lies
    /// beyond it (`space_kelvin`), in the display of the sky (`sky_kelvin`).
    fn thermal_sky(&self, dir: V3) -> f32 {
        if self.scene.sky.clear {
            return self.sky_kelvin(space_kelvin(self.scene.sky, self.deep, dir));
        }
        let el = dir.z.max(0.0) as f32;
        let tau = self.scene.sky.tau;
        150.0 + 22.0 * tau.min(2.0) + 55.0 * (-el / 0.2).exp() + self.scene.thermal.t_air * 0.0
    }

    /// A temperature of the sky, or of a body in it, as the picture shows it: where the sky has a display of its own
    /// (`sky_range`) it is moved from that range to the place it has in the range of the picture, as in an orbiter's
    /// picture with two exposures (`orbview`); else it is itself.
    fn sky_kelvin(&self, t: f32) -> f32 {
        match self.sky_range {
            Some((lo, hi)) => self.t_range.0 + (t - lo) / (hi - lo) * (self.t_range.1 - self.t_range.0),
            None => t,
        }
    }

    /// A temperature as a brightness from 0 to 1 over the display range of the thermal camera.
    fn thermal_level(&self, t: f32) -> f32 {
        ((t - self.t_range.0) / (self.t_range.1 - self.t_range.0)).clamp(0.0, 1.0)
    }

    /// What the thermal camera sees of a body at a pixel (see `tbodies`), if there is one, in the display of the sky.
    fn thermal_body(&self, idx: usize) -> Option<[f32; 3]> {
        self.tbodies.get(idx).copied().filter(|b| b[0] > 0.0).map(|b| b.map(|t| self.sky_kelvin(t)))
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
            let Some((hit, fwd, left, advance)) = cast_visible(self.scene.objects, v, dir, i, j) else { continue };
            let hit_d = hit.t + advance as f32;
            if best.is_some_and(|b| b.0 <= hit_d) || hit_d >= ground_depth {
                continue;
            }
            let ob = &self.scene.objects[v.obj];
            let part = &ob.parts[hit.part];
            let nw = fwd * hit.n[0] as f64 + left * hit.n[1] as f64 + V3::new(0.0, 0.0, hit.n[2] as f64);
            let dust = (ob.dust * 0.85).clamp(0.0, 1.0);
            let dust_col = [0.30, 0.17, 0.11];
            let mut alb = [0.0f32; 3];
            for c in 0..3 {
                alb[c] = part.color[c] * (1.0 - dust) + dust_col[c] * dust;
            }
            let value = self.object_value(ob, part.mat, part.heat, alb, nw, dir, hit_d);
            best = Some((hit_d, value));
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

    fn pixel(&self, i: usize, j: usize, dir: V3, (hit, cover): (Option<Hit>, f32)) -> (Rgb, f32) {
        let idx = j * self.set.w + i;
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
        (v, depth)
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
    render_detail(scene, cam, set, crate::detail::Detail::default())
}

pub(crate) fn render_detail(scene: &Scene, cam: &Camera, set: &Settings, detail: crate::detail::Detail) -> Image {
    render_live(scene, cam, set, detail, &crate::detail::Cancel::default()).expect("uninterrupted camera").0
}

pub(crate) fn render_live(scene: &Scene, cam: &Camera, set: &Settings, detail: crate::detail::Detail, cancel: &crate::detail::Cancel) -> Option<(Image, Centre)> {
    cancel.check()?;
    let (w, h) = (set.w, set.h);
    let mut proj = Projector::new(cam.yaw, cam.pitch, cam.fov, w, h);
    proj.detail = detail;
    let geo = GGeo::new(&proj, cam.yaw);
    let sky = scene.sky;

    // ground
    let sun_h = {
        let hl = (sky.sun.x * sky.sun.x + sky.sun.y * sky.sun.y).sqrt().max(1e-9);
        (sky.sun.x / hl, sky.sun.y / hl)
    };
    let analysis = set.mode.is_analysis();
    let march = March {
        rays: scene.terrain.camera_cache.pixel_rays(&proj),
        tv: TView::at(&scene.terrain.levels, cam),
        gen: &scene.terrain.gen,
        cam: *cam,
        // the 3D views of the map layers have a light of their own, and no shadows
        sun_up: sky.sun.z > 0.0 && sky.e_dir_n > 0.0 && !analysis,
        plain: analysis,
        sun_h,
        sun_tan: sky.sun.z / (sky.sun.x * sky.sun.x + sky.sun.y * sky.sun.y).sqrt().max(1e-9),
        ceiling: (scene.terrain.h_ceiling as f64).max(cam.z),
        max_range: set.max_range,
        geo: &geo,
    };
    let channels = if set.mode == CamMode::Multispectrum { 3 } else { 1 };
    let _frame = crate::memcap::reserve(crate::memcap::Work::Frame, w * h * (24 + 12 * channels));
    let key = GroundKey { camera: *cam, size: (w, h), range: set.max_range, analysis, scale: detail.ground.scale };
    let pass = march.pass(scene.terrain, &proj, key, cancel)?;
    let g = &pass.surfaces;
    let elev = if set.mode == CamMode::Elevation3d { elevation_range(g) } else { (0.0, 1.0) };
    let (ground_seen, sky_seen) = (pass.ground_seen, pass.sky_seen);

    // the bodies that the camera magnifies into discs with a face (see `globe.rs`); the others stay points of light
    let lib = scene.bodies.filter(|_| sky_seen);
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
        if dist < 0.5 || dx.hypot(dy) > set.max_range {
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
        let at = j.clamp(0, h as i64 - 1) as usize * w + i.clamp(0, w as i64 - 1) as usize;
        g[at].depth < 0.0 && !vis.iter().any(|v| cast_visible(scene.objects, v, dir, i, j).is_some())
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
    let mut stars = vec![[0.0f32; 3]; if sky_seen && set.mode.is_light() { w * h } else { 0 }];
    // (a sky without air is as dark as the night: `SkyModel::without_air`)
    let night = sky.sun_el < (-3.0f32).to_radians() || sky.clear;
    if sky_seen && set.mode.is_light() {
        let cap = if set.mode == CamMode::LowLight { 9.0 } else { 7.8 };
        sky.draw_sources(&mut stars, &proj, if night || sky.lux_total < 400.0 { scene.stars } else { None }, set.gain, cap, &resolved);
    }
    // the multispectrum picture is three pictures of one scene in one: the near infrared is its red, the visible light its
    // green and the ultraviolet its blue
    let sets: Vec<Settings> = if set.mode == CamMode::Multispectrum { [CamMode::Nir, CamMode::Visible, CamMode::Uv].map(|mode| Settings { mode, ..*set }).to_vec() } else { vec![*set] };
    // the sky behind the stars in the most detailed maps of the bands of the picture that its pixels need
    // (the radar hears the radio sky by day as well; the air is too warm for the thermal camera to see the sky beyond it:
    // that sky is for a view without air)
    let thermal = matches!(set.mode, CamMode::Thermal | CamMode::ThermalTriple);
    let sky_bands: Vec<crate::skymaps::SkyBand> = sets.iter().filter(|s| (night && scene.stars.is_some() && s.mode.is_light()) || s.mode == CamMode::Radar || (sky.clear && thermal)).filter_map(|s| crate::skymaps::band_of_mode(s.mode)).collect();
    let bands = if sky_seen { &sky_bands[..] } else { &[] };
    let views = sky.sky_views_where(scene.milky, scene.stars, &proj, bands, &pass.sky_grid, |x, y| g[y * w + x].cover < 0.995);
    let view_of = |mode| crate::skymaps::band_of_mode(mode).and_then(|b| views.iter().find(|(v, _)| *v == b)).map(|(_, v)| v);
    // the discs, painted in the maps of each band that the picture is made in
    let mut by_band = vec![stars; sets.len()];
    if sky_seen && set.mode.is_light() {
        for (s, buf) in sets.iter().zip(&mut by_band) {
            if let Some(mw) = scene.milky.filter(|_| night && scene.stars.is_some()) {
                sky.add_survey(buf, mw, view_of(s.mode), |k| {
                    (g[k].cover < 0.995).then(|| march.rays.dir(&proj, k % w, k / w)).filter(|d| d.z > -0.1)
                });
            }
            sky.draw_discs(buf, &proj, &resolved);
            if let Some(l) = lib {
                sky.paint_globes(buf, &proj, &resolved, l, band_of(s.mode));
            }
        }
    }
    // and for the thermal camera: temperatures, shown over the range of the body that it is pointed at
    let mut tbodies: Vec<[f32; 3]> = Vec::new();
    let mut t_range = (scene.thermal.t_lo, scene.thermal.t_hi);
    // (the sky of a view without air: a picture of nothing else has no ground to set the display, that sky does; beside
    // the ground it has a display of its own with two exposures, as an orbiter's has, `Frame::sky_kelvin`)
    let mut sky_range = None;
    if sky_seen && sky.clear && thermal && (!ground_seen || set.two_exposures) {
        let foreground = ground_seen || vis.iter().any(|v| {
            (v.y0.max(0)..=v.y1.min(h as i64 - 1)).any(|y| {
                (v.x0.max(0)..=v.x1.min(w as i64 - 1)).any(|x| {
                    let d = proj.dir(x as f64 + 0.5, y as f64 + 0.5);
                    cast_visible(scene.objects, v, d, x, y).is_some()
                })
            })
        });
        if !foreground || set.two_exposures {
            let space = space_range(sky, views.iter().find(|(b, _)| *b == crate::skymaps::SkyBand::Thermal).map(|(_, v)| v), &proj, sees);
            if foreground {
                sky_range = space;
            } else {
                t_range = space.unwrap_or(t_range);
            }
        }
    }
    if let (Some(l), true) = (lib, matches!(set.mode, CamMode::Thermal | CamMode::ThermalTriple) && !resolved.is_empty()) {
        tbodies = vec![[0.0f32; 3]; w * h];
        sky.paint_thermal_globes(&mut tbodies, &proj, &resolved, l);
        if let Some((g, weight)) = subject {
            let (lo, hi) = globe::thermal_range(g);
            t_range = (lerp(t_range.0, lo, weight), lerp(t_range.1, hi, weight));
            sky_range = sky_range.map(|r| (lerp(r.0, lo, weight), lerp(r.1, hi, weight)));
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

    let frames: Vec<Frame> = sets
        .iter()
        .zip(&by_band)
        .map(|(s, bodies)| Frame {
            scene,
            cam,
            set: s,
            bodies,
            tbodies: &tbodies,
            abodies: &abodies,
            t_range,
            sky_range,
            vis: &vis,
            beta: if sky.clear { 0.0 } else { haze_beta(scene.env, s.mode) },
            deep: view_of(s.mode),
            elev,
            ground_k,
        })
        .collect();

    let mut objects = vec![(w, 0usize); h];
    for v in &vis {
        for j in v.y0.max(0)..=v.y1.min(h as i64 - 1) {
            let span = &mut objects[j as usize];
            span.0 = span.0.min(v.x0.max(0) as usize);
            span.1 = span.1.max((v.x1 + 1).max(0) as usize);
        }
    }
    let reusable = !pass.preview && ground_seen && detail.ground.scale == 1.0 && (set.mode != CamMode::Radar || set.speckle == 0.0);
    let exposure = Exposure {
        mode: set.mode, light: sky.ground_light(), gain: set.gain, ground_k, ice: scene.env.ice_cover,
        haze: std::array::from_fn(|i| frames.get(i).map_or(0.0, |f| f.beta)),
        thermal: thermal.then_some((*scene.thermal, t_range, scene.env.pressure_pa)),
    };
    let saved = if reusable {
        pass.colours.lock().unwrap_or_else(|e| e.into_inner()).iter().filter_map(|s| s.get()).find(|s| s.exposure == exposure)
    } else { None };
    let relight = march.sun() != pass.sun;
    let sun = (saved.is_none() && ground_seen && march.sun_up && relight).then(|| march.sunlight(&proj, &pass));
    cancel.check()?;
    let tone = Tone::table();
    let clear_ground = set.mode == CamMode::Visible && sky.clear;
    let mut rgb = vec![0u8; w * h * 3];
    let mut depth = vec![0.0; w * h];
    rgb.par_chunks_mut(w * 3).zip(depth.par_chunks_mut(w)).enumerate().for_each(|(j, (row, drow))| {
        if cancel.stopped() { return; }
        let mut span = objects[j];
        if let Some(old) = &saved {
            row.copy_from_slice(&old.rgb[j * w * 3..(j + 1) * w * 3]);
            span.0 = span.0.min(old.objects[j].0);
            span.1 = span.1.max(old.objects[j].1);
        }
        let start = j * w.div_ceil(SUN_GROUP);
        let steps = sun.as_ref().map(|s| &s.steps[start..]);
        for i in 0..w {
            let k = j * w + i;
            let cover = g[k].cover;
            let ray = || march.rays.dir(&proj, i, j);
            let material = |dir: Option<V3>| {
                let h = pass.material[k];
                if relight { march.light(h, || dir.unwrap_or_else(ray), steps.map_or(SUN_STEPS, |s| s[i / SUN_GROUP])) } else { h }
            };
            if cover >= 0.995 && !(span.0..span.1).contains(&i) {
                if saved.is_some() {
                    drow[i] = g[k].depth as f32;
                    continue;
                }
                if clear_ground {
                    let h = &material(None);
                    let f = &frames[0];
                    let v = f.reflected(h, f.frosted(h), 1.0);
                    let n = hash2f(i as i64, j as i64, 0xD17) - 0.5;
                    let c = tone.rgb(v.map(|x| x * ground_k), set.gain, n);
                    row[i * 3..i * 3 + 3].copy_from_slice(&c);
                    drow[i] = h.depth;
                    continue;
                }
            }
            let dir = ray();
            let hit = (g[k].depth >= 0.0).then(|| material(Some(dir)));
            let sample = |f: &Frame| f.pixel(i, j, dir, (hit, cover));
            let n = hash2f(i as i64, j as i64, 0xD17) - 0.5;
            let (c, d) = match frames.as_slice() {
                [nir, visible, uv] => {
                    let (r, v, b) = (sample(nir), sample(visible), sample(uv));
                    let green = lum(visible.finish(v.0, i, j));
                    ([tone.byte(lum(r.0) * set.gain, n), (green * 255.0 + n + 0.5) as u8, tone.byte(lum(b.0) * set.gain, n)], v.1)
                }
                _ => {
                    let (v, depth) = sample(&frames[0]);
                    let c = if set.mode == CamMode::Visible {
                        tone.rgb(v, set.gain, n)
                    } else {
                        frames[0].finish(v, i, j).map(|c| (c * 255.0 + n + 0.5) as u8)
                    };
                    (c, depth)
                }
            };
            drow[i] = d;
            row[i * 3..i * 3 + 3].copy_from_slice(&c);
        }
    });
    cancel.check()?;
    if reusable && saved.is_none() {
        let bytes = rgb.len() + std::mem::size_of_val(objects.as_slice());
        let colours = Arc::new(GroundColours { exposure, objects, rgb: rgb.clone() });
        let saved = crate::memcap::Cached::new(&colours, bytes);
        let mut recent = pass.colours.lock().unwrap_or_else(|e| e.into_inner());
        recent.insert(0, saved);
        recent.truncate(3);
    }
    draw_crafts(&mut rgb, &craft_occluders(&depth, &proj, &resolved, &scene.crafts), &proj, &scene.crafts);
    let elevation = set.mode == CamMode::Elevation3d;
    let body_ranges = match lib {
        Some(l) if elevation => globe::elevation_scales(&resolved, &proj, l, &depth),
        _ => Vec::new(),
    };
    let image = Image { w, h, rgb, depth, mode: set.mode, range: (elevation && ground_seen).then_some(elev), body_ranges };
    let pixels = image.centre_pixels();
    let depth = pass.centre_depth.filter(|_| pixels.iter().all(|&k| g[k].depth >= 0.0));
    let mut centre = Centre { depth, object: None };
    if !vis.is_empty() && pixels.iter().any(|&k| image.depth[k].is_finite() && image.depth[k] != g[k].depth as f32) {
        for v in &vis {
            let Some((hit, fwd, left, advance)) = cast_visible(scene.objects, v, proj.fwd, (w / 2) as i64, (h / 2) as i64) else { continue };
            let t = advance + hit.t as f64;
            if centre.depth.is_some_and(|d| d <= t) { continue; }
            let point = proj.fwd * t - v.rel;
            centre.depth = Some(t);
            centre.object = Some((v.obj, V3::new(-point.dot(left), point.dot(fwd), point.z)));
        }
    }
    Some((image, centre))
}

/// Draws the vehicles of `crafts` into a finished picture as the black spheres they are shown as (`sky::Craft`), in every
/// kind of picture: over the sky and whatever is behind them, behind the ground that is nearer (`depth`, metres, infinite
/// where the picture shows the sky). A sphere smaller than a pixel darkens the pixel by the share of it that it covers.
/// What hides a vehicle at each pixel (m): the ground and the objects (`depth`, the depth of the picture, which stays theirs
/// alone) or a body of the sky whose disc is drawn there (Phobos with a relay behind it), whichever is nearer.
pub(crate) fn craft_occluders<'a>(depth: &'a [f32], proj: &Projector, resolved: &[&crate::globe::Globe], crafts: &[Craft]) -> std::borrow::Cow<'a, [f32]> {
    if resolved.is_empty() || crafts.is_empty() { return std::borrow::Cow::Borrowed(depth); }
    let mut near = depth.to_vec();
    for g in resolved {
        crate::globe::mark_disc(g, &mut near, proj);
    }
    std::borrow::Cow::Owned(near)
}

pub fn draw_crafts(rgb: &mut [u8], depth: &[f32], proj: &Projector, crafts: &[Craft]) {
    let (w, h) = (proj.w, proj.h);
    let angle = |a: V3, b: V3| a.cross(b).norm().atan2(a.dot(b));
    for c in crafts {
        let u = c.dir.unit();
        let rho = c.angular_radius();
        let Some((i0, i1, j0, j1)) = disc_box(proj, u, rho.sin()) else { continue };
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

pub(crate) fn disc_box(proj: &Projector, dir: V3, sin_a: f64) -> Option<(usize, usize, usize, usize)> {
    if outside_view(proj, dir, sin_a) {
        return None;
    }
    let (x0, x1, y0, y1) = cone_box(proj, dir, sin_a)?;
    let (i0, i1) = ((x0 - 2.0).floor().max(0.0) as usize, ((x1 + 2.0).ceil().max(0.0) as usize).min(proj.w));
    let (j0, j1) = ((y0 - 2.0).floor().max(0.0) as usize, ((y1 + 2.0).ceil().max(0.0) as usize).min(proj.h));
    (i0 < i1 && j0 < j1).then_some((i0, i1, j0, j1))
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
    fn wide_pixel_directions_are_exact_after_turning_rolling_and_zooming() {
        let cache = GroundCache::default();
        for (w, h) in [(1, 1), (64, 32), (65, 33), (2048, 1075)] {
            let at = |fov| Projector::new(0.31, -1.42, fov * DEG, w, h);
            assert!(cache.pixel_rays(&at(110.0)).0.is_none());
            for fov in [110.01, 144.0, 180.0] {
                let lens = at(fov);
                let rays = cache.pixel_rays(&lens);
                let turned = Projector::new(-1.28, 1.21, fov * DEG, w, h).rolled(-1.7);
                let same = cache.pixel_rays(&turned);
                assert!(Arc::ptr_eq(rays.0.as_ref().unwrap(), same.0.as_ref().unwrap()));
                let indices = |n: usize| (0..n).step_by((n / 64).max(1)).chain([n / 2, n - 1]);
                for p in [lens, turned, at(125.0), at(0.2)] {
                    for j in indices(h) {
                        for i in indices(w) {
                            assert_eq!(rays.dir(&p, i, j), p.dir(i as f64 + 0.5, j as f64 + 0.5));
                        }
                    }
                }
            }
        }
    }

    /// A flat ground round (2, 2) whose levels for the given distances are filled from a 5 m imagery tile of columns of
    /// `stripe` (the rows are all alike), with the store the tile is in.
    pub(crate) fn striped_ground(name: &str, distances: &[f64], stripe: &dyn Fn(usize) -> u8) -> (Terrain, std::path::PathBuf) {
        use crate::{chaos::Chaos, ctx::CtxStore, ctx::TileId, region::Region};
        use std::sync::Arc;
        let data = crate::ctx::fixtures::scratch(name);
        let store = Arc::new(CtxStore::new(&data));
        let width = (4.0 * M_PER_DEG / 5.0).round() as usize;
        crate::ctx::fixtures::install(&store, &data, TileId { lon0: 0, lat0: 0 }, width, 64, &|x, _| stripe(x));
        let gen = Arc::new(Generator::new(World::new(2.0, 2.0), Region::flat(2.0, 2.0, 0.0), store, Chaos::deterministic()));
        let mut terrain = Terrain::from_fn(2.0, 2.0, |_, _| 0.0);
        terrain.gen = gen.clone();
        let mut levels: Vec<usize> = distances.iter().flat_map(|&d| [Terrain::level_for_distance(d), (Terrain::level_for_distance(d) + 1).min(LEVELS - 1)]).collect();
        levels.sort();
        levels.dedup();
        let cells: Vec<(usize, crate::terrain::Cells)> = levels
            .into_par_iter()
            .map(|level| {
                let lv = &terrain.levels[level];
                let mut sm = gen.sampler();
                let mut cells = lv.cells.clone();
                for j in 0..lv.n {
                    for i in 0..lv.n {
                        let (ix, iy) = (lv.ix0 + i as i64, lv.iy0 + j as i64);
                        let k = lv.idx(ix, iy);
                        let mut c = gen.cell((ix as f64 + 0.5) * lv.cell, (iy as f64 + 0.5) * lv.cell, lv.cell, &mut sm);
                        c.h = 0.0;
                        cells[k] = c;
                    }
                }
                (level, cells)
            })
            .collect();
        for (level, c) in cells {
            terrain.levels[level].cells = c;
        }
        (terrain, data)
    }

    /// Stripes of 10 m: two 5 m columns dark, two bright.
    fn stripes(x: usize) -> u8 {
        if (x / 2) % 2 == 0 {
            60
        } else {
            200
        }
    }

    #[test]
    fn a_zoomed_in_rover_camera_shows_the_5_m_imagery_however_far_the_ground_is() {
        if !crate::jxl::tools_available() {
            eprintln!("SKIP: cjxl/djxl missing");
            return;
        }
        let distances = [300.0, 2_000.0, 20_000.0];
        let (terrain, data) = striped_ground("zoom_ctx", &distances, &stripes);
        let gen = &terrain.gen;
        let tv = TView { covered: false, lv: &terrain.levels };
        let mut sm = gen.sampler();
        let range = |v: &[f32]| v.iter().copied().fold(f32::NEG_INFINITY, f32::max) - v.iter().copied().fold(f32::INFINITY, f32::min);
        for d in distances {
            // what the camera draws at a point (the cells of the level of the distance, and what a pixel of 3 cm shows
            // beyond them) follows the stripes of the imagery as the imagery itself does
            let (mut native, mut seen) = (Vec::new(), Vec::new());
            for i in 0..80 {
                let x = i as f64 - 40.0;
                let (lon, lat) = gen.world.to_lonlat(x, d);
                native.push(sm.sample(lon, lat, 0.5).unwrap());
                let (s, cell) = tv.sample(x, d, x.hypot(d));
                seen.push(s.albedo[0] * gen.detail(x, d, cell, 0.034, 0.0, &mut sm).shade);
            }
            let mean = seen.iter().sum::<f32>() / seen.len() as f32;
            eprintln!("{} m: native range {}, drawn range {} about {}", d, range(&native), range(&seen), mean);
            assert!(range(&native) > 100.0);
            assert!(range(&seen) > 0.8 * mean, "{} m: the stripes are lost ({} about {})", d, range(&seen), mean);
        }
        // and the pictures of the far ground show them, whatever their size: the stripes the other way round change them
        let (other, other_data) = striped_ground("zoom_ctx_other", &[20_000.0], &|x| stripes(x + 2));
        let sky = crate::sky::tests::model(30.0, 0.0);
        let env = Env { tau: 0.0, ..Env::default() };
        let thermal = ThermalLut::new(2.0, 0.0, 1.52, 0.0, 600.0, 0.0, 230.0, None);
        let d = 20_000.0;
        let cam = Camera { x: 0.0, y: 0.0, z: 152.0, yaw: 0.0, pitch: (-152.0 - sag(d)).atan2(d), fov: 0.2 * DEG };
        for (w, h) in [(640, 336), (2048, 1075)] {
            let settings = Settings { w, h, mode: CamMode::Visible, gain: auto_gain(&sky, CamMode::Visible), frame: 1, speckle: 0.0, max_range: 60_000.0, two_exposures: false };
            let centre = |terrain: &Terrain| {
                let scene = Scene { terrain, sky: &sky, stars: None, milky: None, objects: &[], env: &env, thermal: &thermal, cloud_shift: (0.0, 0.0), crafts: vec![], bodies: None };
                let t0 = std::time::Instant::now();
                let picture = render(&scene, &cam, &settings);
                let row = h / 2;
                assert!(picture.depth[row * w + w / 2].is_finite());
                let green: Vec<f32> = (0..w).map(|i| picture.rgb[(row * w + i) * 3 + 1] as f32).collect();
                eprintln!("{}x{}: centre row green range {} in {:?}", w, h, range(&green), t0.elapsed());
                green
            };
            let (a, b) = (centre(&terrain), centre(&other));
            let apart = a.iter().zip(&b).map(|(p, q)| (p - q).abs()).sum::<f32>() / w as f32;
            let mean = a.iter().sum::<f32>() / w as f32;
            assert!(apart > 0.25 * mean, "{}x{}: the stripes are lost (pictures {} apart, about {})", w, h, apart, mean);
        }
        std::fs::remove_dir_all(other_data).ok();
        std::fs::remove_dir_all(data).ok();
    }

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
    fn the_mast_can_zoom_into_an_object_on_a_ridge_45_km_away() {
        let world = Lookout::new(|_, y| (0.03 * (y - 30_000.0)).max(0.0) as f32);
        let north = 45_000.0;
        let pitch = look_at(world.ground(north) + 1.0, 152.0, north);
        let parts = wall(2.0);
        let with = world.picture(&[(&parts, north)], 152.0, pitch, 1.0 / 3600.0);
        let empty = world.picture(&[], 152.0, pitch, 1.0 / 3600.0);
        assert!(changed(&with, &empty).len() > with.w * with.h / 2);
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
    fn a_mountain_far_beyond_the_horizon_is_drawn_and_distant_ground_keeps_the_detail_of_the_elevation_model() {
        let shoot = |world: &Lookout, pitch: f64, fov: f64, range: f64| {
            let scene = Scene { terrain: &world.terrain, sky: &world.sky, stars: None, milky: None, objects: &[], env: &world.env, thermal: &world.thermal, cloud_shift: (0.0, 0.0), crafts: vec![], bodies: None };
            let cam = Camera { x: 0.0, y: 0.0, z: world.terrain.height(0.0, 0.0) as f64 + 150.0, yaw: 0.0, pitch: pitch * DEG, fov: fov * DEG };
            render(&scene, &cam, &Settings { w: 640, h: 336, mode: CamMode::Elevation3d, gain: 1.0, frame: 1, speckle: 1.0, max_range: range, two_exposures: false })
        };
        let reach = crate::game::CAMERA_RANGE_M;
        assert!(reach >= 300_000.0);
        // a ridge across the north, 200 km away and 9 km high: the round planet has sunk it by 5.9 km there, and the top of the
        // mast sees the rest of it over the horizon
        let far = Lookout::new(|_, y| (9000.0 * (-((y - 200_000.0) / 20_000.0).powi(2)).exp()) as f32);
        let pitch = look_at(9000.0, 150.0, 200_000.0);
        let img = shoot(&far, pitch, 1.0, reach);
        let middle: Vec<f32> = (0..img.h).map(|y| img.depth[y * img.w + 320]).collect();
        assert!(middle[..100].iter().all(|d| d.is_infinite()), "the sky over the ridge");
        assert!(middle[230..].iter().all(|d| (150_000.0..215_000.0).contains(d)), "the face of the ridge, some 190 km away: {:?}", &middle[230..236]);
        // (a camera that reaches 80 km has nothing but the sky there)
        assert!(shoot(&far, pitch, 1.0, 80_000.0).depth.iter().all(|d| d.is_infinite()));
        // a ridge 60 km away with a notch 300 m wide and 40 m deep through its crest: the cells of 128 m that the ground is
        // drawn from that far away hold it (cells of 512 m lose it), and the skyline dips some 40 pixels in it
        let notched = Lookout::new(|x, y| ((2000.0 - if x.abs() < 150.0 { 40.0 } else { 0.0 }) * (-((y - 60_000.0) / 6_000.0).powi(2)).exp()) as f32);
        assert_eq!(Terrain::level_for_distance(60_000.0), FAR_LEVEL);
        let img = shoot(&notched, look_at(2000.0, 150.0, 60_000.0), 0.6, reach);
        let skyline = |x: usize| (0..img.h).position(|y| img.depth[y * img.w + x].is_finite()).expect("the ridge is in the picture") as i64;
        let (inside, beside) = (skyline(320), (skyline(65) + skyline(575)) / 2);
        assert!(inside - beside >= 30, "the crest is at row {} in the notch and at row {} beside it", inside, beside);
        // the samples along a column are never more than a cell apart, however far out
        for (cell, d) in [(0.125, 1.0), (128.0, 100_000.0), (256.0, 230_000.0), (512.0, reach)] {
            assert!(march_step(cell, d) <= cell && march_step(cell, d) >= 0.6 * cell, "{} m at {} m", march_step(cell, d), d);
        }
        // a camera higher than all the ground (the ceiling of the terrain is 300 m over its highest cell) still draws it
        let low = Lookout::new(|_, _| 0.0);
        let scene = Scene { terrain: &low.terrain, sky: &low.sky, stars: None, milky: None, objects: &[], env: &low.env, thermal: &low.thermal, cloud_shift: (0.0, 0.0), crafts: vec![], bodies: None };
        let cam = Camera { x: 0.0, y: 0.0, z: low.terrain.h_ceiling as f64 + 100.0, yaw: 0.0, pitch: -30.0 * DEG, fov: 40.0 * DEG };
        let img = render(&scene, &cam, &Settings { w: 160, h: 84, mode: CamMode::Elevation3d, gain: 1.0, frame: 1, speckle: 1.0, max_range: reach, two_exposures: false });
        assert!(img.depth.iter().all(|d| d.is_finite()), "the ground below the camera is in the picture");
    }

    #[test]
    fn without_the_air_the_fog_and_the_dust_leave_the_ground_as_clear_as_on_a_clear_day_and_the_sky_black() {
        let mut clear_day = Lookout::new(|_, y| (y * 0.02).sin() as f32 * 4.0);
        let mut foggy = Lookout::new(|_, y| (y * 0.02).sin() as f32 * 4.0);
        foggy.env.tau = 3.0;
        foggy.env.clouds = crate::env::Clouds { cover: 1.0, tau: 2.0, base_m: 150.0, kind: crate::env::CloudKind::Fog, wind_ms: 0.0, wind_dir_deg: 0.0 };
        // one exposure for all the pictures, that of the ground in the clear air
        let gain = auto_gain(&clear_day.sky, CamMode::Visible);
        let shoot = |l: &Lookout| {
            let scene = Scene { terrain: &l.terrain, sky: &l.sky, stars: None, milky: None, objects: &[], env: &l.env, thermal: &l.thermal, cloud_shift: (0.0, 0.0), crafts: vec![], bodies: None };
            let cam = Camera { x: 0.0, y: 0.0, z: l.terrain.height(0.0, 0.0) as f64 + 30.0, yaw: 0.0, pitch: -5.0 * DEG, fov: 60.0 * DEG };
            render(&scene, &cam, &Settings { w: 640, h: 336, mode: CamMode::Visible, gain, frame: 1, speckle: 1.0, max_range: 80_000.0, two_exposures: false })
        };
        let (day, fog) = (shoot(&clear_day), shoot(&foggy));
        let far: Vec<usize> = (0..day.depth.len()).filter(|&k| day.depth[k].is_finite() && day.depth[k] > 100.0).collect();
        let veiled = far.iter().filter(|&&k| day.rgb[3 * k..3 * k + 3] != fog.rgb[3 * k..3 * k + 3]).count();
        assert!(far.len() > 5_000 && veiled * 10 > far.len() * 9, "with the air the fog and the dust veil the far ground: {} of {}", veiled, far.len());
        for l in [&mut foggy, &mut clear_day] {
            l.sky = l.sky.without_air();
        }
        let (day2, fog2) = (shoot(&clear_day), shoot(&foggy));
        assert!(changed(&day2, &fog2).is_empty(), "without the air the fog and the dust change nothing");
        let sky: Vec<usize> = (0..day2.depth.len()).filter(|&k| day2.depth[k].is_infinite()).collect();
        assert!(sky.len() > 10_000 && sky.iter().all(|&k| day2.rgb[3 * k..3 * k + 3] == [0, 0, 0]), "a black sky by day");
        assert!(sky.iter().all(|&k| day.rgb[3 * k..3 * k + 3] != [0, 0, 0]), "the sky glows with the air");
        // the light on the ground is the one the weather lets through: the ground at the feet of the camera is as bright
        let level = |img: &Image, k: usize| img.rgb[3 * k..3 * k + 3].iter().map(|&v| v as i32).sum::<i32>();
        let feet = (day.h - 2) * day.w + day.w / 2;
        assert!(level(&day, feet) > 60 && level(&day, feet) < 700, "the ground is exposed: {}", level(&day, feet));
        assert!((level(&day, feet) - level(&day2, feet)).abs() <= 6, "the ground near by {} with the air, {} without", level(&day, feet), level(&day2, feet));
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
    fn a_small_sun_is_painted_to_the_edge_of_a_wide_picture() {
        let mut world = Lookout::new(|_, _| 0.0);
        world.sky = world.sky.without_air();
        world.sky.globes.retain(|g| g.body == crate::bodies::Body::Sun);
        let lib = uniform_sun();
        let set = Settings { w: 2048, h: 1075, mode: CamMode::Visible, gain: 1.0, frame: 1, speckle: 0.0, max_range: 80_000.0, two_exposures: false };
        for (fov, off) in [(110.0, 0.0), (110.0, 53.0), (120.0, 58.0), (180.0, 88.0), (110.0, 55.125)] {
            let cam = Camera { x: 0.0, y: 0.0, z: 2.0, yaw: 0.0, pitch: 30.0 * DEG, fov: fov * DEG };
            let p = Projector::new(cam.yaw, cam.pitch, cam.fov, set.w, set.h);
            let d = p.fwd * (off * DEG).cos() + p.right * (off * DEG).sin();
            let sun = &mut world.sky.globes[0];
            sun.dir = d;
            sun.pole = p.up;
            sun.dist_km = 227_388_000.0;
            let radius = sun.angular_radius();
            assert!(sun.in_picture(&p), "FOV {fov} offset {off}");
            world.sky.sun = d;
            world.sky.sun_radius = radius as f32;
            let scene = Scene { terrain: &world.terrain, sky: &world.sky, stars: None, milky: None, objects: &[], env: &world.env, thermal: &world.thermal, cloud_shift: (0.0, 0.0), crafts: vec![], bodies: Some(&lib) };
            let img = render(&scene, &cam, &set);
            let (cx, cy) = p.project(d).unwrap();
            let mut inside = 0;
            for j in cy as usize - 16..cy as usize + 16 {
                for i in cx as usize - 16..(cx as usize + 16).min(set.w) {
                    if p.dir(i as f64 + 0.5, j as f64 + 0.5).dot(d) > (0.85 * radius).cos() {
                        assert!(img.rgb[3 * (j * set.w + i)] > 20, "FOV {fov} offset {off} at ({i}, {j})");
                        inside += 1;
                    }
                }
            }
            assert!(inside > 0);
        }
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
    fn the_centre_ray_keeps_the_exact_point_on_a_distant_object() {
        let world = Lookout::new(|_, _| 0.0);
        let y = 24_971.123_4;
        let parts = [Part { shape: crate::objects::Shape::Box { c: [0.0, 0.0, 6.0], h: [0.5, 2.0, 6.0] }, color: [0.8; 3], mat: Material::Metal, heat: 60.0 }];
        let objects = [ObjInst { parts: &parts, x: 0.0, y, z: 0.0, heading: 0.0, dust: 0.0, warm: false }];
        let scene = Scene {
            terrain: &world.terrain, sky: &world.sky, stars: None, milky: None, objects: &objects, env: &world.env,
            thermal: &world.thermal, cloud_shift: (0.0, 0.0), crafts: vec![], bodies: None,
        };
        let (north, height) = (y - 0.5, 6.0 - sag(y) - 150.0);
        let cam = Camera { x: 0.0, y: 0.0, z: 150.0, yaw: 0.0, pitch: height.atan2(north), fov: DEG / 3600.0 };
        let set = Settings { w: 320, h: 168, mode: CamMode::Visible, gain: 1.0, frame: 1, speckle: 0.0, max_range: 80_000.0, two_exposures: true };
        let (img, centre) = render_live(&scene, &cam, &set, Default::default(), &Default::default()).unwrap();
        let range = north.hypot(height);
        assert!(img.depth.iter().all(|&d| (d as f64 - range).abs() < 0.01));
        let (index, point) = centre.object.unwrap();
        assert_eq!(index, 0);
        assert!((point - V3::new(0.0, -0.5, 6.0)).norm() < 5e-6, "{point:?}");
        assert!((centre.depth.unwrap() - range).abs() < 5e-6);
    }

    #[test]
    fn hidden_space_does_not_set_the_temperature_range_of_a_mast_head() {
        let mut world = Lookout::new(|_, _| 0.0);
        world.thermal.t_lo = 200.0;
        world.thermal.t_hi = 330.0;
        let catalogue = crate::objects::Catalog::builtin();
        let rover = &catalogue.items[catalogue.find("curiosity").unwrap()];
        let objects = [ObjInst { parts: &rover.parts, x: 0.0, y: 10.0, z: 0.0, heading: rover.heading * DEG, dust: 0.0, warm: true }];
        let shoot = |sky: &SkyModel, mode, fov: f64, two_exposures| {
            let scene = Scene {
                terrain: &world.terrain, sky, stars: None, milky: None, objects: &objects, env: &world.env,
                thermal: &world.thermal, cloud_shift: (0.0, 0.0), crafts: vec![], bodies: None,
            };
            let cam = Camera { x: 0.0, y: 0.0, z: crate::game::EYE_M, yaw: 5.8546926 * DEG, pitch: 1.6001568 * DEG, fov: fov * DEG };
            render(&scene, &cam, &Settings { w: 320, h: 168, mode, gain: 1.0, frame: 1, speckle: 0.0, max_range: 80_000.0, two_exposures })
        };
        for mode in [CamMode::Thermal, CamMode::ThermalTriple] {
            for two in [false, true] {
                for fov in [0.2, 4.0] {
                    let air = shoot(&world.sky, mode, fov, two);
                    let clear = shoot(&world.sky.without_air(), mode, fov, two);
                    assert_eq!(air.depth, clear.depth);
                    let mut count = 0;
                    for (n, &depth) in air.depth.iter().enumerate() {
                        if (8.0..12.0).contains(&depth) {
                            count += 1;
                            assert_eq!(&air.rgb[n * 3..n * 3 + 3], &clear.rgb[n * 3..n * 3 + 3], "{mode:?} X={two} FOV={fov}");
                        }
                    }
                    assert!(count > 0);
                    assert_eq!(count == air.w * air.h, fov == 0.2);
                    assert_eq!(air.depth.iter().any(|d| d.is_infinite()), fov > 0.2);
                }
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

    /// The sizes of the picture, the pitches and the fields of view (degrees) that the ground buffer is checked at.
    fn ground_samples() -> impl Iterator<Item = ((usize, usize), f64, f64)> {
        [(640, 336), (2048, 1075)].into_iter().flat_map(|(w, h)| [0.0, -45.0, -90.0, 60.0, 90.0].into_iter().flat_map(move |pitch| [70.0, 0.2, 1.0 / 3600.0].into_iter().map(move |fov| ((w, h), pitch, fov))))
    }

    #[test]
    fn the_ground_buffer_has_a_sample_for_every_pixel_and_one_at_least_every_pixel_at_any_resolution_and_angle() {
        let yaw = 0.3;
        for ((w, h), pitch, fov) in ground_samples() {
            let p = Projector::new(yaw, pitch * DEG, fov * DEG, w, h);
            let g = GGeo::new(&p, yaw);
            assert!(g.cells <= 2 * w * h, "{w}x{h} {pitch} {fov}: {} samples is not much more than one a pixel", g.cells);
            let on_picture = |a: f64, e: f64| {
                let d = V3::new(e.cos() * (a + yaw).sin(), e.cos() * (a + yaw).cos(), e.sin());
                p.project(d).unwrap()
            };
            let apart = |a: (f64, f64), b: (f64, f64)| (a.0 - b.0).hypot(a.1 - b.1);
            let mut widest: f64 = 0.0;
            for j in (0..=40).map(|k| (k as f64 / 40.0 * h as f64).clamp(0.5, h as f64 - 0.5)) {
                for i in (0..=40).map(|k| (k as f64 / 40.0 * w as f64).clamp(0.5, w as f64 - 0.5)) {
                    let d = p.dir(i, j);
                    let (az, el) = (wrap_pi(d.x.atan2(d.y) - yaw), d.z.clamp(-1.0, 1.0).asin());
                    let (cells, _) = g.corners(az, el);
                    assert!(cells.iter().all(Option::is_some), "{w}x{h} {pitch} {fov}: the pixel {i} {j} is missing a sample");
                    // the middle of the picture, where the pixels are as large as the focal length makes them
                    if (i - p.cx).abs() > w as f64 / 6.0 || (j - p.cy).abs() > h as f64 / 6.0 {
                        continue;
                    }
                    let y0 = ((g.e_hi - el) / g.da - 0.5).floor();
                    let (e0, e1) = (g.e_hi - (y0 + 0.5) * g.da, g.e_hi - (y0 + 1.5) * g.da);
                    let b = g.band(y0 as usize);
                    let x0 = ((az - b.a_lo) / b.da - 0.5).floor();
                    let (a0, a1) = (b.a_lo + (x0 + 0.5) * b.da, b.a_lo + (x0 + 1.5) * b.da);
                    widest = widest.max(apart(on_picture(a0, e0), on_picture(a1, e0))).max(apart(on_picture(az, e0), on_picture(az, e1)));
                }
            }
            assert!(widest <= 1.0, "{w}x{h} {pitch} {fov}: the samples are {widest:.3} pixels apart");
        }
    }

    /// `world` with the colour of its ground cells in stripes `width` metres wide, bright and dark by turns, across
    /// the east (`along_x`) or the north.
    fn striped(world: &mut Lookout, width: f64, along_x: bool) {
        for lv in &mut world.terrain.levels {
            let n = lv.n;
            for (k, c) in lv.cells.iter_mut().enumerate() {
                let (i, j) = ((k % n) as i64, (k / n) as i64);
                let (ix, iy) = (lv.ix0 + (i - lv.ix0).rem_euclid(n as i64), lv.iy0 + (j - lv.iy0).rem_euclid(n as i64));
                let at = if along_x { ix } else { iy } as f64 * lv.cell + 0.5 * lv.cell;
                c.rgb = if (at / width).floor().rem_euclid(2.0) == 0.0 { [200; 3] } else { [40; 3] };
            }
        }
    }

    /// A picture `w` by `h` in `mode` from `eye` metres above the ground at the origin, looking north `pitch` degrees up,
    /// `fov` degrees wide.
    fn shot(world: &Lookout, mode: CamMode, eye: f64, pitch: f64, fov: f64, (w, h): (usize, usize)) -> (Image, Projector) {
        let scene = Scene { terrain: &world.terrain, sky: &world.sky, stars: None, milky: None, objects: &[], env: &world.env, thermal: &world.thermal, cloud_shift: (0.0, 0.0), crafts: vec![], bodies: None };
        let cam = Camera { x: 0.0, y: 0.0, z: world.terrain.height(0.0, 0.0) as f64 + eye, yaw: 0.0, pitch: pitch * DEG, fov: fov * DEG };
        let set = Settings { w, h, mode, gain: auto_gain(&world.sky, mode), frame: 1, speckle: 0.0, max_range: 80_000.0, two_exposures: false };
        (render(&scene, &cam, &set), Projector::new(0.0, pitch * DEG, fov * DEG, w, h))
    }

    /// The contrast between the pixels that look at the middle of a bright stripe and those that look at the middle of a
    /// dark one, of the pixels for which `stripe` gives where on the ground (in stripes, 0 to 2 a bright and a dark one) the
    /// middle of the pixel looks.
    fn stripe_contrast(img: &Image, proj: &Projector, stripe: impl Fn(V3) -> Option<f64>) -> f64 {
        let (mut sum, mut n) = ([0.0f64; 2], [0usize; 2]);
        for j in 0..img.h {
            for i in 0..img.w {
                let Some(s) = stripe(proj.dir(i as f64 + 0.5, j as f64 + 0.5)) else { continue };
                let (k, t) = ((s.rem_euclid(2.0) >= 1.0) as usize, s.rem_euclid(1.0));
                if (0.25..=0.75).contains(&t) {
                    let px = &img.rgb[3 * (j * img.w + i)..3 * (j * img.w + i) + 3];
                    sum[k] += px.iter().map(|&v| v as f64).sum::<f64>();
                    n[k] += 1;
                }
            }
        }
        assert!(n[0] > 200 && n[1] > 200, "{n:?} pixels see the middle of a stripe");
        let (bright, dark) = (sum[0] / n[0] as f64, sum[1] / n[1] as f64);
        (bright - dark) / (bright + dark)
    }

    #[test]
    fn fast_views_keep_native_pixels_and_stopping_recovers_every_fine_detail() {
        let mut world = Lookout::new(|x, y| (0.25 * (x * 0.4).sin() + 0.11 * (y * 0.2).cos()) as f32);
        striped(&mut world, 0.75, true);
        let sky = world.sky.without_air();
        let scene = Scene { terrain: &world.terrain, sky: &sky, stars: None, milky: None, objects: &[], env: &world.env,
            thermal: &world.thermal, cloud_shift: (0.0, 0.0), crafts: vec![], bodies: None };
        let cam = Camera { x: 0.0, y: 0.0, z: 152.0, yaw: 0.0, pitch: -85.0 * DEG, fov: 30.0 * DEG };
        let set = Settings { w: 480, h: 252, mode: CamMode::Visible, gain: auto_gain(&sky, CamMode::Visible), frame: 1, speckle: 0.0, max_range: 80_000.0, two_exposures: true };
        let still = render(&scene, &cam, &set);
        let sample = world.terrain.camera_cache.recent.lock().unwrap()[0].get().unwrap();
        let mut motion = crate::detail::Detail::default();
        let mut capacity = None;
        for scale in [2.0, 8.0, 64.0, 4.0] {
            motion.ground.scale = scale;
            let moving = render_detail(&scene, &cam, &set, motion);
            let pass = world.terrain.camera_cache.recent.lock().unwrap()[0].get().unwrap();
            let allocated = (pass.surfaces.as_ptr(), pass.material.as_ptr());
            assert_eq!(allocated, *capacity.get_or_insert(allocated));
            assert_eq!((moving.w, moving.h), (set.w, set.h));
            assert!(moving.depth.iter().all(|d| d.is_finite() && *d > 100.0));
            assert!(moving.rgb != still.rgb);
            assert!(moving.rgb.chunks_exact(3).any(|p| p[0] > 1));
        }
        let back = render(&scene, &cam, &set);
        assert!(still.rgb == back.rgb && still.depth == back.depth);
        assert!(Arc::ptr_eq(&sample, &world.terrain.camera_cache.recent.lock().unwrap()[0].get().unwrap()));
    }

    #[test]
    fn a_full_frame_reuses_only_evicted_storage_and_matches_a_fresh_render() {
        let mut world = Lookout::new(|x, y| (0.25 * (x * 0.4).sin() + 0.11 * (y * 0.2).cos()) as f32);
        striped(&mut world, 0.75, true);
        let sky = world.sky.without_air();
        let scene = Scene { terrain: &world.terrain, sky: &sky, stars: None, milky: None, objects: &[], env: &world.env,
            thermal: &world.thermal, cloud_shift: (0.0, 0.0), crafts: vec![], bodies: None };
        let cam = Camera { x: 0.0, y: 0.0, z: 152.0, yaw: 0.0, pitch: -85.0 * DEG, fov: 30.0 * DEG };
        let set = Settings { w: 160, h: 84, mode: CamMode::Visible, gain: auto_gain(&sky, CamMode::Visible), frame: 1, speckle: 0.0, max_range: 80_000.0, two_exposures: true };
        let recent = || world.terrain.camera_cache.recent.lock().unwrap()[0].get().unwrap();
        let clear = || world.terrain.camera_cache.recent.lock().unwrap().clear();
        let draw = |x| render(&scene, &Camera { x, ..cam }, &set);
        let pointers = || {
            let frame = recent();
            (frame.surfaces.as_ptr(), frame.material.as_ptr())
        };
        let start = draw(0.0);
        let storage = pointers();
        draw(0.3);
        draw(0.6);
        let next = draw(0.9);
        assert_eq!(storage, pointers());
        assert_ne!(start.rgb, next.rgb);
        clear();
        let fresh = draw(0.9);
        assert!(next.rgb == fresh.rgb && next.depth == fresh.depth);
    }

    #[test]
    fn turning_uses_the_sharp_pass_once_and_still_or_zero_time_is_native() {
        let mut world = Lookout::new(|x, y| (0.25 * (x * 0.4).sin() + 0.11 * (y * 0.2).cos()) as f32);
        striped(&mut world, 0.75, true);
        let sky = world.sky.without_air();
        let scene = Scene { terrain: &world.terrain, sky: &sky, stars: None, milky: None, objects: &[], env: &world.env,
            thermal: &world.thermal, cloud_shift: (0.0, 0.0), crafts: vec![], bodies: None };
        let cam = Camera { x: 0.0, y: 0.0, z: 152.0, yaw: 0.0, pitch: -85.0 * DEG, fov: 30.0 * DEG };
        let set = Settings { w: 480, h: 252, mode: CamMode::Visible, gain: auto_gain(&sky, CamMode::Visible), frame: 1, speckle: 0.0, max_range: 80_000.0, two_exposures: true };
        let recent = || world.terrain.camera_cache.recent.lock().unwrap()[0].get().unwrap();
        let clear = || world.terrain.camera_cache.recent.lock().unwrap().clear();
        let original = render(&scene, &cam, &set);
        let first = recent();
        let mut motion = crate::detail::Detail { turning: true, ..Default::default() };
        let a = Camera { yaw: 0.4 * DEG, ..cam };
        let b = Camera { yaw: 0.8 * DEG, fov: 29.5 * DEG, ..cam };
        let pan = render_detail(&scene, &a, &set, motion);
        assert!(recent().preview);
        assert!(pan.rgb != original.rgb);
        let turn = render_detail(&scene, &b, &set, motion);
        let pass = recent();
        assert!(pass.preview);
        let dir = Projector::new(b.yaw, b.pitch, b.fov, set.w, set.h);
        let proj = Projector { detail: motion, ..dir };
        let key = pass.key;
        let cache = &world.terrain.camera_cache;
        assert!(cache.overlap(&world.terrain, key, &proj).is_some());
        for changed in [Camera { x: 0.01, ..b }, Camera { z: 152.1, ..b }, Camera { fov: 0.01, ..b }] {
            let other = Projector { detail: motion, ..Projector::new(changed.yaw, changed.pitch, changed.fov, set.w, set.h) };
            assert!(cache.overlap(&world.terrain, GroundKey { camera: changed, ..key }, &other).is_none());
        }
        let mut fast = motion;
        fast.ground.scale = 8.0;
        let quick = render_detail(&scene, &b, &set, fast);
        assert!(recent().preview);
        let still = render(&scene, &b, &set);
        assert!(!recent().preview);
        clear();
        let cold = render(&scene, &b, &set);
        assert!(still.rgb == cold.rgb && still.depth == cold.depth);
        clear();
        let coarse = render_detail(&scene, &b, &set, fast);
        assert!(!recent().preview);
        let difference = |image: &Image| image.rgb.iter().zip(&cold.rgb).map(|(&a, &b)| u64::from(a.abs_diff(b))).sum::<u64>();
        assert!(difference(&quick) < difference(&coarse) / 2);
        clear();
        cache.keep(&first);
        let direct = render_detail(&scene, &b, &set, motion);
        assert!(direct.rgb == turn.rgb && direct.depth == turn.depth);
        motion.exact = true;
        let exact = render_detail(&scene, &b, &set, motion);
        assert!(!recent().preview);
        assert!(exact.rgb == cold.rgb && exact.depth == cold.depth);
    }

    #[test]
    fn reprojected_shadows_follow_the_current_light_even_after_sunset() {
        let world = Lookout::new(|x, y| (0.25 * (x * 0.4).sin() + 0.11 * (y * 0.2).cos()) as f32);
        let cam = Camera { x: 0.0, y: 0.0, z: 15.0, yaw: 0.0, pitch: -55.0 * DEG, fov: 40.0 * DEG };
        let turned = Camera { yaw: 0.4 * DEG, ..cam };
        let photo = |angle, view: &Camera, scale: f64| {
            let sky = crate::sky::tests::model(angle, 0.2).without_air();
            let scene = Scene { terrain: &world.terrain, sky: &sky, stars: None, milky: None, objects: &[], env: &world.env,
                thermal: &world.thermal, cloud_shift: (0.0, 0.0), crafts: Vec::new(), bodies: None };
            let set = Settings { w: 240, h: 126, mode: CamMode::Visible, gain: auto_gain(&sky, CamMode::Visible), frame: 1, speckle: 0.0, max_range: 80_000.0, two_exposures: true };
            let mut motion = crate::detail::Detail { turning: scale > 0.0, ..Default::default() };
            motion.ground.scale = scale.max(1.0);
            render_detail(&scene, view, &set, motion)
        };
        let cache = &world.terrain.camera_cache;
        let clear = || cache.recent.lock().unwrap().clear();
        for (old, now) in [(65.0, 1.0), (3.0, -6.0), (-6.0, 45.0)] {
            clear();
            photo(old, &cam, 0.0);
            let fast = photo(now, &turned, 2.0);
            let slow = photo(now, &turned, 1.0);
            assert!(cache.recent.lock().unwrap()[0].get().unwrap().preview);
            clear();
            photo(now, &cam, 0.0);
            for (scale, warm) in [(2.0, fast), (1.0, slow)] {
                let fresh = photo(now, &turned, scale);
                assert!(warm.rgb == fresh.rgb && warm.depth == fresh.depth, "{old} -> {now}, {scale}");
            }
        }
    }

    #[test]
    fn a_mast_tracking_the_moving_sun_keeps_the_same_shadows_as_a_fresh_ground_pass() {
        let mut world = Lookout::new(|x, y| (2.0 * (x * 0.02).sin() + 3.0 * (y * 0.03).cos()
            + if (8_600.0..8_775.0).contains(&y) { 38.0 } else { 0.0 }) as f32);
        for (pitch, fov) in [(-0.68, 0.2), (-1.0, 0.7), (-57.0, 0.02), (-90.0, 0.00028)] {
            let photo = |world: &Lookout| shot(world, CamMode::Visible, 152.0, pitch, fov, (157, 83)).0;
            let first = photo(&world);
            assert!(first.depth.iter().any(|d| d.is_finite()));
            for elevation in [68.0, 5.0, 0.15, -3.0, 42.0] {
                world.sky = crate::sky::tests::model(elevation, 0.2).without_air();
                let warm = photo(&world);
                world.terrain.camera_cache.recent.lock().unwrap().clear();
                let cold = photo(&world);
                assert!(warm.depth == cold.depth && warm.rgb == cold.rgb, "{pitch} {fov} {elevation}");
            }
        }
    }

    #[test]
    fn fast_display_levels_match_the_original_curve_at_quantization_boundaries() {
        let table = Tone::table();
        for shift in 0x80..0x7f80 {
            for fraction in [0, 0x4000, 0x8000, 0xbfff, 0xffff] {
                let x = f32::from_bits((shift << 16) | fraction);
                for v in [x, x / (1.0 - x).max(1e-8)] {
                    let value = tone(v) * 255.0;
                    let edge = 0.5 - value.fract();
                    for n in [-0.5, 0.0, edge, edge - 0.0001, edge + 0.0001, 0.5] {
                        let n = n.clamp(-0.5, 0.5);
                        assert_eq!(table.byte(v, n), (value + n + 0.5) as u8, "{v} {n}");
                    }
                }
            }
        }
        for v in [f32::NAN, f32::INFINITY, -1.0, 0.0, 1e-40, f32::MAX] {
            for n in [-0.5, 0.0, 0.5] {
                assert_eq!(table.byte(v, n), (tone(v) * 255.0 + n + 0.5) as u8);
            }
        }
    }

    #[test]
    fn small_changes_in_sun_direction_reuse_only_proven_clear_sight_lines() {
        let mut world = Lookout::new(|x, y| (0.25 * (x * 0.08).sin() + if (900.0..920.0).contains(&y) { 50.0 } else { 0.0 }) as f32);
        let photo = |world: &Lookout| shot(world, CamMode::Visible, 152.0, -10.0, 0.1, (165, 87)).0;
        let _ = photo(&world);
        world.sky = crate::sky::tests::model(41.0, 0.2).without_air();
        let _ = photo(&world);
        let pass = world.terrain.camera_cache.recent.lock().unwrap()[0].get().unwrap();
        let light = || pass.sunlight.lock().unwrap().clone().unwrap();
        let first = light();
        assert!(first.steps.contains(&0));
        world.sky.sun.y += 0.0001;
        world.sky.sun = world.sky.sun.unit();
        let warm = photo(&world);
        assert!(Arc::ptr_eq(&first, &light()));
        world.terrain.camera_cache.recent.lock().unwrap().clear();
        let fresh = photo(&world);
        assert!(warm.depth == fresh.depth && warm.rgb == fresh.rgb);
    }

    #[test]
    fn shortened_shadow_paths_match_full_paths_including_nearby_light_angles() {
        let (w, h) = (113, 59);
        let mut partial = false;
        for (base, eye, pitch, fov, flat) in [(-4500.0, 2.0, -19.0, 110.0, false), (0.0, 152.0, -9.0, 0.3, false), (18000.0, 3.0, -75.0, 160.0, false), (0.0, 4.0, -45.0, 90.0, true)] {
            let world = Lookout::new(|x, y| if flat { 0.0 } else { (base + (0.29 * x).sin() + 0.5 * (2.1 * y).cos() + if (8.0..12.0).contains(&x) { 5.0 } else { 0.0 }) as f32 });
            let (_, proj) = shot(&world, CamMode::Visible, eye, pitch, fov, (w, h));
            let pass = world.terrain.camera_cache.recent.lock().unwrap()[0].get().unwrap();
            let cam = pass.key.camera;
            let geo = GGeo::new(&proj, cam.yaw);
            let mut march = March {
                rays: PixelRays::default(),
                tv: TView { covered: false, lv: &world.terrain.levels }, gen: &world.terrain.gen, cam, geo: &geo,
                sun_up: true, plain: false, sun_h: (1.0, 0.0), sun_tan: 0.0,
                ceiling: (world.terrain.h_ceiling as f64).max(cam.z), max_range: pass.key.range,
            };
            for (az, slope) in [(0.01_f64, 0.1), (2.94, 0.55), (5.8, 1.7)] {
                march.sun_h = az.sin_cos();
                march.sun_tan = slope;
                let sun = march.sunlight(&proj, &pass);
                if flat && slope > 0.5 {
                    let group = (h / 2) * w.div_ceil(SUN_GROUP) + (w / 2) / SUN_GROUP;
                    assert_eq!(sun.steps[group], 0, "wide strip of level ground in sunlight");
                }
                partial |= sun.steps.iter().any(|&v| v > 0 && v < SUN_STEPS);
                let mut moving: Vec<_> = pass.material.iter().step_by(3).copied().collect();
                for (i, p) in moving.iter_mut().enumerate() {
                    p.shadow = if i % 7 == 0 || p.cell == 0.0 { 0.375 } else { -1.0 };
                }
                march.light_samples(&proj, &mut moving, |i| 3 * i, &Default::default());
                for (i, p) in moving.into_iter().enumerate() {
                    let k = 3 * i;
                    let dir = || proj.dir((k % w) as f64 + 0.5, (k / w) as f64 + 0.5);
                    let want = if i % 7 == 0 || p.cell == 0.0 { 0.375 } else { march.light(p, dir, SUN_STEPS).shadow };
                    assert_eq!(p.shadow, want, "moving node {i} at pixel {k}, base {base} slope {slope}");
                }
                for delta in [-SUN_DRIFT, SUN_DRIFT] {
                    march.sun_h = (az + delta).sin_cos();
                    march.sun_tan = slope + delta;
                    assert!(Arc::ptr_eq(&sun, &march.sunlight(&proj, &pass)));
                    for (k, &hit) in pass.material.iter().enumerate() {
                        if hit.cell == 0.0 { continue; }
                        let (x, y) = (k % w, k / w);
                        let steps = sun.steps[y * w.div_ceil(SUN_GROUP) + x / SUN_GROUP];
                        let dir = || proj.dir(x as f64 + 0.5, y as f64 + 0.5);
                        assert_eq!(march.light(hit, dir, steps).shadow, march.light(hit, dir, SUN_STEPS).shadow, "({x},{y}) base {base} slope {slope} steps {steps}");
                    }
                }
            }
        }
        assert!(partial);
    }

    #[test]
    fn warm_ground_is_exact_after_changes_of_light_and_never_replaces_new_cells() {
        let mut world = Lookout::new(|x, y| ((0.4 * x).sin() + (0.25 * y).cos()) as f32);
        let take = |world: &Lookout, mode, fov| shot(world, mode, 12.0, -70.0, fov, (160, 84)).0;
        let first = take(&world, CamMode::Visible, 110.0);
        let cached = world.terrain.camera_cache.recent.lock().unwrap()[0].get().unwrap();
        let same = take(&world, CamMode::Visible, 110.0);
        assert!(first.rgb == same.rgb && first.depth == same.depth);
        let _ = take(&world, CamMode::Nir, 110.0);
        assert!(Arc::ptr_eq(&cached, &world.terrain.camera_cache.recent.lock().unwrap()[0].get().unwrap()));
        world.sky = crate::sky::tests::model(5.5, 0.1);
        let lit = take(&world, CamMode::Visible, 110.0);
        assert!(first.rgb != lit.rgb && first.depth == lit.depth);
        let narrow = take(&world, CamMode::Visible, 5.0);
        assert!(lit.depth != narrow.depth);
        assert!(take(&world, CamMode::Visible, 110.0).rgb == lit.rgb);
        world.terrain.camera_cache.recent.lock().unwrap().clear();
        let clean = take(&world, CamMode::Visible, 110.0);
        assert!(lit.rgb == clean.rgb && lit.depth == clean.depth);
        let before = world.terrain.snapshot();
        striped(&mut world, 0.75, true);
        let changed = take(&world, CamMode::Visible, 110.0);
        assert!(changed.rgb != clean.rgb);
        assert!(cached.stamp.matches(&before) && !cached.stamp.matches(&world.terrain));
    }

    #[test]
    fn one_arcsecond_mast_view_resolves_submillimetre_steps_on_a_distant_slope() {
        let (w, h) = (512, 96);
        let mut world = Lookout::new(|x, y| (-4500.0 + x / 16.0 + y / 32.0) as f32);
        world.sky = world.sky.without_air();
        let (eye, range) = (150.0, 4200.0);
        let pitch = ((range / 32.0 - eye - sag(range)) / range).atan() / DEG;
        let (img, proj) = shot(&world, CamMode::Visible, eye, pitch, 1.0 / 3600.0, (w, h));
        let pass = world.terrain.camera_cache.recent.lock().unwrap()[0].get().unwrap();
        let pixel = range / proj.f;
        assert!(pixel < 0.00005);
        for (i, sample) in pass.surfaces.iter().enumerate() {
            let d = proj.dir((i % w) as f64 + 0.5, (i / w) as f64 + 0.5);
            let a = (d.x * d.x + d.y * d.y) / (2.0 * PLANET_R);
            let b = d.x / 16.0 + d.y / 32.0 - d.z;
            let depth = 2.0 * eye / (b + (b * b - 4.0 * eye * a).sqrt());
            assert!((sample.depth - depth).abs() < 0.01 * pixel, "ray {i} landed at {} instead of {depth}", sample.depth);
            assert!((img.depth[i] as f64 - depth).abs() <= f32::EPSILON as f64 * depth);
        }
    }

    #[test]
    fn slope_uses_the_same_height_at_level_changes_and_window_edges() {
        let ground = Terrain::from_fn(0.0, 0.0, |x, y| ((x * 0.9).sin() + 0.7 * (y * 0.25).cos()) as f32);
        let tv = TView { covered: false, lv: &ground.levels };
        let cam = Camera { x: 1.0, y: -2.0, z: 150.0, yaw: 0.0, pitch: 0.0, fov: 1.0 };
        let centred = TView::at(tv.lv, &cam);
        assert!(centred.covered);
        assert!(!TView::at(tv.lv, &Camera { x: 30.0, ..cam }).covered);
        for (k, lv) in tv.lv.iter().enumerate() {
            for ratio in [0.7, 0.8, 0.9, 0.99999, 1.0, 1.00001] {
                let d = Terrain::level_reach(k) * ratio;
                for (dx, dy) in [(d, 0.0), (0.0, -d), (-0.8 * d, 0.6 * d)] {
                    let (x, y) = (cam.x + dx, cam.y + dy);
                    assert_eq!(centred.pick(x, y, d), tv.pick(x, y, d));
                    assert_eq!(centred.stencil(x, y, d).2, tv.stencil(x, y, d).2);
                }
                for u in [-3.1, -3.0, -2.0, 1.0, 2.0, 2.5, 3.0, 3.1, 150.25, 255.0] {
                    let x = (lv.ix0 as f64 + u + if u < 0.0 { lv.n as f64 } else { 0.0 }) * lv.cell;
                    for (x, y) in [(x, 0.0), (0.0, x), (x, -x)] {
                        let (s, e, side) = tv.stencil(x, y, d);
                        let (centre, cell) = tv.sample(x, y, d);
                        assert_eq!((s.h, s.albedo, e), (centre.h, centre.albedo, cell));
                        assert_eq!(side, [
                            tv.height(x + e, y, d), tv.height(x - e, y, d),
                            tv.height(x, y + e, d), tv.height(x, y - e, d),
                        ]);
                    }
                }
            }
        }
    }

    #[test]
    fn height_and_next_crossing_agree_on_both_sides_of_each_grid_line() {
        let ground = Terrain::from_fn(0.0, 0.0, |x, y| (0.25 * x - y) as f32);
        for lv in &ground.levels {
            for i in [-2003.0, -30.0, -1.0, 0.0, 22.0, 700.0, 415763.0] {
                for f in [-0.5, -1.1e-8, -1e-8, -0.9e-8, 0.0, 0.9e-8, 1e-8, 1.1e-8, 0.375] {
                    let x = (i + 0.5 + f) * lv.cell;
                    let y = (0.5 - i - f) * lv.cell;
                    for (dx, dy) in [(1.0, 0.0), (-1.0, 1e-15), (0.0, -1.0), (0.0, 1.0), (0.6, -0.8), (-0.8, 0.6)] {
                        let step = next_post(x, dx, lv.cell).min(next_post(y, dy, lv.cell));
                        assert_eq!(lv.height_step(x, y, dx, dy), (lv.height(x, y), step));
                    }
                }
            }
        }
    }

    #[test]
    fn wide_edge_depth_follows_the_first_intersection_with_resolved_relief() {
        for ridge in [false, true] {
            let mut world = Lookout::new(|x, _| {
                if ridge {
                    (2.1 * (1.0 - (x.abs() - 13.0).abs() / 0.25).max(0.0)) as f32
                } else {
                    (0.06 * (TAU * x / 0.5).sin()) as f32
                }
            });
            world.sky = world.sky.without_air();
            let tv = TView { covered: false, lv: &world.terrain.levels };
            for (w, h) in [(640, 336), (2048, 1075)] {
                let eye = 12.0;
                let (img, proj) = shot(&world, CamMode::Elevation3d, eye, -90.0, 110.0, (w, h));
                let (mut n, mut error, mut worst, mut occluded, mut wrong) = (0, 0.0, 0.0f64, 0, 0);
                for j in (0..h).step_by(if ridge { 7 } else { 1 }) {
                    for i in 0..w {
                        let d = proj.dir(i as f64 + 0.5, j as f64 + 0.5);
                        let (x, y) = (eye / -d.z * d.x, eye / -d.z * d.y);
                        if !(14.5..16.5).contains(&x.abs()) || y.abs() >= 3.0 {
                            continue;
                        }
                        let r = d.x.hypot(d.y);
                        let gap = |t: f64| eye + t * d.z + sag(t * r) - tv.height(t * d.x, t * d.y, t * r) as f64;
                        let mut lo = (eye - if ridge { 2.2 } else { 0.1 }) / -d.z;
                        let mut hi = (eye + 0.1) / -d.z;
                        if ridge {
                            while gap(lo + 0.005) > 0.0 && lo < hi {
                                lo += 0.005;
                            }
                            hi = lo + 0.005;
                        }
                        assert!(gap(lo) > 0.0 && gap(hi) <= 0.0);
                        for _ in 0..26 {
                            let t = (lo + hi) * 0.5;
                            if gap(t) > 0.0 { lo = t } else { hi = t }
                        }
                        let actual = img.depth[j * w + i] as f64;
                        let delta = (actual - hi).abs();
                        if d.x.abs() * hi < 14.0 {
                            occluded += 1;
                        }
                        wrong += ((d.x.abs() * hi < 14.0) != (d.x.abs() * actual < 14.0)) as usize;
                        n += 1;
                        error += delta * delta;
                        worst = worst.max(delta);
                    }
                }
                let rms = (error / n as f64).sqrt();
                eprintln!("wide relief {w} ridge={ridge}: {n} pixels, {occluded} hidden, {wrong} wrong, RMS {rms:.7} m, worst {worst:.7} m");
                assert!(n > 400);
                if ridge {
                    assert!(occluded > 0 && occluded < n);
                    assert!(wrong * 100 < n);
                } else {
                    assert!(rms < 0.005 && worst < 0.03);
                }
            }
        }
    }

    #[test]
    fn wide_edges_resolve_the_finest_ground_stripes() {
        let mut world = Lookout::new(|_, _| 0.0);
        world.sky = world.sky.without_air();
        striped(&mut world, CELL0, true);
        for size in [(640, 336), (2048, 1075)] {
            for fov in [110.0, 120.0, 150.0, 180.0] {
                let eye = 12.0;
                let (img, proj) = shot(&world, CamMode::Visible, eye, -90.0, fov, size);
                let contrast = stripe_contrast(&img, &proj, |d| {
                    let t = eye / -d.z;
                    let (x, y) = (d.x * t, d.y * t);
                    (t > 0.0 && x.abs() > 14.5 && x.abs() < 16.5 && y.abs() < 3.0).then(|| x / CELL0)
                });
                assert!(contrast > 0.21, "{size:?} {fov} {contrast}");
            }
        }
    }

    #[test]
    fn narrow_nadir_samples_the_cells_under_the_camera() {
        let mut world = Lookout::new(|_, _| 0.0);
        let lv = &mut world.terrain.levels[0];
        for i in [0, lv.n - 1] {
            for j in [0, lv.n - 1] {
                lv.cells[i + j * lv.n].rgb = [255, 0, 0];
            }
        }
        for eye in [2.0, 150.0] {
            for pitch in [-90.0, -89.999] {
                let (img, _) = shot(&world, CamMode::Visible, eye, pitch, 1.0 / 3600.0, (160, 84));
                assert!(img.rgb.chunks_exact(3).all(|p| p[0] > p[1].saturating_mul(2)));
                assert!(img.depth.iter().all(|d| (*d as f64 - eye).abs() < 0.0001));
            }
        }
    }

    #[test]
    fn stripes_a_few_pixels_wide_on_the_ground_straight_below_reach_the_picture_at_640_and_2048_pixels() {
        let mut world = Lookout::new(|_, _| 0.0);
        striped(&mut world, 0.5, true);
        for size in [(640, 336), (2048, 1075)] {
            let f = size.0 as f64 / 2.0 / (35.0 * DEG).tan();
            // from this high a stripe is 2.5 pixels wide; only near the middle is the ground as detailed as the stripes
            let eye = 0.5 * f / 2.5;
            let (img, proj) = shot(&world, CamMode::Visible, eye, -90.0, 70.0, size);
            let contrast = stripe_contrast(&img, &proj, |d| {
                let t = eye / -d.z;
                (d.x.hypot(d.y) * t < 12.0).then(|| d.x * t / 0.5)
            });
            assert!(contrast > 0.47, "{size:?}: the stripes straight below have a contrast of {contrast:.3}");
        }
    }

    #[test]
    fn stripes_a_pixel_and_a_half_high_on_the_ground_ahead_reach_the_picture_at_640_and_2048_pixels() {
        let mut world = Lookout::new(|_, _| 0.0);
        striped(&mut world, CELL0, false);
        for size in [(640, 336), (2048, 1075)] {
            let f = size.0 as f64 / 2.0 / (35.0 * DEG).tan();
            // so low that 12 m ahead a stripe of the finest ground cells is a pixel and a half high
            let eye = 1.5 * 144.0 / (f * CELL0);
            // looking down at 12 m ahead, which leaves the stripes 6 m ahead (four times higher) in the picture
            let (img, proj) = shot(&world, CamMode::Visible, eye, -(eye / 12.0).atan() / DEG, 70.0, size);
            let at = |near: f64, far: f64| {
                move |d: V3| {
                    let t = eye / -d.z;
                    (d.z < 0.0 && (near..far).contains(&(d.y * t)) && (d.x * t).abs() < 3.0).then(|| d.y * t / CELL0)
                }
            };
            let (near, far) = (stripe_contrast(&img, &proj, at(5.5, 6.5)), stripe_contrast(&img, &proj, at(11.0, 13.0)));
            assert!(far > 0.5 * near, "{size:?}: the stripes 12 m ahead have a contrast of {far:.3}, those 6 m ahead {near:.3}");
        }
    }

    #[test]
    fn the_pebbles_on_ground_seen_from_above_at_an_angle_are_as_sharp_in_a_large_picture_as_in_a_small_one_as_detailed() {
        let world = Lookout::new(|_, _| 0.0);
        // the small picture is the middle of the large one, with pixels as large: a buffer small enough to be sampled finely
        for ((w, h), (sw, sh)) in [((640, 336), (200, 100)), ((2048, 1075), (640, 337))] {
            let f = w as f64 / 2.0 / (35.0 * DEG).tan();
            // from this high the finest pebbles 14 m ahead and below are 2 or 3 pixels across
            let eye = f / 100.0;
            let (large, _) = shot(&world, CamMode::Visible, eye, -45.0, 70.0, (w, h));
            let (small, _) = shot(&world, CamMode::Visible, eye, -45.0, 2.0 * (sw as f64 / 2.0 / f).atan() / DEG, (sw, sh));
            let (dx, dy) = ((w - sw) / 2, (h - sh) / 2);
            let (mut diff, mut detail, mut mean) = (0.0f64, 0.0f64, 0.0f64);
            let level = |img: &Image, i: usize, j: usize| img.rgb[3 * (j * img.w + i)..3 * (j * img.w + i) + 3].iter().map(|&v| v as f64).sum::<f64>();
            for j in 0..sh {
                for i in 0..sw {
                    mean += level(&small, i, j) / (sw * sh) as f64;
                }
            }
            for j in 0..sh {
                for i in 0..sw {
                    let (a, b) = (level(&small, i, j), level(&large, i + dx, j + dy));
                    diff += (a - b) * (a - b);
                    detail += (a - mean) * (a - mean);
                }
            }
            let off = (diff / detail).sqrt();
            assert!(off < 0.17, "{w}x{h}: the middle of the picture is {off:.3} of its detail off");
        }
    }

    /// The bytes of the pixel (i, j) of a picture of the thermal camera (`triple`: of the triple one, whose red it is) where
    /// it shows a sky of `t` K over the temperatures `range`: the colour of its place in the range, and the dither.
    fn thermal_pixel(triple: bool, t: f32, (lo, hi): (f32, f32), i: usize, j: usize) -> [u8; 3] {
        let level = (t - lo) / (hi - lo);
        let c = if triple { [level.clamp(0.0, 1.0), 0.0, 0.0] } else { ironbow(level) };
        let n = hash2f(i as i64, j as i64, 0xD17) - 0.5;
        c.map(|v| (v * 255.0 + n + 0.5).clamp(0.0, 255.0) as u8)
    }

    /// The glow of the air (K) that the thermal cameras see towards `dir` through dust of the opacity `tau`.
    fn air_kelvin(tau: f32, dir: V3) -> f32 {
        150.0 + 22.0 * tau.min(2.0) + 55.0 * (-(dir.z.max(0.0) as f32) / 0.2).exp()
    }

    const THERMAL_MODES: [CamMode; 2] = [CamMode::Thermal, CamMode::ThermalTriple];

    #[test]
    fn without_the_air_the_empty_sky_of_the_thermal_cameras_is_as_cold_all_over_and_with_the_air_it_glows_as_it_always_did() {
        // the picture of the review (R6-008): the sky 30 degrees up, 50 degrees wide, no dust, no body, shown from 100 to 250 K
        let mut world = Lookout::new(|_, _| 0.0);
        world.sky = crate::sky::tests::model(30.0, 0.0);
        (world.thermal.t_lo, world.thermal.t_hi) = (100.0, 250.0);
        let air = THERMAL_MODES.map(|mode| shot(&world, mode, 2.0, 30.0, 50.0, (160, 84)));
        world.sky = world.sky.without_air();
        let clear = THERMAL_MODES.map(|mode| shot(&world, mode, 2.0, 30.0, 50.0, (160, 84)).0);
        for (k, mode) in THERMAL_MODES.into_iter().enumerate() {
            let ((air, proj), clear, triple) = (&air[k], &clear[k], mode == CamMode::ThermalTriple);
            assert!(air.depth.iter().chain(&clear.depth).all(|d| d.is_infinite()), "{mode:?}: nothing but sky");
            let middle = 3 * (air.w * (air.h / 2) + air.w / 2);
            assert_eq!(air.rgb[middle..middle + 3], if triple { [93, 0, 0] } else { [155, 0, 126] }, "{mode:?}: the middle of the review's picture with the air");
            for j in 0..air.h {
                for i in 0..air.w {
                    let (p, dir) = (3 * (j * air.w + i), proj.dir(i as f64 + 0.5, j as f64 + 0.5));
                    // with the air its glow, warmer towards the horizon, over the display of the ground: as it always was
                    assert_eq!(air.rgb[p..p + 3], thermal_pixel(triple, air_kelvin(0.0, dir), (100.0, 250.0), i, j), "{mode:?} with the air at {i} {j}");
                    // without it the 3 K of space all over: the middle of a display that spans a kelvin, as an orbiter's of open space
                    assert_eq!(clear.rgb[p..p + 3], thermal_pixel(triple, 3.0, (2.5, 3.5), i, j), "{mode:?} without the air at {i} {j}");
                }
            }
            assert_eq!(changed(air, clear).len(), air.w * air.h, "{mode:?}: the glow of the air is gone from every pixel");
        }
    }

    #[test]
    fn beside_the_ground_the_sky_of_the_thermal_cameras_without_the_air_is_the_3_k_of_space_and_the_ground_keeps_its_temperatures() {
        let mut world = Lookout::new(|_, _| 0.0);
        let air = world.sky.clone();
        // the display of the ground, the review's (the glow of the air is in it) and one from 0 to 6 K: open space is its
        // middle, the air and the ground are beyond its warm end
        for range in [(world.thermal.t_lo, world.thermal.t_hi), (100.0, 250.0), (0.0, 6.0)] {
            (world.thermal.t_lo, world.thermal.t_hi) = range;
            for mode in THERMAL_MODES {
                let triple = mode == CamMode::ThermalTriple;
                world.sky = air.clone();
                let (with, proj) = shot(&world, mode, 2.0, 5.0, 50.0, (160, 84));
                world.sky = air.without_air();
                let without = shot(&world, mode, 2.0, 5.0, 50.0, (160, 84)).0;
                assert_eq!(with.depth, without.depth, "{mode:?}: the same view");
                let (w, h) = (with.w, with.h);
                let (mut sky, mut ground) = (0, 0);
                for j in 0..h {
                    for i in 0..w {
                        let (k, dir) = (j * w + i, proj.dir(i as f64 + 0.5, j as f64 + 0.5));
                        let (a, b) = (&with.rgb[3 * k..3 * k + 3], &without.rgb[3 * k..3 * k + 3]);
                        if with.depth[k].is_infinite() {
                            sky += 1;
                            assert_eq!(a, thermal_pixel(triple, air_kelvin(air.tau, dir), range, i, j), "{mode:?} over {range:?}: the sky with the air at {i} {j}");
                            assert_eq!(b, thermal_pixel(triple, 3.0, range, i, j), "{mode:?} over {range:?}: the sky without the air at {i} {j}");
                        } else if (j.saturating_sub(3)..j).all(|r| with.depth[r * w + i].is_finite()) {
                            // (the pixels of the skyline are part sky)
                            ground += 1;
                            assert_eq!(a, b, "{mode:?} over {range:?}: the ground at {i} {j}");
                        }
                    }
                }
                assert!(sky > 3000 && ground > 3000, "{mode:?}: {sky} pixels of sky and {ground} of ground");
            }
        }
    }

    /// A tile of AllWISE W3 (512 pixels a side) with the samples `sample(x, y)`, kept as the tiles of the survey are, in the
    /// data folder `data` of a test.
    fn w3_tile(data: &std::path::Path, name: &str, sample: impl Fn(usize, usize) -> u8) -> std::path::PathBuf {
        let (png, tile) = (data.join(name).with_extension("png"), data.join(name).with_extension("jxl"));
        write_png(&png, 512, 512, 1, &(0..512 * 512).map(|k| sample(k % 512, k / 512)).collect::<Vec<u8>>()).unwrap();
        assert!(crate::jxl::spawn_encode_q(&png, &tile, crate::jxl::Quality::Lossless, 3, 1, std::process::Stdio::null()).unwrap().wait().unwrap().success());
        tile
    }

    /// Squares of 64 pixels of such a tile (7 degrees of the sky in the coarsest map), a cold and a warm one by turns.
    fn squares(x: usize, y: usize) -> u8 {
        if (x / 64 + y / 64) % 2 == 0 {
            64
        } else {
            192
        }
    }

    /// The temperature (K) of the thermal sky where a tile of AllWISE W3 has the sample `sample`.
    fn w3_kelvin(sample: u8) -> f32 {
        use crate::skymaps::{wise_kelvin, SURVEYS};
        wise_kelvin(SURVEYS.iter().find(|s| s.key == "wise_w3").unwrap().cal.lut()[sample as usize])
    }

    /// The maps of the sky of the data folder `data` of a test, with the coarsest map of AllWISE W3 in it: its twelve tiles
    /// of order 0, each a copy of the file that `tile` names for it.
    fn w3_maps(data: &std::path::Path, tile: impl Fn(u64) -> std::path::PathBuf) -> MilkyWay {
        use crate::skymaps::{hips_rel, SkyMaps, HIPS_DIR, SURVEYS};
        let w3 = SURVEYS.iter().find(|s| s.key == "wise_w3").unwrap();
        for n in 0..12 {
            let to = data.join(HIPS_DIR).join(hips_rel(w3, 0, n)).with_extension("jxl");
            std::fs::create_dir_all(to.parent().unwrap()).unwrap();
            std::fs::copy(tile(n), to).unwrap();
        }
        let mut milky = MilkyWay::from_rgb(1, 1, vec![0; 3]);
        milky.maps = Some(SkyMaps::open(data).expect("the JPEG XL tools are here"));
        milky
    }

    /// `shot` on 160 by 84 pixels from 2 m above the ground, looking north `pitch` degrees up and `fov` degrees wide, with
    /// the maps of the sky of `milky` behind it, in one exposure or two.
    fn sky_shot(world: &Lookout, milky: &MilkyWay, mode: CamMode, (pitch, fov): (f64, f64), two_exposures: bool) -> Image {
        let scene = Scene { terrain: &world.terrain, sky: &world.sky, stars: None, milky: Some(milky), objects: &[], env: &world.env, thermal: &world.thermal, cloud_shift: (0.0, 0.0), crafts: vec![], bodies: None };
        let cam = Camera { x: 0.0, y: 0.0, z: world.terrain.height(0.0, 0.0) as f64 + 2.0, yaw: 0.0, pitch: pitch * DEG, fov: fov * DEG };
        render(&scene, &cam, &Settings { w: 160, h: 84, mode, gain: auto_gain(&world.sky, mode), frame: 1, speckle: 0.0, max_range: 80_000.0, two_exposures })
    }

    /// The temperatures (K) that the maps of `milky` have of the thermal sky where the pixels of `sky_shot` look, pixel by
    /// pixel, once the maps have read the tiles of the picture.
    fn kelvin_of_the_maps(world: &Lookout, milky: &MilkyWay, (pitch, fov): (f64, f64)) -> Vec<f32> {
        let proj = Projector::new(0.0, pitch * DEG, fov * DEG, 160, 84);
        for _ in 0..1000 {
            let views = world.sky.sky_views(Some(milky), None, &proj, &[crate::skymaps::SkyBand::Thermal]);
            let seen: Vec<f32> = (0..proj.w * proj.h).filter_map(|k| world.sky.infrared_kelvin(views.first().map(|v| &v.1), proj.dir((k % proj.w) as f64 + 0.5, (k / proj.w) as f64 + 0.5))).collect();
            if seen.len() == proj.w * proj.h {
                return seen;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        panic!("the maps of the test do not cover the sky of the picture");
    }

    #[test]
    fn without_the_air_the_thermal_cameras_show_the_maps_of_the_thermal_sky_over_the_temperatures_of_that_sky_and_with_the_air_no_map() {
        if !crate::jxl::tools_available() {
            eprintln!("SKIP: cjxl/djxl missing");
            return;
        }
        // AllWISE W3 in cold and warm squares all over the sky
        let data = crate::ctx::fixtures::scratch("thermal_sky");
        let tile = w3_tile(&data, "squares", squares);
        let milky = w3_maps(&data, |_| tile.clone());
        let (cold, warm) = (w3_kelvin(64), w3_kelvin(192));
        assert!(cold > 50.0 && warm > cold + 1.0 && warm < 65.0, "the squares are {cold} K and {warm} K");
        let mut world = Lookout::new(|_, _| 0.0);
        let air = world.sky.clone();
        // the sky 30 degrees up, 50 degrees wide; what the maps have where its pixels look: nearly half of them at a cold
        // square, nearly half at a warm one
        let view = (30.0, 50.0);
        let kelvin = kelvin_of_the_maps(&world, &milky, view);
        let (on_cold, on_warm) = (kelvin.iter().filter(|&&t| (t - cold).abs() < 0.01).count(), kelvin.iter().filter(|&&t| (t - warm).abs() < 0.01).count());
        assert!(on_cold > 3000 && on_warm > 3000, "{on_cold} pixels look at a cold square, {on_warm} at a warm one");
        for mode in THERMAL_MODES {
            // with the air the camera does not see through it: the picture is the one without the maps
            world.sky = air.clone();
            assert!(changed(&sky_shot(&world, &milky, mode, view, false), &shot(&world, mode, 2.0, 30.0, 50.0, (160, 84)).0).is_empty(), "{mode:?}: the maps of the sky change the picture with the air");
            // without it every pixel shows the temperature of the maps where it looks, over a display that runs from the cold
            // squares to the warm ones
            world.sky = air.without_air();
            let img = sky_shot(&world, &milky, mode, view, false);
            for (k, &t) in kelvin.iter().enumerate() {
                let (got, want) = (&img.rgb[3 * k..3 * k + 3], thermal_pixel(mode == CamMode::ThermalTriple, t, (cold, warm), k % img.w, k / img.w));
                assert!((0..3).all(|c| (got[c] as i32 - want[c] as i32).abs() <= 1), "{mode:?} at {} {}: {got:?} for {t} K, not {want:?}", k % img.w, k / img.w);
            }
        }
        drop(milky);
        std::fs::remove_dir_all(data).ok();
    }

    #[test]
    fn without_the_air_a_close_look_of_the_thermal_cameras_at_the_sky_asks_for_the_finer_maps_that_its_pixels_need_and_with_the_air_for_none() {
        use std::sync::atomic::Ordering;
        use std::time::{Duration, Instant};
        if !crate::jxl::tools_available() || std::process::Command::new("curl").arg("--version").output().is_err() {
            eprintln!("SKIP: cjxl/djxl or curl missing");
            return;
        }
        let mut world = Lookout::new(|_, _| 0.0);
        let air = world.sky.clone();
        for (k, mode) in THERMAL_MODES.into_iter().enumerate() {
            // the maps of an empty data folder, which may download from a server that holds every answer back
            let data = crate::ctx::fixtures::scratch(&format!("thermal_sky_fetch_{k}"));
            let server = crate::skymaps::tests::Server::start();
            server.open.store(false, Ordering::Relaxed);
            let maps = crate::skymaps::SkyMaps::open(&data).expect("the JPEG XL tools are here");
            maps.serve_from(&server.base);
            maps.set_offline(false);
            let mut milky = MilkyWay::from_rgb(1, 1, vec![0; 3]);
            milky.maps = Some(maps.clone());
            // a degree of the sky on 160 pixels: 22.5" a pixel, which the map of order 5 (12.9") is for, finer than the maps
            // that come with the data
            world.sky = air.clone();
            sky_shot(&world, &milky, mode, (30.0, 1.0), false);
            std::thread::sleep(Duration::from_millis(200));
            assert!(maps.settled() && server.hits().is_empty(), "{mode:?}: with the air a map of the thermal sky is asked for: {:?}", server.hits());
            world.sky = air.without_air();
            sky_shot(&world, &milky, mode, (-60.0, 1.0), true);
            std::thread::sleep(Duration::from_millis(100));
            assert!(maps.settled() && server.hits().is_empty(), "{mode:?} asked for sky completely behind the ground");
            let start = Instant::now();
            while !server.hits().iter().any(|p| p.starts_with("/wise_w3/Norder5/")) {
                assert!(start.elapsed() < Duration::from_secs(20), "{mode:?}: without the air the map of order 5 is not asked for: {:?}", server.hits());
                sky_shot(&world, &milky, mode, (30.0, 1.0), false);
                std::thread::sleep(Duration::from_millis(20));
            }
            maps.shutdown(Duration::from_millis(500));
            drop((milky, maps, server));
            std::fs::remove_dir_all(data).ok();
        }
    }

    #[test]
    fn the_allwise_maps_on_this_computer_reach_the_thermal_pictures_of_the_rover_without_the_air() {
        use crate::skymaps::{hips_rel, HIPS_DIR, SURVEYS};
        if !crate::jxl::tools_available() {
            eprintln!("SKIP: cjxl/djxl missing");
            return;
        }
        // copies of the twelve tiles of the coarsest map of AllWISE W3 that come with the data
        let w3 = SURVEYS.iter().find(|s| s.key == "wise_w3").unwrap();
        let real = |n: u64| std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("data").join(HIPS_DIR).join(hips_rel(w3, 0, n)).with_extension("jxl");
        if let Some(n) = (0..12).find(|&n| !real(n).exists()) {
            eprintln!("SKIP: the AllWISE W3 tile {} is not on this computer (marsrover sky-fetch)", real(n).display());
            return;
        }
        let data = crate::ctx::fixtures::scratch("thermal_sky_real");
        let milky = w3_maps(&data, real);
        let mut world = Lookout::new(|_, _| 0.0);
        world.sky = world.sky.without_air();
        // the warm dust of the Milky Way where the pixels look, pixel by pixel
        let kelvin = kelvin_of_the_maps(&world, &milky, (30.0, 50.0));
        let (lo, hi) = kelvin.iter().fold((f32::INFINITY, f32::NEG_INFINITY), |(lo, hi), &t| (lo.min(t), hi.max(t)));
        assert!(lo > 50.0 && hi < 70.0 && hi > lo + 0.2, "the sky of the maps runs from {lo} to {hi} K");
        for mode in THERMAL_MODES {
            let img = sky_shot(&world, &milky, mode, (30.0, 50.0), false);
            assert!(img.depth.iter().all(|d| d.is_infinite()), "{mode:?}: nothing but sky");
            // the red of the pixels (the level of the triple camera; it rises with the temperature in the colours of the
            // thermal one as well) by the temperature of the maps there
            let mut px: Vec<(f32, u8)> = kelvin.iter().enumerate().map(|(k, &t)| (t, img.rgb[3 * k])).collect();
            px.sort_by(|a, b| a.0.total_cmp(&b.0));
            let tenth = px.len() / 10;
            let red = |p: &[(f32, u8)]| p.iter().map(|p| p.1 as f64).sum::<f64>() / p.len() as f64;
            let (coldest, warmest) = (red(&px[..tenth]), red(&px[px.len() - tenth..]));
            eprintln!("{mode:?}: the sky of the maps from {lo} to {hi} K, the red of its coldest tenth {coldest:.1}, of its warmest {warmest:.1}");
            assert!(warmest > coldest + 100.0, "{mode:?}: the warmest tenth of the sky shows at {warmest:.1}, the coldest at {coldest:.1}");
        }
        drop(milky);
        std::fs::remove_dir_all(data).ok();
    }

    #[test]
    fn a_body_in_a_sky_without_the_air_keeps_its_temperatures_and_its_display_in_the_thermal_pictures() {
        // the Sun, a disc of 50 pixels in the middle of a picture of nothing but sky, which the camera is pointed at
        let mut open = Lookout::new(|_, _| 0.0);
        let air = open.sky.clone();
        let sun = uniform_sun();
        let aim = (90.0, 30.0, 2.0);
        for mode in THERMAL_MODES {
            open.sky = air.clone();
            let (with, empty) = (open.photograph(Some(&sun), mode, aim), open.photograph(None, mode, aim));
            assert!(with.depth.iter().all(|d| d.is_infinite()) && changed(&with, &empty).len() > 1000, "{mode:?}: the Sun in a picture of nothing but sky");
            open.sky = air.without_air();
            let seen = changed(&open.photograph(Some(&sun), mode, aim), &with);
            assert!(seen.is_empty(), "{mode:?}: without the air {} pixels of the picture of the Sun are other", seen.len());
        }
    }

    #[test]
    fn with_two_exposures_the_thermal_sky_without_the_air_has_a_display_of_its_own_beside_the_ground_which_keeps_its_own() {
        if !crate::jxl::tools_available() {
            eprintln!("SKIP: cjxl/djxl missing");
            return;
        }
        // AllWISE W3 in cold and warm squares in the sky over the northern horizon, and warmer than any of them in the sky
        // behind the ground (the tiles 1 and 2 of the map), which no pixel sees
        let data = crate::ctx::fixtures::scratch("thermal_sky_two");
        let (tile, hidden) = (w3_tile(&data, "squares", squares), w3_tile(&data, "hidden", |_, _| 255));
        let milky = w3_maps(&data, |n| if n == 1 || n == 2 { hidden.clone() } else { tile.clone() });
        let (cold, warm) = (w3_kelvin(64), w3_kelvin(192));
        let mut world = Lookout::new(|_, _| 0.0);
        let (air, ground_display) = (world.sky.clone(), (world.thermal.t_lo, world.thermal.t_hi));
        // 5 degrees up, 50 degrees wide: the sky over the ground
        let view = (5.0, 50.0);
        let kelvin = kelvin_of_the_maps(&world, &milky, view);
        for mode in THERMAL_MODES {
            let triple = mode == CamMode::ThermalTriple;
            world.sky = air.clone();
            assert!(changed(&sky_shot(&world, &milky, mode, view, true), &sky_shot(&world, &milky, mode, view, false)).is_empty(), "{mode:?}: with the air two exposures change the picture");
            world.sky = air.without_air();
            let (one, two) = (sky_shot(&world, &milky, mode, view, false), sky_shot(&world, &milky, mode, view, true));
            assert_eq!(one.depth, two.depth, "{mode:?}: the same view");
            let (mut sky, mut ground) = (0, 0);
            for (k, &t) in kelvin.iter().enumerate() {
                let (i, j) = (k % one.w, k / one.w);
                let (a, b) = (&one.rgb[3 * k..3 * k + 3], &two.rgb[3 * k..3 * k + 3]);
                if one.depth[k].is_infinite() {
                    sky += 1;
                    assert!(t < warm + 0.01, "{mode:?}: the pixel {i} {j} of the sky looks at the squares");
                    // one exposure: the display of the ground, with the sky at its cold end
                    assert_eq!(a, thermal_pixel(triple, t, ground_display, i, j), "{mode:?}: the sky in one exposure at {i} {j}");
                    // two: the sky over its own temperatures, from the cold squares to the warm ones
                    let want = thermal_pixel(triple, t, (cold, warm), i, j);
                    assert!((0..3).all(|c| (b[c] as i32 - want[c] as i32).abs() <= 1), "{mode:?}: the sky in two exposures at {i} {j}: {b:?} for {t} K, not {want:?}");
                } else if (j.saturating_sub(3)..j).all(|r| one.depth[r * one.w + i].is_finite()) {
                    ground += 1;
                    assert_eq!(a, b, "{mode:?}: the ground at {i} {j}");
                }
            }
            assert!(sky > 3000 && ground > 3000, "{mode:?}: {sky} pixels of sky and {ground} of ground");
            // a picture of nothing but ground has no sky to display: it is the one of one exposure
            let down = (-30.0, 50.0);
            assert!(changed(&sky_shot(&world, &milky, mode, down, true), &sky_shot(&world, &milky, mode, down, false)).is_empty(), "{mode:?}: two exposures change a picture of nothing but ground");
        }
        drop(milky);
        std::fs::remove_dir_all(data).ok();
    }

    #[test]
    fn with_two_exposures_a_body_in_the_sky_without_the_air_is_shown_in_the_display_of_that_sky_and_in_its_own_when_the_camera_is_pointed_at_it() {
        use crate::bodies::{Body, Map, Meta};
        // the Earth of the fixture stands just over the north-eastern horizon: a body of 255 K, 0.0033 degrees in radius, over
        // the ground
        let mut world = Lookout::new(|_, _| 0.0);
        (world.thermal.t_lo, world.thermal.t_hi) = (200.0, 300.0);
        let air = world.sky.clone();
        let earth = air.globes.iter().find(|g| g.body == Body::Earth).expect("the Earth of the fixture").clone();
        let meta = Meta { file: String::new(), rmax: 2.0, kmin: 0.0, kmax: 1.0, mean: [1.0; 3], k: None, real: true };
        let lib = Library::from_maps(vec![(Body::Earth, Band::Vis, meta, Map::new(2, 1, 1, vec![188, 188], true, 2.0, 0.0))]);
        let shoot = |world: &Lookout, mode: CamMode, fov: f64, two_exposures: bool| {
            let scene = Scene { terrain: &world.terrain, sky: &world.sky, stars: None, milky: None, objects: &[], env: &world.env, thermal: &world.thermal, cloud_shift: (0.0, 0.0), crafts: vec![], bodies: Some(&lib) };
            let cam = Camera { x: 0.0, y: 0.0, z: world.terrain.height(0.0, 0.0) as f64 + 2.0, yaw: earth.dir.x.atan2(earth.dir.y), pitch: -0.02 * DEG, fov: fov * DEG };
            let img = render(&scene, &cam, &Settings { w: 640, h: 336, mode, gain: 1.0, frame: 1, speckle: 0.0, max_range: 80_000.0, two_exposures });
            // the pixels well inside the disc of the Earth, and those of solid ground
            let proj = Projector::new(cam.yaw, cam.pitch, cam.fov, 640, 336);
            let on_earth: Vec<usize> = (0..640 * 336).filter(|&k| proj.dir((k % 640) as f64 + 0.5, (k / 640) as f64 + 0.5).dot(earth.dir) > (0.8 * earth.angular_radius()).cos()).collect();
            let on_ground: Vec<usize> = (0..640 * 336).filter(|&k| (k / 640 >= 3) && (0..4).all(|r| img.depth[k - r * 640].is_finite())).collect();
            assert!(on_earth.iter().all(|&k| img.depth[k].is_infinite()) && on_ground.len() > 10_000, "the Earth over the ground: {} pixels of ground", on_ground.len());
            (img, on_earth, on_ground)
        };
        let px = |img: &Image, k: usize| [img.rgb[3 * k], img.rgb[3 * k + 1], img.rgb[3 * k + 2]];
        for mode in THERMAL_MODES {
            // (the field of view, the pixels of the disc at the least): a disc of 6 pixels counts half as the body the camera
            // is pointed at, one of 10 in full
            for (fov, disc, pointed_at) in [(0.35, 50, false), (0.2, 150, true)] {
                world.sky = air.clone();
                assert!(changed(&shoot(&world, mode, fov, true).0, &shoot(&world, mode, fov, false).0).is_empty(), "{mode:?}, {fov} degrees: with the air two exposures change the picture");
                world.sky = air.without_air();
                let ((one, on_earth, on_ground), (two, ..)) = (shoot(&world, mode, fov, false), shoot(&world, mode, fov, true));
                assert!(on_earth.len() > disc, "{mode:?}, {fov} degrees: {} pixels of the Earth", on_earth.len());
                assert!(on_ground.iter().all(|&k| px(&one, k) == px(&two, k)), "{mode:?}, {fov} degrees: the ground keeps its display");
                // in one exposure the Earth is inside the display (of the ground, moved towards its own as it is pointed at)
                assert!(on_earth.iter().all(|&k| px(&one, k).iter().any(|&v| v < 200)), "{mode:?}, {fov} degrees: the Earth in one exposure");
                if pointed_at {
                    // the display of the sky is that of the body the camera is pointed at: the Earth as in one exposure
                    assert!(on_earth.iter().all(|&k| (0..3).all(|c| (px(&one, k)[c] as i32 - px(&two, k)[c] as i32).abs() <= 1)), "{mode:?}: the Earth that the camera is pointed at keeps its display");
                } else {
                    // the display of the sky is still more that of the cold sky: the Earth is beyond its warm end
                    assert!(on_earth.iter().all(|&k| px(&two, k).iter().all(|&v| v >= 240)), "{mode:?}: the Earth in the display of the sky");
                }
            }
        }
    }
}
