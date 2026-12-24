//! Telemetry: the sensor channels the rover reports, their units, the poses it records, and the RTG power model.

use crate::comms::LinkState;
use crate::env::{Env, SkyState};
use crate::units::{Quantity, Units};

/// One telemetry sample per this many seconds (the charts need at least one per 10 s).
pub const SAMPLE_PERIOD: f64 = 10.0;
/// Pu-238 half-life (years). The task text says "about 82"; the physical value is 87.7.
pub const RTG_HALF_LIFE_YEARS: f64 = 87.7;
/// Electric output of the RTG bank when new, watts ("at least 50 kW"). It is all the power the rover has: the base load and
/// the drive take what the decay has left of it at the moment (`rtg_fraction`).
pub const RTG_ELECTRIC_W: f64 = 52_000.0;
/// Significant digits of the RTG electric output on the console: as many as the seven decimals of its level have, so that the
/// decay shows there too (52 kW lose about 13 microwatts a second).
pub const RTG_OUTPUT_SIG: usize = 10;
/// Computers, seven 360 degree camera suites, sensors, heaters and radios.
pub const BASE_LOAD_W: f64 = 3_600.0;
pub const MAX_SPEED_MS: f64 = 25.0 / 3.6;

/// Fraction of the new output left after `elapsed_s` seconds of decay.
pub fn rtg_fraction(elapsed_s: f64) -> f64 {
    (-std::f64::consts::LN_2 * elapsed_s.max(0.0) / (RTG_HALF_LIFE_YEARS * 365.25 * 86_400.0)).exp()
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pose {
    pub t: f64,
    pub lon: f64,
    pub lat: f64,
    pub alt: f32,
    /// Degrees clockwise from north.
    pub heading: f32,
    pub pitch: f32,
    pub roll: f32,
    /// m/s.
    pub speed: f32,
    /// The radio link was up at this time.
    pub link_up: bool,
}

impl Pose {
    /// Linear interpolation (headings and longitudes take the short way round).
    pub fn lerp(a: &Pose, b: &Pose, t: f64) -> Pose {
        let f = if b.t > a.t { ((t - a.t) / (b.t - a.t)).clamp(0.0, 1.0) } else { 0.0 };
        let l = |x: f64, y: f64| x + (y - x) * f;
        let ang = |x: f64, y: f64| x + crate::util::wrap180(y - x) * f;
        Pose {
            t,
            lon: crate::util::wrap180(ang(a.lon, b.lon)),
            lat: l(a.lat, b.lat),
            alt: l(a.alt as f64, b.alt as f64) as f32,
            heading: crate::util::wrap360(ang(a.heading as f64, b.heading as f64)) as f32,
            pitch: l(a.pitch as f64, b.pitch as f64) as f32,
            roll: l(a.roll as f64, b.roll as f64) as f32,
            speed: l(a.speed as f64, b.speed as f64) as f32,
            link_up: if f < 0.5 { a.link_up } else { b.link_up },
        }
    }
}

pub mod ch {
    pub const PRESSURE: usize = 0;
    pub const AIR_TEMP: usize = 1;
    pub const GROUND_TEMP: usize = 2;
    pub const WIND: usize = 3;
    pub const WIND_DIR: usize = 4;
    pub const DUST: usize = 5;
    pub const CLOUDS: usize = 6;
    pub const UV: usize = 7;
    pub const UV_BC: usize = 8;
    pub const RADIATION: usize = 9;
    pub const LIGHT: usize = 10;
    pub const LV: usize = 11;
    pub const HUMIDITY: usize = 12;
    pub const CO2: usize = 13;
    pub const N2: usize = 14;
    pub const AR: usize = 15;
    pub const O2: usize = 16;
    pub const CO: usize = 17;
    pub const H2O: usize = 18;
    pub const ALTITUDE: usize = 19;
    pub const LON: usize = 20;
    pub const LAT: usize = 21;
    pub const SLOPE: usize = 22;
    pub const PITCH: usize = 23;
    pub const ROLL: usize = 24;
    pub const SPEED: usize = 25;
    pub const POWER_USE: usize = 26;
    pub const POWER_RTG: usize = 27;
    pub const RTG_PCT: usize = 28;
    pub const LIGHT_TIME: usize = 29;
    pub const EARTH_DIST: usize = 30;
    pub const SUN_DIST: usize = 31;
    pub const LINK_Q: usize = 32;
    pub const SUN_ELEV: usize = 33;
    pub const HEALTH: usize = 34;
    /// Worked out from the position of the sample (`gravity::Field::reading`), so a save does not hold it (`SAVED`).
    pub const GRAVITY: usize = 35;
    /// How high the rover's cameras are on their mast (the point of view above the ground), as the rover reports it; an
    /// orbiter has none (NaN).
    pub const CAM_MAST: usize = 36;
    /// The field of view, the heading (azimuth) and the tilt (elevation) of the operator's camera of the vehicle when the
    /// sample reached Earth, which is when the pictures show the moment of the sample (`Sim::note_camera`); NaN before
    /// that, and in the samples of a save older than version 10.
    pub const CAM_FOV: usize = 37;
    pub const CAM_AZ: usize = 38;
    pub const CAM_EL: usize = 39;
}

pub const NCH: usize = 40;
/// The channels a save holds of each sample in the place where the saves of every version hold them: the first 35. The
/// gravity is worked out again from the position when the save is loaded, and the channels of the camera (`CAMERA`) are
/// at the end of a save of version 10 or later.
pub const SAVED: usize = 35;
/// The channels of the camera: a save of version 10 or later holds them at its end.
pub const CAMERA: std::ops::Range<usize> = ch::CAM_MAST..NCH;

pub struct ChannelDef {
    pub name: &'static str,
    /// Unit shown when the channel has no `Quantity`.
    pub unit: &'static str,
    pub q: Option<Quantity>,
    pub decimals: usize,
}

const fn d(name: &'static str, unit: &'static str, q: Option<Quantity>, decimals: usize) -> ChannelDef {
    ChannelDef { name, unit, q, decimals }
}

pub static CHANNELS: [ChannelDef; NCH] = [
    d("Pressure", "Pa", Some(Quantity::Pressure), 1),
    d("Air temperature", "°C", Some(Quantity::Temperature), 1),
    d("Ground temperature", "°C", Some(Quantity::Temperature), 1),
    d("Wind speed", "m/s", Some(Quantity::WindSpeed), 1),
    d("Wind direction", "°", None, 0),
    d("Dust opacity (tau)", "", None, 2),
    d("Cloud cover", "%", None, 0),
    d("UV 200-400 nm", "W/m²", Some(Quantity::Irradiance), 2),
    d("UV-B/C 200-315 nm", "W/m²", Some(Quantity::Irradiance), 3),
    d("Cosmic radiation", "Sv/h", Some(Quantity::DoseRate), 3),
    d("Light level", "lx", Some(Quantity::Illuminance), 2),
    d("LV (light value)", "LV", None, 1),
    d("Relative humidity", "%", None, 1),
    d("CO2", "", Some(Quantity::Fraction), 3),
    d("Nitrogen N2", "", Some(Quantity::Fraction), 3),
    d("Argon Ar", "", Some(Quantity::Fraction), 3),
    d("Oxygen O2", "", Some(Quantity::Fraction), 3),
    d("Carbon monoxide CO", "", Some(Quantity::Fraction), 3),
    d("Water vapour H2O", "", Some(Quantity::Fraction), 3),
    d("Altitude", "m", Some(Quantity::Length), 1),
    d("Longitude", "°", None, 5),
    d("Latitude", "°", None, 5),
    d("Slope", "°", Some(Quantity::Slope), 1),
    d("Pitch", "°", None, 1),
    d("Roll", "°", None, 1),
    d("Speed", "m/s", Some(Quantity::RoverSpeed), 2),
    d("Power in use", "W", Some(Quantity::Power), 1),
    d("RTG output", "W", Some(Quantity::Power), 1),
    d("RTG power level", "%", None, 7),
    d("One-way light time", "s", None, 1),
    d("Distance to Earth", "m", Some(Quantity::Distance), 1),
    d("Distance to Sun", "m", Some(Quantity::Distance), 1),
    d("Link quality", "%", None, 0),
    d("Sun elevation", "°", None, 1),
    d("Rover health", "%", None, 0),
    d("Gravity", "m/s²", Some(Quantity::Gravity), 6),
    d("Camera POV height", "m", Some(Quantity::Length), 2),
    d("Camera FOV", "°", None, 7),
    d("Camera heading", "°", None, 4),
    d("Camera tilt", "°", None, 4),
];

impl ChannelDef {
    /// Text of a stored (SI) value in the operator's units.
    pub fn format(&self, units: &Units, v: f64) -> String {
        match self.q {
            Some(q) => units.fmt(q, v),
            None if self.unit.is_empty() => format!("{:.*}", self.decimals, v),
            None if self.unit == "%" || self.unit == "°" => format!("{:.*}{}", self.decimals, v, self.unit),
            None => format!("{:.*} {}", self.decimals, v, self.unit),
        }
    }
}

/// Everything the rover knows about itself and its surroundings at one instant.
#[derive(Clone, Debug)]
pub struct Reading {
    pub t: f64,
    pub pose: Pose,
    pub env: Env,
    pub sky: SkyState,
    pub link: LinkState,
    pub earth_km: f64,
    pub slope_deg: f32,
    pub use_w: f64,
    pub rtg_w: f64,
    pub rtg_frac: f64,
    pub health: f32,
    /// Metres driven since the start, as of the moment of the reading.
    pub odometer: f64,
    /// What the gravimeter reads, m/s^2 (`gravity_of` the sample's position).
    pub gravity: f32,
}

/// What the gravimeter of a sample reads, from its longitude, latitude and height: the rover's is on the ground, an
/// orbiter's in orbit. The same values as the sample holds, so that a loaded save gets back exactly what was measured.
pub fn gravity_of(field: &crate::gravity::Field, gauge: crate::gravity::Gauge, v: &[f32; NCH]) -> f32 {
    field.reading(gauge, v[ch::LON], v[ch::LAT], v[ch::ALTITUDE])
}

/// What the gravimeter reads at a pose (as `gravity_of` its sample).
pub fn gravity_at(field: &crate::gravity::Field, gauge: crate::gravity::Gauge, pose: &Pose) -> f32 {
    field.reading(gauge, pose.lon as f32, pose.lat as f32, pose.alt)
}

impl Reading {
    /// Channel values in SI units (see `CHANNELS`), as stored in the history.
    pub fn values(&self) -> [f32; NCH] {
        let e = &self.env;
        let mut v = [0.0f32; NCH];
        v[ch::PRESSURE] = e.pressure_pa;
        v[ch::AIR_TEMP] = e.air_temp_c + 273.15;
        v[ch::GROUND_TEMP] = e.ground_temp_c + 273.15;
        v[ch::WIND] = e.wind_ms;
        v[ch::WIND_DIR] = e.wind_dir_deg;
        v[ch::DUST] = e.tau;
        v[ch::CLOUDS] = e.clouds.cover * 100.0;
        v[ch::UV] = e.uv_wm2;
        v[ch::UV_BC] = e.uv_bc_wm2;
        v[ch::RADIATION] = e.dose_usv_h * 1e-6;
        v[ch::LIGHT] = e.lux;
        v[ch::LV] = e.lv;
        v[ch::HUMIDITY] = e.rel_humidity;
        v[ch::CO2] = e.comp.co2 / 100.0;
        v[ch::N2] = e.comp.n2 / 100.0;
        v[ch::AR] = e.comp.ar / 100.0;
        v[ch::O2] = e.comp.o2 / 100.0;
        v[ch::CO] = e.comp.co / 100.0;
        v[ch::H2O] = e.comp.h2o / 100.0;
        v[ch::ALTITUDE] = self.pose.alt;
        v[ch::LON] = self.pose.lon as f32;
        v[ch::LAT] = self.pose.lat as f32;
        v[ch::SLOPE] = self.slope_deg;
        v[ch::PITCH] = self.pose.pitch;
        v[ch::ROLL] = self.pose.roll;
        v[ch::SPEED] = self.pose.speed;
        v[ch::POWER_USE] = self.use_w as f32;
        v[ch::POWER_RTG] = self.rtg_w as f32;
        v[ch::RTG_PCT] = (self.rtg_frac * 100.0) as f32;
        v[ch::LIGHT_TIME] = self.link.owlt_s as f32;
        v[ch::EARTH_DIST] = (self.earth_km * 1000.0) as f32;
        v[ch::SUN_DIST] = (self.sky.sun_au * crate::util::AU_KM * 1000.0) as f32;
        v[ch::LINK_Q] = self.link.quality * 100.0;
        v[ch::SUN_ELEV] = self.sky.sun_el.to_degrees() as f32;
        v[ch::HEALTH] = self.health;
        v[ch::GRAVITY] = self.gravity;
        for c in CAMERA {
            v[c] = f32::NAN;
        }
        v
    }
}

/// Power drawn by driving (watts) at a speed on a slope for a surface class, where gravity pulls with `g` (m/s^2).
pub fn drive_power_w(mass_kg: f64, g: f64, speed: f64, slope_deg: f64, rolling_res: f64) -> f64 {
    let th = slope_deg.to_radians();
    let force = mass_kg * g * (rolling_res * th.cos() + th.sin());
    // going downhill recovers little: the wheels still draw a small holding power
    (force.max(0.12 * mass_kg * g * rolling_res) * speed.abs() / 0.55).max(0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rtg_decay_follows_the_half_life() {
        let year = 365.25 * 86_400.0;
        assert_eq!(rtg_fraction(0.0), 1.0);
        assert!((rtg_fraction(RTG_HALF_LIFE_YEARS * year) - 0.5).abs() < 1e-12);
        // one sol costs about 2.2 parts in 100 000 and is visible at seven decimals of a percent
        let after_sol = rtg_fraction(88_775.244) * 100.0;
        assert!(after_sol < 100.0 && after_sol > 99.997, "{}", after_sol);
        assert_eq!(format!("{:.7}", rtg_fraction(100.0) * 100.0), "99.9999975");
        assert!(rtg_fraction(-5.0) == 1.0);
    }

    #[test]
    fn channel_table_is_consistent() {
        assert_eq!(CHANNELS.len(), NCH);
        assert_eq!(CHANNELS[ch::HEALTH].name, "Rover health");
        assert_eq!(CHANNELS[ch::PRESSURE].name, "Pressure");
        assert_eq!(CHANNELS[ch::RADIATION].q, Some(Quantity::DoseRate));
        let units = Units::new();
        assert_eq!(CHANNELS[ch::RADIATION].format(&units, 5e-8), "50.0 nSv/h");
        assert_eq!(CHANNELS[ch::AIR_TEMP].format(&units, 213.15), "-60.0°C");
        assert_eq!(CHANNELS[ch::LINK_Q].format(&units, 87.4), "87%");
        assert_eq!(CHANNELS[ch::DUST].format(&units, 0.456), "0.46");
    }

    #[test]
    fn driving_power_scales_with_speed_slope_surface_and_gravity() {
        let g = crate::util::MARS_G;
        let flat = drive_power_w(2400.0, g, 6.94, 0.0, 0.12);
        assert!(flat > 10_000.0 && flat < 20_000.0, "{}", flat);
        let hill = drive_power_w(2400.0, g, 6.94, 20.0, 0.12);
        assert!(hill > 3.0 * flat, "{} vs {}", hill, flat);
        let sand = drive_power_w(2400.0, g, 6.94, 0.0, 0.3);
        assert!(sand > 2.0 * flat);
        assert!(drive_power_w(2400.0, g, 0.0, 10.0, 0.12) == 0.0);
        // downhill needs far less than uphill
        assert!(drive_power_w(2400.0, g, 5.0, -15.0, 0.12) < drive_power_w(2400.0, g, 5.0, 15.0, 0.12) / 3.0);
        // the same climb takes more where gravity pulls harder (the poles against the top of Olympus Mons)
        let (pole, summit) = (drive_power_w(2400.0, 3.758, 5.0, 12.0, 0.12), drive_power_w(2400.0, 3.661, 5.0, 12.0, 0.12));
        assert!((pole / summit - 3.758 / 3.661).abs() < 1e-12, "{} {}", pole, summit);
    }

    #[test]
    fn the_rtg_s_52_kw_is_all_the_power_of_the_rover_and_firm_ground_at_top_speed_takes_less_than_half_of_it() {
        use crate::rover::{rolling_resistance, MASS_KG};
        use crate::terrain::{MAT_REGOLITH, MAT_ROCK, MAT_SAND};
        // the electronics (3.6 kW) and the drive take what the RTG gives; on firm ground at 25 km/h that is about 22 kW, so the
        // base load is not to be "corrected" to a fixed 20 kW (that would leave too little for the drive)
        let total = |mat| BASE_LOAD_W + drive_power_w(MASS_KG, crate::util::MARS_G, MAX_SPEED_MS, 0.0, rolling_resistance(mat));
        let (regolith, rock, sand) = (total(MAT_REGOLITH), total(MAT_ROCK), total(MAT_SAND));
        assert!((19_000.0..24_000.0).contains(&regolith), "{}", regolith);
        assert!(rock > BASE_LOAD_W && rock < regolith, "{} {}", rock, regolith);
        assert!(regolith < RTG_ELECTRIC_W / 2.0, "the RTGs have twice the room that firm ground needs: {}", regolith);
        assert!(sand > regolith && sand < RTG_ELECTRIC_W, "loose sand at top speed takes most of the RTG: {}", sand);
    }

    #[test]
    fn the_rtg_output_on_the_console_goes_down_with_the_decay_from_minute_to_minute() {
        let units = Units::new();
        let shown = |t: f64| units.fmt_sig(Quantity::Power, RTG_ELECTRIC_W * rtg_fraction(t), RTG_OUTPUT_SIG);
        assert_eq!(shown(0.0), "52.00000000 kW");
        // about 13 microwatts a second: a minute shows, as the seventh decimal of the level does
        assert_eq!(shown(60.0), "51.99999922 kW");
        assert!(shown(1.0) < shown(0.0) && shown(600.0) < shown(60.0));
        // eleven days and one half-life on
        assert_eq!(shown(11.0 * 86_400.0), "51.98762401 kW");
        assert_eq!(shown(RTG_HALF_LIFE_YEARS * 365.25 * 86_400.0), "26.00000000 kW");
        // the level and the output say the same
        let level = format!("{:.7}", rtg_fraction(60.0) * 100.0);
        assert_eq!(level, "99.9999985");
    }

    #[test]
    fn pose_interpolation_takes_the_short_way_round() {
        let a = Pose { t: 0.0, lon: 179.0, lat: 0.0, alt: 0.0, heading: 350.0, pitch: 0.0, roll: 0.0, speed: 0.0, link_up: true };
        let b = Pose { t: 10.0, lon: -179.0, lat: 2.0, alt: 10.0, heading: 10.0, pitch: 4.0, roll: 0.0, speed: 2.0, link_up: false };
        let m = Pose::lerp(&a, &b, 5.0);
        assert!((m.lon.abs() - 180.0).abs() < 1e-9, "{}", m.lon);
        assert!(m.heading < 1.0 || m.heading > 359.0, "{}", m.heading);
        assert!((m.lat - 1.0).abs() < 1e-9 && (m.pitch - 2.0).abs() < 1e-6);
    }
}
