//! The view from a relay orbiter: the rover's cameras, every mode of them, looking down on Mars from orbit and out into space.
//!
//! Mars is the reference ellipsoid with the relief of the elevation model on it, ray-marched from the orbiter for each pixel,
//! so that it is seen in 3D as from a high mountain: the planet curves away to its limb, a volcano or a canyon wall stands up
//! against the limb and its shading, and the ground is lit by the Sun through the dust of the air, with a soft terminator. The
//! air shows as a glowing layer over the limb (dust, and a thin high haze of ice), it veils the ground more the more slanting
//! the view, and storms of dust and clouds of ice (the aphelion belt, the polar hoods, the clouds of the volcanoes; from the
//! same weather as the rover's sky) drift over it. The ground is made from the finest data that covers each pixel: the 3D ground
//! around the rover for the closest looks, windows of the global rasters at the place the camera looks at closely (and those
//! around the rover), and the whole-planet map. Mars hides the stars, the Sun and the other bodies behind it; the rest of the
//! sky is that of open space, drawn as the rover's is (the bodies with maps as discs with a face).

use crate::astro::{enu, ltst_hours, surface_radius, Astro, Enu, BODY_SUN, MARS_A, MARS_B};
use crate::bodies::Library;
use crate::chaos::Chaos;
use crate::clock::et_from_unix;
use crate::comms::{RELAY2_NAME, RELAY_NAME, ROVER_NAME};
use crate::env::{cloud_state, declination, dust_tau, thermal_day, Site, SkyState, ThermalParams, P_DATUM};
use crate::globe;
use crate::mapview::{local_elevation_colour, slope_colour};
use crate::orbiter::Fix;
use crate::mid::Mid;
use crate::overview::Overview;
use crate::region::Region;
use crate::render::{active_of, analysis_sky, band_of, draw_crafts, hillshade, ironbow, lidar_body, lum, rainbow, tone, CamMode, Centre, Image, PixelRays, Settings, NIGHT_SKY_RADIANCE};
use crate::sky::{mix3, tint, Craft, Projector, Rgb, SkyBody, SkyModel, CRAFT_RADIUS_M};
use crate::stars::{MilkyWay, StarCatalog};
use crate::ctx::Sampler;
use crate::terrain::{dec_albedo, Generator, Terrain};
use crate::util::*;
use rayon::prelude::*;
use std::sync::Arc;

/// The highest ground of Mars stands less than this far above the equatorial radius (Olympus Mons, 21.9 km over the datum).
const RELIEF_TOP_KM: f64 = 22.5;
/// Above this height the air is too thin to be seen against space.
const AIR_TOP_KM: f64 = 120.0;
/// The scale height of the dusty lower air (km), and how much longer a path that grazes the planet is than one straight down
/// through the air (the Chapman factor of a grazing ray, sqrt(2 pi R / H)).
const DUST_H_KM: f64 = 11.1;
const GRAZE: f64 = 43.8;
/// The high haze of water ice that shows as a thin layer detached from the limb: its height and its thickness (km) and its
/// optical depth along a grazing line of sight.
const ICE_HAZE_KM: f64 = 45.0;
const ICE_HAZE_W_KM: f64 = 6.0;
const ICE_HAZE_TAU: f64 = 0.35;
/// The steepest relief that the march allows for between two looks at the ground (rise over run): a step never jumps a hill.
const SLOPE_GUARD: f64 = 0.6;
/// The slopes warm and cool the ground fully once the Sun is this high over flat ground (sine of its elevation); towards the
/// terminator their effect fades out with the sunlight.
const SLOPE_SUN_MU: f32 = 0.3;
const MAX_MARCH: usize = 700;
/// The weather of the whole planet is worked out on a grid of this many degrees.
const WEATHER_DEG: f64 = 2.0;
const WNX: usize = 180;
const WNY: usize = 90;

/// The dust, the clouds and the light of the whole planet at one moment, on a coarse grid: what the orbiter's cameras see of
/// the weather that the rover lives in (`env::dust_tau` and `env::cloud_state` at each place).
pub struct Weather {
    pub unix: f64,
    /// Unit vector to the Sun in the body-fixed frame.
    pub sun_bf: V3,
    pub ls_deg: f64,
    pub sun_au: f64,
    /// Per cell: dust opacity, cloud cover, cloud opacity and cloud height (m above the ground).
    cells: Vec<[f32; 4]>,
    /// The mean dust opacity of the planet.
    pub mean_tau: f32,
}

impl Weather {
    pub fn new(astro: &Astro, chaos: &Chaos, unix: f64, overview: Option<&Overview>) -> Option<Weather> {
        let et = et_from_unix(unix);
        let frame = astro.frame(et);
        let sun_bf = frame.m.mulv(astro.mars_to(BODY_SUN, et)?).unit();
        let ls = astro.ls_deg(et)?;
        let my = astro.mars_date(unix, 0.0)?.year;
        let sun_au = astro.sun_distance_au(et)?;
        let cells: Vec<[f32; 4]> = (0..WNX * WNY)
            .into_par_iter()
            .map(|k| {
                let (lon, lat) = (-180.0 + ((k % WNX) as f64 + 0.5) * WEATHER_DEG, -90.0 + ((k / WNX) as f64 + 0.5) * WEATHER_DEG);
                let alt_m = overview.map_or(0.0, |o| o.elevation(lon, lat) as f64);
                let site = Site { lon, lat, alt_m };
                let sun_el = enu(lon, lat).u.dot(sun_bf).clamp(-1.0, 1.0).asin();
                let sky = SkyState { unix, sun_el, sun_az: 0.0, ltst_h: ltst_hours(sun_bf, lon), ls_deg: ls, sun_au, mars_year: my, moon_lux: 0.0 };
                let tau = dust_tau(&site, ls, my, unix, chaos);
                let c = cloud_state(&site, &sky, tau, chaos);
                [tau, c.cover, c.tau, c.base_m]
            })
            .collect();
        // the mean over the area of the planet (the cells near the poles are small)
        let (mut sum, mut wsum) = (0.0f64, 0.0f64);
        for (k, c) in cells.iter().enumerate() {
            let w = ((-90.0 + ((k / WNX) as f64 + 0.5) * WEATHER_DEG) * DEG).cos();
            sum += c[0] as f64 * w;
            wsum += w;
        }
        Some(Weather { unix, sun_bf, ls_deg: ls, sun_au, cells, mean_tau: (sum / wsum.max(1e-9)) as f32 })
    }

    /// The weather of a place, bilinear between the cells (round the planet in longitude).
    pub fn at(&self, lon: f64, lat: f64) -> [f32; 4] {
        let gx = (wrap180(lon) + 180.0) / WEATHER_DEG - 0.5;
        let gy = ((lat.clamp(-90.0, 90.0) + 90.0) / WEATHER_DEG - 0.5).clamp(0.0, (WNY - 1) as f64);
        let (x0, y0) = (gx.floor(), gy.floor());
        let (fx, fy) = ((gx - x0) as f32, (gy - y0) as f32);
        let (x0, y0) = (x0 as i64, y0 as usize);
        let y1 = (y0 + 1).min(WNY - 1);
        let cell = |x: i64, y: usize| self.cells[y * WNX + x.rem_euclid(WNX as i64) as usize];
        let (a, b, c, d) = (cell(x0, y0), cell(x0 + 1, y0), cell(x0, y1), cell(x0 + 1, y1));
        [0, 1, 2, 3].map(|k| lerp(lerp(a[k], b[k], fx), lerp(c[k], d[k], fx), fy))
    }
}

/// The surface temperature of Mars at every latitude and local time of a season (`env::thermal_day` for a few thermal
/// inertias and albedos), for the thermal cameras of the orbiters, which see the morning, the afternoon and the night of the
/// planet in one picture.
pub struct ThermalTable {
    pub ls_deg: f64,
    pub tau: f32,
    /// [latitude row][inertia][albedo][hour]
    rows: Vec<[[[f32; HOURS]; 2]; 3]>,
    /// The frost point of the air at the datum (K): ground at it is under frost of CO2.
    pub t_frost: f32,
}

const HOURS: usize = 48;
const LAT_STEP: f64 = 5.0;
const LAT_ROWS: usize = 37;
const TABLE_TI: [f32; 3] = [60.0, 200.0, 600.0];
const TABLE_ALB: [f32; 2] = [0.12, 0.30];

impl ThermalTable {
    pub fn new(ls_deg: f64, sun_au: f64, tau: f32) -> ThermalTable {
        let decl = declination(ls_deg);
        let solved: Vec<Vec<f32>> = (0..LAT_ROWS * 6)
            .into_par_iter()
            .map(|k| {
                let (row, ti, alb) = (k / 6, (k % 6) / 2, k % 2);
                let p = ThermalParams { lat_deg: (-90.0 + row as f64 * LAT_STEP).clamp(-89.5, 89.5), decl, r_au: sun_au, tau: tau as f64, albedo: TABLE_ALB[alb] as f64, ti: TABLE_TI[ti] as f64, pressure: P_DATUM, hour_now: 0.0, ice: 0.0 };
                thermal_day(&p, HOURS)
            })
            .collect();
        let mut rows = vec![[[[0.0f32; HOURS]; 2]; 3]; LAT_ROWS];
        for (k, day) in solved.iter().enumerate() {
            let (row, ti, alb) = (k / 6, (k % 6) / 2, k % 2);
            rows[row][ti][alb].copy_from_slice(day);
        }
        ThermalTable { ls_deg, tau, rows, t_frost: crate::env::frost_point_k(P_DATUM) as f32 }
    }

    /// The temperature (K) of ground of an albedo and a thermal inertia at a latitude, at the hour angle `h` of the Sun there
    /// (radians, 0 at noon).
    pub fn at(&self, lat: f64, h: f64, albedo: f32, ti: f32) -> f32 {
        let gy = ((lat + 90.0) / LAT_STEP).clamp(0.0, (LAT_ROWS - 1) as f64);
        let y0 = (gy.floor() as usize).min(LAT_ROWS - 2);
        let fy = (gy - y0 as f64) as f32;
        let gh = (h + std::f64::consts::PI).rem_euclid(TAU) / TAU * HOURS as f64;
        let h0 = gh.floor() as usize % HOURS;
        let (h1, fh) = ((h0 + 1) % HOURS, (gh - gh.floor()) as f32);
        let lti = ti.clamp(TABLE_TI[0], TABLE_TI[2]).ln();
        let (i0, fi) = if lti <= TABLE_TI[1].ln() { (0, (lti - TABLE_TI[0].ln()) / (TABLE_TI[1].ln() - TABLE_TI[0].ln())) } else { (1, (lti - TABLE_TI[1].ln()) / (TABLE_TI[2].ln() - TABLE_TI[1].ln())) };
        let fa = ((albedo - TABLE_ALB[0]) / (TABLE_ALB[1] - TABLE_ALB[0])).clamp(-0.5, 1.5);
        let row = |y: usize| {
            let at_ti = |i: usize| {
                let day = |a: usize| lerp(self.rows[y][i][a][h0], self.rows[y][i][a][h1], fh);
                day(0) + (day(1) - day(0)) * fa
            };
            lerp(at_ti(i0), at_ti(i0 + 1), fi)
        };
        lerp(row(y0), row(y0 + 1), fy).max(self.t_frost)
    }
}

/// What the ground of Mars is made from: the finest source that has data for the size of a pixel there.
pub struct Ground<'a> {
    pub overview: Option<&'a Overview>,
    /// The maps of the whole planet at pixels between those of the windows and those of `overview` (`mid::Mid`).
    pub mid: Option<&'a Mid>,
    /// Windows of the global rasters: around the place the camera looks at closely, and around the rover.
    pub regions: Vec<&'a Region>,
    /// The 3D ground around the rover, for the closest looks.
    pub terrain: Option<&'a Terrain>,
    /// The ground models (the rover's, `terrain::Generator`) over those windows, for the pixels finer than `GEN_FP_M`: the 5 m
    /// imagery (CTX) where its tile is here, and the relief, the craters and the rocks that a rover would see there.
    pub gens: Vec<&'a Generator>,
}

/// Pixels finer than this (m) are shaded from a ground model (`Ground::gens`) rather than from the windows of the global
/// rasters (200 m) magnified: past 2 screen pixels per pixel of the data, the finer data is used.
pub const GEN_FP_M: f64 = 100.0;

mod samples;
use samples::{Point, Sample};

#[derive(Clone, Copy)]
enum Src<'a> {
    Terrain(&'a Terrain),
    Near(&'a Region),
    /// The elevation model and the colour mosaic at their own pixels over the far window (`Region::dem_beyond`).
    Wide(&'a Region),
    Far(&'a Region),
    /// A level of the maps of the whole planet.
    Mid(&'a Mid, usize),
    Overview(&'a Overview),
    Flat,
}

/// The pixels of the whole-planet picture (`Overview`, m): a picture of finer pixels takes a finer source.
const OVERVIEW_M: f64 = 7400.0;

/// Linear albedo from the 8-bit colour of the Viking mosaic, as the map shows it.
fn viking_albedo(c: [f32; 3]) -> [f32; 3] {
    let lin = |v: f32| (v / 255.0).clamp(0.0, 1.0).powi(2) * 1.12;
    [lin(c[0]), lin(c[1]), lin(c[2]) * 0.55]
}

const DEFAULT_ALBEDO: [f32; 3] = [0.25, 0.15, 0.09];

impl<'a> Ground<'a> {
    fn pick(&self, lon: f64, lat: f64, fp_m: f64) -> Src<'a> {
        if let Some((t, ..)) = self.surface(lon, lat, fp_m) {
            return Src::Terrain(t);
        }
        self.raster(lon, lat, fp_m)
    }

    fn surface(&self, lon: f64, lat: f64, fp: f64) -> Option<(&'a Terrain, &'a crate::terrain::Level, f64, f64)> {
        if fp > 25.0 { return None; }
        let t = self.terrain?;
        let limit = fp.max(crate::terrain::CELL0) * (1.0 + 1e-9);
        let levels = &t.levels[..t.levels.partition_point(|l| l.cell <= limit)];
        let last = levels.last()?;
        let reach = (last.ix0.abs() + last.iy0.abs() + 2 * last.n as i64) as f64 * last.cell;
        if (lat - t.gen.world.lat0).abs() * M_PER_DEG > reach { return None; }
        let (x, y) = t.gen.world.to_xy(lon, lat);
        Some((t, levels.iter().find(|l| l.covers(x, y))?, x, y))
    }

    fn raster(&self, lon: f64, lat: f64, fp_m: f64) -> Src<'a> {
        if fp_m <= 600.0 {
            if let Some(r) = self.regions.iter().find(|r| r.dem_near.contains(lon, lat)) {
                return Src::Near(r);
            }
        }
        // A 200 m window resolves more than the finest 412 m global level.
        if fp_m < crate::region::FAR_RES_M {
            if let Some(r) = self.regions.iter().find(|r| r.dem_wide.as_ref().is_some_and(|l| l.contains(lon, lat))) {
                return Src::Wide(r);
            }
        }
        if let Some(m) = self.mid.filter(|_| fp_m < OVERVIEW_M) {
            return Src::Mid(m, Mid::level_for(fp_m));
        }
        if fp_m <= 2500.0 {
            if let Some(r) = self.regions.iter().find(|r| r.dem_far.contains(lon, lat)) {
                return Src::Far(r);
            }
        }
        self.overview.map_or(Src::Flat, Src::Overview)
    }

    fn native_m(src: Src) -> f64 {
        match src {
            Src::Terrain(_) => 0.5,
            Src::Near(_) | Src::Wide(_) => 200.0,
            Src::Far(_) => 800.0,
            Src::Mid(_, level) => Mid::pixel_m(level),
            Src::Overview(_) => OVERVIEW_M,
            Src::Flat => 10_000.0,
        }
    }

    fn height(src: Src, lon: f64, lat: f64) -> f64 {
        let v = match src {
            Src::Terrain(t) => {
                let (x, y) = t.gen.world.to_xy(lon, lat);
                t.height(x, y)
            }
            Src::Near(r) => r.dem_near.sample(0, lon, lat),
            Src::Wide(r) => r.dem_beyond(lon, lat).sample(0, lon, lat),
            Src::Far(r) => r.dem_far.sample(0, lon, lat),
            Src::Mid(m, level) => m.elevation(level, lon, lat),
            Src::Overview(o) => o.elevation(lon, lat),
            Src::Flat => 0.0,
        };
        if v.is_finite() {
            v as f64
        } else {
            0.0
        }
    }

    fn albedo(&self, src: Src, lon: f64, lat: f64) -> [f32; 3] {
        let from_layer = |l: Option<&crate::region::Layer>| {
            let l = l?;
            let c = l.rgb(lon, lat);
            c.iter().all(|v| v.is_finite()).then(|| viking_albedo(c))
        };
        let found = match src {
            Src::Terrain(t) => {
                let (x, y) = t.gen.world.to_xy(lon, lat);
                Some(t.sample(x, y).albedo)
            }
            Src::Near(r) => from_layer(r.rgb_near.as_ref()),
            Src::Wide(r) => from_layer(r.rgb_beyond(lon, lat)),
            Src::Far(r) => from_layer(r.rgb_far.as_ref()),
            Src::Mid(m, level) => m.colour(level, lon, lat).map(viking_albedo),
            _ => None,
        };
        found.or_else(|| self.overview.and_then(|o| o.colour(lon, lat)).map(viking_albedo)).unwrap_or(DEFAULT_ALBEDO)
    }

    /// The brightness (0..1, as the map layers show it) of the daytime or the night-time infrared mosaic for a pixel `fp_m`
    /// wide, 0 without data: from the finest of its own sources that has data there for pixels of that size (the windows of
    /// the rover's ground and of the place looked at, then the whole-planet map), whatever the relief is made from.
    fn infrared(&self, fp_m: f64, night: bool, lon: f64, lat: f64) -> f32 {
        let pick = |r: &Region, near: bool| -> Option<f32> {
            let l = match (night, near) {
                (true, true) => r.night_near.as_ref(),
                (true, false) => r.night_far.as_ref(),
                (false, true) => r.day_near.as_ref(),
                (false, false) => r.day_far.as_ref(),
            }?;
            Some(l.sample(0, lon, lat)).filter(|v| v.is_finite() && l.contains(lon, lat))
        };
        let regions = || self.regions.iter().copied().chain(self.terrain.map(|t| &t.gen.region));
        let v = (fp_m <= 600.0)
            .then(|| regions().find_map(|r| pick(r, true)))
            .flatten()
            .or_else(|| self.mid.filter(|_| fp_m < OVERVIEW_M).and_then(|m| m.infrared(Mid::level_for(fp_m), night, lon, lat)))
            .or_else(|| (fp_m <= 2500.0).then(|| regions().find_map(|r| pick(r, false))).flatten())
            .or_else(|| self.overview.and_then(|o| o.infrared(night, lon, lat)));
        v.map_or(0.0, |v| ((v - 30.0) / 205.0).clamp(0.0, 1.0).powf(0.9))
    }

    /// The thermal inertia of the ground: from the 3D ground where it is used, else from its brightness (bright dust holds
    /// little heat, dark sand and rock more), as the terrain makes it.
    fn inertia(src: Src, lon: f64, lat: f64, alb: [f32; 3]) -> f32 {
        if let Src::Terrain(t) = src {
            let (x, y) = t.gen.world.to_xy(lon, lat);
            return t.sample(x, y).ti;
        }
        (420.0 - 1100.0 * (lum(alb) - 0.1)).clamp(40.0, 700.0)
    }

    /// The brightness detail of the 5 m imagery (CTX) at a pixel finer than `GEN_FP_M` that no ground model holds (past
    /// the 200 m window of each): its brightness over the pixel against that over 90 m, as the ground models take it
    /// (`Generator::cell`), for the albedo of the global maps there. None for a coarser pixel, where no tile is here, or
    /// without a ground model (whose store of the imagery it reads, every tile that is here).
    fn imagery_detail(&self, lon: f64, lat: f64, fp_m: f64, sm: &mut Option<Sampler<'a>>) -> Option<f32> {
        if fp_m > GEN_FP_M {
            return None;
        }
        let gen = *self.gens.first()?;
        let sm = sm.get_or_insert_with(|| gen.ctx.sampler());
        let v = sm.sample(lon, lat, fp_m.max(0.5))?;
        let ov = sm.sample(lon, lat, 90.0)?;
        Some((v / ov.max(8.0)).clamp(0.45, 2.1))
    }

    /// The ground of a pixel finer than `GEN_FP_M` from the first ground model whose 200 m window holds it (None for a
    /// coarser pixel, or a place none of them holds).
    fn close(&self, lon: f64, lat: f64, fp_m: f64, sm: &mut Option<Sampler<'a>>) -> Option<Point<'a>> {
        if fp_m > GEN_FP_M {
            return None;
        }
        // the rover's own ground model first, so that every camera shows its ground alike
        let gen = self.terrain.map(|t| &*t.gen).into_iter().chain(self.gens.iter().copied()).find(|g| within_near(g, lon, lat))?;
        let sm = sm.get_or_insert_with(|| gen.ctx.sampler());
        // A replacement window can straddle two lattice nodes. Keep the whole normal stencil in the hit's frame.
        let frame = crate::terrain::patch_frame(self.terrain.map(|t| &t.gen.world), lon, lat);
        let (x, y, north) = frame.projected_basis(lon, lat);
        let cell = fp_m.max(0.05);
        let (c, shade) = gen.point(&frame, x, y).shaded_cell(cell, sm);
        Some(Point { gen, frame, x, y, north, cell, height: c.h, rocky: c.mat == crate::terrain::MAT_ROCK, alb: c.rgb.map(|v| dec_albedo(v) * shade), ti: c.ti as f32 * 4.0 })
    }

    /// What a pixel `fp_m` wide shows of the rover's 3D ground at a hit (normal `n` east, north, up) beyond its cells there: a
    /// factor of the brightness and the normal with the relief that the cells leave out, as the rover's camera draws them
    /// (`Generator::detail`).
    fn terrain_detail(t: &'a Terrain, lon: f64, lat: f64, fp_m: f64, n: V3, sm: &mut Option<Sampler<'a>>) -> (f32, V3) {
        let (x, y) = t.gen.world.to_xy(lon, lat);
        let Some(cell) = t.levels.iter().find(|l| l.covers(x, y)).map(|l| l.cell) else { return (1.0, n) };
        let sm = sm.get_or_insert_with(|| t.gen.ctx.sampler());
        let nz = n.z.max(1e-3);
        let sub = t.gen.detail(x, y, cell, fp_m, n.x.hypot(n.y) / nz, sm);
        let (s, k) = t.gen.world.convergence(x, y).sin_cos();
        let (ge, gn) = (-sub.gx * k - sub.gy * s, sub.gx * s - sub.gy * k);
        (sub.shade, V3::new(n.x / nz + ge, n.y / nz + gn, 1.0).unit())
    }
}

/// The height of the ground (m) at a place, as a picture whose pixels are `fp_m` wide there draws it: from the finest source
/// that has data for pixels of that size (`Ground::pick`), as a ray of the picture meets it.
pub fn ground_height(ground: &Ground, lon: f64, lat: f64, fp_m: f64) -> f64 {
    Ground::height(ground.pick(lon, lat, fp_m), lon, lat)
}

/// Whether a place is within the 200 m part of a ground model's window, before its far part fades in (`Generator::cell`).
pub fn within_near(g: &Generator, lon: f64, lat: f64) -> bool {
    let r = &g.region;
    let dy = (lat - r.lat) * M_PER_DEG;
    let dx = wrap180(lon - r.lon) * M_PER_DEG * (0.5 * (lat + r.lat) * DEG).cos();
    dx.hypot(dy) < r.near_fade().0 && r.dem_near.contains(lon, lat)
}

/// Where a body-fixed point is: longitude, latitude (degrees) and its distance from the centre of Mars (km).
pub(crate) fn lonlat(q: V3) -> (f64, f64, f64) {
    let r = q.norm();
    let sin = q.z / r;
    let lat = if sin.abs() < 0.99 { sin.asin() } else { q.z.atan2((q.x * q.x + q.y * q.y).sqrt()) };
    (q.y.atan2(q.x) / DEG, lat / DEG, r)
}

/// The radius of the ground (km) at a place with a height (m).
fn ground_r(lat: f64, h_m: f64) -> f64 {
    (surface_radius(lat) + h_m) / 1000.0
}

/// The nearer meeting of the ray `p + d t` (d a unit vector) with a sphere of radius `r` round the centre, as the distances
/// at which it enters and leaves it; None when it misses it or it is wholly behind.
fn sphere(p: V3, d: V3, r: f64) -> Option<(f64, f64)> {
    let b = p.dot(d);
    let disc = b * b - (p.dot(p) - r * r);
    if disc < 0.0 {
        return None;
    }
    let s = disc.sqrt();
    let (t0, t1) = (-b - s, -b + s);
    (t1 > 0.0).then_some((t0.max(0.0), t1))
}

const SKY_BLOCK: usize = 32;

fn open_sky(fix: &Fix, e: &Enu, proj: &Projector) -> Vec<bool> {
    let r = fix.pos.norm();
    let top = MARS_A / 1000.0 + AIR_TOP_KM;
    if r <= top { return Vec::new(); }
    let nadir = e.local(-fix.pos).unit();
    let limb = (top / r).asin();
    let angle = proj.fwd.dot(nadir).clamp(-1.0, 1.0).acos();
    // The lens spans at most 1/f radians per pixel. Include the block's half diagonal in the limb.
    let margin = SKY_BLOCK as f64 * std::f64::consts::FRAC_1_SQRT_2 / proj.f;
    if angle + proj.corner_angle() <= limb + margin { return Vec::new(); }
    let limit = (limb + margin).min(std::f64::consts::PI).cos() - 1e-12;
    let cols = proj.w.div_ceil(SKY_BLOCK);
    (0..cols * proj.h.div_ceil(SKY_BLOCK)).map(|k| {
        let x = k % cols * SKY_BLOCK + SKY_BLOCK / 2;
        let y = k / cols * SKY_BLOCK + SKY_BLOCK / 2;
        nadir.dot(proj.dir(x as f64, y as f64)) < limit
    }).collect()
}

/// What a ray of a pixel meets.
#[derive(Clone, Copy)]
struct Cast {
    /// The ground: distance (km), place, height (m), the normal in the frame of the place (east, north, up), its frame and
    /// the size of a pixel there (m).
    hit: Option<GroundHit>,
    /// The ray misses the ground: how near it passes over it (km above the ellipsoid) and where.
    limb: Option<(f64, f64, f64, V3)>,
}

#[derive(Clone, Copy)]
struct GroundHit {
    t_km: f64,
    lon: f64,
    lat: f64,
    h_m: f64,
    n_local: [f32; 3],
    n_bf: V3,
    up: V3,
    fp_m: f64,
}

#[derive(Clone, Copy)]
enum Ray {
    Ground(GroundHit, [f32; 3], f32),
    Sky(Option<(f64, f64, f64, V3)>),
}

#[derive(PartialEq)]
struct Key {
    camera: OrbitCam,
    size: (usize, usize),
    scale: f64,
    observer: [V3; 4],
    maps: (Option<usize>, Option<usize>),
    regions: Vec<(usize, f64, f64)>,
    models: Vec<(usize, u64, u64)>,
}

struct Pass {
    key: Key,
    ground: crate::terrain::Stamp,
    pixels: Vec<Ray>,
}

#[derive(Default)]
pub(crate) struct RayCache(std::sync::Mutex<Option<crate::memcap::Cached<Pass>>>);

impl OrbitScene<'_> {
    fn rays(&self, cam: &OrbitCam, proj: &Projector, rays: &PixelRays, cancel: &crate::detail::Cancel) -> Option<Arc<Pass>> {
        let ground = &self.ground;
        let (w, h) = (proj.w, proj.h);
        let terrain = ground.terrain.filter(|_| !proj.detail.orbit_moving)?;
        let cache = &terrain.orbit_cache;
        let key = Key {
            camera: *cam, size: (w, h), scale: proj.detail.ground.scale,
            observer: [self.fix.pos, self.enu.e, self.enu.n, self.enu.u],
            maps: (ground.overview.map(|v| v as *const _ as usize), ground.mid.map(|v| v as *const _ as usize)),
            regions: ground.regions.iter().map(|&r| (r as *const _ as usize, r.lon, r.lat)).collect(),
            models: ground.gens.iter().map(|&g| (g as *const _ as usize, g.ctx.epoch(), g.ctx.recoveries())).collect(),
        };
        {
            let recent = cache.0.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(pass) = recent.as_ref().and_then(|v| v.get()) {
                if pass.key == key && pass.ground.matches(terrain) {
                    return Some(pass);
                }
            }
        }
        let stamp = terrain.stamp();
        let bytes = w * h * std::mem::size_of::<Ray>();
        let memory = crate::memcap::reserve(crate::memcap::Work::Frame, bytes);
        let pixels = (0..w * h).into_par_iter().map_init(|| None, |sm, k| {
            if cancel.stopped() { return Ray::Sky(None); }
            let (x, y) = ((k % w) as f64 + 0.5, (k / w) as f64 + 0.5);
            self.trace(self.to_bf(rays.dir(proj, k % w, k / w)), proj.footprint(x, y) * key.scale, sm)
        }).collect();
        cancel.check()?;
        let pass = Arc::new(Pass { key, ground: stamp, pixels });
        drop(memory);
        let kept = crate::memcap::Cached::new(&pass, bytes);
        *cache.0.lock().unwrap_or_else(|e| e.into_inner()) = Some(kept);
        Some(pass)
    }
}

/// The ray of a pixel against the ground: marched through the shell of the relief in steps that no hill of `SLOPE_GUARD`
/// can hide between, and the crossing found by halving.
fn cast(ground: &Ground, p: V3, d: V3, px_ang: f64) -> Cast {
    let r_top = MARS_A / 1000.0 + RELIEF_TOP_KM;
    let limb = || {
        let tc = -p.dot(d);
        if tc <= 0.0 {
            return None;
        }
        let c = p + d * tc;
        if c.dot(c) > (MARS_A / 1000.0 + AIR_TOP_KM + 1e-8).powi(2) { return None; }
        let (lon, lat, r) = lonlat(c);
        let z = r - surface_radius(lat) / 1000.0;
        (z < AIR_TOP_KM).then_some((z, lon, lat, c * (1.0 / r)))
    };
    let Some((t0, t1)) = sphere(p, d, r_top) else { return Cast { hit: None, limb: limb() } };
    let gap_at = |t: f64| {
        let q = p + d * t;
        let (lon, lat, r) = lonlat(q);
        let fp = px_ang * t * 1000.0;
        let h = match ground.surface(lon, lat, fp) {
            Some((_, lv, x, y)) => lv.height(x, y) as f64,
            None => Ground::height(ground.raster(lon, lat, fp), lon, lat),
        };
        let sin = q.z / r;
        let radius = MARS_A * MARS_B / (MARS_B * MARS_B + (MARS_A * MARS_A - MARS_B * MARS_B) * sin * sin).sqrt();
        (r - (radius + h) * 0.001, lon, lat, h, fp, r)
    };
    let (mut t, mut prev, mut above) = (t0, t0, 0.0);
    let mut hit = None;
    let centre = -p.dot(d);
    for _ in 0..MAX_MARCH {
        let sample = gap_at(t);
        let gap = sample.0;
        if gap <= 0.0 {
            let (mut a, mut b, mut below) = (prev, t, sample);
            // Keep the 1 mm bracket at grazing angles and across discontinuities.
            for i in 0..30 {
                if b - a < 1e-6 { break; }
                let secant = i < 6 && above > 0.0 && centre - b > 0.6 * r_top;
                let m = if secant { a + (b - a) * (above / (above - below.0)) } else { 0.5 * (a + b) };
                let z = gap_at(m);
                if secant && z.0.abs() < 1e-8 {
                    (b, below) = (m, z);
                    break;
                }
                if z.0 > 0.0 {
                    (a, above) = (m, z.0);
                } else {
                    (b, below) = (m, z);
                }
            }
            hit = Some((b, below));
            break;
        }
        above = gap;
        let mu = (centre - t) / sample.5;
        let fp_km = px_ang * t;
        let step = (gap / (mu.max(0.0) + SLOPE_GUARD * (1.0 - mu * mu).max(0.0).sqrt())).max(0.5 * fp_km).max(1e-5);
        prev = t;
        t += step;
        if t > t1 {
            break;
        }
    }
    let Some((t, (_, lon, lat, h, fp, _))) = hit else { return Cast { hit: None, limb: limb() } };
    let up = (p + d * t).unit();
    Cast { hit: Some(GroundHit { t_km: t, lon, lat, h_m: h, n_local: [0.0, 0.0, 1.0], n_bf: up, up, fp_m: fp }), limb: None }
}

fn surface_normal(src: Src, g: &GroundHit) -> V3 {
    let (lon, lat, fp) = (g.lon, g.lat, g.fp_m);
    let dm = fp.max(Ground::native_m(src));
    let (dl, dp) = (dm / (M_PER_DEG * (lat * DEG).cos().abs().max(0.02)), dm / M_PER_DEG);
    let hx = (Ground::height(src, lon + dl, lat) - Ground::height(src, lon - dl, lat)) / (2.0 * dm);
    let hy = (Ground::height(src, lon, (lat + dp).min(90.0)) - Ground::height(src, lon, (lat - dp).max(-90.0))) / (2.0 * dm);
    V3::new(-hx, -hy, 1.0).unit()
}

/// How a camera band sees the ground and the air: the albedo of the ground in it, and how much more or less the dust, the
/// clouds and the gas of the air show in it than in visible light.
#[derive(Clone, Copy)]
struct Look {
    mode: CamMode,
    sun_lon: f64,
    dust: f64,
    cloud: f32,
    gas: f32,
}

impl Look {
    fn of(mode: CamMode, sun: V3) -> Look {
        let sun_lon = sun.y.atan2(sun.x) / DEG;
        match mode {
            CamMode::Nir => Look { mode, sun_lon, dust: 0.5, cloud: 0.6, gas: 0.2 },
            CamMode::Uv => Look { mode, sun_lon, dust: 1.8, cloud: 1.6, gas: 6.0 },
            _ => Look { mode, sun_lon, dust: 1.0, cloud: 1.0, gas: 1.0 },
        }
    }

    fn albedo(&self, a: [f32; 3]) -> [f32; 3] {
        match self.mode {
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

    /// Radiance (cd/m^2) in this band of a colour of the air or of a cloud.
    fn colour(&self, c: Rgb) -> Rgb {
        match self.mode {
            CamMode::Nir => {
                let y = lum(c) * 0.9;
                [y, y, y]
            }
            CamMode::Uv => {
                let y = lum(c) * 0.7;
                [y * 0.8, y * 0.9, y]
            }
            _ => c,
        }
    }
}

const DUST_COL: Rgb = [0.95, 0.68, 0.46];
const ICE_COL: Rgb = [0.80, 0.86, 1.0];
const GAS_COL: Rgb = [0.25, 0.45, 1.0];
/// The optical depth of the gas of the air straight down at the datum in visible light (Rayleigh scattering, tiny on Mars).
const GAS_TAU: f64 = 0.006;
const CLOUD_COL: Rgb = [1.0, 0.98, 0.96];

/// Everything that the picture of an orbiter is made from.
pub struct OrbitScene<'a> {
    pub fix: &'a Fix,
    /// The frame of the place under the orbiter (east, north, up): the camera turns in it, as the rover's in its own.
    pub enu: Enu,
    /// The sky of open space at the orbiter (`SkyModel::space`), in that frame.
    pub sky: &'a SkyModel,
    pub stars: Option<&'a StarCatalog>,
    pub milky: Option<&'a MilkyWay>,
    pub bodies: Option<&'a Library>,
    /// The other vehicles in view (the other relay orbiter, the rover), drawn as black spheres (`render::draw_crafts`).
    pub crafts: Vec<Craft>,
    pub ground: Ground<'a>,
    pub weather: &'a Weather,
    pub thermal: &'a ThermalTable,
    pub seed: u32,
}

/// The camera of an orbiter: where it looks in the frame of the place under it (azimuth clockwise from north, elevation up
/// from the horizontal, -90 straight down) and its horizontal field of view (radians).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OrbitCam {
    pub yaw: f64,
    pub pitch: f64,
    pub fov: f64,
    /// The turn of the picture about the line of sight (radians, `Projector::rolled`).
    pub roll: f64,
}

/// The value of a pixel: the ground's (`ground`), or the glow of the air in front of the sky and how much of the sky it
/// lets through.
#[derive(Clone, Copy)]
struct Px<const N: usize> {
    v: [Rgb; N],
    ground: bool,
    trans: [f32; N],
    depth: f32,
    /// Luminance of the ground in visible light (cd/m^2), for the exposure.
    seen: f32,
    h: f32,
    /// The normal of the ground in the frame of its place (east, north, up).
    n: [f32; 3],
    lit: bool,
}

impl<const N: usize> Px<N> {
    const OPEN: Self = Self { v: [[0.0; 3]; N], ground: false, trans: [1.0; N], depth: f32::INFINITY, seen: 0.0, h: 0.0, n: [0.0, 0.0, 1.0], lit: false };
}

impl<'a> OrbitScene<'a> {
    fn to_bf(&self, d: V3) -> V3 {
        (self.enu.e * d.x + self.enu.n * d.y + self.enu.u * d.z).unit()
    }

    fn e_top(&self) -> f64 {
        self.sky.e_top as f64
    }

    /// Light falling on the ground of a hit (lux): the Sun through the dust, the glow of the dusty sky, and twilight past the
    /// terminator; and how high the Sun is there.
    fn ground_light(&self, g: &GroundHit, tau: f64, look: &Look) -> (f64, f64, f64) {
        let s = self.fix.sun;
        let mu_flat = g.up.dot(s);
        let mu = g.n_bf.dot(s);
        let e = self.e_top();
        let up = smoothstep(-0.02, 0.03, mu_flat as f32) as f64;
        let direct = e * mu.max(0.0) * up * (-0.4 * tau * look.dust / mu_flat.max(0.05)).exp();
        let sky = e * mu_flat.max(0.0) * (0.08 + 0.3 * (1.0 - (-tau * look.dust / 1.1).exp()));
        // what the dusty air scatters past the terminator (`env::flux_down`)
        let twilight = if mu_flat <= 0.05 { 12.0 * crate::sky::LM_PER_W * (mu_flat.min(0.0) * 25.0).exp() * (-0.1 * tau).exp() } else { 0.0 };
        (direct, sky + twilight, mu_flat)
    }

    /// The radiance of the ground of a hit seen from the orbiter in a band, after the air and the clouds in between.
    fn light_ground(&self, g: &GroundHit, d: V3, alb: [f32; 3], look: &Look, w: [f32; 4], cloud: Option<(f32, f32)>) -> Rgb {
        let tau = w[0] as f64;
        let (direct, diffuse, mu_flat) = self.ground_light(g, tau, look);
        let sun_col = mix3(tint(1.0, 0.62, 0.36), tint(1.0, 0.93, 0.84), smoothstep(0.0, 0.5, mu_flat as f32));
        let sky_col = tint(1.0, 0.74, 0.50);
        let alb = look.albedo(alb);
        let mut l = [0.0f32; 3];
        for c in 0..3 {
            l[c] = alb[c] / std::f32::consts::PI * (direct as f32 * sun_col[c] + diffuse as f32 * sky_col[c]);
        }
        // the air between the ground and space: it dims the ground the more the more slanting the view, and glows where the Sun
        // lights it (none in a view without air, `SkyModel::without_air`)
        if self.sky.clear {
            return l;
        }
        let mu_v = (-d.dot(g.up)).max(0.05);
        let t_dust = (-tau * look.dust * 0.6 / mu_v).exp() as f32;
        let t_gas = (-GAS_TAU * look.gas as f64 / mu_v).exp() as f32;
        let lit_air = smoothstep(-0.15, 0.2, mu_flat as f32);
        let e = self.e_top() as f32 / std::f32::consts::PI * lit_air;
        let dust = look.colour(DUST_COL);
        let gas = look.colour(GAS_COL);
        for c in 0..3 {
            l[c] = l[c] * t_dust * t_gas + e * (0.18 * dust[c] * (1.0 - t_dust) + 0.5 * gas[c] * (1.0 - t_gas));
        }
        let Some((dens, light)) = cloud else { return l; };
        let tc = (w[2] * look.cloud * dens) as f64;
        let trans = (-tc / mu_v.max(0.1)).exp() as f32;
        let lc = look.colour(CLOUD_COL);
        [0, 1, 2].map(|c| l[c] * trans + lc[c] * light * (1.0 - trans))
    }

    /// The clouds over a hit: a patchy layer at their height above the ground, its pattern drawn on the sphere, lit by the Sun
    /// at that height (they shine a little after sunset below them).
    fn cloud(&self, t_ground: f64, d: V3, w: [f32; 4]) -> Option<(f32, f32)> {
        let (cover, ctau, base) = (w[1], w[2], w[3] as f64);
        if cover < 0.01 || ctau < 0.005 {
            return None;
        }
        let p = self.fix.pos;
        let rc = MARS_A / 1000.0 + base / 1000.0;
        let t_c = sphere(p, d, rc).map_or(t_ground, |(t0, _)| t0.min(t_ground));
        let q = p + d * t_c;
        let u = q.unit();
        let dens = self.cloud_density(u, cover);
        if dens <= 0.0 {
            return None;
        }
        let mu = u.dot(self.fix.sun);
        let lit = smoothstep(-0.12, 0.08, mu as f32) * (0.15 + 0.85 * (mu.max(0.0) as f32).sqrt());
        let k = self.e_top() as f32 / std::f32::consts::PI * 0.62 * lit;
        Some((dens, k))
    }

    /// How much of the cloud cover is at a point of the sphere (0..1): a pattern of patches of a few tens to a few hundred km,
    /// thicker where the cover is greater.
    fn cloud_density(&self, u: V3, cover: f32) -> f32 {
        let s = 3389.5 / 140.0;
        let seed = self.seed;
        let n = 0.5 * (fbm(u.x * s, u.y * s, 5, 0.55, seed ^ 0xC10D) + fbm(u.y * s + 31.7, u.z * s - 7.3, 5, 0.55, seed ^ 0xC10E));
        let n = 0.5 + 0.5 * n;
        let thr = 1.0 - cover * 1.05;
        smoothstep(thr, thr + 0.3, n)
    }

    /// The glow of the air over the limb, for a ray that passes over the ground at the height `z` (km) at the place `up`, and
    /// how much of what lies behind it gets through: dust thinning out with its scale height, the thin high haze of ice and the
    /// gas, lit by the Sun at that place (and a little beyond the terminator, where the high air still sees it).
    fn limb_glow(&self, z: f64, tau: f32, up: V3, look: &Look) -> (Rgb, f32, f64) {
        let tau0 = tau as f64 * look.dust;
        let tau_dust = tau0 * GRAZE * (-z / DUST_H_KM).exp();
        let tau_ice = ICE_HAZE_TAU * (-((z - ICE_HAZE_KM) / ICE_HAZE_W_KM).powi(2)).exp() * look.cloud as f64;
        let tau_gas = GAS_TAU * look.gas as f64 * GRAZE * (-z / DUST_H_KM).exp();
        let mu = up.dot(self.fix.sun);
        let lit = smoothstep(-0.25, 0.05, mu as f32);
        let e = self.e_top() as f32 / std::f32::consts::PI * 0.35 * lit;
        let (dust, ice, gas) = (look.colour(DUST_COL), look.colour(ICE_COL), look.colour(GAS_COL));
        let a = |t: f64| (1.0 - (-t).exp()) as f32;
        let glow = [0, 1, 2].map(|c| e * (dust[c] * a(tau_dust) + ice[c] * a(tau_ice) + gas[c] * a(tau_gas)));
        (glow, (-(tau_dust + tau_ice + tau_gas)).exp() as f32, tau_dust + tau_ice)
    }

    /// The temperature (K) of the ground of a hit for the thermal camera, through the clouds (cold ice).
    fn temperature(&self, g: &GroundHit, alb: [f32; 3], ti: f32, d: V3, look: &Look, w: [f32; 4]) -> f32 {
        let s = self.fix.sun;
        let hour = (crate::astro::local_hours(look.sun_lon, g.lon) - 12.0) * TAU / 24.0;
        let a = (lum(alb) * 1.15).clamp(0.05, 0.45);
        let t0 = self.thermal.at(g.lat, hour, a, ti);
        // slopes that face the Sun are warmer by day, those turned away cooler, as much as the Sun warms the ground: flat ground
        // keeps the temperature of the table, and the slopes fade into it towards the terminator
        let mu_flat = g.up.dot(s);
        let t = if mu_flat > 0.0 {
            let q = (g.n_bf.dot(s).max(0.0) / mu_flat.max(1e-3)).clamp(0.0, 1.6) as f32;
            let base = self.thermal.t_frost.max(t0 - 60.0);
            let sloped = base + (t0 - base) * (0.35 + 0.65 * q);
            lerp(t0, sloped, smoothstep(0.0, SLOPE_SUN_MU, mu_flat as f32))
        } else {
            t0
        };
        let thermal = matches!(look.mode, CamMode::Thermal | CamMode::ThermalTriple);
        // Other bands only need frost, and the cloud mix stays between t and 175 K.
        if self.sky.clear || w[2] == 0.0 || (!thermal && t.min(175.0) > self.thermal.t_frost + 4.1) {
            return t.max(self.thermal.t_frost);
        }
        let u = (self.fix.pos + d * g.t_km).unit();
        let dens = self.cloud_density(u, w[1]);
        let e = 1.0 - (-(w[2] * dens) as f64 * 0.5).exp() as f32;
        lerp(t, 175.0, e).max(self.thermal.t_frost)
    }

    /// How much of the ground of a hit is under frost of CO2: where the ground is held at the frost point, with patches at
    /// the edge.
    fn frost(&self, g: &GroundHit, t: f32) -> f32 {
        let f = smoothstep(self.thermal.t_frost + 4.0, self.thermal.t_frost + 0.5, t);
        if f <= 0.0 || f >= 1.0 {
            return f;
        }
        let u = g.up * (3389.5 / 60.0);
        let n = 0.5 + 0.5 * fbm(u.x + u.z, u.y - u.z, 4, 0.5, self.seed ^ 0xF205);
        smoothstep(1.0 - f - 0.15, 1.0 - f + 0.15, n)
    }

    fn trace(&self, d: V3, px_ang: f64, sm: &mut Option<Sampler<'a>>) -> Ray {
        self.sample(d, px_ang, sm).resolve(sm, None)
    }

    fn sample(&self, d: V3, px_ang: f64, sm: &mut Option<Sampler<'a>>) -> Sample<'a> {
        let c = cast(&self.ground, self.fix.pos, d, px_ang);
        let Some(mut g) = c.hit else { return Sample::Ready(Ray::Sky(c.limb)) };
        let src = self.ground.pick(g.lon, g.lat, g.fp_m);
        if !matches!(src, Src::Terrain(_)) {
            if let Some(point) = self.ground.close(g.lon, g.lat, g.fp_m, sm) {
                return Sample::Near(g, point);
            }
        }
        let mut alb = self.ground.albedo(src, g.lon, g.lat);
        let mut n = surface_normal(src, &g);
        if let Src::Terrain(t) = src {
            let (shade, fine) = Ground::terrain_detail(t, g.lon, g.lat, g.fp_m, n, sm);
            n = fine;
            alb = alb.map(|a| a * shade);
        } else if let Some(d) = self.ground.imagery_detail(g.lon, g.lat, g.fp_m, sm) {
            alb = alb.map(|a| a * d);
        }
        g.set_normal(n);
        Sample::Ready(Ray::Ground(g, alb, Ground::inertia(src, g.lon, g.lat, alb)))
    }

    fn pixel<const N: usize>(&self, proj: &Projector, rays: &PixelRays, k: usize, cached: Option<Ray>, looks: &[Look; N], sm: &mut Option<Sampler<'a>>) -> Px<N> {
        let (x, y) = ((k % proj.w) as f64 + 0.5, (k / proj.w) as f64 + 0.5);
        let dl = rays.dir(proj, k % proj.w, k / proj.w);
        let d = self.to_bf(dl);
        let ray = cached.unwrap_or_else(|| self.trace(d, proj.footprint(x, y) * proj.detail.ground.scale, sm));
        let centre = N / 2;
        let look = &looks[centre];
        let mode = look.mode;
        if let Ray::Ground(g, alb0, ti) = ray {
            let (w, temp, fr) = if mode.is_analysis() || mode == CamMode::Lidar {
                ([0.0; 4], 0.0, 0.0)
            } else {
                let w = self.weather.at(g.lon, g.lat);
                let temp = self.temperature(&g, alb0, ti, d, look, w);
                (w, temp, self.frost(&g, temp))
            };
            let alb = if fr > 0.0 { mix3(alb0, crate::polar::FROST_RGB, fr) } else { alb0 };
            let depth = (g.t_km * 1000.0) as f32;
            let cloud = if mode.is_light() && !self.sky.clear { self.cloud(g.t_km, d, w) } else { None };
            let v = looks.map(|look| match look.mode {
                CamMode::Thermal => [temp, 0.0, 0.0],
                CamMode::ThermalTriple => [temp, self.ground.infrared(g.fp_m, false, g.lon, g.lat), self.ground.infrared(g.fp_m, true, g.lon, g.lat)],
                CamMode::Radar => {
                    let cos_i = (-g.n_bf.dot(d)).max(0.02) as f32;
                    let rock = ((ti - 300.0) / 400.0).clamp(0.0, 1.0) * 0.6;
                    let rough = 0.12 + (1.0 - g.n_local[2]).min(0.3) * 2.0;
                    let ice = if fr > 0.5 { 0.6 } else { 0.0 };
                    [(rough + 1.6 * rock) * cos_i.powf(1.2) + 0.8 * rock * rock + ice, 0.0, 0.0]
                }
                CamMode::Lidar => [g.t_km as f32, (-g.n_bf.dot(d)).max(0.0) as f32, 0.0],
                CamMode::Elevation3d | CamMode::Slope3d => [g.h_m as f32, g.n_local[2], 0.0],
                _ => self.light_ground(&g, d, alb, &look, w, cloud),
            });
            let seen = if mode.is_light() { lum(v[centre]) } else { 0.0 };
            let lit = g.up.dot(self.fix.sun) > 0.0;
            return Px { v, ground: true, trans: [0.0; N], depth, seen, h: g.h_m as f32, n: g.n_local, lit };
        }
        let limb = match ray {
            Ray::Sky(Some((z, lon, lat, up))) if !self.sky.clear => Some((z, self.weather.at(lon, lat)[0], up)),
            _ => None,
        };
        let mut sky = Px::OPEN;
        for (i, look) in looks.iter().enumerate() {
            let (glow, trans, tau) = match limb {
                Some((z, tau, up)) => self.limb_glow(z, tau, up, look),
                None => ([0.0; 3], 1.0, 0.0),
            };
            let colour = match look.mode {
                // cold space, and the air over the limb a little warmer
                CamMode::Thermal | CamMode::ThermalTriple => [3.0 + 160.0 * (1.0 - (-0.3 * tau).exp() as f32), 0.0, 0.0],
                CamMode::Radar | CamMode::Lidar => [0.0, 0.0, -1.0],
                CamMode::Elevation3d | CamMode::Slope3d => analysis_sky(dl),
                _ => glow,
            };
            sky.v[i] = colour;
            sky.trans[i] = trans;
            if i == centre && mode.is_light() { sky.seen = lum(glow); }
        }
        sky
    }

    fn moving<const N: usize>(&self, proj: &Projector, rays: &PixelRays, grid: &crate::detail::Grid, looks: &[Look; N], cancel: &crate::detail::Cancel) -> Vec<Px<N>> {
        let n = grid.len();
        let _memory = crate::memcap::reserve(crate::memcap::Work::Frame, n * std::mem::size_of::<Px<N>>());
        let samples: Vec<_> = (0..n).into_par_iter().map_init(|| None, |sm, i| {
            if cancel.stopped() { return Px::OPEN; }
            self.pixel(proj, rays, grid.index(i), None, looks, sm)
        }).collect();
        (0..proj.w * proj.h).into_par_iter().map_init(|| None, |sm, k| {
            if cancel.stopped() { return Px::OPEN; }
            let (idx, blend) = grid.corners(k);
            if let Some(corner) = blend.knot() { return samples[idx[corner]]; }
            let px = idx.map(|i| samples[i]);
            let base = px[0];
            if px.iter().any(|a| a.ground != base.ground || a.lit != base.lit || (a.ground && (a.depth - base.depth).abs() > 0.02 * base.depth)) {
                return self.pixel(proj, rays, k, None, looks, sm);
            }
            Px {
                v: std::array::from_fn(|b| std::array::from_fn(|c| blend.mix(px.map(|p| p.v[b][c])))),
                ground: base.ground, trans: std::array::from_fn(|b| blend.mix(px.map(|p| p.trans[b]))),
                depth: if base.ground { blend.mix(px.map(|p| p.depth)) } else { f32::INFINITY },
                seen: blend.mix(px.map(|p| p.seen)), h: blend.mix(px.map(|p| p.h)),
                n: std::array::from_fn(|c| blend.mix(px.map(|p| p.n[c]))), lit: base.lit,
            }
        }).collect()
    }

    /// Whether Mars hides what lies at `dist_km` from the orbiter in the direction `d` (east, north, up).
    pub fn hidden(&self, d: V3, dist_km: f64) -> bool {
        hidden_from(self.fix.pos, self.to_bf(d), dist_km)
    }
}

/// The mean radius of Mars (km), as the radio links take it.
const MARS_MEAN_RADIUS_KM: f64 = 3389.5;

/// Whether Mars (a sphere of its mean radius) is in the way from `p` (body-fixed, km) along the unit vector `d` to what lies at
/// `dist_km`.
pub fn hidden_from(p: V3, d: V3, dist_km: f64) -> bool {
    match sphere(p, d, MARS_MEAN_RADIUS_KM) {
        Some((t0, _)) => t0 > 0.0 && t0 < dist_km,
        None => false,
    }
}

/// Distances (km) of the bodies of a space sky that are near enough for Mars to stand behind them (its moons); the others are
/// as good as infinitely far.
fn body_dist(sky: &SkyModel, name: &str) -> f64 {
    sky.globes.iter().find(|g| g.name == name).map_or(f64::INFINITY, |g| g.dist_km)
}

/// The bodies of the sky that an orbiter sees (not behind Mars): the other vehicles in view (`crafts`, from `other_orbiter`
/// and `rover_craft`) first, then the Sun, the lit moons, the planets and the smaller bodies, then the named stars and the
/// deep sky.
pub fn visible_bodies(sky: &SkyModel, fix: &Fix, e: &Enu, crafts: &[Craft], cat: Option<&StarCatalog>) -> Vec<SkyBody> {
    let to_bf = |d: V3| (e.e * d.x + e.n * d.y + e.u * d.z).unit();
    let mut v: Vec<SkyBody> = sky.all_bodies(crafts).into_iter().filter(|b| b.range_km.is_some() || !hidden_from(fix.pos, to_bf(b.dir), body_dist(sky, b.name))).collect();
    if let Some(cat) = cat {
        v.extend(sky.named_all(cat).into_iter().filter(|b| !hidden_from(fix.pos, to_bf(b.dir), f64::INFINITY)));
    }
    v
}

/// The other relay orbiter seen from one at `fix`: where it is (in the frame `e`) and how far, lit or in the shadow of Mars;
/// None behind Mars.
pub fn other_orbiter(fix: &Fix, other: &Fix, e: &Enu, other_is_polar: bool) -> Option<Craft> {
    let rel = other.pos - fix.pos;
    let range_km = rel.norm();
    if hidden_from(fix.pos, rel.unit(), range_km) {
        return None;
    }
    Some(Craft { name: if other_is_polar { RELAY2_NAME } else { RELAY_NAME }, dir: e.local(rel.unit()), range_km })
}

/// The rover seen from the orbiter at `fix` (frame `e`): its sphere sits on the ground at its place (longitude, latitude,
/// the height of the ground there in m). None when the orbiter is below its horizon.
pub fn rover_craft(fix: &Fix, e: &Enu, lon: f64, lat: f64, ground_m: f64) -> Option<Craft> {
    let q = enu(lon, lat).u * ground_r(lat, ground_m + CRAFT_RADIUS_M);
    if (fix.pos - q).dot(q.unit()) <= 0.0 {
        return None;
    }
    let rel = q - fix.pos;
    Some(Craft { name: ROVER_NAME, dir: e.local(rel.unit()), range_km: rel.norm() })
}

/// Where a place on the ground (longitude, latitude, height in m) is in a picture of `w` x `h` of the camera `cam` of the orbiter
/// at `fix` (frame `e`), and how far it is (km): None when it is on the far side of Mars or out of the picture.
pub fn project_ground(fix: &Fix, e: &Enu, cam: &OrbitCam, w: usize, h: usize, lon: f64, lat: f64, h_m: f64) -> Option<(f64, f64, f64)> {
    let proj = Projector::new(cam.yaw, cam.pitch, cam.fov, w, h).rolled(cam.roll);
    project_site(fix.pos, e, &proj, lon, lat, h_m)
}

pub(crate) fn project_site(pos: V3, e: &Enu, proj: &Projector, lon: f64, lat: f64, h_m: f64) -> Option<(f64, f64, f64)> {
    let q = enu(lon, lat).u * ground_r(lat, h_m);
    let rel = q - pos;
    if (pos - q).dot(q.unit()) <= 0.0 {
        return None;
    }
    let (x, y) = proj.project(e.local(rel.unit()))?;
    (x >= 0.0 && y >= 0.0 && x < proj.w as f64 && y < proj.h as f64).then_some((x, y, rel.norm()))
}

/// Where the middle of the picture of `cam` (`w` pixels wide) meets the ground of the global map, and the size of a pixel
/// there (m): None when it looks past Mars.
pub fn aim(fix: &Fix, e: &Enu, cam: &OrbitCam, w: usize, overview: Option<&Overview>) -> Option<(f64, f64, f64)> {
    let proj = Projector::new(cam.yaw, cam.pitch, cam.fov, w.max(1), 1).rolled(cam.roll);
    let dl = proj.dir(w.max(1) as f64 / 2.0, 0.5);
    let d = (e.e * dl.x + e.n * dl.y + e.u * dl.z).unit();
    let ground = Ground { overview, mid: None, regions: Vec::new(), terrain: None, gens: Vec::new() };
    cast(&ground, fix.pos, d, 1.0 / proj.f).hit.map(|g| (g.lon, g.lat, g.fp_m))
}

/// The rays along each side of the border of a picture that `footprint` casts for the map.
pub const FOOTPRINT_PER_SIDE: usize = 8;

/// The outline on the ground of the picture of `cam` (`w` x `h`) of the orbiter at `fix` (frame `e`), for the map: where the rays
/// along the border of the picture meet the global map, `per_side` of them on each side, clockwise from the top left corner.
/// A ray that passes Mars gives the place under its closest approach, on the limb (false: the picture shows the sky there);
/// a ray that points away from Mars gives nothing.
pub fn footprint(fix: &Fix, e: &Enu, cam: &OrbitCam, w: usize, h: usize, per_side: usize, overview: Option<&Overview>) -> Vec<(f64, f64, bool)> {
    let (w, h, n) = (w.max(1), h.max(1), per_side.max(1));
    let proj = Projector::new(cam.yaw, cam.pitch, cam.fov, w, h).rolled(cam.roll);
    let ground = Ground { overview, mid: None, regions: Vec::new(), terrain: None, gens: Vec::new() };
    let px_ang = (cam.fov / w as f64).max(1e-9);
    let (wf, hf) = (w as f64, h as f64);
    let border = (0..n)
        .map(|i| (wf * i as f64 / n as f64, 0.0))
        .chain((0..n).map(|i| (wf, hf * i as f64 / n as f64)))
        .chain((0..n).map(|i| (wf - wf * i as f64 / n as f64, hf)))
        .chain((0..n).map(|i| (0.0, hf - hf * i as f64 / n as f64)));
    border
        .filter_map(|(x, y)| {
            let dl = proj.dir(x, y);
            let d = (e.e * dl.x + e.n * dl.y + e.u * dl.z).unit();
            if let Some(g) = cast(&ground, fix.pos, d, px_ang).hit {
                return Some((g.lon, g.lat, true));
            }
            let tc = -fix.pos.dot(d);
            (tc > 0.0).then(|| {
                let (lon, lat, _) = lonlat(fix.pos + d * tc);
                (lon, lat, false)
            })
        })
        .collect()
}

/// Where the rays of a grid of `per_side` + 1 by `per_side` + 1 points over the picture of `cam` (`w` x `h`, its border
/// included) meet the ground of the global map, and the size of a pixel there (m): longitude, latitude, size. The rays
/// that miss Mars give nothing.
pub fn ground_grid(fix: &Fix, e: &Enu, cam: &OrbitCam, w: usize, h: usize, per_side: usize, overview: Option<&Overview>) -> Vec<(f64, f64, f64)> {
    let (w, h, n) = (w.max(1), h.max(1), per_side.max(1));
    let proj = Projector::new(cam.yaw, cam.pitch, cam.fov, w, h).rolled(cam.roll);
    let ground = Ground { overview, mid: None, regions: Vec::new(), terrain: None, gens: Vec::new() };
    (0..(n + 1) * (n + 1))
        .filter_map(|k| {
            let (x, y) = (w as f64 * (k % (n + 1)) as f64 / n as f64, h as f64 * (k / (n + 1)) as f64 / n as f64);
            let dl = proj.dir(x, y);
            let px_ang = proj.footprint(x, y);
            let d = (e.e * dl.x + e.n * dl.y + e.u * dl.z).unit();
            cast(&ground, fix.pos, d, px_ang).hit.map(|g| (g.lon, g.lat, g.fp_m))
        })
        .collect()
}

/// The value at the given quantile of the finite values of a list (0 when there are none).
fn quantile(v: &mut [f32], q: f64) -> f32 {
    if v.is_empty() {
        return 0.0;
    }
    let k = ((v.len() - 1) as f64 * q).round() as usize;
    v.select_nth_unstable_by(k, f32::total_cmp);
    v[k]
}

fn ground_exposure<const N: usize>(main: &[Px<N>], set: &Settings, space: f32) -> f32 {
    if !set.mode.is_light() { return space; }
    let boost = if set.mode == CamMode::LowLight { 4.0 } else { 1.0 };
    let threshold = if set.two_exposures { 2000 } else { 50 };
    let mut levels: Vec<f32> = main.par_iter().filter(|p| p.ground && p.lit && p.seen > 1e-3).map(|p| p.seen).collect();
    if levels.len() * threshold >= main.len() {
        return (0.3 / quantile(&mut levels, 0.7).max(1e-6)) * boost;
    }
    levels.clear();
    levels.par_extend(main.par_iter().filter(|p| p.ground && p.seen > 0.0).map(|p| p.seen));
    let twilight = levels.len() * threshold >= main.len();
    let mut gain = if twilight { space.min((0.3 / quantile(&mut levels, 0.7).max(1e-9)) * boost) } else { space };
    if !set.two_exposures || !twilight {
        let peak = main.par_iter().filter(|p| !p.ground && p.seen > 1e-4).map(|p| p.seen).reduce(|| 0.0, f32::max);
        if peak > 0.0 { gain = gain.min(0.6 / peak); }
    }
    gain
}

/// Renders the picture of an orbiter's camera.
pub fn render(scene: &OrbitScene, cam: &OrbitCam, set: &Settings) -> Image {
    render_detail(scene, cam, set, crate::detail::Detail::default())
}

pub(crate) fn render_detail(scene: &OrbitScene, cam: &OrbitCam, set: &Settings, detail: crate::detail::Detail) -> Image {
    render_live(scene, cam, set, detail, &crate::detail::Cancel::default()).expect("uninterrupted camera").0
}

pub(crate) fn render_live(scene: &OrbitScene, cam: &OrbitCam, set: &Settings, detail: crate::detail::Detail, cancel: &crate::detail::Cancel) -> Option<(Image, Centre)> {
    cancel.check()?;
    let (w, h) = (set.w, set.h);
    let mut proj = Projector::new(cam.yaw, cam.pitch, cam.fov, w, h).rolled(cam.roll);
    proj.detail = detail;
    let image = if set.mode == CamMode::Multispectrum {
        render_bands(scene, cam, set, proj, [CamMode::Nir, CamMode::Visible, CamMode::Uv], cancel)
    } else {
        render_bands(scene, cam, set, proj, [set.mode], cancel)
    }?;
    let depth = if image.centre_pixels().iter().all(|&k| image.depth[k].is_finite()) {
        cast(&scene.ground, scene.fix.pos, scene.to_bf(proj.fwd), detail.ground.scale / proj.f).hit.map(|hit| hit.t_km * 1000.0)
    } else { None };
    Some((image, Centre { depth, object: None }))
}

fn render_bands<const N: usize>(scene: &OrbitScene, cam: &OrbitCam, set: &Settings, proj: Projector, modes: [CamMode; N], cancel: &crate::detail::Cancel) -> Option<Image> {
    let rays = scene.ground.terrain.map_or_else(Default::default, |t| t.camera_cache.pixel_rays(&proj));
    let (w, h) = (proj.w, proj.h);
    let sky = scene.sky;
    let looks = modes.map(|m| Look::of(m, scene.fix.sun));
    let _frame = crate::memcap::reserve(crate::memcap::Work::Frame, w * h * (std::mem::size_of::<Px<N>>() + 40));
    let mut main = if let Some(grid) = crate::detail::Grid::moving(w, h, proj.detail.ground.scale) {
        scene.moving(&proj, &rays, &grid, &looks, cancel)
    } else if !proj.detail.exact && scene.close_grid(&proj) {
        scene.close_pixels(&proj, cancel, Px::OPEN, |k, ray| scene.pixel(&proj, &rays, k, Some(ray), &looks, &mut None))
    } else {
        let pass = scene.rays(cam, &proj, &rays, cancel);
        cancel.check()?;
        let cols = w.div_ceil(SKY_BLOCK);
        let open = if pass.is_none() && !set.mode.is_analysis() { open_sky(scene.fix, &scene.enu, &proj) } else { Vec::new() };
        let empty = scene.pixel(&proj, &rays, 0, Some(Ray::Sky(None)), &looks, &mut None);
        (0..w * h).into_par_iter().map_init(|| None, |sm, k| {
            if cancel.stopped() { return Px::OPEN; }
            if !open.is_empty() && open[(k / w / SKY_BLOCK) * cols + k % w / SKY_BLOCK] { return empty; }
            scene.pixel(&proj, &rays, k, pass.as_ref().map(|p| p.pixels[k]), &looks, sm)
        }).collect()
    };
    cancel.check()?;
    // the bodies that the camera magnifies into discs with a face
    let lib = scene.bodies;
    let resolved = lib.map(|l| sky.resolved(&proj, l)).unwrap_or_default();
    // a disc nearer than the ground of Mars behind it (Phobos crossing the planet) is what the picture shows there: those
    // pixels are of the sky, where the bodies are drawn, for the exposure, the ranges of the displays, the picture and its
    // depth alike (the depth is that of the ground; a body is of the sky, as it is against space)
    let farthest = if resolved.is_empty() { 0.0 } else {
        main.par_iter().filter(|p| p.ground).map(|p| p.depth).reduce(|| 0.0, f32::max)
    };
    let before: Vec<&&crate::globe::Globe> = resolved.iter().filter(|g| ((g.dist_km * 1000.0) as f32) < farthest).collect();
    if !before.is_empty() {
        let mut near = vec![f32::INFINITY; w * h];
        for g in before {
            crate::globe::mark_disc(g, &mut near, &proj);
        }
        main.par_iter_mut().zip(&near).for_each(|(p, &d)| {
            if p.ground && d < p.depth { *p = Px::OPEN; }
        });
    }

    // the exposure: the lit ground of Mars when there is some, else the dark of space, where the stars show
    let light = set.mode.is_light();
    let all_ground = main.par_iter().all(|p| p.ground);
    let space_gain = 0.012 / NIGHT_SKY_RADIANCE * if set.mode == CamMode::LowLight { 5.0 } else { 1.0 };
    let mut gain = ground_exposure(&main, set, space_gain);

    // the body the camera is pointed at (spot metering)
    let sees = |dir: V3, x: f64, y: f64| {
        let (i, j) = (x.floor() as i64, y.floor() as i64);
        if i < 0 || j < 0 || i >= w as i64 || j >= h as i64 {
            return !scene.hidden(dir, f64::INFINITY);
        }
        !main[j as usize * w + i as usize].ground
    };
    let subject = lib.and_then(|l| globe::subject(&resolved, &proj, l, &sees));
    if light && !set.two_exposures {
        if let Some((spot, weight)) = lib.zip(subject).and_then(|(l, s)| sky.spot(s, l, band_of(set.mode))) {
            gain = (gain.max(1e-30).ln() * (1.0 - weight) + spot.ln() * weight).exp();
        }
    }
    // two exposures (`Settings::two_exposures`): the sky as if Mars were not in the picture, in the exposure of the dark of
    // space and of the body the camera is pointed at, and the planet (its ground and the air over its limb) in the exposure of
    // its own lit ground, even of a sliver of it, else of its twilight
    let ground_gain = gain;
    let mut sky_gain = if set.two_exposures { space_gain } else { gain };
    if set.two_exposures && light {
        if let Some((spot, weight)) = lib.zip(subject).and_then(|(l, s)| sky.spot(s, l, band_of(set.mode))) {
            sky_gain = (sky_gain.max(1e-30).ln() * (1.0 - weight) + spot.ln() * weight).exp();
        }
    }
    // low enough for the Sun, which spot metering brings to mid-grey at about 1e-10
    let (gain, ground_gain) = (sky_gain.clamp(1e-12, 6e5), ground_gain.clamp(1e-12, 6e5));
    // what the planet's light is multiplied by to be shown at the exposure of the sky (1 with one exposure)
    let planet_k = ground_gain / gain;

    // stars, planets, moons and the Sun, and the discs in the maps of each band
    let mut bodies = Vec::new();
    let mut by_band: Vec<(crate::bodies::Band, Vec<Rgb>)> = Vec::new();
    if light && !all_ground {
        bodies.resize(w * h, [0.0f32; 3]);
        let cap = if set.mode == CamMode::LowLight { 9.0 } else { 7.8 };
        sky.draw_bodies_with(&mut bodies, &proj, scene.stars, gain, cap, &resolved);
        if let (Some(l), false) = (lib, resolved.is_empty()) {
            for &m in &modes {
                let band = band_of(m);
                if by_band.iter().all(|(b, _)| *b != band) {
                    let mut buf = bodies.clone();
                    sky.paint_globes(&mut buf, &proj, &resolved, l, band);
                    by_band.push((band, buf));
                }
            }
        }
    }
    let mut tbodies: Vec<[f32; 3]> = Vec::new();
    if let (Some(l), true) = (lib, matches!(set.mode, CamMode::Thermal | CamMode::ThermalTriple) && !all_ground && !resolved.is_empty()) {
        tbodies = vec![[0.0f32; 3]; w * h];
        sky.paint_thermal_globes(&mut tbodies, &proj, &resolved, l);
    }
    // the radar, the lidar and the 3D views of the bodies (NaN where there is none)
    let mut abodies: Vec<[f32; 3]> = Vec::new();
    if let (Some(l), Some(kind), false) = (lib, active_of(set.mode), all_ground || resolved.is_empty()) {
        abodies = vec![[f32::NAN; 3]; w * h];
        for g in &resolved {
            globe::paint_active(g, &mut abodies, &proj, l, kind);
        }
    }
    let active_body = |k: usize| abodies.get(k).copied().filter(|b| b[0].is_finite());
    // the sky behind the stars in the most detailed maps of the bands of the picture that its pixels need
    // (in space the thermal camera sees the warm dust of the Milky Way and the radar hears the radio sky)
    let sky_bands: Vec<crate::skymaps::SkyBand> = modes.iter().filter(|m| m.is_light() || matches!(m, CamMode::Thermal | CamMode::ThermalTriple | CamMode::Radar)).filter_map(|&m| crate::skymaps::band_of_mode(m)).collect();
    let bands = if all_ground { &[][..] } else { &sky_bands };
    let views = sky.sky_views_where(scene.milky, scene.stars, &proj, bands, &crate::sky::SkyGrid::default(), |i, j| !main[j * w + i].ground);
    let view_of = |m: CamMode| crate::skymaps::band_of_mode(m).and_then(|b| views.iter().find(|(v, _)| *v == b)).map(|(_, v)| v);

    // the ranges that the false-colour displays are spread over: those of the ground in the picture
    let ground_vals = |f: &dyn Fn(&Px<N>) -> f32| -> Vec<f32> { main.iter().filter(|p| p.ground).map(f).collect() };
    let spread = |mut v: Vec<f32>, min_half: f32| -> (f32, f32) {
        if v.len() < 2 {
            return (0.0, 2.0 * min_half);
        }
        let (lo, hi) = (quantile(&mut v, 0.02), quantile(&mut v, 0.98));
        let mid = 0.5 * (lo + hi);
        let half = (0.5 * (hi - lo)).max(min_half);
        (mid - half, mid + half)
    };
    // the temperature of the sky where no ground and no body is: that of space and of the air over the limb, and through
    // them that of the warm dust of the Milky Way (WISE W3, about 56 to 60 K at 12 micrometres) where its maps are here
    let thermal = matches!(set.mode, CamMode::Thermal | CamMode::ThermalTriple);
    let sky_t: Vec<f32> = if thermal && !all_ground {
        let view = view_of(CamMode::Thermal);
        (0..w * h)
            .into_par_iter()
            .map(|k| {
                let p = &main[k];
                if p.ground || tbodies.get(k).is_some_and(|b| b[0] > 0.0) {
                    return f32::NAN;
                }
                let dl = rays.dir(&proj, k % w, k / w);
                sky.infrared_kelvin(view, dl).map_or(p.v[0][0], |t| p.v[0][0] + (t - 3.0) * p.trans[0])
            })
            .collect()
    } else {
        Vec::new()
    };
    let t_range = match (set.mode, subject) {
        (CamMode::Thermal | CamMode::ThermalTriple, Some((g, weight))) if weight > 0.5 => globe::thermal_range(g),
        (CamMode::Thermal | CamMode::ThermalTriple, _) if main.iter().filter(|p| p.ground).nth(1).is_none() => spread(sky_t.iter().copied().filter(|t| t.is_finite()).collect(), 0.5),
        (CamMode::Thermal | CamMode::ThermalTriple, _) => spread(ground_vals(&|p| p.v[0][0]), 10.0),
        _ => (100.0, 300.0),
    };
    let elev = if set.mode == CamMode::Elevation3d { spread(ground_vals(&|p| p.h), 1.0) } else { (0.0, 1.0) };
    let r_range = if set.mode == CamMode::Lidar { spread(ground_vals(&|p| p.v[0][0]), 0.001) } else { (0.0, 1.0) };
    let level = |t: f32| ((t - t_range.0) / (t_range.1 - t_range.0)).clamp(0.0, 1.0);
    // with two exposures the sky (and the bodies in it) has a range of its own, the ground keeps its own: a temperature of the
    // sky is moved from the range of the sky to the place it has in that of the picture
    let sky_range = match subject {
        _ if !(set.two_exposures && thermal) => t_range,
        Some((g, weight)) if weight > 0.5 => globe::thermal_range(g),
        _ => spread(sky_t.iter().copied().filter(|t| t.is_finite()).collect(), 0.5),
    };
    let sky_kelvin = |t: f32| if set.two_exposures { t_range.0 + (t - sky_range.0) / (sky_range.1 - sky_range.0) * (t_range.1 - t_range.0) } else { t };

    let compose = |band: usize, k: usize, dir: Option<V3>| -> [f32; 3] {
        let p = &main[k];
        let (m, value, trans) = (modes[band], p.v[band], p.trans[band]);
        let dl = || dir.unwrap_or_else(|| rays.dir(&proj, k % w, k / w));
        match m {
            CamMode::Thermal => {
                if p.ground {
                    value
                } else {
                    tbodies.get(k).filter(|b| b[0] > 0.0).map_or([sky_kelvin(sky_t[k]), 0.0, 0.0], |b| [sky_kelvin(b[0]), 0.0, 0.0])
                }
            }
            CamMode::ThermalTriple => {
                if p.ground {
                    [level(value[0]), value[1], value[2]]
                } else {
                    let l = |t: f32| level(sky_kelvin(t));
                    tbodies.get(k).filter(|b| b[0] > 0.0).map_or([l(sky_t[k]), 0.0, 0.0], |b| [l(b[0]), l(b[1]), l(b[2])])
                }
            }
            CamMode::Elevation3d | CamMode::Slope3d => {
                if !p.ground {
                    return active_body(k).unwrap_or(value);
                }
                let shade = hillshade(p.n);
                let (base, k) = if m == CamMode::Elevation3d {
                    (local_elevation_colour((p.h - elev.0) / (elev.1 - elev.0).max(1.0)), shade)
                } else {
                    (slope_colour(p.n[2].clamp(-1.0, 1.0).acos().to_degrees()), 1.0 + 0.5 * (shade - 1.0))
                };
                [0, 1, 2].map(|c| (base[c] as f32 / 255.0 * k).clamp(0.0, 1.0))
            }
            CamMode::Radar => {
                if p.ground {
                    value
                } else {
                    // no echo from open space: the noise of the radio sky
                    active_body(k).unwrap_or_else(|| [0.0, sky.radio_kelvin(view_of(CamMode::Radar), dl()).unwrap_or(0.0), -1.0])
                }
            }
            CamMode::Lidar => {
                if p.ground {
                    value
                } else {
                    active_body(k).unwrap_or(value)
                }
            }
            _ if set.two_exposures => {
                // the planet's light at its own exposure, what is beyond it at that of the sky
                if p.ground {
                    value.map(|v| v * planet_k)
                } else {
                    let buf = by_band.iter().find(|(b, _)| *b == band_of(m)).map_or(&bodies, |(_, v)| v);
                    let b = buf[k];
                    let mw = scene.milky.map_or([0.0; 3], |mw| sky.milky_way_in(mw, view_of(m), dl()));
                    [0, 1, 2].map(|c| value[c] * planet_k + (b[c] + mw[c]) * trans)
                }
            }
            _ => {
                if p.ground {
                    value
                } else {
                    let buf = by_band.iter().find(|(b, _)| *b == band_of(m)).map_or(&bodies, |(_, v)| v);
                    let b = buf[k];
                    let mw = scene.milky.map_or([0.0; 3], |mw| sky.milky_way_in(mw, view_of(m), dl()));
                    [0, 1, 2].map(|c| value[c] + (b[c] + mw[c]) * trans)
                }
            }
        }
    };

    cancel.check()?;
    let tone = crate::render::Tone::table();
    let mut rgb = vec![0u8; w * h * 3];
    let mut depth = vec![f32::INFINITY; w * h];
    rgb.par_chunks_mut(w * 3).zip(depth.par_chunks_mut(w)).enumerate().for_each(|(j, (row, drow))| {
        if cancel.stopped() { return; }
        for i in 0..w {
            let k = j * w + i;
            let n = hash2f(i as i64, j as i64, 0xD17) - 0.5;
            let c = match set.mode {
                CamMode::Multispectrum => {
                    let dir = (!main[k].ground && scene.milky.is_some()).then(|| rays.dir(&proj, i, j));
                    let (r, v, b) = (compose(0, k, dir), compose(1, k, dir), compose(2, k, dir));
                    tone.rgb([lum(r), lum(v), lum(b)], gain, n)
                }
                CamMode::Visible => tone.rgb(compose(0, k, None), gain, n),
                m => finish(m, compose(0, k, None), gain, t_range, r_range, (set.frame, set.speckle), i, j).map(|c| (c * 255.0 + n + 0.5) as u8),
            };
            drow[i] = main[k].depth;
            row[i * 3..i * 3 + 3].copy_from_slice(&c);
        }
    });
    cancel.check()?;
    draw_crafts(&mut rgb, &crate::render::craft_occluders(&depth, &proj, &resolved, &scene.crafts), &proj, &scene.crafts);
    let elevation = set.mode == CamMode::Elevation3d;
    let body_ranges = match lib {
        Some(l) if elevation => globe::elevation_scales(&resolved, &proj, l, &depth),
        _ => Vec::new(),
    };
    Some(Image { w, h, rgb, depth, mode: set.mode, range: (elevation && main.iter().filter(|p| p.ground).nth(1).is_some()).then_some(elev), body_ranges })
}

/// The colour of a value of a mode (`render::Frame::finish` for the orbiter's ranges).
#[allow(clippy::too_many_arguments)]
fn finish(mode: CamMode, v: [f32; 3], g: f32, t_range: (f32, f32), r_range: (f32, f32), (frame, strength): (u32, f32), i: usize, j: usize) -> [f32; 3] {
    match mode {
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
        CamMode::Thermal => ironbow((v[0] - t_range.0) / (t_range.1 - t_range.0)),
        CamMode::Radar => {
            if v[2] < 0.0 {
                return crate::render::radio_sky(v[1]);
            }
            let sp = crate::render::speckle(strength, frame, i, j);
            let db = 10.0 * (v[0].max(1e-4) * sp).log10();
            let y = ((db + 22.0) / 24.0).clamp(0.0, 1.0);
            [y, y * 0.78, y * 0.18]
        }
        CamMode::Lidar => {
            if v[2] > 1.5 {
                return lidar_body(v);
            }
            if v[2] < 0.0 {
                return [0.0, 0.0, 0.03];
            }
            let t = ((v[0] - r_range.0) / (r_range.1 - r_range.0)).clamp(0.0, 1.0);
            let c = rainbow(0.78 * t);
            let s = 0.25 + 0.75 * v[1].clamp(0.0, 1.0);
            [c[0] * s, c[1] * s, c[2] * s]
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::comms::Node;
    use crate::session::Assets;
    use std::path::PathBuf;

    fn fix_at(lon: f64, lat: f64, alt_km: f64) -> Fix {
        let up = enu(lon, lat).u;
        Fix { pos: up * (surface_radius(lat) / 1000.0 + alt_km), speed_kms: 3.4, lon, lat, alt_m: alt_km * 1000.0, heading_deg: 0.0, sunlit: true, sun: up }
    }

    const FLAT: Ground = Ground { overview: None, mid: None, regions: Vec::new(), terrain: None, gens: Vec::new() };

    #[test]
    fn rays_within_centimetres_of_either_pole_keep_their_own_ground_positions() {
        for z in [MARS_B, -MARS_B] {
            for x in [0.001, -0.01, 0.05, 1.0, 120.0] {
                let q = V3::new(x, 0.5 * x, z) * 0.001;
                let (lon, lat, r) = lonlat(q);
                let miss = (enu(lon, lat).u * r - q).norm() * 1000.0;
                assert!(miss < 5e-9, "{q:?} at {lon} {lat} missed by {miss} m");
            }
        }
    }

    #[test]
    fn open_sky_blocks_never_cover_a_ray_through_the_ground_or_atmosphere() {
        for (lat, alt) in [(0.0, 400.0), (89.88, 350.0), (-34.0, 23_600.0)] {
            let fix = fix_at(151.0, lat, alt);
            let e = enu(fix.lon, fix.lat);
            let mut skipped = 0;
            let mut limbs = 0;
            let dip = (MARS_A / 1000.0 / fix.pos.norm()).acos();
            for (w, pitch, fov, roll) in [
                (320, -dip, 45.0, 0.1), (471, -dip, 110.0, 1.35), (350, -dip, 150.0, -0.3),
                (511, -dip, 180.0, 2.67), (304, -1.55, 180.0, -1.6), (97, 0.8, 0.01, 0.0),
            ] {
                let p = Projector::new(1.7, pitch, fov * DEG, w, w * 21 / 40).rolled(roll);
                let blocks = open_sky(&fix, &e, &p);
                for y in 0..p.h {
                    for x in 0..p.w {
                        let (u, v) = (x as f64 + 0.5, y as f64 + 0.5);
                        let d = p.dir(u, v);
                        let d = (e.e * d.x + e.n * d.y + e.u * d.z).unit();
                        let ray = cast(&FLAT, fix.pos, d, p.footprint(u, v));
                        if ray.limb.is_some() { limbs += 1; }
                        if !blocks.is_empty() && blocks[y / SKY_BLOCK * w.div_ceil(SKY_BLOCK) + x / SKY_BLOCK] {
                            skipped += 1;
                            assert!(sphere(fix.pos, d, MARS_A / 1000.0 + AIR_TOP_KM).is_none());
                            assert!(ray.hit.is_none() && ray.limb.is_none(), "{alt} km {fov}° ({x}, {y})");
                        }
                    }
                }
            }
            assert!(skipped > 50_000 && limbs > 100, "{alt} km {skipped} empty and {limbs} limb rays");
        }
    }

    #[test]
    fn double_exposure_meters_a_sliver_of_sunlit_or_twilight_ground_independently_of_the_limb() {
        let mut set = Settings { w: 100, h: 40, mode: CamMode::Visible, gain: 1.0, frame: 1, speckle: 0.0, max_range: 0.0, two_exposures: true };
        let limb = Px { seen: 60.0, ..Px::<1>::OPEN };
        let lit = Px { ground: true, lit: true, seen: 2.0, ..Px::<1>::OPEN };
        let mut image = vec![limb; 4000];
        image[0] = lit;
        assert_eq!(ground_exposure(&image, &set, 10.0), 0.6 / 60.0);
        image[1] = lit;
        assert_eq!(ground_exposure(&image, &set, 10.0), 0.3 / 2.0);
        image[..2].fill(Px { lit: false, seen: 0.5, ..lit });
        assert_eq!(ground_exposure(&image, &set, 10.0), 0.3 / 0.5);
        set.two_exposures = false;
        assert_eq!(ground_exposure(&image, &set, 10.0), 0.6 / 60.0);
        image[..80].fill(lit);
        assert_eq!(ground_exposure(&image, &set, 10.0), 0.3 / 2.0);
        set.mode = CamMode::LowLight;
        assert_eq!(ground_exposure(&image, &set, 10.0), 4.0 * 0.3 / 2.0);
    }

    #[test]
    fn replacing_an_orbital_window_across_a_frame_boundary_keeps_the_surface() {
        let ctx = std::sync::Arc::new(crate::ctx::CtxStore::new(&std::env::temp_dir()));
        for (lon, lat, level) in [(10.01, 5.0, 1.0), (15.001, 5.0, 2.0)] {
            let at = |centre, north| {
                let frame = crate::terrain::World::new(centre, north);
                let model = Generator::new(frame, Region::flat(centre, north, 0.0), ctx.clone(), Chaos::new(level, 777));
                let ground = Ground { regions: vec![&model.region], gens: vec![&model], ..FLAT };
                let c = ground.close(lon, lat, 0.2, &mut None).unwrap();
                let image = downward_picture(ground, lon, lat, 400.0, 0.2, 160, true);
                assert!(image.depth.iter().all(|d| d.is_finite()));
                let n = c.normal(&mut None, None);
                (c.alb, c.ti, n.x, n.y, n.z, image.rgb)
            };
            let a = at(lon - 0.01, lat);
            let b = at(lon + 0.02, lat - 0.02);
            assert!(a == b, "the orbital surface at {lon}, {lat} moved");
        }
    }

    #[test]
    fn the_infrared_mosaics_of_a_place_stay_in_a_close_look_wherever_the_relief_comes_from() {
        let themis = |lon: f64, lat: f64| {
            let mut region = Region::flat(lon, lat, 0.0);
            region.day_near = Some(Region::flat(lon, lat, 220.0).dem_near);
            region.night_near = Some(Region::flat(lon, lat, 180.0).dem_near);
            region
        };
        let n = crate::overview::NX * crate::overview::NY;
        let overview = Overview::from_parts(vec![0; n], None, Some(vec![40; n]), Some(vec![50; n]));
        let (day, night) = (((220.0f32 - 30.0) / 205.0).powf(0.9), ((180.0f32 - 30.0) / 205.0).powf(0.9));
        let (day_far, night_far) = (((40.0f32 - 30.0) / 205.0).powf(0.9), ((50.0f32 - 30.0) / 205.0).powf(0.9));
        // near the rover, its own window holds the mosaics; elsewhere the window of the place looked at
        let mut rover = Terrain::from_fn(1.0, 1.0, |_, _| 0.0);
        rover.gen = std::sync::Arc::new(Generator::new(crate::terrain::World::new(1.0, 1.0), themis(1.0, 1.0), rover.gen.ctx.clone(), Chaos::deterministic()));
        let patch = themis(30.0, -5.0);
        for overview in [Some(&overview), None] {
            let ground = Ground { overview, mid: None, regions: vec![&patch], terrain: Some(&rover), gens: vec![&rover.gen] };
            for (lon, lat) in [(1.0, 1.0), (30.0, -5.0)] {
                // across the size of pixel at which the relief turns to the rover's 3D ground and back
                for fp in [26.0, 24.0, 26.0, 2.0, 400.0] {
                    let near_rover = matches!(ground.pick(lon, lat, fp), Src::Terrain(_));
                    assert_eq!(near_rover, fp < 25.0 && lon == 1.0);
                    assert!((ground.infrared(fp, false, lon, lat) - day).abs() < 1e-4, "{} m at {} {}", fp, lon, lat);
                    assert!((ground.infrared(fp, true, lon, lat) - night).abs() < 1e-4, "{} m at {} {}", fp, lon, lat);
                }
            }
            // farther than the windows: the planet's map, or nothing without it
            let (d, n) = if overview.is_some() { (day_far, night_far) } else { (0.0, 0.0) };
            for fp in [24.0, 26.0, 3000.0] {
                assert!((ground.infrared(fp, false, 60.0, 20.0) - d).abs() < 1e-4 && (ground.infrared(fp, true, 60.0, 20.0) - n).abs() < 1e-4);
            }
        }
        // pixels too coarse for the regional mosaics take the planet's map
        let ground = Ground { overview: Some(&overview), mid: None, regions: vec![&patch], terrain: Some(&rover), gens: vec![&rover.gen] };
        assert!((ground.infrared(3000.0, false, 30.0, -5.0) - day_far).abs() < 1e-4);
    }

    /// A picture straight down from `alt_km` over the place 20 km north of the rover of `terrain`, `fp` m a pixel `w` wide.
    fn look_down(terrain: &Terrain, alt_km: f64, fp: f64, w: usize) -> Image {
        let (lon, lat) = terrain.gen.world.to_lonlat(0.0, 20_000.0);
        let ground = Ground { overview: None, mid: None, regions: vec![&terrain.gen.region], terrain: Some(terrain), gens: vec![&terrain.gen] };
        downward_picture(ground, lon, lat, alt_km, fp, w, false)
    }

    fn downward_picture(ground: Ground, lon: f64, lat: f64, alt_km: f64, fp: f64, w: usize, clear: bool) -> Image {
        let fix = fix_at(lon, lat, alt_km);
        let e = enu(lon, lat);
        let sky = crate::sky::tests::model(60.0, 0.0);
        let sky = if clear { sky.without_air() } else { sky };
        let sun = (e.u * 0.8 + e.e * 0.6).unit();
        let weather = Weather { unix: 0.0, sun_bf: sun, ls_deg: 90.0, sun_au: 1.52, cells: vec![[0.0; 4]; WNX * WNY], mean_tau: 0.0 };
        let thermal = ThermalTable::new(90.0, 1.52, 0.0);
        let scene = OrbitScene {
            fix: &Fix { sun, ..fix },
            enu: e,
            sky: &sky,
            stars: None,
            milky: None,
            bodies: None,
            crafts: Vec::new(),
            ground,
            weather: &weather,
            thermal: &thermal,
            seed: 7,
        };
        let cam = OrbitCam { yaw: 0.0, pitch: -90.0 * DEG, fov: w as f64 * fp / (alt_km * 1000.0), roll: 0.0 };
        let h = w * 336 / 640;
        render(&scene, &cam, &Settings { w, h, mode: CamMode::Visible, gain: 1.0, frame: 1, speckle: 0.0, max_range: 0.0, two_exposures: false })
    }

    #[test]
    fn native_orbit_samples_keep_the_material_and_do_not_mix_unrelated_heights() {
        let fix = fix_at(0.0, 0.0, 400.0);
        let sky = crate::sky::tests::model(60.0, 0.0).without_air();
        let weather = Weather { unix: 0.0, sun_bf: fix.sun, ls_deg: 90.0, sun_au: 1.52, cells: vec![[0.0; 4]; WNX * WNY], mean_tau: 0.0 };
        let thermal = ThermalTable::new(90.0, 1.52, 0.0);
        let frame = crate::terrain::World::new(0.0, 0.0);
        let ctx = Arc::new(crate::ctx::CtxStore::new(&std::env::temp_dir()));
        let model = Generator::new(frame, Region::flat(0.0, 0.0, 0.0), ctx, Chaos::new(1.0, 777));
        let scene = OrbitScene {
            fix: &fix, enu: enu(0.0, 0.0), sky: &sky, stars: None, milky: None, bodies: None, crafts: Vec::new(),
            ground: Ground { regions: vec![&model.region], gens: vec![&model], ..FLAT },
            weather: &weather, thermal: &thermal, seed: 7,
        };
        let (w, h) = (61, 39);
        for (fp, yaw) in [(0.12, 0.0), (0.68, 0.0), (2.1, 0.0), (1.0, 0.3)] {
            let mut proj = Projector::new(yaw, -90.0 * DEG, w as f64 * fp / fix.alt_m, w, h);
            assert!(!scene.close_grid(&proj));
            proj.detail.orbit_moving = true;
            assert!(scene.close_grid(&proj));
            let out = scene.close_pixels(&proj, &Default::default(), Ray::Sky(None), |_, ray| ray);
            let mut sm = None;
            let sample = |i: usize, j: usize| {
                let (x, y) = (i as f64 + 0.5, j as f64 + 0.5);
                scene.sample(scene.to_bf(proj.dir(x, y)), proj.footprint(x, y), &mut None)
            };
            let Sample::Near(_, point) = sample(10, 10) else { panic!() };
            let adj = [sample(9, 10), sample(11, 10), sample(10, 9), sample(10, 11)];
            assert_eq!(point.gradient(adj.each_ref()).is_some(), yaw == 0.0);
            let mut seam = adj;
            if let Sample::Near(_, ref mut p) = seam[1] { p.frame = crate::terrain::World::new(3.0, 0.0); }
            assert!(point.gradient(seam.each_ref()).is_none());
            let mut edge = adj;
            if let Sample::Near(_, ref mut p) = edge[0] { p.y += 0.5; }
            assert!(point.gradient(edge.each_ref()).is_none());
            let (mut sq, mut worst) = (0.0, 0.0f64);
            for (k, ray) in out.iter().enumerate() {
                let (x, y) = ((k % w) as f64 + 0.5, (k / w) as f64 + 0.5);
                let Ray::Ground(a, alb, ti) = scene.trace(scene.to_bf(proj.dir(x, y)), proj.footprint(x, y), &mut sm) else { panic!() };
                let Ray::Ground(b, colour, inertia) = *ray else { panic!() };
                assert_eq!((a.lon, a.lat, a.t_km, alb, ti), (b.lon, b.lat, b.t_km, colour, inertia));
                let error = (a.n_bf - b.n_bf).norm();
                if yaw != 0.0 || k % w == 0 || k % w == w - 1 || k < w || k + w >= w * h {
                    assert_eq!(error, 0.0);
                }
                sq += error * error;
                worst = worst.max(error);
            }
            let rms = (sq / (w * h) as f64).sqrt();
            assert!(rms < 1e-6 && worst < 1e-5, "fp={fp} yaw={yaw} rms={rms} max={worst}");
        }
    }

    #[test]
    fn a_multispectrum_pass_matches_the_three_single_bands_through_clouds_and_the_limb() {
        let fix = fix_at(0.0, 0.0, 400.0);
        let sky = crate::sky::tests::model(45.0, 0.5);
        let weather = Weather { unix: 0.0, sun_bf: fix.sun, ls_deg: 90.0, sun_au: 1.52, cells: vec![[0.8, 0.95, 0.3, 2500.0]; WNX * WNY], mean_tau: 0.8 };
        let thermal = ThermalTable::new(90.0, 1.52, 0.8);
        let scene = OrbitScene {
            fix: &fix, enu: enu(0.0, 0.0), sky: &sky, stars: None, milky: None, bodies: None, crafts: Vec::new(),
            ground: FLAT, weather: &weather, thermal: &thermal, seed: 7,
        };
        let proj = Projector::new(0.0, -28.0 * DEG, 80.0 * DEG, 173, 91);
        let looks = [CamMode::Nir, CamMode::Visible, CamMode::Uv].map(|m| Look::of(m, fix.sun));
        let (mut land, mut air, mut space) = (0, 0, 0);
        for k in (0..proj.w * proj.h).step_by(7) {
            let all = scene.pixel(&proj, &Default::default(), k, None, &looks, &mut None);
            if all.ground { land += 1; } else if all.trans[1] < 1.0 { air += 1; } else { space += 1; }
            for (i, &look) in looks.iter().enumerate() {
                let one = scene.pixel(&proj, &Default::default(), k, None, &[look], &mut None);
                assert_eq!((all.v[i], all.trans[i], all.depth, all.n), (one.v[0], one.trans[0], one.depth, one.n));
                if i == 1 { assert_eq!(all.seen, one.seen); }
            }
        }
        assert!(land > 0 && air > 0 && space > 0);
        assert!(std::mem::size_of::<Px<3>>() < 2 * std::mem::size_of::<Px<1>>());
    }

    #[test]
    fn an_orbit_in_motion_filters_the_ground_and_preserves_the_limb_at_native_resolution() {
        let (w, h) = (320, 168);
        let fix = fix_at(0.0, 0.0, 400.0);
        let sky = crate::sky::tests::model(60.0, 0.0).without_air();
        let weather = Weather { unix: 0.0, sun_bf: fix.sun, ls_deg: 90.0, sun_au: 1.52, cells: vec![[0.0; 4]; WNX * WNY], mean_tau: 0.0 };
        let thermal = ThermalTable::new(90.0, 1.52, 0.0);
        let scene = OrbitScene {
            fix: &fix, enu: enu(0.0, 0.0), sky: &sky, stars: None, milky: None, bodies: None, crafts: Vec::new(),
            ground: Ground { overview: None, mid: None, regions: vec![], terrain: None, gens: vec![] },
            weather: &weather, thermal: &thermal, seed: 7,
        };
        let cam = OrbitCam { yaw: 0.0, pitch: -30.0 * DEG, fov: 80.0 * DEG, roll: 0.0 };
        let set = Settings { w, h, mode: CamMode::Multispectrum, gain: 1.0, frame: 1, speckle: 0.0, max_range: 0.0, two_exposures: true };
        let native = render(&scene, &cam, &set);
        let mut motion = crate::detail::Detail::default();
        motion.ground.scale = 6.0;
        let moving = render_detail(&scene, &cam, &set, motion);
        assert_eq!((moving.w, moving.h), (w, h));
        assert!(moving.depth.iter().any(|d| d.is_finite()) && moving.depth.iter().any(|d| d.is_infinite()));
        let wrong_side = native.depth.iter().zip(&moving.depth).filter(|(a, b)| a.is_finite() != b.is_finite()).count();
        assert!(wrong_side < w / 10, "{wrong_side} misclassified limb pixels");
        let back = render(&scene, &cam, &set);
        assert!(native.rgb == back.rgb && native.depth == back.depth);
    }

    #[test]
    fn an_orbiter_close_look_at_the_rover_s_ground_shows_the_5_m_imagery_on_both_sides_of_25_m() {
        if !crate::jxl::tools_available() {
            eprintln!("SKIP: cjxl/djxl missing");
            return;
        }
        // stripes 10 m wide for pixels of a few metres, 100 m wide for pixels of 25 m, and the same stripes shifted
        let stripes = |period: usize, shift: usize| move |x: usize| if ((x + shift) / period) % 2 == 0 { 60 } else { 200 };
        for (period, fps) in [(2, vec![2.5, 0.8]), (20, vec![26.0, 24.0, 26.0])] {
            let (a, a_dir) = crate::render::tests::striped_ground("orbit_ctx_a", &[20_000.0], &stripes(period, 0));
            let (b, b_dir) = crate::render::tests::striped_ground("orbit_ctx_b", &[20_000.0], &stripes(period, period));
            // the low orbiter and the high one, pictures 640 and 2048 pixels wide
            for (alt_km, w) in [(250.0, 640), (400.0, 2048), (400.0, 640)] {
                for &fp in &fps {
                    let t0 = std::time::Instant::now();
                    let (pa, pb) = (look_down(&a, alt_km, fp, w), look_down(&b, alt_km, fp, w));
                    let row = |p: &Image| (0..w).map(|i| p.rgb[(p.h / 2 * w + i) * 3 + 1] as f32).collect::<Vec<f32>>();
                    let (ra, rb) = (row(&pa), row(&pb));
                    let mean = ra.iter().sum::<f32>() / w as f32;
                    let apart = ra.iter().zip(&rb).map(|(p, q)| (p - q).abs()).sum::<f32>() / w as f32;
                    eprintln!("{} km, {} m pixels, {} wide: pictures {} apart about {} ({:?} for two)", alt_km, fp, w, apart, mean, t0.elapsed());
                    assert!(mean > 10.0 && apart > 0.15 * mean, "{} km, {} m pixels, {} wide: the imagery is lost ({} apart about {})", alt_km, fp, w, apart, mean);
                }
            }
            std::fs::remove_dir_all(a_dir).ok();
            std::fs::remove_dir_all(b_dir).ok();
        }
    }

    #[test]
    fn the_other_orbiter_is_in_view_lit_or_not_unless_mars_is_between_and_the_rover_while_the_orbiter_is_above_its_horizon() {
        let me = fix_at(0.0, 0.0, 400.0);
        let e = enu(0.0, 0.0);
        let dark = Fix { sunlit: false, ..fix_at(12.0, 0.0, 400.0) };
        let near = other_orbiter(&me, &dark, &e, true).expect("in view, in the shadow of Mars too");
        assert_eq!(near.name, RELAY2_NAME);
        assert!((near.range_km - (dark.pos - me.pos).norm()).abs() < 1e-9 && near.dir.x > 0.9, "{:?}", near);
        assert_eq!(other_orbiter(&me, &fix_at(12.0, 0.0, 400.0), &e, false).map(|c| c.name), Some(RELAY_NAME));
        assert!(other_orbiter(&me, &fix_at(180.0, 0.0, 400.0), &e, false).is_none(), "behind Mars");
        // the rover right below: its sphere stands on the ground, 1 m up
        let below = rover_craft(&me, &e, 0.0, 0.0, 250.0).expect("right below");
        assert_eq!(below.name, ROVER_NAME);
        assert!(below.dir.z < -0.999_999 && (below.range_km - (400.0 - 0.251)).abs() < 1e-6, "{:?}", below);
        // the orbiter 400 km up sets for the ground 26.6 degrees away (acos 3396/3796)
        assert!(rover_craft(&me, &e, 20.0, 0.0, 0.0).is_some());
        assert!(rover_craft(&me, &e, 30.0, 0.0, 0.0).is_none(), "the orbiter is below its horizon");
        assert!(rover_craft(&me, &e, 180.0, 0.0, 0.0).is_none());
    }

    #[test]
    fn a_ray_straight_down_meets_the_ground_at_the_height_of_the_orbit() {
        let f = fix_at(30.0, 10.0, 400.0);
        let hit = cast(&FLAT, f.pos, -f.pos.unit(), 1e-4).hit.expect("the ground below");
        assert!((hit.t_km - 400.0).abs() < 0.01, "{} km", hit.t_km);
        assert!((hit.lon - 30.0).abs() < 1e-6 && (hit.lat - 10.0).abs() < 1e-6, "{} {}", hit.lon, hit.lat);
        assert!(surface_normal(Src::Flat, &hit).z > 0.9999);
        // straight up there is nothing, not even air
        let up = cast(&FLAT, f.pos, f.pos.unit(), 1e-4);
        assert!(up.hit.is_none() && up.limb.is_none());
    }

    #[test]
    fn a_look_from_orbit_takes_the_rover_s_3d_ground_only_where_its_cells_are_as_fine_as_the_pixels_and_the_rasters_at_their_own_pixels_beyond_the_fine_windows() {
        let t = Terrain::from_fn(0.0, 0.0, |_, _| 0.0);
        let g = Ground { overview: None, mid: None, regions: vec![&t.gen.region], terrain: Some(&t), gens: vec![&*t.gen] };
        let from = |g: &Ground<'_>, east_m: f64, fp: f64| {
            let (lon, lat) = t.gen.world.to_lonlat(east_m, 0.0);
            matches!(g.pick(lon, lat, fp), Src::Terrain(_))
        };
        // 100 m from the rover the cells are 0.5 m, 3 km from it 16 m, 50 km from it 128 m: pixels of 10 m are the 3D
        // ground's in the first place only; the ground model made for the pixel (`close`) has more elsewhere
        assert!(t.levels.iter().find(|l| l.covers(3_000.0, 0.0)).is_some_and(|l| l.cell == 16.0));
        assert!(from(&g, 100.0, 10.0) && !from(&g, 3_000.0, 10.0) && !from(&g, 50_000.0, 10.0));
        assert!(from(&g, 3_000.0, 16.0) && from(&g, 3_000.0, 20.0) && !from(&g, 3_000.0, 40.0), "pixels coarser than 25 m are the windows' anyway");
        // beyond the fine windows: the elevation model at its own pixels (waves 2 km long, which pixels of 800 m do not
        // hold) for pixels finer than the coarse window's, the coarse window for coarser ones
        let waves = |lon: f64, _: f64| (300.0 * (lon * M_PER_DEG / 2000.0 * std::f64::consts::TAU).sin()) as f32;
        let wide = Region::flat_with_wide(30.0, 0.0, 60_000.0, waves);
        let g = Ground { overview: None, mid: None, regions: vec![&wide], terrain: None, gens: Vec::new() };
        let mut seen = 0.0f64;
        for k in 0..100 {
            let lon = 30.0 + (100_000.0 + 97.0 * k as f64) / M_PER_DEG;
            let src = g.pick(lon, 0.0, 300.0);
            assert!(matches!(src, Src::Wide(_)) && Ground::native_m(src) == 200.0);
            let h = Ground::height(src, lon, 0.0);
            assert!((h - waves(lon, 0.0) as f64).abs() < 40.0, "{} m where the model has {} m", h, waves(lon, 0.0));
            seen = seen.max(h.abs());
            assert!(matches!(g.pick(lon, 0.0, 900.0), Src::Far(_)) && Ground::height(g.pick(lon, 0.0, 900.0), lon, 0.0) == 0.0);
        }
        assert!(seen > 250.0, "{}", seen);
    }

    #[test]
    fn a_ray_past_the_limb_misses_the_ground_and_says_how_high_it_passes() {
        let f = fix_at(0.0, 0.0, 400.0);
        let r = f.pos.norm();
        let r0 = surface_radius(0.0) / 1000.0;
        for z in [5.0, 50.0, 110.0] {
            let c = (r0 + z) / r;
            let d = V3::new(-(1.0 - c * c).sqrt(), c, 0.0);
            let cast = cast(&FLAT, f.pos, d, 1e-4);
            assert!(cast.hit.is_none(), "{} km over the limb", z);
            let (zz, ..) = cast.limb.expect("the air over the limb");
            assert!((zz - z).abs() < 0.5, "{} km for {}", zz, z);
        }
        // just under the limb the ray meets the ground far off
        let c = (r0 - 2.0) / r;
        assert!(cast(&FLAT, f.pos, V3::new(-(1.0 - c * c).sqrt(), c, 0.0), 1e-4).hit.is_some_and(|h| h.t_km > 1500.0));
    }

    #[test]
    fn flat_ground_cools_smoothly_through_the_terminator_and_slopes_warm_only_in_the_sun() {
        let Some(r) = real() else { return };
        let a = &r.assets;
        let unix = crate::clock::unix_from_ymdhms(2026, 12, 23, 0, 0, 0.0);
        let f = crate::orbiter::fix(&a.astro, unix, Node::Mpo).unwrap();
        let e = enu(f.lon, f.lat);
        let snap = a.astro.snapshot(et_from_unix(unix)).unwrap();
        let sky = SkyModel::space(&Site { lon: f.lon, lat: f.lat, alt_m: f.alt_m }, &snap, &e, f.sunlit, 7);
        let w = Weather::new(&a.astro, &Chaos::deterministic(), unix, Some(&r.overview)).unwrap();
        let th = ThermalTable::new(w.ls_deg, w.sun_au, w.mean_tau);
        let scene = OrbitScene { fix: &f, enu: e, sky: &sky, stars: None, milky: None, bodies: None, crafts: Vec::new(), ground: Ground { overview: Some(&r.overview), mid: None, regions: Vec::new(), terrain: None, gens: Vec::new() }, weather: &w, thermal: &th, seed: 7 };
        // the ground on the equator east of the Sun, from mid-afternoon into the night, flat or tilted 30 degrees to the west
        // (towards the Sun) or to the east; the same albedo and thermal inertia everywhere
        let sun_lon = w.sun_bf.y.atan2(w.sun_bf.x) / DEG;
        let at = |lon: f64, tilt: f64| {
            let le = enu(lon, 0.0);
            let n_bf = (le.u * (tilt * DEG).cos() + le.e * (tilt * DEG).sin()).unit();
            let q = le.u * MARS_MEAN_RADIUS_KM;
            let d = (q - f.pos).unit();
            let g = GroundHit { t_km: (q - f.pos).norm(), lon, lat: 0.0, h_m: 0.0, n_local: [0.0, 0.0, 1.0], n_bf, up: le.u, fp_m: 1000.0 };
            (le.u.dot(w.sun_bf), scene.temperature(&g, [0.25; 3], 250.0, d, &Look::of(CamMode::Thermal, f.sun), w.at(g.lon, g.lat)))
        };
        let mut last = f32::INFINITY;
        for k in 0..=120 {
            let lon = sun_lon + 45.0 + 0.5 * k as f64;
            let (mu, t) = at(lon, 0.0);
            assert!(t <= last + 2.0, "flat ground warms again from {} K to {} K at mu {:.3} ({} east of the Sun)", last, t, mu, lon - sun_lon);
            last = t;
            let (_, west) = at(lon, -30.0);
            let (_, east) = at(lon, 30.0);
            if mu > 0.5 {
                assert!(west > t + 5.0 && east < t - 5.0, "in the afternoon the slope facing the Sun is warmer: {} {} {}", west, t, east);
            }
            if mu < 0.02 {
                assert!((west - t).abs() < 1.5 && (east - t).abs() < 1.5, "at the terminator and in the night the slopes are as warm as flat ground: {} {} {} at mu {:.3}", west, t, east, mu);
            }
        }
    }

    #[test]
    fn mars_hides_only_what_is_behind_it() {
        let p = V3::new(MARS_MEAN_RADIUS_KM + 400.0, 0.0, 0.0);
        assert!(hidden_from(p, V3::new(-1.0, 0.0, 0.0), f64::INFINITY));
        assert!(!hidden_from(p, V3::new(1.0, 0.0, 0.0), f64::INFINITY));
        // between the orbiter and Mars
        assert!(!hidden_from(p, V3::new(-1.0, 0.0, 0.0), 100.0));
        // along the horizon, a little above and a little below
        let c = (MARS_MEAN_RADIUS_KM + 1.0) / p.norm();
        assert!(!hidden_from(p, V3::new(-(1.0 - c * c).sqrt(), c, 0.0), f64::INFINITY));
        let c = (MARS_MEAN_RADIUS_KM - 1.0) / p.norm();
        assert!(hidden_from(p, V3::new(-(1.0 - c * c).sqrt(), c, 0.0), f64::INFINITY));
    }

    #[test]
    fn a_camera_looking_straight_down_has_the_place_below_in_the_middle_north_up_and_east_right() {
        let f = fix_at(30.0, 10.0, 400.0);
        let e = enu(f.lon, f.lat);
        let cam = OrbitCam { yaw: 0.0, pitch: -90.0 * DEG, fov: 40.0 * DEG, roll: 0.0 };
        let (x, y, d) = project_ground(&f, &e, &cam, 640, 336, 30.0, 10.0, 0.0).expect("below");
        assert!((x - 320.0).abs() < 1.0 && (y - 168.0).abs() < 1.0 && (d - 400.0).abs() < 0.01, "{} {} {}", x, y, d);
        let (xe, ye, _) = project_ground(&f, &e, &cam, 640, 336, 31.0, 10.0, 0.0).expect("east");
        assert!(xe > 330.0 && (ye - 168.0).abs() < 2.0, "east at {} {}", xe, ye);
        let (xn, yn, _) = project_ground(&f, &e, &cam, 640, 336, 30.0, 11.0, 0.0).expect("north");
        assert!(yn < 158.0 && (xn - 320.0).abs() < 2.0, "north at {} {}", xn, yn);
        assert!(project_ground(&f, &e, &cam, 640, 336, -150.0, -10.0, 0.0).is_none(), "the far side");
        // the picture agrees: the middle pixel looks at the place below
        let proj = Projector::new(cam.yaw, cam.pitch, cam.fov, 640, 336).rolled(cam.roll);
        let d = (e.e * proj.dir(320.0, 168.0).x + e.n * proj.dir(320.0, 168.0).y + e.u * proj.dir(320.0, 168.0).z).unit();
        let hit = cast(&FLAT, f.pos, d, 1e-3).hit.expect("ground");
        assert!((hit.lon - 30.0).abs() < 0.01 && (hit.lat - 10.0).abs() < 0.01);
    }

    #[test]
    fn the_temperature_table_follows_the_day() {
        let t = ThermalTable::new(90.0, 1.6, 0.3);
        let noon = t.at(0.0, 0.0, 0.2, 200.0);
        let night = t.at(0.0, std::f64::consts::PI, 0.2, 200.0);
        let early = t.at(0.0, -0.75 * std::f64::consts::PI, 0.2, 200.0);
        assert!(noon > 250.0 && noon < 300.0, "noon {}", noon);
        assert!(night < noon - 50.0 && early < night + 5.0, "night {} early morning {}", night, early);
        // sand that holds little heat swings more than rock
        assert!(t.at(0.0, 0.0, 0.2, 60.0) > t.at(0.0, 0.0, 0.2, 600.0) && t.at(0.0, std::f64::consts::PI, 0.2, 60.0) < t.at(0.0, std::f64::consts::PI, 0.2, 600.0));
        // the winter pole is held at the frost point
        assert!((t.at(-85.0, 0.0, 0.2, 200.0) - t.t_frost).abs() < 0.5);
    }

    struct Real {
        assets: Assets,
        overview: Overview,
    }

    fn real() -> Option<Real> {
        let data = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("data");
        let file = crate::overview::path(&data);
        if !file.exists() {
            eprintln!("SKIP: the global map cache is not on this computer");
            return None;
        }
        let overview = Overview::load(&file).unwrap_or_else(|e| panic!("the global map cache {} does not open: {}", file.display(), e));
        let assets = crate::session::test_assets(&data)?;
        Some(Real { assets, overview })
    }

    /// The first moment from `from` (every minute) at which the orbiter is over ground where the Sun is higher (`day`) or
    /// lower than 30 degrees below the horizon.
    fn over(a: &Assets, node: Node, from: f64, day: bool) -> f64 {
        let mut t = from;
        loop {
            let f = crate::orbiter::fix(&a.astro, t, node).unwrap();
            let s = f.pos.unit().dot(f.sun);
            if (day && s > 0.7) || (!day && s < -0.5) {
                return t;
            }
            t += 60.0;
            assert!(t < from + 86_400.0);
        }
    }

    fn shoot(r: &Real, node: Node, unix: f64, cam: OrbitCam, mode: CamMode, name: &str) -> (Image, Fix) {
        shoot_with(r, node, unix, cam, mode, name, false)
    }

    fn shoot_with(r: &Real, node: Node, unix: f64, cam: OrbitCam, mode: CamMode, name: &str, two_exposures: bool) -> (Image, Fix) {
        let a = &r.assets;
        let f = crate::orbiter::fix(&a.astro, unix, node).unwrap();
        let e = enu(f.lon, f.lat);
        let snap = a.astro.snapshot(et_from_unix(unix)).unwrap();
        let sky = SkyModel::space(&Site { lon: f.lon, lat: f.lat, alt_m: f.alt_m }, &snap, &e, f.sunlit, 7);
        let t0 = std::time::Instant::now();
        let w = Weather::new(&a.astro, &Chaos::deterministic(), unix, Some(&r.overview)).unwrap();
        let t1 = std::time::Instant::now();
        let th = ThermalTable::new(w.ls_deg, w.sun_au, w.mean_tau);
        let t2 = std::time::Instant::now();
        let scene = OrbitScene {
            fix: &f,
            enu: e,
            sky: &sky,
            stars: a.sky.as_ref().map(|s| &s.catalog),
            milky: a.sky.as_ref().and_then(|s| s.milkyway.as_ref()),
            bodies: Some(&a.bodies),
            crafts: Vec::new(),
            ground: Ground { overview: Some(&r.overview), mid: None, regions: Vec::new(), terrain: None, gens: Vec::new() },
            weather: &w,
            thermal: &th,
            seed: 7,
        };
        let img = render(&scene, &cam, &Settings { w: 640, h: 336, mode, gain: 1.0, frame: 1, speckle: 1.0, max_range: 0.0, two_exposures });
        let t3 = std::time::Instant::now();
        eprintln!(
            "{} {} at {:.1} {:.1} {:.0} km: weather {:.0} ms, temperatures {:.0} ms, picture {:.0} ms; Ls {:.0}, below {:?}",
            name,
            node.short(),
            f.lon,
            f.lat,
            f.alt_m / 1000.0,
            (t1 - t0).as_secs_f64() * 1000.0,
            (t2 - t1).as_secs_f64() * 1000.0,
            (t3 - t2).as_secs_f64() * 1000.0,
            w.ls_deg,
            w.at(f.lon, f.lat)
        );
        if let Ok(dir) = std::env::var("MARS_ORBVIEW_PNG") {
            let _ = write_png(&PathBuf::from(dir).join(format!("{}.png", name)), img.w, img.h, 3, &img.rgb);
        }
        (img, f)
    }

    fn mean(img: &Image, rows: std::ops::Range<usize>) -> f64 {
        let mut s = 0.0;
        for j in rows.clone() {
            s += img.rgb[j * img.w * 3..(j + 1) * img.w * 3].iter().map(|&v| v as f64).sum::<f64>();
        }
        s / (rows.len() * img.w * 3) as f64
    }

    #[test]
    fn the_terminator_is_where_the_sun_is_at_the_moment_of_the_picture_not_at_that_of_the_weather() {
        let Some(r) = real() else { return };
        let a = &r.assets;
        // the weather of the planet is made again only every ten minutes of the game; here it is 50 minutes old, in which
        // Mars turns by some 12 degrees
        let t0 = crate::clock::unix_from_ymdhms(2026, 12, 23, 0, 0, 0.0);
        let t1 = t0 + 3000.0;
        let w = Weather::new(&a.astro, &Chaos::deterministic(), t0, None).unwrap();
        let th = ThermalTable::new(w.ls_deg, w.sun_au, w.mean_tau);
        let f = crate::orbiter::fix(&a.astro, t1, Node::Lmo).unwrap();
        let e = enu(f.lon, f.lat);
        let snap = a.astro.snapshot(et_from_unix(t1)).unwrap();
        let sky = SkyModel::space(&Site { lon: f.lon, lat: f.lat, alt_m: f.alt_m }, &snap, &e, f.sunlit, 7);
        let scene = OrbitScene { fix: &f, enu: e, sky: &sky, stars: None, milky: None, bodies: None, crafts: Vec::new(), ground: FLAT, weather: &w, thermal: &th, seed: 7 };
        let look = Look::of(CamMode::Visible, f.sun);
        // the evening terminator on the equator at the moment of the picture: 90 degrees east of the place under the Sun
        let sunset = f.sun.y.atan2(f.sun.x) / DEG + 90.0;
        let at = |lon: f64| {
            let le = enu(lon, 0.0);
            let g = GroundHit { t_km: 1000.0, lon, lat: 0.0, h_m: 0.0, n_local: [0.0, 0.0, 1.0], n_bf: le.u, up: le.u, fp_m: 1000.0 };
            (scene.ground_light(&g, 0.3, &look), le.u.dot(w.sun_bf), scene.temperature(&g, [0.25; 3], 250.0, -le.u, &Look::of(CamMode::Thermal, f.sun), w.at(g.lon, g.lat)))
        };
        let ((day, _, mu_day), _, t_day) = at(sunset - 3.0);
        let ((night, _, mu_night), old_mu, t_night) = at(sunset + 3.0);
        assert!(old_mu > 0.1, "the old weather's Sun still shines 3 degrees past the sunset of the picture: {}", old_mu);
        assert!(mu_day > 0.0 && day > 0.0, "the Sun is up just before the sunset: mu {} direct {}", mu_day, day);
        assert!(mu_night < 0.0 && night == 0.0, "and down just after it: mu {} direct {}", mu_night, night);
        assert!(t_day > t_night, "the ground cools past the terminator of the picture: {} K then {} K", t_day, t_night);
    }

    #[test]
    fn twilit_ground_straight_below_is_exposed_like_the_rover_s_camera_does_not_blown_out() {
        let Some(r) = real() else { return };
        let start = crate::clock::unix_from_ymdhms(2026, 12, 23, 0, 0, 0.0);
        // the first minute at which the Sun is 10 to 15 degrees below the horizon of the place under LMO
        let mut t = start;
        loop {
            let f = crate::orbiter::fix(&r.assets.astro, t, Node::Lmo).unwrap();
            let s = f.pos.unit().dot(f.sun);
            if s < -(10.0 * DEG).sin() && s > -(15.0 * DEG).sin() {
                break;
            }
            t += 60.0;
            assert!(t < start + 86_400.0);
        }
        let (img, _) = shoot(&r, Node::Lmo, t, OrbitCam { yaw: 0.0, pitch: -90.0 * DEG, fov: 40.0 * DEG, roll: 0.0 }, CamMode::Visible, "lmo_twilight_nadir");
        let m = mean(&img, 0..img.h);
        let white = img.rgb.chunks(3).filter(|p| p.iter().all(|&v| v > 235)).count();
        assert!(m < 160.0 && white * 20 < img.w * img.h, "the twilight is not blown out: mean {:.0}, {} white pixels", m, white);
        assert!(m > 3.0, "nor black: mean {:.1}", m);
    }

    #[test]
    fn an_orbiter_sees_the_lit_ground_below_and_the_stars_over_the_night_limb() {
        let Some(r) = real() else { return };
        let start = crate::clock::unix_from_ymdhms(2026, 12, 23, 0, 0, 0.0);
        let day = over(&r.assets, Node::Lmo, start, true);
        let (img, _) = shoot(&r, Node::Lmo, day, OrbitCam { yaw: 0.0, pitch: -90.0 * DEG, fov: 40.0 * DEG, roll: 0.0 }, CamMode::Visible, "lmo_day_nadir");
        let m = mean(&img, 0..img.h);
        assert!(m > 40.0 && m < 200.0, "the lit ground below is exposed for: mean {}", m);
        assert!(img.depth.iter().all(|d| d.is_finite()), "the whole view straight down is ground");

        // over the night side the camera looks up over the limb: the ground is dark and the stars are out
        let night = over(&r.assets, Node::Lmo, start, false);
        let (img, f) = shoot(&r, Node::Lmo, night, OrbitCam { yaw: 90.0 * DEG, pitch: -18.0 * DEG, fov: 60.0 * DEG, roll: 0.0 }, CamMode::Visible, "lmo_night_limb");
        assert!(!f.sunlit || f.pos.unit().dot(f.sun) < -0.4);
        let space = img.depth.iter().filter(|d| d.is_infinite()).count();
        assert!(space > img.w * img.h / 4, "most of the upper picture is space: {}", space);
        let stars = (0..img.w * img.h).filter(|&k| img.depth[k].is_infinite() && img.rgb[3 * k..3 * k + 3].iter().any(|&v| v > 120)).count();
        assert!(stars >= 5, "{} star pixels", stars);
    }

    #[test]
    fn two_exposures_show_the_stars_over_the_lit_limb_and_leave_the_ground_as_it_was() {
        let Some(r) = real() else { return };
        if r.assets.sky.is_none() {
            eprintln!("skipped: no star catalogue");
            return;
        }
        let start = crate::clock::unix_from_ymdhms(2026, 12, 23, 0, 0, 0.0);
        let day = over(&r.assets, Node::Mpo, start, true);
        let f = crate::orbiter::fix(&r.assets.astro, day, Node::Mpo).unwrap();
        let dip = (MARS_A / 1000.0 / f.pos.norm()).acos() / DEG;
        let cam = OrbitCam { yaw: 0.0, pitch: -dip * DEG, fov: 30.0 * DEG, roll: 0.0 };
        let (one, _) = shoot_with(&r, Node::Mpo, day, cam, CamMode::Visible, "mpo_day_limb_one", false);
        let (two, _) = shoot_with(&r, Node::Mpo, day, cam, CamMode::Visible, "mpo_day_limb_two", true);
        let n = one.w * one.h;
        let space = |img: &Image| (0..n).filter(|&k| img.depth[k].is_infinite()).collect::<Vec<_>>();
        assert_eq!(space(&one), space(&two), "the same picture");
        let lit = |img: &Image, k: usize| img.rgb[3 * k..3 * k + 3].iter().any(|&v| v > 60);
        // in the open space over the limb the sky of the day side is black with one exposure (only the glow of the limb beside
        // the disc shows), with two the stars are out
        let high: Vec<usize> = space(&one).into_iter().filter(|&k| (k / one.w + 8..(k / one.w + 40).min(one.h)).all(|j| one.depth[j * one.w + k % one.w].is_infinite())).collect();
        assert!(high.len() > n / 10, "{} pixels of open space", high.len());
        let (stars_one, stars_two) = (high.iter().filter(|&&k| lit(&one, k)).count(), high.iter().filter(|&&k| lit(&two, k)).count());
        assert!(stars_two > 5 * stars_one + 200, "stars in open space: {} with one exposure, {} with two", stars_one, stars_two);
        let top = (0..one.w * 40).filter(|&k| lit(&one, k)).count();
        assert_eq!(top, 0, "the top of the picture, far from Mars, is black with one exposure");
        // the ground keeps its exposure, to the last level of rounding
        let mut worst = 0i32;
        for k in (0..n).filter(|&k| one.depth[k].is_finite()) {
            for c in 0..3 {
                worst = worst.max((one.rgb[3 * k + c] as i32 - two.rgb[3 * k + c] as i32).abs());
            }
        }
        assert!(worst <= 1, "the ground changed by {} levels", worst);
        // the thermal camera spreads the cold sky over a range of its own, the ground keeps its own
        let (t_one, _) = shoot_with(&r, Node::Mpo, day, cam, CamMode::Thermal, "mpo_thermal_one", false);
        let (t_two, _) = shoot_with(&r, Node::Mpo, day, cam, CamMode::Thermal, "mpo_thermal_two", true);
        let spread = |img: &Image| {
            let v: Vec<i32> = high.iter().map(|&k| img.rgb[3 * k..3 * k + 3].iter().map(|&x| x as i32).sum()).collect();
            v.iter().max().unwrap() - v.iter().min().unwrap()
        };
        assert!(spread(&t_two) > spread(&t_one) + 30, "the sky's own range shows it: {} against {}", spread(&t_two), spread(&t_one));
        let ground_diff = (0..n).filter(|&k| t_one.depth[k].is_finite()).filter(|&k| t_one.rgb[3 * k..3 * k + 3] != t_two.rgb[3 * k..3 * k + 3]).count();
        assert_eq!(ground_diff, 0, "the thermal ground is as it was");
    }

    #[test]
    fn the_limb_of_a_dusty_planet_glows_and_the_other_cameras_draw() {
        let Some(r) = real() else { return };
        let start = crate::clock::unix_from_ymdhms(2026, 12, 23, 0, 0, 0.0);
        let day = over(&r.assets, Node::Mpo, start, true);
        // the horizon from 4600 km is some 40 degrees below the horizontal
        let f = crate::orbiter::fix(&r.assets.astro, day, Node::Mpo).unwrap();
        let dip = (MARS_A / 1000.0 / f.pos.norm()).acos() / DEG;
        let cam = OrbitCam { yaw: 0.0, pitch: -dip * DEG, fov: 30.0 * DEG, roll: 0.0 };
        let (img, _) = shoot(&r, Node::Mpo, day, cam, CamMode::Visible, "mpo_day_limb");
        assert!(img.depth[(img.h - 4) * img.w + img.w / 2].is_finite() && img.depth[4 * img.w + img.w / 2].is_infinite(), "ground below, space above");
        for (mode, name) in [(CamMode::Thermal, "mpo_thermal"), (CamMode::Nir, "mpo_nir"), (CamMode::Uv, "mpo_uv"), (CamMode::Multispectrum, "mpo_multi"), (CamMode::Elevation3d, "mpo_elev"), (CamMode::Slope3d, "mpo_slope"), (CamMode::Radar, "mpo_radar"), (CamMode::Lidar, "mpo_lidar"), (CamMode::ThermalTriple, "mpo_ttriple"), (CamMode::LowLight, "mpo_night")] {
            let (img, _) = shoot(&r, Node::Mpo, day, OrbitCam { yaw: 0.0, pitch: -(dip + 8.0) * DEG, fov: 40.0 * DEG, roll: 0.0 }, mode, name);
            let m = mean(&img, img.h / 2..img.h);
            assert!(m > 8.0 && m < 245.0, "{:?}: mean {}", mode, m);
        }
    }

    /// The sky of the orbiter `node` at `unix`, with Phobos alone in it, and the direction of Phobos in the body-fixed frame.
    fn phobos_sky(a: &Assets, node: Node, unix: f64) -> (Fix, Enu, SkyModel, globe::Globe, V3) {
        let f = crate::orbiter::fix(&a.astro, unix, node).unwrap();
        let e = enu(f.lon, f.lat);
        let snap = a.astro.snapshot(et_from_unix(unix)).unwrap();
        let mut sky = SkyModel::space(&Site { lon: f.lon, lat: f.lat, alt_m: f.alt_m }, &snap, &e, f.sunlit, 7);
        sky.globes.retain(|g| g.body == crate::bodies::Body::Phobos);
        let g = sky.globes[0].clone();
        let bf = (e.e * g.dir.x + e.n * g.dir.y + e.u * g.dir.z).unit();
        (f, e, sky, g, bf)
    }

    /// The picture of the camera of MPO pointed at Phobos (0.2 degrees), with the maps of the bodies and without them, and the
    /// pixels that the disc of Phobos covers.
    fn at_phobos(r: &Real, unix: f64, mode: CamMode) -> (Image, Image, Vec<bool>, globe::Globe) {
        at_phobos_in(r, unix, mode, 0.2)
    }

    fn at_phobos_in(r: &Real, unix: f64, mode: CamMode, fov_deg: f64) -> (Image, Image, Vec<bool>, globe::Globe) {
        let a = &r.assets;
        let (f, e, sky, g, _) = phobos_sky(a, Node::Mpo, unix);
        let w = Weather::new(&a.astro, &Chaos::deterministic(), unix, Some(&r.overview)).unwrap();
        let th = ThermalTable::new(w.ls_deg, w.sun_au, w.mean_tau);
        let cam = OrbitCam { yaw: g.dir.x.atan2(g.dir.y), pitch: g.dir.z.asin(), fov: fov_deg * DEG, roll: 0.0 };
        let set = Settings { w: 320, h: 168, mode, gain: 1.0, frame: 1, speckle: 1.0, max_range: 0.0, two_exposures: false };
        let shot = |bodies| {
            let scene = OrbitScene { fix: &f, enu: e, sky: &sky, stars: None, milky: None, bodies, crafts: Vec::new(), ground: Ground { overview: Some(&r.overview), mid: None, regions: Vec::new(), terrain: None, gens: Vec::new() }, weather: &w, thermal: &th, seed: 7 };
            render(&scene, &cam, &set)
        };
        let proj = Projector::new(cam.yaw, cam.pitch, cam.fov, set.w, set.h);
        let mut disc = vec![[f32::NAN; 3]; set.w * set.h];
        globe::paint_active(&g, &mut disc, &proj, &a.bodies, globe::Active::Radar);
        (shot(Some(&a.bodies)), shot(None), disc.iter().map(|d| d[0].is_finite()).collect(), g)
    }

    #[test]
    fn phobos_in_front_of_mars_is_drawn_in_front_of_it_in_every_camera_and_one_behind_it_is_not() {
        let Some(r) = real() else { return };
        let a = &r.assets;
        if a.bodies.map_now(crate::bodies::Body::Phobos, crate::bodies::Band::Vis).is_err() {
            eprintln!("SKIP: no map of Phobos");
            return;
        }
        // in front of Mars, lit, as MPO sees it at this moment (25 806 km to the ground behind it, 17 969 km to Phobos)
        let transit = crate::clock::unix_from_ymdhms(2026, 12, 24, 13, 9, 0.0);
        let (f, _, _, g, bf) = phobos_sky(a, Node::Mpo, transit);
        assert!(g.lit && !hidden_from(f.pos, bf, g.dist_km) && hidden_from(f.pos, bf, f64::INFINITY), "a transit");
        for mode in [CamMode::Visible, CamMode::Thermal, CamMode::Radar, CamMode::Lidar, CamMode::Elevation3d, CamMode::Multispectrum] {
            let (with, without, disc, _) = at_phobos(&r, transit, mode);
            let n = disc.iter().filter(|&&d| d).count();
            assert!(n > 2000, "{:?}: a disc of {} pixels", mode, n);
            assert!(without.depth.iter().all(|d| d.is_finite()), "{:?}: all of the picture is Mars behind it", mode);
            // the disc is the body, of the sky; the ground around it is as it was
            let changed = (0..disc.len()).filter(|&k| disc[k] && with.rgb[3 * k..3 * k + 3] != without.rgb[3 * k..3 * k + 3]).count();
            assert!(changed * 10 >= n * 9, "{:?}: {} of the {} pixels of the disc show it", mode, changed, n);
            assert!((0..disc.len()).all(|k| with.depth[k].is_infinite() == disc[k]), "{:?}: the depth is that of the ground around the disc only", mode);
            if mode == CamMode::Visible {
                // the exposure is that of Phobos, the body the camera is pointed at: neither black nor blown out
                let l = (0..disc.len()).filter(|&k| disc[k]).map(|k| with.rgb[3 * k..3 * k + 3].iter().map(|&v| v as f64).sum::<f64>() / 3.0).sum::<f64>() / n as f64;
                assert!((40.0..215.0).contains(&l), "Phobos at a mean of {:.0}", l);
            }
        }
        // the limb: Phobos half over the ground and half over space, a little before; the bodies are found by halving the time
        // between a moment with Mars behind the middle of Phobos and one without
        let (mut over, mut off) = (transit, transit);
        while { let (f, _, _, _, bf) = phobos_sky(a, Node::Mpo, off); hidden_from(f.pos, bf, f64::INFINITY) } {
            off -= 20.0;
            assert!(off > transit - 3600.0);
        }
        for _ in 0..20 {
            let mid = 0.5 * (over + off);
            let (f, _, _, _, bf) = phobos_sky(a, Node::Mpo, mid);
            if hidden_from(f.pos, bf, f64::INFINITY) { over = mid } else { off = mid }
        }
        for mode in [CamMode::Visible, CamMode::Radar, CamMode::Elevation3d] {
            let (with, without, disc, g) = at_phobos(&r, over, mode);
            assert!(g.lit, "lit at the limb");
            let on_ground = (0..disc.len()).filter(|&k| disc[k] && without.depth[k].is_finite()).count();
            let on_space = (0..disc.len()).filter(|&k| disc[k] && without.depth[k].is_infinite()).count();
            assert!(on_ground > 300 && on_space > 300, "{:?}: across the limb ({} over the ground, {} over space)", mode, on_ground, on_space);
            assert!((0..disc.len()).all(|k| if disc[k] { with.depth[k].is_infinite() } else { with.depth[k].to_bits() == without.depth[k].to_bits() }), "{:?}", mode);
            let shown = (0..disc.len()).filter(|&k| disc[k] && without.depth[k].is_finite() && with.rgb[3 * k..3 * k + 3] != without.rgb[3 * k..3 * k + 3]).count();
            assert!(shown * 10 >= on_ground * 9, "{:?}: {} of {}", mode, shown, on_ground);
        }
        // behind Mars, lit: the planet hides it, and the picture is the planet's alone
        let mut t = transit;
        let behind = loop {
            t += 60.0;
            assert!(t < transit + 3.0 * 86_400.0, "Phobos goes behind Mars");
            let (f, _, _, g, bf) = phobos_sky(a, Node::Mpo, t);
            // the middle of Phobos well inside the disc of Mars
            let tc = -f.pos.dot(bf);
            if g.lit && tc > 0.0 && (f.pos + bf * tc).norm() < 3000.0 && hidden_from(f.pos, bf, g.dist_km) {
                break t;
            }
        };
        for mode in [CamMode::Visible, CamMode::Thermal, CamMode::Radar, CamMode::Lidar, CamMode::Elevation3d] {
            let (with, without, disc, _) = at_phobos(&r, behind, mode);
            assert!(disc.iter().filter(|&&d| d).count() > 100);
            assert!(with.rgb == without.rgb && with.depth.iter().zip(&without.depth).all(|(a, b)| a.to_bits() == b.to_bits()), "{:?}: Phobos behind Mars is not seen", mode);
        }
    }

    /// A vehicle behind Phobos is hidden by it: the rover 7838 km behind the moon as MPO sees it at the transit of
    /// 2026-12-24 13:09 changes no pixel of a picture of one arc second that Phobos fills, in every camera; one in front of
    /// Phobos is drawn over it.
    #[test]
    fn a_vehicle_behind_phobos_is_hidden_by_it_and_one_in_front_of_it_is_drawn() {
        let Some(r) = real() else { return };
        let a = &r.assets;
        if a.bodies.map_now(crate::bodies::Body::Phobos, crate::bodies::Band::Vis).is_err() {
            eprintln!("SKIP: no map of Phobos");
            return;
        }
        // its other maps read before the pictures too (the radar and the lidar draw its relief): a map read in the background
        // between two of the pictures would change the second
        for band in [crate::bodies::Band::Nir, crate::bodies::Band::Uv, crate::bodies::Band::Elev] {
            let _ = a.bodies.map_now(crate::bodies::Body::Phobos, band);
        }
        let transit = crate::clock::unix_from_ymdhms(2026, 12, 24, 13, 9, 0.0);
        let (f, e, sky, g, _) = phobos_sky(a, Node::Mpo, transit);
        let rover = rover_craft(&f, &e, 128.953180509003, -2.844724474508, 0.0).expect("the rover on the side of Mars facing MPO");
        assert!(rover.range_km > g.dist_km + 7000.0, "{} km to the rover, {} km to Phobos", rover.range_km, g.dist_km);
        let w = Weather::new(&a.astro, &Chaos::deterministic(), transit, Some(&r.overview)).unwrap();
        let th = ThermalTable::new(w.ls_deg, w.sun_au, w.mean_tau);
        let cam = OrbitCam { yaw: rover.dir.x.atan2(rover.dir.y), pitch: rover.dir.z.asin(), fov: DEG / 3600.0, roll: 0.0 };
        let near = Craft { range_km: 5000.0, ..rover };
        for mode in [CamMode::Visible, CamMode::Thermal, CamMode::Radar, CamMode::Lidar, CamMode::Elevation3d] {
            let set = Settings { w: 320, h: 168, mode, gain: 1.0, frame: 1, speckle: 1.0, max_range: 0.0, two_exposures: false };
            let shot = |crafts: Vec<Craft>| {
                let scene = OrbitScene { fix: &f, enu: e, sky: &sky, stars: None, milky: None, bodies: Some(&a.bodies), crafts, ground: Ground { overview: Some(&r.overview), mid: None, regions: Vec::new(), terrain: None, gens: Vec::new() }, weather: &w, thermal: &th, seed: 7 };
                render(&scene, &cam, &set)
            };
            let (none, behind, front) = (shot(Vec::new()), shot(vec![rover]), shot(vec![near]));
            let proj = Projector::new(cam.yaw, cam.pitch, cam.fov, set.w, set.h);
            let mut disc = vec![f32::INFINITY; set.w * set.h];
            globe::mark_disc(&g, &mut disc, &proj);
            assert!(disc.iter().all(|d| d.is_finite()), "{:?}: Phobos fills the picture", mode);
            let changed = |img: &Image| (0..set.w * set.h).filter(|&k| img.rgb[3 * k..3 * k + 3] != none.rgb[3 * k..3 * k + 3]).count();
            assert_eq!(changed(&behind), 0, "{:?}: the rover behind Phobos changes nothing", mode);
            assert!(changed(&front) > 50, "{:?}: a vehicle in front of Phobos is drawn over it ({} pixels)", mode, changed(&front));
            assert!(behind.depth.iter().zip(&none.depth).all(|(a, b)| a.to_bits() == b.to_bits()), "{:?}: the depth stays that of the ground", mode);
        }
    }

    #[test]
    fn the_elevation_key_of_an_orbiter_gives_the_heights_of_the_ground_and_of_a_body_each_from_its_own_map() {
        let Some(r) = real() else { return };
        let Some(phobos) = r.assets.bodies.meta(crate::bodies::Body::Phobos, crate::bodies::Band::Elev).map(|m| (m.kmin, m.kmax)) else {
            eprintln!("SKIP: no relief map of Phobos");
            return;
        };
        let transit = crate::clock::unix_from_ymdhms(2026, 12, 24, 13, 9, 0.0);
        // Phobos over Mars: a scale for each
        let (with, _, _, _) = at_phobos_in(&r, transit, CamMode::Elevation3d, 0.2);
        let (lo, hi) = with.range.expect("the heights of the ground in the view");
        assert!(hi - lo >= 2.0 && (lo, hi) != (0.0, 2.0) && with.body_ranges == vec![("Phobos", phobos)], "{:?} {:?}", with.range, with.body_ranges);
        // Phobos filling the picture: its own scale alone
        let (with, _, disc, _) = at_phobos_in(&r, transit, CamMode::Elevation3d, 0.03);
        assert!(disc.iter().all(|&d| d) && with.depth.iter().all(|d| d.is_infinite()));
        assert_eq!((with.range, with.body_ranges), (None, vec![("Phobos", phobos)]));
        // the maps of the bodies left out: the ground alone, as before
        let (_, without, _, _) = at_phobos_in(&r, transit, CamMode::Elevation3d, 0.2);
        assert!(without.range.is_some() && without.body_ranges.is_empty());
    }
}
