//! The two relay orbiters as vehicles of their own: the operator looks through them as through the rover, "a rover in orbit"
//! with the same cameras, sensors and charts, but they take no commands and keep to their fixed orbits. This module knows
//! where they are, what their sensors read in space and when their data reach Earth: each has its own way there
//! (`comms::orbiter_link`, through the other orbiter or the rover when Mars hides Earth from it) and keeps what it measures
//! on board while it has none.

use crate::astro::{surface_radius, Astro, BODY_SUN, MARS_A};
use crate::chaos::Chaos;
use crate::clock::et_from_unix;
use crate::comms::{lag_step, orbiter_bf, orbiter_eq, LinkState, Node};
use crate::env::{light_value, radiation_parts, Env, Site, Surface, P_DATUM, SCALE_HEIGHT_M, SOLAR_CONST};
use crate::sim::{Stamped, NEVER};
use crate::telemetry::{rtg_fraction, Pose, Reading, BASE_LOAD_W, NCH};
use crate::util::*;
use crate::world;

/// The orbiters, in the order of `Sim::orbiters`.
pub const ORBITERS: [Node; 2] = [Node::Lmo, Node::Mpo];

/// Above this height the air thins out with the larger scale height of the hot upper atmosphere, metres.
const THERMOSPHERE_M: f64 = 100_000.0;
const THERMOSPHERE_SCALE_M: f64 = 20_000.0;
/// The dose rate of the cosmic rays in open space over that on the ground at the datum: MSL's RAD measured 1.84 mSv a day in
/// cruise and 0.64 on the ground (Zeitlin et al. 2013, Hassler et al. 2014).
const CRUISE_OVER_GROUND: f64 = 1.84 / 0.64;
/// The dose of solar particles in open space over that on the ground at the datum: the air (some 20 g/cm2) stops most of
/// their protons, which are far softer than the cosmic rays. In big events the dose in orbit (Mars Odyssey's MARIE, 2002-2003)
/// rose some hundreds of times while the surface saw a few times the cosmic rays.
pub const SEP_ORBIT_OVER_GROUND: f64 = 30.0;

/// The electric output of an orbiter's own RTG when new, watts. An orbiter carries the rover's cameras, sensors, computers and
/// radio but no drive, so it needs far less than the rover's 52 kW: its RTG is sized to carry its heaviest load (`load_w` in
/// the shadow of Mars: the rover's electronics, its attitude control, its relay amplifier and its heaters) with a 5 % margin
/// after 50 years of decay. Its Pu-238 is as old as the rover's (the same platform, sent together) and decays the same way.
/// The chemical engines that put it on its orbit only fire to keep it there (station keeping, not under the operator's
/// control); they burn propellant, not electric power.
pub fn rtg_new_w(node: Node) -> f64 {
    match node {
        Node::Rover => crate::telemetry::RTG_ELECTRIC_W,
        Node::Lmo => 7_500.0,
        Node::Mpo => 7_200.0,
    }
}

/// The reaction wheels, gyros and star trackers that hold an orbiter's attitude, watts.
pub const ATTITUDE_W: f64 = 250.0;
/// The heaters that keep an orbiter's propellant, engines and electronics warm while it is in the shadow of Mars, watts.
pub const SHADOW_HEATERS_W: f64 = 300.0;

/// The amplifier of an orbiter's relay radio, watts: the polar relay's equipment is less powerful.
fn relay_amplifier_w(node: Node) -> f64 {
    match node {
        Node::Rover => 0.0,
        Node::Lmo => 600.0,
        Node::Mpo => 350.0,
    }
}

/// What an orbiter uses, watts: the rover's electronics, its attitude control and its relay radio, and its heaters in the
/// shadow of Mars.
pub fn load_w(node: Node, sunlit: bool) -> f64 {
    BASE_LOAD_W + ATTITUDE_W + relay_amplifier_w(node) + if sunlit { 0.0 } else { SHADOW_HEATERS_W }
}

/// Where an orbiter is at a moment, as its sensors and cameras need it.
#[derive(Clone, Copy, Debug)]
pub struct Fix {
    /// Body-fixed position (km from the centre of Mars).
    pub pos: V3,
    /// Speed in the inertial frame (km/s).
    pub speed_kms: f64,
    pub lon: f64,
    pub lat: f64,
    /// Height above the reference ellipsoid, metres.
    pub alt_m: f64,
    /// Which way the ground below it moves on, degrees clockwise from north.
    pub heading_deg: f64,
    /// The Sun shines on it (it is not in the shadow of Mars).
    pub sunlit: bool,
    /// Unit vector to the Sun (body-fixed).
    pub sun: V3,
}

/// Which way an orbiter flies at Unix time `unix`: its velocity over the ground below it (body-fixed, so the turning of
/// Mars is taken out) as a compass bearing and an elevation, degrees, in the frame of its camera: the local horizontal at
/// the orbiter, square to the line from the centre of Mars (`astro::enu` at the `Fix`'s longitude and latitude). The
/// elevation is the climb of the orbit, above 0 on the way out from the planet.
pub fn flight_dir(astro: &Astro, unix: f64, node: Node) -> Option<(f64, f64)> {
    let et = et_from_unix(unix);
    let pos = orbiter_bf(&astro.frame(et), node)?;
    let ground = orbiter_bf(&astro.frame(et + 0.5), node)? - orbiter_bf(&astro.frame(et - 0.5), node)?;
    let up = pos.unit();
    let l = crate::astro::enu(up.y.atan2(up.x) / DEG, up.z.clamp(-1.0, 1.0).asin() / DEG).local(ground);
    Some((wrap360(l.x.atan2(l.y) / DEG), l.z.atan2(l.x.hypot(l.y)) / DEG))
}

/// Where an orbiter is at Unix time `unix`.
pub fn fix(astro: &Astro, unix: f64, node: Node) -> Option<Fix> {
    let et = et_from_unix(unix);
    let frame = astro.frame(et);
    let pos = orbiter_bf(&frame, node)?;
    let speed_kms = (orbiter_eq(node, et + 0.5)? - orbiter_eq(node, et - 0.5)?).norm();
    let ground = orbiter_bf(&astro.frame(et + 0.5), node)? - orbiter_bf(&astro.frame(et - 0.5), node)?;
    let up = pos.unit();
    let (lon, lat) = (up.y.atan2(up.x) / DEG, up.z.clamp(-1.0, 1.0).asin() / DEG);
    let e = crate::astro::enu(lon, lat);
    let l = e.local(ground);
    let sun = frame.m.mulv(astro.mars_to(BODY_SUN, et)?).unit();
    let along = pos.dot(sun);
    let sunlit = along >= 0.0 || (pos - sun * along).norm() >= MARS_A / 1000.0;
    Some(Fix { pos, speed_kms, lon, lat, alt_m: pos.norm() * 1000.0 - surface_radius(lat), heading_deg: wrap360(l.x.atan2(l.y) / DEG), sunlit, sun })
}

/// The pressure of the thin upper air at a height (Pa): the scale height of the lower atmosphere up to 100 km, that of the
/// hot thermosphere above. Far below what a gauge on the ground could tell from nothing.
pub fn upper_air_pa(alt_m: f64) -> f64 {
    let low = alt_m.min(THERMOSPHERE_M);
    P_DATUM * (-low / SCALE_HEIGHT_M).exp() * (-(alt_m - THERMOSPHERE_M).max(0.0) / THERMOSPHERE_SCALE_M).exp()
}

/// The share of the sky that Mars fills, seen from `r_km` from its centre: the cosmic rays from there are stopped by it.
pub fn mars_sky_share(r_km: f64) -> f64 {
    let s = (MARS_A / 1000.0 / r_km.max(MARS_A / 1000.0)).min(1.0);
    0.5 * (1.0 - (1.0 - s * s).sqrt())
}

/// What the sensors of an orbiter read at a moment. `below` is the air and the ground under it, `link` its radio link
/// (for the readings of the link), `start_e` the start of the game (the RTG decays from it, like the rover's: the orbiters
/// carry the same platform). The sensors are the rover's, in space: the air is the exosphere (a trace of gas, hot by day),
/// no wind, no dust or cloud around them; the light, the ultraviolet and the cosmic rays come unfiltered, the Sun's only
/// outside the shadow of Mars, and the radiometer reads the ground below.
pub fn reading(astro: &Astro, chaos: &Chaos, unix: f64, node: Node, link: LinkState, start_e: f64) -> Option<Reading> {
    let f = fix(astro, unix, node)?;
    let below = world::atmosphere(astro, chaos, &Site { lon: f.lon, lat: f.lat, alt_m: 0.0 }, 0.0, unix, &Surface::default())?;
    let au = below.sky.sun_au;
    let sun_w = SOLAR_CONST / (au * au);
    let lit = if f.sunlit { 1.0 } else { 0.0 };
    // the exosphere is some 270 K over the day side and 180 K over the night side
    let day = (below.sky.sun_el.sin()).max(0.0);
    let exo_k = 180.0 + 90.0 * day;
    let pressure = upper_air_pa(f.alt_m);
    // what the ground at the datum gets (the planet blocks half of the sky there) over what open space gets
    let (gcr_ground, sep_ground, sep) = radiation_parts(&Site { lon: f.lon, lat: f.lat, alt_m: 0.0 }, P_DATUM, unix, chaos);
    let dose = (gcr_ground * CRUISE_OVER_GROUND + sep_ground * SEP_ORBIT_OVER_GROUND) * (1.0 - mars_sky_share(f.pos.norm()));
    let lux = sun_w * crate::sky::LM_PER_W * lit;
    let env = Env {
        pressure_pa: pressure as f32,
        air_temp_c: (exo_k - 273.15) as f32,
        ground_temp_c: below.env.ground_temp_c,
        tau: 0.0,
        uv_wm2: (110.0 / (au * au) * lit) as f32,
        uv_bc_wm2: (24.4 / (au * au) * lit) as f32,
        dose_usv_h: dose as f32,
        lux: lux as f32,
        lv: light_value(lux.max(1e-6)),
        density: (pressure / (191.0 * exo_k)) as f32,
        sep_event: sep,
        ..Env::default()
    };
    let rtg_frac = rtg_fraction(unix - start_e);
    let pose = Pose { t: unix, lon: f.lon, lat: f.lat, alt: f.alt_m as f32, heading: f.heading_deg as f32, pitch: 0.0, roll: 0.0, speed: (f.speed_kms * 1000.0) as f32, link_up: link.up() };
    Some(Reading {
        t: unix,
        pose,
        env,
        sky: crate::env::SkyState { moon_lux: 0.0, ..below.sky },
        link,
        earth_km: link.distance_km,
        slope_deg: 0.0,
        use_w: load_w(node, f.sunlit),
        rtg_w: rtg_new_w(node) * rtg_frac,
        rtg_frac,
        health: 100.0,
        odometer: 0.0,
        gravity: crate::telemetry::gravity_at(&astro.gravity, crate::gravity::Gauge::Orbit, &pose),
    })
}

/// What Earth has of an orbiter: its sensor history, stamped with the Earth time each sample arrives, and its radio link.
#[derive(Clone, Debug)]
pub struct OrbiterLog {
    pub node: Node,
    pub history: Vec<Stamped<[f32; NCH]>>,
    /// The first sample still kept on board (no way to Earth when it was taken).
    pub unsent: usize,
    /// The link as of the last time it was worked out (`link_t`); `link.delay_s` follows `lag_goal` slowly, as the rover's.
    pub link: LinkState,
    pub link_t: f64,
    pub lag_goal: f64,
    pub next_sample_t: f64,
}

impl OrbiterLog {
    pub fn new(node: Node, link: LinkState, t: f64, next_sample_t: f64) -> OrbiterLog {
        OrbiterLog { node, history: Vec::new(), unsent: 0, link, link_t: t, lag_goal: link.delay_s, next_sample_t }
    }

    /// Takes a new link (worked out at `t`); data kept on board go down as soon as there is a way. The delay of the relays
    /// on the way builds up slowly (see `comms::lag_step`).
    pub fn set_link(&mut self, ls: LinkState, t: f64) {
        self.lag_goal = ls.delay_s;
        self.link = LinkState { owlt_s: ls.owlt_s - ls.delay_s + self.link.delay_s, delay_s: self.link.delay_s, ..ls };
        self.link_t = t;
        self.flush(t);
    }

    /// Sends what was kept on board while there was no way to Earth, at `t`, if there is one now.
    pub fn flush(&mut self, t: f64) {
        if self.link.up() && self.unsent < self.history.len() {
            let known = t + self.link.owlt_s;
            for s in &mut self.history[self.unsent..] {
                if !s.known.is_finite() {
                    s.known = known;
                }
            }
            self.unsent = self.history.len();
        }
    }

    pub fn step_lag(&mut self, dt: f64) {
        let lag = lag_step(self.link.delay_s, self.lag_goal, dt);
        self.link.owlt_s += lag - self.link.delay_s;
        self.link.delay_s = lag;
    }

    pub fn push(&mut self, t: f64, v: [f32; NCH]) {
        let idx = self.history.len();
        let known = if self.link.up() { t + self.link.owlt_s } else { NEVER };
        self.history.push(Stamped { t, known, v });
        if known.is_finite() && self.unsent == idx {
            self.unsent = idx + 1;
        }
    }

    /// The samples that have reached Earth by Earth time `earth`.
    pub fn visible(&self, earth: f64) -> &[Stamped<[f32; NCH]>] {
        let n = self.history.partition_point(|s| s.known <= earth);
        &self.history[..n]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sim::tests::{astro, flat_sim};
    use crate::telemetry::{RTG_ELECTRIC_W, RTG_HALF_LIFE_YEARS};
    use crate::chaos::Chaos;

    /// At the height of the X12 flare of May 2024 an orbiter, above the air that shields the rover, takes tens of times the
    /// rover's dose: some 17 mSv an hour, three hundred times what it takes on a quiet day.
    #[test]
    fn an_orbiter_takes_tens_of_times_the_rover_s_dose_in_the_x12_flare_of_2024() {
        let Some(a) = astro() else { return };
        let (peak, quiet) = (crate::clock::parse_utc("2024-05-20 07:30:00").unwrap(), crate::clock::parse_utc("2024-05-12 07:30:00").unwrap());
        let ch = Chaos::deterministic();
        assert!(!crate::env::solar_storm(quiet, &ch).active);
        let sim = flat_sim(&a, 137.4417, -4.5895, quiet, ch);
        let gale = Site { lon: 137.4417, lat: -4.5895, alt_m: -4400.0 };
        let rover = |t: f64| crate::env::radiation_usv_h(&gale, 750.0, t, &ch).0 as f64;
        for node in ORBITERS {
            let dose = |t: f64| {
                let r = reading(&a, &ch, t, node, sim.orbiter_link_at(t, node).unwrap(), sim.start_e).unwrap();
                (r.env.dose_usv_h as f64, r.env.sep_event)
            };
            let ((hot, on), (calm, off)) = (dose(peak), dose(quiet));
            assert!(on && !off && hot > 10_000.0 && hot > 200.0 * calm, "{:?}: {:.0} uSv/h at the peak, {:.1} on a quiet day", node, hot, calm);
            assert!(hot > 20.0 * rover(peak) && rover(peak) > 700.0, "{:?}: {:.0} uSv/h against the rover's {:.0}", node, hot, rover(peak));
        }
    }

    #[test]
    fn each_orbiter_runs_on_its_own_smaller_rtg_that_decays_like_the_rovers_and_carries_its_load() {
        let year = 365.25 * 86_400.0;
        for node in ORBITERS {
            let new = rtg_new_w(node);
            assert!(new < RTG_ELECTRIC_W / 5.0, "{:?}: an orbiter has no drive, so its RTG is far smaller than the rover's: {}", node, new);
            // the heaviest load (in the shadow) fits with a margin after 50 years of decay
            let worst = load_w(node, false);
            assert!(worst > BASE_LOAD_W + ATTITUDE_W, "{:?}: it runs the rover's electronics, its attitude control and its radio", node);
            assert!(worst < new * rtg_fraction(50.0 * year) * 0.95, "{:?}: {} W against {} W", node, worst, new * rtg_fraction(50.0 * year));
            assert!(worst - load_w(node, true) == SHADOW_HEATERS_W, "{:?}: the heaters run in the shadow only", node);
        }
        assert!(rtg_new_w(Node::Mpo) < rtg_new_w(Node::Lmo) && load_w(Node::Mpo, true) < load_w(Node::Lmo, true), "the polar relay's equipment is less powerful");
        let Some(a) = astro() else { return };
        let start = 1_615_356_000.0;
        let sim = flat_sim(&a, 137.4417, -4.5895, start, Chaos::deterministic());
        for node in ORBITERS {
            let (mut lit, mut dark) = (false, false);
            for (i, age) in [0.0, 10.0 * year, RTG_HALF_LIFE_YEARS * year].into_iter().enumerate() {
                // across a whole polar orbit (0.75 sol): samples in sunlight and in the shadow of Mars
                for k in 0..48 {
                    let t = sim.start_e + age + k as f64 * 1_400.0;
                    let link = sim.orbiter_link_at(t, node).unwrap();
                    let r = reading(&a, &sim.chaos, t, node, link, sim.start_e).unwrap();
                    let f = fix(&a, t, node).unwrap();
                    assert_eq!(r.rtg_frac, rtg_fraction(t - sim.start_e));
                    assert_eq!(r.rtg_w, rtg_new_w(node) * r.rtg_frac, "{:?}: its own RTG, decaying with the same Pu-238 clock", node);
                    assert_eq!(r.use_w, load_w(node, f.sunlit));
                    let rover_w = RTG_ELECTRIC_W * r.rtg_frac;
                    assert!(r.rtg_w < rover_w / 5.0 && (i == 2 || r.use_w < r.rtg_w), "{:?} {} {} {}", node, r.use_w, r.rtg_w, rover_w);
                    if i == 2 {
                        assert!((r.rtg_w / rtg_new_w(node) - 0.5).abs() < 1e-3, "half the output after a half-life: {}", r.rtg_w);
                    }
                    (lit, dark) = (lit || f.sunlit, dark || !f.sunlit);
                }
            }
            assert!(lit && dark, "{:?}: the samples cover both the sunlit and the shadowed part of the orbit", node);
        }
    }
}
