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
/// The Mars tropical year (equinox to equinox, the cycle of Ls) in Earth days: 668.5921 sols (NASA GISS Mars24 notes). It
/// becomes seconds with the 86 400 s of an Earth day, not with the longer sol.
const TROPICAL_YEAR_EARTH_DAYS: f64 = 686.9725;
const EARTH_DAY_S: f64 = 86_400.0;
const YEAR_S: f64 = TROPICAL_YEAR_EARTH_DAYS * EARTH_DAY_S;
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

/// The distance of the Sun (AU) in the middle of each step of Ls = 0, 3, 6 ... degrees.
fn step_distances() -> [f64; NLS] {
    std::array::from_fn(|i| orbit_r_au((i as f64 + 0.5) * LS_STEP))
}

/// How long each of those steps takes (s): a planet sweeps equal angles in times proportional to the square of its
/// distance, so the fast perihelion season gets fewer days. The steps add up to the year.
fn step_seconds(dist_au: &[f64; NLS]) -> [f64; NLS] {
    let sum: f64 = dist_au.iter().map(|r| r * r).sum();
    dist_au.map(|r| YEAR_S * r * r / sum)
}

/// How deep (m) the soil follows the seasons: the thermal inertia over the heat capacity of a cubic metre, times the square
/// root of the year over pi.
fn skin_depth_m(ti: f64) -> f64 {
    ti * (YEAR_S / PI).sqrt() / RHO_C
}

/// Mass of the slab (kg/m^2) at Ls = 0, 3, 6, ... after `years` years of the budget.
fn run(lat_deg: f64, alt_m: f64, albedo: f64, ti: f64, years: usize) -> [f64; NLS] {
    let ti = ti.clamp(30.0, 900.0);
    let albedo = albedo.clamp(0.05, 0.5);
    let k = ti * ti / RHO_C;
    let skin = skin_depth_m(ti);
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
    let dist = step_distances();
    let dts = step_seconds(&dist);
    let mut force = [Force { s_in: 0.0, eps_a: 0.0, t_atm: 0.0, h_c, t_frost: 0.0 }; NLS];
    let mut mean_in = 0.0;
    for i in 0..NLS {
        let ls = (i as f64 + 0.5) * LS_STEP;
        let (q, mu) = daily_mean(lat_deg, declination(ls), dist[i]);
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
    // the extreme mode: jets three times as often
    let p = (0.3 * s * ch.boost() as f64 * (1.0 + 2.0 * ch.extreme() as f64)).min(0.9);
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

/// How far from the mouth of a jet its blast still hurts a machine, metres.
pub const JET_BLAST_M: f64 = 150.0;
/// A strong jet that breaks out this close to a machine bursts the ground under it.
pub const JET_BREAKOUT_M: f64 = 30.0;

/// What the blast of a jet (`strength` 0.3..1) takes from the health of a rover `dist_m` from its mouth, percentage points:
/// nothing beyond `JET_BLAST_M`, falling off with the square of the distance.
pub fn jet_damage_pct(dist_m: f64, strength: f64) -> f64 {
    let near = (1.0 - dist_m / JET_BLAST_M).clamp(0.0, 1.0);
    (3.0 + 27.0 * strength.clamp(0.0, 1.0)) * near * near
}

/// Whether a jet bursts the ground under a machine: only a strong one, right under the wheels.
pub fn jet_breaks_ground(dist_m: f64, strength: f64) -> bool {
    dist_m < JET_BREAKOUT_M && strength > 0.75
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

    const ALBEDO: f64 = 0.25;
    const TI: f64 = 250.0;

    #[test]
    fn the_tropics_and_the_middle_latitudes_have_no_dry_ice_in_any_season() {
        for lat in [0.0, 20.0, 34.9, -34.9, -20.0] {
            assert_eq!(annual(lat, 0.0, ALBEDO, TI).peak(), 0.0, "lat {}", lat);
            for ls in [0.0, 90.0, 180.0, 270.0] {
                assert_eq!(ice(lat, 0.0, ALBEDO, TI, ls), Ice::default());
            }
        }
    }

    #[test]
    fn the_northern_cap_freezes_out_in_autumn_and_winter_and_is_gone_by_summer() {
        let a = annual(85.0, 0.0, ALBEDO, TI);
        let heaviest = a.peak();
        assert!((300.0..900.0).contains(&heaviest), "the seasonal slab at 85 N peaks at {} kg/m2", heaviest);
        // it is already thick when the northern spring begins and thins out until it is gone, in the order of the seasons
        let (spring, mid, late) = (a.mass_at(15.0), a.mass_at(45.0), a.mass_at(75.0));
        assert!(spring > 0.8 * heaviest && spring > mid && mid > late && late > 0.0, "{} {} {}", spring, mid, late);
        for ls in [100.0, 120.0, 150.0] {
            assert_eq!(a.mass_at(ls), 0.0, "bare ground in the northern summer, Ls {}", ls);
        }
        // and freezes out again from the end of summer, thickest in the polar night
        assert!(a.mass_at(190.0) > 0.0 && a.mass_at(260.0) > a.mass_at(200.0));
        // the farther from the pole, the thinner and the shorter the slab
        let low = annual(65.0, 0.0, ALBEDO, TI);
        assert!(low.peak() < heaviest && low.mass_at(60.0) < a.mass_at(60.0));
        assert_eq!(annual(45.0, 0.0, ALBEDO, TI).mass_at(180.0), 0.0);
    }

    #[test]
    fn the_southern_cap_never_goes_away_at_the_pole_and_is_heavier_than_the_northern() {
        let s = annual(-85.0, 0.0, ALBEDO, TI);
        let n = annual(85.0, 0.0, ALBEDO, TI);
        let lightest = (0..24).map(|i| s.mass_at(i as f64 * 15.0)).fold(f64::MAX, f64::min);
        assert!(lightest > 100.0, "a residual slab all year, not {} kg/m2", lightest);
        assert!(s.peak() > 1.4 * n.peak(), "the southern night is longer and colder: {} against {}", s.peak(), n.peak());
        // the slab is thickest in the southern winter and thinnest at the end of the southern summer
        assert!(s.mass_at(200.0) > s.mass_at(330.0) && s.mass_at(200.0) > s.mass_at(60.0));
    }

    #[test]
    fn a_slab_covers_the_ground_in_proportion_to_its_mass() {
        assert_eq!(cover_of(0.0), 0.0);
        assert_eq!(cover_of(COVER_LO_KG), 0.0);
        assert_eq!(cover_of(COVER_HI_KG), 1.0);
        assert_eq!(cover_of(500.0), 1.0);
        let mut last = 0.0;
        for k in 0..=20 {
            let c = cover_of(COVER_LO_KG + (COVER_HI_KG - COVER_LO_KG) * k as f64 / 20.0);
            assert!(c >= last);
            last = c;
        }
        let slab = ice(85.0, 0.0, ALBEDO, TI, 15.0);
        assert_eq!(slab.cover, 1.0);
        assert!((slab.thick_m - slab.mass / RHO_ICE).abs() < 1e-12 && slab.thick_m > 0.2 && slab.thick_m < 0.6, "{}", slab.thick_m);
    }

    #[test]
    fn the_thaw_blows_the_harder_the_more_sunlight_turns_to_gas_and_only_over_ice() {
        assert_eq!(thaw_wind_ms(0.0, 1.0), 0.0);
        assert_eq!(thaw_wind_ms(-30.0, 1.0), 0.0, "gas that freezes out blows nothing");
        assert_eq!(thaw_wind_ms(120.0, 0.0), 0.0, "bare ground has no thaw");
        let (a, b, c) = (thaw_wind_ms(30.0, 1.0), thaw_wind_ms(60.0, 1.0), thaw_wind_ms(120.0, 1.0));
        assert!(a > 5.0 && a < b && b < c && (24.0..28.0).contains(&c), "{} {} {}", a, b, c);
        assert!(thaw_wind_ms(60.0, 0.5) < b);
        assert!(thaw_wind_ms(1000.0, 1.0) < 40.0, "a gale, not a shock wave");
        assert_eq!(outflow_dir_deg(85.0), 35.0);
        assert_eq!(outflow_dir_deg(-85.0), 145.0);
    }

    fn jets_over(site: &Site, ch: &Chaos, cover: f64, latent: f64, from: f64, hours: f64) -> Vec<(i64, f64, f64, f64)> {
        let mut seen: Vec<(i64, f64, f64, f64)> = Vec::new();
        let mut t = from;
        while t < from + hours * 3600.0 {
            if let Some(j) = outburst(site, t, cover, latent, ch) {
                assert!((0.0..=1.0).contains(&j.shape), "{:?}", j);
                assert!((0.3..=1.0).contains(&j.strength), "{:?}", j);
                assert!((8.0..=808.0).contains(&j.dist_m), "{:?}", j);
                match seen.iter_mut().find(|s| s.0 == j.id) {
                    Some(s) => assert_eq!((s.2, s.3), (j.strength, j.dist_m), "a jet keeps its strength and its place while it blows"),
                    None => seen.push((j.id, j.shape, j.strength, j.dist_m)),
                }
            }
            t += 5.0;
        }
        seen
    }

    /// The extreme mode breaks three times as many jets out of the thawing ice; up to 1.95 there are as many as there were.
    #[test]
    fn the_extreme_mode_breaks_three_times_as_many_jets_out_of_the_ice() {
        let site = Site { lon: 20.0, lat: 85.0, alt_m: -2000.0 };
        let jets = |level: f32| jets_over(&site, &Chaos::new(level, 9), 1.0, 20.0, 1.6e9, 72.0).len() as f64;
        let (calm, wild) = (jets(1.95), jets(2.0));
        // 0.3 * 2 * (20 / 60) = 0.2 per five minutes at 1.95, three times that at 2: some 170 and 520 in three days
        assert!((120.0..230.0).contains(&calm) && (wild / calm - 3.0).abs() < 0.5, "{} jets against {}", wild, calm);
    }

    #[test]
    fn jets_break_out_of_sunlit_ice_now_and_then_in_the_same_places_and_moments_every_time() {
        let site = Site { lon: 20.0, lat: 85.0, alt_m: -2000.0 };
        let ch = Chaos::deterministic();
        let from = 1.6e9;
        let day = jets_over(&site, &ch, 1.0, 40.0, from, 24.0);
        // the chance is 0.3 * (40 / 60) = 0.2 per five minutes: some 58 a day
        assert!((30..=90).contains(&day.len()), "{} jets in a day", day.len());
        assert_eq!(day, jets_over(&site, &ch, 1.0, 40.0, from, 24.0), "the same game, the same jets");
        let other = jets_over(&Site { lon: 21.0, ..site }, &ch, 1.0, 40.0, from, 24.0);
        assert_ne!(day.iter().map(|j| j.0).collect::<Vec<_>>(), other.iter().map(|j| j.0).collect::<Vec<_>>(), "another place, other jets");
        // strong and weak, near and far ones
        assert!(day.iter().any(|j| j.2 > 0.8) && day.iter().any(|j| j.2 < 0.5));
        assert!(day.iter().any(|j| j.3 < 200.0) && day.iter().any(|j| j.3 > 500.0));
        // the more random the world, the more of them
        let wild = jets_over(&site, &Chaos::new(2.0, 9), 1.0, 40.0, from, 24.0);
        assert!(wild.len() > day.len(), "{} against {}", wild.len(), day.len());
    }

    #[test]
    fn there_are_no_jets_without_sunlit_ice() {
        let site = Site { lon: 20.0, lat: 85.0, alt_m: 0.0 };
        let ch = Chaos::deterministic();
        assert!(jets_over(&site, &ch, 1.0, 0.0, 1.6e9, 6.0).is_empty(), "no sunlight, no gas");
        assert!(jets_over(&site, &ch, 1.0, -20.0, 1.6e9, 6.0).is_empty(), "gas that freezes out does not burst");
        assert!(jets_over(&site, &ch, 0.0, 60.0, 1.6e9, 6.0).is_empty(), "bare ground has no gas pockets");
        assert!(jets_over(&site, &ch, 1.0, 3.0, 1.6e9, 6.0).is_empty(), "too little sunlight");
    }

    #[test]
    fn a_jet_hurts_what_is_close_to_its_mouth_and_breaks_the_ground_only_right_under_a_machine() {
        assert_eq!(jet_damage_pct(JET_BLAST_M, 1.0), 0.0);
        assert_eq!(jet_damage_pct(1000.0, 1.0), 0.0);
        let strong = jet_damage_pct(0.0, 1.0);
        assert!((strong - 30.0).abs() < 1e-9, "{}", strong);
        assert!((jet_damage_pct(0.0, 0.3) - 11.1).abs() < 1e-9);
        let mut last = f64::MAX;
        for d in (0..=150).step_by(10) {
            let h = jet_damage_pct(d as f64, 0.7);
            assert!(h <= last && h >= 0.0);
            last = h;
        }
        assert!(jet_damage_pct(30.0, 0.5) > jet_damage_pct(30.0, 0.3));
        assert!(jet_breaks_ground(10.0, 0.9) && !jet_breaks_ground(10.0, 0.6) && !jet_breaks_ground(JET_BREAKOUT_M, 1.0));
        let j = Outburst { id: 1, shape: 1.0, strength: 1.0, dist_m: 625.0 };
        assert!((j.reach() - 0.5).abs() < 1e-12);
        assert_eq!(Outburst { dist_m: 2000.0, ..j }.reach(), 0.0);
    }

    #[test]
    fn water_is_liquid_only_between_the_triple_point_and_the_boiling_point() {
        assert_eq!(boiling_k(500.0), None, "below the triple point there is no boiling point");
        assert!((boiling_k(TRIPLE_PA).unwrap() - TRIPLE_K).abs() < 1e-6);
        // in the deep Hellas the boiling point is a few degrees above the melting point
        let deep = boiling_k(1100.0).unwrap();
        assert!((280.0..284.0).contains(&deep), "{}", deep);
        assert!(boiling_k(1300.0).unwrap() > deep);
        assert_eq!(water_phase(1000.0, 250.0), Water::Ice);
        assert_eq!(water_phase(500.0, 280.0), Water::Vapour);
        assert_eq!(water_phase(100.0, 290.0), Water::Vapour, "the air at the top of Olympus");
        assert_eq!(water_phase(1000.0, 276.0), Water::Liquid);
        assert_eq!(water_phase(1000.0, 290.0), Water::Boils);
        assert_eq!(water_phase(TRIPLE_PA - 1.0, TRIPLE_K + 5.0), Water::Vapour);
        assert_eq!(Water::Liquid.label(), "LIQUID POSSIBLE");
    }

    #[test]
    fn the_seasonal_year_is_the_tropical_year_of_mars_in_seconds() {
        // 668.5921 sols (NASA GISS Mars24) and 686.9725 Earth days are the same duration, whichever way it is counted
        let by_sols = 668.5921 * SOL_S;
        assert!((YEAR_S - by_sols).abs() / by_sols < 1e-6, "{} s against {} s", YEAR_S, by_sols);
        assert!((YEAR_S / EARTH_DAY_S - 686.9725).abs() < 1e-9);
        // the Earth-day count times the length of a sol (686.98 * 88 775 s) is the mix-up of the first version: 2.75 % too long
        let mixed_up = 686.98 * SOL_S;
        assert!((mixed_up / YEAR_S - 1.0275).abs() < 1e-3 && (mixed_up - YEAR_S).abs() > 1.6e6);
        // the soil follows the seasons down to a depth that goes with the square root of that year
        let by_sols_depth = 250.0 / RHO_C * (by_sols / PI).sqrt();
        let depth = skin_depth_m(250.0);
        assert!((depth - by_sols_depth).abs() / by_sols_depth < 1e-6 && (0.90..0.91).contains(&depth), "{} m", depth);
    }

    #[test]
    fn the_steps_of_the_year_add_up_to_the_year_and_the_sun_is_slowest_at_aphelion() {
        let steps = step_seconds(&step_distances());
        let total: f64 = steps.iter().sum();
        assert!((total - YEAR_S).abs() < 1e-3, "the steps add up to {} s, the year is {} s", total, YEAR_S);
        assert!((total / SOL_S - 668.5921).abs() < 1e-3, "{} sols", total / SOL_S);
        assert!(steps.iter().all(|s| s.is_finite() && *s > 0.0));
        // the time of a step goes with the square of the distance of the Sun: Ls 71 (aphelion) against Ls 251 (perihelion)
        let (aphelion, perihelion) = (steps[(71.0 / LS_STEP) as usize], steps[(251.0 / LS_STEP) as usize]);
        let (e, longer) = (0.0934f64, perihelion / aphelion);
        assert!((longer - ((1.0 - e) / (1.0 + e)).powi(2)).abs() < 0.01, "perihelion step over aphelion step: {}", longer);
        assert!(steps.iter().all(|s| (YEAR_S / NLS as f64 * 0.6..YEAR_S / NLS as f64 * 1.5).contains(s)));
    }

    #[test]
    fn the_seasonal_budget_is_finite_and_the_same_every_time_up_to_the_poles() {
        for (lat, alt, albedo, ti) in [(85.0, 0.0, 0.25, 250.0), (-85.0, 1500.0, 0.35, 150.0), (65.0, -2000.0, 0.2, 400.0), (-70.0, 0.0, 0.25, 250.0), (89.9, 0.0, 0.25, 250.0), (90.0, 0.0, 0.25, 250.0), (-90.0, 0.0, 0.25, 250.0)] {
            let (a, b) = (annual(lat, alt, albedo, ti), annual(lat, alt, albedo, ti));
            assert_eq!(a.mass, b.mass, "lat {} is not repeatable", lat);
            assert!(a.mass.iter().all(|m| m.is_finite() && (0.0..=MASS_MAX_KG as f32).contains(m)), "lat {}: {:?}", lat, a.mass);
            assert!(a.peak() > 0.0, "a cap forms at {} degrees", lat);
            assert!(ice(lat, alt, albedo, ti, 200.0).thick_m.is_finite());
        }
    }
}
