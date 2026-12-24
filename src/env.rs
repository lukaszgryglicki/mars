//! Environment model of the Martian surface: pressure, temperatures (1-D soil heat conduction), wind, dust,
//! radiation, UV, light level and gas composition. Everything is a pure function of place, time and the
//! randomness settings (`Chaos`): level 0 gives one fixed reproducible world, higher levels re-roll weather and events.

use crate::chaos::Chaos;
use crate::polar::{self, Water};
use crate::util::*;

pub const SIGMA: f64 = 5.670_374e-8;
pub const SOLAR_CONST: f64 = 1361.0;
/// Mean surface pressure at the datum (Pa).
pub const P_DATUM: f64 = 610.0;
pub const SCALE_HEIGHT_M: f64 = 11_100.0;
pub const OBLIQUITY_DEG: f64 = 25.19;

#[derive(Clone, Copy, Debug)]
pub struct Site {
    pub lon: f64,
    pub lat: f64,
    pub alt_m: f64,
}

#[derive(Clone, Copy, Debug)]
pub struct SkyState {
    /// Seconds since 1970 (UTC).
    pub unix: f64,
    /// Sun elevation / azimuth at the site (radians).
    pub sun_el: f64,
    pub sun_az: f64,
    /// Local true solar time, hours.
    pub ltst_h: f64,
    pub ls_deg: f64,
    pub sun_au: f64,
    pub mars_year: i32,
    /// Illuminance from Phobos/Deimos in lux.
    pub moon_lux: f64,
}

#[derive(Clone, Copy, Debug)]
pub struct Surface {
    /// Bolometric albedo.
    pub albedo: f32,
    /// Thermal inertia, J m^-2 K^-1 s^-1/2.
    pub ti: f32,
}

impl Default for Surface {
    fn default() -> Self {
        Surface { albedo: 0.25, ti: 200.0 }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Composition {
    pub co2: f32,
    pub n2: f32,
    pub ar: f32,
    pub o2: f32,
    pub co: f32,
    pub h2o: f32,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Env {
    pub pressure_pa: f32,
    pub air_temp_c: f32,
    pub ground_temp_c: f32,
    pub wind_ms: f32,
    pub wind_dir_deg: f32,
    pub tau: f32,
    pub uv_wm2: f32,
    pub uv_bc_wm2: f32,
    pub dose_usv_h: f32,
    pub lux: f32,
    pub lv: f32,
    pub rel_humidity: f32,
    pub density: f32,
    pub sound_speed: f32,
    pub comp: Composition,
    pub frost: bool,
    pub dust_devil: bool,
    pub sep_event: bool,
    pub clouds: Clouds,
    /// Share of the ground covered by the seasonal slab of dry ice (0..1) and the slab's thickness, metres.
    pub ice_cover: f32,
    pub ice_m: f32,
    /// Dry ice turning to gas (positive) or gas freezing out (negative), kg per m^2 per hour.
    pub sublimation: f32,
    /// The extra wind of the thaw, m/s: gas leaving the ice pushes the air outwards.
    pub thaw_wind_ms: f32,
    /// A jet of gas and dust erupting from the ice: how far it has come (0..1, 0 = none), its distance (m), its strength
    /// (0.3..1) and which jet it is.
    pub outburst: f32,
    pub outburst_m: f32,
    pub outburst_strength: f32,
    pub outburst_id: i64,
    /// What water on the ground would do now, and the temperature (K) at which it boils at this pressure (0: below the
    /// triple point, where it does not).
    pub water: Water,
    pub boil_k: f32,
    /// How the gases of the extreme mode turn the colour of the sky (`Chaos::extreme`): redder above 0, bluer below, 0 always
    /// in a normal game.
    pub sky_tint: f32,
}

pub fn dust_class(tau: f32) -> &'static str {
    match tau {
        t if t < 0.4 => "CLEAR",
        t if t < 0.8 => "NORMAL",
        t if t < 1.5 => "HAZY",
        t if t < 3.0 => "DUSTY",
        t if t < 5.0 => "STORM",
        _ => "GLOBAL STORM",
    }
}

// ---------------------------------------------------------------------------------------------
// orbit helpers

/// Heliocentric distance (AU) from Ls (perihelion at Ls = 251).
pub fn orbit_r_au(ls_deg: f64) -> f64 {
    let e = 0.0934;
    1.5237 * (1.0 - e * e) / (1.0 + e * ((ls_deg - 251.0 + 360.0) * DEG).cos())
}

/// Sub-solar latitude (rad) from Ls.
pub fn declination(ls_deg: f64) -> f64 {
    ((OBLIQUITY_DEG * DEG).sin() * (ls_deg * DEG).sin()).asin()
}

// ---------------------------------------------------------------------------------------------
// dust

struct GlobalStorm {
    my: i32,
    ls_start: f64,
    ls_peak: f64,
    ls_end: f64,
    tau: f64,
}

/// Documented planet-encircling storms (Mars Year, Ls window, peak visible optical depth).
const GLOBAL_STORMS: [GlobalStorm; 6] = [
    GlobalStorm { my: 9, ls_start: 260.0, ls_peak: 290.0, ls_end: 345.0, tau: 5.5 },
    GlobalStorm { my: 12, ls_start: 205.0, ls_peak: 215.0, ls_end: 250.0, tau: 3.5 },
    GlobalStorm { my: 12, ls_start: 268.0, ls_peak: 278.0, ls_end: 320.0, tau: 4.0 },
    GlobalStorm { my: 25, ls_start: 185.0, ls_peak: 205.0, ls_end: 260.0, tau: 4.2 },
    GlobalStorm { my: 28, ls_start: 262.0, ls_peak: 280.0, ls_end: 330.0, tau: 5.5 },
    GlobalStorm { my: 34, ls_start: 184.0, ls_peak: 205.0, ls_end: 275.0, tau: 8.5 },
];

fn bump(x: f64, a: f64, peak: f64, b: f64) -> f64 {
    if x <= a || x >= b {
        0.0
    } else if x < peak {
        let t = (x - a) / (peak - a);
        t * t * (3.0 - 2.0 * t)
    } else {
        let t = (b - x) / (b - peak);
        t * t * (3.0 - 2.0 * t)
    }
}

/// The climatological dust optical depth of the season at the datum: clear around aphelion, dustier near perihelion.
pub(crate) fn seasonal_dust(ls: f64) -> f64 {
    let sig = |x: f64| 1.0 / (1.0 + (-x).exp());
    0.28 + 0.5 * sig((ls - 170.0) / 12.0) * (1.0 - sig((ls - 340.0) / 8.0))
}

/// How much of the dust column of the datum there is above a place at altitude `alt_m`: dust is mixed up to a few scale
/// heights, so the column above a summit is a fraction of it and the column over a deep basin is a multiple. A storm
/// lofts the dust higher (`tau_datum` is its optical depth at the datum), and then the summits see more of it.
pub(crate) fn dust_altitude_factor(alt_m: f64, tau_datum: f64) -> f64 {
    let top = SCALE_HEIGHT_M + 7_000.0 * tau_datum.clamp(0.0, 4.0);
    (-alt_m / top).exp().clamp(0.02, 2.5)
}

/// A planet-encircling dust storm that history does not have, above the randomness level 1 (`Chaos::boost`): in a Mars year
/// one comes with a chance of a quarter at level 2, three quarters in the extreme mode (`Chaos::extreme`), in the dusty
/// season, as dense as the real ones (optical depth 2 to 6) and in the extreme mode up to 12.
fn random_global_storm(my: i32, ls: f64, site: &Site, ch: &Chaos) -> f64 {
    let (boost, x) = (ch.boost() as f64, ch.extreme() as f64);
    if boost <= 1.0 {
        return 0.0;
    }
    let key = my as i64 * 16 + 15;
    let fs = ch.feature_seed(key, 911);
    let h = |n: u32| hash2f(key, n as i64, fs) as f64;
    if h(1) >= 0.25 * (boost - 1.0) + 0.5 * x {
        return 0.0;
    }
    let start = 170.0 + 110.0 * h(2);
    let (peak, end) = (start + 12.0 + 20.0 * h(3), start + 50.0 + 60.0 * h(4));
    let tau = 2.0 + 4.0 * h(5) + 6.0 * x * h(6);
    tau * bump(ls, start, peak, end) * (0.85 + 0.3 * ch.noise(site.lon / 40.0, site.lat / 40.0, 912) as f64)
}

/// Visible dust optical depth at a place and time.
pub fn dust_tau(site: &Site, ls: f64, my: i32, unix: f64, ch: &Chaos) -> f32 {
    let year = hash2f(my as i64, 11, ch.feature_seed(my as i64, 77)) as f64;
    let boost = ch.boost() as f64;
    // clear aphelion season, dustier perihelion season
    let seasonal = seasonal_dust(ls);
    let mut tau = seasonal * (0.75 + 0.7 * year);
    // documented planet-encircling storms are real history and stay at every randomness level
    for s in GLOBAL_STORMS.iter().filter(|s| s.my == my) {
        tau += s.tau * bump(ls, s.ls_start, s.ls_peak, s.ls_end) * (0.85 + 0.3 * ch.noise(site.lon / 40.0, site.lat / 40.0, 5) as f64);
    }
    // regional storms: three or more every year (more when the randomness level exceeds 1)
    const STORM_SEASONS: [f64; 7] = [135.0, 215.0, 300.0, 40.0, 175.0, 255.0, 340.0];
    let slots = 3 + ((boost - 1.0) * 4.0).round() as i64;
    for k in 0..slots {
        let key = my as i64 * 16 + k;
        let fs = ch.feature_seed(key, 901);
        let h = |n: u32| hash2f(key, n as i64, fs) as f64;
        let start = STORM_SEASONS[k as usize] + 25.0 * h(1);
        let len = 12.0 + 30.0 * h(2);
        let clon = -180.0 + 360.0 * h(3);
        let clat = -50.0 + 90.0 * h(4);
        let amp = (0.7 + 2.2 * h(5)) * (1.0 + 0.5 * (boost - 1.0));
        let dlat = site.lat - clat;
        let dlon = wrap180(site.lon - clon) * site.lat.to_radians().cos().max(0.2);
        let r = (dlat * dlat + dlon * dlon).sqrt();
        let env = (-(r / (28.0 + 22.0 * h(6))).powi(2)).exp();
        tau += amp * env * bump(ls, start, start + len * 0.4, start + len);
    }
    tau += random_global_storm(my, ls, site, ch);
    // local variability over hours and sub-regional scales
    tau *= 1.0 + boost * (0.08 * ch.tnoise(31, unix, 7200.0) as f64 + 0.1 * (ch.noise(site.lon * 1.3, site.lat * 1.3, 9) as f64 - 0.5));
    // the extreme mode: walls of dust that come and go within the hour
    let x = ch.extreme() as f64;
    if x > 0.0 {
        tau *= 1.0 + x * 4.0 * (ch.tnoise(36, unix, 2400.0) as f64).max(0.0).powi(2);
    }
    // the column above the site: less on a summit, more in a basin
    tau *= dust_altitude_factor(site.alt_m, tau);
    tau.clamp(0.02, 12.0) as f32
}

// ---------------------------------------------------------------------------------------------
// clouds

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CloudKind {
    #[default]
    Clear,
    /// Morning ice fog and ground haze in low terrain.
    Fog,
    /// Aphelion cloud belt: thin water-ice cirrus around the tropics in the cold season.
    Cirrus,
    /// Afternoon water-ice clouds on the flanks of the big volcanoes.
    Orographic,
    /// Water and CO2 ice hood over the winter pole.
    PolarHood,
    /// Thin CO2-ice clouds high in the mesosphere, lit by the Sun long after sunset.
    Noctilucent,
}

impl CloudKind {
    pub fn label(self) -> &'static str {
        match self {
            CloudKind::Clear => "CLEAR",
            CloudKind::Fog => "ICE FOG",
            CloudKind::Cirrus => "CIRRUS",
            CloudKind::Orographic => "OROGRAPHIC",
            CloudKind::PolarHood => "POLAR HOOD",
            CloudKind::Noctilucent => "NOCTILUCENT",
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Clouds {
    /// Fraction of the sky covered, 0..1.
    pub cover: f32,
    /// Visible optical depth of the cloudy part.
    pub tau: f32,
    /// Height of the cloud base above the site, metres.
    pub base_m: f32,
    pub kind: CloudKind,
    /// Wind at cloud level: speed (m/s) and the direction it blows from (degrees).
    pub wind_ms: f32,
    pub wind_dir_deg: f32,
}

impl Clouds {
    /// Grey optical depth with the same area-averaged transmission as the patchy layer.
    pub fn effective_tau(&self) -> f32 {
        -(1.0 - self.cover + self.cover * (-self.tau).exp()).max(1e-4).ln()
    }
}

pub(crate) fn sstep(e0: f64, e1: f64, x: f64) -> f64 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Smooth 0..1 window on a cyclic axis: 1 from `a` to `b` (going forward), easing out over `ramp` on both sides.
fn cyc_window(x: f64, a: f64, b: f64, ramp: f64, period: f64) -> f64 {
    let d = (x - a + ramp).rem_euclid(period);
    let total = (b - a).rem_euclid(period) + 2.0 * ramp;
    if d >= total {
        return 0.0;
    }
    let t = (d / ramp).min((total - d) / ramp).min(1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Volcanoes that grow afternoon clouds: (east longitude, latitude, influence radius in km).
const VOLCANOES: [(f64, f64, f64); 6] = [
    (-133.8, 18.65, 420.0), // Olympus Mons
    (-104.5, 11.8, 420.0),  // Ascraeus Mons
    (-113.4, 0.8, 420.0),   // Pavonis Mons
    (-120.1, -8.35, 420.0), // Arsia Mons
    (146.9, 24.8, 330.0),   // Elysium Mons
    (-110.2, 40.5, 520.0),  // Alba Mons
];

struct CloudLayer {
    cover: f64,
    tau: f64,
    base: f64,
    kind: CloudKind,
}

/// Clouds over a site: the aphelion cloud belt (Ls 30-155, tropics), afternoon orographic clouds on the Tharsis and
/// Elysium volcanoes, the winter polar hood, morning ice fog in low terrain and twilight CO2 clouds near Ls 0.
pub fn cloud_state(site: &Site, sky: &SkyState, dust_tau: f32, ch: &Chaos) -> Clouds {
    let (ls, lat, alt) = (sky.ls_deg, site.lat, site.alt_m);
    let boost = ch.boost() as f64;
    // weather patchiness: slow changes in time and patches of a few to a few tens of degrees
    let patch = |tag: u32, period: f64, scale: f64| -> f64 {
        let n = 0.55 * ch.tnoise(tag, sky.unix, period) as f64 + 0.45 * (ch.noise(site.lon / scale, site.lat / scale, tag + 1) as f64 * 2.0 - 1.0);
        (0.5 + 0.9 * boost * n).clamp(0.0, 1.0)
    };
    let mut layers: Vec<CloudLayer> = Vec::with_capacity(5);

    let band = (-((lat - 8.0) / 16.0).powi(2)).exp();
    let acb = cyc_window(ls, 55.0, 125.0, 30.0, 360.0) * band;
    if acb > 0.01 {
        let local = patch(41, 7200.0, 10.0);
        layers.push(CloudLayer { cover: (acb * (0.1 + 1.1 * local)).min(0.95), tau: 0.04 + 0.4 * local, base: (20_000.0 - alt).clamp(8_000.0, 30_000.0), kind: CloudKind::Cirrus });
    }

    let oro_day = cyc_window(sky.ltst_h, 11.0, 17.0, 3.0, 24.0);
    if oro_day > 0.0 {
        let season = 0.12 + 0.88 * cyc_window(ls, 60.0, 140.0, 40.0, 360.0);
        let near = VOLCANOES.iter().map(|&(lo, la, rad)| (-(dist_bearing(site.lon, site.lat, lo, la).0 / 1000.0 / rad).powi(2)).exp()).fold(0.0, f64::max);
        let c = near * season * oro_day;
        if c > 0.01 {
            let local = patch(51, 3600.0, 6.0);
            layers.push(CloudLayer { cover: 0.95 * c * (0.35 + 0.65 * local), tau: 0.12 + 0.7 * local, base: 6_000.0 + 3_000.0 * local, kind: CloudKind::Orographic });
        }
    }

    let winter = if lat >= 0.0 { cyc_window(ls, 200.0, 330.0, 40.0, 360.0) } else { cyc_window(ls + 180.0, 200.0, 330.0, 40.0, 360.0) };
    let polar = winter * sstep(48.0, 66.0, lat.abs());
    if polar > 0.01 {
        let local = patch(61, 14_400.0, 14.0);
        layers.push(CloudLayer { cover: (polar * (0.35 + 0.85 * local)).min(0.97), tau: 0.25 + local * polar, base: 4_000.0 + 5_000.0 * local, kind: CloudKind::PolarHood });
    }

    let fog = (1.0 - sstep(-2800.0, 400.0, alt)) * cyc_window(sky.ltst_h, 2.5, 6.0, 2.0, 24.0) * (0.25 + 0.75 * cyc_window(ls, 25.0, 170.0, 40.0, 360.0));
    if fog > 0.01 {
        let local = patch(71, 5400.0, 4.0);
        layers.push(CloudLayer { cover: (fog * (0.1 + 0.9 * local)).min(0.8), tau: 0.03 + 0.25 * local, base: 80.0 + 500.0 * local, kind: CloudKind::Fog });
    }

    let depression = (-sky.sun_el).to_degrees();
    let twilight = if (1.0..16.0).contains(&depression) { bump(depression, 1.0, 8.0, 16.0) } else { 0.0 };
    let noctilucent = twilight * cyc_window(ls, 345.0, 35.0, 25.0, 360.0) * (-(lat / 28.0).powi(2)).exp();
    if noctilucent > 0.02 {
        let local = patch(81, 3600.0, 8.0);
        layers.push(CloudLayer { cover: (noctilucent * (0.8 * local)).min(0.6), tau: 0.02 + 0.05 * local, base: 65_000.0 + 15_000.0 * local, kind: CloudKind::Noctilucent });
    }

    // the extreme mode: clouds of any kind at any height, anywhere and in any season, that come and go within the hour
    let x = ch.extreme() as f64;
    if x > 0.0 && ch.tnoise(102, sky.unix, 5400.0) > -0.3 {
        let local = patch(101, 1500.0, 3.0);
        let kind = patch(103, 7200.0, 9.0);
        let (kind, base) = if kind < 0.33 {
            (CloudKind::Fog, 150.0 + 900.0 * local)
        } else if kind < 0.66 {
            (CloudKind::Orographic, 3_000.0 + 6_000.0 * local)
        } else {
            (CloudKind::Cirrus, 12_000.0 + 20_000.0 * local)
        };
        layers.push(CloudLayer { cover: (x * (0.15 + 0.8 * local)).min(0.97), tau: 0.05 + 1.5 * local, base, kind });
    }

    // a dusty, warm atmosphere holds little ice
    let dust_factor = (-0.3 * (dust_tau as f64 - 1.2).max(0.0)).exp();
    let (mut clear, mut weight, mut tau_sum) = (1.0, 0.0, 0.0);
    let mut dominant: Option<&CloudLayer> = None;
    let mut dom_cover = 0.0;
    for l in &layers {
        let c = l.cover * dust_factor;
        clear *= 1.0 - c;
        weight += c;
        tau_sum += c * l.tau;
        if c > dom_cover {
            dom_cover = c;
            dominant = Some(l);
        }
    }
    let cover = 1.0 - clear;
    let Some(d) = dominant else { return Clouds::default() };
    if cover < 0.02 {
        return Clouds::default();
    }
    let jet = sstep(25.0, 60.0, lat.abs());
    let w = patch(91, 21_600.0, 25.0);
    Clouds {
        cover: cover as f32,
        tau: (tau_sum / weight.max(1e-9)) as f32,
        base_m: d.base as f32,
        kind: d.kind,
        wind_ms: (7.0 + 24.0 * jet + 12.0 * w) as f32,
        wind_dir_deg: wrap360(90.0 + 180.0 * jet + 40.0 * (w - 0.5)) as f32,
    }
}

// ---------------------------------------------------------------------------------------------
// pressure, wind

pub(crate) fn pressure_season(ls: f64) -> f64 {
    1.0 + 0.105 * ((ls - 250.0) * DEG).cos() + 0.07 * (2.0 * (ls - 55.0) * DEG).cos()
}

pub fn pressure_pa(site: &Site, ls: f64, ltst_h: f64, tau: f32, unix: f64, ch: &Chaos) -> f32 {
    let base = P_DATUM * pressure_season(ls) * (-site.alt_m / SCALE_HEIGHT_M).exp();
    let amp = 1.0 + 0.4 * (tau as f64).min(4.0);
    let tide = -0.03 * amp * ((ltst_h - 14.0) * TAU / 24.0).cos() + 0.012 * amp * (2.0 * (ltst_h - 8.0) * TAU / 24.0).cos();
    let weather = ch.boost() as f64 * (0.004 * ch.tnoise(5, unix, 5400.0) as f64 + 0.0015 * ch.tnoise(6, unix, 600.0) as f64);
    // the extreme mode: the pressure jumps by some per cent within minutes
    let x = ch.extreme() as f64;
    let wild = if x > 0.0 { x * (0.035 * ch.tnoise(7, unix, 2400.0) as f64 + 0.015 * ch.tnoise(8, unix, 180.0) as f64) } else { 0.0 };
    (base * (1.0 + tide + weather + wild)) as f32
}

/// Dust devil passing the site at `unix`: (pressure drop Pa, extra wind m/s, active).
fn dust_devil(site: &Site, unix: f64, sun_el: f64, tau: f32, ch: &Chaos) -> (f32, f32, bool) {
    let slot = (unix / 240.0).floor();
    let seed = (site.lon * 7.0 + site.lat * 13.0) as i64;
    let heat = (sun_el.sin().max(0.0)).powf(0.7) * (1.0 - (tau / 5.0).min(0.9) as f64);
    // the extreme mode: five times as many, twice as strong
    let x = ch.extreme() as f64;
    let p = (0.18 * heat * ch.boost() as f64 * (1.0 + 4.0 * x)).min(0.9);
    let key = slot as i64 + seed;
    let fs = ch.feature_seed(key, 4242);
    let h = |n: i64| hash2f(key, n, fs) as f64;
    if h(1) >= p {
        return (0.0, 0.0, false);
    }
    let dur = 8.0 + 40.0 * h(2);
    let start = slot * 240.0 + (240.0 - dur) * h(3);
    let x = (unix - start) / dur;
    if !(0.0..=1.0).contains(&x) {
        return (0.0, 0.0, false);
    }
    let shape = (x * std::f64::consts::PI).sin().powi(2);
    let strong = 1.0 + ch.extreme();
    ((1.0 + 3.0 * h(4)) as f32 * shape as f32 * strong, (4.0 + 12.0 * h(5)) as f32 * shape as f32 * strong, true)
}

/// Wind speed (m/s) and the direction it blows from (degrees).
pub fn wind(site: &Site, sky: &SkyState, tau: f32, dd_extra: f32, ch: &Chaos) -> (f32, f32) {
    let diurnal = 0.55 + 0.9 * ((sky.ltst_h - 9.0) * TAU / 24.0).sin().max(0.0) as f32;
    let altitude = 1.0 + (site.alt_m.max(0.0) / 12_000.0) as f32;
    let storm = 1.0 + 0.55 * tau.min(6.0);
    let mean = 3.6 * diurnal * altitude * storm;
    let b = ch.boost();
    let gust = 1.0 + b * (0.35 * ch.tnoise(21, sky.unix, 40.0) + 0.2 * ch.tnoise(22, sky.unix, 6.0));
    // the extreme mode: squalls of two to three times the wind that come out of nowhere, and the wind turning round
    let x = ch.extreme();
    let (squall, veer) = if x > 0.0 { (x * (2.0 * ch.tnoise(25, sky.unix, 1800.0).max(0.0) + ch.tnoise(26, sky.unix, 20.0).abs()), x as f64 * 120.0 * ch.tnoise(27, sky.unix, 600.0) as f64) } else { (0.0, 0.0) };
    let speed = (mean * (gust.max(0.15) + squall) + dd_extra).max(0.0);
    let dir = wrap360(
        200.0 + 70.0 * ((sky.ltst_h - 15.0) * TAU / 24.0).cos() + 25.0 * b as f64 * ch.tnoise(23, sky.unix, 900.0) as f64
            + 35.0 * (ch.noise(site.lon / 15.0, site.lat / 15.0, 24) as f64 - 0.5)
            + veer,
    );
    (speed, dir as f32)
}

// ---------------------------------------------------------------------------------------------
// thermal model

#[derive(Clone, Copy, Debug)]
pub struct ThermalParams {
    pub lat_deg: f64,
    pub decl: f64,
    pub r_au: f64,
    pub tau: f64,
    pub albedo: f64,
    pub ti: f64,
    pub pressure: f64,
    /// Hour angle of the Sun now (radians, 0 at local noon).
    pub hour_now: f64,
    /// Share of the ground that a slab of dry ice covers (0..1). From one half up the surface is held at the frost point
    /// all day, and what the Sun gives it beyond that turns the ice to gas; the air over it is chilled.
    pub ice: f64,
}

#[derive(Clone, Copy, Debug)]
pub struct Thermal {
    pub t_now: f32,
    pub t_lag: f32,
    pub t_mean: f32,
    pub t_min: f32,
    pub t_max: f32,
    pub frost: bool,
    /// Heat that turns ice to gas (positive) or gas to frost (negative) at the surface now, W/m^2.
    pub latent: f32,
}

pub fn frost_point_k(p_pa: f64) -> f64 {
    3182.48 / (23.3494 - (p_pa / 100.0).max(1e-3).ln())
}

fn flux_down(p: &ThermalParams, mu: f64) -> f64 {
    let s = SOLAR_CONST / (p.r_au * p.r_au);
    let mu_c = mu.max(0.04);
    let direct = if mu > 0.0 { s * mu * (-p.tau * 0.40 / mu_c).exp() } else { 0.0 };
    // twilight and scattered light after sunset
    let tw = if mu <= 0.0 { 12.0 * (mu * 25.0).exp() * (-p.tau * 0.1).exp() } else { 0.0 };
    direct + tw
}

/// Integrates the soil heat equation for several sols and returns the surface temperatures.
pub fn thermal_solve(p: &ThermalParams) -> Thermal {
    thermal_run(p).0
}

/// The surface temperature (K) over the last sol of the integration of `thermal_solve`, at `n` hour angles of the Sun evenly
/// spread from -180 degrees (midnight) to just before +180: element k is at the hour angle -pi + 2 pi k / n (0 is noon). One
/// solve gives the whole day, where a picture from orbit sees every local time at once.
pub fn thermal_day(p: &ThermalParams, n: usize) -> Vec<f32> {
    const SOL: f64 = 88_775.244;
    let (_, hist, dt) = thermal_run(p);
    let len = hist.len();
    (0..n)
        .map(|k| {
            let h = -std::f64::consts::PI + TAU * k as f64 / n as f64;
            // how far back from the end of the integration (at `hour_now`) that hour angle was last
            let back = (p.hour_now - h).rem_euclid(TAU) / TAU * SOL / dt;
            hist[len - 1 - (back.round() as usize).min(len - 1)]
        })
        .collect()
}

/// `thermal_solve`, with the temperatures of its last sol (one per step) and its step (s).
fn thermal_run(p: &ThermalParams) -> (Thermal, Vec<f32>, f64) {
    const SOL: f64 = 88_775.244;
    const RHO_C: f64 = 1.2e6;
    const N: usize = 14;
    let ti = p.ti.max(15.0);
    let k = ti * ti / RHO_C;
    let delta = ti * (SOL / std::f64::consts::PI).sqrt() / RHO_C;
    let mut dz = [0.0; N];
    for (i, d) in dz.iter_mut().enumerate() {
        *d = delta * 0.08 * 1.45f64.powi(i as i32);
    }
    let cap: Vec<f64> = dz.iter().map(|d| RHO_C * d).collect();
    let cond: Vec<f64> = (0..N - 1).map(|i| k / (0.5 * (dz[i] + dz[i + 1]))).collect();
    let (sin_p, cos_p) = (p.lat_deg * DEG).sin_cos();
    let (sin_d, cos_d) = p.decl.sin_cos();
    // daily mean insolation fixes the atmosphere temperature
    let x = (-(sin_p / cos_p.max(1e-3)) * (sin_d / cos_d.max(1e-3))).clamp(-1.0, 1.0);
    let h0 = x.acos();
    let q_mean = SOLAR_CONST / (p.r_au * p.r_au) / std::f64::consts::PI * (h0 * sin_p * sin_d + cos_p * cos_d * h0.sin());
    let t_atm = ((q_mean.max(0.0) * (1.0 - p.albedo) / SIGMA).powf(0.25) * 0.93).clamp(150.0, 235.0);
    let eps_a = 0.13 + 0.1 * p.tau.min(3.0);
    let t_frost = frost_point_k(p.pressure);
    // over a slab of dry ice the air is chilled to a few kelvin above the frost point, and the ice emits a little less
    let cover = p.ice.clamp(0.0, 1.0);
    let pinned = cover >= 0.5;
    let t_atm = t_atm + (t_frost + 6.0 - t_atm) * cover;
    let eps_s = 0.95 + (crate::polar::FROST_EMISSIVITY - 0.95) * cover;
    let l_down = eps_a * SIGMA * t_atm.powi(4);
    let h_c = 0.9 * (p.pressure / 610.0).clamp(0.1, 3.0).powf(0.6);
    let mut t = [t_atm.max(t_frost); N];
    let tau_rad = cap[0] / (4.0 * 0.95 * SIGMA * 250.0f64.powi(3));
    let dt = (0.45 * tau_rad).clamp(3.0, 60.0);
    let sols = 3.0;
    let steps = (sols * SOL / dt) as usize;
    let last_sol_start = steps - (SOL / dt) as usize;
    let lag_steps = (2700.0 / dt) as usize;
    let mut sum = 0.0;
    let mut cnt = 0usize;
    let (mut tmin, mut tmax) = (f64::MAX, f64::MIN);
    let mut frost_steps = 0usize;
    let mut hist: Vec<f32> = Vec::with_capacity(steps - last_sol_start);
    let mut latent_hist: Vec<f32> = Vec::with_capacity(steps - last_sol_start);
    let mut flux = [0.0; N];
    for s in 0..steps {
        let tau_s = (s as f64 - steps as f64) * dt; // time relative to now (negative)
        let hour = p.hour_now + tau_s / SOL * TAU;
        let mu = sin_p * sin_d + cos_p * cos_d * hour.cos();
        let absorbed = (1.0 - p.albedo) * flux_down(p, mu);
        let ts = t[0];
        let net = absorbed + l_down - eps_s * SIGMA * ts.powi(4) - h_c * (ts - t_atm);
        for (i, f) in flux.iter_mut().enumerate().take(N - 1) {
            *f = cond[i] * (t[i + 1] - t[i]);
        }
        t[0] += dt * (net + flux[0]) / cap[0];
        for i in 1..N - 1 {
            t[i] += dt * (flux[i] - flux[i - 1]) / cap[i];
        }
        t[N - 1] = t[N - 2];
        let mut frosted = false;
        let mut latent = 0.0;
        // the gas freezes out where the ground would go colder than the frost point, and a slab holds the ground there
        // as long as it lasts: the heat the surface gains beyond it turns the ice to gas
        if pinned || t[0] < t_frost {
            latent = (t[0] - t_frost) * cap[0] / dt;
            t[0] = t_frost;
            frosted = true;
        }
        if s >= last_sol_start {
            hist.push(t[0] as f32);
            latent_hist.push(latent as f32);
            sum += t[0];
            cnt += 1;
            tmin = tmin.min(t[0]);
            tmax = tmax.max(t[0]);
            if frosted {
                frost_steps += 1;
            }
        }
    }
    let now = *hist.last().unwrap_or(&150.0);
    let lag = hist[hist.len().saturating_sub(1 + lag_steps)];
    // the heat of the last ten minutes, so that a step of the solver does not show
    let window = ((600.0 / dt) as usize).clamp(1, latent_hist.len().max(1));
    let latent = latent_hist.iter().rev().take(window).sum::<f32>() / window as f32;
    let out = Thermal {
        t_now: now,
        t_lag: lag,
        t_mean: (sum / cnt.max(1) as f64) as f32,
        t_min: tmin as f32,
        t_max: tmax as f32,
        frost: frost_steps as f64 > 0.5 * cnt as f64,
        latent,
    };
    (out, hist, dt)
}

// ---------------------------------------------------------------------------------------------
// radiation, light, composition

pub fn solar_activity(unix: f64) -> f64 {
    let year = 1970.0 + unix / (365.2425 * 86_400.0);
    0.5 * (1.0 + (TAU * (year - 2024.9) / 11.0).cos())
}

/// The dose-equivalent rate of the galactic cosmic rays at the surface of the datum (uSv/h, about 0.64 mSv a day as
/// Curiosity's RAD measures it): the unit of the intensity of solar particles (`Storm::mag`).
pub const GCR_USV_H: f64 = 26.5;
/// A solar particle event at least this strong (multiples of `GCR_USV_H` at the surface) blinds the star trackers of the
/// relay orbiters for the first hour, as the X12 flare of 20 May 2024 blinded Mars Odyssey's star camera: they cannot point
/// their antennas at the rover or at Earth, and the rover has only its direct link.
pub const BLIND_MAG: f64 = 12.0;
const BLIND_S: f64 = 3600.0;

/// A solar particle event of the history of Mars: its onset (UTC, seconds since 1970) and its shape at the surface of the
/// datum: a rise, a plateau and an exponential decline, at most `peak` times the cosmic rays (`GCR_USV_H`). A shock that
/// follows it sweeps the cosmic rays away for some days (a Forbush decrease, `forbush` of them at first).
pub struct HistoricSep {
    pub name: &'static str,
    pub onset: f64,
    rise_s: f64,
    plateau_s: f64,
    decay_s: f64,
    pub peak: f64,
    forbush: Option<(f64, f64)>,
}

const H: f64 = 3600.0;

/// The strongest solar particle events known at Mars. 2017 and 2024 are those Curiosity's RAD measured on the surface, and
/// their shapes follow its measurements: in September 2017 the dose rate rose from 19:50 on the 10th for some eight hours,
/// stayed at 2 to 3 times that of the cosmic rays for some ten and declined until the shock of the 13th, 544 uGy of solar
/// particles in all (Zeitlin et al. 2018); on 20 May 2024 the dose rate rose by 4900 % to 352 uGy/h, the most since the
/// landing, and the event left 8.1 mGy (Posner et al. 2025, NASA). The peaks here are dose equivalents (the cosmic rays'
/// 0.64 mSv a day for 0.21 mGy): the protons of an event weigh some 0.6 times as much per gray as the heavy ions of the
/// cosmic rays, so the 49 times of the X12 flare in grays is 30 times in sieverts, and September 2017 is 1.2. 2003 is the
/// Halloween storm that ended Mars Odyssey's MARIE on 28 October, which no instrument measured on the surface: its levels
/// there are an estimate.
pub const HISTORIC_SEPS: [HistoricSep; 5] = [
    HistoricSep { name: "HALLOWEEN STORMS OF 2003", onset: 1_067_191_200.0, rise_s: 2.0 * H, plateau_s: 4.0 * H, decay_s: 12.0 * H, peak: 2.0, forbush: None },
    HistoricSep { name: "HALLOWEEN STORMS OF 2003 (MARIE LOST)", onset: 1_067_342_400.0, rise_s: 1.0 * H, plateau_s: 8.0 * H, decay_s: 18.0 * H, peak: 14.0, forbush: Some((1_067_500_800.0, 0.25)) },
    HistoricSep { name: "HALLOWEEN STORMS OF 2003", onset: 1_067_461_200.0, rise_s: 1.0 * H, plateau_s: 4.0 * H, decay_s: 15.0 * H, peak: 5.0, forbush: None },
    HistoricSep { name: "SOLAR STORM OF SEPTEMBER 2017", onset: 1_505_073_000.0, rise_s: 8.0 * H, plateau_s: 11.0 * H, decay_s: 12.0 * H, peak: 1.2, forbush: Some((1_505_271_000.0, 0.15)) },
    HistoricSep { name: "X12 FLARE OF 20 MAY 2024", onset: 1_716_183_900.0, rise_s: 1.5 * H, plateau_s: 3.0 * H, decay_s: 15.0 * H, peak: 30.0, forbush: None },
];

impl HistoricSep {
    /// Its intensity at a time (multiples of the cosmic rays at the surface of the datum).
    pub fn mag_at(&self, unix: f64) -> f64 {
        let age = unix - self.onset;
        if age < 0.0 {
            0.0
        } else if age < self.rise_s {
            self.peak * age / self.rise_s
        } else if age < self.rise_s + self.plateau_s {
            self.peak
        } else {
            let m = self.peak * (-(age - self.rise_s - self.plateau_s) / self.decay_s).exp();
            if m < 0.01 {
                0.0
            } else {
                m
            }
        }
    }

    /// What is left of the cosmic rays after its shock: 1 - the depth, recovering over four days.
    fn forbush_at(&self, unix: f64) -> f64 {
        match self.forbush {
            Some((at, depth)) if unix >= at => 1.0 - depth * (-(unix - at) / (4.0 * 86_400.0)).exp(),
            _ => 1.0,
        }
    }
}

/// The solar particles at a time: how strong (multiples of the cosmic rays at the surface of the datum), whether they blind
/// the relay orbiters, which event of the history it is, and what is left of the cosmic rays after a shock.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Storm {
    pub mag: f64,
    pub blind: bool,
    pub name: Option<&'static str>,
    pub gcr: f64,
    /// An event is on (the rover reports it), however weak it has become.
    pub active: bool,
}

impl Storm {
    pub const QUIET: Storm = Storm { mag: 0.0, blind: false, name: None, gcr: 1.0, active: false };
}

/// The solar particle events at a time: those of the history at every level of randomness, and random ones as often as the
/// activity of the Sun and the randomness of the game make them (`Chaos::sep_rate`).
pub fn solar_storm(unix: f64, ch: &Chaos) -> Storm {
    random_storms(historic_storm(unix), unix, ch, solar_activity(unix))
}

/// The solar particle events of the history at a time, which every game has whatever its randomness: what is known of a
/// moment before the seed of its game is.
pub fn historic_storm(unix: f64) -> Storm {
    let mut st = Storm::QUIET;
    let mut strongest = 0.0;
    for e in &HISTORIC_SEPS {
        let m = e.mag_at(unix);
        if m > 0.0 {
            st.mag += m;
            st.active = true;
            if m > strongest {
                (strongest, st.name) = (m, Some(e.name));
            }
            st.blind |= e.peak >= BLIND_MAG && unix - e.onset < BLIND_S;
        }
        st.gcr *= e.forbush_at(unix);
    }
    st
}

fn random_storms(mut st: Storm, unix: f64, ch: &Chaos, act: f64) -> Storm {
    let day = (unix / 86_400.0).floor() as i64;
    for back in 0..3 {
        let d = day - back;
        let p = (0.006 + 0.02 * act) * ch.sep_rate();
        let fs = ch.feature_seed(d, 3131);
        if hash2f(d, 5, fs) as f64 > p {
            continue;
        }
        let start = d as f64 * 86_400.0 + hash2f(d, 6, fs) as f64 * 86_400.0;
        let dur = 10.0 * 3600.0 + 30.0 * 3600.0 * hash2f(d, 7, fs) as f64;
        let age = unix - start;
        if (0.0..dur).contains(&age) {
            let mag = ch.sep_peak(hash2f(d, 8, fs) as f64);
            st.mag += mag * (-age / (dur * 0.35)).exp();
            st.active = true;
            st.blind |= mag >= BLIND_MAG && age < BLIND_S;
        }
    }
    st
}

/// Galactic cosmic ray dose-equivalent rate (uSv/h) with solar-particle events; returns (rate, sep_active).
pub fn radiation_usv_h(site: &Site, pressure_pa: f64, unix: f64, ch: &Chaos) -> (f32, bool) {
    let (gcr, sep, active) = radiation_parts(site, pressure_pa, unix, ch);
    ((gcr + sep) as f32, active)
}

/// The dose-equivalent rate (uSv/h) of the cosmic rays and that of the solar particles over them at a place, and whether a
/// solar particle event is on.
pub fn radiation_parts(site: &Site, pressure_pa: f64, unix: f64, ch: &Chaos) -> (f64, f64, bool) {
    let act = solar_activity(unix);
    let boost = ch.boost() as f64;
    let gcr_min_max = 1.0 + 0.2 * (1.0 - act);
    let column = pressure_pa / MARS_G_SURFACE / 10.0; // g/cm^2
    let shield = (1.0 + 0.3 * (1.0 - column / 16.4)).clamp(0.85, 1.4);
    let storm = solar_storm(unix, ch);
    let mut dose = GCR_USV_H * gcr_min_max * shield * storm.gcr;
    // slow random modulation (Forbush decreases, local weather)
    dose *= 1.0 + boost * (0.03 * ch.tnoise(61, unix, 43_200.0) as f64 + 0.01 * ch.tnoise(62, unix, 900.0) as f64);
    // the extreme mode: the cosmic rays swing by a quarter within hours (shocks and the heliosphere in turmoil)
    dose *= 1.0 + 0.25 * ch.extreme() as f64 * ch.tnoise(63, unix, 5400.0) as f64;
    let sep = GCR_USV_H * storm.mag * (1.0 + 0.1 * site.alt_m.max(0.0) / 5000.0);
    (dose, sep, storm.active)
}

const MARS_G_SURFACE: f64 = MARS_G;

/// Surface illuminance (lux) from the Sun (and its twilight), moons and starlight.
pub fn illuminance(sky: &SkyState, tau: f32) -> f64 {
    let s = SOLAR_CONST / (sky.sun_au * sky.sun_au);
    let mu = sky.sun_el.sin();
    let tau = tau as f64;
    let day = if mu > 0.0 {
        let mu_c = mu.max(0.04);
        s * mu * (-tau * 0.40 / mu_c).exp() * 93.0 + s * mu * 0.1 * (1.0 - (-tau).exp()) * 93.0
    } else {
        0.0
    };
    // light scattered by the dusty upper air: it fades in smoothly across the horizon instead of switching on at sunset.
    // Below the horizon the sunlit dust is the layer above the planet's shadow at the observer's zenith, whose height
    // is R (1/cos d - 1); dust thins out with a scale height of 15 km (more in a dust storm), so the glow lasts about
    // two hours and is gone before the sky is dark enough for the stars.
    let fade = if mu > 0.0 {
        (-sky.sun_el.to_degrees() / 4.0).exp()
    } else {
        let shadow_km = crate::astro::MARS_A / 1000.0 * (1.0 / (-sky.sun_el).cos().max(0.05) - 1.0);
        (-shadow_km / (15.0 + 4.0 * tau.min(3.0))).exp()
    };
    let twilight = 520.0 * fade / (sky.sun_au / 1.52).powi(2) * (-tau * 0.12).exp();
    day + twilight + sky.moon_lux + 0.0003
}

pub fn light_value(lux: f64) -> f32 {
    (lux.max(1e-6) / 2.5).log2() as f32
}

/// UV irradiance 200-400 nm and 200-315 nm (W/m^2): the beam of the Sun and the glow of the sky around it. The glow is
/// the same function on both sides of the horizon (it fades with how deep the Sun is below it and is all there is in the
/// twilight), so the sensor does not jump at sunrise and sunset.
pub fn uv_irradiance(sky: &SkyState, tau: f32) -> (f32, f32) {
    let glow = 0.6 * (-(-sky.sun_el).max(0.0).to_degrees() / 2.2).exp();
    let mu = sky.sun_el.sin().max(0.0);
    let mu_c = mu.max(0.04);
    let beam = |toa: f64, k: f64| toa / (sky.sun_au * sky.sun_au) * mu * (-(0.15 + k * tau as f64) / mu_c).exp();
    ((beam(110.0, 0.35) + glow) as f32, (beam(24.4, 0.45) + glow * 0.1) as f32)
}

pub fn composition(ls: f64, lat: f64, pressure_pa: f64, humidity_ppm: f64) -> Composition {
    // non-condensable gases are enriched when CO2 freezes out at the poles (stronger at high latitude)
    let relative = pressure_season(ls).max(0.5);
    let k = 0.35 + 0.65 * (lat.abs() / 90.0);
    let e = 1.0 + (1.0 / relative - 1.0) * 1.2 * k;
    let _ = pressure_pa;
    let (n2, ar, o2, co) = (2.80 * e, 2.0 * e, 0.174 * e, 0.0747 * e);
    let h2o = humidity_ppm / 1e4;
    let co2 = 100.0 - n2 - ar - o2 - co - h2o;
    Composition {
        co2: co2 as f32,
        n2: n2 as f32,
        ar: ar as f32,
        o2: o2 as f32,
        co: co as f32,
        h2o: h2o as f32,
    }
}

/// Saturation vapour pressure over ice (Pa), Murphy & Koop 2005.
pub fn ice_vapour_pressure(t_k: f64) -> f64 {
    (9.550_426 - 5_723.265 / t_k + 3.530_68 * t_k.ln() - 0.007_283_32 * t_k).exp()
}

/// How much colder (positive) the air a rover breathes is than at the datum, K: the thin air of a summit holds little
/// heat, the dense air of a basin keeps more.
fn lapse_k(alt_m: f64) -> f64 {
    if alt_m >= 0.0 {
        1.2 * alt_m / 1000.0
    } else {
        alt_m / 1000.0
    }
}

/// All sensor values at a site and time (the surface properties come from the map data).
pub fn sample_env(site: &Site, sky: &SkyState, surf: &Surface, ch: &Chaos) -> Env {
    let tau = dust_tau(site, sky.ls_deg, sky.mars_year, sky.unix, ch);
    let clouds = cloud_state(site, sky, tau, ch);
    let cloud_tau = clouds.effective_tau() as f64;
    let p = pressure_pa(site, sky.ls_deg, sky.ltst_h, tau, sky.unix, ch);
    let (dp, dwind, dd) = dust_devil(site, sky.unix, sky.sun_el, tau, ch);
    let hour_now = (sky.ltst_h - 12.0) * TAU / 24.0;
    // the slab of dry ice that the season has put on the ground here, and the brighter ground that it makes
    let slab = polar::ice(site.lat, site.alt_m, surf.albedo as f64, surf.ti as f64, sky.ls_deg);
    let th = thermal_solve(&ThermalParams {
        lat_deg: site.lat,
        decl: declination(sky.ls_deg),
        r_au: sky.sun_au,
        tau: tau as f64 + 0.5 * cloud_tau,
        albedo: surf.albedo as f64 + (polar::FROST_ALBEDO - surf.albedo as f64) * slab.cover,
        ti: surf.ti as f64,
        pressure: p as f64,
        hour_now,
        ice: slab.cover,
    });
    let t_ground = th.t_now as f64;
    let x = ch.extreme() as f64;
    // the extreme mode: the air warms and cools by ten degrees and more within the hour, the ground by some degrees
    let (air_swing, ground_swing) = if x > 0.0 {
        (x * (9.0 * ch.tnoise(131, sky.unix, 1800.0) as f64 + 3.0 * ch.tnoise(132, sky.unix, 120.0) as f64), x * 6.0 * ch.tnoise(133, sky.unix, 2400.0) as f64)
    } else {
        (0.0, 0.0)
    };
    let t_ground = t_ground + ground_swing;
    let air_k = th.t_mean as f64 + 0.62 * (th.t_lag as f64 - th.t_mean as f64) - lapse_k(site.alt_m) + air_swing;
    let air_k = air_k.max(frost_point_k(p as f64) - 2.0);
    // the thaw: gas leaving the sunlit ice blows the air outwards, and now and then bursts through it as a jet of gas and dust
    let latent = th.latent as f64;
    // the extreme mode: the gas leaving the ice blows up to three times as hard
    let thaw = polar::thaw_wind_ms(latent, slab.cover) * (1.0 + 2.0 * x);
    let jet = polar::outburst(site, sky.unix, slab.cover, latent, ch);
    let (jet_wind, jet_dp, jet_tau) = jet.map_or((0.0, 0.0, 0.0), |j| {
        let k = j.shape * j.reach();
        ((6.0 + 24.0 * j.strength) * k, (1.0 + 4.0 * j.strength) * k, (0.3 + 1.5 * j.strength) * k)
    });
    let (w0, wdir0) = wind(site, sky, tau, dwind, ch);
    let extra = thaw + jet_wind;
    let w = w0 + extra as f32;
    let wdir = if extra > 0.5 {
        let k = extra / (extra + w0 as f64);
        wrap360(wdir0 as f64 + wrap180(polar::outflow_dir_deg(site.lat) - wdir0 as f64) * k) as f32
    } else {
        wdir0
    };
    let (dose, sep) = radiation_usv_h(site, p as f64, sky.unix, ch);
    // the gale lifts dust
    let tau_site = tau + (jet_tau + 0.03 * (thaw - 10.0).max(0.0)) as f32;
    let lux = illuminance(sky, tau_site) * (-0.6 * cloud_tau).exp();
    let (uv, uvbc) = uv_irradiance(sky, tau_site);
    let uv_t = (-0.8 * cloud_tau).exp() as f32;
    let (uv, uvbc) = (uv * uv_t, uvbc * uv_t);
    let x_h2o = (60.0 + 220.0 * (0.5 + 0.5 * ((sky.ls_deg - 120.0) * DEG).cos()) * (0.4 + 0.6 * (site.lat.abs() / 90.0).powf(0.5))) * (1.0 / (1.0 + tau as f64 * 0.2));
    // the extreme mode: moist and dry air come and go within hours
    let x_h2o = (x_h2o * (1.0 + 1.2 * x * ch.tnoise(134, sky.unix, 3600.0) as f64)).max(5.0);
    let e_i = ice_vapour_pressure(air_k);
    let rh = (100.0 * x_h2o * 1e-6 * p as f64 / e_i).clamp(0.0, 100.0);
    let pressure = (p - dp + jet_dp as f32).max(1.0);
    Env {
        pressure_pa: pressure,
        air_temp_c: (air_k - 273.15) as f32,
        ground_temp_c: (t_ground - 273.15) as f32,
        wind_ms: w,
        wind_dir_deg: wdir,
        tau: tau_site + if dd { 0.15 } else { 0.0 },
        uv_wm2: uv,
        uv_bc_wm2: uvbc,
        dose_usv_h: dose,
        lux: lux as f32,
        lv: light_value(lux),
        rel_humidity: rh as f32,
        density: (pressure as f64 / (188.9 * air_k)) as f32,
        sound_speed: (1.289f64 * 188.9 * air_k).sqrt() as f32,
        comp: wild_gases(composition(sky.ls_deg, site.lat, p as f64, x_h2o), sky.unix, ch),
        frost: th.frost || slab.cover > 0.2,
        dust_devil: dd,
        sep_event: sep,
        clouds,
        ice_cover: slab.cover as f32,
        ice_m: slab.thick_m as f32,
        sublimation: (latent / polar::LATENT_J_KG * 3600.0) as f32,
        thaw_wind_ms: thaw as f32,
        outburst: jet.map_or(0.0, |j| j.shape as f32),
        outburst_m: jet.map_or(0.0, |j| j.dist_m as f32),
        outburst_strength: jet.map_or(0.0, |j| j.strength as f32),
        outburst_id: jet.map_or(0, |j| j.id),
        water: polar::water_phase(pressure as f64, t_ground),
        boil_k: polar::boiling_k(pressure as f64).unwrap_or(0.0) as f32,
        sky_tint: if x > 0.0 { (x * ch.tnoise(121, sky.unix, 4.0 * 3600.0) as f64) as f32 } else { 0.0 },
    }
}

/// The extreme mode (`Chaos::extreme`): the oxygen, the argon and the nitrogen swing by tens of per cent over hours, and the
/// carbon dioxide makes up the rest; in a normal game the gases are as `composition` makes them.
fn wild_gases(c: Composition, unix: f64, ch: &Chaos) -> Composition {
    let x = ch.extreme();
    if x <= 0.0 {
        return c;
    }
    let swing = |v: f32, tag: u32, amp: f32| v * (1.0 + x * amp * ch.tnoise(tag, unix, 7200.0));
    let (o2, ar, n2) = (swing(c.o2, 111, 0.6), swing(c.ar, 112, 0.4), swing(c.n2, 113, 0.4));
    Composition { co2: c.co2 + (c.o2 - o2) + (c.ar - ar) + (c.n2 - n2), o2, ar, n2, ..c }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sky(ltst: f64, ls: f64, lat: f64) -> SkyState {
        let dec = declination(ls);
        let h = (ltst - 12.0) * TAU / 24.0;
        let sin_el = (lat * DEG).sin() * dec.sin() + (lat * DEG).cos() * dec.cos() * h.cos();
        SkyState {
            unix: 1.6e9 + ltst * 3600.0,
            sun_el: sin_el.asin(),
            sun_az: 0.0,
            ltst_h: ltst,
            ls_deg: ls,
            sun_au: orbit_r_au(ls),
            mars_year: 35,
            moon_lux: 0.0,
        }
    }

    #[test]
    fn orbit_helpers() {
        assert!((orbit_r_au(251.0) - 1.3814).abs() < 0.002);
        assert!((orbit_r_au(71.0) - 1.666).abs() < 0.003);
        assert!((declination(90.0) / DEG - 25.19).abs() < 1e-9);
        assert!(declination(0.0).abs() < 1e-12);
    }

    #[test]
    fn pressure_follows_altitude_and_season() {
        let ch = Chaos::deterministic();
        let gale = Site { lon: 137.4, lat: -4.6, alt_m: -4400.0 };
        let p = pressure_pa(&gale, 150.0, 12.0, 0.5, 1.6e9, &ch);
        assert!((650.0..1000.0).contains(&p), "{}", p);
        let olympus = Site { lon: -134.0, lat: 18.6, alt_m: 21_000.0 };
        let p2 = pressure_pa(&olympus, 150.0, 12.0, 0.5, 1.6e9, &ch);
        assert!(p2 < 120.0 && p2 > 30.0, "{}", p2);
        let hi = pressure_pa(&gale, 250.0, 12.0, 0.5, 1.6e9, &ch);
        let lo = pressure_pa(&gale, 150.0, 12.0, 0.5, 1.6e9, &ch);
        assert!(hi > lo * 1.1);
    }

    #[test]
    fn thermal_day_night_cycle_is_realistic() {
        let mk = |hour: f64, ti: f64, alb: f64| ThermalParams {
            lat_deg: -4.6,
            decl: declination(150.0),
            r_au: orbit_r_au(150.0),
            tau: 0.5,
            albedo: alb,
            ti,
            pressure: 750.0,
            hour_now: hour,
            ice: 0.0,
        };
        let noon = thermal_solve(&mk(0.0, 250.0, 0.25));
        let night = thermal_solve(&mk(std::f64::consts::PI, 250.0, 0.25));
        assert!((250.0..310.0).contains(&noon.t_max), "max {}", noon.t_max);
        assert!((120.0..200.0).contains(&night.t_min), "min {}", night.t_min);
        assert!(noon.t_now > 245.0 && night.t_now < 200.0);
        // low inertia dust swings harder than rock
        let dust = thermal_solve(&mk(0.0, 60.0, 0.25));
        let rock = thermal_solve(&mk(0.0, 800.0, 0.25));
        assert!(dust.t_max - dust.t_min > rock.t_max - rock.t_min + 40.0);
    }

    #[test]
    fn polar_night_frosts() {
        let p = ThermalParams {
            lat_deg: -80.0,
            decl: declination(90.0),
            r_au: orbit_r_au(90.0),
            tau: 0.4,
            albedo: 0.25,
            ti: 250.0,
            pressure: 650.0,
            hour_now: 0.0,
            ice: 0.0,
        };
        let t = thermal_solve(&p);
        assert!(t.frost);
        assert!((t.t_now as f64 - frost_point_k(650.0)).abs() < 1.0);
        assert!((140.0..155.0).contains(&frost_point_k(650.0)));
    }

    /// The ground at a place (`lat`, `alt_m`) at local time `ltst` in season `ls`.
    fn place(lat: f64, alt_m: f64, ltst: f64, ls: f64, surf: Surface) -> Env {
        sample_env(&Site { lon: 0.0, lat, alt_m }, &sky(ltst, ls, lat), &surf, &Chaos::deterministic())
    }

    #[test]
    fn the_air_is_very_thin_on_olympus_and_thick_in_the_deepest_basin_in_every_season() {
        for ls in [0.0, 90.0, 180.0, 270.0] {
            let top = place(18.65, 21_000.0, 12.0, ls, Surface::default());
            let gale = place(-4.6, -4400.0, 12.0, ls, Surface::default());
            let hellas = place(-42.0, -7100.0, 12.0, ls, Surface::default());
            assert!((60.0..130.0).contains(&top.pressure_pa), "Olympus at Ls {}: {} Pa", ls, top.pressure_pa);
            assert!(hellas.pressure_pa > 950.0, "Hellas at Ls {}: {} Pa", ls, hellas.pressure_pa);
            assert!(top.pressure_pa < 0.2 * gale.pressure_pa && gale.pressure_pa < hellas.pressure_pa);
            // the air of the top weighs next to nothing, that of the basin a good deal more than at the usual levels
            assert!(top.density < 0.01 && hellas.density > 0.02, "{} {}", top.density, hellas.density);
        }
    }

    #[test]
    fn water_is_never_liquid_on_olympus_but_can_be_on_a_warm_floor_of_hellas() {
        let ch = Chaos::deterministic();
        let olympus = Site { lon: -134.0, lat: 18.65, alt_m: 21_000.0 };
        for ls in [0.0, 90.0, 180.0, 270.0] {
            for ltst in [3.0, 12.0, 15.0] {
                let e = sample_env(&olympus, &sky(ltst, ls, 18.65), &Surface::default(), &ch);
                assert!(matches!(e.water, Water::Ice | Water::Vapour), "Ls {} LT {}: {:?}", ls, ltst, e.water);
                assert_eq!(e.boil_k, 0.0, "below the triple point there is no boiling point");
            }
        }
        let hellas = Site { lon: 70.0, lat: -42.0, alt_m: -7100.0 };
        let dark_dust = Surface { albedo: 0.12, ti: 60.0 };
        let warm = sample_env(&hellas, &sky(12.0, 270.0, -42.0), &dark_dust, &ch);
        assert_eq!(warm.water, Water::Liquid, "ground {} C, {} Pa", warm.ground_temp_c, warm.pressure_pa);
        assert!(warm.ground_temp_c > 0.0 && (warm.boil_k as f64) > 273.16 + warm.ground_temp_c as f64, "{} {}", warm.ground_temp_c, warm.boil_k);
        // the same ground at night, and brighter ground at noon, is ice
        assert_eq!(sample_env(&hellas, &sky(3.0, 270.0, -42.0), &dark_dust, &ch).water, Water::Ice);
        assert_eq!(sample_env(&hellas, &sky(12.0, 270.0, -42.0), &Surface::default(), &ch).water, Water::Ice);
    }

    #[test]
    fn the_northern_cap_is_white_ice_held_at_the_frost_point_that_thaws_in_the_spring_and_is_gone_in_the_summer() {
        let frost_c = frost_point_k(760.0) - 273.15;
        // winter: the gas freezes out, the ground stays at the frost point and nothing blows
        let winter = place(85.0, -3000.0, 12.0, 0.0, Surface::default());
        assert_eq!(winter.ice_cover, 1.0);
        assert!((winter.ice_m as f64) > 0.2, "{} m", winter.ice_m);
        assert!((winter.ground_temp_c as f64 - frost_c).abs() < 6.0, "{} C against the frost point {} C", winter.ground_temp_c, frost_c);
        assert!(winter.sublimation < 0.0 && winter.thaw_wind_ms == 0.0 && winter.outburst == 0.0);
        assert!(winter.frost);
        // spring: the Sun turns the slab to gas, the ground is still held at the frost point, and the gas blows a gale
        let spring = place(85.0, -3000.0, 12.0, 45.0, Surface::default());
        assert_eq!(spring.ice_cover, 1.0);
        assert!(spring.sublimation > 0.1, "{} kg/m2/h", spring.sublimation);
        assert!((8.0..24.0).contains(&spring.thaw_wind_ms), "{} m/s", spring.thaw_wind_ms);
        assert!((spring.ground_temp_c as f64 - frost_c).abs() < 6.0, "{}", spring.ground_temp_c);
        assert!(spring.wind_ms > winter.wind_ms + 5.0, "{} against {}", spring.wind_ms, winter.wind_ms);
        // summer: bare ground
        let summer = place(85.0, -3000.0, 12.0, 100.0, Surface::default());
        assert_eq!((summer.ice_cover, summer.ice_m, summer.sublimation, summer.thaw_wind_ms), (0.0, 0.0, 0.0, 0.0));
        assert!(!summer.frost && summer.ground_temp_c > -80.0, "{}", summer.ground_temp_c);
    }

    #[test]
    fn the_southern_cap_keeps_its_ice_all_year_and_thaws_hard_in_the_spring() {
        for ls in [0.0, 90.0, 180.0] {
            let e = place(-86.0, 2500.0, 12.0, ls, Surface::default());
            assert_eq!(e.ice_cover, 1.0, "Ls {}", ls);
            assert!(e.ice_m > 0.01, "Ls {}: {} m", ls, e.ice_m);
        }
        let spring = place(-86.0, 2500.0, 12.0, 270.0, Surface::default());
        assert!(spring.sublimation > 0.2 && spring.thaw_wind_ms > 10.0, "{} kg/m2/h, {} m/s", spring.sublimation, spring.thaw_wind_ms);
    }

    #[test]
    fn the_equator_and_the_middle_latitudes_never_freeze_out_carbon_dioxide() {
        for (lat, alt) in [(0.0, 0.0), (-4.6, -4400.0), (18.65, 21_000.0), (30.0, 0.0), (-30.0, 0.0)] {
            for ls in [0.0, 90.0, 180.0, 270.0] {
                let e = place(lat, alt, 3.0, ls, Surface::default());
                assert_eq!((e.ice_cover, e.sublimation, e.thaw_wind_ms, e.outburst), (0.0, 0.0, 0.0, 0.0), "lat {} Ls {}", lat, ls);
            }
        }
    }

    #[test]
    fn the_uv_does_not_jump_when_the_sun_crosses_the_horizon() {
        let at = |el_deg: f64, au: f64| SkyState { sun_el: el_deg.to_radians(), sun_au: au, ..sky(12.0, 150.0, 0.0) };
        for au in [1.38, 1.52, 1.67] {
            for tau in [0.0f32, 0.5, 3.0, 10.0] {
                let (limit, limit_bc) = uv_irradiance(&at(0.0, au), tau);
                assert!(limit.is_finite() && limit > 0.0 && limit_bc.is_finite() && limit_bc > 0.0, "{} {}", au, tau);
                // from both sides with a shrinking step, both channels come to the same value and the gap goes with the step
                for eps in [0.1, 0.01, 0.001, 1e-4, 1e-5] {
                    let (up, up_bc) = uv_irradiance(&at(eps, au), tau);
                    let (down, down_bc) = uv_irradiance(&at(-eps, au), tau);
                    for (a, b, scale, what) in [(up, down, 0.5, "UV"), (up_bc, down_bc, 0.05, "UV-B/C")] {
                        assert!(a.is_finite() && b.is_finite() && a >= 0.0 && b >= 0.0, "{} au {} tau {} eps {}", what, au, tau, eps);
                        assert!((a - b).abs() as f64 <= scale * eps, "{} jumps by {} across the horizon (au {}, tau {}, step {} deg)", what, (a - b).abs(), au, tau, eps);
                    }
                    assert!((up - limit).abs() as f64 <= 0.5 * eps && (down_bc - limit_bc).abs() as f64 <= 0.05 * eps);
                }
                // and the sensor never reads less when the Sun is higher, from the darkest night to the zenith
                let (mut last, mut last_bc) = (0.0f32, 0.0f32);
                for k in 0..=2600 {
                    let (uv, uv_bc) = uv_irradiance(&at(-40.0 + 0.05 * k as f64, au), tau);
                    assert!(uv >= last - 1e-6 && uv_bc >= last_bc - 1e-6, "falls at {} deg (au {}, tau {}): {} after {}", -40.0 + 0.05 * k as f64, au, tau, uv, last);
                    (last, last_bc) = (uv, uv_bc);
                }
            }
        }
        // the day and the night are as bright as before
        let (noon, _) = uv_irradiance(&sky(12.0, 150.0, 0.0), 0.5);
        let (night, _) = uv_irradiance(&sky(0.0, 150.0, 0.0), 0.5);
        assert!(noon > 20.0 && noon < 60.0 && night < 1e-4, "{} {}", noon, night);
    }

    #[test]
    fn env_sample_ranges() {
        let site = Site { lon: 137.4, lat: -4.6, alt_m: -4400.0 };
        for ch in [Chaos::deterministic(), Chaos::default(), Chaos::new(1.95, 77), Chaos::new(2.0, 77)] {
            let noon = sample_env(&site, &sky(12.0, 150.0, -4.6), &Surface::default(), &ch);
            assert!((-60.0..30.0).contains(&noon.air_temp_c), "air {}", noon.air_temp_c);
            assert!((12.5..14.5).contains(&noon.lv), "lv {}", noon.lv);
            assert!((15.0..60.0).contains(&noon.dose_usv_h) || noon.sep_event, "dose {}", noon.dose_usv_h);
            assert!(noon.uv_wm2 > 10.0 && noon.uv_wm2 < 60.0, "uv {}", noon.uv_wm2);
            // the extreme mode swings the argon, the nitrogen and the oxygen by tens of per cent: the carbon dioxide gives way
            let co2_reach = if ch.extreme() > 0.0 { 3.5 } else { 1.5 };
            assert!((noon.comp.co2 - 95.0).abs() < co2_reach, "level {} co2 {}", ch.level(), noon.comp.co2);
            let night = sample_env(&site, &sky(0.0, 150.0, -4.6), &Surface::default(), &ch);
            assert!(night.air_temp_c < noon.air_temp_c - 30.0);
            assert!(night.lv < -9.0, "night lv {}", night.lv);
            assert!(night.uv_wm2 < 1.0);
            let sum = night.comp.co2 + night.comp.n2 + night.comp.ar + night.comp.o2 + night.comp.co + night.comp.h2o;
            assert!((sum - 100.0).abs() < 1e-3);
        }
    }

    #[test]
    fn historical_dust_storms_are_present_at_every_randomness_level() {
        let site = Site { lon: 354.0, lat: -2.0, alt_m: -1400.0 };
        for ch in [Chaos::deterministic(), Chaos::new(0.755, 5), Chaos::default(), Chaos::new(1.95, 9), Chaos::new(2.0, 9)] {
            // 2018 global storm (MY34) at Ls 205 versus a calm MY35 at the same season (in the extreme mode a storm that history
            // did not have may fill that year too: the one of the history is there all the same)
            let storm = dust_tau(&site, 205.0, 34, 1.53e9, &ch);
            let calm = dust_tau(&site, 205.0, 35, 1.6e9, &ch);
            assert!(storm > 3.0 && (ch.extreme() > 0.0 || storm > calm * 1.8), "level {} storm {} calm {}", ch.level(), storm, calm);
            assert!(dust_tau(&site, 60.0, 35, 1.6e9, &ch) < 1.5);
        }
    }

    #[test]
    fn randomness_level_controls_the_world() {
        let site = Site { lon: 10.0, lat: 10.0, alt_m: 0.0 };
        let tau_series = |ch: &Chaos| -> Vec<f32> { (0..40).map(|i| dust_tau(&site, 140.0 + i as f64 * 5.0, 31, 1.6e9, ch)).collect() };
        // level 0 does not depend on the world seed, level 1 does
        assert_eq!(tau_series(&Chaos::new(0.0, 1)), tau_series(&Chaos::new(0.0, 2)));
        assert_ne!(tau_series(&Chaos::new(1.0, 1)), tau_series(&Chaos::new(1.0, 2)));
        // a world replays identically
        assert_eq!(tau_series(&Chaos::new(1.0, 7)), tau_series(&Chaos::new(1.0, 7)));
        // level 2 produces more and stronger regional storms than level 1 on average
        let mut peak1 = 0.0f64;
        let mut peak2 = 0.0f64;
        for seed in 0..12u64 {
            for my in 20..30 {
                for i in 0..50 {
                    let ls = i as f64 * 7.0;
                    peak1 += dust_tau(&site, ls, my, 1.6e9, &Chaos::new(1.0, seed)) as f64;
                    peak2 += dust_tau(&site, ls, my, 1.6e9, &Chaos::new(2.0, seed)) as f64;
                }
            }
        }
        assert!(peak2 > peak1, "{} {}", peak1, peak2);
    }

    #[test]
    fn dust_devils_and_sep_events_are_rare_but_exist() {
        let site = Site { lon: 10.0, lat: 10.0, alt_m: 0.0 };
        let count = |ch: &Chaos| {
            let mut dd = 0;
            for i in 0..2000 {
                let (_, _, a) = dust_devil(&site, 1.6e9 + i as f64 * 7.0, 1.0, 0.5, ch);
                dd += a as i32;
            }
            let mut sep = 0;
            for d in 0..2000 {
                let (_, s) = radiation_usv_h(&site, 600.0, 1.6e9 + d as f64 * 86_400.0, ch);
                sep += s as i32;
            }
            (dd, sep)
        };
        for ch in [Chaos::deterministic(), Chaos::default()] {
            let (dd, sep) = count(&ch);
            assert!(dd > 5 && dd < 800, "{}", dd);
            assert!(sep > 10 && sep < 400, "{}", sep);
        }
        let (dd1, sep1) = count(&Chaos::new(1.0, 3));
        let (dd2, sep2) = count(&Chaos::new(2.0, 3));
        assert!(dd2 > dd1 && sep2 > sep1, "{} {} / {} {}", dd1, dd2, sep1, sep2);
    }

    /// Up to 1.95 the randomness is as it always was (`Chaos::extreme` adds nothing); at 2 it makes a wild Mars: the pressure
    /// jumps by per cents within minutes, squalls of twice the wind come and go, the gases swing and tint the sky, clouds come
    /// in a season that has none, solar particle events are many times as frequent and stronger, and planet-wide dust storms
    /// come in years that history did not have them (above level 1 already, now and then).
    #[test]
    fn the_historic_solar_particle_events_leave_the_doses_curiosity_measured() {
        // the protons of an event weigh some 0.6 times as much per gray as the heavy ions of the cosmic rays
        let q_sep = 0.61 * GCR_USV_H / 8.75;
        let absorbed_ugy = |name: &str| {
            let e = HISTORIC_SEPS.iter().find(|e| e.name.contains(name)).unwrap();
            let step = 60.0;
            (0..10 * 24 * 60).map(|i| e.mag_at(e.onset + i as f64 * step) * GCR_USV_H * step / 3600.0).sum::<f64>() / q_sep
        };
        let x12 = absorbed_ugy("X12");
        assert!((x12 / 8100.0 - 1.0).abs() < 0.15, "the X12 flare left {:.0} uGy, RAD measured 8.1 mGy", x12);
        let sep2017 = absorbed_ugy("SEPTEMBER 2017");
        assert!((369.0..=544.0).contains(&sep2017), "September 2017 left {:.0} uGy, RAD measured 369 to 544", sep2017);
    }

    #[test]
    fn the_extreme_mode_at_level_2_makes_a_wild_mars_and_up_to_1_95_mars_is_as_it_was() {
        let site = Site { lon: 137.4, lat: -4.6, alt_m: -4400.0 };
        let series = |level: f32| -> Vec<Env> { (0..600).map(|i| sample_env(&site, &SkyState { unix: 1.6e9 + i as f64 * 300.0, ..sky(13.0, 250.0, -4.6) }, &Surface::default(), &Chaos::new(level, 3))).collect() };
        let (calm, wild) = (series(1.95), series(2.0));
        let jump = |v: &[Env]| v.windows(2).map(|w| (w[1].pressure_pa - w[0].pressure_pa).abs()).fold(0.0f32, f32::max);
        let top_wind = |v: &[Env]| v.iter().map(|e| e.wind_ms).fold(0.0f32, f32::max);
        let o2 = |v: &[Env]| v.iter().map(|e| e.comp.o2).fold(0.0f32, f32::max) / v.iter().map(|e| e.comp.o2).fold(f32::MAX, f32::min);
        let cover = |v: &[Env]| v.iter().map(|e| e.clouds.cover).sum::<f32>() / v.len() as f32;
        assert!(jump(&wild) > 3.0 * jump(&calm), "pressure jumps in 5 minutes: {} Pa against {} Pa", jump(&wild), jump(&calm));
        assert!(top_wind(&wild) > 1.5 * top_wind(&calm), "the strongest wind: {} m/s against {} m/s", top_wind(&wild), top_wind(&calm));
        assert!(o2(&wild) > 1.4 && o2(&calm) < 1.05, "oxygen from its least to its most: {} against {}", o2(&wild), o2(&calm));
        assert!(wild.iter().all(|e| (e.comp.co2 + e.comp.n2 + e.comp.ar + e.comp.o2 + e.comp.co + e.comp.h2o - 100.0).abs() < 1e-3), "the gases make up the air");
        assert!(calm.iter().all(|e| e.sky_tint == 0.0) && wild.iter().any(|e| e.sky_tint.abs() > 0.3), "a sky of another tint");
        assert!(cover(&wild) > 0.15 && cover(&calm) < 0.02, "clouds in the dusty season: {} against {}", cover(&wild), cover(&calm));
        let swing = |v: &[Env]| v.iter().map(|e| e.tau).fold(0.0f32, f32::max) / v.iter().map(|e| e.tau).fold(f32::MAX, f32::min);
        assert!(swing(&wild) > 2.0 && swing(&calm) < 1.5, "walls of dust that come and go: {} against {}", swing(&wild), swing(&calm));
        // the air warms and cools by ten degrees within half an hour, the ground by some degrees
        let half_hour = |v: &[Env], f: fn(&Env) -> f32| v.windows(7).map(|w| (f(&w[6]) - f(&w[0])).abs()).fold(0.0f32, f32::max);
        let (air, ground) = (|e: &Env| e.air_temp_c, |e: &Env| e.ground_temp_c);
        assert!(half_hour(&wild, air) > 8.0 && half_hour(&calm, air) < 2.0, "the air in half an hour: {} K against {} K", half_hour(&wild, air), half_hour(&calm, air));
        assert!(half_hour(&wild, ground) > 4.0 && half_hour(&calm, ground) < 3.0, "the ground in half an hour: {} K against {} K", half_hour(&wild, ground), half_hour(&calm, ground));
        let ratio = |v: &[Env], f: fn(&Env) -> f32| v.iter().map(f).fold(0.0f32, f32::max) / v.iter().map(f).fold(f32::MAX, f32::min).max(1e-6);
        let water = |e: &Env| e.comp.h2o;
        assert!(ratio(&wild, water) > 3.0 && ratio(&calm, water) < 1.2, "the water vapour from its least to its most: {} against {}", ratio(&wild, water), ratio(&calm, water));
        let devils = |v: &[Env]| v.iter().filter(|e| e.dust_devil).count();
        assert!(devils(&wild) > 3 * devils(&calm).max(1), "dust devils: {} against {}", devils(&wild), devils(&calm));
        let quiet_dose = |v: &[Env]| -> Vec<Env> { v.iter().filter(|e| !e.sep_event).cloned().collect() };
        let dose = |e: &Env| e.dose_usv_h;
        let (qw, qc) = (quiet_dose(&wild), quiet_dose(&calm));
        assert!(qw.len() > 100 && ratio(&qw, dose) > 1.3 && ratio(&qc, dose) < 1.12, "the cosmic rays from least to most: {} against {}", ratio(&qw, dose), ratio(&qc, dose));
        // the spring thaw of the northern cap blows three times as hard
        let thaw = |level: f32| sample_env(&Site { lon: 0.0, lat: 85.0, alt_m: -3000.0 }, &sky(12.0, 45.0, 85.0), &Surface::default(), &Chaos::new(level, 3)).thaw_wind_ms;
        assert!(thaw(1.95) > 1.0 && (thaw(2.0) / thaw(1.95) - 3.0).abs() < 0.01, "{} m/s against {} m/s", thaw(2.0), thaw(1.95));

        // solar particle events: days with one, and the strongest, over 2000 days
        let seps = |level: f32| {
            let ch = Chaos::new(level, 3);
            let days: Vec<Storm> = (0..2000).map(|d| solar_storm(1.3e9 + d as f64 * 86_400.0 + 43_200.0, &ch)).collect();
            (days.iter().filter(|s| s.active).count(), days.iter().map(|s| s.mag).fold(0.0, f64::max))
        };
        let ((n_calm, top_calm), (n_wild, top_wild)) = (seps(1.95), seps(2.0));
        assert!(n_wild > 4 * n_calm && top_wild > top_calm && top_wild > BLIND_MAG, "{} events up to {:.1} against {} up to {:.1}", n_wild, top_wild, n_calm, top_calm);

        // planet-wide storms that history did not have: the dust is thick at three places far apart at once
        let years = |level: f32| {
            let ch = Chaos::new(level, 5);
            let sites = [(0.0, 0.0), (120.0, 30.0), (-120.0, -30.0)].map(|(lon, lat)| Site { lon, lat, alt_m: 0.0 });
            (40..100).filter(|&my| (0..40).any(|i| sites.iter().all(|s| dust_tau(s, 180.0 + i as f64 * 4.0, my, 1.6e9, &ch) > 2.0))).count()
        };
        let (y1, y15, y2) = (years(1.0), years(1.5), years(2.0));
        assert!(y1 == 0 && y15 > 0 && y2 > 2 * y15, "years of 60 with a storm of all Mars: {} at level 1, {} at 1.5, {} at 2", y1, y15, y2);
    }

    /// Mean cover and the most frequent dominant kind over many times of one local hour.
    fn cloud_stats(site: &Site, s: SkyState, dust: f32, ch: &Chaos) -> (f64, CloudKind, f32) {
        let mut cover = 0.0;
        let mut kinds = std::collections::HashMap::new();
        let mut base = 0.0f32;
        const N: usize = 400;
        for i in 0..N {
            let c = cloud_state(site, &SkyState { unix: s.unix + i as f64 * 7919.0, ..s }, dust, ch);
            cover += c.cover as f64;
            base += c.base_m;
            *kinds.entry(c.kind as u8).or_insert(0usize) += 1;
        }
        let top = kinds.iter().filter(|(k, _)| **k != CloudKind::Clear as u8).max_by_key(|(_, n)| **n).map(|(k, _)| *k);
        let kind = [CloudKind::Fog, CloudKind::Cirrus, CloudKind::Orographic, CloudKind::PolarHood, CloudKind::Noctilucent].into_iter().find(|k| Some(*k as u8) == top).unwrap_or(CloudKind::Clear);
        (cover / N as f64, kind, base / N as f32)
    }

    #[test]
    fn aphelion_cloud_belt_is_seasonal_and_tropical() {
        let ch = Chaos::default();
        let site = Site { lon: 0.0, lat: 8.0, alt_m: 0.0 };
        let (cover, kind, _) = cloud_stats(&site, sky(10.0, 95.0, 8.0), 0.5, &ch);
        assert!(cover > 0.2 && kind == CloudKind::Cirrus, "{} {:?}", cover, kind);
        let c = cloud_state(&site, &sky(10.0, 95.0, 8.0), 0.5, &Chaos::deterministic());
        assert!((10_000.0..30_000.0).contains(&c.base_m) || c.cover < 0.02, "base {}", c.base_m);
        assert!(cloud_stats(&site, sky(10.0, 250.0, 8.0), 0.5, &ch).0 < 0.03, "no belt at perihelion");
        let high = Site { lon: 0.0, lat: 60.0, alt_m: 0.0 };
        assert!(cloud_stats(&high, sky(10.0, 95.0, 60.0), 0.5, &ch).0 < 0.03, "belt stays in the tropics");
    }

    #[test]
    fn polar_hood_covers_the_winter_pole() {
        let ch = Chaos::default();
        let north = Site { lon: 20.0, lat: 75.0, alt_m: -3000.0 };
        let south = Site { lon: 20.0, lat: -75.0, alt_m: 1000.0 };
        let (n_win, kind, _) = cloud_stats(&north, sky(12.0, 270.0, 75.0), 0.5, &ch);
        assert!(n_win > 0.4 && kind == CloudKind::PolarHood, "{} {:?}", n_win, kind);
        assert!(cloud_stats(&north, sky(12.0, 90.0, 75.0), 0.5, &ch).0 < 0.05);
        let (s_win, kind, _) = cloud_stats(&south, sky(12.0, 90.0, -75.0), 0.5, &ch);
        assert!(s_win > 0.4 && kind == CloudKind::PolarHood, "{} {:?}", s_win, kind);
        assert!(cloud_stats(&south, sky(12.0, 270.0, -75.0), 0.5, &ch).0 < 0.05);
    }

    #[test]
    fn volcanoes_grow_afternoon_clouds() {
        let ch = Chaos::default();
        let olympus = Site { lon: -133.8, lat: 18.65, alt_m: 18_000.0 };
        let same_lat = Site { lon: 40.0, lat: 18.65, alt_m: 0.0 };
        // mid aphelion season the cloud belt covers both, the volcano adds its own afternoon clouds on top
        let near = cloud_stats(&olympus, sky(14.5, 100.0, 18.65), 0.5, &ch).0;
        let far = cloud_stats(&same_lat, sky(14.5, 100.0, 18.65), 0.5, &ch).0;
        assert!(near > far + 0.05, "near {} far {}", near, far);
        // after the belt has gone only the volcano is cloudy
        let (day, kind, base) = cloud_stats(&olympus, sky(14.5, 170.0, 18.65), 0.5, &ch);
        assert!(day > 0.1 && kind == CloudKind::Orographic, "{} {:?}", day, kind);
        assert!((5_000.0..10_000.0).contains(&base), "{}", base);
        assert!(cloud_stats(&same_lat, sky(14.5, 170.0, 18.65), 0.5, &ch).0 < 0.03);
        assert!(cloud_stats(&olympus, sky(3.0, 170.0, 18.65), 0.5, &ch).0 < 0.03, "no orographic clouds at night");
    }

    #[test]
    fn morning_ice_fog_hugs_low_terrain() {
        let ch = Chaos::default();
        let basin = Site { lon: 40.0, lat: 0.0, alt_m: -4500.0 };
        let (fog, kind, base) = cloud_stats(&basin, sky(4.5, 20.0, 0.0), 0.5, &ch);
        assert!(fog > 0.1 && kind == CloudKind::Fog && base < 700.0, "{} {:?} {}", fog, kind, base);
        assert!(cloud_stats(&basin, sky(12.0, 20.0, 0.0), 0.5, &ch).0 < 0.02, "fog burns off by noon");
        let upland = Site { lon: 40.0, lat: 0.0, alt_m: 3000.0 };
        assert!(cloud_stats(&upland, sky(4.5, 20.0, 0.0), 0.5, &ch).0 < 0.02);
    }

    #[test]
    fn noctilucent_clouds_appear_in_equinox_twilight() {
        let ch = Chaos::default();
        let site = Site { lon: 0.0, lat: 0.0, alt_m: 0.0 };
        let mut s = sky(18.5, 5.0, 0.0);
        s.sun_el = -8.0 * DEG;
        let mut seen = 0;
        for i in 0..400 {
            let c = cloud_state(&site, &SkyState { unix: s.unix + i as f64 * 6113.0, ..s }, 0.5, &ch);
            if c.kind == CloudKind::Noctilucent {
                seen += 1;
                assert!(c.base_m > 60_000.0 && c.tau < 0.1, "{:?}", c);
            }
        }
        assert!(seen > 20, "{}", seen);
        s.sun_el = 40.0 * DEG;
        assert!(cloud_stats(&site, s, 0.5, &ch).0 < 0.02);
    }

    #[test]
    fn clouds_follow_the_randomness_level_and_dust() {
        let site = Site { lon: 0.0, lat: 8.0, alt_m: 0.0 };
        let s = sky(10.0, 95.0, 8.0);
        let series = |ch: &Chaos| -> Vec<f32> { (0..40).map(|i| cloud_state(&site, &SkyState { unix: s.unix + i as f64 * 4001.0, ..s }, 0.5, ch).cover).collect() };
        assert_eq!(series(&Chaos::new(0.0, 1)), series(&Chaos::new(0.0, 2)));
        assert_ne!(series(&Chaos::new(1.0, 1)), series(&Chaos::new(1.0, 2)));
        assert_eq!(series(&Chaos::new(1.0, 7)), series(&Chaos::new(1.0, 7)));
        let ch = Chaos::default();
        let clear = cloud_stats(&site, s, 0.5, &ch).0;
        let storm = cloud_stats(&site, s, 6.0, &ch).0;
        assert!(storm < 0.5 * clear, "clear {} storm {}", clear, storm);
    }

    #[test]
    fn clouds_dim_the_sun() {
        let patchy = Clouds { cover: 0.5, tau: 2.0, base_m: 20_000.0, kind: CloudKind::Cirrus, wind_ms: 10.0, wind_dir_deg: 90.0 };
        let e = patchy.effective_tau();
        assert!(e > 0.0 && e < 2.0);
        assert!((Clouds { cover: 1.0, ..patchy }.effective_tau() - 2.0).abs() < 1e-5);
        assert_eq!(Clouds::default().effective_tau(), 0.0);
        let site = Site { lon: 0.0, lat: 8.0, alt_m: 0.0 };
        let ch = Chaos::default();
        let s = sky(12.0, 95.0, 8.0);
        let e = sample_env(&site, &s, &Surface::default(), &ch);
        let tau = dust_tau(&site, s.ls_deg, s.mars_year, s.unix, &ch);
        let expect = illuminance(&s, tau) * (-0.6 * e.clouds.effective_tau() as f64).exp();
        assert!((e.lux as f64 / expect - 1.0).abs() < 1e-3, "{} vs {}", e.lux, expect);
        assert_eq!(e.clouds.kind == CloudKind::Clear, e.clouds.cover < 0.02);
    }

    #[test]
    fn wind_is_stronger_in_storms() {
        let site = Site { lon: 10.0, lat: 10.0, alt_m: 0.0 };
        let ch = Chaos::default();
        let s = sky(15.0, 150.0, 10.0);
        let calm: f32 = (0..200).map(|i| wind(&site, &SkyState { unix: s.unix + i as f64 * 13.0, ..s }, 0.4, 0.0, &ch).0).sum::<f32>() / 200.0;
        let storm: f32 = (0..200).map(|i| wind(&site, &SkyState { unix: s.unix + i as f64 * 13.0, ..s }, 5.0, 0.0, &ch).0).sum::<f32>() / 200.0;
        assert!(storm > calm * 2.0, "{} {}", calm, storm);
        assert!((1.5..9.0).contains(&calm), "{}", calm);
    }
}
