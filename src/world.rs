//! Sky and air at a place and time, assembled from the ephemeris, the environment model and the chaos source.

use crate::astro::{self, Astro, Enu, Snapshot, BODY_PHOBOS};
use crate::chaos::Chaos;
use crate::clock;
use crate::env::{sample_env, Env, Site, SkyState, Surface};
use crate::sky::SkyModel;
use crate::util::*;
use std::f64::consts::PI;

/// Atmosphere, Sun and sensors at a place and time, without the picture-oriented sky model.
pub struct Atmosphere {
    pub snap: Snapshot,
    pub enu: Enu,
    pub sky: SkyState,
    pub env: Env,
}

pub fn atmosphere(astro: &Astro, chaos: &Chaos, site: &Site, grid: f64, unix: f64, surf: &Surface) -> Option<Atmosphere> {
    let et = clock::et_from_unix(unix);
    let snap = astro.snapshot(et)?;
    // the sky is turned to the axes of the map grid of the ground, so that its azimuths go with those of the camera
    let enu = astro::enu(site.lon, site.lat).rotated(grid);
    let (az, el) = astro::az_el(snap.local_dir(snap.sun, &enu));
    let ltst = astro::ltst_hours(snap.frame.m.mulv(snap.sun), site.lon);
    let md = astro.mars_date(unix, site.lon)?;
    let sky = SkyState {
        unix,
        sun_el: el,
        sun_az: az,
        ltst_h: ltst,
        ls_deg: astro.ls_deg(et)?,
        sun_au: snap.sun.norm() / AU_KM,
        mars_year: md.year,
        moon_lux: moon_illuminance(&snap, &enu, site),
    };
    let env = sample_env(site, &sky, surf, chaos);
    Some(Atmosphere { snap, enu, sky, env })
}

pub struct Conditions {
    pub unix: f64,
    pub site: Site,
    /// True azimuth (radians) of the north of the map grid at the site: the sky is in the azimuths of that grid.
    pub grid: f64,
    pub snap: Snapshot,
    pub enu: Enu,
    pub sky: SkyState,
    pub env: Env,
    pub model: SkyModel,
}

impl Conditions {
    /// Moves the bodies of the sky model to another moment of the same place: where they are and how the sky is turned. The
    /// air (`sky`, `env`, the light and the clouds of the model) stays as it was made. False when the ephemeris has nothing
    /// for that moment.
    pub fn retime(&mut self, astro: &Astro, unix: f64) -> bool {
        let Some(snap) = astro.snapshot(clock::et_from_unix(unix)) else { return false };
        self.model.retime(&self.site, &snap, &self.enu);
        self.snap = snap;
        true
    }
}

/// Light of Phobos and Deimos on the ground (lux), from their phase and elevation.
fn moon_illuminance(snap: &Snapshot, enu: &Enu, site: &Site) -> f64 {
    let rover_km = (astro::surface_radius(site.lat) + site.alt_m) / 1000.0;
    let rover = snap.frame.m.transpose().mulv(enu.u * rover_km);
    let e_sun = crate::env::SOLAR_CONST / (snap.sun.norm() / AU_KM).powi(2) * 93.0;
    let mut lux = 0.0;
    for b in [&snap.phobos, &snap.deimos] {
        if snap.in_mars_shadow(b) {
            continue;
        }
        let v = b.vec - rover;
        let up = snap.local_dir(v, enu).z;
        if up <= 0.0 {
            continue;
        }
        let sun_dir = (snap.sun - b.vec).unit();
        let alpha = sun_dir.dot((-v).unit()).clamp(-1.0, 1.0).acos();
        let phi = (alpha.sin() + (PI - alpha) * alpha.cos()) / PI;
        let albedo = if b.id == BODY_PHOBOS { 0.071 } else { 0.068 };
        lux += 2.0 / 3.0 * albedo * e_sun * (b.radius_km / v.norm()).powi(2) * phi * up;
    }
    lux
}

/// `grid` is the true azimuth (radians) of the north of the map grid of the ground at the site (see `World::convergence`).
pub fn conditions(astro: &Astro, chaos: &Chaos, site: Site, grid: f64, unix: f64, surf: &Surface) -> Option<Conditions> {
    let Atmosphere { snap, enu, sky, env } = atmosphere(astro, chaos, &site, grid, unix, surf)?;
    let model = SkyModel::new(&site, &sky, &env, &snap, &enu, chaos.feature_seed(77, 0x5C10D));
    Some(Conditions { unix, site, grid, snap, enu, sky, env, model })
}

/// Ground properties for the thermal model from a terrain sample.
pub fn surface_of(albedo_rgb: [f32; 3], ti: f32) -> Surface {
    let a = (0.2126 * albedo_rgb[0] + 0.7152 * albedo_rgb[1] + 0.0722 * albedo_rgb[2]) * 1.15;
    Surface { albedo: a.clamp(0.06, 0.45), ti: ti.clamp(40.0, 700.0) }
}
