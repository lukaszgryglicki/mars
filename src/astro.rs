//! Orbital geometry of the Mars system: Mars orientation, Sun/Earth/planets/moons as seen from Mars,
//! solar longitude, Martian clocks and a Darian-style calendar locked to the seasons.

use crate::clock::*;
use crate::spk::{Ephemeris, Spk};
use crate::util::*;
use std::io;
use std::path::{Path, PathBuf};

pub const BODY_SUN: i32 = 10;
pub const BODY_MARS: i32 = 4;
pub const BODY_EARTH: i32 = 399;
pub const BODY_MOON: i32 = 301;
pub const BODY_PHOBOS: i32 = 401;
pub const BODY_DEIMOS: i32 = 402;
pub const BODY_IO: i32 = 501;
pub const BODY_EUROPA: i32 = 502;
pub const BODY_GANYMEDE: i32 = 503;
pub const BODY_CALLISTO: i32 = 504;
pub const BODY_TITAN: i32 = 606;

/// The smaller bodies that the optional kernels have (`Astro::open`): their NAIF code, name, mean radius (km), geometric
/// albedo and colour. With a perfect telescope they are in the sky like the planets: the largest asteroids, the moons of
/// Saturn but Titan, the five large moons of Uranus, Triton, Pluto and Charon.
pub const SMALL_BODIES: [(i32, &str, f64, f64, [f32; 3]); 20] = [
    (2_000_001, "Ceres", 469.7, 0.090, [1.0, 1.0, 1.03]),
    (2_000_002, "Pallas", 256.0, 0.155, [1.0, 0.99, 0.97]),
    (2_000_003, "Juno", 123.0, 0.238, [1.0, 0.95, 0.88]),
    (2_000_004, "Vesta", 262.7, 0.423, [1.0, 0.95, 0.88]),
    (2_000_010, "Hygiea", 216.5, 0.072, [1.0, 0.99, 0.98]),
    (601, "Mimas", 198.2, 0.962, [1.0, 0.99, 0.97]),
    (602, "Enceladus", 252.1, 1.375, [0.97, 0.99, 1.0]),
    (603, "Tethys", 531.0, 1.229, [1.0, 0.99, 0.97]),
    (604, "Dione", 561.4, 0.998, [1.0, 0.99, 0.97]),
    (605, "Rhea", 763.5, 0.949, [1.0, 0.99, 0.97]),
    (608, "Iapetus", 734.5, 0.250, [1.0, 0.90, 0.78]),
    (609, "Phoebe", 106.5, 0.081, [1.0, 0.97, 0.94]),
    (701, "Ariel", 578.9, 0.530, [1.0, 0.99, 0.97]),
    (702, "Umbriel", 584.7, 0.260, [1.0, 0.99, 0.97]),
    (703, "Titania", 788.9, 0.350, [1.0, 0.98, 0.96]),
    (704, "Oberon", 761.4, 0.310, [1.0, 0.97, 0.94]),
    (705, "Miranda", 235.8, 0.320, [1.0, 0.99, 0.98]),
    (801, "Triton", 1352.6, 0.720, [1.0, 0.92, 0.84]),
    (999, "Pluto", 1188.3, 0.520, [1.0, 0.85, 0.70]),
    (901, "Charon", 606.0, 0.380, [1.0, 0.97, 0.94]),
];

/// The optional kernels of the smaller bodies; each that is there and whole adds its bodies to the sky.
const SMALL_KERNELS: [&str; 4] = ["plu060.bsp", "ura184_part-3.bsp", "nep097.bsp", "codes_300ast_20100725.bsp"];

/// Equatorial / polar radii of Mars (m), used for the surface radius at a latitude.
pub const MARS_A: f64 = 3_396_190.0;
pub const MARS_B: f64 = 3_376_200.0;
pub const MARS_MU_KM3: f64 = 42_828.375_816;
/// How far Mars turns in a day of 86400 s (the rotation rate of the body-fixed frame).
pub const MARS_ROT_DEG_PER_DAY: f64 = 350.891_982_26;

pub struct Astro {
    pub eph: Ephemeris,
    /// The gravity field of Mars (`gravity::FILE` beside the kernels' folder; the built-in one of degree 2 without it).
    pub gravity: crate::gravity::Field,
}

/// Orientation of Mars at one instant (IAU 2000/2006 linear model).
#[derive(Clone, Copy, Debug)]
pub struct MarsFrame {
    pub et: f64,
    /// ICRF -> body-fixed rotation.
    pub m: M3,
    /// ICRF -> inertial frame whose Z is the Mars pole and X the node (no spin).
    pub eq: M3,
    pub ra: f64,
    pub dec: f64,
    /// Prime meridian angle W (rad).
    pub w: f64,
}

/// East/north/up unit vectors of a surface point in the body-fixed frame.
#[derive(Clone, Copy, Debug)]
pub struct Enu {
    pub e: V3,
    pub n: V3,
    pub u: V3,
}

pub fn enu(lon_deg: f64, lat_deg: f64) -> Enu {
    let (lo, la) = (lon_deg * DEG, lat_deg * DEG);
    let (sl, cl) = lo.sin_cos();
    let (sp, cp) = la.sin_cos();
    Enu {
        e: V3::new(-sl, cl, 0.0),
        n: V3::new(-sp * cl, -sp * sl, cp),
        u: V3::new(cp * cl, cp * sl, sp),
    }
}

impl Enu {
    /// Body-fixed vector -> (east, north, up) components.
    pub fn local(&self, v: V3) -> V3 {
        V3::new(v.dot(self.e), v.dot(self.n), v.dot(self.u))
    }

    /// The same point with its horizontal axes turned to those of a map grid whose north lies at true azimuth `grid`
    /// (radians clockwise from north): the components of a vector then are east, north and up of the grid.
    pub fn rotated(&self, grid: f64) -> Enu {
        let (s, c) = grid.sin_cos();
        Enu { e: self.e * c - self.n * s, n: self.n * c + self.e * s, u: self.u }
    }
}

/// (east, north, up) components of a true local vector turned to the axes of a grid (see `Enu::rotated`).
pub fn to_grid(v: V3, grid: f64) -> V3 {
    let (s, c) = grid.sin_cos();
    V3::new(v.x * c - v.y * s, v.y * c + v.x * s, v.z)
}

/// Azimuth (radians from north through east, 0..2pi) and elevation (radians) of a local vector.
pub fn az_el(l: V3) -> (f64, f64) {
    let h = (l.x * l.x + l.y * l.y).sqrt();
    let mut az = l.x.atan2(l.y);
    if az < 0.0 {
        az += TAU;
    }
    (az, l.z.atan2(h))
}

/// Planetocentric radius (m) of the reference ellipsoid at a planetocentric latitude.
pub fn surface_radius(lat_deg: f64) -> f64 {
    let (s, c) = (lat_deg * DEG).sin_cos();
    MARS_A * MARS_B / ((MARS_B * c).powi(2) + (MARS_A * s).powi(2)).sqrt()
}

#[derive(Clone, Debug)]
pub struct BodyState {
    pub id: i32,
    pub name: &'static str,
    /// Mars -> body, ICRF, km.
    pub vec: V3,
    pub dist_km: f64,
    pub mag: f32,
    /// Angle Sun-body-Mars in degrees (0 = fully lit as seen from Mars).
    pub phase_deg: f32,
    pub radius_km: f64,
}

#[derive(Clone, Debug)]
pub struct Snapshot {
    pub et: f64,
    pub frame: MarsFrame,
    /// Mars -> Sun, ICRF, km.
    pub sun: V3,
    pub earth: V3,
    pub planets: Vec<BodyState>,
    pub phobos: BodyState,
    pub deimos: BodyState,
}

impl Astro {
    pub fn open(spice_dir: &Path) -> io::Result<Astro> {
        let a = spice_dir.join("de440s.bsp");
        let b = spice_dir.join("mar099s.bsp");
        // the large moons of Jupiter and Saturn and the smaller bodies have kernels of their own; one that is not there or is
        // damaged leaves its bodies out of the sky and nothing else. The kernels of the smaller bodies go first: where they have
        // a body of the game's kernels too (the Sun, the Earth, a barycentre), the game's one is taken, as before
        let usable = |f: &&str| -> Option<PathBuf> {
            let p = spice_dir.join(f);
            if !p.is_file() {
                return None;
            }
            match Spk::open(&p) {
                Ok(_) => Some(p),
                Err(e) => {
                    eprintln!("note: {}: its bodies are left out of the sky", e);
                    None
                }
            }
        };
        let small: Vec<PathBuf> = SMALL_KERNELS.iter().filter_map(usable).collect();
        let moons: Vec<PathBuf> = ["jup365.bsp", "sat441.bsp"].iter().filter_map(usable).collect();
        let mut files: Vec<&Path> = small.iter().map(|p| p.as_path()).collect();
        files.extend([a.as_path(), b.as_path()]);
        files.extend(moons.iter().map(|p| p.as_path()));
        let gravity = crate::gravity::Field::open(spice_dir.parent().unwrap_or(spice_dir));
        Ok(Astro { eph: Ephemeris::open(&files)?, gravity })
    }

    pub fn frame(&self, et: f64) -> MarsFrame {
        let d = et / 86_400.0;
        let t = d / 36_525.0;
        let ra = (317.681_43 - 0.1061 * t) * DEG;
        let dec = (52.886_50 - 0.0609 * t) * DEG;
        let w = ((176.630 + MARS_ROT_DEG_PER_DAY * d) % 360.0) * DEG;
        let eq = M3::rx(std::f64::consts::FRAC_PI_2 - dec).mul(&M3::rz(ra + std::f64::consts::FRAC_PI_2));
        MarsFrame {
            et,
            m: M3::rz(w).mul(&eq),
            eq,
            ra,
            dec,
            w,
        }
    }

    /// Mars -> body vector, ICRF, km.
    pub fn mars_to(&self, body: i32, et: f64) -> Option<V3> {
        self.eph.rel_pos(body, BODY_MARS, et)
    }

    pub fn sun_distance_au(&self, et: f64) -> Option<f64> {
        Some(self.mars_to(BODY_SUN, et)?.norm() / AU_KM)
    }

    /// Mars centre - Earth centre distance, km.
    pub fn earth_distance_km(&self, et: f64) -> Option<f64> {
        Some(self.mars_to(BODY_EARTH, et)?.norm())
    }

    /// Angle Sun-Earth-Mars as seen from Earth (the "SEP" angle), degrees.
    pub fn sep_deg(&self, et: f64) -> Option<f64> {
        let sun = self.eph.rel_pos(BODY_SUN, BODY_EARTH, et)?;
        let mars = self.eph.rel_pos(BODY_MARS, BODY_EARTH, et)?;
        Some((sun.unit().dot(mars.unit())).clamp(-1.0, 1.0).acos() / DEG)
    }

    /// Position of a surface point relative to the Mars centre, ICRF, km.
    pub fn surface_icrf(&self, frame: &MarsFrame, lon_deg: f64, lat_deg: f64, alt_m: f64) -> V3 {
        let r = (surface_radius(lat_deg) + alt_m) / 1000.0;
        frame.m.transpose().mulv(enu(lon_deg, lat_deg).u * r)
    }

    /// One-way light time (s) between a surface point and Earth's centre.
    pub fn owlt_s(&self, et: f64, lon_deg: f64, lat_deg: f64, alt_m: f64) -> Option<f64> {
        let earth = self.mars_to(BODY_EARTH, et)?;
        let p = self.surface_icrf(&self.frame(et), lon_deg, lat_deg, alt_m);
        Some((earth - p).norm() / C_KM_S)
    }

    /// Solar longitude Ls in degrees [0, 360).
    pub fn ls_deg(&self, et: f64) -> Option<f64> {
        let p = self.eph.rel_pos(BODY_MARS, BODY_SUN, et)?;
        let p2 = self.eph.rel_pos(BODY_MARS, BODY_SUN, et + 60.0)?;
        let p1 = self.eph.rel_pos(BODY_MARS, BODY_SUN, et - 60.0)?;
        let v = (p2 - p1) * (1.0 / 120.0);
        let eq = self.frame(et).eq;
        let r = eq.mulv(p);
        let n = r.cross(eq.mulv(v)).unit();
        let e1 = -(V3::new(0.0, 0.0, 1.0).cross(n)).unit();
        let e2 = n.cross(e1);
        let rh = r.unit();
        Some(wrap360(rh.dot(e2).atan2(rh.dot(e1)) / DEG))
    }

    /// Instant (ET) of the last Ls = 0 crossing at or before `et`.
    pub fn year_start_et(&self, et: f64) -> Option<f64> {
        let ls = self.ls_deg(et)?;
        let mut t = et - ls / 360.0 * 686.97 * 86_400.0;
        for _ in 0..8 {
            let l0 = self.ls_deg(t)?;
            let l1 = self.ls_deg(t + 86_400.0)?;
            let rate = wrap180(l1 - l0).max(0.1);
            let err = wrap180(l0);
            t -= err / rate * 86_400.0;
            if err.abs() < 1e-6 {
                break;
            }
        }
        Some(t)
    }

    pub fn snapshot(&self, et: f64) -> Option<Snapshot> {
        let frame = self.frame(et);
        let sun = self.mars_to(BODY_SUN, et)?;
        let earth = self.mars_to(BODY_EARTH, et)?;
        let mut planets = Vec::new();
        for (id, name, radius) in [
            (BODY_EARTH, "Earth", 6371.0),
            (BODY_MOON, "Moon", 1737.4),
            (199, "Mercury", 2439.7),
            (299, "Venus", 6051.8),
            (5, "Jupiter", 69_911.0),
            (6, "Saturn", 58_232.0),
        ] {
            let v = self.mars_to(id, et)?;
            planets.push(self.body_state(id, name, radius, v, sun));
        }
        // the outer planets and the large moons of Jupiter and Saturn: what the sky has of them never stops the rest
        for (id, name, radius) in [
            (7, "Uranus", 25_362.0),
            (8, "Neptune", 24_622.0),
            (BODY_IO, "Io", 1821.6),
            (BODY_EUROPA, "Europa", 1560.8),
            (BODY_GANYMEDE, "Ganymede", 2634.1),
            (BODY_CALLISTO, "Callisto", 2410.3),
            (BODY_TITAN, "Titan", 2575.0),
        ] {
            if let Some(v) = self.mars_to(id, et) {
                planets.push(self.body_state(id, name, radius, v, sun));
            }
        }
        for &(id, name, radius, _, _) in &SMALL_BODIES {
            if let Some(v) = self.mars_to(id, et) {
                planets.push(self.body_state(id, name, radius, v, sun));
            }
        }
        let ph = self.moon_pos(BODY_PHOBOS, et)?;
        let de = self.moon_pos(BODY_DEIMOS, et)?;
        Some(Snapshot {
            et,
            frame,
            sun,
            earth,
            planets,
            phobos: self.body_state(BODY_PHOBOS, "Phobos", 11.1, ph, sun),
            deimos: self.body_state(BODY_DEIMOS, "Deimos", 6.2, de, sun),
        })
    }

    /// Mars -> Phobos or Deimos. The moons' kernel covers 1995-2050 only; for a game start outside it the moon is put
    /// on a circular equatorial orbit with its mean motion, in phase with the kernel's nearest covered moment.
    fn moon_pos(&self, id: i32, et: f64) -> Option<V3> {
        if let Some(v) = self.mars_to(id, et) {
            return Some(v);
        }
        // semi-major axis (km) and mean motion (degrees per day)
        let (a, n) = match id {
            BODY_PHOBOS => (9_376.0, 1_128.844_5),
            BODY_DEIMOS => (23_463.2, 285.161_8),
            _ => return None,
        };
        let (lo, hi) = self.eph.coverage(id)?;
        let edge = if et < lo { lo } else { hi };
        let p = self.frame(edge).eq.mulv(self.mars_to(id, edge)?);
        let lon = p.y.atan2(p.x) + n * DEG / 86_400.0 * (et - edge);
        let (s, c) = lon.sin_cos();
        Some(self.frame(et).eq.transpose().mulv(V3::new(a * c, a * s, 0.0)))
    }

    fn body_state(&self, id: i32, name: &'static str, radius_km: f64, v: V3, sun: V3) -> BodyState {
        let dist = v.norm();
        // phase angle at the body: Sun - body - Mars
        let to_sun = sun - v;
        let to_mars = -v;
        let phase = to_sun.unit().dot(to_mars.unit()).clamp(-1.0, 1.0).acos() / DEG;
        // heliocentric distance of the body (AU)
        let r_helio = to_sun.norm() / AU_KM;
        let delta = dist / AU_KM;
        let lg = 5.0 * (r_helio * delta).max(1e-9).log10();
        let i = phase;
        let mag = match id {
            299 => -4.384 - 1.044e-3 * i + 3.687e-4 * i * i - 2.814e-6 * i.powi(3) + 8.938e-9 * i.powi(4) + lg,
            199 => -0.613 + 6.328e-2 * i - 1.6336e-3 * i * i + 3.3644e-5 * i.powi(3) - 3.4265e-7 * i.powi(4) + 1.6893e-9 * i.powi(5) - 3.0334e-12 * i.powi(6) + lg,
            BODY_EARTH => -3.99 - 1.060e-3 * i + 2.054e-4 * i * i + lg,
            BODY_MOON => 0.28 + 0.0215 * i + lg,
            5 => -9.395 - 3.7e-4 * i + 6.16e-4 * i * i + lg,
            6 => -9.0 + 0.044 * i + lg,
            7 => -7.19 + lg,
            8 => -6.87 + lg,
            // the moons of the giants shine by their own geometric albedo, at their own distance from the Sun
            BODY_IO => diffuse_mag(r_helio, 0.63, radius_km, dist, phase),
            BODY_EUROPA => diffuse_mag(r_helio, 0.67, radius_km, dist, phase),
            BODY_GANYMEDE => diffuse_mag(r_helio, 0.43, radius_km, dist, phase),
            BODY_CALLISTO => diffuse_mag(r_helio, 0.17, radius_km, dist, phase),
            BODY_TITAN => diffuse_mag(r_helio, 0.22, radius_km, dist, phase),
            BODY_PHOBOS => diffuse_mag(sun.norm() / AU_KM, 0.071, radius_km, dist, phase),
            BODY_DEIMOS => diffuse_mag(sun.norm() / AU_KM, 0.068, radius_km, dist, phase),
            // the smaller bodies by their geometric albedo too
            _ => diffuse_mag(r_helio, SMALL_BODIES.iter().find(|b| b.0 == id).map_or(0.1, |b| b.3), radius_km, dist, phase),
        };
        BodyState {
            id,
            name,
            vec: v,
            dist_km: dist,
            mag: mag as f32,
            phase_deg: phase as f32,
            radius_km,
        }
    }
}

/// Apparent magnitude of a Lambertian sphere lit by the Sun.
pub fn diffuse_mag(sun_au: f64, albedo: f64, radius_km: f64, dist_km: f64, phase_deg: f64) -> f64 {
    let i = phase_deg * DEG;
    let phi = (i.sin() + (std::f64::consts::PI - i) * i.cos()) / std::f64::consts::PI;
    -26.74 + 5.0 * sun_au.log10() - 2.5 * (albedo * (radius_km / dist_km).powi(2) * phi.max(1e-6)).log10()
}

impl Snapshot {
    /// Unit direction (east, north, up) of an ICRF vector for a surface point.
    pub fn local_dir(&self, v: V3, enu: &Enu) -> V3 {
        enu.local(self.frame.m.mulv(v)).unit()
    }

    /// Is the body inside the (cylindrical) shadow of Mars?
    pub fn in_mars_shadow(&self, body: &BodyState) -> bool {
        let s = self.sun.unit();
        let along = body.vec.dot(s);
        if along >= 0.0 {
            return false;
        }
        (body.vec - s * along).norm() < MARS_A / 1000.0
    }
}

// ---------------------------------------------------------------------------------------------
// clocks and calendar

/// Mars Sol Date (Allison & McEwen): fractional sols, continuous.
pub fn msd(unix: f64) -> f64 {
    (jd_tt_from_unix(unix) - 2_451_549.5) / 1.027_491_251_7 + 44_796.0 - 0.000_962_6
}

/// Coordinated Mars Time (mean solar time at the prime meridian), hours.
pub fn mtc_hours(unix: f64) -> f64 {
    24.0 * msd(unix).rem_euclid(1.0)
}

/// Local mean solar time in hours for an east longitude.
pub fn lmst_hours(unix: f64, lon_east_deg: f64) -> f64 {
    (mtc_hours(unix) + lon_east_deg / 15.0).rem_euclid(24.0)
}

/// Local true solar time in hours from the body-fixed Sun vector.
pub fn ltst_hours(sun_bf: V3, lon_east_deg: f64) -> f64 {
    local_hours(sun_bf.y.atan2(sun_bf.x) / DEG, lon_east_deg)
}

pub(crate) fn local_hours(lon_ss: f64, lon_east_deg: f64) -> f64 {
    let h = 12.0 + wrap180(lon_east_deg - lon_ss) / 15.0;
    if h < 24.0 { h } else { h.rem_euclid(24.0) }
}

/// Mars time zone: whole hours from MTC.
pub fn time_zone(lon_east_deg: f64) -> i32 {
    (wrap180(lon_east_deg) / 15.0).round() as i32
}

pub const MONTHS: [&str; 24] = [
    "Sagittarius",
    "Dhanus",
    "Capricornus",
    "Makara",
    "Aquarius",
    "Khumba",
    "Pisces",
    "Mina",
    "Aries",
    "Mesha",
    "Taurus",
    "Rishabha",
    "Gemini",
    "Mithuna",
    "Cancer",
    "Karka",
    "Leo",
    "Simha",
    "Virgo",
    "Kanya",
    "Libra",
    "Tula",
    "Scorpius",
    "Vrishika",
];

#[derive(Clone, Debug, PartialEq)]
pub struct MarsDate {
    pub year: i32,
    pub month: usize,
    pub month_name: &'static str,
    pub sol: u32,
    pub sol_of_year: u32,
    pub ls: f64,
    pub zone: i32,
    pub zone_hours: f64,
}

/// Mars Year number (Clancy: MY 1 began on 1955-04-11) for the year starting at `start_et`.
fn mars_year_number(start_et: f64) -> i32 {
    let my1 = et_from_unix(unix_from_ymdhms(1955, 4, 11, 0, 0, 0.0));
    ((start_et - my1) / (686.9726 * 86_400.0)).round() as i32 + 1
}

pub fn month_and_sol(sol_of_year: u32) -> (usize, u32) {
    let mut left = sol_of_year;
    for m in 0..24usize {
        let len = if m % 6 == 5 { 27 } else { 28 };
        if left < len || m == 23 {
            // a year can run a sol past the 668 of the calendar: the last month then keeps its 28th sol
            return (m, (left + 1).min(28));
        }
        left -= len;
    }
    (23, 28)
}

impl Astro {
    /// Darian-style date in the time zone of `lon_east_deg`; the year starts at Ls = 0.
    pub fn mars_date(&self, unix: f64, lon_east_deg: f64) -> Option<MarsDate> {
        let et = et_from_unix(unix);
        let zone = time_zone(lon_east_deg);
        let start_et = self.year_start_et(et)?;
        let start_unix = unix_from_et(start_et);
        let z = zone as f64 / 24.0;
        let s0 = (msd(start_unix) + z).floor();
        let now = (msd(unix) + z).floor();
        let soy = (now - s0).max(0.0) as u32;
        let (mi, sol) = month_and_sol(soy);
        Some(MarsDate {
            year: mars_year_number(start_et),
            month: mi + 1,
            month_name: MONTHS[mi],
            sol,
            sol_of_year: soy + 1,
            ls: self.ls_deg(et)?,
            zone,
            zone_hours: (mtc_hours(unix) + zone as f64).rem_euclid(24.0),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn astro() -> Option<Astro> {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("data/spice");
        if !dir.join("de440s.bsp").exists() || !dir.join("mar099s.bsp").exists() {
            eprintln!("skipped: SPICE kernels not downloaded");
            return None;
        }
        Some(Astro::open(&dir).unwrap_or_else(|e| panic!("the SPICE kernels in {} do not open: {}", dir.display(), e)))
    }

    fn et(y: i32, mo: u32, d: u32, h: u32, mi: u32) -> f64 {
        et_from_unix(unix_from_ymdhms(y, mo, d, h, mi, 0.0))
    }

    #[test]
    fn a_turned_grid_sees_the_sky_turned_the_other_way() {
        let t = enu(20.0, 40.0);
        let v = t.e * 0.6 + t.n * 0.8 + t.u * 0.3;
        let (az, el) = az_el(t.local(v));
        // a grid whose north lies 30 degrees east of true north sees a direction 30 degrees further to the west of its north
        let grid = 30.0 * DEG;
        let (gaz, gel) = az_el(t.rotated(grid).local(v));
        assert!((wrap180((az - gaz) / DEG) - 30.0).abs() < 1e-9 && (el - gel).abs() < 1e-12, "{} {} -> {} {}", az / DEG, el / DEG, gaz / DEG, gel / DEG);
        let (a, b) = (to_grid(t.local(v), grid), t.rotated(grid).local(v));
        assert!((a - b).norm() < 1e-12, "turning the vector or the axes is the same");
        assert!((to_grid(t.local(v), 0.0) - t.local(v)).norm() < 1e-15);
        assert!((to_grid(t.local(v), 2.0).norm() - t.local(v).norm()).abs() < 1e-12, "a turn keeps lengths");
    }

    #[test]
    fn pole_maps_to_z() {
        let a = match astro() {
            Some(a) => a,
            None => return,
        };
        let f = a.frame(et(2021, 2, 18, 20, 55));
        let p = V3::new(f.dec.cos() * f.ra.cos(), f.dec.cos() * f.ra.sin(), f.dec.sin());
        let q = f.m.mulv(p);
        assert!(q.x.abs() < 1e-12 && q.y.abs() < 1e-12 && (q.z - 1.0).abs() < 1e-12);
    }

    #[test]
    fn solar_longitude_at_landings() {
        let a = match astro() {
            Some(a) => a,
            None => return,
        };
        // Perseverance 2021-02-18 20:55 UTC: Ls 5.2; Curiosity 2012-08-06 05:17 UTC: Ls 150.7; InSight 2018-11-26 19:54: Ls 295
        for (t, want) in [
            (et(2021, 2, 18, 20, 55), 5.2),
            (et(2012, 8, 6, 5, 17), 150.7),
            (et(2018, 11, 26, 19, 54), 295.0),
        ] {
            let ls = a.ls_deg(t).unwrap();
            assert!(wrap180(ls - want).abs() < 0.7, "ls {} want {}", ls, want);
        }
    }

    #[test]
    fn mars_year_and_calendar() {
        let a = match astro() {
            Some(a) => a,
            None => return,
        };
        let t = unix_from_ymdhms(2021, 2, 18, 20, 55, 0.0);
        let d = a.mars_date(t, 77.45).unwrap();
        assert_eq!(d.year, 36);
        assert_eq!(d.month, 1);
        assert_eq!(d.month_name, "Sagittarius");
        assert!(d.sol >= 1 && d.sol <= 28);
        let t2 = unix_from_ymdhms(2018, 11, 26, 19, 54, 0.0);
        assert_eq!(a.mars_date(t2, 135.6).unwrap().year, 34);
        assert_eq!(month_and_sol(0), (0, 1));
        assert_eq!(month_and_sol(27), (0, 28));
        assert_eq!(month_and_sol(28), (1, 1));
        assert_eq!(month_and_sol(667), (23, 27));
        assert_eq!(month_and_sol(668), (23, 28));
    }

    #[test]
    fn local_solar_time_matches_landing_times() {
        let a = match astro() {
            Some(a) => a,
            None => return,
        };
        // Perseverance touched down at about 15:55 local mean solar time in Jezero (77.45 E)
        let t = unix_from_ymdhms(2021, 2, 18, 20, 55, 0.0);
        let lmst = lmst_hours(t, 77.45);
        assert!((lmst - 15.9).abs() < 0.3, "lmst {}", lmst);
        let snap = a.snapshot(et_from_unix(t)).unwrap();
        let sun_bf = snap.frame.m.mulv(snap.sun);
        let ltst = ltst_hours(sun_bf, 77.45);
        assert!((ltst - lmst).abs() < 0.8, "ltst {} lmst {}", ltst, lmst);
        // Curiosity at Gale (137.44 E), 2012-08-06 05:17 UTC, mid-afternoon
        let t = unix_from_ymdhms(2012, 8, 6, 5, 17, 0.0);
        let l = lmst_hours(t, 137.44);
        assert!((l - 14.9).abs() < 0.5, "lmst {}", l);
    }

    #[test]
    fn light_time_range() {
        let a = match astro() {
            Some(a) => a,
            None => return,
        };
        let mut lo = f64::MAX;
        let mut hi = 0.0f64;
        for y in 2000..2027 {
            for m in [1u32, 4, 7, 10] {
                let o = a.owlt_s(et(y, m, 1, 0, 0), 77.45, 18.4, 0.0).unwrap();
                lo = lo.min(o);
                hi = hi.max(o);
            }
        }
        assert!((150.0..250.0).contains(&lo), "{}", lo);
        assert!((1200.0..1400.0).contains(&hi), "{}", hi);
    }

    #[test]
    fn snapshot_has_moons_in_sensible_places() {
        let a = match astro() {
            Some(a) => a,
            None => return,
        };
        let s = a.snapshot(et(2021, 2, 18, 20, 55)).unwrap();
        assert!((9300.0..9500.0).contains(&s.phobos.dist_km));
        assert!(s.planets.iter().any(|p| p.name == "Earth" && p.mag < 0.0));
        let up = s.sun.unit();
        assert!((up.norm() - 1.0).abs() < 1e-12);
    }

    #[test]
    fn the_planets_keep_a_sensible_magnitude_at_every_phase() {
        let Some(a) = astro() else { return };
        let mut wide = 0;
        for k in 0..800 {
            let s = a.snapshot(et(2020, 1, 1, 0, 0) + k as f64 * 5.0 * 86_400.0).unwrap();
            for p in s.planets.iter().filter(|p| !SMALL_BODIES.iter().any(|b| b.0 == p.id)) {
                assert!((-6.0..9.5).contains(&p.mag), "{} {:+.1} at phase {:.0} degrees", p.name, p.mag, p.phase_deg);
                wide += (p.name == "Mercury" && p.phase_deg > 90.0) as i32;
            }
        }
        assert!(wide > 50, "Mercury is more than half lit as seen from Mars on {} of 800 samples", wide);
    }

    #[test]
    fn the_outer_planets_and_the_large_moons_of_the_giants_are_where_their_kernels_put_them() {
        let Some(a) = astro() else { return };
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("data/spice");
        if !dir.join("jup365.bsp").exists() || !dir.join("sat441.bsp").exists() {
            eprintln!("skipped: the kernels of the moons of Jupiter and Saturn are not downloaded");
            return;
        }
        let s = a.snapshot(et(2026, 12, 23, 12, 0)).unwrap();
        let find = |name: &str| s.planets.iter().find(|p| p.name == name).unwrap_or_else(|| panic!("{} is in the sky model", name));
        // the moons orbit their planet: Io at 421 700 km, Callisto at 1 883 000 km, Titan at 1 222 000 km
        for (moon, planet, within_km) in [("Io", "Jupiter", 450_000.0), ("Europa", "Jupiter", 700_000.0), ("Ganymede", "Jupiter", 1_100_000.0), ("Callisto", "Jupiter", 1_900_000.0), ("Titan", "Saturn", 1_250_000.0)] {
            let (m, p) = (find(moon), find(planet));
            let apart = (m.vec - p.vec).norm();
            assert!(apart < within_km && apart > 0.2 * within_km, "{} is {:.0} km from {}", moon, apart, planet);
            assert!((m.mag as f64) > -2.0 && (m.mag as f64) < 9.5, "{} {:+.1}", moon, m.mag);
        }
        // the moons are in the order of their sizes
        assert!(find("Ganymede").radius_km > find("Callisto").radius_km && find("Callisto").radius_km > find("Io").radius_km);
        for planet in ["Uranus", "Neptune"] {
            let p = find(planet);
            let au = p.dist_km / AU_KM;
            let (lo, hi) = if planet == "Uranus" { (15.0, 22.0) } else { (28.0, 32.0) };
            assert!((lo..hi).contains(&au), "{} is {:.1} AU away", planet, au);
            assert!((5.0..8.5).contains(&p.mag), "{} {:+.1}", planet, p.mag);
        }
    }

    #[test]
    fn the_dwarf_planets_asteroids_and_moons_of_the_outer_planets_are_where_their_kernels_put_them_and_as_bright() {
        let Some(a) = astro() else { return };
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("data/spice");
        if SMALL_KERNELS.iter().chain(&["sat441.bsp"]).any(|f| !dir.join(f).exists()) {
            eprintln!("skipped: the kernels of the smaller bodies are not downloaded");
            return;
        }
        let s = a.snapshot(et(2026, 12, 23, 12, 0)).unwrap();
        let find = |name: &str| s.planets.iter().find(|p| p.name == name).unwrap_or_else(|| panic!("{} is in the sky model", name));
        assert!(SMALL_BODIES.iter().all(|b| s.planets.iter().any(|p| p.id == b.0)), "every smaller body is in the sky");
        // the moons about their planet (semi-major axes: Mimas 185 539 km, Iapetus 3 560 820 km, Miranda 129 900 km, Oberon
        // 583 520 km, Triton 354 759 km, Charon 19 591 km from Pluto)
        for (moon, planet, within_km) in [("Mimas", "Saturn", 190_000.0), ("Iapetus", "Saturn", 3_700_000.0), ("Miranda", "Uranus", 135_000.0), ("Oberon", "Uranus", 600_000.0), ("Triton", "Neptune", 360_000.0), ("Charon", "Pluto", 21_000.0)] {
            let apart = (find(moon).vec - find(planet).vec).norm();
            assert!(apart < within_km && apart > 0.15 * within_km, "{} is {:.0} km from {}", moon, apart, planet);
        }
        // the asteroid belt and the Kuiper belt from Mars; and their brightness (Pluto some 14.5 from the Earth, Vesta
        // brighter than Ceres at its best, Enceladus some 12, Miranda some 16)
        for (name, lo_au, hi_au, lo_mag, hi_mag) in [("Ceres", 0.6, 4.5, 5.0, 10.0), ("Vesta", 0.6, 4.2, 4.0, 9.5), ("Pluto", 32.0, 38.0, 13.5, 15.5), ("Enceladus", 7.0, 11.0, 11.0, 13.0), ("Miranda", 17.0, 22.0, 15.0, 17.5), ("Triton", 28.0, 32.0, 12.5, 14.5)] {
            let p = find(name);
            let au = p.dist_km / AU_KM;
            assert!((lo_au..hi_au).contains(&au), "{} is {:.2} AU away", name, au);
            assert!((lo_mag..hi_mag).contains(&(p.mag as f64)), "{} {:+.2}", name, p.mag);
        }
    }

    #[test]
    fn without_the_kernels_of_the_moons_or_with_a_damaged_one_the_sky_is_the_same_without_those_moons() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("data/spice");
        if !dir.join("de440s.bsp").exists() || !dir.join("mar099s.bsp").exists() {
            eprintln!("skipped: SPICE kernels not downloaded");
            return;
        }
        let scratch = std::env::temp_dir().join(format!("marsrover_kernels_{}", std::process::id()));
        std::fs::create_dir_all(&scratch).unwrap();
        for f in ["de440s.bsp", "mar099s.bsp"] {
            let _ = std::os::unix::fs::symlink(dir.join(f), scratch.join(f));
        }
        let moons = |a: &Astro| a.snapshot(et(2026, 12, 23, 12, 0)).unwrap().planets.iter().filter(|p| ["Io", "Europa", "Ganymede", "Callisto", "Titan"].contains(&p.name)).count();
        let a = Astro::open(&scratch).expect("the two kernels of the game are enough");
        assert_eq!(moons(&a), 0);
        assert!(a.snapshot(et(2026, 12, 23, 12, 0)).unwrap().planets.iter().any(|p| p.name == "Uranus"), "Uranus is in the planetary kernel");
        // a kernel of the moons that is cut short does not stop the game: the moons are left out
        std::fs::write(scratch.join("jup365.bsp"), b"DAF/SPK cut short").unwrap();
        let a = Astro::open(&scratch).expect("a damaged optional kernel is left out");
        assert_eq!(moons(&a), 0);
        assert!(a.snapshot(et(2026, 12, 23, 12, 0)).is_some());
        // so is a damaged kernel of the smaller bodies, beside a whole one: Pluto is left out, Ceres is there
        let asteroids = dir.join("codes_300ast_20100725.bsp");
        if asteroids.exists() {
            let _ = std::os::unix::fs::symlink(&asteroids, scratch.join("codes_300ast_20100725.bsp"));
            std::fs::write(scratch.join("plu060.bsp"), b"DAF/SPK cut short").unwrap();
            let a = Astro::open(&scratch).expect("a damaged optional kernel is left out");
            let s = a.snapshot(et(2026, 12, 23, 12, 0)).unwrap();
            assert!(s.planets.iter().any(|p| p.name == "Ceres") && !s.planets.iter().any(|p| p.name == "Pluto"));
        }
        // a damaged kernel of the game itself is still an error (the link to the real kernel goes first: nothing is written through it)
        std::fs::remove_file(scratch.join("mar099s.bsp")).unwrap();
        std::fs::write(scratch.join("mar099s.bsp"), b"DAF/SPK cut short").unwrap();
        assert!(Astro::open(&scratch).is_err());
        let _ = std::fs::remove_dir_all(&scratch);
    }

    #[test]
    fn the_last_month_never_has_more_than_28_sols() {
        assert_eq!(month_and_sol(0), (0, 1));
        assert_eq!(month_and_sol(27), (0, 28));
        assert_eq!(month_and_sol(28), (1, 1));
        assert_eq!(month_and_sol(667), (23, 27));
        assert_eq!(month_and_sol(668), (23, 28));
        assert_eq!(month_and_sol(669), (23, 28));
        assert_eq!(month_and_sol(700), (23, 28));
    }

    #[test]
    fn the_moons_carry_on_before_the_moon_kernel_starts() {
        let Some(a) = astro() else { return };
        // the Viking era (the kernel starts in 1995) still has a complete sky
        let s = a.snapshot(et(1976, 7, 20, 12, 0)).unwrap();
        assert!((s.phobos.dist_km - 9376.0).abs() < 1.0 && (s.deimos.dist_km - 23_463.2).abs() < 1.0);
        // the circular orbit starts where the kernel starts
        let edge = et(1995, 1, 1, 0, 0);
        for (id, a_km) in [(BODY_PHOBOS, 9376.0), (BODY_DEIMOS, 23_463.2)] {
            let real = a.mars_to(id, edge + 1.0).unwrap();
            let fall = a.moon_pos(id, edge - 1.0).unwrap();
            assert!((real - fall).norm() < 0.025 * a_km, "{} km apart", (real - fall).norm());
        }
        // Phobos goes round at about 1128.8 degrees a day
        let (p0, p1) = (a.moon_pos(BODY_PHOBOS, edge - 1e8).unwrap(), a.moon_pos(BODY_PHOBOS, edge - 1e8 + 600.0).unwrap());
        let angle = p0.unit().dot(p1.unit()).clamp(-1.0, 1.0).acos() / DEG;
        assert!((angle - 7.839).abs() < 0.02, "{} degrees in 10 minutes", angle);
    }
}
