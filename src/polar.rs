//! Polar caps, thin air and deep basins.
//!
//! * The seasonal carbon-dioxide frost. Poleward of the mid-latitudes the ground of a place has an annual energy budget:
//!   where it would cool below the frost point of CO2 (about 148 K) the gas freezes out and holds the ground at that
//!   temperature until the Sun has turned all of it back to gas. The budget is a slow soil model stepped through a Mars
//!   year (in steps of 3 degrees of Ls, so that the fast perihelion season gets fewer days) that gives the mass of the
//!   dry-ice slab for any season, how bright the ground is under it and how fast it sublimates.
//! * The thaw. The gas leaving a sunlit slab pushes the air outwards (a gale), and now and then it bursts through the
//!   ice as a jet that carries dust.
//! * Water. Liquid water exists only between the triple point (611.657 Pa, 273.16 K) and the boiling point at the
//!   local pressure: the thin air of the high places never gets there, the deep basins sometimes do.

use crate::chaos::Chaos;
use crate::env::{declination, dust_altitude_factor, frost_point_k, orbit_r_au, pressure_season, seasonal_dust, sstep, Site, P_DATUM, SCALE_HEIGHT_M, SIGMA, SOLAR_CONST};
use crate::util::*;
use std::f64::consts::PI;

/// Latent heat of sublimation of CO2, J/kg.
pub const LATENT_J_KG: f64 = 5.9e5;
/// Visible albedo of fresh frost (a slab that covers the ground completely).
pub const FROST_ALBEDO: f64 = 0.62;
/// Linear colour of frost: a little bluish white.
pub const FROST_RGB: [f32; 3] = [0.62, 0.64, 0.68];
pub(crate) const FROST_EMISSIVITY: f64 = 0.85;
const GROUND_EMISSIVITY: f64 = 0.95;
/// Density of the slab, kg/m^3.
pub const RHO_ICE: f64 = 1500.0;
/// Poleward of this latitude (degrees) the ground can freeze out CO2 in some season.
pub const MID_LAT: f64 = 35.0;
const NLS: usize = 120;
const LS_STEP: f64 = 360.0 / NLS as f64;
const YEAR_S: f64 = 686.98 * SOL_S;
const RHO_C: f64 = 1.2e6;
const NZ: usize = 12;
/// A slab lighter than the first of these covers nothing, one heavier than the second covers the ground completely (kg/m^2).
const COVER_LO_KG: f64 = 0.3;
const COVER_HI_KG: f64 = 4.5;
const MASS_MAX_KG: f64 = 4000.0;
const SPIN_UP_YEARS: usize = 3;

/// Share of the ground that a slab of `mass` kg/m^2 covers, 0..1.
pub fn cover_of(mass: f64) -> f64 {
    sstep(COVER_LO_KG, COVER_HI_KG, mass)
}

/// The seasonal slab at a place and time.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Ice {
    /// Mass of dry ice, kg per m^2.
    pub mass: f64,
    /// Share of the ground it covers, 0..1.
    pub cover: f64,
    /// Thickness of the slab, metres.
    pub thick_m: f64,
}

/// The seasonal slab on a ground of the given albedo and thermal inertia at `ls` degrees of solar longitude.
pub fn ice(lat_deg: f64, alt_m: f64, albedo: f64, ti: f64, ls: f64) -> Ice {
    if lat_deg.abs() < MID_LAT {
        return Ice::default();
    }
    let mass = annual(lat_deg, alt_m, albedo, ti).mass_at(ls);
    Ice { mass, cover: cover_of(mass), thick_m: mass / RHO_ICE }
}

/// The mass of the slab through one Mars year.
#[derive(Clone, Debug)]
pub struct Annual {
    /// kg/m^2 at Ls = 0, 3, 6, ... degrees.
    mass: [f32; NLS],
}

impl Annual {
    pub fn mass_at(&self, ls: f64) -> f64 {
        let x = ls.rem_euclid(360.0) / LS_STEP;
        let i = x.floor() as usize % NLS;
        let f = x - x.floor();
        let (a, b) = (self.mass[i] as f64, self.mass[(i + 1) % NLS] as f64);
        a + (b - a) * f
    }

    /// The heaviest the slab gets in the year, kg/m^2.
    pub fn peak(&self) -> f64 {
        self.mass.iter().fold(0.0f32, |m, &v| m.max(v)) as f64
    }
}

/// The annual budget of a place (see the module text). Tropical ground has no slab at any time of the year.
pub fn annual(lat_deg: f64, alt_m: f64, albedo: f64, ti: f64) -> Annual {
    if lat_deg.abs() < MID_LAT {
        return Annual { mass: [0.0; NLS] };
    }
    let m = run(lat_deg, alt_m, albedo, ti, SPIN_UP_YEARS);
    Annual { mass: m.map(|v| v as f32) }
}

/// Daily mean insolation at the top of the atmosphere (W/m^2) and the mean cosine of the zenith angle over the lit part of the day.
fn daily_mean(lat_deg: f64, decl: f64, r_au: f64) -> (f64, f64) {
    let (sin_p, cos_p) = (lat_deg * DEG).sin_cos();
    let (sin_d, cos_d) = decl.sin_cos();
    let x = (-(sin_p / cos_p.max(1e-3)) * (sin_d / cos_d.max(1e-3))).clamp(-1.0, 1.0);
    let h0 = x.acos();
    let q = SOLAR_CONST / (r_au * r_au) / PI * (h0 * sin_p * sin_d + cos_p * cos_d * h0.sin());
    let mu = if h0 > 1e-6 { sin_p * sin_d + cos_p * cos_d * h0.sin() / h0 } else { 0.0 };
    (q.max(0.0), mu.max(0.0))
}

/// What the sky and the air give the ground in one step of the year.
#[derive(Clone, Copy)]
struct Force {
    /// Sunlight that reaches the ground before the albedo takes its share (W/m^2, daily mean).
    s_in: f64,
    /// Emissivity of the air and its temperature over bare ground (K).
    eps_a: f64,
    t_atm: f64,
    h_c: f64,
    t_frost: f64,
}

impl Force {
    /// The temperature of the air that touches the ground and the infrared it sends down (W/m^2): over a slab the
    /// air is chilled to a few kelvin above the frost point.
    fn air(&self, cover: f64) -> (f64, f64) {
        let t = self.t_atm + (self.t_frost + 6.0 - self.t_atm) * cover;
        (t, self.eps_a * SIGMA * t.powi(4))
    }
}

/// Solves a tridiagonal system: `lo[i]` x[i-1] + `di[i]` x[i] + `up[i]` x[i+1] = `rhs[i]`; the solution replaces `rhs`.
fn tridiag(lo: &[f64], di: &[f64], up: &[f64], rhs: &mut [f64]) {
    let n = rhs.len();
    let mut cp = [0.0f64; NZ];
    cp[0] = up[0] / di[0];
    rhs[0] /= di[0];
    for i in 1..n {
        let den = di[i] - lo[i] * cp[i - 1];
        cp[i] = up[i] / den;
        rhs[i] = (rhs[i] - lo[i] * rhs[i - 1]) / den;
    }
    for i in (0..n - 1).rev() {
        rhs[i] -= cp[i] * rhs[i + 1];
    }
}

struct Soil {
    cap: [f64; NZ],
    cond: [f64; NZ - 1],
    t: [f64; NZ],
}

impl Soil {
    /// The rows of the layers below the surface for an implicit step of `dt`.
    fn interior(&self, dt: f64) -> ([f64; NZ], [f64; NZ], [f64; NZ], [f64; NZ]) {
        let (mut lo, mut di, mut up, mut rhs) = ([0.0; NZ], [0.0; NZ], [0.0; NZ], [0.0; NZ]);
        for i in 1..NZ {
            let below = if i + 1 < NZ { self.cond[i] } else { 0.0 };
            lo[i] = -self.cond[i - 1];
            di[i] = self.cap[i] / dt + self.cond[i - 1] + below;
            up[i] = -below;
            rhs[i] = self.cap[i] / dt * self.t[i];
        }
        (lo, di, up, rhs)
    }

    /// An implicit step with the surface free: sunlight, the sky, the air and the soil decide its temperature.
    fn free(&self, dt: f64, f: &Force, albedo: f64, eps: f64, cover: f64) -> [f64; NZ] {
        let sig = eps * SIGMA;
        let (t_air, l_down) = f.air(cover);
        let mut tn = self.t[0].clamp(60.0, 400.0);
        let mut out = self.t;
        for _ in 0..2 {
            let a_r = 4.0 * sig * tn.powi(3);
            let (lo, mut di, mut up, mut rhs) = self.interior(dt);
            di[0] = self.cap[0] / dt + a_r + f.h_c + self.cond[0];
            up[0] = -self.cond[0];
            rhs[0] = self.cap[0] / dt * self.t[0] + (1.0 - albedo) * f.s_in + l_down + f.h_c * t_air + 3.0 * sig * tn.powi(4);
            tridiag(&lo, &di, &up, &mut rhs);
            out = rhs;
            tn = out[0].clamp(60.0, 400.0);
        }
        out
    }

    /// An implicit step with the surface held at the frost point: the soil, and what is left of the heat at the surface
    /// (W/m^2; positive turns ice to gas, negative freezes gas out).
    fn pinned(&self, dt: f64, f: &Force, albedo: f64, eps: f64, cover: f64) -> ([f64; NZ], f64) {
        let (lo, di, up, mut rhs) = self.interior(dt);
        rhs[1] += self.cond[0] * f.t_frost;
        tridiag(&lo[1..], &di[1..], &up[1..], &mut rhs[1..]);
        let mut out = rhs;
        out[0] = f.t_frost;
        let (t_air, l_down) = f.air(cover);
        let left = (1.0 - albedo) * f.s_in + l_down + f.h_c * (t_air - f.t_frost) - eps * SIGMA * f.t_frost.powi(4) - self.cond[0] * (f.t_frost - out[1]);
        (out, left)
    }
}

/// Mass of the slab (kg/m^2) at Ls = 0, 3, 6, ... after `years` years of the budget.
fn run(lat_deg: f64, alt_m: f64, albedo: f64, ti: f64, years: usize) -> [f64; NLS] {
    let ti = ti.clamp(30.0, 900.0);
    let albedo = albedo.clamp(0.05, 0.5);
    let k = ti * ti / RHO_C;
    let skin = ti * (YEAR_S / PI).sqrt() / RHO_C;
    let (mut cap, mut dz) = ([0.0; NZ], [0.0; NZ]);
    for i in 0..NZ {
        dz[i] = 0.03 * skin * 1.6f64.powi(i as i32);
        cap[i] = RHO_C * dz[i];
    }
    let mut cond = [0.0; NZ - 1];
    for i in 0..NZ - 1 {
        cond[i] = k / (0.5 * (dz[i] + dz[i + 1]));
    }

    let p_site = P_DATUM * (-alt_m / SCALE_HEIGHT_M).exp();
    let h_c = 0.9 * (p_site / P_DATUM).clamp(0.1, 3.0).powf(0.6);
    let r2: Vec<f64> = (0..NLS).map(|i| orbit_r_au((i as f64 + 0.5) * LS_STEP).powi(2)).collect();
    let r2_sum: f64 = r2.iter().sum();
    let mut dts = [0.0; NLS];
    let mut force = [Force { s_in: 0.0, eps_a: 0.0, t_atm: 0.0, h_c, t_frost: 0.0 }; NLS];
    let mut mean_in = 0.0;
    for i in 0..NLS {
        let ls = (i as f64 + 0.5) * LS_STEP;
        dts[i] = YEAR_S * r2[i] / r2_sum;
        let r_au = r2[i].sqrt();
        let (q, mu) = daily_mean(lat_deg, declination(ls), r_au);
        let tau_datum = seasonal_dust(ls) * 1.1;
        let tau = (tau_datum * dust_altitude_factor(alt_m, tau_datum)).clamp(0.03, 6.0);
        let t_atm = ((q * (1.0 - albedo) / SIGMA).powf(0.25) * 0.93).clamp(150.0, 235.0);
        let eps_a = 0.13 + 0.1 * tau.min(3.0);
        force[i] = Force {
            s_in: q * (-0.4 * tau / mu.max(0.08)).exp(),
            eps_a,
            t_atm,
            h_c,
            t_frost: frost_point_k(p_site * pressure_season(ls)),
        };
        mean_in += force[i].s_in * dts[i] / YEAR_S;
    }
    let t_start = ((mean_in * (1.0 - albedo) / (GROUND_EMISSIVITY * SIGMA)).powf(0.25)).clamp(force[0].t_frost, 260.0);

    let mut soil = Soil { cap, cond, t: [t_start; NZ] };
    let mut m = 0.0f64;
    let mut out = [0.0; NLS];
    for year in 0..years.max(1) {
        for i in 0..NLS {
            let (dt, f) = (dts[i], &force[i]);
            let cover = cover_of(m);
            let a = albedo + (FROST_ALBEDO - albedo) * cover;
            let eps = GROUND_EMISSIVITY + (FROST_EMISSIVITY - GROUND_EMISSIVITY) * cover;
            if m > 0.0 {
                let (next, left) = soil.pinned(dt, f, a, eps, cover);
                soil.t = next;
                m -= left * dt / LATENT_J_KG;
                if m <= 0.0 {
                    // all gone: what is left of the heat warms the ground
                    soil.t[0] = f.t_frost + (-m * LATENT_J_KG / soil.cap[0]).min(40.0);
                    m = 0.0;
                }
            } else {
                let free = soil.free(dt, f, a, eps, cover);
                if free[0] >= f.t_frost {
                    soil.t = free;
                } else {
                    let (next, left) = soil.pinned(dt, f, a, eps, cover);
                    if left < 0.0 {
                        soil.t = next;
                        m = -left * dt / LATENT_J_KG;
                    } else {
                        soil.t = free;
                    }
                }
            }
            m = m.min(MASS_MAX_KG);
            if year + 1 == years.max(1) {
                out[(i + 1) % NLS] = m;
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------------------------
// the thaw

/// The gale of a thaw, m/s: gas that leaves a sunlit slab (`latent` W/m^2 of sunlight turned into sublimation) pushes the
/// cold, heavy air away from the ice.
pub fn thaw_wind_ms(latent_w_m2: f64, cover: f64) -> f64 {
    let s = (latent_w_m2.max(0.0) / 120.0).min(1.6);
    cover.clamp(0.0, 1.0) * 26.0 * s.powf(0.7)
}

/// The direction (degrees, the way a wind is named: where it blows from) of the outflow from the pole at `lat`,
/// turned a little by the rotation of the planet.
pub fn outflow_dir_deg(lat_deg: f64) -> f64 {
    if lat_deg >= 0.0 {
        35.0
    } else {
        145.0
    }
}

/// A jet of gas and dust bursting from a pocket under the ice.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Outburst {
    /// Identifies the event (it stays the same while the jet blows).
    pub id: i64,
    /// Where the jet is in its life: 0 before and after, 1 at its peak.
    pub shape: f64,
    /// How violent this jet is, 0.3..1.
    pub strength: f64,
    /// How far from the site it erupts, metres.
    pub dist_m: f64,
}

const SLOT_S: f64 = 300.0;

/// The jet that blows near the site at `unix`, if one does: sunlit ice that turns to gas (`latent` W/m^2) seals pockets
/// of gas under a clear crust until they burst. They come in 5-minute slots, one at most per slot and place.
pub fn outburst(site: &Site, unix: f64, cover: f64, latent_w_m2: f64, ch: &Chaos) -> Option<Outburst> {
    let s = (latent_w_m2 / 60.0).clamp(0.0, 1.5) * cover.clamp(0.0, 1.0);
    if s < 0.1 {
        return None;
    }
    let slot = (unix / SLOT_S).floor();
    let key = slot as i64 * 3 + (site.lon * 7.0 + site.lat * 13.0) as i64;
    let fs = ch.feature_seed(key, 0x1E70);
    let h = |n: i64| hash2f(key, n, fs) as f64;
    let p = (0.3 * s * ch.boost() as f64).min(0.9);
    if h(1) >= p {
        return None;
    }
    let dur = 12.0 + 50.0 * h(2);
    let start = slot * SLOT_S + (SLOT_S - dur) * h(3);
    let x = (unix - start) / dur;
    if !(0.0..=1.0).contains(&x) {
        return None;
    }
    Some(Outburst { id: key, shape: (x * PI).sin().powi(2), strength: 0.3 + 0.7 * h(5), dist_m: 8.0 + 800.0 * h(4).sqrt() })
}

impl Outburst {
    /// How much of the jet reaches the site: 1 at its mouth, 0 a kilometre and a quarter away.
    pub fn reach(&self) -> f64 {
        (1.0 - self.dist_m / 1250.0).clamp(0.0, 1.0)
    }
}

// ---------------------------------------------------------------------------------------------
// water

/// What water on the ground would do.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Water {
    /// Colder than melting ice.
    #[default]
    Ice,
    /// Warm enough, but the pressure is below the triple point: ice turns to vapour, liquid cannot stay.
    Vapour,
    /// Pressure and temperature allow liquid water, for a while (the dry air takes it away).
    Liquid,
    /// Warmer than the boiling point at this pressure.
    Boils,
}

impl Water {
    pub fn label(self) -> &'static str {
        match self {
            Water::Ice => "ICE",
            Water::Vapour => "VAPOUR ONLY",
            Water::Liquid => "LIQUID POSSIBLE",
            Water::Boils => "BOILS",
        }
    }
}

pub const TRIPLE_PA: f64 = 611.657;
pub const TRIPLE_K: f64 = 273.16;

/// Boiling point of water (K) at a pressure; `None` below the triple point, where water has none.
pub fn boiling_k(p_pa: f64) -> Option<f64> {
    if p_pa < TRIPLE_PA {
        return None;
    }
    const L_OVER_R: f64 = 2.5e6 / 461.5;
    Some(1.0 / (1.0 / TRIPLE_K - (p_pa / TRIPLE_PA).ln() / L_OVER_R))
}

/// The phase water takes on ground of `ground_k` under `p_pa`.
pub fn water_phase(p_pa: f64, ground_k: f64) -> Water {
    if ground_k < TRIPLE_K {
        return Water::Ice;
    }
    match boiling_k(p_pa) {
        None => Water::Vapour,
        Some(b) if ground_k > b => Water::Boils,
        Some(_) => Water::Liquid,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore]
    fn print_table() {
        for (lat, alt) in [(40.0, 0.0), (45.0, 0.0), (50.0, 0.0), (55.0, 0.0), (60.0, 0.0), (65.0, 0.0), (70.0, 0.0), (75.0, 0.0), (80.0, 0.0), (85.0, 0.0), (89.0, 0.0), (-40.0, 0.0), (-45.0, 0.0), (-50.0, 0.0), (-55.0, 0.0), (-60.0, 0.0), (-65.0, 0.0), (-70.0, 0.0), (-75.0, 0.0), (-80.0, 0.0), (-85.0, 0.0), (-89.0, 0.0)] {
            let a = annual(lat, alt, 0.25, 250.0);
            let row: Vec<String> = (0..24).map(|i| format!("{:5.0}", a.mass_at(i as f64 * 15.0))).collect();
            println!("lat {:5.0} peak {:6.0}: {}", lat, a.peak(), row.join(""));
        }
    }
}
