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
        let sampler = Mutex::new(gen.ctx.sampler_shared());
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

/// Elevation angle (degrees) of the terrain horizon in every direction, as seen from the rover; it decides when
/// Earth or the relay satellite is hidden behind hills.
#[derive(Clone, Debug)]
pub struct HorizonMask {
    pub x: f64,
    pub y: f64,
    pub el_deg: [f32; 36],
}

/// Sample distances: 60 m growing by 20 % per step up to 24 km.
fn horizon_steps() -> impl Iterator<Item = f64> {
    std::iter::successors(Some(60.0f64), |d| Some(d * 1.2)).take_while(|d| *d <= 24_000.0)
}

impl HorizonMask {
    pub fn flat(x: f64, y: f64) -> HorizonMask {
        HorizonMask { x, y, el_deg: [0.0; 36] }
    }

    pub fn build(g: &dyn Ground, x: f64, y: f64) -> HorizonMask {
        let eye = g.height_at(x, y, 4.0) as f64 + 2.0;
        let mut el_deg = [0.0f32; 36];
        for (i, e) in el_deg.iter_mut().enumerate() {
            let az = (i as f64 * 10.0) * DEG;
            let mut best = f64::MIN;
            for d in horizon_steps() {
                let (px, py) = (x + az.sin() * d, y + az.cos() * d);
                let h = g.height_at(px, py, (d / 40.0).max(2.0)) as f64 - d * d / (2.0 * R_MARS);
                best = best.max(((h - eye) / d).atan());
            }
            *e = (best / DEG).max(0.0) as f32;
        }
        HorizonMask { x, y, el_deg }
    }

    /// Horizon elevation (degrees) towards a compass azimuth, interpolated between the 10 degree samples.
    pub fn at(&self, az_deg: f64) -> f64 {
        let a = wrap360(az_deg) / 10.0;
        let (i, f) = (a.floor() as usize % 36, a - a.floor());
        let (p, q) = (self.el_deg[i] as f64, self.el_deg[(i + 1) % 36] as f64);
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
        assert!((m.at(95.0) - 0.5 * (m.at(90.0) + m.at(100.0))).abs() < 1e-6);
    }
}
