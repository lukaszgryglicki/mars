//! Radio links between the rover and Earth: direct-to-Earth, a single equatorial low-Mars-orbit relay,
//! solar conjunction, light-time delay and link quality.

use crate::astro::*;
use crate::util::*;

pub const RELAY_ALT_KM: f64 = 400.0;
pub const RELAY_MIN_ELEVATION_DEG: f64 = 10.0;
pub const DTE_MIN_ELEVATION_DEG: f64 = 3.0;
/// Earth is lost in the glare of the Sun inside this Sun-Earth-Mars angle.
pub const CONJUNCTION_DEG: f64 = 2.0;
const MARS_MEAN_RADIUS_KM: f64 = 3389.5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkKind {
    None,
    Direct,
    Relay,
}

#[derive(Clone, Copy, Debug)]
pub struct LinkState {
    pub kind: LinkKind,
    pub earth_az_deg: f64,
    pub earth_el_deg: f64,
    pub terrain_mask_deg: f64,
    pub relay_el_deg: f64,
    pub relay_sees_earth: bool,
    pub sep_deg: f64,
    /// Light time rover -> Earth along the active path (the direct one when there is no link), seconds.
    pub owlt_s: f64,
    pub distance_km: f64,
    pub sun_au: f64,
    /// 0 (noise) .. 1 (clean picture).
    pub quality: f32,
    pub rate_kbps: f32,
    pub reason: &'static str,
}

impl LinkState {
    pub fn up(&self) -> bool {
        self.kind != LinkKind::None
    }
}

pub fn relay_radius_km() -> f64 {
    MARS_MEAN_RADIUS_KM + RELAY_ALT_KM
}

pub fn relay_rate_rad_s() -> f64 {
    (MARS_MU_KM3 / relay_radius_km().powi(3)).sqrt()
}

pub fn relay_period_s() -> f64 {
    TAU / relay_rate_rad_s()
}

/// Orbital phase of the relay in the Mars-equator inertial frame.
pub fn relay_phase(et: f64) -> f64 {
    (0.7 + relay_rate_rad_s() * et).rem_euclid(TAU)
}

/// East longitude of the relay's sub-satellite point (degrees, -180..180).
pub fn relay_lon_deg(frame: &MarsFrame) -> f64 {
    wrap180((relay_phase(frame.et) - frame.w) / DEG)
}

fn relay_eq(et: f64) -> V3 {
    let (s, c) = relay_phase(et).sin_cos();
    V3::new(c, s, 0.0) * relay_radius_km()
}

/// Everything about the radio geometry at one instant. `mask` returns the terrain horizon elevation
/// (degrees) towards an azimuth (degrees) as seen from the rover.
pub fn link_state(astro: &Astro, et: f64, lon: f64, lat: f64, alt_m: f64, tau: f32, mask: &dyn Fn(f64) -> f64) -> Option<LinkState> {
    let frame = astro.frame(et);
    let earth = astro.mars_to(BODY_EARTH, et)?;
    let sun_au = astro.sun_distance_au(et)?;
    let enu = enu(lon, lat);
    let r_km = (surface_radius(lat) + alt_m) / 1000.0;
    let rover_bf = enu.u * r_km;
    let rover_icrf = frame.m.transpose().mulv(rover_bf);
    let to_earth = earth - rover_icrf;
    let dist = to_earth.norm();
    let (az, el) = az_el(enu.local(frame.m.mulv(to_earth.unit())));
    let (az_deg, el_deg) = (az / DEG, el / DEG);
    let terrain = mask(az_deg);
    let sep = astro.sep_deg(et)?;
    let conj = sep < CONJUNCTION_DEG;
    let direct_clear = el_deg > DTE_MIN_ELEVATION_DEG.max(terrain + 1.0);

    // the relay satellite
    let sat_eq = relay_eq(et);
    let sat_bf = M3::rz(frame.w).mulv(sat_eq);
    let v = sat_bf - rover_bf;
    let relay_el = (enu.u.dot(v) / v.norm()).clamp(-1.0, 1.0).asin() / DEG;
    let (relay_az, _) = az_el(enu.local(v.unit()));
    let e_eq = frame.eq.mulv(earth.unit());
    let along = sat_eq.dot(e_eq);
    let occulted = along < 0.0 && sat_eq.dot(sat_eq) - along * along < MARS_MEAN_RADIUS_KM * MARS_MEAN_RADIUS_KM;
    let relay_clear = relay_el > RELAY_MIN_ELEVATION_DEG.max(mask(relay_az / DEG) + 1.0);
    let sat_icrf = frame.eq.transpose().mulv(sat_eq);
    let relay_path_km = v.norm() + (earth - sat_icrf).norm();

    // link budget: reference 25 dB at 1 AU, 1/r^2 loss, dust and Sun-noise penalties
    let au = dist / AU_KM;
    let sun_noise = if sep < 8.0 { (8.0 - sep) * 1.6 } else { 0.0 };
    let base_db = 25.0 - 20.0 * au.log10() - 0.9 * tau as f64 - sun_noise;
    let (kind, path_km, db, reason) = if conj {
        (LinkKind::None, dist, base_db, "SOLAR CONJUNCTION")
    } else if direct_clear {
        let low = if el_deg < 12.0 { (12.0 - el_deg) * 0.6 } else { 0.0 };
        (LinkKind::Direct, dist, base_db - low, "")
    } else if relay_clear && !occulted {
        (LinkKind::Relay, relay_path_km, base_db - 6.0 - 20.0 * (v.norm() / 1000.0).log10().max(0.0), "")
    } else if el_deg <= 0.0 {
        (LinkKind::None, dist, base_db, "EARTH BELOW HORIZON, NO RELAY IN VIEW")
    } else if terrain + 1.0 <= DTE_MIN_ELEVATION_DEG {
        (LinkKind::None, dist, base_db, "EARTH TOO LOW, NO RELAY IN VIEW")
    } else {
        (LinkKind::None, dist, base_db, "TERRAIN MASKS EARTH, NO RELAY IN VIEW")
    };
    let quality = ((db - 4.0) / 18.0).clamp(0.0, 1.0) as f32;
    let rate = match kind {
        LinkKind::None => 0.0,
        LinkKind::Direct => 600.0 * 10f64.powf((db - 20.0) / 20.0).clamp(0.1, 2.0) as f32 as f64,
        LinkKind::Relay => 1800.0 * 10f64.powf((db - 14.0) / 20.0).clamp(0.1, 1.5) as f32 as f64,
    } as f32;
    Some(LinkState {
        kind,
        earth_az_deg: az_deg,
        earth_el_deg: el_deg,
        terrain_mask_deg: terrain,
        relay_el_deg: relay_el,
        relay_sees_earth: !occulted,
        sep_deg: sep,
        owlt_s: path_km / C_KM_S,
        distance_km: dist,
        sun_au,
        quality: if kind == LinkKind::None { 0.0 } else { quality.max(0.08) },
        rate_kbps: rate,
        reason,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::*;
    use std::path::PathBuf;

    fn astro() -> Option<Astro> {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("data/spice");
        if !dir.join("de440s.bsp").exists() || !dir.join("mar099s.bsp").exists() {
            eprintln!("skipped: SPICE kernels not downloaded");
            return None;
        }
        Astro::open(&dir).ok()
    }

    #[test]
    fn relay_orbit_period() {
        let p = relay_period_s();
        assert!((7000.0..7200.0).contains(&p), "{}", p);
    }

    #[test]
    fn earth_is_visible_about_half_of_each_sol_and_relay_helps_near_the_equator() {
        let Some(a) = astro() else { return };
        let t0 = unix_from_ymdhms(2021, 3, 10, 0, 0, 0.0);
        let flat = |_az: f64| 0.0;
        for (lat, expect_relay) in [(0.0, true), (45.0, false)] {
            let (mut direct, mut relay, mut none, mut n) = (0, 0, 0, 0);
            for k in 0..(88775 / 60) {
                let et = et_from_unix(t0 + k as f64 * 60.0);
                let s = link_state(&a, et, 77.0, lat, 0.0, 0.5, &flat).unwrap();
                match s.kind {
                    LinkKind::Direct => direct += 1,
                    LinkKind::Relay => relay += 1,
                    LinkKind::None => none += 1,
                }
                n += 1;
            }
            let dfrac = direct as f64 / n as f64;
            assert!((0.3..0.7).contains(&dfrac), "lat {} direct fraction {}", lat, dfrac);
            assert!(none > 0);
            assert_eq!(relay > 0, expect_relay, "lat {} relay {}", lat, relay);
        }
    }

    #[test]
    fn a_ridge_all_round_blocks_the_relay_too_and_a_low_earth_is_named_as_such() {
        let Some(a) = astro() else { return };
        let t0 = unix_from_ymdhms(2021, 3, 10, 0, 0, 0.0);
        let mut relay_moments = 0;
        for k in 0..(88775 / 60) {
            let et = et_from_unix(t0 + k as f64 * 60.0);
            if link_state(&a, et, 77.0, 0.0, 0.0, 0.5, &|_| 0.0).unwrap().kind == LinkKind::Relay {
                relay_moments += 1;
                let walled = link_state(&a, et, 77.0, 0.0, 0.0, 0.5, &|_| 89.5).unwrap();
                assert_eq!(walled.kind, LinkKind::None, "the relay cannot be seen through a ridge, minute {}", k);
            }
        }
        assert!(relay_moments > 5, "{} relay minutes", relay_moments);
        // flat ground at 45 degrees: Earth just above the horizon is "too low", not "masked by terrain"
        let mut low = 0;
        for k in 0..(88775 / 60) {
            let s = link_state(&a, et_from_unix(t0 + k as f64 * 60.0), 77.0, 45.0, 0.0, 0.5, &|_| 0.0).unwrap();
            if s.kind == LinkKind::None && s.earth_el_deg > 0.0 && s.earth_el_deg <= DTE_MIN_ELEVATION_DEG && s.sep_deg > CONJUNCTION_DEG {
                assert_eq!(s.reason, "EARTH TOO LOW, NO RELAY IN VIEW");
                low += 1;
            }
        }
        assert!(low > 3, "{} minutes with Earth low", low);
    }

    #[test]
    fn solar_conjunction_blacks_out_everything() {
        let Some(a) = astro() else { return };
        // Mars solar conjunction of 2021-10-08 (Ls ~ 170)
        let et = et_from_unix(unix_from_ymdhms(2021, 10, 8, 12, 0, 0.0));
        for k in 0..24 {
            let s = link_state(&a, et + k as f64 * 3600.0, 77.0, 0.0, 0.0, 0.5, &|_| 0.0).unwrap();
            assert!(s.sep_deg < 3.0, "{}", s.sep_deg);
            if s.sep_deg < CONJUNCTION_DEG {
                assert_eq!(s.kind, LinkKind::None);
                assert_eq!(s.reason, "SOLAR CONJUNCTION");
            }
        }
        let s = link_state(&a, et, 77.0, 0.0, 0.0, 0.5, &|_| 0.0).unwrap();
        assert!(s.owlt_s > 1100.0 && s.owlt_s < 1400.0, "{}", s.owlt_s);
    }

    #[test]
    fn terrain_mask_can_hide_earth() {
        let Some(a) = astro() else { return };
        let t0 = unix_from_ymdhms(2021, 3, 10, 0, 0, 0.0);
        let mut with_mask_none = 0;
        let mut no_mask_none = 0;
        for k in 0..(88775 / 120) {
            let et = et_from_unix(t0 + k as f64 * 120.0);
            let m = link_state(&a, et, 77.0, 45.0, 0.0, 0.5, &|_| 25.0).unwrap();
            let f = link_state(&a, et, 77.0, 45.0, 0.0, 0.5, &|_| 0.0).unwrap();
            with_mask_none += (m.kind == LinkKind::None) as i32;
            no_mask_none += (f.kind == LinkKind::None) as i32;
        }
        assert!(with_mask_none > no_mask_none);
    }
}
