//! The 2D maps: map layers (colour, infrared day/night, elevation, slope) drawn from the finest data that covers each
//! pixel (the 3D terrain around the rover, the ground model with its CTX imagery as fine as the pixels within 46 km of it,
//! the 60 km and 420 km windows, then the whole-planet picture), the conversion
//! between map pixels and longitude/latitude, and the elevation profile along a planned route.

use crate::gfx::Canvas;
use crate::overview::Overview;
use crate::ctx::Sampler;
use crate::orbview::{within_near, GEN_FP_M};
use crate::render::albedo_to_srgb;
use crate::terrain::{dec_albedo, Generator, Terrain, CELL0};
use crate::ui::Pace;
use crate::util::*;
use rayon::prelude::*;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, TryRecvError};
use std::sync::Arc;

/// Map scales that `--map-zoom` picks from: kilometres across the height of the map; 0 is the whole planet.
pub const EXTENTS_KM: [f64; 12] = [0.5, 1.0, 2.5, 5.0, 12.0, 30.0, 80.0, 200.0, 500.0, 1500.0, 4000.0, 0.0];
pub const DEFAULT_EXTENT_KM: f64 = 12.0;
/// The closest map: 30 m across its height, some 6 cm a pixel, finer than the cells of the terrain.
pub const MIN_EXTENT_KM: f64 = 0.03;
/// The widest map that is not the whole planet.
pub const MAX_EXTENT_KM: f64 = 4000.0;
/// What a step of the zoom multiplies the scale by: a quarter of a factor of 2.5 at the plain step, the whole 2.5 (about what
/// the steps of the first maps were) at the coarse one, and a sixteenth of it at the finest.
pub const ZOOM_PLAIN: f64 = 1.2574;
pub const ZOOM_COARSE: f64 = 2.5;
pub const ZOOM_FINE: f64 = 1.0594;
/// Extra pixels rendered around the visible map so the rover can move a little before a re-render.
pub const MARGIN: i32 = 32;
/// A map of a part of the planet whose centre is this far from the equator (degrees) is drawn round the pole: the usual map
/// of longitudes and latitudes would have an east-west scale that shrinks to nothing there. It stays a polar map until the
/// centre is `POLAR_MAP_LEAVE_LAT` or less from the equator, so that a rover near the border does not flip it back and forth.
pub const POLAR_MAP_LAT: f64 = 75.0;
pub const POLAR_MAP_LEAVE_LAT: f64 = 70.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Layer {
    Colour,
    IrDay,
    IrNight,
    Elevation,
    Slope,
}

impl Layer {
    pub const ALL: [Layer; 5] = [Layer::Colour, Layer::IrDay, Layer::IrNight, Layer::Elevation, Layer::Slope];

    pub fn label(self) -> &'static str {
        match self {
            Layer::Colour => "COLOUR",
            Layer::IrDay => "IR DAY",
            Layer::IrNight => "IR NIGHT",
            Layer::Elevation => "ELEVATION",
            Layer::Slope => "SLOPE",
        }
    }

    pub fn next(self) -> Layer {
        let i = Self::ALL.iter().position(|l| *l == self).unwrap_or(0);
        Self::ALL[(i + 1) % Self::ALL.len()]
    }
}

/// Map geometry: an equirectangular projection around a centre (longitude scaled by the cosine of the centre latitude), or,
/// within some 15 degrees of a pole, a map round the pole (`pole` is not 0), where the equirectangular one would stretch
/// the east-west scale without bound and could not show the pole itself.
#[derive(Clone, Copy, Debug)]
pub struct Geom {
    pub lon_c: f64,
    pub lat_c: f64,
    /// Pixels per degree of latitude.
    pub ppd: f64,
    pub cos_c: f64,
    pub w: i32,
    pub h: i32,
    /// 1 for a map round the north pole, -1 round the south pole, 0 for the usual map.
    pub pole: f64,
    /// A map round a pole has the pole fixed in the plane and this meridian leading up from it, whatever its centre.
    pub lon_up: f64,
}

impl Geom {
    /// The usual north-up map. In play it is only made for a centre below `POLAR_MAP_LAT` (nearer a pole the map is `polar`), so
    /// the clamp of the centre is never reached there.
    pub fn local(lon_c: f64, lat_c: f64, extent_km: f64, w: i32, h: i32) -> Geom {
        let lat_c = lat_c.clamp(-88.0, 88.0);
        let ppd = h as f64 / (extent_km * 1000.0 / M_PER_DEG);
        Geom { lon_c: wrap180(lon_c), lat_c, ppd, cos_c: (lat_c * DEG).cos().max(0.02), w, h, pole: 0.0, lon_up: 0.0 }
    }

    pub fn global(w: i32, h: i32) -> Geom {
        Geom { lon_c: 0.0, lat_c: 0.0, ppd: (w as f64 / 360.0).min(h as f64 / 180.0), cos_c: 1.0, w, h, pole: 0.0, lon_up: 0.0 }
    }

    /// A map `extent_km` across its height round the pole of the hemisphere of a centre (an azimuthal equidistant projection: a
    /// distance from the pole is a distance on the map, whatever the direction), with the meridian `lon_up` leading up.
    pub fn polar(lon_up: f64, lon_c: f64, lat_c: f64, extent_km: f64, w: i32, h: i32) -> Geom {
        let lat_c = lat_c.clamp(-90.0, 90.0);
        let ppd = h as f64 / (extent_km * 1000.0 / M_PER_DEG);
        Geom { lon_c: wrap180(lon_c), lat_c, ppd, cos_c: 1.0, w, h, pole: if lat_c < 0.0 { -1.0 } else { 1.0 }, lon_up: wrap180(lon_up) }
    }

    /// The geometry of a map `extent_km` across (0: the whole planet) around a centre.
    pub fn for_extent(extent_km: f64, lon_c: f64, lat_c: f64, w: i32, h: i32) -> Geom {
        if extent_km <= 0.0 {
            Geom::global(w, h)
        } else {
            Geom::local(lon_c, lat_c, extent_km, w, h)
        }
    }

    /// Where a place is on a map round a pole, in pixels from the pole (right, down). Seen from above a pole the longitudes
    /// run against the clock at the north pole and with it at the south pole.
    fn polar_px(&self, lon: f64, lat: f64) -> (f64, f64) {
        let r = (90.0 - self.pole * lat).clamp(0.0, 180.0) * self.ppd;
        let t = wrap180(lon - self.lon_up) * DEG;
        (-self.pole * r * t.sin(), -r * t.cos())
    }

    pub fn to_px(&self, lon: f64, lat: f64) -> (f64, f64) {
        if self.pole != 0.0 {
            let ((x, y), (cx, cy)) = (self.polar_px(lon, lat), self.polar_px(self.lon_c, self.lat_c));
            return (self.w as f64 / 2.0 + x - cx, self.h as f64 / 2.0 + y - cy);
        }
        (self.w as f64 / 2.0 + wrap180(lon - self.lon_c) * self.cos_c * self.ppd, self.h as f64 / 2.0 - (lat - self.lat_c) * self.ppd)
    }

    pub fn to_lonlat(&self, px: f64, py: f64) -> (f64, f64) {
        if self.pole != 0.0 {
            let (cx, cy) = self.polar_px(self.lon_c, self.lat_c);
            let (x, y) = (px - self.w as f64 / 2.0 + cx, py - self.h as f64 / 2.0 + cy);
            let r = x.hypot(y);
            let t = if r < 1e-9 { 0.0 } else { (-self.pole * x).atan2(-y) };
            return (wrap180(self.lon_up + t / DEG), self.pole * (90.0 - (r / self.ppd).min(180.0)));
        }
        (wrap180(self.lon_c + (px - self.w as f64 / 2.0) / (self.cos_c * self.ppd)), (self.lat_c - (py - self.h as f64 / 2.0) / self.ppd).clamp(-90.0, 90.0))
    }

    /// Whether a pixel is on the planet: the usual map has a black margin beyond the poles.
    pub fn on_planet(&self, px: f64, py: f64) -> bool {
        if self.pole != 0.0 {
            let (cx, cy) = self.polar_px(self.lon_c, self.lat_c);
            return (px - self.w as f64 / 2.0 + cx).hypot(py - self.h as f64 / 2.0 + cy) <= 180.0 * self.ppd;
        }
        (self.lat_c - (py - self.h as f64 / 2.0) / self.ppd).abs() <= 90.0
    }

    /// The direction on the map, as a unit vector (right, down), of a true bearing (degrees clockwise from north) at a place.
    pub fn bearing_dir(&self, lon: f64, lat: f64, bearing: f64) -> (f64, f64) {
        let (lo, la) = destination(lon, lat, bearing, 100.0);
        let ((x0, y0), (x1, y1)) = (self.to_px(lon, lat), self.to_px(lo, la));
        // a step across the antimeridian is the same step in the other way round
        let dx = if self.pole == 0.0 { wrap180(lo - lon) * self.cos_c * self.ppd } else { x1 - x0 };
        let dy = y1 - y0;
        let n = dx.hypot(dy);
        if n < 1e-12 {
            let (s, c) = (bearing * DEG).sin_cos();
            (s, -c)
        } else {
            (dx / n, dy / n)
        }
    }

    /// Metres per pixel along a meridian.
    pub fn m_per_px(&self) -> f64 {
        M_PER_DEG / self.ppd
    }

    /// The same projection on a bigger canvas (centre unchanged).
    pub fn grown(&self, by: i32) -> Geom {
        Geom { w: self.w + 2 * by, h: self.h + 2 * by, ..*self }
    }
}

/// What the layers are made from.
pub struct Sources<'a> {
    pub terrain: &'a Terrain,
    pub overview: Option<&'a Overview>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Src {
    Terrain,
    /// The ground model (`terrain::Generator`) made for the size of the pixel, where the 3D terrain is coarser.
    Gen,
    Near,
    Far,
    Overview,
}

impl<'a> Sources<'a> {
    /// The finest source that has data for a place at a map scale (metres per pixel); `None` outside all of them.
    fn pick(&self, layer: Layer, lon: f64, lat: f64, mpp: f64) -> Option<Src> {
        if mpp <= GEN_FP_M && matches!(layer, Layer::Colour | Layer::Elevation | Layer::Slope) {
            // the 3D terrain where its cells are as fine as the pixels (or the finest it has), else the ground model it is
            // made of, made for the size of the pixels (as the orbiters see it: CTX imagery, the relief and the rocks)
            if self.terrain_cell(lon, lat).is_some_and(|cell| cell <= mpp.max(CELL0) * (1.0 + 1e-9)) {
                return Some(Src::Terrain);
            }
            if within_near(&self.terrain.gen, lon, lat) {
                return Some(Src::Gen);
            }
        }
        self.coarse(layer, lon, lat, mpp)
    }

    /// The size of the cells of the finest level of the 3D terrain that holds a place.
    fn terrain_cell(&self, lon: f64, lat: f64) -> Option<f64> {
        let (x, y) = self.terrain.gen.world.to_xy(lon, lat);
        self.terrain.levels.iter().find(|lv| lv.covers(x, y)).map(|lv| lv.cell)
    }

    /// The finest source but the ground model (which a map shows while the ground model draws its pixels): the 3D
    /// terrain where its cells are finer than the 200 m window, the windows, then the whole-planet picture.
    fn coarse(&self, layer: Layer, lon: f64, lat: f64, mpp: f64) -> Option<Src> {
        let reg = &self.terrain.gen.region;
        if mpp > 1500.0 && self.overview.is_some() {
            return Some(Src::Overview);
        }
        if mpp <= GEN_FP_M && matches!(layer, Layer::Colour | Layer::Elevation | Layer::Slope) && self.terrain_cell(lon, lat).is_some_and(|cell| cell < Self::native_m(Src::Near)) {
            return Some(Src::Terrain);
        }
        if reg.dem_near.contains(lon, lat) {
            Some(Src::Near)
        } else if reg.dem_far.contains(lon, lat) {
            Some(Src::Far)
        } else if self.overview.is_some() {
            Some(Src::Overview)
        } else {
            None
        }
    }

    /// Native resolution of a source in metres, so shading differences are not taken over less than a post.
    fn native_m(from: Src) -> f64 {
        match from {
            Src::Terrain | Src::Gen => 0.5,
            Src::Near => 200.0,
            Src::Far => 800.0,
            Src::Overview => 7400.0,
        }
    }

    fn generator(&self) -> &'a Generator {
        let terrain: &'a Terrain = self.terrain;
        &terrain.gen
    }

    /// The cell of the ground model the size of a pixel (`mpp` metres) at a place.
    fn gen_cell(&self, lon: f64, lat: f64, mpp: f64, sm: &mut Option<Sampler<'a>>) -> crate::terrain::Cell {
        let gen = self.generator();
        let (x, y) = gen.world.to_xy(lon, lat);
        gen.cell(x, y, mpp.max(CELL0), sm.get_or_insert_with(|| gen.sampler()))
    }

    /// The height of a place in a map of `mpp` metres a pixel (`sm` reads the imagery of the ground model).
    fn height(&self, from: Src, lon: f64, lat: f64, mpp: f64, sm: &mut Option<Sampler<'a>>) -> f32 {
        let reg = &self.terrain.gen.region;
        match from {
            Src::Terrain => {
                let (x, y) = self.terrain.gen.world.to_xy(lon, lat);
                self.terrain.height(x, y)
            }
            Src::Gen => self.gen_cell(lon, lat, mpp, sm).h,
            Src::Near => reg.dem_near.sample_cubic(0, lon, lat),
            Src::Far => reg.dem_far.sample_cubic(0, lon, lat),
            Src::Overview => self.overview.map_or(0.0, |o| o.elevation(lon, lat)),
        }
    }

    /// Elevation (m) of a place from the best data (also used for readouts).
    pub fn elevation(&self, lon: f64, lat: f64) -> f32 {
        self.pick(Layer::Elevation, lon, lat, 20.0).map_or(0.0, |from| self.height(from, lon, lat, 20.0, &mut None))
    }

    /// Slope in degrees at a place from the best data.
    pub fn slope(&self, lon: f64, lat: f64) -> f32 {
        self.pick(Layer::Slope, lon, lat, 20.0).map_or(0.0, |from| self.slope_from(from, lon, lat, 20.0, &mut None))
    }

    fn slope_from(&self, from: Src, lon: f64, lat: f64, mpp: f64, sm: &mut Option<Sampler<'a>>) -> f32 {
        let reg = &self.terrain.gen.region;
        match from {
            Src::Terrain => {
                let (x, y) = self.terrain.gen.world.to_xy(lon, lat);
                self.terrain.slope_deg(x, y, (mpp * 0.7).clamp(0.5, 20.0))
            }
            Src::Gen => {
                // as `Terrain::slope_deg` measures it
                let gen = self.generator();
                let (x, y) = gen.world.to_xy(lon, lat);
                let span = (mpp * 0.7).max(0.5);
                let sm = sm.get_or_insert_with(|| gen.sampler());
                let mut h = |dx: f64, dy: f64| gen.cell(x + dx, y + dy, mpp.max(CELL0), sm).h;
                let hx = (h(span, 0.0) - h(-span, 0.0)) / (2.0 * span as f32);
                let hy = (h(0.0, span) - h(0.0, -span)) / (2.0 * span as f32);
                hx.hypot(hy).atan().to_degrees()
            }
            Src::Near => reg.dem_near.slope(0, lon, lat).atan().to_degrees(),
            Src::Far => reg.dem_far.slope(0, lon, lat).atan().to_degrees(),
            Src::Overview => self.overview.map_or(0.0, |o| o.slope_deg(lon, lat)),
        }
    }

    fn colour(&self, from: Src, lon: f64, lat: f64, mpp: f64, sm: &mut Option<Sampler<'a>>) -> [u8; 3] {
        let reg = &self.terrain.gen.region;
        let lin = |v: f32| (v / 255.0).clamp(0.0, 1.0).powi(2) * 1.12;
        let from_viking = |r: f32, g: f32, b: f32| albedo_to_srgb([lin(r), lin(g), lin(b) * 0.55]);
        match from {
            Src::Terrain => {
                let (x, y) = self.terrain.gen.world.to_xy(lon, lat);
                albedo_to_srgb(self.terrain.sample(x, y).albedo)
            }
            Src::Gen => albedo_to_srgb(self.gen_cell(lon, lat, mpp, sm).rgb.map(dec_albedo)),
            Src::Near | Src::Far => {
                let l = if from == Src::Near { reg.rgb_near.as_ref() } else { reg.rgb_far.as_ref() };
                match l {
                    Some(l) => from_viking(l.sample(0, lon, lat), l.sample(1, lon, lat), l.sample(2, lon, lat)),
                    None => [150, 110, 80],
                }
            }
            Src::Overview => match self.overview.and_then(|o| o.colour(lon, lat)) {
                Some(c) => from_viking(c[0], c[1], c[2]),
                None => [150, 110, 80],
            },
        }
    }

    fn infrared(&self, from: Src, night: bool, lon: f64, lat: f64) -> Option<f32> {
        let reg = &self.terrain.gen.region;
        match from {
            Src::Terrain | Src::Gen | Src::Near | Src::Far => {
                let (near, far) = if night { (&reg.night_near, &reg.night_far) } else { (&reg.day_near, &reg.day_far) };
                let l = if from == Src::Far { far } else { near };
                l.as_ref().map(|l| l.sample(0, lon, lat)).filter(|v| !v.is_nan())
            }
            Src::Overview => self.overview.and_then(|o| o.infrared(night, lon, lat)),
        }
    }

    /// Colour of one map pixel (`sm`: the sampler of the imagery of the ground model, one for each thread).
    #[cfg(test)]
    fn pixel(&self, layer: Layer, lon: f64, lat: f64, mpp: f64, range: Option<(f32, f32)>, sm: &mut Option<Sampler<'a>>) -> [u8; 3] {
        match self.pick(layer, lon, lat, mpp) {
            Some(from) => self.pixel_from(from, layer, lon, lat, mpp, range, sm),
            None => [20, 20, 26],
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn pixel_from(&self, from: Src, layer: Layer, lon: f64, lat: f64, mpp: f64, range: Option<(f32, f32)>, sm: &mut Option<Sampler<'a>>) -> [u8; 3] {
        match layer {
            Layer::Colour => self.colour(from, lon, lat, mpp, sm),
            Layer::IrDay | Layer::IrNight => match self.infrared(from, layer == Layer::IrNight, lon, lat) {
                Some(v) => {
                    let g = ((v - 30.0) / 205.0).clamp(0.0, 1.0);
                    let g = (g.powf(0.9) * 255.0) as u8;
                    [g, g, g]
                }
                None => [24, 24, 30],
            },
            Layer::Elevation => {
                let mut height = |lon: f64, lat: f64| self.height(from, lon, lat, mpp, sm);
                let h = height(lon, lat);
                let d = mpp.max(Self::native_m(from));
                let (dl, dp) = (d / (M_PER_DEG * (lat * DEG).cos().abs().max(0.05)), d / M_PER_DEG);
                let (hx, hy) = ((height(lon + dl, lat) - height(lon - dl, lat)) as f64 / (2.0 * d), (height(lon, lat + dp) - height(lon, lat - dp)) as f64 / (2.0 * d));
                relief_colour(h, hx, hy, range)
            }
            Layer::Slope => slope_colour(self.slope_from(from, lon, lat, mpp, sm)),
        }
    }
}

/// The colour of a pixel of the elevation map: its height `h` on the scale (spread over `range` on a local map), shaded by
/// its slope (`hx`, `hy`: the rise east and north) in a light from the north-west, 38 degrees up.
fn relief_colour(h: f32, hx: f64, hy: f64, range: Option<(f32, f32)>) -> [u8; 3] {
    let (la, le) = (315.0 * DEG, 38.0 * DEG);
    let n = V3::new(-hx, -hy, 1.0).unit();
    let l = V3::new(la.sin() * le.cos(), la.cos() * le.cos(), le.sin());
    let shade = (0.45 + 0.75 * (n.dot(l) / le.sin()).clamp(0.0, 1.6)).clamp(0.25, 1.4) as f32;
    let c = match range {
        Some((lo, hi)) => local_elevation_colour((h - lo) / (hi - lo).max(1.0)),
        None => elevation_colour(h),
    };
    [(c[0] as f32 * shade).min(255.0) as u8, (c[1] as f32 * shade).min(255.0) as u8, (c[2] as f32 * shade).min(255.0) as u8]
}

fn ramp(stops: &[(f32, [u8; 3])], v: f32) -> [u8; 3] {
    if v <= stops[0].0 {
        return stops[0].1;
    }
    for w in stops.windows(2) {
        if v <= w[1].0 {
            let t = (v - w[0].0) / (w[1].0 - w[0].0);
            return [0, 1, 2].map(|k| (w[0].1[k] as f32 + (w[1].1[k] as f32 - w[0].1[k] as f32) * t) as u8);
        }
    }
    stops[stops.len() - 1].1
}

const ELEVATION_STOPS: [(f32, [u8; 3]); 9] = [
    (-8000.0, [50, 10, 110]),
    (-5000.0, [30, 60, 200]),
    (-2000.0, [30, 170, 190]),
    (0.0, [60, 190, 90]),
    (2000.0, [205, 205, 70]),
    (5000.0, [215, 130, 50]),
    (10_000.0, [150, 80, 50]),
    (15_000.0, [205, 185, 175]),
    (21_000.0, [255, 255, 255]),
];

const SLOPE_STOPS: [(f32, [u8; 3]); 6] = [(0.0, [25, 110, 45]), (8.0, [70, 190, 70]), (15.0, [230, 220, 60]), (25.0, [240, 140, 40]), (35.0, [230, 60, 50]), (50.0, [150, 0, 60])];

pub fn elevation_colour(m: f32) -> [u8; 3] {
    ramp(&ELEVATION_STOPS, m)
}

/// Colours for a local map, spread over the heights it actually shows (0 = lowest, 1 = highest).
const LOCAL_STOPS: [(f32, [u8; 3]); 7] = [
    (0.0, [40, 20, 120]),
    (0.17, [30, 90, 200]),
    (0.33, [40, 180, 170]),
    (0.5, [110, 200, 80]),
    (0.67, [225, 200, 70]),
    (0.83, [215, 130, 50]),
    (1.0, [245, 240, 235]),
];

pub fn local_elevation_colour(t: f32) -> [u8; 3] {
    ramp(&LOCAL_STOPS, t)
}

pub fn slope_colour(deg: f32) -> [u8; 3] {
    ramp(&SLOPE_STOPS, deg)
}

/// Legend entries (value, colour, label) of a layer, for the side panel.
pub fn legend(layer: Layer, range: Option<(f32, f32)>) -> Vec<([u8; 3], String)> {
    match layer {
        Layer::Elevation => match range {
            Some((lo, hi)) => (0..5).map(|i| i as f32 / 4.0).map(|t| (local_elevation_colour(t), format!("{:+.0}", lo + (hi - lo) * t))).collect(),
            None => [-8000.0f32, -4000.0, 0.0, 8000.0, 21_000.0].iter().map(|&v| (elevation_colour(v), format!("{:+.0}", v))).collect(),
        },
        Layer::Slope => [0.0f32, 8.0, 15.0, 25.0, 35.0, 50.0].iter().map(|&v| (slope_colour(v), format!("{:.0}\u{b0}", v))).collect(),
        Layer::IrDay | Layer::IrNight => [("cold", 40u8), ("", 100), ("", 170), ("warm", 235)].iter().map(|&(l, g)| ([g, g, g], l.to_string())).collect(),
        Layer::Colour => Vec::new(),
    }
}

pub struct Raster {
    pub geom: Geom,
    pub rgb: Vec<u8>,
    /// Lowest and highest elevation the colours of a local elevation map are spread over.
    pub range: Option<(f32, f32)>,
}

/// Lowest and highest elevation on a coarse grid over the view (None when nothing is covered).
fn elevation_range(src: &Sources, geom: &Geom) -> Option<(f32, f32)> {
    let (mut lo, mut hi) = (f32::MAX, f32::MIN);
    for j in 0..18 {
        for i in 0..24 {
            let (lon, lat) = geom.to_lonlat((i as f64 + 0.5) / 24.0 * geom.w as f64, (j as f64 + 0.5) / 18.0 * geom.h as f64);
            if src.pick(Layer::Elevation, lon, lat, geom.m_per_px()).is_some() {
                let h = src.elevation(lon, lat);
                lo = lo.min(h);
                hi = hi.max(h);
            }
        }
    }
    (lo <= hi).then(|| {
        let pad = ((hi - lo) * 0.04).max(2.0);
        (lo - pad, hi + pad)
    })
}

impl Raster {
    /// Puts in pixels (their numbers, and their colours).
    fn put(&mut self, px: &[(usize, [u8; 3])]) {
        for &(i, c) in px {
            self.rgb[i * 3..i * 3 + 3].copy_from_slice(&c);
        }
    }
}

/// Draws a layer for a geometry from the best data (rows in parallel).
pub fn render_raster(layer: Layer, geom: Geom, src: &Sources) -> Raster {
    let (mut raster, gen) = render_base(layer, geom, src);
    if let Some(mask) = gen {
        if let Some(px) = gen_pixels(&src.terrain.gen, layer, &raster.geom, raster.range, &mask, &AtomicBool::new(false)) {
            raster.put(&px);
        }
    }
    raster
}

/// A layer drawn at once, the pixels of the ground model (`Src::Gen`, which take long) from the coarser data under them;
/// and which pixels those are (None when the ground model draws none).
fn render_base(layer: Layer, geom: Geom, src: &Sources) -> (Raster, Option<Vec<bool>>) {
    let (w, h) = (geom.w as usize, geom.h as usize);
    let mpp = geom.m_per_px();
    let mut rgb = vec![0u8; w * h * 3];
    let mut mask = vec![false; w * h];
    let range = if layer == Layer::Elevation && mpp < 4000.0 { elevation_range(src, &geom) } else { None };
    rgb.par_chunks_mut(w * 3).zip(mask.par_chunks_mut(w)).enumerate().for_each(|(y, (row, gen_row))| {
        let mut sm = None;
        for x in 0..w {
            let (lon, lat) = geom.to_lonlat(x as f64 + 0.5, y as f64 + 0.5);
            // above the poles of the picture: black
            let c = if !geom.on_planet(x as f64 + 0.5, y as f64 + 0.5) {
                [0, 0, 0]
            } else {
                let mut from = src.pick(layer, lon, lat, mpp);
                if from == Some(Src::Gen) {
                    gen_row[x] = true;
                    from = src.coarse(layer, lon, lat, mpp);
                }
                from.map_or([20, 20, 26], |from| src.pixel_from(from, layer, lon, lat, mpp, range, &mut sm))
            };
            row[x * 3..x * 3 + 3].copy_from_slice(&c);
        }
    });
    let any = mask.contains(&true);
    (Raster { geom, rgb, range }, any.then_some(mask))
}

/// The pixels of a raster of `geom` (those of `mask`) as the ground model `gen` draws them, made for the size of the pixels:
/// their numbers and colours; None when `cancel` is set before they are all made. The relief layers take the slopes from
/// the heights of the neighbouring pixels (one cell of the model for each pixel).
fn gen_pixels(gen: &Generator, layer: Layer, geom: &Geom, range: Option<(f32, f32)>, mask: &[bool], cancel: &AtomicBool) -> Option<Vec<(usize, [u8; 3])>> {
    let (w, h) = (geom.w as usize, geom.h as usize);
    let cell = geom.m_per_px().max(CELL0);
    let ground = |x: f64, y: f64| {
        let (lon, lat) = geom.to_lonlat(x, y);
        gen.world.to_xy(lon, lat)
    };
    if layer == Layer::Colour {
        let rows: Option<Vec<Vec<(usize, [u8; 3])>>> = (0..h)
            .into_par_iter()
            .map(|y| {
                if cancel.load(Ordering::Relaxed) {
                    return None;
                }
                let mut sm = gen.sampler();
                Some(
                    (0..w)
                        .filter(|&x| mask[y * w + x])
                        .map(|x| {
                            let (gx, gy) = ground(x as f64 + 0.5, y as f64 + 0.5);
                            (y * w + x, albedo_to_srgb(gen.cell(gx, gy, cell, &mut sm).rgb.map(dec_albedo)))
                        })
                        .collect(),
                )
            })
            .collect();
        return rows.map(|r| r.concat());
    }
    // the heights at the centres of the pixels of the mask and of their neighbours (a grid one pixel wider all round)
    let gw = w + 2;
    let wanted = |gx: usize, gy: usize| {
        [(0i64, 0i64), (1, 0), (-1, 0), (0, 1), (0, -1)].iter().any(|&(dx, dy)| {
            let (px, py) = (gx as i64 - 1 + dx, gy as i64 - 1 + dy);
            px >= 0 && py >= 0 && (px as usize) < w && (py as usize) < h && mask[py as usize * w + px as usize]
        })
    };
    let rows: Option<Vec<Vec<f32>>> = (0..h + 2)
        .into_par_iter()
        .map(|gy| {
            if cancel.load(Ordering::Relaxed) {
                return None;
            }
            let mut sm = gen.sampler();
            Some(
                (0..gw)
                    .map(|gx| {
                        if !wanted(gx, gy) {
                            return f32::NAN;
                        }
                        let (x, y) = ground(gx as f64 - 0.5, gy as f64 - 0.5);
                        gen.cell(x, y, cell, &mut sm).h
                    })
                    .collect(),
            )
        })
        .collect();
    let heights = rows?.concat();
    let height = |x: usize, y: usize, dx: i64, dy: i64| heights[(y as i64 + 1 + dy) as usize * gw + (x as i64 + 1 + dx) as usize] as f64;
    let px = (0..h)
        .into_par_iter()
        .flat_map_iter(|y| {
            (0..w).filter(move |&x| mask[y * w + x]).map(move |x| {
                // the rise east and north from the differences across the pixel, along its row and along its column
                let (lon, lat) = geom.to_lonlat(x as f64 + 0.5, y as f64 + 0.5);
                let en = |dx: f64, dy: f64| {
                    let (lo, la) = geom.to_lonlat(x as f64 + 0.5 + dx, y as f64 + 0.5 + dy);
                    (wrap180(lo - lon) * M_PER_DEG * (lat * DEG).cos(), (la - lat) * M_PER_DEG)
                };
                let (((e1, n1), (e0, n0)), ((f1, m1), (f0, m0))) = ((en(1.0, 0.0), en(-1.0, 0.0)), (en(0.0, 1.0), en(0.0, -1.0)));
                let (a, b) = ((e1 - e0, n1 - n0), (f1 - f0, m1 - m0));
                let (da, db) = (height(x, y, 1, 0) - height(x, y, -1, 0), height(x, y, 0, 1) - height(x, y, 0, -1));
                let det = a.0 * b.1 - a.1 * b.0;
                let (hx, hy) = if det.abs() > 1e-9 && (da + db).is_finite() { ((da * b.1 - a.1 * db) / det, (a.0 * db - da * b.0) / det) } else { (0.0, 0.0) };
                let c = match layer {
                    Layer::Elevation => relief_colour(height(x, y, 0, 0) as f32, hx, hy, range),
                    _ => slope_colour(hx.hypot(hy).atan().to_degrees() as f32),
                };
                (y * w + x, c)
            })
        })
        .collect();
    Some(px)
}

/// Whether a raster rendered for `cached` still shows `view`: the view centre is well inside its margin and the longitude
/// scale (the cosine of the centre latitude) is the same to a fraction of a pixel at the far edges; a map round a pole keeps
/// the pole and the meridian that leads up the same.
fn shows(cached: &Geom, view: &Geom) -> bool {
    let (px, py) = cached.to_px(view.lon_c, view.lat_c);
    let (dx, dy) = (px - cached.w as f64 / 2.0, py - cached.h as f64 / 2.0);
    cached.pole == view.pole
        && cached.lon_up == view.lon_up
        && dx.abs() < (MARGIN - 4) as f64
        && dy.abs() < (MARGIN - 4) as f64
        && (view.cos_c / cached.cos_c - 1.0).abs() < 0.002
}

/// A rendered map kept while the view stays near it.
struct Cached {
    layer: Layer,
    ppd: f64,
    key: usize,
    has_overview: bool,
    raster: Raster,
    /// The pixels of the ground model, being drawn in the background (`gen_pixels`).
    refine: Option<Refine>,
}

struct Refine {
    pixels: Receiver<Vec<(usize, [u8; 3])>>,
    cancel: Arc<AtomicBool>,
}

impl Drop for Refine {
    fn drop(&mut self) {
        self.cancel.store(true, Ordering::Relaxed);
    }
}

pub struct MapState {
    pub layer: Layer,
    /// Kilometres across the height of the map; 0 is the whole planet.
    pub extent_km: f64,
    /// Map centre; `None` follows the vehicle on show (the rover, or the place under an orbiter).
    pub centre: Option<(f64, f64)>,
    /// Position under the mouse.
    pub cursor: Option<(f64, f64)>,
    pub drag_from: Option<(i32, i32)>,
    pub drag_moved: bool,
    /// Geometry of the last drawn map (so mouse positions can be turned into places).
    pub last: Option<Geom>,
    /// The meridian that leads up on the map while it is round a pole; kept for as long as the map stays near the pole.
    pub polar_up: Option<f64>,
    cache: Option<Cached>,
}

impl Default for MapState {
    fn default() -> Self {
        MapState { layer: Layer::Colour, extent_km: DEFAULT_EXTENT_KM, centre: None, cursor: None, drag_from: None, drag_moved: false, last: None, polar_up: None, cache: None }
    }
}

impl MapState {
    /// The geometry of the map for a centre: round the pole from `POLAR_MAP_LAT` on (and until the centre is `POLAR_MAP_LEAVE_LAT`
    /// again), with north up at the place the map first was a polar one (at a pole itself, as it is up for the camera, which
    /// has its azimuths from the grid of the start); the usual map of longitudes and latitudes elsewhere.
    pub fn geom(&mut self, lon: f64, lat: f64, w: i32, h: i32) -> Geom {
        let polar = !self.is_global() && (lat.abs() >= POLAR_MAP_LAT || (self.polar_up.is_some() && lat.abs() >= POLAR_MAP_LEAVE_LAT));
        if !polar {
            self.polar_up = None;
            return Geom::for_extent(self.extent_km, lon, lat, w, h);
        }
        let up = *self.polar_up.get_or_insert_with(|| wrap180(if lat > 0.0 { lon + 180.0 } else { lon }));
        Geom::polar(up, lon, lat, self.extent_km, w, h)
    }

    /// One step closer (the whole planet goes to the widest map); the closest map stays.
    pub fn zoom_in(&mut self, pace: Pace) {
        self.extent_km = if self.is_global() { MAX_EXTENT_KM } else { (self.extent_km / pace.pick(ZOOM_FINE, ZOOM_PLAIN, ZOOM_COARSE)).max(MIN_EXTENT_KM) };
    }

    /// One step farther; past the widest map is the whole planet.
    pub fn zoom_out(&mut self, pace: Pace) {
        let wider = self.extent_km * pace.pick(ZOOM_FINE, ZOOM_PLAIN, ZOOM_COARSE);
        self.extent_km = if self.is_global() || wider > MAX_EXTENT_KM { 0.0 } else { wider };
    }

    /// A scale from the typed value or the table: 0 (or less) is the whole planet, others stay between the closest and the
    /// widest map.
    pub fn set_extent(&mut self, km: f64) {
        if km.is_finite() {
            self.extent_km = if km <= 0.0 { 0.0 } else { km.clamp(MIN_EXTENT_KM, MAX_EXTENT_KM) };
        }
    }

    /// The scale number `n` of `EXTENTS_KM` (the last one if `n` is more).
    pub fn set_preset(&mut self, n: usize) {
        self.extent_km = EXTENTS_KM[n.min(EXTENTS_KM.len() - 1)];
    }

    pub fn is_global(&self) -> bool {
        self.extent_km <= 0.0
    }

    /// The raster to show for a view: reuses the cached one while the centre is within the margin.
    pub fn raster(&mut self, view: Geom, src: &Sources) -> &Raster {
        let key = src.terrain.gen.as_ref() as *const _ as usize;
        let has_overview = src.overview.is_some();
        let want = view.grown(MARGIN);
        let ok = self.cache.as_ref().is_some_and(|c| {
            c.layer == self.layer && c.key == key && c.has_overview == has_overview && (c.ppd - view.ppd).abs() < 1e-9 && shows(&c.raster.geom, &view)
        });
        if !ok {
            // the pixels of the ground model come later, from the background: the map shows at once
            self.cache = None;
            let (raster, gen) = render_base(self.layer, want, src);
            let refine = gen.map(|mask| {
                let (tx, pixels) = channel();
                let cancel = Arc::new(AtomicBool::new(false));
                let (gen, stop, layer, geom, range) = (src.terrain.gen.clone(), cancel.clone(), self.layer, raster.geom, raster.range);
                std::thread::spawn(move || {
                    if let Some(px) = gen_pixels(&gen, layer, &geom, range, &mask, &stop) {
                        let _ = tx.send(px);
                    }
                });
                Refine { pixels, cancel }
            });
            self.cache = Some(Cached { layer: self.layer, ppd: view.ppd, key, has_overview, raster, refine });
        }
        let c = self.cache.as_mut().expect("cache was just filled");
        if let Some(r) = &c.refine {
            match r.pixels.try_recv() {
                Ok(px) => {
                    c.raster.put(&px);
                    c.refine = None;
                }
                Err(TryRecvError::Disconnected) => c.refine = None,
                Err(TryRecvError::Empty) => {}
            }
        }
        &c.raster
    }

    /// Whether the ground model is still drawing pixels of the map in the background.
    pub fn refining(&self) -> bool {
        self.cache.as_ref().is_some_and(|c| c.refine.is_some())
    }

    pub fn forget(&mut self) {
        self.cache = None;
    }

    /// The elevation range of the cached local elevation map (for its legend).
    pub fn range(&self) -> Option<(f32, f32)> {
        self.cache.as_ref().and_then(|c| c.raster.range)
    }
}

/// Copies the part of a raster that shows `view` onto the canvas at (dx, dy), shifting by the centre difference. The view
/// fills `size` pixels of the layout: when it has more pixels (those of a scaled canvas) they are copied one for one.
pub fn blit_view(c: &mut Canvas, dx: i32, dy: i32, size: (i32, i32), view: &Geom, r: &Raster) {
    let (cx, cy) = r.geom.to_px(view.lon_c, view.lat_c);
    let (ox, oy) = ((cx - view.w as f64 / 2.0).round() as i32, (cy - view.h as f64 / 2.0).round() as i32);
    if (view.w, view.h) != size {
        let bg = crate::gfx::unpack(crate::gfx::pal::BG);
        let mut rgb: Vec<u8> = (0..view.w.max(0) as usize * view.h.max(0) as usize).flat_map(|_| bg).collect();
        for y in 0..view.h {
            let sy = y + oy;
            for x in 0..view.w {
                let sx = x + ox;
                if (0..r.geom.h).contains(&sy) && (0..r.geom.w).contains(&sx) {
                    let (i, o) = ((sy as usize * r.geom.w as usize + sx as usize) * 3, (y as usize * view.w as usize + x as usize) * 3);
                    rgb[o..o + 3].copy_from_slice(&r.rgb[i..i + 3]);
                }
            }
        }
        c.blit_rgb_scaled(dx, dy, size.0, size.1, view.w as usize, view.h as usize, &rgb);
        return;
    }
    for y in 0..view.h {
        let sy = y + oy;
        if sy < 0 || sy >= r.geom.h {
            continue;
        }
        for x in 0..view.w {
            let sx = x + ox;
            if sx < 0 || sx >= r.geom.w {
                continue;
            }
            let i = (sy as usize * r.geom.w as usize + sx as usize) * 3;
            c.put(dx + x, dy + y, crate::gfx::rgb(r.rgb[i], r.rgb[i + 1], r.rgb[i + 2]));
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct ProfilePt {
    pub dist_m: f64,
    pub h: f32,
    /// Slope over the step that ends here, degrees (positive = climbing).
    pub slope_deg: f32,
}

/// Elevation along a route (a polyline of lon/lat), about `n` points.
pub fn profile(src: &Sources, route: &[(f64, f64)], n: usize) -> Vec<ProfilePt> {
    let mut legs: Vec<(f64, f64)> = Vec::new();
    let mut total = 0.0;
    for w in route.windows(2) {
        let (d, b) = dist_bearing(w[0].0, w[0].1, w[1].0, w[1].1);
        legs.push((d, b));
        total += d;
    }
    if total < 1.0 || n < 2 {
        return Vec::new();
    }
    let step = total / (n - 1) as f64;
    let mut out: Vec<ProfilePt> = Vec::with_capacity(n);
    let mut leg = 0usize;
    for i in 0..n {
        let target = i as f64 * step;
        let mut passed: f64 = legs[..leg].iter().map(|l| l.0).sum();
        while leg + 1 < legs.len() && passed + legs[leg].0 < target {
            passed += legs[leg].0;
            leg += 1;
        }
        let into = (target - passed).clamp(0.0, legs[leg].0);
        let (lon, lat) = destination(route[leg].0, route[leg].1, legs[leg].1, into);
        let h = src.elevation(lon, lat);
        let slope = match out.last() {
            Some(p) if step > 0.0 => ((h - p.h) as f64 / step).atan().to_degrees() as f32,
            _ => 0.0,
        };
        out.push(ProfilePt { dist_m: target, h, slope_deg: slope });
    }
    if out.len() > 1 {
        out[0].slope_deg = out[1].slope_deg;
    }
    out
}

/// Average colour of a raster (for tests and fallbacks).
pub fn mean_colour(r: &Raster) -> [f32; 3] {
    let mut s = [0f64; 3];
    for p in r.rgb.chunks_exact(3) {
        for k in 0..3 {
            s[k] += p[k] as f64;
        }
    }
    let n = (r.rgb.len() / 3).max(1) as f64;
    [(s[0] / n) as f32, (s[1] / n) as f32, (s[2] / n) as f32]
}

/// Colour as a canvas colour.
pub fn canvas_colour(c: [u8; 3]) -> crate::gfx::Color {
    crate::gfx::rgb(c[0], c[1], c[2])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn projection_round_trips() {
        for (lon_c, lat_c, ext) in [(137.44, -4.59, 12.0), (-170.0, 60.0, 500.0), (10.0, -80.0, 80.0)] {
            let g = Geom::local(lon_c, lat_c, ext, 560, 440);
            let (px, py) = g.to_px(lon_c, lat_c);
            assert!((px - 280.0).abs() < 1e-9 && (py - 220.0).abs() < 1e-9);
            for (x, y) in [(10.0, 20.0), (500.0, 400.0), (280.0, 5.0)] {
                let (lo, la) = g.to_lonlat(x, y);
                let (bx, by) = g.to_px(lo, la);
                assert!((bx - x).abs() < 1e-6 && (by - y).abs() < 1e-6);
            }
        }
        // 12 km across the 440 px height
        let g = Geom::local(0.0, 0.0, 12.0, 560, 440);
        assert!((g.m_per_px() - 12_000.0 / 440.0).abs() < 1e-6);
        // the antimeridian is continuous
        let g = Geom::local(179.99, 0.0, 12.0, 560, 440);
        let (px, _) = g.to_px(-179.99, 0.0);
        assert!((px - (280.0 + 0.02 * g.ppd)).abs() < 1e-6, "{}", px);
        let g = Geom::global(800, 400);
        let (px, py) = g.to_px(-180.0, 90.0);
        assert!(px.abs() < 1e-9 && py.abs() < 1e-9);
        let (lo, la) = g.to_lonlat(400.0, 200.0);
        assert!(lo.abs() < 1e-9 && la.abs() < 1e-9);
    }

    #[test]
    fn a_map_round_a_pole_round_trips_keeps_distances_and_puts_north_where_it_belongs() {
        for (lat_c, lon_c) in [(90.0, 30.0), (89.99, -170.0), (-90.0, 0.0), (-80.0, 120.0), (80.0, 179.9)] {
            let g = Geom::polar(40.0, lon_c, lat_c, 12.0, 560, 440);
            assert_eq!(g.pole, lat_c.signum());
            let (px, py) = g.to_px(lon_c, lat_c);
            assert!((px - 280.0).abs() < 1e-6 && (py - 220.0).abs() < 1e-6, "{:?}", (px, py));
            for (x, y) in [(10.0, 20.0), (500.0, 400.0), (280.0, 5.0), (280.0, 220.0), (0.5, 439.5)] {
                let (lo, la) = g.to_lonlat(x, y);
                let (bx, by) = g.to_px(lo, la);
                assert!((bx - x).abs() < 1e-5 && (by - y).abs() < 1e-5, "{:?}: ({},{}) -> ({},{}) -> ({},{})", (lat_c, lon_c), x, y, lo, la, bx, by);
                assert!(g.on_planet(x, y));
            }
        }
        // the pole stays where it is in the picture while the centre moves, and a metre is a metre in every direction round it
        let (a, b) = (Geom::polar(0.0, 0.0, 89.0, 500.0, 560, 440), Geom::polar(0.0, 90.0, 85.0, 500.0, 560, 440));
        let (pa, pb) = (a.to_px(0.0, 90.0), b.to_px(0.0, 90.0));
        let (ca, cb) = (a.to_px(b.lon_c, b.lat_c), b.to_px(b.lon_c, b.lat_c));
        assert!(((pa.0 - ca.0) - (pb.0 - cb.0)).abs() < 1e-6 && ((pa.1 - ca.1) - (pb.1 - cb.1)).abs() < 1e-6);
        for bearing in [0.0, 70.0, 180.0, 300.0] {
            let (lo, la) = destination(0.0, 90.0, bearing, 20_000.0);
            let (x, y) = a.to_px(lo, la);
            let (x0, y0) = a.to_px(0.0, 90.0);
            assert!(((x - x0).hypot(y - y0) * a.m_per_px() - 20_000.0).abs() < 1.0, "{}", bearing);
        }
        // seen from above the north pole the meridian that leads up is straight above it and the longitudes run against the clock;
        // at the south pole with it
        for (pole, east_is_right) in [(1.0, false), (-1.0, true)] {
            let g = Geom::polar(25.0, 25.0, pole * 85.0, 500.0, 560, 440);
            let (px, py) = g.to_px(0.0, pole * 90.0);
            let (x, y) = g.to_px(25.0, pole * 80.0);
            assert!((x - px).abs() < 1e-6 && y < py, "{} {} {} {}", x, y, px, py);
            let (x, y) = g.to_px(25.0 + 90.0, pole * 80.0);
            assert!((y - py).abs() < 1e-6 && ((x > px) == east_is_right), "pole {}: {} {} {} {}", pole, x, y, px, py);
        }
    }

    #[test]
    fn a_bearing_has_its_direction_on_every_map() {
        let g = Geom::local(10.0, 40.0, 12.0, 560, 440);
        let (dx, dy) = g.bearing_dir(10.0, 40.0, 0.0);
        assert!(dx.abs() < 1e-3 && dy < -0.999, "{} {}", dx, dy);
        let (dx, dy) = g.bearing_dir(10.0, 40.0, 90.0);
        assert!(dx > 0.999 && dy.abs() < 1e-3, "{} {}", dx, dy);
        // round a pole north is up for a place under it on the map and down for one above it; east is to the right at the
        // bottom of a north polar map and to the left at the top
        let p = Geom::polar(-170.0, 10.0, 85.0, 500.0, 560, 440);
        let (dx, dy) = p.bearing_dir(10.0, 85.0, 0.0);
        assert!(dx.abs() < 1e-3 && dy < -0.999, "{} {}", dx, dy);
        let (dx, dy) = p.bearing_dir(10.0, 85.0, 90.0);
        assert!(dx > 0.999 && dy.abs() < 1e-3, "{} {}", dx, dy);
        let (dx, dy) = p.bearing_dir(-170.0, 85.0, 0.0);
        assert!(dx.abs() < 1e-3 && dy > 0.999, "{} {}", dx, dy);
        let (dx, dy) = p.bearing_dir(-170.0, 85.0, 90.0);
        assert!(dx < -0.999 && dy.abs() < 1e-3, "{} {}", dx, dy);
        // and from the pole itself a direction is one of the map as well
        let (dx, dy) = p.bearing_dir(10.0, 90.0, 0.0);
        assert!(dx.hypot(dy) > 0.999, "{} {}", dx, dy);
    }

    #[test]
    fn the_map_is_round_a_pole_near_it_and_keeps_its_orientation_until_it_leaves() {
        let mut m = MapState::default();
        assert_eq!(m.geom(10.0, 60.0, 560, 440).pole, 0.0);
        let g = m.geom(10.0, 80.0, 560, 440);
        assert_eq!((g.pole, g.lon_up), (1.0, -170.0), "north is up at the place the polar map began at");
        let g = m.geom(100.0, 85.0, 560, 440);
        assert_eq!((g.pole, g.lon_up), (1.0, -170.0), "moving about does not turn the map");
        assert_eq!(m.geom(100.0, 72.0, 560, 440).pole, 1.0, "a little way back from the border it stays a polar map");
        assert_eq!(m.geom(100.0, 69.0, 560, 440).pole, 0.0);
        assert_eq!(m.polar_up, None);
        let g = m.geom(-30.0, -88.0, 560, 440);
        assert_eq!((g.pole, g.lon_up), (-1.0, -30.0), "at the south pole the meridian that leads away from it is the one of the start");
        let g = m.geom(10.0, 90.0, 560, 440);
        assert_eq!(g.pole, 1.0, "the pole itself is a map too");
        m.polar_up = None;
        assert_eq!(m.geom(10.0, 90.0, 560, 440).lon_up, -170.0, "at the north pole the camera's north is the meridian 180 degrees away");
        m.extent_km = 0.0;
        assert_eq!(m.geom(0.0, 89.0, 800, 400).pole, 0.0, "the whole planet is the usual map");
    }

    #[test]
    fn follow_mode_centres_the_rover_from_the_border_of_the_polar_map_to_the_exact_poles() {
        let hemispheres = [1.0, -1.0];
        for pole in hemispheres {
            for lat in [74.9, 75.0, 85.0, 88.0, 89.9, 89.999, 90.0] {
                for lon in [-180.0, -137.4, 0.0, 10.0, 179.99] {
                    for km in [0.03, 0.5, 12.0, 500.0, 4000.0] {
                        let (lat, mut m) = (pole * lat, MapState::default());
                        m.extent_km = km;
                        let g = m.geom(lon, lat, 560, 440);
                        let (x, y) = g.to_px(lon, lat);
                        assert!((x - 280.0).abs() < 1e-6 && (y - 220.0).abs() < 1e-6, "({}, {}) at {} km is at pixel ({}, {})", lon, lat, km, x, y);
                        // and the pixel in the middle names the place back (at a pole itself every longitude is the place)
                        let (lo, la) = g.to_lonlat(280.0, 220.0);
                        assert!((la - lat).abs() < 1e-9 && (lat.abs() == 90.0 || wrap180(lo - lon).abs() < 1e-6), "({}, {}) at {} km is named ({}, {})", lon, lat, km, lo, la);
                        assert_eq!(g.pole, if lat.abs() >= POLAR_MAP_LAT { pole } else { 0.0 }, "{} at {} km", lat, km);
                        // the ground close round the rover is drawn true to scale: 25 m is 25 / m_per_px pixels in every direction
                        if km <= 12.0 {
                            for bearing in [0.0, 45.0, 90.0, 180.0, 270.0] {
                                let (lo, la) = destination(lon, lat, bearing, 25.0);
                                let (bx, by) = g.to_px(lo, la);
                                let px = (bx - 280.0).hypot(by - 220.0);
                                assert!((px * g.m_per_px() - 25.0).abs() < 0.05 * 25.0 + g.m_per_px(), "{:?} bearing {}: {} px of {} m each", (lon, lat), bearing, px, g.m_per_px());
                            }
                        }
                    }
                }
            }
        }
    }

    /// What the map page does to the centre of the map when an arrow key is pressed or the mouse drags it: the place that is
    /// `(dx, dy)` pixels from the middle of the view becomes the middle (the map is then asked for again, as it is drawn).
    fn panned(m: &mut MapState, from: (f64, f64), dx: f64, dy: f64) -> ((f64, f64), Geom, Geom) {
        let before = m.geom(from.0, from.1, 560, 440);
        let to = before.to_lonlat(before.w as f64 / 2.0 + dx, before.h as f64 / 2.0 + dy);
        let after = m.geom(to.0, to.1, 560, 440);
        (to, before, after)
    }

    /// The pans of a run of the same step, while the map stays one round the pole: the centres, and the views before and after.
    fn polar_run(km: f64, start: (f64, f64), (dx, dy): (f64, f64), steps: usize) -> Vec<((f64, f64), Geom, Geom)> {
        let mut m = MapState { extent_km: km, ..MapState::default() };
        let (mut centre, mut run) = (start, Vec::new());
        for _ in 0..steps {
            let step = panned(&mut m, centre, dx, dy);
            centre = step.0;
            let left = step.2.pole == 0.0;
            run.push(step);
            if left {
                break;
            }
        }
        run
    }

    #[test]
    fn panning_slides_the_map_rigidly_across_the_antimeridian_and_over_the_poles() {
        // (km across, start, pixels per step, steps, over the pole, over the antimeridian): over the north pole and out the other
        // side, over the south pole, very close to a pole, along a circle round a pole across the antimeridian, and diagonally
        let runs: [(f64, (f64, f64), (f64, f64), usize, bool, bool); 6] = [
            (4000.0, (10.0, 80.0), (0.0, -11.0), 30, true, false),
            (4000.0, (-100.0, -84.0), (0.0, 11.0), 30, true, false),
            (12.0, (10.0, 89.9), (0.0, -11.0), 80, true, false),
            (500.0, (179.5, 80.0), (11.0, 0.0), 120, false, true),
            (30.0, (-179.9999, 89.99), (-11.0, 0.0), 120, false, true),
            (80.0, (60.0, 88.0), (11.0, -11.0), 200, true, false),
        ];
        let places = [(0.0, 90.0), (0.0, 89.99), (90.0, 85.0), (180.0, 80.0), (-90.0, 82.0), (0.0, -90.0), (45.0, -85.0), (-120.0, -80.0)];
        for (km, start, (dx, dy), steps, over_pole, over_seam) in runs {
            let run = polar_run(km, start, (dx, dy), steps);
            assert!(run.len() > 5, "run {:?}: only {} steps", start, run.len());
            let (mut dists, mut lons) = (Vec::new(), vec![start.0]);
            for (n, (to, before, after)) in run.iter().enumerate() {
                assert!(to.1.abs() <= 90.0 && (-180.0..=180.0).contains(&to.0), "run {:?} step {}: the centre {:?} is not a place", start, n, to);
                dists.push(90.0 - to.1.abs());
                lons.push(to.0);
                if after.pole == 0.0 {
                    // only where the polar map ends, at 70 degrees from the equator: the pan is then the one of the usual map
                    assert!(to.1.abs() < POLAR_MAP_LEAVE_LAT && n + 1 == run.len(), "run {:?} step {}: a polar map ended at {:?}", start, n, to);
                    continue;
                }
                // a polar map: the map is not turned and every place slides by exactly the pixels the map was moved by, so that
                // nothing jumps, on this side of the pole and beyond it
                assert_eq!((before.pole, before.lon_up), (after.pole, after.lon_up), "run {:?} step {}: the map turned", start, n);
                assert_eq!(before.lon_up, run[0].1.lon_up);
                for (lon, lat) in places.into_iter().filter(|p| p.1 * before.pole > 0.0) {
                    let (a, b) = (before.to_px(lon, lat), after.to_px(lon, lat));
                    let err = (b.0 - a.0 + dx).hypot(b.1 - a.1 + dy);
                    assert!(err < 1e-6 * (1.0 + a.0.abs().max(a.1.abs())), "run {:?} step {}: ({}, {}) slid by ({}, {}) instead of ({}, {})", start, n, lon, lat, b.0 - a.0, b.1 - a.1, -dx, -dy);
                }
                // the middle of the new view is the place that was named: the arrow key moved the map by what was asked
                let (x, y) = after.to_px(to.0, to.1);
                assert!((x - 280.0).abs() < 1e-6 && (y - 220.0).abs() < 1e-6, "run {:?} step {}: {:?}", start, n, (x, y));
            }
            // the pole was passed: the centre came closest to it somewhere in the middle of the run
            let closest = (0..dists.len()).min_by(|a, b| dists[*a].total_cmp(&dists[*b])).unwrap();
            assert!(!over_pole || (closest > 0 && closest + 1 < dists.len()), "run {:?} did not pass the pole: {:?}", start, dists);
            let seam_crossed = lons.windows(2).any(|w| (w[1] - w[0]).abs() > 180.0 && (w[0].abs() + w[1].abs()) > 300.0);
            assert!(!over_seam || seam_crossed, "run {:?} was meant to cross the antimeridian: {:?}", start, lons);
        }
    }

    #[test]
    fn a_pan_over_the_pole_comes_out_on_the_opposite_meridian_and_keeps_going() {
        let run = polar_run(4000.0, (10.0, 80.0), (0.0, -11.0), 40);
        let per_step = 11.0 / run[0].1.ppd;
        let centres: Vec<(f64, f64)> = std::iter::once((10.0, 80.0)).chain(run.iter().map(|s| s.0)).collect();
        // the first centre on another meridian: the pole was passed in the step that led to it
        let over = centres.iter().position(|c| wrap180(c.0 - 10.0).abs() > 1.0).expect("the pan crosses the pole");
        assert!(over >= 3 && over + 3 < centres.len(), "{:?}", centres);
        for w in centres[..over].windows(2) {
            assert!((w[1].1 - w[0].1 - per_step).abs() < 1e-6 && wrap180(w[1].0 - 10.0).abs() < 1e-6, "up the meridian, a step at a time: {:?}", w);
        }
        // the step over the pole goes the same distance along the same line, so it ends as far beyond the pole as it started short
        let (short, beyond) = (centres[over - 1], centres[over]);
        assert!(wrap180(beyond.0 - 190.0).abs() < 1e-6 && (beyond.1 - (180.0 - short.1 - per_step)).abs() < 1e-6, "{:?} -> {:?}", short, beyond);
        for w in centres[over..].windows(2) {
            assert!((w[0].1 - w[1].1 - per_step).abs() < 1e-6 && wrap180(w[1].0 - 190.0).abs() < 1e-6, "down the opposite meridian, a step at a time: {:?}", w);
        }
    }

    #[test]
    fn a_click_names_the_place_it_hits_and_a_named_place_is_where_the_click_was_at_every_latitude_and_seam() {
        let hit = |g: &Geom, lon: f64, lat: f64| {
            let (x, y) = g.to_px(lon, lat);
            (x, y, g.to_lonlat(x, y))
        };
        for (lon_c, lat_c) in [(0.0, 90.0), (0.0, -90.0), (10.0, 89.9999), (180.0, 88.0), (-180.0, -88.0), (179.99, 85.0), (-179.99, -75.0), (137.4, -4.6), (0.0, 74.9)] {
            for km in [0.03, 12.0, 500.0, 4000.0] {
                let mut m = MapState { extent_km: km, ..MapState::default() };
                let g = m.geom(lon_c, lat_c, 560, 440);
                for py in (3..440).step_by(61) {
                    for px in (3..560).step_by(53) {
                        let (px, py) = (px as f64 + 0.5, py as f64 + 0.5);
                        if !g.on_planet(px, py) {
                            continue;
                        }
                        let (lo, la) = g.to_lonlat(px, py);
                        assert!(la.abs() <= 90.0 && (-180.0..=180.0).contains(&lo), "{:?} at {} km: pixel ({}, {}) names ({}, {})", (lon_c, lat_c), km, px, py, lo, la);
                        let (bx, by) = g.to_px(lo, la);
                        assert!((bx - px).hypot(by - py) < 1e-3, "{:?} at {} km: pixel ({}, {}) -> ({}, {}) -> ({}, {})", (lon_c, lat_c), km, px, py, lo, la, bx, by);
                    }
                }
                // a waypoint right at the centre of the map and one across the seam of the longitudes are drawn where they are
                for (lon, lat) in [(lon_c, lat_c), (lon_c + 0.0001, lat_c * 0.999999), (180.0, lat_c), (-180.0, lat_c), (lon_c + 180.0, lat_c.signum() * 89.9999)] {
                    let (x, y, (lo, la)) = hit(&g, lon, lat);
                    if g.on_planet(x, y) && x >= 0.0 && y >= 0.0 && x < 560.0 && y < 440.0 && lat.abs() < 90.0 {
                        assert!(wrap180(lo - lon).abs() * lat.to_radians().cos().abs() * M_PER_DEG < 0.05 && (la - lat).abs() * M_PER_DEG < 0.05, "{:?} at {} km: ({}, {}) comes back as ({}, {})", (lon_c, lat_c), km, lon, lat, lo, la);
                    }
                }
            }
        }
    }

    #[test]
    fn a_cached_map_is_reused_only_while_its_scale_is_still_right() {
        let at = |lat: f64| Geom::local(100.0, lat, 500.0, 560, 440);
        let cached = at(82.15).grown(MARGIN);
        // a pan of 0.15 deg near the pole changes the longitude scale by 1.9%: 5 px at the edges of the view
        assert!((at(82.0).cos_c - cached.cos_c).abs() < 0.003, "the absolute test used before would have accepted it");
        assert!(!shows(&cached, &at(82.0)));
        assert!(shows(&cached, &at(82.15)));
        assert!(shows(&at(45.02).grown(MARGIN), &at(45.0)), "a tiny pan keeps the map");
        // at the equator the scale hardly changes: the margin decides
        let eq = Geom::local(100.0, 0.0, 500.0, 560, 440).grown(MARGIN);
        assert!(shows(&eq, &Geom::local(100.0, 0.5, 500.0, 560, 440)));
        assert!(!shows(&eq, &Geom::local(100.0, 5.0, 500.0, 560, 440)));
        // the same map would be wrong by this many pixels at the far edge when reused
        let v = at(82.0);
        let (x_old, _) = cached.to_px(v.lon_c + 250.0 / (v.cos_c * v.ppd), v.lat_c);
        let (x_new, _) = v.to_px(v.lon_c + 250.0 / (v.cos_c * v.ppd), v.lat_c);
        assert!((x_old - cached.w as f64 / 2.0 - (x_new - v.w as f64 / 2.0)).abs() > 3.0);
    }

    #[test]
    fn the_night_infrared_map_says_no_data_beyond_the_mosaic_and_is_not_black() {
        use crate::terrain::{Generator, World};
        let data = std::env::var("MARS_DATA").unwrap_or_else(|_| "data".into());
        let geo = crate::geo::Geo::open(std::path::Path::new(&data));
        if geo.dem.is_none() || geo.mdim.is_none() || geo.themis_day.is_none() || geo.themis_night.is_none() {
            eprintln!("SKIP mapview test: no DEM/MDIM/THEMIS");
            return;
        }
        let at = |lon: f64, lat: f64| {
            let region = crate::region::Region::load(&geo, lon, lat).unwrap();
            let gen = std::sync::Arc::new(Generator::new(World::new(lon, lat), region, geo.ctx.clone(), crate::chaos::Chaos::new(1.0, 12345)));
            Terrain::build(gen, 0.0, 0.0, &|_| {})
        };
        let grey = |c: [u8; 3]| c[0] == c[1] && c[1] == c[2] && c != [0, 0, 0];
        // the night mosaic ends at 60 degrees of latitude, the day mosaic goes on: the map shows where it has no data
        let north = at(-100.0, 70.0);
        let src = Sources { terrain: &north, overview: None };
        assert_eq!(src.pixel(Layer::IrNight, -100.0, 70.0, 200.0, None, &mut None), [24, 24, 30]);
        assert_eq!(src.pixel(Layer::IrNight, -100.0, 70.0, 20.0, None, &mut None), [24, 24, 30]);
        let day = src.pixel(Layer::IrDay, -100.0, 70.0, 200.0, None, &mut None);
        assert!(grey(day), "{:?}", day);
        // where the mosaic is, the map is made of it
        let south = at(-100.0, 50.0);
        let src = Sources { terrain: &south, overview: None };
        let night = src.pixel(Layer::IrNight, -100.0, 50.0, 200.0, None, &mut None);
        assert!(grey(night), "{:?}", night);
    }

    #[test]
    fn a_close_map_far_from_the_rover_is_drawn_from_the_ground_model_not_from_coarser_data() {
        use crate::terrain::{Generator, World};
        let data = std::env::var("MARS_DATA").unwrap_or_else(|_| "data".into());
        let geo = crate::geo::Geo::open(std::path::Path::new(&data));
        if geo.dem.is_none() || geo.mdim.is_none() {
            eprintln!("SKIP mapview test: no DEM/MDIM");
            return;
        }
        let (lon, lat) = (137.4, -4.6);
        let region = crate::region::Region::load(&geo, lon, lat).unwrap();
        let gen = std::sync::Arc::new(Generator::new(World::new(lon, lat), region, geo.ctx.clone(), crate::chaos::Chaos::new(1.0, 12345)));
        let terrain = Terrain::build(gen, 0.0, 0.0, &|_| {});
        let src = Sources { terrain: &terrain, overview: None };
        // 20 km east the cells of the 3D terrain are 128 m: a map of 2 m pixels there is made of the ground model itself
        let far = (lon + 20_000.0 / (M_PER_DEG * (lat * DEG).cos()), lat);
        assert_eq!(src.pick(Layer::Colour, lon, lat, 2.0), Some(Src::Terrain));
        assert_eq!(src.pick(Layer::Colour, far.0, far.1, 2.0), Some(Src::Gen));
        assert_eq!(src.pick(Layer::Elevation, far.0, far.1, 100.0), Some(Src::Gen));
        assert_eq!(src.pick(Layer::Colour, far.0, far.1, 150.0), Some(Src::Near), "coarser than the ground model draws it");
        assert_eq!(src.pick(Layer::IrNight, far.0, far.1, 2.0), Some(Src::Near), "THEMIS is the finest infrared");
        // (the ground model draws the fine pixels as far as its fine windows go: 50 km away too)
        let still = (lon + 50_000.0 / (M_PER_DEG * (lat * DEG).cos()), lat);
        assert_eq!(src.pick(Layer::Colour, still.0, still.1, 2.0), Some(Src::Gen));
        let far_away = (lon + (terrain.gen.region.near_fade().0 + 2_000.0) / (M_PER_DEG * (lat * DEG).cos()), lat);
        assert_eq!(src.pick(Layer::Colour, far_away.0, far_away.1, 2.0), Some(Src::Near), "beyond the ground model's fine windows");
        // the fine detail of a map of 2 m pixels there, as it is drawn and as each coarser source would draw it
        let geom = Geom::for_extent(0.3, far.0, far.1, 200, 150);
        // the fine detail of a map of 2 m pixels there (each pixel less the mean of its neighbours), as it is drawn and
        // as a source would draw it pixel by pixel
        let high_pass = |layer: Layer, from: Option<Src>| -> Vec<f64> {
            let range = if layer == Layer::Elevation { elevation_range(&src, &geom) } else { None };
            let (w, h) = (geom.w as usize, geom.h as usize);
            let mut sm = None;
            let shown = render_raster(layer, geom, &src);
            let mut luma = vec![0.0f64; w * h];
            for y in 0..h {
                for x in 0..w {
                    let (lo, la) = geom.to_lonlat(x as f64 + 0.5, y as f64 + 0.5);
                    let c = match from {
                        Some(f) => src.pixel_from(f, layer, lo, la, geom.m_per_px(), range, &mut sm),
                        None => [0, 1, 2].map(|k| shown.rgb[(y * w + x) * 3 + k]),
                    };
                    luma[y * w + x] = c.iter().map(|&v| v as f64).sum::<f64>() / 3.0;
                }
            }
            let l = |x: usize, y: usize| luma[y * w + x];
            (1..h - 1).flat_map(|y| (1..w - 1).map(move |x| (y, x))).map(|(y, x)| l(x, y) - 0.25 * (l(x - 1, y) + l(x + 1, y) + l(x, y - 1) + l(x, y + 1))).collect()
        };
        let detail = |layer: Layer, from: Option<Src>| {
            let d = high_pass(layer, from);
            d.iter().map(|v| v.abs()).sum::<f64>() / d.len() as f64
        };
        // the relief drawn from the heights of the neighbouring pixels is the one the model has at each pixel
        for layer in [Layer::Elevation, Layer::Slope] {
            let (a, b) = (high_pass(layer, None), high_pass(layer, Some(Src::Gen)));
            let n = a.len() as f64;
            let (ma, mb) = (a.iter().sum::<f64>() / n, b.iter().sum::<f64>() / n);
            let cov: f64 = a.iter().zip(&b).map(|(x, y)| (x - ma) * (y - mb)).sum();
            let (va, vb): (f64, f64) = (a.iter().map(|x| (x - ma).powi(2)).sum(), b.iter().map(|y| (y - mb).powi(2)).sum());
            let r = cov / (va * vb).sqrt();
            eprintln!("{:?}: the drawn relief correlates at {:.2} with the model's own", layer, r);
            assert!(r > 0.6, "{:?}: the drawn relief correlates at {:.2} with the model's own", layer, r);
        }
        for layer in [Layer::Colour, Layer::Elevation, Layer::Slope] {
            let (shown, clipmap, window) = (detail(layer, None), detail(layer, Some(Src::Terrain)), detail(layer, Some(Src::Near)));
            eprintln!("{:?}: {:.3} drawn, {:.3} from the 3D terrain, {:.3} from the 200 m window", layer, shown, clipmap, window);
            assert!(shown > 1.8 * clipmap.max(window), "{:?}: {:.3} drawn, {:.3} from the 3D terrain, {:.3} from the 200 m window", layer, shown, clipmap, window);
        }
        // the map page shows the coarser data at once, and the pixels of the ground model once the background has made them
        for layer in [Layer::Colour, Layer::Slope] {
            let mut map = MapState { layer, extent_km: 0.3, centre: Some(far), ..MapState::default() };
            let view = map.geom(far.0, far.1, 200, 150);
            let first = map.raster(view, &src).rgb.clone();
            assert!(map.refining(), "{:?}", layer);
            let start = std::time::Instant::now();
            while map.refining() && start.elapsed().as_secs() < 60 {
                std::thread::sleep(std::time::Duration::from_millis(20));
                map.raster(view, &src);
            }
            let done = map.raster(view, &src).rgb.clone();
            assert!(!map.refining() && done != first, "{:?}", layer);
            assert!(done == render_raster(layer, view.grown(MARGIN), &src).rgb, "{:?}: the background draws what the map would", layer);
            // round the rover nothing is left to the background
            let mut home = MapState { layer, extent_km: 0.3, centre: Some((lon, lat)), ..MapState::default() };
            let view = home.geom(lon, lat, 200, 150);
            home.raster(view, &src);
            assert!(!home.refining(), "{:?}", layer);
        }
    }

    #[test]
    fn colour_ramps_follow_their_stops() {
        assert_eq!(elevation_colour(-9000.0), ELEVATION_STOPS[0].1);
        assert_eq!(elevation_colour(30_000.0), [255, 255, 255]);
        assert_eq!(elevation_colour(0.0), [60, 190, 90]);
        assert_eq!(slope_colour(0.0), [25, 110, 45]);
        assert_eq!(slope_colour(15.0), [230, 220, 60]);
        let mid = slope_colour(20.0);
        assert!(mid[0] > 230 - 1 && mid[1] < 220 && mid[1] > 140, "{:?}", mid);
        for l in Layer::ALL {
            assert_eq!(legend(l, None).is_empty(), l == Layer::Colour, "{:?}", l);
        }
        assert_eq!(Layer::Slope.next(), Layer::Colour);
    }

    #[test]
    fn zoom_steps_stay_between_the_closest_map_and_the_whole_planet() {
        let mut m = MapState::default();
        assert_eq!(m.extent_km, DEFAULT_EXTENT_KM);
        for _ in 0..60 {
            m.zoom_out(Pace::Normal);
        }
        assert!(m.is_global());
        m.zoom_out(Pace::Coarse);
        assert!(m.is_global(), "the whole planet is the widest of all");
        m.zoom_in(Pace::Fine);
        assert_eq!(m.extent_km, MAX_EXTENT_KM, "from the whole planet to the widest map");
        for _ in 0..200 {
            m.zoom_in(Pace::Normal);
        }
        assert_eq!(m.extent_km, MIN_EXTENT_KM);
        assert!(!m.is_global());
        // a coarse step is as far as four plain ones or sixteen of the finest
        for (pace, steps) in [(Pace::Normal, 4), (Pace::Fine, 16)] {
            let mut a = MapState { extent_km: 100.0, ..MapState::default() };
            let mut b = MapState { extent_km: 100.0, ..MapState::default() };
            a.zoom_out(Pace::Coarse);
            for _ in 0..steps {
                b.zoom_out(pace);
            }
            assert!((a.extent_km / b.extent_km - 1.0).abs() < 0.01, "{:?}: {} against {}", pace, a.extent_km, b.extent_km);
        }
        assert!(EXTENTS_KM.windows(2).take(10).all(|w| w[0] < w[1]));
    }

    #[test]
    fn a_typed_scale_is_kept_between_the_limits() {
        let mut m = MapState::default();
        for (typed, shown) in [(0.5, 0.5), (0.001, MIN_EXTENT_KM), (99_999.0, MAX_EXTENT_KM), (0.0, 0.0), (-3.0, 0.0), (7.25, 7.25)] {
            m.set_extent(typed);
            assert_eq!(m.extent_km, shown, "{}", typed);
        }
        m.set_extent(f64::NAN);
        assert_eq!(m.extent_km, 7.25, "not a number: unchanged");
        m.set_preset(99);
        assert!(m.is_global(), "the last preset is the whole planet");
        m.set_preset(1);
        assert_eq!(m.extent_km, 1.0);
    }

    #[test]
    fn blitting_follows_the_centre_shift() {
        let geom = Geom::local(10.0, 0.0, 1.0, 10, 8).grown(MARGIN);
        let mut rgb = vec![0u8; (geom.w * geom.h * 3) as usize];
        // a bright pixel at the raster point that is the view centre
        let (cx, cy) = (geom.w / 2, geom.h / 2);
        let i = ((cy * geom.w + cx) * 3) as usize;
        rgb[i] = 255;
        let r = Raster { geom, rgb, range: None };
        let view = Geom::local(10.0, 0.0, 1.0, 10, 8);
        let mut c = Canvas::new(40, 30);
        blit_view(&mut c, 5, 3, (view.w, view.h), &view, &r);
        assert_eq!(c.get(5 + 5, 3 + 4), crate::gfx::rgb(255, 0, 0));
        // moving the view centre east by 3 pixels moves the bright pixel 3 pixels left
        let shifted = Geom { lon_c: view.lon_c + 3.0 / (view.cos_c * view.ppd), ..view };
        let mut c2 = Canvas::new(40, 30);
        blit_view(&mut c2, 5, 3, (shifted.w, shifted.h), &shifted, &r);
        assert_eq!(c2.get(5 + 2, 3 + 4), crate::gfx::rgb(255, 0, 0));
    }
}
