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
        self.gen.height_in(&self.gen.world, x, y, cell_m, &mut sm)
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

/// The horizon is sampled every 2 degrees of azimuth, and along each direction at the resolution the ground is read at
/// (`horizon_steps`): a peak or a notch narrower than 2 degrees, or a crest narrower than a cell of the ground that far
/// (2 m within 80 m, 2.5 % of the distance beyond), is all that can be missed.
pub const MASK_N: usize = 180;
pub const MASK_STEP_DEG: f64 = 360.0 / MASK_N as f64;

/// How far the horizon is looked for: as far as the camera draws the ground, so that a mountain or the wall of a wide
/// crater that stands in the picture hides what is behind it.
const HORIZON_REACH_M: f64 = crate::game::CAMERA_RANGE_M;

/// Sample distances along a ray, up to `reach`: every 2 m from 3 m (the ground right in front of the rover, where a bank
/// of a few metres hides much of the sky), then every 2.5 % of the distance, the cell of the ground that far
/// (`build_at` reads it in cells of d / 40): nothing wider than a cell of the ground falls between two samples. Some 380
/// samples a ray out to 380 km.
fn horizon_steps(reach: f64) -> impl Iterator<Item = f64> {
    std::iter::successors(Some(3.0f64), |d| Some(d + horizon_cell(*d))).take_while(move |d| *d <= reach)
}

/// The cell (m) the ground is read in for the horizon `d` metres away.
fn horizon_cell(d: f64) -> f64 {
    (d / 40.0).max(2.0)
}

pub(crate) struct HorizonSamples {
    key: (u64, u64, u64, f64, f64),
    steps: Vec<f64>,
    heights: Vec<f32>,
    _memory: crate::memcap::Hold,
}

fn ray(i: usize) -> (f64, f64) {
    (i as f64 * MASK_STEP_DEG * DEG).sin_cos()
}

impl HorizonSamples {
    fn key(g: &dyn Ground, x: f64, y: f64) -> (u64, u64, u64, f64, f64) {
        let (epoch, repairs) = g.generator().map_or((0, 0), |g| (g.ctx.epoch(), g.ctx.recoveries()));
        (g.id(), epoch, repairs, x, y)
    }

    pub(crate) fn new(g: &dyn Ground, x: f64, y: f64) -> Self {
        let key = Self::key(g, x, y);
        let steps: Vec<_> = horizon_steps(HORIZON_REACH_M).collect();
        let count = MASK_N * steps.len();
        let memory = crate::memcap::reserve(crate::memcap::Work::Data, count * std::mem::size_of::<f32>() + steps.capacity() * std::mem::size_of::<f64>());
        let mut heights = vec![0.0; count];
        if let Some(gen) = g.generator() {
            let workers = crate::memcap::background().min(rayon::current_num_threads()).min(4);
            let rows = MASK_N.div_ceil(workers);
            let sample = |start: usize, band: &mut [f32]| {
                let mut sm = gen.sampler();
                for (i, row) in band.chunks_exact_mut(steps.len()).enumerate() {
                    let (u, v) = ray(start + i);
                    for (h, &d) in row.iter_mut().zip(&steps) {
                        *h = gen.height_in(&gen.world, x + u * d, y + v * d, horizon_cell(d), &mut sm);
                    }
                }
            };
            // A live radio update cannot queue behind a camera exposure or a terrain rebuild.
            let result = std::thread::scope(|s| -> std::io::Result<()> {
                let (first, rest) = heights.split_at_mut(rows * steps.len());
                for (i, band) in rest.chunks_mut(rows * steps.len()).enumerate() {
                    std::thread::Builder::new().spawn_scoped(s, move || sample((i + 1) * rows, band))?;
                }
                sample(0, first);
                Ok(())
            });
            if result.is_err() {
                sample(0, &mut heights);
            }
        } else {
            for (i, row) in heights.chunks_exact_mut(steps.len()).enumerate() {
                let (u, v) = ray(i);
                for (h, &d) in row.iter_mut().zip(&steps) {
                    *h = g.height_at(x + u * d, y + v * d, horizon_cell(d));
                }
            }
        }
        Self { key, steps, heights, _memory: memory }
    }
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
        Self::measured(g, x, y, mast, &mut None)
    }

    pub(crate) fn measured(g: &dyn Ground, x: f64, y: f64, mast: f64, samples: &mut Option<HorizonSamples>) -> HorizonMask {
        // Mast motion changes the angles and the crest to refine, but not the ground under each ray.
        if samples.as_ref().is_some_and(|s| s.key != HorizonSamples::key(g, x, y)) {
            *samples = None;
        }
        let profile = samples.get_or_insert_with(|| HorizonSamples::new(g, x, y));
        let eye = g.height_at(x, y, 4.0) as f64 + 2.0 + mast;
        let mut el_deg = [0.0f32; MASK_N];
        for (i, (e, row)) in el_deg.iter_mut().zip(profile.heights.chunks_exact(profile.steps.len())).enumerate() {
            let (u, v) = ray(i);
            let angle = |d: f64, height: f32| {
                let h = height as f64 - d * d / (2.0 * R_MARS);
                ((h - eye) / d).atan()
            };
            let (mut best, mut at) = (f64::MIN, 0.0);
            for (&d, &height) in profile.steps.iter().zip(row) {
                let a = angle(d, height);
                if a > best {
                    (best, at) = (a, d);
                }
            }
            // the crest lies within a cell of the highest sample: halve the way to it four times
            let mut half = horizon_cell(at) / 2.0;
            for _ in 0..4 {
                for d in [at - half, at + half] {
                    let a = angle(d, g.height_at(x + u * d, y + v * d, horizon_cell(d)));
                    if d > 0.0 && a > best {
                        (best, at) = (a, d);
                    }
                }
                half /= 2.0;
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
    fn mast_motion_reuses_the_profile_but_rechecks_the_highest_crest() {
        let calls = Arc::new(AtomicU64::new(0));
        let counter = calls.clone();
        let g = FnGround::new(0.0, 0.0, move |x, y| {
            counter.fetch_add(1, Ordering::Relaxed);
            let r = x.hypot(y);
            ((28.0 - (r - 50.0).abs()).max(180.0 - (r - 900.0).abs()).max(0.0) + 0.01 * x) as f32
        });
        let mut profile = None;
        for (x, y, mast, reuse) in [(0.0, 0.0, 0.0, false), (0.0, 0.0, 20.0, true), (0.0, 0.0, 150.0, true), (0.01, 0.0, 75.0, false), (0.01, 0.5, 75.0, false)] {
            calls.store(0, Ordering::Relaxed);
            let mask = HorizonMask::measured(&g, x, y, mast, &mut profile);
            assert_eq!(calls.load(Ordering::Relaxed) < 2000, reuse);
            assert_eq!(mask.el_deg, HorizonMask::build_at(&g, x, y, mast).el_deg);
        }
        let flat = FnGround::flat(0.0, 0.0, 0.0);
        assert_eq!(HorizonMask::measured(&flat, 0.01, 0.5, 75.0, &mut profile).el_deg, [0.0; MASK_N]);
    }

    #[test]
    fn every_generated_horizon_ray_matches_the_ground_at_its_bearing_and_scale() {
        let dir = crate::ctx::fixtures::scratch("horizon_rays");
        let ctx = Arc::new(crate::ctx::CtxStore::new(&dir));
        let region = crate::region::Region::flat(52.0, 0.0, 0.0);
        let gen = Generator::new(World::new(52.0, 0.0), region, ctx, crate::chaos::Chaos::new(1.5, 777));
        let g = PlanetGround::new(Arc::new(gen));
        let (x, y) = (123.25, -93.5);
        let profile = HorizonSamples::new(&g, x, y);
        assert_eq!(profile.heights.len(), MASK_N * profile.steps.len());
        for (i, row) in profile.heights.chunks_exact(profile.steps.len()).enumerate() {
            let (u, v) = ray(i);
            for (&height, &d) in row.iter().zip(&profile.steps) {
                assert_eq!(height, g.height_at(x + u * d, y + v * d, horizon_cell(d)), "ray {i} at {d} m");
            }
        }
        std::fs::remove_dir_all(dir).unwrap();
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

    #[test]
    fn the_wall_of_a_wide_crater_and_a_mountain_as_far_as_the_camera_draws_are_in_the_horizon_of_the_rover_s_camera() {
        let crest = |d: f64, h: f64| ((h - 2.0 - d * d / (2.0 * R_MARS)) / d).atan() / DEG;
        // the rover in the middle of a crater 120 km across whose rim stands 3 km high: 2.35 degrees up all round
        let crater = FnGround::new(0.0, 0.0, |x, y| if x.hypot(y) > 60_000.0 { 3000.0 } else { 0.0 });
        let (m, want) = (HorizonMask::build(&crater, 0.0, 0.0), crest(60_000.0, 3000.0));
        assert!(want > 2.3 && m.el_deg.iter().all(|&e| (e as f64 - want).abs() < 0.05), "{:.3} degrees, from {:?} to {:?}", want, m.el_deg.iter().copied().reduce(f32::min), m.el_deg.iter().copied().reduce(f32::max));
        // a massif 20 km high whose near side is 280 km away to the north stands 1.7 degrees over the horizon there, from
        // the top of the mast as well; one beyond what the camera draws does not count
        let far = |at: f64| FnGround::new(0.0, 0.0, move |x, y| if x.abs() < 60_000.0 && (y - at - 20_000.0).abs() < 20_000.0 { 20_000.0 } else { 0.0 });
        let (low, high) = (HorizonMask::build(&far(280_000.0), 0.0, 0.0), HorizonMask::build_at(&far(280_000.0), 0.0, 0.0, 150.0));
        let want = crest(280_000.0, 20_000.0);
        assert!(want > 1.7 && (low.at(0.0) - want).abs() < 0.05 && low.at(180.0) == 0.0 && low.at(90.0) == 0.0, "{:.3} against {:.3}", low.at(0.0), want);
        assert!((high.at(0.0) - low.at(0.0)).abs() < 0.1 && high.at(0.0) < low.at(0.0), "{:.3} from the mast", high.at(0.0));
        assert!(HORIZON_REACH_M == crate::game::CAMERA_RANGE_M && HorizonMask::build(&far(HORIZON_REACH_M + 10_000.0), 0.0, 0.0).at(0.0) == 0.0);
    }

    /// A bank 15 m high and 20 m wide 40 m from the rover, and the rim of a crater 400 m high and 700 m wide 5.2 km away all
    /// round: neither falls between the samples of a direction (the old ones, 60 m and then 20 % farther each, missed both).
    /// The bank hides the relay orbiter 12 degrees up behind it, and the top of a 150 m mast sees over it again.
    #[test]
    fn a_bank_right_in_front_of_the_rover_and_a_wide_rim_far_away_are_both_in_the_horizon() {
        use crate::{clock, comms};
        let (lon, lat) = (137.4417, -4.5895);
        let crest = |d: f64, h: f64| (h - 2.0 - d * d / (2.0 * R_MARS)) / d;
        // the rim, 5246.8 m away: from the camera 4.29 degrees high in every direction
        let radius = 5246.79191542379;
        let rim = FnGround::new(0.0, 0.0, move |x, y| (400.0 * (1.0 - ((x.hypot(y) - radius) / 350.0).abs()).max(0.0)) as f32);
        let m = HorizonMask::build(&rim, 0.0, 0.0);
        let want = crest(radius, 400.0).atan() / DEG;
        assert!(m.el_deg.iter().all(|&e| e as f64 > want - 0.1 && e as f64 <= want + 1e-3), "{:.3} degrees, from {:?} to {:?}", want, m.el_deg.iter().copied().reduce(f32::min), m.el_deg.iter().copied().reduce(f32::max));
        let Some(astro) = crate::sim::tests::astro() else { return };
        let t0 = clock::et_from_unix(clock::unix_from_ymdhms(2021, 3, 10, 6, 0, 0.0));
        let (et, sight) = (0..20_000)
            .find_map(|k| {
                let t = t0 + k as f64;
                let s = comms::relay_sight(&astro, t, lon, lat, 2.0)?;
                (12.0..16.0).contains(&(s.dir.z.asin() / DEG)).then_some((t, s))
            })
            .expect("the relay 12 to 16 degrees up");
        let az = sight.dir.x.atan2(sight.dir.y);
        let (sa, ca) = az.sin_cos();
        let bank = FnGround::new(lon, lat, move |x, y| (15.0 * (1.0 - ((x * sa + y * ca - 40.0) / 10.0).abs()).max(0.0)) as f32);
        let (low, high) = (HorizonMask::build(&bank, 0.0, 0.0), HorizonMask::build_at(&bank, 0.0, 0.0, 150.0));
        let seen = low.at(az / DEG);
        assert!(seen > 15.0 && seen <= crest(40.0, 15.0).atan() / DEG + 1e-3, "the bank stands {:.2} degrees high", seen);
        let link = |mask: &HorizonMask, eye: f64| comms::link_state(&astro, et, lon, lat, eye, 0.2, &|a| mask.at(a)).unwrap();
        assert!(!link(&low, 2.0).pairs[0], "the bank hides the relay 12 to 16 degrees up");
        assert!(high.at(az / DEG) < 0.01 && link(&high, 152.0).pairs[0], "from the top of the mast the relay is in sight");
        let flat = HorizonMask::build(&FnGround::flat(lon, lat, 0.0), 0.0, 0.0);
        assert!(flat.el_deg.iter().all(|&e| e == 0.0) && link(&flat, 2.0).pairs[0], "open ground hides nothing");
    }
}
