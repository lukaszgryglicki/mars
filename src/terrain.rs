//! Terrain: a clipmap of 13 toroidal height/attribute grids (cell 0.125 m .. 512 m) around the rover, filled from the
//! real rasters (DEM, Viking colour, THEMIS, CTX) and extended below their resolution by seeded procedural detail
//! (fractal relief, dunes and ripples, craters, boulders). The terrain is a pure function of position and `Chaos`.
//! The three coarsest grids hold the distant ground as far as the camera draws it (`FAR_LEVEL`).
//! Procedural detail is keyed on the metres of the `World` frame, which stays fixed for a game; the map windows
//! (`Region`) are re-centred on the rover as it drives, without changing the ground. The brightness below the finest
//! imagery of a place is keyed on the body itself, so that every ground model and every camera shows it alike.

use crate::chaos::Chaos;
use crate::ctx::{CtxStore, Sampler, TileId, TileSet};
use crate::region::Region;
use crate::util::*;
use rayon::prelude::*;
use std::sync::mpsc::{channel, Receiver, TryRecvError};
use std::sync::{Arc, Mutex};

/// The cells along a side of the window of a level of the ground around the rover.
pub const N: usize = 512;
/// The levels from this one on (cells of 128, 256 and 512 m) hold the distant ground: their windows have `FAR_N` cells
/// along a side, so that the elevation model reaches the picture at about the size of its own pixels (200 m) for as far
/// as its cells of 128 and 256 m go, and the ground is drawn as far as the windows of the rasters reach.
pub const FAR_LEVEL: usize = 10;
pub const FAR_N: usize = 2048;
pub const LEVELS: usize = 13;
pub const CELL0: f64 = 0.125;
/// A level is re-centred when the camera is this many cells away from the middle of its window.
const RECENTRE_CELLS: i64 = 48;
/// Cells (from the camera) up to which a level of the ground around the rover is used for rendering.
pub const USE_CELLS: f64 = 160.0;
/// How far from the camera (m) each level of the distant ground is used for rendering: inside its window wherever the
/// camera is in it before it is re-centred, and the last inside the coarse windows of the rasters (`region::FAR_HALF_M`)
/// wherever the rover is in them.
const FAR_REACH_M: [f64; LEVELS - FAR_LEVEL] = [100_000.0, 230_000.0, 380_000.0];

/// The cells along a side of the window of the level `k`.
pub const fn level_n(k: usize) -> usize {
    if k >= FAR_LEVEL {
        FAR_N
    } else {
        N
    }
}

pub const MAT_REGOLITH: u8 = 0;
pub const MAT_SAND: u8 = 1;
pub const MAT_ROCK: u8 = 2;
pub const MAT_ICE: u8 = 3;

/// A ground model read around a place far from the rover shares the frame of the rover's ground (`World`, which the
/// made-up detail is keyed on) within this distance of that frame's origin, where the frame is true to a few per cent.
const PATCH_FRAME_M: f64 = 1_500_000.0;

/// The frame of the made-up detail of a ground model read around (`lon`, `lat`) in a game whose ground has the frame
/// `rover`: that frame within `PATCH_FRAME_M` of its origin, so that every ground model of the game makes up the same
/// detail at a place, wherever its windows are centred and however often they are read again; farther away the frame of
/// the nearest point of a fixed lattice over the planet (30 degrees apart, 60 in the high latitudes, and the poles).
pub(crate) fn patch_frame(rover: Option<&World>, lon: f64, lat: f64) -> World {
    if let Some(r) = rover.filter(|r| (r.lat0 - lat).abs() * M_PER_DEG <= PATCH_FRAME_M) {
        let dl = wrap180(lon - r.lon0).abs();
        let upper = dl + (r.lat0 - lat).abs();
        // The equatorial arc is at most the distance between the sites plus both trips to the equator.
        let lower = dl - r.lat0.abs() - lat.abs();
        if upper * M_PER_DEG < PATCH_FRAME_M - 1.0 || (lower * M_PER_DEG <= PATCH_FRAME_M + 1.0 && dist_bearing(r.lon0, r.lat0, lon, lat).0 <= PATCH_FRAME_M) {
            return *r;
        }
    }
    let node_lat = (lat / 30.0).round() * 30.0;
    let step = if node_lat.abs() > 75.0 {
        360.0
    } else if node_lat.abs() > 45.0 {
        60.0
    } else {
        30.0
    };
    World::new((lon / step).round() * step, node_lat)
}

/// Azimuthal equidistant map around the world origin: x east, y north, metres.
#[derive(Clone, Copy, Debug)]
pub struct World {
    pub lon0: f64,
    pub lat0: f64,
    sin0: f64,
    cos0: f64,
}

impl World {
    pub fn new(lon0: f64, lat0: f64) -> World {
        let lat0 = lat0.clamp(-90.0, 90.0);
        let (sin0, cos0) = (lat0 * DEG).sin_cos();
        World { lon0: wrap180(lon0), lat0, sin0, cos0 }
    }

    pub fn to_lonlat(&self, x: f64, y: f64) -> (f64, f64) {
        let rho = x.hypot(y);
        if rho < 1e-9 {
            return (self.lon0, self.lat0);
        }
        let (sc, cc) = (rho / R_MARS).sin_cos();
        let east = x * sc;
        let meridian = rho * self.cos0 * cc - y * self.sin0 * sc;
        let sin = cc * self.sin0 + y * sc * self.cos0 / rho;
        let lat = if sin.abs() < 0.99 { sin.asin() } else { (rho * sin).atan2((east * east + meridian * meridian).sqrt()) };
        (wrap180(self.lon0 + east.atan2(meridian) / DEG), lat / DEG)
    }

    pub fn to_xy(&self, lon: f64, lat: f64) -> (f64, f64) {
        let (x, y, _) = self.project(lon, lat, false);
        (x, y)
    }

    pub(crate) fn projected_basis(&self, lon: f64, lat: f64) -> (f64, f64, (f64, f64)) {
        self.project(lon, lat, true)
    }

    #[inline]
    fn project(&self, lon: f64, lat: f64, basis: bool) -> (f64, f64, (f64, f64)) {
        let (p, dl) = (lat * DEG, wrap180(lon - self.lon0) * DEG);
        let (sp, cp) = p.sin_cos();
        let hav = ((p - self.lat0 * DEG) / 2.0).sin().powi(2) + self.cos0 * cp * (dl / 2.0).sin().powi(2);
        let c = 2.0 * hav.sqrt().min(1.0).asin();
        let k = if c < 1e-9 { 1.0 } else { c / c.sin() };
        let (sl, cl) = dl.sin_cos();
        let (x, y) = (R_MARS * k * cp * sl, R_MARS * k * (self.cos0 * sp - self.sin0 * cp * cl));
        if !basis { return (x, y, (0.0, 1.0)); }
        let r2 = x * x + y * y;
        if r2 < 1e-12 || cp.abs() < 1e-7 || c > std::f64::consts::PI - 1e-3 {
            return (x, y, self.convergence(x, y).sin_cos());
        }
        // Derivative of the inverse azimuthal projection along grid north, resolved in local east and north.
        let sinc = 1.0 / k;
        let delta = (1.0 - 2.0 * hav - sinc) / r2;
        let (dx, dy, du) = (x * y * delta, sinc + y * y * delta, -y * sinc / R_MARS);
        let m = self.sin0 * dy - self.cos0 * du;
        let east = dx * cl + m * sl;
        let north = sp * (m * cl - dx * sl) + cp * (self.cos0 * dy + self.sin0 * du);
        let len = (east * east + north * north).sqrt();
        (x, y, (east / len, north / len))
    }

    /// The true azimuth (radians clockwise from north) of the grid's north, +y, at (x, y): the convergence of the
    /// meridians. A direction of the grid plus it is the true direction there. It is zero at the origin and stays
    /// small in the tropics; round a pole every direction of the grid is another direction on the planet.
    pub fn convergence(&self, x: f64, y: f64) -> f64 {
        const H: f64 = 25.0;
        let unit = |(lon, lat): (f64, f64)| {
            let ((sl, cl), (sp, cp)) = ((lon * DEG).sin_cos(), (lat * DEG).sin_cos());
            [cp * cl, cp * sl, sp]
        };
        let (a, b) = (unit(self.to_lonlat(x, y - H)), unit(self.to_lonlat(x, y + H)));
        let (lon, lat) = self.to_lonlat(x, y);
        let ((sl, cl), (sp, cp)) = ((lon * DEG).sin_cos(), (lat * DEG).sin_cos());
        let d = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
        let east = -sl * d[0] + cl * d[1];
        let north = -sp * cl * d[0] - sp * sl * d[1] + cp * d[2];
        east.atan2(north)
    }
}

/// One terrain sample. Albedo is stored as sqrt(linear reflectance) per channel.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Cell {
    pub h: f32,
    pub rgb: [u8; 3],
    /// Thermal inertia / 4 (SI units).
    pub ti: u8,
    /// Radar roughness.
    pub rough: u8,
    pub mat: u8,
    /// Fraction of boulders (0..255).
    pub rock: u8,
    /// Dust cover (0..255).
    pub dust: u8,
}

pub fn enc_albedo(a: f32) -> u8 {
    (a.clamp(0.0, 1.0).sqrt() * 255.0 + 0.5) as u8
}
pub fn dec_albedo(v: u8) -> f32 {
    let f = v as f32 / 255.0;
    f * f
}

fn sstep(e0: f64, e1: f64, x: f64) -> f64 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// How much warmer than its surroundings the night-time infrared mosaic shows a place (in units of 22 DN, at most 1.5
/// either way); neutral where the mosaic has no data, in the window or around it.
fn thermal_anomaly(near: f32, far: f32) -> f64 {
    let a = (near - far) / 22.0;
    if a.is_nan() {
        0.0
    } else {
        a.clamp(-1.5, 1.5) as f64
    }
}

const ROCK_CLASSES: usize = 7;
const MAX_ROCK_CELL_M: f64 = 0.125 * (1 << (ROCK_CLASSES - 1)) as f64;
const RIPPLE_M: f64 = 3.4;
const CRATER_CLASSES: usize = 8;
const OCTAVES: usize = 12;
static ROTATIONS: std::sync::LazyLock<[(f64, f64); OCTAVES]> = std::sync::LazyLock::new(|| std::array::from_fn(|o| (0.7 * o as f64 + 0.3).sin_cos()));

/// The octaves (wavelength m, amplitude) of procedural brightness below the finest imagery of a place
/// (`Generator::fine_albedo`).
const FINE_ALBEDO: [(f64, f32); 4] = [(24.0, 0.07), (12.0, 0.07), (6.0, 0.07), (3.0, 0.07)];
/// The pixels (m) of the colour that stands in where no 5 m imagery is (the Viking mosaic of the windows).
const BASE_IMAGE_M: f64 = 200.0;

/// How much of an octave of wavelength `lam` a ground of cells (or pixels) `res_m` wide shows: all of it from two cells a wave.
fn resolved(lam: f64, res_m: f64) -> f32 {
    sstep(1.0, 2.0, lam / res_m) as f32
}

/// How much of an octave of wavelength `lam` lies below imagery of pixels `native_m` wide: all of it from one pixel a wave down,
/// none from two pixels a wave up.
fn below_data(lam: f64, native_m: f64) -> f32 {
    sstep(2.0 * native_m, native_m, lam) as f32
}

/// `vnoise` and its derivatives along x and y.
fn vnoise_grad(x: f64, y: f64, seed: u32) -> (f32, f32, f32) {
    let (xi, yi) = (x.floor(), y.floor());
    let (fx, fy) = ((x - xi) as f32, (y - yi) as f32);
    let ux = fx * fx * fx * (fx * (fx * 6.0 - 15.0) + 10.0);
    let uy = fy * fy * fy * (fy * (fy * 6.0 - 15.0) + 10.0);
    let dux = 30.0 * fx * fx * (fx - 1.0) * (fx - 1.0);
    let duy = 30.0 * fy * fy * (fy - 1.0) * (fy - 1.0);
    let [a, b, c, d] = noise_corners(xi, yi, seed);
    let (lo, hi) = (lerp(a, b, ux), lerp(c, d, ux));
    (lerp(lo, hi, uy), dux * lerp(b - a, d - c, uy), duy * (hi - lo))
}

/// The unit vector of a place of the body (lon, lat in degrees), for `body_noise`.
fn body_point(lon: f64, lat: f64) -> [f64; 3] {
    let (so, co) = (lon * DEG).sin_cos();
    let (sa, ca) = (lat * DEG).sin_cos();
    [ca * co, ca * so, sa]
}

/// Value noise in [0, 1] at a place of the body (`body_point`), in waves of `lam` metres: the same wherever it is computed
/// from.
fn body_noise(p: [f64; 3], lam: f64, seed: u32) -> f32 {
    let k = R_MARS / lam;
    let (x, y, z) = (k * p[0], k * p[1], k * p[2]);
    let zi = z.floor();
    let fz = (z - zi) as f32;
    let uz = fz * fz * fz * (fz * (fz * 6.0 - 15.0) + 10.0);
    let layer = |iz: i64| vnoise(x, y, seed ^ hash_u32(iz as u32 ^ ((iz >> 32) as u32).wrapping_mul(0x9E37_79B1)));
    lerp(layer(zi as i64), layer(zi as i64 + 1), uz)
}

/// What a pixel finer than the cells of the ground adds to them (`Generator::detail`): a factor of the brightness, and the
/// slope (rise over run, along x and y of the `World` frame) of the relief between the two sizes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SubCell {
    pub shade: f32,
    pub gx: f64,
    pub gy: f64,
}

/// Procedural terrain function: map data in, detailed cells out.
pub struct Generator {
    pub world: World,
    pub region: Region,
    pub ctx: Arc<CtxStore>,
    /// The 5 m imagery tiles this ground is made from: the ones that were there when it was built (see `TileSet`).
    pub tiles: Arc<TileSet>,
    pub chaos: Chaos,
    seed_fbm: u32,
    seed_misc: u32,
    seed_rock: [u32; ROCK_CLASSES],
    seed_crater: [u32; CRATER_CLASSES],
    amp: [f32; OCTAVES],
}

impl Generator {
    pub fn new(world: World, region: Region, ctx: Arc<CtxStore>, chaos: Chaos) -> Generator {
        let tiles = ctx.view();
        Generator::with_tiles(world, region, ctx, tiles, chaos)
    }

    /// A generator made from the given tiles of the imagery store.
    pub fn with_tiles(world: World, region: Region, ctx: Arc<CtxStore>, tiles: Arc<TileSet>, chaos: Chaos) -> Generator {
        let mut amp = [0.0f32; OCTAVES];
        for (o, a) in amp.iter_mut().enumerate() {
            *a = 1.1 * ((400.0 / 2f64.powi(o as i32) / 100.0) as f32).powf(0.9);
        }
        let mut seed_rock = [0u32; ROCK_CLASSES];
        for (c, s) in seed_rock.iter_mut().enumerate() {
            *s = chaos.feature_seed(c as i64, 0x5100 + c as u32);
        }
        let mut seed_crater = [0u32; CRATER_CLASSES];
        for (c, s) in seed_crater.iter_mut().enumerate() {
            *s = chaos.feature_seed(c as i64, 0x5200 + c as u32);
        }
        Generator {
            world,
            region,
            ctx,
            tiles,
            chaos,
            seed_fbm: chaos.feature_seed(0, 0x5300),
            seed_misc: chaos.feature_seed(1, 0x5301),
            seed_rock,
            seed_crater,
            amp,
        }
    }

    /// A sampler of the imagery this ground is made from, for one thread.
    pub fn sampler(&self) -> Sampler<'_> {
        self.ctx.sampler_in(&self.tiles)
    }

    /// The same for an object that outlives the borrow (the ground the rover drives on).
    pub fn sampler_shared(&self) -> Sampler<'static> {
        self.ctx.sampler_shared_in(&self.tiles)
    }

    /// Fractal relief between 400 m and the cell size.
    fn fractal(&self, x: f64, y: f64, cell: f64, rf: f32) -> f32 {
        let mut h = 0.0f32;
        let mut lam = 400.0f64;
        for (o, &(s, c)) in ROTATIONS.iter().enumerate() {
            if lam < 2.2 * cell {
                break;
            }
            let (u, v) = (x * c - y * s, x * s + y * c);
            let n = vnoise(u / lam, v / lam, self.seed_fbm.wrapping_add(o as u32 * 7919)) - 0.5;
            h += 2.0 * self.amp[o] * rf * n;
            lam *= 0.5;
        }
        h
    }

    /// The slope (along x, y) of the octaves of `fractal` that a ground of cells `cell` leaves out and a pixel `px` wide
    /// shows, faded out where a pixel cannot resolve them.
    fn fractal_slope(&self, x: f64, y: f64, cell: f64, px: f64, rf: f32) -> (f64, f64) {
        let (mut gx, mut gy) = (0.0f64, 0.0f64);
        let mut lam = 400.0f64;
        for (o, &(s, c)) in ROTATIONS.iter().enumerate() {
            if lam < 2.2 * cell {
                let k = sstep(2.2 * px, 4.4 * px, lam);
                if k <= 0.0 {
                    break;
                }
                let (u, v) = (x * c - y * s, x * s + y * c);
                let seed = self.seed_fbm.wrapping_add(o as u32 * 7919);
                let (_, du, dv) = vnoise_grad(u / lam, v / lam, seed);
                let (du, dv) = (du as f64 / lam, dv as f64 / lam);
                let amp = 2.0 * (self.amp[o] * rf) as f64 * k;
                gx += amp * (du * c + dv * s);
                gy += amp * (dv * c - du * s);
            }
            lam *= 0.5;
        }
        (gx, gy)
    }

    fn dune_mask(&self, x: f64, y: f64) -> f32 {
        sstep(0.45, 0.65, self.chaos.noise(x / 7_000.0, y / 7_000.0, 0x5402) as f64) as f32
    }

    /// Wind-formed ripples and dunes where the ground is sandy.
    fn aeolian(&self, x: f64, y: f64, cell: f64, sandy: f32) -> f32 {
        if sandy < 0.03 {
            return 0.0;
        }
        let wind = self.chaos.phase_noise(x / 60_000.0, y / 60_000.0, 0x5400) * std::f64::consts::TAU;
        let (s, c) = wind.sin_cos();
        let along = x * s + y * c;
        let mut h = 0.0f32;
        let lam_d = 45.0 + 70.0 * self.chaos.phase_noise(x / 25_000.0, y / 25_000.0, 0x5401);
        if cell < lam_d / 2.5 {
            let mask = self.dune_mask(x, y) * sandy * sandy;
            if mask > 0.01 {
                let warp = 0.45 * (vnoise(x / (2.0 * lam_d), y / (2.0 * lam_d), self.seed_misc) as f64 - 0.5);
                let u = along / lam_d + warp;
                let saw = (u - u.floor()) as f32;
                // gentle windward slope, steep slip face
                let prof = if saw < 0.75 { saw / 0.75 } else { (1.0 - saw) / 0.25 };
                h += mask * 0.05 * lam_d as f32 * (prof - 0.5);
            }
        }
        let lam_r = RIPPLE_M;
        if cell < lam_r / 2.3 {
            let warp = 0.35 * (vnoise(x / 8.0, y / 8.0, self.seed_misc ^ 77) as f64 - 0.5);
            let u = along / lam_r + warp;
            h += sandy * 0.07 * ((std::f64::consts::TAU * u).sin() as f32 * 0.8 + (2.0 * std::f64::consts::TAU * u + 1.3).sin() as f32 * 0.2);
        }
        h
    }

    /// Small impact craters from 6 m to 1.5 km: (height change, boulder boost).
    fn craters(&self, x: f64, y: f64, cell: f64, density: f64) -> (f32, f32) {
        let (mut dh, mut boost) = (0.0f32, 1.0f32);
        // Each grid doubles its spacing, so signed shifts give the same floor on either side of zero.
        let (col, row) = ((x / 24.0).floor() as i64, (y / 24.0).floor() as i64);
        if 3.0 * cell > 6.0 * (1 << (CRATER_CLASSES - 1)) as f64 { return (dh, boost); }
        let p = 12.0 * 3e-4 * density;
        let draws: [f32; CRATER_CLASSES] = std::array::from_fn(|c| hash2f(col >> c, row >> c, self.seed_crater[c]));
        for (c, &seed) in self.seed_crater.iter().enumerate() {
            let dc = 6.0 * (1u32 << c) as f64;
            if dc < 3.0 * cell {
                continue;
            }
            let s = 4.0 * dc;
            let (ix, iy) = (col >> c, row >> c);
            if draws[c] as f64 >= p {
                continue;
            }
            let u = |n: i64| hash2f(ix, iy, seed ^ (0x9E37 * n as u32 + 1)) as f64;
            let d = dc * (1.0 + u(1));
            let r_max = 0.5 * d * 1.4;
            let cx = (ix as f64 + 0.5 + (u(2) - 0.5) * (1.0 - 2.0 * r_max / s)) * s;
            let cy = (iy as f64 + 0.5 + (u(3) - 0.5) * (1.0 - 2.0 * r_max / s)) * s;
            let r = ((x - cx).powi(2) + (y - cy).powi(2)).sqrt() / (0.5 * d);
            if r > 1.4 {
                continue;
            }
            let fresh = 0.25 + 0.75 * u(4) * u(4);
            let depth = 0.19 * d * fresh;
            let rim = 0.045 * d * fresh;
            let bowl = if r < 1.0 { -depth * (1.0 - r * r) } else { 0.0 };
            let ridge = rim * (-((r - 1.0) / 0.22).powi(2)).exp();
            dh += ((bowl + ridge) * sstep(1.4, 1.05, r)) as f32;
            if r < 1.35 {
                boost += (2.5 * fresh * (1.0 - 0.5 * r.min(1.0))) as f32;
            }
        }
        (dh, boost)
    }

    /// Boulders from 0.25 m: (height above ground, rock tone 0..1 or -1 for none).
    fn rocks(&self, x: f64, y: f64, cell: f64, k: f32) -> (f32, f32) {
        // the landing site is chosen clear of big boulders
        static LARGE: std::sync::LazyLock<[f64; ROCK_CLASSES - 4]> = std::sync::LazyLock::new(|| std::array::from_fn(|i| (1.0 / (1 << i) as f64).powf(1.6)));
        if cell > MAX_ROCK_CELL_M { return (0.0, -1.0); }
        let (col, row) = ((x / 1.1).floor() as i64, (y / 1.1).floor() as i64);
        let r0 = if x.abs() < 60.0 && y.abs() < 60.0 { x.hypot(y) } else { f64::INFINITY };
        let q = 1.79 + 0.152 / k as f64;
        let big = k as f64 / 0.1;
        let (mut best_h, mut tone) = (0.0f32, -1.0f32);
        for (c, &seed) in self.seed_rock.iter().enumerate() {
            let ds = 0.25 * (1u32 << c) as f64;
            if ds < 2.0 * cell || (ds > 0.9 && r0 < 12.0 + 3.0 * ds) {
                continue;
            }
            let s = 2.2 * 2.0 * ds;
            let (ix, iy) = (col >> c, row >> c);
            let draw = hash2f(ix, iy, seed) as f64;
            let frac = if c < 4 {
                // Upper bounds for exp(-1.79 ds) and 4.4² / (π/4 × 2.25).
                if draw >= k as f64 * 11.0 * [0.65, 0.42, 0.17, 0.03][c] { continue; }
                k as f64 * ((-q * ds).exp() - (-q * 2.0 * ds).exp())
            } else {
                0.0004 * big * LARGE[c - 4]
            };
            let p = frac * (s * s) / (std::f64::consts::FRAC_PI_4 * 2.25 * ds * ds);
            if draw >= p {
                continue;
            }
            let u = |n: i64| hash2f(ix, iy, seed ^ (0x7F4A * n as u32 + 3)) as f64;
            let d = ds * (1.0 + u(1));
            let cx = (ix as f64 + 0.5 + (u(2) - 0.5) * (1.0 - d / s)) * s;
            let cy = (iy as f64 + 0.5 + (u(3) - 0.5) * (1.0 - d / s)) * s;
            let r = ((x - cx).powi(2) + (y - cy).powi(2)).sqrt() / (0.5 * d);
            if r >= 1.0 {
                continue;
            }
            let height = d * (0.22 + 0.3 * u(4));
            let h = height * (1.0 - r * r).powf(0.55);
            if h as f32 > best_h {
                best_h = h as f32;
                tone = u(5) as f32;
            }
        }
        (best_h, tone)
    }

    /// How much rougher and rockier the extreme mode (`Chaos::extreme`) makes the ground at a place: 0 in a normal game, at
    /// level 2 up to 1 in patches of a few hundred metres (up to 2.2 times the relief and three times the boulders).
    fn wildness(&self, x: f64, y: f64) -> f32 {
        let w = self.chaos.extreme();
        if w > 0.0 {
            w * self.chaos.noise(x / 400.0, y / 400.0, 0x5503)
        } else {
            0.0
        }
    }

    /// How strong the procedural detail below the finest data of a place is at the randomness level of the game: 1 up to
    /// the default level, growing to 2 towards level 2 and 4 in the extreme mode (`Chaos::extreme`).
    pub fn detail_gain(&self) -> f32 {
        self.chaos.boost() * (1.0 + self.chaos.extreme())
    }

    /// How much the relief of `fractal` is made larger at a place of the given slope (of the elevation model).
    fn relief_factor(&self, x: f64, y: f64, slope: f64, wild: f32) -> f32 {
        (0.55 + 1.7 * sstep(0.02, 0.22, slope)) as f32 * (0.75 + 0.5 * self.chaos.noise(x / 3000.0, y / 3000.0, 0x5502)) * (1.0 + 1.2 * wild)
    }

    /// The brightness of the 5 m imagery over `footprint` m against that over 90 m at a place, as the ground takes it, and how
    /// much the imagery counts there: 0 without it (the procedural patchiness stands in), less than 1 for a tile that arrived
    /// while the game ran (see `TileSet`).
    fn imagery(&self, x: f64, y: f64, lon: f64, lat: f64, footprint: f64, sm: &mut Sampler) -> (f32, f32) {
        let patch = || 1.0 + 0.5 * (self.chaos.noise(x / 55.0, y / 55.0, 0x5500) - 0.5);
        match (sm.sample(lon, lat, footprint), sm.sample(lon, lat, 90.0)) {
            (Some(v), Some(ov)) => {
                let d = (v / ov.max(8.0)).clamp(0.45, 2.1);
                // imagery that arrived while the game ran fades in with the distance from where the rover was then
                let w = if self.tiles.fresh().is_empty() { 1.0 } else { TileId::containing(lon, lat).map_or(1.0, |t| self.tiles.weight(t, lon, lat)) };
                if w < 1.0 {
                    (lerp(patch(), d, w), w)
                } else {
                    (d, 1.0)
                }
            }
            _ => (patch(), 0.0),
        }
    }

    /// The two octaves (1.7 m and 0.45 m) of the grain of the brightness that the cells finer than 8 m have.
    fn grain(&self, x: f64, y: f64) -> (f32, f32) {
        (0.3 * (vnoise(x / 1.7, y / 1.7, self.seed_misc ^ 91) - 0.5), 0.2 * (vnoise(x / 0.45, y / 0.45, self.seed_misc ^ 92) - 0.5))
    }

    /// The procedural brightness of the octaves of `FINE_ALBEDO`, each with the weight `w(wavelength)`, as a factor: what lies
    /// below the finest imagery of a place, as much as a cell or a pixel shows of it.
    fn fine_albedo(&self, lon: f64, lat: f64, w: impl Fn(f64) -> f32) -> f32 {
        let mut s = 0.0f32;
        let p = body_point(lon, lat);
        for (o, &(lam, a)) in FINE_ALBEDO.iter().enumerate() {
            let k = w(lam);
            if k > 0.0 {
                s += a * k * (2.0 * body_noise(p, lam, self.seed_misc ^ (0x6100 + o as u32)) - 1.0);
            }
        }
        (self.detail_gain() * s).exp()
    }

    /// How much of an octave of wavelength `lam` lies below the imagery of a place where the 5 m imagery of pixels `native_m`
    /// counts `seen` (0 where only the colour mosaic is).
    fn below_imagery(lam: f64, native_m: f64, seen: f32) -> f32 {
        lerp(below_data(lam, BASE_IMAGE_M), below_data(lam, native_m), seen)
    }

    /// What a pixel `px_m` wide shows at (x, y) of a ground drawn from cells `cell_m` wide (`cell` there) beyond the cells: the
    /// 5 m imagery over the pixel against that over the cell, the procedural brightness below the finest imagery of the place
    /// (stronger the higher the randomness level, `detail_gain`), and the relief between the two sizes (`slope` that of the
    /// ground there) that the cells leave out. It only changes what the ground looks like, never the cells (the ground the
    /// rover drives on, its classes and its temperature); only the tiles of this ground count, as they count in it, so that
    /// imagery that arrived while the game ran is seen as the cells take it in (`TileSet`).
    pub fn detail(&self, x: f64, y: f64, cell_m: f64, px_m: f64, slope: f64, sm: &mut Sampler) -> SubCell {
        self.detail_in(&self.world, (x, y), cell_m, px_m, slope, sm)
    }

    pub(crate) fn detail_in(&self, frame: &World, (x, y): (f64, f64), cell_m: f64, px_m: f64, slope: f64, sm: &mut Sampler) -> SubCell {
        self.detail_at(|| frame.to_lonlat(x, y), (x, y), cell_m, px_m, slope, sm)
    }

    fn detail_at(&self, location: impl FnOnce() -> (f64, f64), (x, y): (f64, f64), cell_m: f64, px_m: f64, slope: f64, sm: &mut Sampler) -> SubCell {
        let mut out = SubCell { shade: 1.0, gx: 0.0, gy: 0.0 };
        if px_m.is_nan() || cell_m.is_nan() {
            return out;
        }
        let finer = px_m < cell_m;
        if !finer && px_m >= FINE_ALBEDO[0].0 {
            return out;
        }
        let (lon, lat) = location();
        let (mut seen, mut native) = (0.0f32, BASE_IMAGE_M);
        // (the imagery that `sm` reads: a model drawn from every tile that is here has the tiles that came after it was made)
        if let Some(t) = TileId::containing(lon, lat) {
            if let Some(m) = sm.tile_pixel_m(t) {
                seen = self.tiles.weight(t, lon, lat);
                native = m;
                // cells as fine as the pixels of the imagery hold all it has
                if finer && cell_m > m && seen > 0.0 {
                    // `imagery` over the pixel against that over the cell
                    if let (Some(v), Some(vc), Some(ov)) = (sm.sample(lon, lat, px_m.max(0.5)), sm.sample(lon, lat, cell_m), sm.sample(lon, lat, 90.0)) {
                        let d = |v: f32| (v / ov.max(8.0)).clamp(0.45, 2.1);
                        out.shade = if seen < 1.0 {
                            let patch = 1.0 + 0.5 * (self.chaos.noise(x / 55.0, y / 55.0, 0x5500) - 0.5);
                            lerp(patch, d(v), seen) / lerp(patch, d(vc), seen)
                        } else {
                            d(v) / d(vc)
                        };
                    }
                }
            }
        }
        out.shade *= self.fine_albedo(lon, lat, |lam| resolved(lam, px_m) * Generator::below_imagery(lam, native, seen));
        // the grain: the cells finer than 8 m hold it as the default level has it
        let gain = self.detail_gain();
        if cell_m >= 8.0 || gain != 1.0 {
            let (g1, g2) = self.grain(x, y);
            let (g1, g2) = (g1 * resolved(1.7, px_m), g2 * resolved(0.45, px_m));
            let want = (1.0 + gain * (g1 + g2)).max(0.2);
            out.shade *= if cell_m >= 8.0 { want } else { want / (1.0 + g1 + g2) };
        }
        if finer {
            (out.gx, out.gy) = self.fractal_slope(x, y, cell_m, px_m, self.relief_factor(x, y, slope, self.wildness(x, y)));
        }
        out
    }

    /// Everything about the ground at one place; `cell_m` is the size of the cell being filled.
    pub fn cell(&self, x: f64, y: f64, cell_m: f64, sm: &mut Sampler) -> Cell {
        self.cell_in(&self.world, x, y, cell_m, sm)
    }

    pub(crate) fn cell_in(&self, frame: &World, x: f64, y: f64, cell_m: f64, sm: &mut Sampler) -> Cell {
        self.point(frame, x, y).cell::<true>(cell_m, sm)
    }

    pub(crate) fn point(&self, frame: &World, x: f64, y: f64) -> GroundPoint<'_> {
        let (lon, lat) = frame.to_lonlat(x, y);
        let reg = &self.region;
        let (dem, slope, rgb, w_far) = self.base((lon, lat), true);
        // surface classes from brightness, slope and a little noise
        let terrain_noise = self.chaos.noise(x / 4000.0, y / 4000.0, 0x5501) as f64;
        // the night-time infrared mosaic (THEMIS) shows warm = high inertia: use its local anomaly against the regional mean
        let night_anomaly = match (&reg.night_near, &reg.night_far) {
            (Some(near), Some(far)) if w_far < 1.0 => thermal_anomaly(near.sample(0, lon, lat), far.sample(0, lon, lat)) * (1.0 - w_far as f64),
            _ => 0.0,
        };
        GroundPoint { gen: self, xy: (x, y), place: (lon, lat), dem, slope, rgb, terrain_noise, thermal: (0.6 * night_anomaly).exp() }
    }

    #[inline]
    fn base(&self, (lon, lat): (f64, f64), colour: bool) -> (f32, f32, [f32; 3], f32) {
        let reg = &self.region;
        // the fine windows serve the surroundings, the coarse ones the rest (the elevation model and the colour at their own
        // pixels there too, where their wide windows are); they are cross-faded where they meet (measured from the centre of
        // the windows, which need not be the origin of the frame)
        let dy = (lat - reg.lat) * M_PER_DEG;
        let dx = wrap180(lon - reg.lon) * M_PER_DEG;
        let (fade_from, fade_to) = reg.near_fade();
        let w_far = if dx.abs() + dy.abs() < fade_from {
            0.0
        } else {
            let east = dx * (0.5 * (lat + reg.lat) * DEG).cos();
            sstep(fade_from, fade_to, east.hypot(dy)) as f32
        };
        let fetch = |dem_l: &crate::region::Layer, rgb_l: Option<&crate::region::Layer>| {
            // base colour from the Viking mosaic
            let [mr, mg, mb] = rgb_l.filter(|_| colour).map_or([118.0, 92.0, 62.0], |l| l.rgb(lon, lat));
            let (dem, slope) = dem_l.height_slope(0, lon, lat);
            (dem, slope, mr, mg, mb)
        };
        let (dem, slope, mr, mg, mb) = if w_far <= 0.0 {
            fetch(&reg.dem_near, reg.rgb_near.as_ref())
        } else if w_far >= 1.0 {
            fetch(reg.dem_beyond(lon, lat), reg.rgb_beyond(lon, lat))
        } else {
            let (a, b) = (fetch(&reg.dem_near, reg.rgb_near.as_ref()), fetch(reg.dem_beyond(lon, lat), reg.rgb_beyond(lon, lat)));
            (lerp(a.0, b.0, w_far), lerp(a.1, b.1, w_far), lerp(a.2, b.2, w_far), lerp(a.3, b.3, w_far), lerp(a.4, b.4, w_far))
        };
        (dem, slope, [mr, mg, mb], w_far)
    }

    #[inline]
    fn shape<const HEIGHT: bool>(&self, x: f64, y: f64, cell_m: f64, dem: f32, slope: f32, sandy: f32) -> (f32, f32, f32) {
        if !HEIGHT && cell_m > MAX_ROCK_CELL_M { return (0.0, 0.0, 0.0); }
        let wild = self.wildness(x, y);
        let age = 1.0 + 3.0 * sstep(500.0, 3000.0, dem as f64) + 1.5 * sstep(0.04, 0.15, slope as f64);
        let (dh_crater, boulder_boost) = self.craters(x, y, cell_m, 6.0 * age);
        if !HEIGHT { return (0.0, boulder_boost, wild); }
        let rf = self.relief_factor(x, y, slope as f64, wild);
        let h = dem + self.fractal(x, y, cell_m, rf) + self.aeolian(x, y, cell_m, sandy) + dh_crater;
        (h, boulder_boost, wild)
    }

    #[inline]
    fn brightness(&self, (lon, lat): (f64, f64), (x, y): (f64, f64), cell_m: f64, [mr, mg, mb]: [f32; 3], sm: &mut Sampler) -> ([f32; 3], f32, f32) {
        let lin = |v: f32| (v / 255.0).clamp(0.0, 1.0).powi(2) * 1.12;
        // the Viking colour mosaic is too blue for natural colour: pull blue down to the dust spectrum
        let (mut ar, mut ag, mut ab) = (lin(mr), lin(mg), lin(mb) * 0.55);

        // brightness detail from CTX (5 m) where the tile is present, else procedural patchiness
        let footprint = cell_m.max(0.5);
        let (detail, _) = self.imagery(x, y, lon, lat, footprint, sm);
        let micro = if cell_m < 8.0 {
            let (g1, g2) = self.grain(x, y);
            1.0 + g1 + g2
        } else {
            1.0
        };
        let shade = detail * micro;
        ar *= shade;
        ag *= shade;
        ab *= shade;
        let lum = 0.3 * ar + 0.55 * ag + 0.15 * ab;
        ([ar, ag, ab], shade, lum)
    }

    fn sand(lum: f32, slope: f32) -> f32 {
        (sstep(0.17, 0.07, lum as f64) * (1.0 - sstep(0.05, 0.2, slope as f64))) as f32
    }

    pub(crate) fn height_in(&self, frame: &World, x: f64, y: f64, cell_m: f64, sm: &mut Sampler) -> f32 {
        // Above 0.5 m, every remaining rock class is at least 2 m and its probability increases with cover.
        if cell_m <= 0.5 || self.rocks(x, y, cell_m, 0.5).1 >= 0.0 {
            return self.cell_in(frame, x, y, cell_m, sm).h;
        }
        let place = frame.to_lonlat(x, y);
        let wind = cell_m < RIPPLE_M / 2.3 || (cell_m <= (45.0 + 70.0) / 2.5 && self.dune_mask(x, y) > 0.01);
        let (dem, slope, rgb, _) = self.base(place, wind);
        let sandy = if wind {
            let (_, _, lum) = self.brightness(place, (x, y), cell_m, rgb, sm);
            Self::sand(lum, slope)
        } else {
            0.0
        };
        self.shape::<true>(x, y, cell_m, dem, slope, sandy).0
    }
}

pub(crate) struct GroundPoint<'a> {
    gen: &'a Generator,
    xy: (f64, f64),
    place: (f64, f64),
    dem: f32,
    slope: f32,
    rgb: [f32; 3],
    terrain_noise: f64,
    thermal: f64,
}

impl GroundPoint<'_> {
    pub(crate) fn material(&self, cell_m: f64, sm: &mut Sampler) -> ([u8; 3], u8) {
        let c = self.cell::<false>(cell_m, sm);
        (c.rgb, c.ti)
    }

    pub(crate) fn shade(&self, cell_m: f64, sm: &mut Sampler) -> f32 {
        self.gen.detail_at(|| self.place, self.xy, cell_m, cell_m, 0.0, sm).shade
    }

    pub(crate) fn shaded_cell(&self, cell_m: f64, sm: &mut Sampler) -> (Cell, f32) {
        (self.cell::<true>(cell_m, sm), self.shade(cell_m, sm))
    }

    fn cell<const HEIGHT: bool>(&self, cell_m: f64, sm: &mut Sampler) -> Cell {
        let Self { gen, xy: (x, y), dem, slope, terrain_noise, thermal, .. } = *self;
        let ([mut ar, mut ag, mut ab], shade, lum) = gen.brightness(self.place, self.xy, cell_m, self.rgb, sm);
        let ti_si = ((420.0 - 1100.0 * (lum as f64 - 0.1) + 120.0 * (terrain_noise - 0.5)) * thermal).clamp(40.0, 700.0);
        let k = (0.035 + 0.2 * sstep(0.08, 0.35, slope as f64) + 0.12 * sstep(180.0, 480.0, ti_si) + 0.05 * (terrain_noise - 0.5)).clamp(0.01, 0.35) as f32;
        let sandy = Generator::sand(lum, slope);
        let ice = self.place.1.abs() > 68.0 && lum > 0.4;

        let (mut h, boulder_boost, wild) = gen.shape::<HEIGHT>(x, y, cell_m, dem, slope, sandy);
        let boulders = k * boulder_boost * (1.0 + 2.0 * wild);
        let (rock_h, rock_tone) = gen.rocks(x, y, cell_m, boulders.min(0.5));
        let mut rock_cover = 0.0f32;
        if rock_tone >= 0.0 {
            h += rock_h;
            rock_cover = 1.0;
            let dark = 0.55 + 0.9 * rock_tone;
            let base = 0.08 * dark;
            ar = base * 1.05;
            ag = base * 0.9;
            ab = base * 0.8;
        }
        if ice {
            let a = 0.55 + 0.25 * (shade - 1.0).clamp(-0.3, 0.3);
            ar = a;
            ag = a * 0.97;
            ab = a * 0.93;
        }
        let rock_u8 = ((boulders * 255.0).min(255.0)) as u8;
        let rough = (30.0 + 420.0 * k as f64 + 600.0 * slope as f64 + if rock_cover > 0.0 { 120.0 } else { 0.0 } - 60.0 * sandy as f64).clamp(0.0, 255.0) as u8;
        let mat = if ice {
            MAT_ICE
        } else if rock_cover > 0.0 || k > 0.22 {
            MAT_ROCK
        } else if sandy > 0.5 {
            MAT_SAND
        } else {
            MAT_REGOLITH
        };
        Cell {
            h,
            rgb: [enc_albedo(ar), enc_albedo(ag), enc_albedo(ab)],
            ti: (ti_si / 4.0 + if rock_cover > 0.0 { 40.0 } else { 0.0 }).min(255.0) as u8,
            rough,
            mat,
            rock: rock_u8,
            dust: (sstep(0.12, 0.34, lum as f64) * 255.0) as u8,
        }
    }
}

struct Grid {
    data: Vec<Cell>,
    _memory: crate::memcap::Hold,
}

impl Grid {
    fn new(n: usize) -> Grid {
        let memory = crate::memcap::reserve(crate::memcap::Work::Data, n * std::mem::size_of::<Cell>());
        Grid { data: vec![Cell::default(); n], _memory: memory }
    }
}

impl Clone for Grid {
    fn clone(&self) -> Self {
        let memory = crate::memcap::reserve(crate::memcap::Work::Data, self.data.len() * std::mem::size_of::<Cell>());
        Self { data: self.data.clone(), _memory: memory }
    }
}

#[derive(Clone)]
pub struct Cells(Arc<Grid>);

impl std::ops::Deref for Cells {
    type Target = [Cell];
    fn deref(&self) -> &[Cell] { &self.0.data }
}

impl std::ops::DerefMut for Cells {
    fn deref_mut(&mut self) -> &mut [Cell] { &mut Arc::make_mut(&mut self.0).data }
}

#[derive(Clone)]
pub struct Level {
    pub cell: f64,
    /// The cells along a side of the window (a power of two).
    pub n: usize,
    /// Absolute index of the south-west cell of the window.
    pub ix0: i64,
    pub iy0: i64,
    pub cells: Cells,
}

impl Level {
    fn empty(cell: f64, n: usize) -> Level {
        Level { cell, n, ix0: 0, iy0: 0, cells: Cells(Arc::new(Grid::new(n * n))) }
    }

    /// Where the cell (ix, iy) (absolute indices) is in `cells`: the window goes round.
    #[inline]
    pub fn idx(&self, ix: i64, iy: i64) -> usize {
        let mask = self.n as i64 - 1;
        ((iy & mask) as usize) * self.n + (ix & mask) as usize
    }

    /// True when (x, y) is safely inside the window (two cells of margin for interpolation).
    #[inline]
    pub fn covers(&self, x: f64, y: f64) -> bool {
        let u = x / self.cell - self.ix0 as f64;
        let v = y / self.cell - self.iy0 as f64;
        u > 2.0 && v > 2.0 && u < (self.n - 2) as f64 && v < (self.n - 2) as f64
    }

    #[inline(always)]
    fn heights(&self, x: f64, y: f64) -> ([f32; 4], f64, f64) {
        let (u, v) = (x / self.cell - 0.5, y / self.cell - 0.5);
        let (ix, iy) = (u.floor() as i64, v.floor() as i64);
        (self.heights_at(ix, iy), u - ix as f64, v - iy as f64)
    }

    #[inline(always)]
    fn heights_at(&self, ix: i64, iy: i64) -> [f32; 4] {
        let a = self.cells[self.idx(ix, iy)].h;
        let b = self.cells[self.idx(ix + 1, iy)].h;
        let c = self.cells[self.idx(ix, iy + 1)].h;
        let d = self.cells[self.idx(ix + 1, iy + 1)].h;
        [a, b, c, d]
    }

    #[inline(always)]
    pub(crate) fn height_step(&self, x: f64, y: f64, dx: f64, dy: f64) -> (f32, f64) {
        let post = |u: f64, index: f64, delta: f64| {
            if delta.abs() < 1e-12 { return f64::INFINITY; }
            let (ahead, pos) = if delta > 0.0 { (index + 1.0, u) } else { (-index, -u) };
            let next = if pos + 1e-8 >= ahead { ahead + 1.0 } else { ahead };
            (next - pos) * self.cell / delta.abs()
        };
        let (u, v) = (x / self.cell - 0.5, y / self.cell - 0.5);
        let (ix, iy) = (u.floor(), v.floor());
        let [a, b, c, d] = self.heights_at(ix as i64, iy as i64);
        let (fx, fy) = ((u - ix) as f32, (v - iy) as f32);
        (lerp(lerp(a, b, fx), lerp(c, d, fx), fy), post(u, ix, dx).min(post(v, iy, dy)))
    }

    #[inline(always)]
    pub fn height(&self, x: f64, y: f64) -> f32 {
        let ([a, b, c, d], fx, fy) = self.heights(x, y);
        lerp(lerp(a, b, fx as f32), lerp(c, d, fx as f32), fy as f32)
    }

    #[inline]
    pub(crate) fn precise_height(&self, x: f64, y: f64) -> f64 {
        let (corners, fx, fy) = self.heights(x, y);
        let [a, b, c, d] = corners.map(f64::from);
        let lo = a + fx * (b - a);
        lo + fy * (c + fx * (d - c) - lo)
    }

    /// Interpolated sample: smooth height and colour, nearest-cell classes.
    pub fn sample(&self, x: f64, y: f64) -> Sample {
        let (u, v) = (x / self.cell - 0.5, y / self.cell - 0.5);
        let (ix, iy) = (u.floor() as i64, v.floor() as i64);
        let (fx, fy) = ((u - ix as f64) as f32, (v - iy as f64) as f32);
        let c = [self.cells[self.idx(ix, iy)], self.cells[self.idx(ix + 1, iy)], self.cells[self.idx(ix, iy + 1)], self.cells[self.idx(ix + 1, iy + 1)]];
        let w = [(1.0 - fx) * (1.0 - fy), fx * (1.0 - fy), (1.0 - fx) * fy, fx * fy];
        let mut s = Sample::default();
        for (cell, w) in c.iter().zip(w) {
            s.h += cell.h * w;
            for ch in 0..3 {
                s.albedo[ch] += dec_albedo(cell.rgb[ch]) * w;
            }
            s.ti += cell.ti as f32 * 4.0 * w;
            s.rough += cell.rough as f32 * w;
            s.rock += cell.rock as f32 / 255.0 * w;
            s.dust += cell.dust as f32 / 255.0 * w;
        }
        let near = c[if fx > 0.5 { 1 } else { 0 } + if fy > 0.5 { 2 } else { 0 }];
        s.mat = near.mat;
        s
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Sample {
    pub h: f32,
    pub albedo: [f32; 3],
    pub ti: f32,
    pub rough: f32,
    pub rock: f32,
    pub dust: f32,
    pub mat: u8,
}

struct Rect {
    ix: i64,
    iy: i64,
    w: usize,
    cells: Grid,
}

struct Patch {
    ix0: i64,
    iy0: i64,
    rects: Vec<Rect>,
}

/// Cell rectangles (absolute index, width, height) of the new window of `size` cells a side that the old one does not hold.
fn new_rects(ox: i64, oy: i64, nx: i64, ny: i64, size: usize) -> Vec<(i64, i64, usize, usize)> {
    let n = size as i64;
    if (nx - ox).abs() >= n || (ny - oy).abs() >= n {
        return vec![(nx, ny, size, size)];
    }
    let mut v = Vec::new();
    if ny > oy {
        v.push((nx, oy + n, size, (ny - oy) as usize));
    } else if ny < oy {
        v.push((nx, ny, size, (oy - ny) as usize));
    }
    let (ry0, ry1) = (oy.max(ny), (oy + n).min(ny + n));
    if nx > ox {
        v.push((ox + n, ry0, (nx - ox) as usize, (ry1 - ry0) as usize));
    } else if nx < ox {
        v.push((nx, ry0, (ox - nx) as usize, (ry1 - ry0) as usize));
    }
    v
}

fn fill_rect(gen: &Generator, cell: f64, ix: i64, iy: i64, w: usize, h: usize) -> Rect {
    let mut cells = Grid::new(w * h);
    cells.data.par_chunks_mut(w).enumerate().for_each_init(
        || gen.sampler(),
        |sm, (j, row)| {
            let y = (iy + j as i64) as f64 * cell + 0.5 * cell;
            for (i, c) in row.iter_mut().enumerate() {
                *c = gen.cell((ix + i as i64) as f64 * cell + 0.5 * cell, y, cell, sm);
            }
        },
    );
    Rect { ix, iy, w, cells }
}

fn make_patch(gen: &Generator, cell: f64, size: usize, old: (i64, i64), new: (i64, i64)) -> Patch {
    let rects = new_rects(old.0, old.1, new.0, new.1, size).into_iter().map(|(ix, iy, w, h)| fill_rect(gen, cell, ix, iy, w, h)).collect();
    Patch { ix0: new.0, iy0: new.1, rects }
}

fn origin_for(cam: f64, cell: f64, size: usize) -> i64 {
    let c = (cam / cell).floor() as i64 - (size / 2) as i64;
    c.div_euclid(16) * 16
}

/// Weak references distinguish replacements, including edits to a shared window, without pinning old ground.
pub(crate) struct Stamp {
    generator: std::sync::Weak<Generator>,
    imagery: (u64, u64),
    levels: Vec<(std::sync::Weak<Grid>, i64, i64, f64)>,
}

impl Stamp {
    pub fn same_sources(&self, ground: &Terrain) -> bool {
        self.generator.as_ptr() == Arc::as_ptr(&ground.gen)
            && self.imagery == (ground.gen.ctx.epoch(), ground.gen.ctx.recoveries())
    }

    pub fn matches(&self, ground: &Terrain) -> bool {
        self.same_sources(ground) && self.levels.len() == ground.levels.len()
            && self.levels.iter().zip(&ground.levels).all(|((cells, x, y, cell), lv)| {
                cells.as_ptr() == Arc::as_ptr(&lv.cells.0) && (*x, *y, *cell) == (lv.ix0, lv.iy0, lv.cell)
            })
    }
}

pub struct Terrain {
    pub gen: Arc<Generator>,
    pub levels: Vec<Level>,
    /// Highest ground within the coarsest window (plus a margin), metres.
    pub h_ceiling: f32,
    pending: Vec<Option<Mutex<Receiver<Patch>>>>,
    pub(crate) camera_cache: Arc<crate::render::GroundCache>,
    pub(crate) orbit_cache: Arc<crate::orbview::RayCache>,
}

fn ceiling_of(level: &Level) -> f32 {
    level.cells.iter().fold(f32::MIN, |m, c| m.max(c.h)) + 300.0
}

impl Terrain {
    /// A frame shares immutable cells. A window that shifts while it is being drawn gets its own copy.
    pub(crate) fn snapshot(&self) -> Self {
        Self { gen: self.gen.clone(), levels: self.levels.clone(), h_ceiling: self.h_ceiling, pending: Vec::new(), camera_cache: self.camera_cache.clone(), orbit_cache: self.orbit_cache.clone() }
    }

    pub(crate) fn stamp(&self) -> Stamp {
        Stamp {
            generator: Arc::downgrade(&self.gen),
            imagery: (self.gen.ctx.epoch(), self.gen.ctx.recoveries()),
            levels: self.levels.iter().map(|lv| (Arc::downgrade(&lv.cells.0), lv.ix0, lv.iy0, lv.cell)).collect(),
        }
    }

    /// Fills all levels around (cx, cy); `progress(done_levels)` is called after each level.
    pub fn build(gen: Arc<Generator>, cx: f64, cy: f64, progress: &dyn Fn(usize)) -> Terrain {
        let mut levels = Vec::with_capacity(LEVELS);
        for k in 0..LEVELS {
            let cell = CELL0 * 2f64.powi(k as i32);
            let n = level_n(k);
            let (ix0, iy0) = (origin_for(cx, cell, n), origin_for(cy, cell, n));
            let mut lv = Level::empty(cell, n);
            let r = fill_rect(&gen, cell, ix0, iy0, n, n);
            lv.ix0 = ix0;
            lv.iy0 = iy0;
            write_rect(&mut lv, &r);
            levels.push(lv);
            progress(k + 1);
        }
        let h_ceiling = ceiling_of(&levels[LEVELS - 1]);
        Terrain { gen, levels, h_ceiling, pending: (0..LEVELS).map(|_| None).collect(), camera_cache: Arc::default(), orbit_cache: Arc::default() }
    }

    /// Applies finished window shifts and starts new ones for levels the camera has drifted away from.
    pub fn update(&mut self, cx: f64, cy: f64) {
        for k in 0..LEVELS {
            if let Some(rx) = self.pending[k].as_mut() {
                match rx.get_mut().unwrap_or_else(|e| e.into_inner()).try_recv() {
                    Ok(p) => {
                        let lv = &mut self.levels[k];
                        for r in &p.rects {
                            write_rect(lv, r);
                        }
                        lv.ix0 = p.ix0;
                        lv.iy0 = p.iy0;
                        if k == LEVELS - 1 {
                            self.h_ceiling = ceiling_of(lv);
                        }
                        self.pending[k] = None;
                    }
                    Err(TryRecvError::Empty) => continue,
                    Err(TryRecvError::Disconnected) => self.pending[k] = None,
                }
            }
            let lv = &self.levels[k];
            let (cix, ciy) = ((cx / lv.cell).floor() as i64, (cy / lv.cell).floor() as i64);
            let half = (lv.n / 2) as i64;
            if (cix - (lv.ix0 + half)).abs() > RECENTRE_CELLS || (ciy - (lv.iy0 + half)).abs() > RECENTRE_CELLS {
                let (old, new, cell, size, gen) = ((lv.ix0, lv.iy0), (origin_for(cx, lv.cell, lv.n), origin_for(cy, lv.cell, lv.n)), lv.cell, lv.n, self.gen.clone());
                let (tx, rx) = channel();
                std::thread::spawn(move || {
                    let patch = crate::region::on_raster_workers(|| make_patch(&gen, cell, size, old, new));
                    let _ = tx.send(patch);
                });
                self.pending[k] = Some(Mutex::new(rx));
            }
        }
    }

    /// True while any level is waiting for new cells.
    pub fn busy(&self) -> bool {
        self.pending.iter().any(|p| p.is_some())
    }

    /// Finest level that is allowed to serve distance `d` (m) around the camera.
    pub fn level_for_distance(d: f64) -> usize {
        (0..LEVELS - 1).find(|&k| d <= Self::level_reach(k)).unwrap_or(LEVELS - 1)
    }

    /// How far from the camera (m) the level `k` is used for rendering.
    pub fn level_reach(k: usize) -> f64 {
        if k >= FAR_LEVEL {
            FAR_REACH_M[k - FAR_LEVEL]
        } else {
            USE_CELLS * CELL0 * (1u64 << k) as f64
        }
    }

    /// Ground height under (x, y) from the finest level whose window holds the point.
    pub fn height(&self, x: f64, y: f64) -> f32 {
        for lv in &self.levels {
            if lv.covers(x, y) {
                return lv.height(x, y);
            }
        }
        self.gen.height_in(&self.gen.world, x, y, 512.0, &mut self.gen.sampler())
    }

    /// Terrain slope in degrees (steepest direction) measured over `span` metres.
    pub fn slope_deg(&self, x: f64, y: f64, span: f64) -> f32 {
        let hx = (self.height(x + span, y) - self.height(x - span, y)) / (2.0 * span as f32);
        let hy = (self.height(x, y + span) - self.height(x, y - span)) / (2.0 * span as f32);
        hx.hypot(hy).atan().to_degrees()
    }

    pub fn sample(&self, x: f64, y: f64) -> Sample {
        for lv in &self.levels {
            if lv.covers(x, y) {
                return lv.sample(x, y);
            }
        }
        let c = self.gen.cell(x, y, 512.0, &mut self.gen.sampler());
        Sample { h: c.h, albedo: [dec_albedo(c.rgb[0]), dec_albedo(c.rgb[1]), dec_albedo(c.rgb[2])], ti: c.ti as f32 * 4.0, rough: c.rough as f32, rock: c.rock as f32 / 255.0, dust: c.dust as f32 / 255.0, mat: c.mat }
    }
}

fn write_rect(lv: &mut Level, r: &Rect) {
    let n = lv.n;
    let data = &mut *lv.cells;
    for (j, row) in r.cells.data.chunks(r.w).enumerate() {
        let base = ((r.iy + j as i64) as usize & (n - 1)) * n;
        let x = r.ix as usize & (n - 1);
        let count = (n - x).min(row.len());
        data[base + x..base + x + count].copy_from_slice(&row[..count]);
        data[base..base + row.len() - count].copy_from_slice(&row[count..]);
    }
}

/// Hill-shaded colour picture of one level (for development and tests): returns RGB bytes, `lv.n` x `lv.n`.
pub fn level_picture(lv: &Level, sun_az_deg: f64, sun_el_deg: f64) -> Vec<u8> {
    let (sa, ea) = (sun_az_deg * DEG, sun_el_deg * DEG);
    let l = (ea.cos() * sa.sin(), ea.cos() * sa.cos(), ea.sin());
    let size = lv.n;
    let mut out = vec![0u8; size * size * 3];
    for j in 0..size {
        for i in 0..size {
            let (ix, iy) = (lv.ix0 + i as i64, lv.iy0 + (size - 1 - j) as i64);
            let c = lv.cells[lv.idx(ix, iy)];
            let hx = (lv.cells[lv.idx(ix + 1, iy)].h - lv.cells[lv.idx(ix - 1, iy)].h) as f64 / (2.0 * lv.cell);
            let hy = (lv.cells[lv.idx(ix, iy + 1)].h - lv.cells[lv.idx(ix, iy - 1)].h) as f64 / (2.0 * lv.cell);
            let n = 1.0 / (hx * hx + hy * hy + 1.0).sqrt();
            let lit = ((-hx * l.0 - hy * l.1 + l.2) * n).max(0.0);
            let shade = 0.12 + 0.88 * lit;
            for ch in 0..3 {
                let v = (dec_albedo(c.rgb[ch]) as f64 * 2.4 * shade).clamp(0.0, 1.0).powf(1.0 / 2.2);
                out[(j * size + i) * 3 + ch] = (v * 255.0) as u8;
            }
        }
    }
    out
}

#[cfg(test)]
impl Terrain {
    /// Ground `height(x, y)` metres high, plain regolith, around (lon, lat), with no rasters behind it: for tests of what
    /// stands on the ground or is seen across it.
    pub fn from_fn(lon: f64, lat: f64, height: impl Fn(f64, f64) -> f32) -> Terrain {
        let gen = Arc::new(Generator::new(World::new(lon, lat), Region::flat(lon, lat, 0.0), Arc::new(CtxStore::new(&std::env::temp_dir())), Chaos::deterministic()));
        let levels: Vec<Level> = (0..LEVELS)
            .map(|k| {
                let cell = CELL0 * 2f64.powi(k as i32);
                let n = level_n(k);
                let (ix0, iy0) = (origin_for(0.0, cell, n), origin_for(0.0, cell, n));
                let mut lv = Level::empty(cell, n);
                (lv.ix0, lv.iy0) = (ix0, iy0);
                for j in 0..n as i64 {
                    for i in 0..n as i64 {
                        let (x, y) = ((ix0 + i) as f64 * cell + 0.5 * cell, (iy0 + j) as f64 * cell + 0.5 * cell);
                        let at = lv.idx(ix0 + i, iy0 + j);
                        lv.cells[at] = Cell { h: height(x, y), rgb: [130, 100, 80], ti: 50, ..Cell::default() };
                    }
                }
                lv
            })
            .collect();
        let h_ceiling = ceiling_of(&levels[LEVELS - 1]);
        Terrain { gen, levels, h_ceiling, pending: (0..LEVELS).map(|_| None).collect(), camera_cache: Arc::default(), orbit_cache: Arc::default() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geo::Geo;
    use std::path::Path;

    #[test]
    fn the_levels_of_the_distant_ground_serve_the_camera_as_far_as_it_draws_and_stay_inside_their_windows() {
        // the ground around the rover is on the levels it always was
        for (d, k) in [(0.0, 0), (20.0, 0), (20.01, 1), (40.0, 1), (5000.0, 8), (10_240.0, 9)] {
            assert_eq!(Terrain::level_for_distance(d), k, "{} m", d);
        }
        // beyond it: cells of 128 m (finer than the 200 m pixels of the elevation model) to 100 km, of 256 m to 230 km, of 512 m
        for (d, k) in [(10_241.0, 10), (60_000.0, 10), (100_000.0, 10), (100_001.0, 11), (230_000.0, 11), (230_001.0, 12), (380_000.0, 12), (5.0e6, 12)] {
            assert_eq!(Terrain::level_for_distance(d), k, "{} m", d);
        }
        for k in 0..LEVELS {
            let (cell, n) = (CELL0 * 2f64.powi(k as i32), level_n(k));
            assert!(n.is_power_of_two());
            // the camera is up to `RECENTRE_CELLS` from the middle of a window, which snaps to 16 cells, and two cells at its
            // edge are not used (`Level::covers`)
            let inside = (n as i64 / 2 - RECENTRE_CELLS - 16 - 2) as f64 * cell;
            assert!(Terrain::level_reach(k) <= inside, "level {}: used to {} m, {} m of it inside its window", k, Terrain::level_reach(k), inside);
            assert!(k == 0 || Terrain::level_reach(k) > Terrain::level_reach(k - 1));
            assert_eq!(Terrain::level_for_distance(Terrain::level_reach(k)), k);
        }
        // the camera draws no farther than the coarsest level goes, and that level stays inside the coarse windows of the
        // rasters with the rover as far from their middle as it gets before they follow it (30 km)
        assert!(crate::game::CAMERA_RANGE_M <= Terrain::level_reach(LEVELS - 1));
        assert!(Terrain::level_reach(LEVELS - 1) + 30_000.0 < crate::region::FAR_HALF_M);
        let t = Terrain::from_fn(0.0, 0.0, |_, _| 0.0);
        for (k, lv) in t.levels.iter().enumerate() {
            assert_eq!((lv.n, lv.cells.len()), (level_n(k), level_n(k) * level_n(k)), "level {}", k);
        }
        assert!(t.levels[LEVELS - 1].covers(0.0, 400_000.0) && !t.levels[9].covers(0.0, 20_000.0));
    }

    #[test]
    fn ground_beyond_the_fine_windows_has_the_elevation_model_at_its_own_pixels_where_its_wide_window_is() {
        let store = Arc::new(CtxStore::new(&std::env::temp_dir()));
        // waves 2 km long and 300 m high in the elevation: pixels of 800 m (the coarse window, level here) do not hold them
        let waves = |lon: f64, _: f64| (300.0 * (lon * M_PER_DEG / 2000.0 * std::f64::consts::TAU).sin()) as f32;
        let model = |r: Region| Generator::new(World::new(10.0, 0.0), r, store.clone(), Chaos::deterministic());
        let (with, without) = (model(Region::flat_with_wide(10.0, 0.0, 60_000.0, waves)), model(Region::flat(10.0, 0.0, 0.0)));
        let mut sm = with.sampler();
        // 100 to 120 km east of the middle of the windows, beyond the fine ones (which reach 60 km here)
        let (mut seen, mut level) = (0.0f32, 0.0f32);
        for k in 0..200 {
            let x = 100_000.0 + 97.0 * k as f64;
            let (lon, lat) = with.world.to_lonlat(x, 0.0);
            let h = with.cell(x, 0.0, 512.0, &mut sm).h;
            assert!((h - waves(lon, lat)).abs() < 15.0, "{} m at {} m east, where the model has {} m", h, x, waves(lon, lat));
            seen = seen.max(h.abs());
            level = level.max(without.cell(x, 0.0, 512.0, &mut sm).h.abs());
        }
        assert!(seen > 250.0 && level < 1.0, "{} {}", seen, level);
        // inside the fine windows those serve
        assert_eq!(with.cell(20_000.0, 0.0, 512.0, &mut sm).h, 0.0);
    }

    #[test]
    fn ground_beyond_the_fine_windows_has_the_colour_mosaic_at_its_own_pixels_where_its_wide_window_is() {
        let store = Arc::new(CtxStore::new(&std::env::temp_dir()));
        // stripes 1 km wide, bright and dark, in the colour: pixels of 800 m (the coarse window, which has no colour here) do
        // not hold them
        let bright = |lon: f64| (lon * M_PER_DEG / 1000.0).floor().rem_euclid(2.0) == 0.0;
        let level = |_: f64, _: f64| 0.0;
        let model = |r: Region| Generator::new(World::new(10.0, 0.0), r, store.clone(), Chaos::deterministic());
        let (with, without) = (model(Region::flat_with_wide(10.0, 0.0, 60_000.0, level).with_wide_colour(|lon, _| if bright(lon) { 200.0 } else { 80.0 })), model(Region::flat_with_wide(10.0, 0.0, 60_000.0, level)));
        let mut sm = with.sampler();
        let lum = |c: &Cell| c.rgb.iter().map(|&v| dec_albedo(v) as f64).sum::<f64>();
        // 100 to 120 km east of the middle of the windows, beyond the fine ones (which reach 60 km here), away from the edges
        // of the stripes
        let (mut on, mut off, mut plain_on, mut plain_off) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        for k in 0..400 {
            let x = 100_000.0 + 49.0 * k as f64;
            let (lon, _) = with.world.to_lonlat(x, 0.0);
            let edge = (lon * M_PER_DEG / 1000.0).rem_euclid(1.0);
            if !(0.3..=0.7).contains(&edge) {
                continue;
            }
            let (c, p) = (with.cell(x, 0.0, 128.0, &mut sm), without.cell(x, 0.0, 128.0, &mut sm));
            if c.mat == MAT_ROCK || p.mat == MAT_ROCK {
                continue;
            }
            let (seen, level) = if bright(lon) { (&mut on, &mut plain_on) } else { (&mut off, &mut plain_off) };
            seen.push(lum(&c));
            level.push(lum(&p));
        }
        let mean = |v: &[f64]| v.iter().sum::<f64>() / v.len().max(1) as f64;
        assert!(on.len() > 30 && off.len() > 30, "{} {}", on.len(), off.len());
        assert!(mean(&on) > 3.0 * mean(&off), "the bright stripes {} and the dark ones {}", mean(&on), mean(&off));
        // without that window the ground there has the one colour of the coarse window
        let ratio = mean(&plain_on) / mean(&plain_off);
        assert!((0.8..1.25).contains(&ratio), "{}", ratio);
    }

    #[test]
    fn world_projection_round_trips_and_keeps_distances() {
        for (lon0, lat0) in [(137.44, -4.59), (-179.9, 60.0), (10.0, 85.0), (0.0, -89.0), (77.45, 18.44)] {
            let w = World::new(lon0, lat0);
            assert_eq!(w.to_lonlat(0.0, 0.0), (w.lon0, w.lat0));
            for (x, y) in [(1000.0, 0.0), (0.0, -2500.0), (123_456.0, 98_765.0), (-250_000.0, 40_000.0), (3.0, 4.0)] {
                let (lon, lat) = w.to_lonlat(x, y);
                let (bx, by) = w.to_xy(lon, lat);
                assert!((bx - x).abs() < 1e-3 && (by - y).abs() < 1e-3, "{:?}: ({},{}) -> ({},{})", (lon0, lat0), x, y, bx, by);
                let (d, _) = dist_bearing(lon0, lat0, lon, lat);
                assert!((d - x.hypot(y)).abs() < 0.5 + 1e-6 * d, "distance from centre is exact: {} vs {}", d, x.hypot(y));
            }
            for bearing in [0.0, 37.0, 90.0, 180.0, 270.0] {
                for d in [1.0, PATCH_FRAME_M - 0.01, PATCH_FRAME_M + 0.01, 3.0 * PATCH_FRAME_M] {
                    let (lon, lat) = destination(lon0, lat0, bearing, d);
                    let frame = patch_frame(Some(&w), lon, lat);
                    let want = if d < PATCH_FRAME_M { w } else { patch_frame(None, lon, lat) };
                    assert_eq!((frame.lon0, frame.lat0), (want.lon0, want.lat0), "{lon0} {lat0} {bearing} {d}");
                }
            }
        }
        // east is east, north is north
        let w = World::new(0.0, 0.0);
        let (lon, lat) = w.to_lonlat(M_PER_DEG, 0.0);
        assert!((lon - 1.0).abs() < 1e-9 && lat.abs() < 1e-9);
        let (lon, lat) = w.to_lonlat(0.0, M_PER_DEG);
        assert!(lon.abs() < 1e-9 && (lat - 1.0).abs() < 1e-9);
    }

    #[test]
    fn the_grid_round_trips_from_the_exact_poles() {
        for (lon0, lat0) in [(30.0, 90.0), (-120.0, -90.0), (0.0, 89.99)] {
            let w = World::new(lon0, lat0);
            assert_eq!((w.lon0, w.lat0), (wrap180(lon0), lat0), "the pole is not moved off the pole");
            for (x, y) in [(0.0, 0.0), (0.005, -0.003), (-1.0, 1.0), (85.0, -43.0), (1000.0, 0.0), (0.0, -5000.0), (-3000.0, 4000.0), (60_000.0, 1_000.0), (-420_000.0, -10.0)] {
                let (lon, lat) = w.to_lonlat(x, y);
                assert!((-180.0..=180.0).contains(&lon) && lat.abs() <= 90.0, "{:?}: ({},{}) -> ({},{})", (lon0, lat0), x, y, lon, lat);
                let (bx, by) = w.to_xy(lon, lat);
                assert!((bx - x).hypot(by - y) < 5e-9, "{:?}: ({},{}) -> ({},{}) -> ({},{})", (lon0, lat0), x, y, lon, lat, bx, by);
                let (d, _) = dist_bearing(w.lon0, w.lat0, lon, lat);
                assert!((d - x.hypot(y)).abs() < 0.5 + 1e-6 * d, "distance from the pole is exact: {} vs {}", d, x.hypot(y));
            }
        }
    }

    #[test]
    fn the_projected_basis_matches_a_finite_difference_across_mars() {
        for (lon0, lat0) in [(0.0, 0.0), (179.9, 60.0), (-179.9, -60.0), (20.0, 90.0), (50.0, -90.0)] {
            let frame = World::new(lon0, lat0);
            for (x, y) in [(0.0, 0.0), (0.1, 0.1), (48.0, 1.2), (-15700.0, 3.0), (1e6, 250_000.0), (-360_000.0, -1.2e6)] {
                let (lon, lat) = frame.to_lonlat(x, y);
                let (u, v, (s, c)) = frame.projected_basis(lon, lat);
                assert_eq!((u,v), frame.to_xy(lon, lat));
                let (a, b) = frame.convergence(u, v).sin_cos();
                assert!((s - a).hypot(c - b) < 1e-6, "origin {lon0}, {lat0}, at {u}, {v}, {s}, {c} vs {a}, {b}");
            }
        }
    }

    #[test]
    fn the_meridians_converge_and_the_grid_azimuth_tells_the_true_one() {
        // no convergence at the origin, wherever it is, and a pole is a plain with every direction its own
        for (lon0, lat0) in [(137.44, -4.59), (-179.9, 60.0), (10.0, 85.0), (0.0, 90.0), (0.0, -90.0)] {
            assert!(World::new(lon0, lat0).convergence(0.0, 0.0).abs() < 1e-6, "{:?}", (lon0, lat0));
        }
        // east of the origin in the north the true north lies west of the grid's: the grid's north is east of the true one
        // by about (x / R) tan(lat0)
        let w = World::new(10.0, 60.0);
        let g = w.convergence(50_000.0, 0.0);
        let expect = 50_000.0 / R_MARS * (60.0 * DEG).tan();
        assert!((g - expect).abs() < 0.03 * expect, "{} vs {}", g, expect);
        assert!((w.convergence(-50_000.0, 0.0) + g).abs() < 1e-3 * g, "the other way in the south it is the other way round");
        assert!(World::new(10.0, -60.0).convergence(50_000.0, 0.0) < 0.0, "mirrored in the southern hemisphere");
        // near the north pole a point P at azimuth a from the origin has the grid north at the true azimuth 180 - a; at the
        // south pole it is -a; what the camera sees at a grid azimuth is a true one turned by it
        for lat0 in [90.0, -90.0] {
            let w = World::new(33.0, lat0);
            for a in [0.0_f64, 30.0, 90.0, 200.0, 300.0] {
                let (x, y) = (3_000.0 * (a * DEG).sin(), 3_000.0 * (a * DEG).cos());
                let g = w.convergence(x, y);
                let want = if lat0 > 0.0 { 180.0 - a } else { -a };
                let diff = wrap180(g / DEG - want);
                assert!(diff.abs() < 0.01, "pole {}: azimuth {}: convergence {} deg, expected {}", lat0, a, g / DEG, want);
                // a walk along true north from P is, in the grid, a direction that the convergence turns into true north
                let (lon, lat) = w.to_lonlat(x, y);
                let (lo2, la2) = destination(lon, lat, 0.0, 400.0);
                let (x2, y2) = w.to_xy(lo2, la2);
                let (dx, dy) = (x2 - x, y2 - y);
                let grid_az = wrap360(dx.atan2(dy) / DEG);
                let true_az = wrap180(grid_az + g / DEG);
                assert!(true_az.abs() < 0.05, "pole {}: azimuth {}: a walk north is the true azimuth {}", lat0, a, true_az);
            }
        }
    }

    #[test]
    fn ground_poleward_of_the_night_mosaic_is_not_driven_to_extremes_by_the_missing_data() {
        let data = std::env::var("MARS_DATA").unwrap_or_else(|_| "data".into());
        let geo = Geo::open(Path::new(&data));
        if geo.dem.is_none() || geo.mdim.is_none() || geo.themis_night.is_none() {
            eprintln!("SKIP terrain test: no DEM/MDIM/THEMIS night");
            return;
        }
        // the night mosaic ends at 60 degrees of latitude: its mean thermal inertia and rock cover, and how many cells
        // are at the top of the scale, on a patch of ground 1 km across
        let patch = |lat: f64| {
            let region = Region::load(&geo, -100.0, lat).unwrap();
            let gen = Generator::new(World::new(-100.0, lat), region, geo.ctx.clone(), Chaos::new(1.0, 12345));
            let mut sm = gen.sampler();
            let (mut ti, mut rock, mut top) = (0.0, 0.0, 0);
            for i in 0..40 {
                for j in 0..40 {
                    let c = gen.cell(i as f64 * 25.0, j as f64 * 25.0, 25.0, &mut sm);
                    ti += c.ti as f64 / 1600.0;
                    rock += c.rock as f64 / 1600.0;
                    top += (c.ti == 255) as usize;
                }
            }
            (ti, rock, top)
        };
        for lat in [50.0, 70.0] {
            let (ti, rock, top) = patch(lat);
            assert!(top < 160, "{} cells of 1600 at {} degrees have the highest thermal inertia", top, lat);
            assert!(ti < 160.0 && rock < 100.0, "mean thermal inertia {} and rock cover {} at {} degrees", ti, rock, lat);
        }
    }

    #[test]
    fn the_thermal_anomaly_is_neutral_where_the_night_mosaic_has_no_data() {
        for (near, far) in [(f32::NAN, 125.0), (0.0, f32::NAN), (f32::NAN, f32::NAN)] {
            assert_eq!(thermal_anomaly(near, far), 0.0, "{} against {}", near, far);
        }
        assert!((thermal_anomaly(122.0, 100.0) - 1.0).abs() < 1e-6);
        assert_eq!(thermal_anomaly(0.0, 125.0), -1.5);
        assert_eq!(thermal_anomaly(200.0, 100.0), 1.5);
    }

    #[test]
    fn cell_albedo_encoding_is_monotone_and_accurate() {
        for a in [0.0f32, 0.01, 0.05, 0.12, 0.3, 0.6, 1.0] {
            let back = dec_albedo(enc_albedo(a));
            assert!((back - a).abs() < 0.01 + 0.02 * a, "{} -> {}", a, back);
        }
        assert!(enc_albedo(0.2) < enc_albedo(0.3));
    }

    #[test]
    fn window_shifts_only_regenerate_new_cells() {
        // moving right and up: a band of new rows plus a band of new columns in the retained rows
        let r = new_rects(0, 0, 64, 32, N);
        assert_eq!(r, vec![(64, 512, 512, 32), (512, 32, 64, 480)]);
        let covered: i64 = r.iter().map(|&(_, _, w, h)| (w * h) as i64).sum();
        assert_eq!(covered, (N * N) as i64 - (N as i64 - 64) * (N as i64 - 32));
        // moving left and down
        let r = new_rects(100, 100, 20, 150, N);
        let covered: i64 = r.iter().map(|&(_, _, w, h)| (w * h) as i64).sum();
        assert_eq!(covered, (N * N) as i64 - (N as i64 - 80) * (N as i64 - 50));
        // a jump larger than the window rebuilds everything
        assert_eq!(new_rects(0, 0, 600, 0, N), vec![(600, 0, N, N)]);
        assert_eq!(new_rects(5, 5, 5, 5, N), vec![]);
        assert_eq!(new_rects(0, 0, 600, 0, FAR_N).iter().map(|r| (r.2 * r.3) as i64).sum::<i64>(), 600 * FAR_N as i64, "a larger window holds more of the old one");
        assert_eq!(origin_for(0.0, 1.0, N), -256);
        assert_eq!(origin_for(0.0, 1.0, FAR_N), -1024);
        assert_eq!(origin_for(1000.0, 1.0, N).rem_euclid(16), 0);
    }

    fn gale() -> Option<(Arc<Generator>, Geo)> {
        let data = std::env::var("MARS_DATA").unwrap_or_else(|_| "data".into());
        let geo = Geo::open(Path::new(&data));
        if geo.dem.is_none() || geo.mdim.is_none() {
            eprintln!("SKIP terrain test: no DEM/MDIM");
            return None;
        }
        let (lon, lat) = (137.4417, -4.5895);
        let region = Region::load(&geo, lon, lat).unwrap();
        let ctx = geo.ctx.clone();
        Some((Arc::new(Generator::new(World::new(lon, lat), region, ctx, Chaos::new(1.0, 12345))), geo))
    }

    /// The extreme mode strews boulders and roughens the ground in patches: on the plain of Gale there are more boulders at
    /// level 2 than at 1.95, where the ground is as it always was.
    #[test]
    fn the_extreme_mode_strews_more_boulders_over_the_plain() {
        let Some((_, geo)) = gale() else { return };
        let (lon, lat) = (137.4417, -4.5895);
        let gen = |level: f32| Generator::new(World::new(lon, lat), Region::load(&geo, lon, lat).unwrap(), geo.ctx.clone(), Chaos::new(level, 12345));
        let (calm, wild) = (gen(1.95), gen(2.0));
        // the patches: none at 1.95; at 2 some wild ground, some hardly touched, in patches of hundreds of metres
        let grid: Vec<(f64, f64)> = (0..40).flat_map(|i| (0..40).map(move |j| (i as f64 * 97.0, j as f64 * 97.0))).collect();
        assert!(grid.iter().all(|&(x, y)| calm.wildness(x, y) == 0.0));
        let w: Vec<f32> = grid.iter().map(|&(x, y)| wild.wildness(x, y)).collect();
        let mean = w.iter().sum::<f32>() / w.len() as f32;
        assert!((0.3..0.7).contains(&mean) && w.iter().any(|v| *v > 0.75) && w.iter().any(|v| *v < 0.25), "{} on average", mean);
        assert!((wild.wildness(0.0, 0.0) - wild.wildness(5.0, 5.0)).abs() < 0.05, "a patch is hundreds of metres across");
        // the boulders over a stretch of the plain, metre by metre
        let boulders = |g: &Generator| {
            let mut sm = g.sampler();
            (0..200).flat_map(|j| (0..200).map(move |i| (i as f64 + 0.5, j as f64 * 3.0 + 0.5))).map(|(x, y)| g.cell(x, y, 1.0, &mut sm).rock as f64).sum::<f64>()
        };
        let (b_calm, b_wild) = (boulders(&calm), boulders(&wild));
        assert!(b_wild > 1.3 * b_calm, "boulders: {} against {}", b_wild, b_calm);
    }

    #[test]
    fn terrain_around_gale_is_plausible_and_consistent_between_levels() {
        let Some((gen, _geo)) = gale() else { return };
        let t0 = std::time::Instant::now();
        let t = Terrain::build(gen.clone(), 0.0, 0.0, &|_| {});
        eprintln!("terrain build: {:.2} s", t0.elapsed().as_secs_f64());
        // the landing site is at about -4500 m
        let h0 = t.height(0.0, 0.0);
        assert!((-4800.0..-4200.0).contains(&h0), "{}", h0);
        // levels agree with each other on the large scale (differences are small detail)
        for &(x, y) in &[(0.0, 0.0), (35.0, -20.0), (700.0, 300.0), (5000.0, -2000.0)] {
            let mut hs: Vec<f32> = Vec::new();
            for lv in t.levels.iter().filter(|lv| lv.covers(x, y)) {
                hs.push(lv.height(x, y));
            }
            assert!(hs.len() >= 4, "{} levels cover ({}, {})", hs.len(), x, y);
            let (lo, hi) = hs.iter().fold((f32::MAX, f32::MIN), |(l, h), v| (l.min(*v), h.max(*v)));
            assert!(hi - lo < 25.0, "levels disagree at ({}, {}): {:?}", x, y, hs);
        }
        // slopes: the rover-scale terrain near the landing site is gentle, Mount Sharp's flank is steeper
        let near = t.slope_deg(0.0, 0.0, 2.0);
        assert!(near < 20.0, "{}", near);
        // detail is not flat: ground has relief at metre scale
        let lv3 = &t.levels[3];
        let hs: Vec<f32> = (0..64).map(|i| lv3.height(i as f64 * 1.0, 0.0)).collect();
        assert!(hs.windows(2).any(|w| (w[0] - w[1]).abs() > 0.005));
        // reproducible
        let t2 = Terrain::build(gen, 0.0, 0.0, &|_| {});
        assert_eq!(t.levels[2].cells[1234], t2.levels[2].cells[1234]);
    }

    #[test]
    fn moving_the_camera_scrolls_levels_without_changing_the_ground() {
        let Some((gen, _geo)) = gale() else { return };
        let mut t = Terrain::build(gen, 0.0, 0.0, &|_| {});
        let before = (t.height(30.0, 10.0), t.height(900.0, 400.0));
        t.update(80.0, 40.0);
        for _ in 0..400 {
            if !t.busy() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
            t.update(80.0, 40.0);
        }
        assert!(!t.busy());
        let lv0 = &t.levels[0];
        assert!(lv0.covers(80.0, 40.0) && (lv0.ix0 as f64 * lv0.cell) > -30.0, "level 0 re-centred: {}", lv0.ix0);
        let after = (t.height(30.0, 10.0), t.height(900.0, 400.0));
        assert!((before.0 - after.0).abs() < 0.05, "{} vs {}", before.0, after.0);
        assert!((before.1 - after.1).abs() < 1.0, "{} vs {}", before.1, after.1);
    }

    fn plain_gen(lon: f64, lat: f64, ctx: &Arc<CtxStore>, chaos: Chaos) -> Generator {
        Generator::new(World::new(lon, lat), Region::flat(lon, lat, 0.0), ctx.clone(), chaos)
    }

    /// The brightness factors of `Generator::detail` at `n` places of a 400 m square round (lon, lat), for pixels `px` wide
    /// on cells as wide.
    fn shades(g: &Generator, lon: f64, lat: f64, px: f64, n: usize) -> Vec<f32> {
        let mut sm = g.sampler();
        (0..n)
            .map(|i| {
                let (lon, lat) = (lon + (i % 37) as f64 * 1.9e-4, lat + (i / 37) as f64 * 1.7e-4);
                let (x, y) = g.world.to_xy(lon, lat);
                g.detail(x, y, px, px, 0.1, &mut sm).shade
            })
            .collect()
    }

    fn spread(v: &[f32]) -> f32 {
        let m = v.iter().map(|s| s.ln()).sum::<f32>() / v.len() as f32;
        (v.iter().map(|s| (s.ln() - m).powi(2)).sum::<f32>() / v.len() as f32).sqrt()
    }

    #[test]
    fn the_detail_below_the_data_is_the_same_for_every_ground_model_and_follows_the_seed() {
        let dir = crate::ctx::fixtures::scratch("detail_body");
        let ctx = Arc::new(CtxStore::new(&dir));
        let chaos = Chaos::new(1.0, 777);
        // two ground models with other origins (the rover's and an orbiter's patch) see the same brightness at a place
        let (a, b) = (plain_gen(10.0, 5.0, &ctx, chaos), plain_gen(10.03, 4.98, &ctx, chaos));
        let (sa, sb) = (shades(&a, 10.01, 5.0, 4.0, 400), shades(&b, 10.01, 5.0, 4.0, 400));
        for (x, y) in sa.iter().zip(&sb) {
            assert!((x - y).abs() < 1e-5, "{} against {}", x, y);
        }
        assert!(spread(&sa) > 0.02, "the pixels finer than the data show detail: {}", spread(&sa));
        // the same seed gives the same ground, another seed another one
        assert_eq!(sa, shades(&plain_gen(10.0, 5.0, &ctx, Chaos::new(1.0, 777)), 10.01, 5.0, 4.0, 400));
        assert_ne!(sa, shades(&plain_gen(10.0, 5.0, &ctx, Chaos::new(1.0, 778)), 10.01, 5.0, 4.0, 400));
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn the_detail_below_the_data_grows_with_the_randomness_level_and_most_at_level_2() {
        let dir = crate::ctx::fixtures::scratch("detail_level");
        let ctx = Arc::new(CtxStore::new(&dir));
        let at = |level: f32, px: f64| spread(&shades(&plain_gen(10.0, 5.0, &ctx, Chaos::new(level, 777)), 10.01, 5.0, px, 400));
        for px in [0.2, 4.0] {
            let (one, two) = (at(1.0, px), at(2.0, px));
            assert!(one > 0.01 && two > 3.0 * one, "{} m pixels: level 1 {}, level 2 {}", px, one, two);
            assert!(at(1.5, px) > 1.2 * one && at(1.5, px) < 0.8 * two);
        }
        // the relief that 8 m cells leave out of 0.3 m pixels: there, and higher at level 2
        let relief = |level: f32| {
            let g = plain_gen(10.0, 5.0, &ctx, Chaos::new(level, 777));
            let mut sm = g.sampler();
            (0..400).map(|i| g.detail(i as f64 * 3.1, i as f64 * 1.7, 8.0, 0.3, 0.1, &mut sm)).map(|d| d.gx.hypot(d.gy)).sum::<f64>() / 400.0
        };
        let (one, two) = (relief(1.0), relief(2.0));
        assert!(one > 0.02 && two > 1.3 * one, "mean slope of the relief: level 1 {}, level 2 {}", one, two);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn seeded_craters_survive_through_their_last_visible_scale() {
        let dir = crate::ctx::fixtures::scratch("crater_scale");
        let ctx = Arc::new(CtxStore::new(&dir));
        let g = plain_gen(52.0, 0.0, &ctx, Chaos::deterministic());
        for (x, y, cell, depth) in [
            (-10.15, 4139.67, 2.0, 0.63), (-3468.68, 117.23, 4.0, 1.96),
            (-3224.52, 714.82, 8.0, 1.84), (-3941.54, 268.63, 16.0, 3.03),
            (-263.1, 4505.66, 32.0, 8.76), (-2064.82, 8883.43, 64.0, 23.65),
            (-5454.14, 5587.1, 128.0, 46.88), (-881.9, 1079.77, 256.0, 92.67),
        ] {
            let (dh, boost) = g.craters(x, y, cell, 6.0);
            assert!((dh + depth).abs() < 0.01 && boost > 1.0, "{cell} m: {dh} {boost}");
            assert_eq!(g.craters(x, y, cell + 0.0001, 6.0), (0.0, 1.0));
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn regional_fade_uses_ground_distance_across_the_longitude_seam() {
        let dir = crate::ctx::fixtures::scratch("region_fade");
        let ctx = Arc::new(CtxStore::new(&dir));
        let g = plain_gen(179.95, 60.0, &ctx, Chaos::deterministic());
        let (from, to) = g.region.near_fade();
        for d in [0.0, 0.25 * from, from, (from + to) * 0.5, to + 1.0] {
            let lon = wrap180(g.region.lon + 2.0 * d / M_PER_DEG);
            let weight = g.base((lon, g.region.lat), false).3;
            assert!((weight - sstep(from, to, d) as f32).abs() < 1e-6, "{d} m: {weight}");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn height_and_material_samples_match_the_complete_cells() {
        let dir = crate::ctx::fixtures::scratch("height_samples");
        let ctx = Arc::new(CtxStore::new(&dir));
        let mut rng = crate::util::Rng::new(2048);
        let frame = World::new(60.0, 0.0);
        for level in [0.0, 0.7, 1.0, 2.0] {
            let g = plain_gen(52.0, 0.0, &ctx, Chaos::new(level, 777));
            let mut sm = g.sampler();
            for cell in [0.05, 0.12, 0.5, 0.500_01, 0.68, 0.95, 1.0, 1.01, 1.47, RIPPLE_M / 2.3, 1.5, 2.0, 4.0, 5.0, 8.0, 8.01, 20.0, 46.0, 46.01, 100.0, 512.0] {
                for _ in 0..1024 {
                    let x = rng.range(-530_000.0, -420_000.0);
                    let y = rng.range(-50_000.0, 50_000.0);
                    let want = g.cell_in(&frame, x, y, cell, &mut sm);
                    assert_eq!(g.height_in(&frame, x, y, cell, &mut sm).to_bits(), want.h.to_bits(), "{level} {x} {y} {cell}");
                    assert_eq!(g.point(&frame, x, y).material(cell, &mut sm), (want.rgb, want.ti), "{level} {x} {y} {cell}");
                }
            }
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn dune_height_is_continuous_far_from_the_patch_origin() {
        let dir = crate::ctx::fixtures::scratch("dune_phase");
        let ctx = Arc::new(CtxStore::new(&dir));
        let g = plain_gen(60.0, 0.0, &ctx, Chaos::new(1.0, 777));
        for x in [-463531.4, -463536.7, -463508.1] {
            let wave = |i| g.aeolian(x, -138.7 + i as f64 * 0.001, 0.6764, 0.75);
            for i in -1200..1200 {
                let jump = (wave(i + 1) - wave(i)).abs();
                assert!(jump < 0.005, "change over 1 mm at {x}, {i}: {jump} m");
            }
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn the_detail_below_the_data_is_continuous_across_the_cells_and_the_pixel_sizes() {
        let dir = crate::ctx::fixtures::scratch("detail_lod");
        let ctx = Arc::new(CtxStore::new(&dir));
        let g = plain_gen(10.0, 5.0, &ctx, Chaos::new(2.0, 777));
        let mut sm = g.sampler();
        for i in 0..200 {
            let (x, y) = (i as f64 * 3.7, i as f64 * 1.3 - 100.0);
            // the brightness a pixel shows does not depend on the level of cells it is drawn on (the grain the cells finer
            // than 8 m keep aside), so changing the level changes nothing
            let on = |cell: f64, px: f64, sm: &mut Sampler| g.detail(x, y, cell, px, 0.1, sm).shade;
            assert!((on(2.0, 4.0, &mut sm) - on(16.0, 4.0, &mut sm)).abs() < 1e-5);
            assert!((on(32.0, 30.0, &mut sm) - on(128.0, 30.0, &mut sm)).abs() < 1e-5);
            // and a pixel slightly smaller shows nearly the same
            let (s0, s1) = (on(8.0, 3.0, &mut sm), on(8.0, 3.03, &mut sm));
            assert!((s0 - s1).abs() < 0.03, "{} against {}", s0, s1);
            let (d0, d1) = (g.detail(x, y, 8.0, 0.3, 0.1, &mut sm), g.detail(x, y, 8.0, 0.303, 0.1, &mut sm));
            assert!((d0.gx - d1.gx).abs() < 0.05 && (d0.gy - d1.gy).abs() < 0.05, "{:?} against {:?}", d0, d1);
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn the_procedural_brightness_never_overrides_the_5_m_imagery_where_it_is() {
        use crate::ctx::fixtures::{install, scratch};
        if !crate::jxl::tools_available() {
            eprintln!("SKIP: cjxl/djxl missing");
            return;
        }
        let dir = scratch("detail_native");
        let ctx = Arc::new(CtxStore::new(&dir));
        let tile = TileId { lon0: 0, lat0: 0 };
        install(&ctx, &dir, tile, (4.0 * M_PER_DEG / 5.0).round() as usize, 64, &crate::ctx::fixtures::flat(120));
        let (with, without) = (plain_gen(2.0, 2.0, &ctx, Chaos::new(1.0, 777)), plain_gen(-2.0, 2.0, &ctx, Chaos::new(1.0, 777)));
        // pixels of 10 m on the 5 m imagery: all of it is measured
        let s = shades(&with, 2.0, 2.0, 10.0, 400);
        assert!(s.iter().all(|&v| v == 1.0), "{:?}", &s[..5]);
        // without it the coarse colour mosaic leaves the octaves of 6 to 24 m to the procedural detail
        assert!(spread(&shades(&without, -2.0, 2.0, 10.0, 400)) > 0.02);
        // and on the imagery, the detail below it (3 to 6 m) when a pixel is finer still
        assert!(spread(&shades(&with, 2.0, 2.0, 1.0, 400)) > 0.01);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_pixel_finer_than_the_cells_shows_imagery_that_arrived_later_only_beyond_the_keep_distance() {
        use crate::ctx::fixtures::{checker, install, scratch};
        use crate::ctx::{FRESH_FULL_M, FRESH_KEEP_M};
        if !crate::jxl::tools_available() {
            eprintln!("SKIP: cjxl/djxl missing");
            return;
        }
        let dir = scratch("detail_arrival");
        let ctx = Arc::new(CtxStore::new(&dir));
        let w = (4.0 * M_PER_DEG / 5.0).round() as usize;
        let game = crate::ctx::GameTiles::begin(&ctx);
        let then = game.view();
        // a 5 m tile arrives while the rover is on it, 590 m north of its southern border
        let b = TileId { lon0: 136, lat0: -4 };
        install(&ctx, &dir, b, w, 64, &checker(60, 200, 3));
        let (lon0, lat0) = (138.0, -3.99);
        assert_eq!(game.take_in(lon0, lat0), vec![b]);
        let (now, always) = (game.view(), crate::ctx::GameTiles::begin(&ctx).view());
        let world = World::new(lon0, lat0);
        let make = |set: &Arc<TileSet>| Generator::with_tiles(world, Region::flat(lon0, lat0, 0.0), ctx.clone(), set.clone(), Chaos::new(1.0, 12345));
        let (g_then, g_now, g_always) = (make(&then), make(&now), make(&always));
        let detail = |g: &Generator, d: f64, bearing: f64| {
            let (lon, lat) = crate::util::destination(lon0, lat0, bearing, d);
            let (x, y) = world.to_xy(lon, lat);
            g.detail(x, y, 32.0, 1.0, 0.1, &mut g.sampler())
        };
        let mut changed = 0;
        for bearing in [0.0, 45.0, 90.0, 270.0, 315.0] {
            for d in [0.0, 7.0, 20.0, 49.0, FRESH_KEEP_M] {
                assert_eq!(detail(&g_now, d, bearing), detail(&g_then, d, bearing), "{} m at {} degrees", d, bearing);
            }
            for d in [FRESH_FULL_M, 211.0, 433.0] {
                assert_eq!(detail(&g_now, d, bearing), detail(&g_always, d, bearing), "{} m at {} degrees", d, bearing);
                changed += (detail(&g_now, d, bearing) != detail(&g_then, d, bearing)) as usize;
            }
        }
        assert!(changed > 10, "the imagery shows beyond the fade distance ({} of 15 places)", changed);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn the_value_noise_with_its_slope_is_the_value_noise_and_its_slope() {
        for i in 0..2000 {
            let (x, y) = (i as f64 * 0.137 - 50.0, (i * 7 % 113) as f64 * 0.291 - 9.0);
            let (v, dx, dy) = vnoise_grad(x, y, 0x77);
            assert_eq!(v, vnoise(x, y, 0x77));
            let e = 1e-4;
            let fx = (vnoise(x + e, y, 0x77) - vnoise(x - e, y, 0x77)) / (2.0 * e as f32);
            let fy = (vnoise(x, y + e, 0x77) - vnoise(x, y - e, 0x77)) / (2.0 * e as f32);
            assert!((dx - fx).abs() < 0.02 && (dy - fy).abs() < 0.02, "{} {}: {} {} against {} {}", x, y, dx, dy, fx, fy);
        }
    }

    #[test]
    fn what_a_pixel_shows_below_the_cells_follows_the_imagery_that_it_is_drawn_from() {
        use crate::ctx::fixtures::{checker, install, scratch};
        if !crate::jxl::tools_available() {
            eprintln!("SKIP: cjxl/djxl missing");
            return;
        }
        let dir = scratch("detail_seen");
        let ctx = Arc::new(CtxStore::new(&dir));
        let t = TileId { lon0: 136, lat0: -8 };
        // a ground model made before the tile was here (as the one read for a map of a far place) and one made after
        let before = ctx.view();
        install(&ctx, &dir, t, 256, 256, &checker(70, 190, 3));
        let after = ctx.view();
        let (lon0, lat0) = (138.0, -6.0);
        let world = World::new(lon0, lat0);
        let make = |set: &Arc<TileSet>| Generator::with_tiles(world, Region::flat(lon0, lat0, 0.0), ctx.clone(), set.clone(), Chaos::new(1.0, 12345));
        let (old, new) = (make(&before), make(&after));
        assert!(!old.tiles.contains(t) && new.tiles.contains(t));
        let mut own = 0;
        for k in 0..200 {
            let (x, y) = (370.0 * k as f64 - 37_000.0, 53_000.0 - 530.0 * k as f64);
            // drawn from every tile that is here (a map, an orbiter): both models show the same
            let (a, b) = (old.detail(x, y, 4096.0, 5.0, 0.1, &mut ctx.sampler()).shade, new.detail(x, y, 4096.0, 5.0, 0.1, &mut ctx.sampler()).shade);
            assert_eq!(a, b, "at {} {}", x, y);
            // drawn from the tiles of its own ground, the older model has no imagery there
            own += (old.detail(x, y, 4096.0, 5.0, 0.1, &mut old.sampler()).shade != b) as usize;
        }
        assert!(own > 50, "{}", own);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn imagery_that_arrives_later_changes_the_ground_beyond_the_fade_distance_and_nothing_within_the_keep_distance() {
        use crate::ctx::fixtures::{checker, install, scratch};
        use crate::ctx::{FRESH_FULL_M, FRESH_KEEP_M};
        if !crate::jxl::tools_available() {
            eprintln!("skipped: cjxl/djxl missing");
            return;
        }
        let dir = scratch("blend");
        let ctx = Arc::new(CtxStore::new(&dir));
        let (a, b) = (TileId { lon0: 136, lat0: -8 }, TileId { lon0: 136, lat0: -4 });
        install(&ctx, &dir, a, 256, 256, &checker(70, 190, 3));
        let game = crate::ctx::GameTiles::begin(&ctx);
        let then = game.view();
        // the tile north of the border arrives while the rover is 590 m north of it
        install(&ctx, &dir, b, 256, 256, &checker(190, 70, 3));
        let (lon0, lat0) = (138.0, -3.99);
        assert_eq!(game.take_in(lon0, lat0), vec![b]);
        let now = game.view();
        let always = crate::ctx::GameTiles::begin(&ctx).view();
        let world = World::new(lon0, lat0);
        let make = |set: &Arc<TileSet>| Generator::with_tiles(world, Region::flat(lon0, lat0, 0.0), ctx.clone(), set.clone(), Chaos::new(1.0, 12345));
        let (g_then, g_now, g_always) = (make(&then), make(&now), make(&always));
        let cell = |g: &Generator, d: f64, bearing: f64, size: f64| {
            let (lon, lat) = crate::util::destination(lon0, lat0, bearing, d);
            let (x, y) = world.to_xy(lon, lat);
            g.cell(x, y, size, &mut g.sampler())
        };
        let detail = |g: &Generator, d: f64, bearing: f64, size: f64| {
            let (lon, lat) = crate::util::destination(lon0, lat0, bearing, d);
            let (x, y) = world.to_xy(lon, lat);
            g.detail(x, y, size, 0.05, 0.1, &mut g.sampler())
        };
        let mut seen = 0;
        for bearing in [0.0, 45.0, 90.0, 180.0, 270.0, 315.0] {
            for size in [0.5, 2.0, 8.0, 25.0] {
                // nothing changes where the rover is and around it, whatever the imagery says there
                for d in [0.0, 1.0, 5.0, 20.0, 49.0, FRESH_KEEP_M] {
                    assert_eq!(cell(&g_now, d, bearing, size), cell(&g_then, d, bearing, size), "{} m at {} degrees, cells of {} m", d, bearing, size);
                    // nor what a pixel finer than the cells shows
                    assert_eq!(detail(&g_now, d, bearing, size), detail(&g_then, d, bearing, size), "{} m at {} degrees, cells of {} m", d, bearing, size);
                }
                // far enough, the ground is what it would have been had the tile always been there
                for d in [FRESH_FULL_M, 151.0, 300.0, 580.0] {
                    assert_eq!(cell(&g_now, d, bearing, size), cell(&g_always, d, bearing, size), "{} m at {} degrees, cells of {} m", d, bearing, size);
                    seen += (cell(&g_now, d, bearing, size) != cell(&g_then, d, bearing, size)) as usize;
                }
            }
        }
        assert!(seen > 24 * 4 / 2, "the imagery changes most of the ground beyond the fade distance (it did at {} of {} places)", seen, 24 * 4);
        // where the rover is the imagery does not matter, and the two grounds that differ are not the same ground
        assert_ne!(cell(&g_then, 400.0, 90.0, 2.0), cell(&g_always, 400.0, 90.0, 2.0));
        std::fs::remove_dir_all(&dir).ok();
    }
}
