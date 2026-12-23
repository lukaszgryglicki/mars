//! The ground under the rover as the simulation sees it: heights, surface class and map conversions in a local
//! metric frame (x east, y north, metres from the world origin). The real implementation is the procedural terrain
//! generator; simple synthetic grounds exist for tests and for running without map data.

use crate::ctx::Sampler;
use crate::env::Surface;
use crate::terrain::{dec_albedo, Generator, World, MAT_REGOLITH, MAT_SAND};
use crate::util::*;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

pub trait Ground: Send + Sync {
    /// Unique per instance: changes when the local frame is re-centred.
    fn id(&self) -> u64;
    /// Longitude and latitude of the local origin (the fixed anchor of the frame).
    fn origin(&self) -> (f64, f64);
    /// Longitude and latitude the map data is centred on; it moves with the rover, the origin does not.
    fn centre(&self) -> (f64, f64) {
        self.origin()
    }
    /// Height (m) of the ground for a cell of `cell_m` metres.
    fn height_at(&self, x: f64, y: f64, cell_m: f64) -> f32;
    fn material(&self, x: f64, y: f64) -> u8;
    fn surface(&self, x: f64, y: f64) -> Surface;
    fn to_lonlat(&self, x: f64, y: f64) -> (f64, f64);
    fn to_xy(&self, lon: f64, lat: f64) -> (f64, f64);
    /// True azimuth (radians) of the +y direction of the frame at a point of it (see `World::convergence`).
    fn convergence(&self, x: f64, y: f64) -> f64 {
        let (lon, lat) = self.origin();
        World::new(lon, lat).convergence(x, y)
    }
    fn generator(&self) -> Option<Arc<Generator>> {
        None
    }

    /// Fine height used for driving.
    fn height(&self, x: f64, y: f64) -> f32 {
        self.height_at(x, y, 0.5)
    }
}

/// The real world: the procedural terrain generator over the downloaded maps.
pub struct PlanetGround {
    id: u64,
    gen: Arc<Generator>,
    sampler: Mutex<Sampler<'static>>,
}

impl PlanetGround {
    pub fn new(gen: Arc<Generator>) -> PlanetGround {
        let sampler = Mutex::new(gen.sampler_shared());
        PlanetGround { id: NEXT_ID.fetch_add(1, Ordering::Relaxed), gen, sampler }
    }
}

impl Ground for PlanetGround {
    fn id(&self) -> u64 {
        self.id
    }
    fn origin(&self) -> (f64, f64) {
        (self.gen.world.lon0, self.gen.world.lat0)
    }
    fn centre(&self) -> (f64, f64) {
        (self.gen.region.lon, self.gen.region.lat)
    }
    fn height_at(&self, x: f64, y: f64, cell_m: f64) -> f32 {
        let mut sm = self.sampler.lock().unwrap_or_else(|e| e.into_inner());
        self.gen.cell(x, y, cell_m, &mut sm).h
    }
    fn material(&self, x: f64, y: f64) -> u8 {
        let mut sm = self.sampler.lock().unwrap_or_else(|e| e.into_inner());
        self.gen.cell(x, y, 0.5, &mut sm).mat
    }
    fn surface(&self, x: f64, y: f64) -> Surface {
        let mut sm = self.sampler.lock().unwrap_or_else(|e| e.into_inner());
        let c = self.gen.cell(x, y, 8.0, &mut sm);
        let a = 0.2126 * dec_albedo(c.rgb[0]) + 0.7152 * dec_albedo(c.rgb[1]) + 0.0722 * dec_albedo(c.rgb[2]);
        Surface { albedo: (a * 1.15).clamp(0.06, 0.45), ti: (c.ti as f32 * 4.0).clamp(40.0, 700.0) }
    }
    fn to_lonlat(&self, x: f64, y: f64) -> (f64, f64) {
        self.gen.world.to_lonlat(x, y)
    }
    fn to_xy(&self, lon: f64, lat: f64) -> (f64, f64) {
        self.gen.world.to_xy(lon, lat)
    }
    fn generator(&self) -> Option<Arc<Generator>> {
        Some(self.gen.clone())
    }
}

/// A synthetic ground defined by a height function; the surface is plain regolith (or sand where `sandy` says so).
pub struct FnGround {
    id: u64,
    world: World,
    height: Box<dyn Fn(f64, f64) -> f32 + Send + Sync>,
    sandy: Box<dyn Fn(f64, f64) -> bool + Send + Sync>,
}

impl FnGround {
    pub fn new(lon: f64, lat: f64, height: impl Fn(f64, f64) -> f32 + Send + Sync + 'static) -> FnGround {
        FnGround { id: NEXT_ID.fetch_add(1, Ordering::Relaxed), world: World::new(lon, lat), height: Box::new(height), sandy: Box::new(|_, _| false) }
    }

    pub fn with_sand(mut self, sandy: impl Fn(f64, f64) -> bool + Send + Sync + 'static) -> FnGround {
        self.sandy = Box::new(sandy);
        self
    }

    pub fn flat(lon: f64, lat: f64, h: f32) -> FnGround {
        FnGround::new(lon, lat, move |_, _| h)
    }
}

impl Ground for FnGround {
    fn id(&self) -> u64 {
        self.id
    }
    fn origin(&self) -> (f64, f64) {
        (self.world.lon0, self.world.lat0)
    }
    fn height_at(&self, x: f64, y: f64, _cell_m: f64) -> f32 {
        (self.height)(x, y)
    }
    fn material(&self, x: f64, y: f64) -> u8 {
        if (self.sandy)(x, y) {
            MAT_SAND
        } else {
            MAT_REGOLITH
        }
    }
    fn surface(&self, _x: f64, _y: f64) -> Surface {
        Surface::default()
    }
    fn to_lonlat(&self, x: f64, y: f64) -> (f64, f64) {
        self.world.to_lonlat(x, y)
    }
    fn to_xy(&self, lon: f64, lat: f64) -> (f64, f64) {
        self.world.to_xy(lon, lat)
    }
}

/// Elevation angle (degrees) of the terrain horizon in every direction, as seen from the rover's camera (2 m up, and the
/// camera mast above that); it decides when Earth or a relay orbiter is hidden behind hills, a ridge or the wall of a
/// crater: a radio link needs a line of sight over them.
#[derive(Clone, Debug)]
pub struct HorizonMask {
    pub x: f64,
    pub y: f64,
    /// The height of the camera mast (m) the mask was made for: the eye is that much higher than the camera of the rover.
    pub mast: f32,
    pub el_deg: [f32; MASK_N],
}

/// The horizon is sampled every 2 degrees of azimuth: a peak or a notch narrower than that is all that can be missed.
pub const MASK_N: usize = 180;
pub const MASK_STEP_DEG: f64 = 360.0 / MASK_N as f64;

/// How far the horizon is looked for from an eye `eye_m` above the ground: 24 km from the camera of the rover, farther
/// from a raised one (the distance of the horizon grows as the square root of the height), 100 km at most.
fn horizon_reach(eye_m: f64) -> f64 {
    (24_000.0 * (eye_m / 2.0).max(1.0).sqrt()).min(100_000.0)
}

/// Sample distances: 60 m growing by 20 % per step up to `reach`.
fn horizon_steps(reach: f64) -> impl Iterator<Item = f64> {
    std::iter::successors(Some(60.0f64), |d| Some(d * 1.2)).take_while(move |d| *d <= reach)
}

impl HorizonMask {
    pub fn flat(x: f64, y: f64) -> HorizonMask {
        HorizonMask { x, y, mast: 0.0, el_deg: [0.0; MASK_N] }
    }

    pub fn build(g: &dyn Ground, x: f64, y: f64) -> HorizonMask {
        HorizonMask::build_at(g, x, y, 0.0)
    }

    /// The mask from the top of a camera mast `mast` metres high.
    pub fn build_at(g: &dyn Ground, x: f64, y: f64, mast: f64) -> HorizonMask {
        let eye = g.height_at(x, y, 4.0) as f64 + 2.0 + mast;
        let reach = horizon_reach(2.0 + mast);
        let mut el_deg = [0.0f32; MASK_N];
        for (i, e) in el_deg.iter_mut().enumerate() {
            let az = (i as f64 * MASK_STEP_DEG) * DEG;
            let mut best = f64::MIN;
            for d in horizon_steps(reach) {
                let (px, py) = (x + az.sin() * d, y + az.cos() * d);
                let h = g.height_at(px, py, (d / 40.0).max(2.0)) as f64 - d * d / (2.0 * R_MARS);
                best = best.max(((h - eye) / d).atan());
            }
            *e = (best / DEG).max(0.0) as f32;
        }
        HorizonMask { x, y, mast: mast as f32, el_deg }
    }

    /// A mask from samples every `360 / n` degrees (a save of an older version has 36): interpolated to these.
    pub fn from_samples(x: f64, y: f64, mast: f32, el: &[f32]) -> HorizonMask {
        let n = el.len().max(1);
        let el_deg = std::array::from_fn(|i| {
            let a = i as f64 * MASK_STEP_DEG / (360.0 / n as f64);
            let (k, f) = (a.floor() as usize % n, a - a.floor());
            let (p, q) = (el[k] as f64, el[(k + 1) % n] as f64);
            (p + (q - p) * f) as f32
        });
        HorizonMask { x, y, mast, el_deg }
    }

    /// Horizon elevation (degrees) towards a compass azimuth, interpolated between the samples.
    pub fn at(&self, az_deg: f64) -> f64 {
        let a = wrap360(az_deg) / MASK_STEP_DEG;
        let (i, f) = (a.floor() as usize % MASK_N, a - a.floor());
        let (p, q) = (self.el_deg[i] as f64, self.el_deg[(i + 1) % MASK_N] as f64);
        p + (q - p) * f
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn synthetic_grounds_convert_and_report_heights() {
        let g = FnGround::new(10.0, 20.0, |x, _| (x * 0.1) as f32).with_sand(|x, _| x > 100.0);
        assert_eq!(g.origin(), (10.0, 20.0));
        assert!((g.height(50.0, 3.0) - 5.0).abs() < 1e-5);
        assert_eq!(g.material(50.0, 0.0), MAT_REGOLITH);
        assert_eq!(g.material(150.0, 0.0), MAT_SAND);
        let (lon, lat) = g.to_lonlat(1234.0, -567.0);
        let (x, y) = g.to_xy(lon, lat);
        assert!((x - 1234.0).abs() < 1e-3 && (y + 567.0).abs() < 1e-3);
        assert_ne!(FnGround::flat(0.0, 0.0, 0.0).id(), FnGround::flat(0.0, 0.0, 0.0).id());
    }

    #[test]
    fn horizon_mask_sees_a_ridge_to_the_east_only() {
        // a wall 40 m high, 400 m to the east of the rover
        let g = FnGround::new(0.0, 0.0, |x, _| if x > 400.0 && x < 520.0 { 40.0 } else { 0.0 });
        let m = HorizonMask::build(&g, 0.0, 0.0);
        let east = m.at(90.0);
        assert!(east > 4.0 && east < 8.0, "ridge elevation {}", east);
        assert!(m.at(270.0) < 0.5, "open to the west: {}", m.at(270.0));
        assert!(m.at(0.0) < 0.5);
        // interpolation between the samples is continuous
        assert!((m.at(91.0) - 0.5 * (m.at(90.0) + m.at(92.0))).abs() < 1e-6);
    }

    #[test]
    fn a_narrow_peak_between_the_old_ten_degree_samples_and_a_crater_wall_hide_a_relay_and_a_raised_camera_sees_over_the_wall() {
        // a peak 3 degrees wide (some 150 m at 3 km) 300 m high at azimuth 45: ten-degree samples at 40 and 50 would miss it
        let g = FnGround::new(0.0, 0.0, |x, y| {
            let (d, az) = ((x * x + y * y).sqrt(), x.atan2(y).to_degrees());
            if (d - 3000.0).abs() < 400.0 && (az - 45.0).abs() < 1.5 { 300.0 } else { 0.0 }
        });
        let m = HorizonMask::build(&g, 0.0, 0.0);
        assert!(m.at(45.0) > 5.0, "the peak hides what is behind it: {}", m.at(45.0));
        assert!(m.at(40.0) < 0.5 && m.at(50.0) < 0.5, "and nothing else: {} {}", m.at(40.0), m.at(50.0));
        // the rover at the bottom of a crater 12 km across whose rim is 600 m high: from the camera the wall stands some 5
        // degrees high all round; from the top of a 150 m mast more than a degree lower
        let crater = FnGround::new(0.0, 0.0, |x, y| if (x * x + y * y).sqrt() > 6000.0 { 600.0 } else { 0.0 });
        let (low, high) = (HorizonMask::build(&crater, 0.0, 0.0), HorizonMask::build_at(&crater, 0.0, 0.0, 150.0));
        assert!(low.at(123.0) > 4.0 && low.at(123.0) < 5.8, "{}", low.at(123.0));
        assert!(high.at(123.0) < low.at(123.0) - 1.0 && high.mast == 150.0, "{} {}", high.at(123.0), low.at(123.0));
        // a mask of an older save (36 samples) gives the same horizon at its samples
        let old: Vec<f32> = (0..36).map(|i| low.at(i as f64 * 10.0) as f32 + i as f32 * 0.01).collect();
        let back = HorizonMask::from_samples(0.0, 0.0, 0.0, &old);
        assert!((0..36).all(|i| (back.at(i as f64 * 10.0) - old[i] as f64).abs() < 1e-5));
    }
}
