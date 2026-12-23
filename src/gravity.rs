//! The gravity of Mars for the gravimeters of the rover and the orbiters: JPL's MRO120G field (Konopliv et al., PDS
//! Geosciences node; fully normalised spherical harmonics of degree and order 120, from the tracking of MGS, Odyssey, MRO
//! and the landers). Gravity is not the same everywhere: it is weaker on the equator than at the poles (the planet turns
//! and is flattened), weaker high up (Olympus Mons) and stronger over the mass of Tharsis and the buried basins; in orbit it
//! falls off with the square of the distance and goes up and down with the height of an eccentric orbit.
//!
//! The reading is a pure function of where the sensor is (longitude, latitude and height, as stored in a telemetry sample),
//! so a sample's reading can always be worked out again from its position (`telemetry::ch::GRAVITY` is not written to a
//! save: it is computed again when the save is loaded).

use crate::astro::{surface_radius, MARS_ROT_DEG_PER_DAY};
use crate::util::DEG;
use std::path::Path;

/// The coefficients, under the data folder.
pub const FILE: &str = "gravity/jgmro_120g_sha.tab";
/// How fast Mars turns, rad/s.
pub const OMEGA: f64 = MARS_ROT_DEG_PER_DAY * DEG / 86_400.0;
/// The areoid, the reference of the heights of the elevation model, is the level surface (gravity and the turning of Mars
/// together) whose mean radius on the equator is 3396.000 km.
pub const AREOID_EQ_R: f64 = 3_396_000.0;
/// Terms whose (R/r)^n factor is below this add nothing a gravimeter shows (the coefficients beyond degree 2 are below 1e-5).
const CUT: f64 = 1e-9;
/// The latitude is kept this far from a pole (the east-west part of the gradient divides by its cosine).
const POLE_LAT: f64 = 89.9999;

/// Where a gravimeter is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gauge {
    /// At rest on the ground (the rover): it turns with Mars, so it feels gravity and the centrifugal pull of the turning
    /// together, as a gravimeter on Earth does. Its height is above the areoid (the heights of the elevation model).
    Ground,
    /// In orbit (an orbiter): the gravitational pull of Mars at its place, as the tracking of its orbit measures it (an
    /// accelerometer on board falls freely with it and reads nothing). Its height is above the reference ellipsoid.
    Orbit,
}

/// The gravity field of Mars.
pub struct Field {
    /// GM, m^3/s^2.
    gm: f64,
    /// Reference radius of the coefficients, m.
    r: f64,
    nmax: usize,
    /// Fully normalised C and S, at `idx(n, m)`.
    c: Vec<f64>,
    s: Vec<f64>,
    /// Recursion factors of the normalised Legendre functions, at `idx(n, m)`.
    ra: Vec<f64>,
    rb: Vec<f64>,
    /// The potential (gravity and turning together) of the areoid, m^2/s^2.
    w0: f64,
    /// The whole MRO120G field (false: the built-in field of degree 2, used while the file is missing).
    pub full: bool,
}

fn idx(n: usize, m: usize) -> usize {
    n * (n + 1) / 2 + m
}

/// The sums over the orders of one degree at one place: what the potential, its latitude and its longitude derivatives need.
struct Terms {
    /// Per degree n: sum of P(n,m) (C cos m lon + S sin m lon), the same with dP/dlat, and with m P (S cos - C sin).
    v: Vec<f64>,
    dlat: Vec<f64>,
    dlon: Vec<f64>,
    cos_lat: f64,
    sin_lat: f64,
}

/// Gradient of the potential at one place: radial, north and east parts, m/s^2.
#[derive(Clone, Copy, Debug)]
pub struct Pull {
    pub up: f64,
    pub north: f64,
    pub east: f64,
}

impl Pull {
    pub fn magnitude(&self) -> f64 {
        (self.up * self.up + self.north * self.north + self.east * self.east).sqrt()
    }
}

impl Field {
    /// The field of `data/gravity` (`FILE`); the built-in field of degree 2 when it is missing or cannot be read.
    pub fn open(data: &Path) -> Field {
        std::fs::read_to_string(data.join(FILE)).ok().and_then(|t| Field::parse(&t).ok()).unwrap_or_else(Field::builtin)
    }

    /// A SHADR table: the header line (reference radius km, GM km^3/s^2, its error, degree, order, normalisation, ...) and
    /// the rows n, m, C, S, and their errors.
    pub fn parse(text: &str) -> Result<Field, String> {
        let mut lines = text.lines().filter(|l| !l.trim().is_empty());
        let head: Vec<&str> = lines.next().ok_or("empty gravity table")?.split(',').map(str::trim).collect();
        let num = |s: &str| s.parse::<f64>().map_err(|e| format!("gravity table: {}: {}", s, e));
        if head.len() < 6 {
            return Err("gravity table: short header".into());
        }
        let (r_km, gm_km3) = (num(head[0])?, num(head[1])?);
        let nmax = num(head[3])? as usize;
        if !(2..=360).contains(&nmax) || num(head[5])? != 1.0 || !(r_km > 3000.0 && r_km < 4000.0) || !(gm_km3 > 4.0e4 && gm_km3 < 4.5e4) {
            return Err("gravity table: not a normalised field of Mars".into());
        }
        let len = idx(nmax, nmax) + 1;
        let (mut c, mut s) = (vec![0.0; len], vec![0.0; len]);
        let mut rows = 0;
        for l in lines {
            let f: Vec<&str> = l.split(',').map(str::trim).collect();
            if f.len() < 4 {
                return Err(format!("gravity table: bad row {}", l.trim()));
            }
            let (n, m) = (num(f[0])? as usize, num(f[1])? as usize);
            if m > n || n > nmax {
                return Err(format!("gravity table: bad degree/order {} {}", n, m));
            }
            c[idx(n, m)] = num(f[2])?;
            s[idx(n, m)] = num(f[3])?;
            rows += 1;
        }
        if rows < len - 1 {
            return Err(format!("gravity table: {} rows of {}", rows, len - 1));
        }
        Ok(Field::new(gm_km3 * 1e9, r_km * 1000.0, nmax, c, s, true))
    }

    /// The degree-2 part of MRO120G (the flattening and the equatorial bulge of Tharsis), for a data folder without the file.
    pub fn builtin() -> Field {
        let (mut c, mut s) = (vec![0.0; 6], vec![0.0; 6]);
        c[idx(2, 0)] = -0.875_021_227_006_13e-3;
        c[idx(2, 2)] = -0.846_357_328_137_861e-4;
        s[idx(2, 2)] = 0.489_347_945_652_271e-4;
        Field::new(42_828.375_092_358_9e9, 3_396_000.0, 2, c, s, false)
    }

    fn new(gm: f64, r: f64, nmax: usize, mut c: Vec<f64>, s: Vec<f64>, full: bool) -> Field {
        c[0] = 1.0;
        let len = idx(nmax, nmax) + 1;
        let (mut ra, mut rb) = (vec![0.0; len], vec![0.0; len]);
        for m in 0..=nmax {
            for n in m + 2..=nmax {
                let (nf, mf) = (n as f64, m as f64);
                ra[idx(n, m)] = ((2.0 * nf - 1.0) * (2.0 * nf + 1.0) / ((nf - mf) * (nf + mf))).sqrt();
                rb[idx(n, m)] = ((2.0 * nf + 1.0) * (nf + mf - 1.0) * (nf - mf - 1.0) / ((2.0 * nf - 3.0) * (nf - mf) * (nf + mf))).sqrt();
            }
        }
        let mut f = Field { gm, r, nmax, c, s, ra, rb, w0: 0.0, full };
        // the areoid's potential: the mean of that on the equator at its mean radius
        let k = 720;
        f.w0 = (0..k).map(|i| f.potential_turning(&f.terms(0.0, i as f64 * 360.0 / k as f64, nmax), AREOID_EQ_R)).sum::<f64>() / k as f64;
        f
    }

    /// The highest degree that adds anything at radius `r`.
    fn degree_at(&self, r: f64) -> usize {
        let q = (self.r / r).min(1.0);
        if q >= 1.0 - 1e-12 {
            return self.nmax;
        }
        ((CUT.ln() / q.ln()).ceil() as usize).clamp(2, self.nmax)
    }

    fn terms(&self, lat_deg: f64, lon_deg: f64, nmax: usize) -> Terms {
        let phi = lat_deg.clamp(-POLE_LAT, POLE_LAT) * DEG;
        let (t, u) = phi.sin_cos();
        let len = idx(nmax, nmax) + 1;
        let (mut p, mut dp) = (vec![0.0; len], vec![0.0; len]);
        p[0] = 1.0;
        for m in 0..=nmax {
            if m > 0 {
                let f = if m == 1 { 3f64.sqrt() } else { ((2 * m + 1) as f64 / (2 * m) as f64).sqrt() };
                let (pp, dpp) = (p[idx(m - 1, m - 1)], dp[idx(m - 1, m - 1)]);
                p[idx(m, m)] = f * u * pp;
                dp[idx(m, m)] = f * (u * dpp - t * pp);
            }
            if m < nmax {
                let f = ((2 * m + 3) as f64).sqrt();
                let (pm, dpm) = (p[idx(m, m)], dp[idx(m, m)]);
                p[idx(m + 1, m)] = f * t * pm;
                dp[idx(m + 1, m)] = f * (u * pm + t * dpm);
            }
            for n in m + 2..=nmax {
                let (a, b) = (self.ra[idx(n, m)], self.rb[idx(n, m)]);
                let (p1, p2, d1, d2) = (p[idx(n - 1, m)], p[idx(n - 2, m)], dp[idx(n - 1, m)], dp[idx(n - 2, m)]);
                p[idx(n, m)] = a * t * p1 - b * p2;
                dp[idx(n, m)] = a * (u * p1 + t * d1) - b * d2;
            }
        }
        let lam = lon_deg * DEG;
        let (cm, sm): (Vec<f64>, Vec<f64>) = (0..=nmax).map(|m| ((m as f64 * lam).cos(), (m as f64 * lam).sin())).unzip();
        let (mut v, mut dlat, mut dlon) = (vec![0.0; nmax + 1], vec![0.0; nmax + 1], vec![0.0; nmax + 1]);
        for n in 0..=nmax {
            let (mut a, mut d, mut e) = (0.0, 0.0, 0.0);
            for m in 0..=n {
                let k = idx(n, m);
                let (cc, ss) = (self.c[k], self.s[k]);
                let h = cc * cm[m] + ss * sm[m];
                a += p[k] * h;
                d += dp[k] * h;
                e += m as f64 * p[k] * (ss * cm[m] - cc * sm[m]);
            }
            v[n] = a;
            dlat[n] = d;
            dlon[n] = e;
        }
        Terms { v, dlat, dlon, cos_lat: u, sin_lat: t }
    }

    /// The gravitational potential at radius `r` (m^2/s^2) and its gradient.
    fn at(&self, tm: &Terms, r: f64) -> (f64, Pull) {
        let q = self.r / r;
        let (mut v, mut vr, mut vl, mut ve) = (0.0, 0.0, 0.0, 0.0);
        let mut qn = 1.0;
        for n in 0..tm.v.len() {
            v += qn * tm.v[n];
            vr += (n + 1) as f64 * qn * tm.v[n];
            vl += qn * tm.dlat[n];
            ve += qn * tm.dlon[n];
            qn *= q;
        }
        let k = self.gm / r;
        (k * v, Pull { up: -k / r * vr, north: k / r * vl, east: k / r * ve / tm.cos_lat })
    }

    fn potential_turning(&self, tm: &Terms, r: f64) -> f64 {
        let rc = r * tm.cos_lat;
        self.at(tm, r).0 + 0.5 * OMEGA * OMEGA * rc * rc
    }

    /// Radius of the areoid at a place, m.
    pub fn areoid_radius(&self, lat_deg: f64, lon_deg: f64) -> f64 {
        let tm = self.terms(lat_deg, lon_deg, self.nmax);
        self.areoid_with(&tm)
    }

    fn areoid_with(&self, tm: &Terms) -> f64 {
        // from the reference ellipsoid (within a few km of the areoid) by Newton's method on W(r) = W0
        let mut r = surface_radius(tm.sin_lat.asin() / DEG);
        for _ in 0..8 {
            let (v, g) = self.at(tm, r);
            let rc = r * tm.cos_lat;
            let w = v + 0.5 * OMEGA * OMEGA * rc * rc;
            let dw = g.up + OMEGA * OMEGA * r * tm.cos_lat * tm.cos_lat;
            let step = (w - self.w0) / dw;
            r -= step;
            if step.abs() < 1e-4 {
                break;
            }
        }
        r
    }

    /// The pull of gravity and of the turning of Mars together on the ground at a place, `height_m` above the areoid.
    pub fn on_ground(&self, lat_deg: f64, lon_deg: f64, height_m: f64) -> Pull {
        let tm = self.terms(lat_deg, lon_deg, self.nmax);
        let r = self.areoid_with(&tm) + height_m;
        let (_, g) = self.at(&tm, r);
        let w2r = OMEGA * OMEGA * r;
        Pull { up: g.up + w2r * tm.cos_lat * tm.cos_lat, north: g.north - w2r * tm.cos_lat * tm.sin_lat, east: g.east }
    }

    /// The gravitational pull at a place in space, `r` metres from the centre of Mars.
    pub fn in_space(&self, lat_deg: f64, lon_deg: f64, r: f64) -> Pull {
        let tm = self.terms(lat_deg, lon_deg, self.degree_at(r));
        self.at(&tm, r).1
    }

    /// What a gravimeter reads (m/s^2) at a telemetry sample's longitude, latitude and height (its `ALTITUDE` channel).
    pub fn reading(&self, gauge: Gauge, lon: f32, lat: f32, alt: f32) -> f32 {
        let (lon, lat, alt) = (lon as f64, lat as f64, alt as f64);
        if !(lon.is_finite() && lat.is_finite() && alt.is_finite()) {
            return f32::NAN;
        }
        let g = match gauge {
            Gauge::Ground => self.on_ground(lat, lon, alt),
            Gauge::Orbit => self.in_space(lat, lon, surface_radius(lat) + alt),
        };
        g.magnitude() as f32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn field() -> Option<Field> {
        let f = Field::open(&std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("data"));
        if f.full {
            Some(f)
        } else {
            eprintln!("skipped: the MRO120G gravity field is not downloaded (data/{})", FILE);
            None
        }
    }

    #[test]
    fn the_degree_two_field_has_the_textbook_gravity_of_mars_and_its_poles_pull_harder_than_its_equator() {
        let f = Field::builtin();
        // the areoid is 3396 km on the equator on average and some 20 km lower at the poles
        let eq: f64 = (0..36).map(|i| f.areoid_radius(0.0, i as f64 * 10.0)).sum::<f64>() / 36.0;
        assert!((eq - AREOID_EQ_R).abs() < 1.0, "{}", eq);
        let pole = f.areoid_radius(90.0, 0.0);
        assert!((pole - 3_376_000.0).abs() < 2_500.0, "{}", pole);
        let g_eq = f.on_ground(0.0, 0.0, 0.0).magnitude();
        let g_pole = f.on_ground(90.0, 0.0, 0.0).magnitude();
        // normal gravity on Mars: about 3.71 m/s^2 on the equator, 3.73 at the poles
        assert!((3.69..3.72).contains(&g_eq), "{}", g_eq);
        assert!((3.72..3.75).contains(&g_pole) && g_pole > g_eq + 0.02, "{} {}", g_pole, g_eq);
        // in space it is the pull alone, falling off with the square of the distance (and a trace of the flattening)
        let far = f.in_space(10.0, 20.0, 30_000_000.0).magnitude();
        assert!((far / (f.gm / 9e14) - 1.0).abs() < 1e-4, "{}", far);
        // the turning of Mars lifts a little off the equator only
        assert!(f.on_ground(0.0, 0.0, 0.0).magnitude() < f.in_space(0.0, 0.0, f.areoid_radius(0.0, 0.0)).magnitude() - 0.015);
    }

    #[test]
    fn the_legendre_recursion_and_its_derivative_agree_with_the_potential_itself() {
        let f = field().unwrap_or_else(Field::builtin);
        for &(lat, lon) in &[(18.65, -133.8), (-4.59, 137.44), (-89.0, 10.0), (60.0, 300.0)] {
            let r = 3_500_000.0;
            let v = |la: f64, lo: f64, rr: f64| f.at(&f.terms(la, lo, f.nmax), rr).0;
            let (_, g) = f.at(&f.terms(lat, lon, f.nmax), r);
            let h = 1e-4;
            let up = (v(lat, lon, r + 1.0) - v(lat, lon, r - 1.0)) / 2.0;
            let north = (v(lat + h, lon, r) - v(lat - h, lon, r)) / (2.0 * h * DEG * r);
            let east = (v(lat, lon + h, r) - v(lat, lon - h, r)) / (2.0 * h * DEG * r * (lat * DEG).cos());
            assert!((g.up - up).abs() < 1e-7, "{} {} up {} {}", lat, lon, g.up, up);
            assert!((g.north - north).abs() < 1e-5, "{} {} north {} {}", lat, lon, g.north, north);
            assert!((g.east - east).abs() < 1e-5, "{} {} east {} {}", lat, lon, g.east, east);
        }
    }

    #[test]
    fn gravity_on_the_ground_changes_from_place_to_place_and_with_the_height_and_falls_off_in_orbit() {
        let Some(f) = field() else { return };
        assert_eq!(f.nmax, 120);
        let g = |lon: f32, lat: f32, alt: f32| f.reading(Gauge::Ground, lon, lat, alt) as f64;
        let gale = g(137.4417, -4.5895, -4_500.0);
        let olympus = g(-133.8, 18.65, 21_200.0);
        let hellas = g(70.0, -42.4, -7_150.0);
        let north_pole = g(0.0, 89.9, -2_800.0);
        for v in [gale, olympus, hellas, north_pole] {
            assert!((3.60..3.80).contains(&v), "{}", v);
        }
        // the summit of Olympus Mons is 26 km higher than Gale (some 0.057 m/s^2 less), but the mass of the volcano and of
        // Tharsis under it gives back half of that
        assert!(olympus < gale - 0.02 && olympus > gale - 0.045, "{} {}", olympus, gale);
        assert!(hellas > gale && north_pole > gale, "{} {} {}", hellas, north_pole, gale);
        // the rover feels it change as it drives: some 3 parts in a million for 1 m of height, and from place to place
        assert!((g(137.4417, -4.5895, -4_500.0) - g(137.4417, -4.5895, -4_499.0) - 3.3e-6 * 0.9).abs() < 1.5e-6);
        assert!((g(137.4417, -4.5895, -4_500.0) - g(137.5, -4.5895, -4_500.0)).abs() > 1e-6);
        // the low orbiter (about 400 km up) and the far end of the polar orbiter's eccentric orbit
        let lmo = f.reading(Gauge::Orbit, 0.0, 0.0, 400_000.0) as f64;
        assert!((2.95..3.05).contains(&lmo), "{}", lmo);
        let high = f.reading(Gauge::Orbit, 0.0, 80.0, 24_000_000.0) as f64;
        assert!((0.05..0.07).contains(&high), "{}", high);
        // the high field is the point-mass one there but for the flattening (a few parts in 100 000)
        let point = f.gm / (surface_radius(80.0) + 24e6).powi(2);
        assert!((high / point - 1.0).abs() < 1e-4 && high != point, "{} {}", high, point);
        assert!(f.degree_at(surface_radius(80.0) + 24e6) < 15 && f.degree_at(3_396_000.0 + 400_000.0) == 120);
        // a position that is not known reads nothing
        assert!(f.reading(Gauge::Ground, f32::NAN, 0.0, 0.0).is_nan());
    }

    #[test]
    fn a_gravity_table_that_is_damaged_is_refused_and_the_built_in_field_is_used() {
        assert!(Field::parse("").is_err());
        assert!(Field::parse("3396.0, 42828.3, 0.0, 120, 120, 1\n 1, 0, 0, 0, 0, 0\n").is_err(), "rows missing");
        assert!(Field::parse("3396.0, 42828.3, 0.0, 2, 2, 0\n").is_err(), "not normalised");
        let ok = "3396.0, 42828.375092358900, 0.0, 2, 2, 1\n1,0,0,0,0,0\n1,1,0,0,0,0\n2,0,-0.8750212270061300E-03,0,0,0\n2,1,0,0,0,0\n2,2,-0.846357328137861E-04,0.489347945652271E-04,0,0\n";
        let f = Field::parse(ok).unwrap();
        let b = Field::builtin();
        assert_eq!(f.reading(Gauge::Ground, 10.0, 20.0, 30.0), b.reading(Gauge::Ground, 10.0, 20.0, 30.0));
        let none = std::env::temp_dir().join("no-such-mars-data-folder");
        assert!(!Field::open(&none).full);
    }
}
