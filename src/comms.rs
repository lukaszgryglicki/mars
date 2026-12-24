//! Radio links between the rover and Earth: direct-to-Earth, two relay orbiters (a low circular orbit over the equator
//! and a long elliptic one that passes over both poles), solar conjunction, light-time delay and link quality.

use crate::astro::*;
use crate::env::Storm;
use crate::util::*;

pub const RELAY_ALT_KM: f64 = 400.0;
pub const RELAY_MIN_ELEVATION_DEG: f64 = 10.0;
pub const DTE_MIN_ELEVATION_DEG: f64 = 3.0;
/// Earth is lost in the glare of the Sun inside this Sun-Earth-Mars angle.
pub const CONJUNCTION_DEG: f64 = 2.0;
const MARS_MEAN_RADIUS_KM: f64 = 3389.5;

/// The names of the two orbiters in the sky, and of the rover in theirs.
pub const RELAY_NAME: &str = "LMO relay orbiter";
pub const RELAY2_NAME: &str = "MPO polar relay orbiter";
pub const ROVER_NAME: &str = "Rover";

// The polar relay orbiter has to serve the places where the equatorial one is never in view, around the poles. Its
// orbit came out of a search for the one that is in view for most of the moments in which neither Earth nor the
// equatorial relay can be used (latitudes 20 to 90, both hemispheres alike):
//  * a period of three quarters of a sidereal sol: four orbits in three sols, so that its four far points over the
//    equator are 90 degrees of longitude apart and no place on the planet is left out (a period of exactly one sol, the
//    geosynchronous kind, leaves whole stretches of longitude without it);
//  * an eccentricity of 0.6: 3356 km above the ground at the closest point, 23591 km at the farthest, where it moves
//    slowly and sees most of the hemisphere;
//  * the critical inclination, atan 2 = 63.435 degrees, at which the oblateness of Mars does not turn the orbit within its
//    plane, so that the two-body orbit stays right for as long as a game lasts (a Molniya-type orbit);
//  * the major axis in the plane of the equator, so that both polar regions get a pass in every orbit.
/// The orbital period of the polar relay in sidereal sols (of Mars' rotation).
pub const RELAY2_PERIOD_SOLS: f64 = 0.75;
pub const RELAY2_ECCENTRICITY: f64 = 0.6;
pub const RELAY2_INCLINATION_DEG: f64 = 63.434_948_8;
const RELAY2_NODE_DEG: f64 = 100.0;
const RELAY2_PERIAPSIS_DEG: f64 = 0.0;
/// Its mean anomaly at J2000 (radians).
const RELAY2_ANOMALY_0: f64 = 1.0;
/// Less powerful equipment than the equatorial relay has: its link is weaker by this many dB, and the loss of the long path
/// counts less than the 20 dB per decade of the free space, for its dish is aimed at the rover.
const RELAY2_EXTRA_LOSS_DB: f64 = 1.5;
const RELAY2_RANGE_DB_PER_DECADE: f64 = 3.0;
/// What the polar relay needs to switch between the satellites and to store, process and send the data on, in seconds, on
/// top of the light time. The operator's view of the rover slips back by this much, slowly, when the link changes to it.
pub const RELAY2_DELAY_S: f64 = 3.0;

/// What the rover needs to take in, store and send on what an orbiter gives it, seconds on top of the light time.
pub const ROVER_RELAY_DELAY_S: f64 = 2.0;
/// The most that the relays of one route hold the data on its way: the two slowest of them.
pub const MAX_RELAY_DELAY_S: f64 = RELAY2_DELAY_S + ROVER_RELAY_DELAY_S;
/// A link between the two orbiters passes no lower than this above the reference sphere: the air below it bends and
/// dims the radio wave.
const CROSSLINK_CLEAR_KM: f64 = 120.0;

/// The three spacecraft at Mars that can carry data to Earth, each for the others too.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Node {
    Rover,
    /// The equatorial relay orbiter, the Low Mars Orbiter.
    Lmo,
    /// The polar relay orbiter, the Mars Polar Orbiter.
    Mpo,
}

impl Node {
    pub const ALL: [Node; 3] = [Node::Rover, Node::Lmo, Node::Mpo];

    pub fn short(self) -> &'static str {
        match self {
            Node::Rover => "ROVER",
            Node::Lmo => "LMO",
            Node::Mpo => "MPO",
        }
    }

    pub fn long(self) -> &'static str {
        match self {
            Node::Rover => "the rover",
            Node::Lmo => "the equatorial orbiter LMO",
            Node::Mpo => "the polar orbiter MPO",
        }
    }

    /// What the node needs to pass on the data of another one, seconds on top of the light time.
    pub fn relay_delay_s(self) -> f64 {
        match self {
            Node::Rover => ROVER_RELAY_DELAY_S,
            Node::Lmo => 0.0,
            Node::Mpo => RELAY2_DELAY_S,
        }
    }

    fn index(self) -> usize {
        self as usize
    }
}

/// The way the data of one of the three take to Earth: from `from` through the relays `via` (in order; at most two, so that
/// at most three bodies at Mars carry it).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Route {
    pub from: Node,
    pub via: [Option<Node>; 2],
}

impl Route {
    pub fn direct(from: Node) -> Route {
        Route { from, via: [None, None] }
    }

    pub fn relays(&self) -> impl Iterator<Item = Node> + '_ {
        self.via.iter().flatten().copied()
    }

    /// The bodies at Mars the data pass, the source first.
    pub fn nodes(&self) -> Vec<Node> {
        std::iter::once(self.from).chain(self.relays()).collect()
    }

    /// For the console: "DIRECT", "VIA LMO", "VIA MPO+ROVER".
    pub fn short_text(&self) -> String {
        let r: Vec<&str> = self.relays().map(Node::short).collect();
        if r.is_empty() {
            "DIRECT".to_string()
        } else {
            format!("VIA {}", r.join("+"))
        }
    }

    /// For the top bar, as short as the old "VIA RELAY": "DIRECT", "VIA LMO", "MPO+ROVER".
    pub fn bar_text(&self) -> String {
        match self.via {
            [Some(a), Some(b)] => format!("{}+{}", a.short(), b.short()),
            _ => self.short_text(),
        }
    }

    /// In words: "direct to Earth", "via the polar orbiter MPO, then the rover".
    pub fn text(&self) -> String {
        let r: Vec<&str> = self.relays().map(Node::long).collect();
        match r.as_slice() {
            [] => "direct to Earth".to_string(),
            [a] => format!("via {}", a),
            [a, b] => format!("via {}, then {}", a, b),
            _ => unreachable!(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkKind {
    None,
    Direct,
    /// Via the equatorial relay orbiter (LMO) alone.
    Relay,
    /// Via the polar relay orbiter (MPO) alone.
    Relay2,
    /// Via the rover alone (the data of an orbiter).
    ViaRover,
    /// Through two of the others: three bodies at Mars carry the data, see `LinkState::route`.
    Chain,
}

impl LinkKind {
    fn of(route: &Route) -> LinkKind {
        match route.via {
            [None, _] => LinkKind::Direct,
            [Some(Node::Lmo), None] => LinkKind::Relay,
            [Some(Node::Mpo), None] => LinkKind::Relay2,
            [Some(Node::Rover), None] => LinkKind::ViaRover,
            _ => LinkKind::Chain,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct LinkState {
    pub kind: LinkKind,
    /// The way the data take (the direct one when there is no link).
    pub route: Route,
    /// Which of the rover, the LMO and the MPO (in that order) can be heard on Earth at this moment, and which pairs of them
    /// hear each other: rover - LMO, rover - MPO, LMO - MPO.
    pub sees_earth: [bool; 3],
    pub pairs: [bool; 3],
    pub earth_az_deg: f64,
    pub earth_el_deg: f64,
    pub terrain_mask_deg: f64,
    pub relay_el_deg: f64,
    pub relay_sees_earth: bool,
    /// The same for the polar relay orbiter, and how far it is from the rover.
    pub relay2_el_deg: f64,
    pub relay2_sees_earth: bool,
    pub relay2_range_km: f64,
    pub sep_deg: f64,
    /// Time one way rover -> Earth along the active path (the direct one when there is no link), seconds: the light time
    /// and `delay_s`.
    pub owlt_s: f64,
    /// The part of `owlt_s` that is not light but a satellite storing and passing data on.
    pub delay_s: f64,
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

/// One step of the delay that builds up (or dies away) slowly when the link changes to (or from) the polar relay: at most
/// `RELAY2_LAG_RATE` seconds per second, so that the operator's view time keeps running forward, only slower or faster.
pub const RELAY2_LAG_RATE: f64 = 0.25;

pub fn lag_step(lag: f64, target: f64, dt: f64) -> f64 {
    let room = RELAY2_LAG_RATE * dt.max(0.0);
    lag + (target - lag).clamp(-room, room)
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

/// The time Mars takes to turn once relative to the stars, seconds.
pub fn sidereal_day_s() -> f64 {
    86_400.0 * 360.0 / MARS_ROT_DEG_PER_DAY
}

pub fn relay2_period_s() -> f64 {
    RELAY2_PERIOD_SOLS * sidereal_day_s()
}

/// Semi-major axis of the polar relay's orbit (km).
pub fn relay2_semi_major_km() -> f64 {
    (MARS_MU_KM3 * (relay2_period_s() / TAU).powi(2)).cbrt()
}

/// How far from the centre of Mars the polar relay is at the closest and at the farthest point of its orbit (km).
pub fn relay2_radii_km() -> (f64, f64) {
    let a = relay2_semi_major_km();
    (a * (1.0 - RELAY2_ECCENTRICITY), a * (1.0 + RELAY2_ECCENTRICITY))
}

/// The eccentric anomaly of an orbit for a mean anomaly (Newton's method).
fn eccentric_anomaly(m: f64, e: f64) -> f64 {
    let mut big_e = m + e * m.sin();
    for _ in 0..30 {
        let step = (big_e - e * big_e.sin() - m) / (1.0 - e * big_e.cos());
        big_e -= step;
        if step.abs() < 1e-13 {
            break;
        }
    }
    big_e
}

/// The polar relay in the Mars-equator inertial frame, km: a two-body orbit (see the notes at the top).
fn relay2_eq(et: f64) -> V3 {
    let (a, e) = (relay2_semi_major_km(), RELAY2_ECCENTRICITY);
    let m = (RELAY2_ANOMALY_0 + TAU / relay2_period_s() * et).rem_euclid(TAU);
    let big_e = eccentric_anomaly(m, e);
    let (x, y) = (a * (big_e.cos() - e), a * (1.0 - e * e).sqrt() * big_e.sin());
    let (so, co) = (RELAY2_NODE_DEG * DEG).sin_cos();
    let (si, ci) = (RELAY2_INCLINATION_DEG * DEG).sin_cos();
    let (sw, cw) = (RELAY2_PERIAPSIS_DEG * DEG).sin_cos();
    V3::new((co * cw - so * sw * ci) * x + (-co * sw - so * cw * ci) * y, (so * cw + co * sw * ci) * x + (-so * sw + co * cw * ci) * y, sw * si * x + cw * si * y)
}

/// A relay orbiter in the sky of a point on the ground.
#[derive(Clone, Copy, Debug)]
pub struct RelaySight {
    pub name: &'static str,
    /// Unit vector towards it (east, north, up).
    pub dir: V3,
    pub range_km: f64,
    /// Angle Sun - orbiter - observer in degrees (0 = the Sun behind the observer).
    pub phase_deg: f64,
    /// False inside the shadow of Mars.
    pub sunlit: bool,
}

fn sight_of(astro: &Astro, et: f64, lon: f64, lat: f64, alt_m: f64, sat_eq: V3, name: &'static str) -> Option<RelaySight> {
    let frame = astro.frame(et);
    let sun = frame.m.mulv(astro.mars_to(BODY_SUN, et)?.unit());
    let enu = enu(lon, lat);
    let rover = enu.u * ((surface_radius(lat) + alt_m) / 1000.0);
    let sat = M3::rz(frame.w).mulv(sat_eq);
    let v = sat - rover;
    let along = sat.dot(sun);
    Some(RelaySight {
        name,
        dir: enu.local(v.unit()),
        range_km: v.norm(),
        phase_deg: sun.dot((-v).unit()).clamp(-1.0, 1.0).acos() / DEG,
        sunlit: along >= 0.0 || (sat - sun * along).norm() >= MARS_A / 1000.0,
    })
}

/// Where the equatorial relay orbiter is in the sky of a point on the ground at an ephemeris time. It moves about half a
/// degree a second overhead, so this is worked out for every picture.
pub fn relay_sight(astro: &Astro, et: f64, lon: f64, lat: f64, alt_m: f64) -> Option<RelaySight> {
    sight_of(astro, et, lon, lat, alt_m, relay_eq(et), RELAY_NAME)
}

/// The same for the polar relay orbiter.
pub fn relay2_sight(astro: &Astro, et: f64, lon: f64, lat: f64, alt_m: f64) -> Option<RelaySight> {
    sight_of(astro, et, lon, lat, alt_m, relay2_eq(et), RELAY2_NAME)
}

/// Both relay orbiters as they stand in the sky of a point on the ground (above or below its horizon).
pub fn relay_sights(astro: &Astro, et: f64, lon: f64, lat: f64, alt_m: f64) -> Vec<RelaySight> {
    [relay_sight(astro, et, lon, lat, alt_m), relay2_sight(astro, et, lon, lat, alt_m)].into_iter().flatten().collect()
}

/// What a relay orbiter at `sat_eq` (in the Mars-equator inertial frame, km) is like for a rover: where it stands in the
/// sky and how far it is.
struct RelayView {
    el_deg: f64,
    az_deg: f64,
    range_km: f64,
}

fn relay_view(frame: &MarsFrame, enu: &Enu, rover_bf: V3, sat_eq: V3) -> RelayView {
    let v = M3::rz(frame.w).mulv(sat_eq) - rover_bf;
    let el_deg = (enu.u.dot(v) / v.norm()).clamp(-1.0, 1.0).asin() / DEG;
    let (az, _) = az_el(enu.local(v.unit()));
    RelayView { el_deg, az_deg: az / DEG, range_km: v.norm() }
}

/// Everything about the radio geometry at one instant. `mask` returns the terrain horizon elevation
/// (degrees) towards an azimuth (degrees) as seen from the rover.
pub fn link_state(astro: &Astro, et: f64, lon: f64, lat: f64, alt_m: f64, tau: f32, mask: &dyn Fn(f64) -> f64) -> Option<LinkState> {
    link_state_in(astro, et, lon, lat, alt_m, tau, &Storm::QUIET, mask)
}

/// The link in the solar particles of `storm`: they add noise to every receiver (`SEP_DB_PER_DECADE`), and the strongest
/// blind the star trackers of the relay orbiters for an hour (`Storm::blind`): an orbiter that cannot tell where it points
/// passes nothing on and sends nothing of its own.
#[allow(clippy::too_many_arguments)]
pub fn link_state_in(astro: &Astro, et: f64, lon: f64, lat: f64, alt_m: f64, tau: f32, storm: &Storm, mask: &dyn Fn(f64) -> f64) -> Option<LinkState> {
    let site = RoverSite { lon, lat, alt_m, tau, mask };
    route_state(astro, et, Node::Rover, Some(&site), storm)
}

/// The noise solar particles add to a link: dB per decade of their intensity (`Storm::mag`, 1 + it): some 6 dB in the
/// strongest event measured at Mars, which takes a third of the quality of a link.
pub const SEP_DB_PER_DECADE: f64 = 4.0;
/// What the rover says of a link that only the solar particles stop.
pub const BLINDED_REASON: &str = "RELAYS BLINDED BY SOLAR PARTICLES";

/// The rover as one of the three that carry data: where it is, how dusty its air, and what the ground around it hides
/// (the elevation of the horizon towards an azimuth, degrees).
pub struct RoverSite<'a> {
    pub lon: f64,
    pub lat: f64,
    pub alt_m: f64,
    pub tau: f32,
    pub mask: &'a dyn Fn(f64) -> f64,
}

/// Where an orbiter is in the Mars-equator inertial frame (km); None for the rover.
pub fn orbiter_eq(node: Node, et: f64) -> Option<V3> {
    match node {
        Node::Rover => None,
        Node::Lmo => Some(relay_eq(et)),
        Node::Mpo => Some(relay2_eq(et)),
    }
}

/// Where an orbiter is in the body-fixed frame of Mars (km) at the moment of a frame.
pub fn orbiter_bf(frame: &MarsFrame, node: Node) -> Option<V3> {
    orbiter_eq(node, frame.et).map(|v| M3::rz(frame.w).mulv(v))
}

/// The link of an orbiter's own data to Earth: direct, or through the other orbiter, the rover (`rover`, None when there is
/// no rover to pass it on) or both.
pub fn orbiter_link(astro: &Astro, et: f64, from: Node, rover: Option<&RoverSite>, storm: &Storm) -> Option<LinkState> {
    debug_assert!(from != Node::Rover);
    route_state(astro, et, from, rover, storm)
}

/// The rover in the network: its frame and what it sees of Earth and of the two orbiters.
struct RoverGeo {
    az_deg: f64,
    el_deg: f64,
    terrain: f64,
    views: [RelayView; 2],
}

/// The four at one moment: where the three at Mars are, which can be heard on Earth and which hear each other.
struct Net {
    /// Mars -> Earth (ICRF, km), and Earth's angle from the Sun as seen from Mars.
    earth: V3,
    sep: f64,
    sun_au: f64,
    tau: f32,
    /// The bodies at Mars (ICRF, from the centre of Mars, km); None for a rover that is not there.
    pos: [Option<V3>; 3],
    sees_earth: [bool; 3],
    pairs: [bool; 3],
    pair_km: [f64; 3],
    rover: Option<RoverGeo>,
    /// The noise of solar particles (dB), and whether they blind the orbiters.
    storm_db: f64,
    blind: bool,
}

fn pair_index(a: Node, b: Node) -> usize {
    match (a.min_node(b), a.max_node(b)) {
        (Node::Rover, Node::Lmo) => 0,
        (Node::Rover, Node::Mpo) => 1,
        _ => 2,
    }
}

impl Node {
    fn min_node(self, o: Node) -> Node {
        if self.index() <= o.index() {
            self
        } else {
            o
        }
    }

    fn max_node(self, o: Node) -> Node {
        if self.index() > o.index() {
            self
        } else {
            o
        }
    }
}

/// Whether the straight line between two points (km from the centre of Mars) passes clear of a sphere of radius `r`.
fn clear_of(a: V3, b: V3, r: f64) -> bool {
    let d = b - a;
    let len2 = d.dot(d).max(1e-12);
    let t = (-a.dot(d) / len2).clamp(0.0, 1.0);
    (a + d * t).norm() >= r
}

fn net(astro: &Astro, et: f64, rover: Option<&RoverSite>, storm: &Storm) -> Option<Net> {
    let frame = astro.frame(et);
    let earth = astro.mars_to(BODY_EARTH, et)?;
    let sun_au = astro.sun_distance_au(et)?;
    let sep = astro.sep_deg(et)?;
    let eq_earth = frame.eq.mulv(earth.unit());
    let sats = [relay_eq(et), relay2_eq(et)];
    let to_icrf = |v_eq: V3| frame.eq.transpose().mulv(v_eq);
    let mut pos = [None, Some(to_icrf(sats[0])), Some(to_icrf(sats[1]))];
    let mut sees_earth = [false; 3];
    for (k, s) in sats.iter().enumerate() {
        let along = s.dot(eq_earth);
        sees_earth[k + 1] = !(along < 0.0 && s.dot(*s) - along * along < MARS_MEAN_RADIUS_KM * MARS_MEAN_RADIUS_KM);
    }
    let mut pairs = [false, false, clear_of(sats[0], sats[1], MARS_MEAN_RADIUS_KM + CROSSLINK_CLEAR_KM)];
    let mut pair_km = [0.0, 0.0, (sats[0] - sats[1]).norm()];
    let rover_geo = rover.map(|r| {
        let enu = enu(r.lon, r.lat);
        let rover_bf = enu.u * ((surface_radius(r.lat) + r.alt_m) / 1000.0);
        let rover_icrf = frame.m.transpose().mulv(rover_bf);
        pos[0] = Some(rover_icrf);
        let (az, el) = az_el(enu.local(frame.m.mulv((earth - rover_icrf).unit())));
        let (az_deg, el_deg) = (az / DEG, el / DEG);
        let terrain = (r.mask)(az_deg);
        let views = [relay_view(&frame, &enu, rover_bf, sats[0]), relay_view(&frame, &enu, rover_bf, sats[1])];
        for (k, v) in views.iter().enumerate() {
            pairs[k] = v.el_deg > RELAY_MIN_ELEVATION_DEG.max((r.mask)(v.az_deg) + 1.0);
            pair_km[k] = v.range_km;
        }
        sees_earth[0] = el_deg > DTE_MIN_ELEVATION_DEG.max(terrain + 1.0);
        RoverGeo { az_deg, el_deg, terrain, views }
    });
    let storm_db = SEP_DB_PER_DECADE * (1.0 + storm.mag.max(0.0)).log10();
    Some(Net { earth, sep, sun_au, tau: rover.map_or(0.0, |r| r.tau), pos, sees_earth, pairs, pair_km, rover: rover_geo, storm_db, blind: storm.blind })
}

impl Net {
    fn earth_km(&self, n: Node) -> f64 {
        self.pos[n.index()].map_or(f64::INFINITY, |p| (self.earth - p).norm())
    }

    fn open(&self, route: &Route) -> bool {
        self.open_unless_blind(route) && !(self.blind && route.nodes().iter().any(|n| *n != Node::Rover))
    }

    fn open_unless_blind(&self, route: &Route) -> bool {
        let nodes = route.nodes();
        self.sep >= CONJUNCTION_DEG
            && nodes.iter().all(|n| self.pos[n.index()].is_some())
            && nodes.windows(2).all(|w| self.pairs[pair_index(w[0], w[1])])
            && self.sees_earth[nodes[nodes.len() - 1].index()]
    }

    /// The link budget of a route (dB), its length (km), what its relays add to the light time (s) and its rate (kbit/s).
    /// The rover's own three ways are those of the time before the chains: a reference 25 dB at 1 AU, the loss with the
    /// square of the distance, the dust over the rover, the noise of a Sun close to Earth, a low Earth over the rover, and
    /// for a relay 6 dB and the loss of the way to it.
    fn budget(&self, route: &Route) -> (f64, f64, f64, f32) {
        let nodes = route.nodes();
        let last = nodes[nodes.len() - 1];
        let earth_km = self.earth_km(last);
        let path = nodes.windows(2).map(|w| self.pair_km[pair_index(w[0], w[1])]).sum::<f64>() + earth_km;
        let sun_noise = if self.sep < 8.0 { (8.0 - self.sep) * 1.6 } else { 0.0 };
        let mut db = 25.0 - 20.0 * (earth_km / AU_KM).log10() - sun_noise - self.storm_db;
        if nodes.contains(&Node::Rover) {
            db -= 0.9 * self.tau as f64;
        }
        if let (Node::Rover, Some(r)) = (last, &self.rover) {
            if r.el_deg < 12.0 {
                db -= (12.0 - r.el_deg) * 0.6;
            }
        }
        if nodes.contains(&Node::Mpo) {
            db -= RELAY2_EXTRA_LOSS_DB;
        }
        let relays = route.relays().count();
        if relays >= 1 {
            db -= 6.0;
        }
        if relays >= 2 {
            db -= 3.0;
        }
        for w in nodes.windows(2) {
            let decades = (self.pair_km[pair_index(w[0], w[1])] / 1000.0).log10().max(0.0);
            db -= match pair_index(w[0], w[1]) {
                0 => 20.0 * decades,
                _ => RELAY2_RANGE_DB_PER_DECADE * decades,
            };
        }
        let rate_of = |n: Node| -> Option<f64> {
            match n {
                Node::Lmo => Some(1800.0 * (10f64.powf((db - 14.0) / 20.0).clamp(0.1, 1.5) as f32 as f64)),
                Node::Mpo => Some(400.0 * (10f64.powf((db - 10.0) / 20.0).clamp(0.1, 1.5) as f32 as f64)),
                Node::Rover if n == last => Some(600.0 * (10f64.powf((db - 20.0) / 20.0).clamp(0.1, 2.0) as f32 as f64)),
                Node::Rover => None,
            }
        };
        let rate = nodes.iter().filter_map(|n| rate_of(*n)).fold(f64::INFINITY, f64::min);
        let delay = route.relays().map(Node::relay_delay_s).sum();
        (db, path, delay, rate as f32)
    }
}

/// The ways for the data of `from`, in the order they are taken: direct, through one of the others, through both. The
/// rover's are those of the time before the chains (direct, the equatorial relay, the polar relay) and then the chains.
fn candidates(from: Node) -> [Route; 5] {
    let (a, b) = match from {
        Node::Rover => (Node::Lmo, Node::Mpo),
        Node::Lmo => (Node::Mpo, Node::Rover),
        Node::Mpo => (Node::Lmo, Node::Rover),
    };
    [
        Route::direct(from),
        Route { from, via: [Some(a), None] },
        Route { from, via: [Some(b), None] },
        Route { from, via: [Some(a), Some(b)] },
        Route { from, via: [Some(b), Some(a)] },
    ]
}

fn route_state(astro: &Astro, et: f64, from: Node, rover: Option<&RoverSite>, storm: &Storm) -> Option<LinkState> {
    let n = net(astro, et, rover, storm)?;
    if from == Node::Rover && n.rover.is_none() {
        return None;
    }
    let conj = n.sep < CONJUNCTION_DEG;
    let open = candidates(from).into_iter().find(|r| n.open(r));
    let route = open.unwrap_or(Route::direct(from));
    let (db, path_km, delay_s, rate) = n.budget(&route);
    let kind = if open.is_some() { LinkKind::of(&route) } else { LinkKind::None };
    // the sky of the one whose link it is: Earth and the two orbiters over its horizon
    let frame = astro.frame(et);
    let (earth_az_deg, earth_el_deg, terrain_mask_deg, rel) = match (&n.rover, from) {
        (Some(r), Node::Rover) => (r.az_deg, r.el_deg, r.terrain, [(r.views[0].el_deg, r.views[0].range_km), (r.views[1].el_deg, r.views[1].range_km)]),
        _ => {
            let me = n.pos[from.index()].unwrap_or(V3::new(0.0, 0.0, 0.0));
            let me_bf = frame.m.mulv(me);
            let up = me_bf.unit();
            let (lon, lat) = (up.y.atan2(up.x) / DEG, up.z.clamp(-1.0, 1.0).asin() / DEG);
            let e = enu(lon, lat);
            let look = |target: V3| {
                let (az, el) = az_el(e.local(frame.m.mulv((target - me).unit())));
                (az / DEG, el / DEG)
            };
            let (az, el) = look(n.earth);
            let other = |k: usize| match n.pos[k] {
                Some(p) if k != from.index() => (look(p).1, (p - me).norm()),
                _ => (f64::NAN, 0.0),
            };
            (az, el, 0.0, [other(1), other(2)])
        }
    };
    let reason = if open.is_some() {
        ""
    } else if conj {
        "SOLAR CONJUNCTION"
    } else if n.blind && candidates(from).iter().any(|r| n.open_unless_blind(r)) {
        BLINDED_REASON
    } else if let (Node::Rover, Some(r)) = (from, &n.rover) {
        if r.el_deg <= 0.0 {
            "EARTH BELOW HORIZON, NO RELAY IN VIEW"
        } else if r.terrain + 1.0 <= DTE_MIN_ELEVATION_DEG {
            "EARTH TOO LOW, NO RELAY IN VIEW"
        } else {
            "TERRAIN MASKS EARTH, NO RELAY IN VIEW"
        }
    } else {
        "EARTH BEHIND MARS, NO RELAY IN REACH"
    };
    let quality = ((db - 4.0) / 18.0).clamp(0.0, 1.0) as f32;
    let up = kind != LinkKind::None;
    let distance_km = n.earth_km(from);
    Some(LinkState {
        kind,
        route,
        sees_earth: if conj { [false; 3] } else { n.sees_earth },
        pairs: n.pairs,
        earth_az_deg,
        earth_el_deg,
        terrain_mask_deg,
        relay_el_deg: rel[0].0,
        relay_sees_earth: n.sees_earth[1],
        relay2_el_deg: rel[1].0,
        relay2_sees_earth: n.sees_earth[2],
        relay2_range_km: rel[1].1,
        sep_deg: n.sep,
        owlt_s: if up { path_km } else { distance_km } / C_KM_S + if up { delay_s } else { 0.0 },
        delay_s: if up { delay_s } else { 0.0 },
        distance_km,
        sun_au: n.sun_au,
        quality: if up { quality.max(0.08) } else { 0.0 },
        rate_kbps: if up { rate } else { 0.0 },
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
        Some(Astro::open(&dir).unwrap_or_else(|e| panic!("the SPICE kernels in {} do not open: {}", dir.display(), e)))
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
            let (mut direct, mut relay, mut polar, mut chain, mut none, mut n) = (0, 0, 0, 0, 0, 0);
            for k in 0..(88775 / 60) {
                let et = et_from_unix(t0 + k as f64 * 60.0);
                let s = link_state(&a, et, 77.0, lat, 0.0, 0.5, &flat).unwrap();
                match s.kind {
                    LinkKind::Direct => direct += 1,
                    LinkKind::Relay => relay += 1,
                    LinkKind::Relay2 => polar += 1,
                    LinkKind::Chain => chain += 1,
                    LinkKind::ViaRover => panic!("the rover's own data do not go through the rover"),
                    LinkKind::None => none += 1,
                }
                n += 1;
            }
            let dfrac = direct as f64 / n as f64;
            assert!((0.3..0.7).contains(&dfrac), "lat {} direct fraction {}", lat, dfrac);
            assert!(none + polar + chain > 0, "lat {}: the moments without Earth and the equatorial relay", lat);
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
        // the polar relay cannot either, nor can anything be heard from it at a pole where it was in view
        let mut polar_moments = 0;
        for k in 0..(3 * 88775 / 120) {
            let et = et_from_unix(t0 + k as f64 * 120.0);
            if link_state(&a, et, 77.0, 80.0, 0.0, 0.5, &|_| 0.0).unwrap().kind == LinkKind::Relay2 {
                polar_moments += 1;
                assert_eq!(link_state(&a, et, 77.0, 80.0, 0.0, 0.5, &|_| 89.5).unwrap().kind, LinkKind::None, "minute {}", k * 2);
            }
        }
        assert!(polar_moments > 20, "{} polar relay moments", polar_moments);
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

    #[test]
    fn the_relay_in_the_sky_is_where_the_link_budget_puts_it() {
        let Some(a) = astro() else { return };
        let t0 = unix_from_ymdhms(2021, 3, 10, 0, 0, 0.0);
        for k in 0..60 {
            let et = et_from_unix(t0 + k as f64 * 97.0);
            let (lon, lat, alt) = (77.0, -4.5, -2500.0);
            let s = relay_sight(&a, et, lon, lat, alt).unwrap();
            let l = link_state(&a, et, lon, lat, alt, 0.5, &|_| 0.0).unwrap();
            assert!((s.dir.norm() - 1.0).abs() < 1e-9);
            assert!((s.dir.z.asin() / DEG - l.relay_el_deg).abs() < 1e-6, "minute {}: {} vs {}", k, s.dir.z.asin() / DEG, l.relay_el_deg);
            assert!((0.0..=180.0).contains(&s.phase_deg));
            assert!(s.range_km > RELAY_ALT_KM - 20.0 && s.range_km < 2.0 * relay_radius_km());
        }
    }

    #[test]
    fn the_relay_passes_overhead_at_half_a_degree_a_second_and_spends_a_third_of_each_orbit_in_the_shadow() {
        let Some(a) = astro() else { return };
        let et = et_from_unix(unix_from_ymdhms(2021, 3, 10, 0, 0, 0.0));
        // below the satellite: overhead, 400 km minus the height of the ground above the reference radius
        let lon = relay_lon_deg(&a.frame(et));
        let up = relay_sight(&a, et, lon, 0.0, 0.0).unwrap();
        assert!(up.dir.z > 0.9999, "{:?}", up.dir);
        assert!((350.0..400.0).contains(&up.range_km), "{}", up.range_km);
        let later = relay_sight(&a, et + 2.0, lon, 0.0, 0.0).unwrap();
        let rate = up.dir.dot(later.dir).clamp(-1.0, 1.0).acos() / DEG / 2.0;
        assert!((0.3..0.6).contains(&rate), "{} degrees a second", rate);
        let period = relay_period_s();
        let n = 720;
        let dark = (0..n).filter(|k| !relay_sight(&a, et + period * *k as f64 / n as f64, lon, 0.0, 0.0).unwrap().sunlit).count();
        let fraction = dark as f64 / n as f64;
        assert!((0.25..0.36).contains(&fraction), "{} of the orbit is in the shadow", fraction);
    }

    #[test]
    fn an_orbiter_over_the_equator_does_not_rise_for_a_site_far_from_it() {
        let Some(a) = astro() else { return };
        let et = et_from_unix(unix_from_ymdhms(2021, 3, 10, 0, 0, 0.0));
        let lon = relay_lon_deg(&a.frame(et));
        let highest = |lat: f64| (-80..80).map(|k| relay_sight(&a, et + k as f64 * 60.0, lon, lat, 0.0).unwrap().dir.z.asin() / DEG).fold(-90.0, f64::max);
        assert!(highest(0.0) > 89.0);
        assert!((5.0..11.0).contains(&highest(20.0)), "{}", highest(20.0));
        assert!(highest(30.0) < 0.0 && highest(-30.0) < 0.0, "{} {}", highest(30.0), highest(-30.0));
    }

    /// How a site's link was over a number of sols (one sample every `step` seconds): for none, direct, equatorial and
    /// polar relay the number of samples and the sum of their quality.
    struct Scan {
        n: [u32; 5],
        q: [f64; 5],
        total: u32,
    }

    const NONE: usize = 0;
    const DIRECT: usize = 1;
    const EQUATORIAL: usize = 2;
    const POLAR: usize = 3;
    const CHAIN: usize = 4;

    fn scan(a: &Astro, lon: f64, lat: f64, sols: f64, step: f64) -> Scan {
        let t0 = unix_from_ymdhms(2021, 3, 10, 0, 0, 0.0);
        let mut s = Scan { n: [0; 5], q: [0.0; 5], total: 0 };
        for k in 0..(sols * 88775.0 / step) as usize {
            let l = link_state(a, et_from_unix(t0 + k as f64 * step), lon, lat, 0.0, 0.5, &|_| 0.0).unwrap();
            let i = match l.kind {
                LinkKind::None => NONE,
                LinkKind::Direct => DIRECT,
                LinkKind::Relay => EQUATORIAL,
                LinkKind::Relay2 => POLAR,
                LinkKind::Chain => CHAIN,
                LinkKind::ViaRover => unreachable!(),
            };
            s.n[i] += 1;
            s.q[i] += l.quality as f64;
            s.total += 1;
        }
        s
    }

    impl Scan {
        fn share(&self, i: usize) -> f64 {
            self.n[i] as f64 / self.total as f64
        }

        fn mean_quality(&self, i: usize) -> f64 {
            self.q[i] / self.n[i].max(1) as f64
        }
    }

    #[test]
    fn the_polar_relay_is_a_long_ellipse_at_the_critical_inclination_and_repeats_its_ground_track_every_three_sols() {
        let Some(a) = astro() else { return };
        let (rp, ra) = relay2_radii_km();
        assert!((rp - 6745.0).abs() < 5.0 && (ra - 26_980.0).abs() < 10.0, "{} x {} km from the centre", rp, ra);
        assert!(rp - MARS_MEAN_RADIUS_KM > 3000.0 && ra / rp > 3.5, "the closest point is clear of the atmosphere and the orbit is long");
        assert!((relay2_period_s() / 3600.0 - 18.467).abs() < 0.01, "{} h", relay2_period_s() / 3600.0);
        let t0 = et_from_unix(unix_from_ymdhms(2021, 3, 10, 0, 0, 0.0));
        let mu = MARS_MU_KM3;
        let a_km = relay2_semi_major_km();
        let (mut h_first, mut radii) = (None, (f64::MAX, 0.0f64));
        for k in 0..400 {
            let et = t0 + k as f64 * 167.0;
            let (p, q) = (relay2_eq(et - 0.5), relay2_eq(et + 0.5));
            let (pos, vel) = ((p + q) * 0.5, q - p);
            // vis-viva: the speed follows from the distance and the size of the orbit
            let expect = (mu * (2.0 / pos.norm() - 1.0 / a_km)).sqrt();
            assert!((vel.norm() - expect).abs() < 1e-4 * expect, "{} vs {} km/s at {} km", vel.norm(), expect, pos.norm());
            // the plane of the orbit stays put and is tilted by the critical angle
            let h = pos.cross(vel).unit();
            let first = *h_first.get_or_insert(h);
            assert!(h.dot(first) > 1.0 - 1e-9, "the plane of the orbit moved");
            assert!((h.z.acos() / DEG - RELAY2_INCLINATION_DEG).abs() < 1e-3, "{}", h.z.acos() / DEG);
            radii = (radii.0.min(pos.norm()), radii.1.max(pos.norm()));
        }
        assert!(radii.0 < rp + 30.0 && radii.1 > ra - 100.0, "{:?} against {} x {}", radii, rp, ra);
        assert!((RELAY2_INCLINATION_DEG - 2.0f64.atan() / DEG).abs() < 1e-6);
        // four orbits take as long as three turns of Mars: the satellite is over the same ground again
        let (e0, e1) = (t0 + 12_345.0, t0 + 12_345.0 + 3.0 * sidereal_day_s());
        assert!((relay2_eq(e0) - relay2_eq(e1)).norm() < 1e-6 * ra);
        let (f0, f1) = (a.frame(e0).w, a.frame(e1).w);
        assert!(wrap180((f1 - f0) / DEG).abs() < 1e-4, "{} degrees off after three sidereal days", wrap180((f1 - f0) / DEG));
        // the polar relay passes the latitudes of the poles' neighbourhood at a modest height of 10800 km
        let at_pole_crossing = (0..2000).map(|k| relay2_eq(t0 + k as f64 * 33.0)).map(|p| (p.z / p.norm()).asin() / DEG).fold(0.0f64, f64::max);
        assert!((at_pole_crossing - RELAY2_INCLINATION_DEG).abs() < 0.2, "{}", at_pole_crossing);
    }

    #[test]
    fn the_polar_relay_is_in_view_from_the_poles_where_the_equatorial_one_never_is() {
        let Some(a) = astro() else { return };
        for lat in [80.0, -80.0, 90.0, -90.0] {
            let s = scan(&a, 77.0, lat, 3.0, 120.0);
            let without_direct = 1.0 - s.share(DIRECT);
            eprintln!(
                "lat {:+.0}: none {:.3} direct {:.3} equatorial {:.3} polar {:.3} (q {:.2} / {:.2} / {:.2})",
                lat,
                s.share(NONE),
                s.share(DIRECT),
                s.share(EQUATORIAL),
                s.share(POLAR),
                s.mean_quality(DIRECT),
                s.mean_quality(EQUATORIAL),
                s.mean_quality(POLAR)
            );
            assert_eq!(s.n[EQUATORIAL], 0, "lat {}: the low orbiter over the equator is never in view", lat);
            // at this date Earth is in the sky of the south pole all the time and never in that of the north pole
            if without_direct > 0.05 {
                assert!(s.share(POLAR) / without_direct > 0.25, "lat {}: the polar relay serves {:.2} of the time Earth is out of sight", lat, s.share(POLAR) / without_direct);
            }
        }
        // the places in between get help from it as well, whatever the longitude, and the equatorial relay still serves the equator
        for (lat, lon) in [(45.0, 0.0), (45.0, 45.0), (45.0, 90.0), (-45.0, 200.0), (-45.0, 310.0), (65.0, 20.0), (-65.0, 250.0), (20.0, 0.0), (20.0, 180.0)] {
            let s = scan(&a, lon, lat, 3.0, 120.0);
            let share = s.share(POLAR) / (1.0 - s.share(DIRECT));
            assert!(share > 0.15, "lat {} lon {}: the polar relay serves {:.2} of the time Earth is out of sight", lat, lon, share);
        }
        let eq = scan(&a, 77.0, 0.0, 3.0, 120.0);
        assert!(eq.n[EQUATORIAL] > 0 && eq.n[POLAR] > 0, "{:?}", eq.n);
    }

    #[test]
    fn the_polar_relay_is_a_weaker_link_than_the_equatorial_one_and_adds_a_delay() {
        let Some(a) = astro() else { return };
        let t0 = unix_from_ymdhms(2021, 3, 10, 0, 0, 0.0);
        let (mut equatorial, mut polar) = (Vec::new(), Vec::new());
        for (lon, lat) in [(77.0, 0.0), (77.0, 80.0), (257.0, -80.0), (10.0, 45.0), (200.0, -30.0)] {
            for k in 0..(3 * 88775 / 150) {
                let l = link_state(&a, et_from_unix(t0 + k as f64 * 150.0), lon, lat, 0.0, 0.5, &|_| 0.0).unwrap();
                let light = l.distance_km / C_KM_S;
                match l.kind {
                    LinkKind::Relay2 => {
                        assert_eq!(l.delay_s, RELAY2_DELAY_S);
                        let way = l.owlt_s - l.delay_s - light;
                        assert!((-1e-6..=2.0 * l.relay2_range_km / C_KM_S).contains(&way), "the way through the satellite is not shorter than the straight one: {}", way);
                        assert!(l.quality >= 0.08 && l.quality <= 1.0 && l.relay2_el_deg > RELAY_MIN_ELEVATION_DEG && l.relay2_sees_earth);
                        polar.push((l.quality as f64, l.rate_kbps as f64));
                    }
                    LinkKind::Relay => {
                        assert_eq!(l.delay_s, 0.0);
                        assert!(l.owlt_s >= light - 1e-6);
                        equatorial.push((l.quality as f64, l.rate_kbps as f64));
                    }
                    // a chain of the two orbiters has the polar one in it, and its delay
                    LinkKind::Chain => assert_eq!(l.delay_s, RELAY2_DELAY_S),
                    _ => assert_eq!(l.delay_s, 0.0),
                }
            }
        }
        let mean = |v: &[(f64, f64)], i: usize| v.iter().map(|p| if i == 0 { p.0 } else { p.1 }).sum::<f64>() / v.len() as f64;
        let (qe, qp) = (mean(&equatorial, 0), mean(&polar, 0));
        let (re, rp) = (mean(&equatorial, 1), mean(&polar, 1));
        eprintln!("equatorial relay: {} samples, quality {:.3}, {:.0} kbit/s; polar relay: {} samples, quality {:.3}, {:.0} kbit/s", equatorial.len(), qe, re, polar.len(), qp, rp);
        assert!(equatorial.len() > 20 && polar.len() > 200, "{} {}", equatorial.len(), polar.len());
        assert!(qp < qe - 0.04, "the polar link is clearly the weaker one: {} against {}", qp, qe);
        assert!(rp < re * 0.9, "and the slower: {} against {} kbit/s", rp, re);
        assert!(qp > 0.1, "but it is a link all the same: {}", qp);
    }

    /// Solar particles add noise to every link and close none of them; the strongest blind the relays for an hour: then only
    /// the direct link is left, and while Earth is not up there is no way at all, for that reason.
    #[test]
    fn the_strongest_solar_particles_blind_the_relays_and_leave_only_the_direct_link() {
        let Some(a) = astro() else { return };
        let t0 = unix_from_ymdhms(2021, 3, 10, 0, 0, 0.0);
        let strong = Storm { mag: 30.0, blind: false, name: None, gcr: 1.0, active: true };
        let blind = Storm { blind: true, ..strong };
        let (mut direct, mut cut, mut noisier) = (0, 0, 0);
        for k in 0..(88775 / 90) {
            let et = et_from_unix(t0 + k as f64 * 90.0);
            let quiet = link_state(&a, et, 77.0, 0.0, 0.0, 0.5, &|_| 0.0).unwrap();
            let noisy = link_state_in(&a, et, 77.0, 0.0, 0.0, 0.5, &strong, &|_| 0.0).unwrap();
            let blinded = link_state_in(&a, et, 77.0, 0.0, 0.0, 0.5, &blind, &|_| 0.0).unwrap();
            assert!(noisy.kind == quiet.kind && noisy.quality <= quiet.quality, "minute {}", k * 3 / 2);
            noisier += (noisy.quality < quiet.quality) as u32;
            match quiet.kind {
                LinkKind::Direct => {
                    assert_eq!(blinded.kind, LinkKind::Direct);
                    direct += 1;
                }
                LinkKind::None => assert_eq!(blinded.kind, LinkKind::None),
                _ => {
                    assert_eq!((blinded.kind, blinded.reason), (LinkKind::None, BLINDED_REASON), "minute {}", k * 3 / 2);
                    cut += 1;
                }
            }
        }
        assert!(direct > 0 && cut > 0 && noisier > 0, "{} {} {}", direct, cut, noisier);
    }

    #[test]
    fn the_links_are_taken_in_the_order_direct_then_equatorial_then_polar() {
        let Some(a) = astro() else { return };
        let t0 = unix_from_ymdhms(2021, 3, 10, 0, 0, 0.0);
        let (mut equatorial_over_polar, mut direct_over_polar) = (0, 0);
        for (lon, lat) in [(77.0, 0.0), (77.0, 10.0), (300.0, -8.0)] {
            for k in 0..(3 * 88775 / 90) {
                let l = link_state(&a, et_from_unix(t0 + k as f64 * 90.0), lon, lat, 0.0, 0.5, &|_| 0.0).unwrap();
                let direct = l.earth_el_deg > DTE_MIN_ELEVATION_DEG && l.sep_deg >= CONJUNCTION_DEG;
                let equatorial = l.relay_el_deg > RELAY_MIN_ELEVATION_DEG && l.relay_sees_earth && l.sep_deg >= CONJUNCTION_DEG;
                let polar = l.relay2_el_deg > RELAY_MIN_ELEVATION_DEG && l.relay2_sees_earth && l.sep_deg >= CONJUNCTION_DEG;
                // the chains: up to the one orbiter, across to the other, which sees Earth
                let cross = l.pairs[2] && l.sep_deg >= CONJUNCTION_DEG;
                let chain_lm = l.relay_el_deg > RELAY_MIN_ELEVATION_DEG && cross && l.relay2_sees_earth;
                let chain_ml = l.relay2_el_deg > RELAY_MIN_ELEVATION_DEG && cross && l.relay_sees_earth;
                let expect = if direct {
                    LinkKind::Direct
                } else if equatorial {
                    LinkKind::Relay
                } else if polar {
                    LinkKind::Relay2
                } else if chain_lm || chain_ml {
                    LinkKind::Chain
                } else {
                    LinkKind::None
                };
                if l.kind == LinkKind::Chain {
                    let want = if chain_lm { [Some(Node::Lmo), Some(Node::Mpo)] } else { [Some(Node::Mpo), Some(Node::Lmo)] };
                    assert_eq!(l.route, Route { from: Node::Rover, via: want });
                }
                assert_eq!(l.kind, expect, "lat {} minute {}", lat, k * 3 / 2);
                equatorial_over_polar += (l.kind == LinkKind::Relay && polar) as u32;
                direct_over_polar += (l.kind == LinkKind::Direct && polar) as u32;
            }
        }
        assert!(equatorial_over_polar > 0 && direct_over_polar > 0, "{} {}: the order is not tested when only one way is open", equatorial_over_polar, direct_over_polar);
    }

    #[test]
    fn the_polar_relay_in_the_sky_is_where_the_link_budget_puts_it() {
        let Some(a) = astro() else { return };
        let t0 = unix_from_ymdhms(2021, 3, 10, 0, 0, 0.0);
        let mut high = 0;
        for k in 0..400 {
            let et = et_from_unix(t0 + k as f64 * 211.0);
            let (lon, lat, alt) = (77.0, 78.0, -500.0);
            let s = relay2_sight(&a, et, lon, lat, alt).unwrap();
            let l = link_state(&a, et, lon, lat, alt, 0.5, &|_| 0.0).unwrap();
            assert_eq!(s.name, RELAY2_NAME);
            assert!((s.dir.norm() - 1.0).abs() < 1e-9);
            assert!((s.dir.z.asin() / DEG - l.relay2_el_deg).abs() < 1e-6, "{} vs {}", s.dir.z.asin() / DEG, l.relay2_el_deg);
            assert!((s.range_km - l.relay2_range_km).abs() < 1e-6);
            assert!((0.0..=180.0).contains(&s.phase_deg));
            assert!(s.range_km > relay2_radii_km().0 - 3400.0 && s.range_km < relay2_radii_km().1 + 3400.0, "{}", s.range_km);
            high += (l.relay2_el_deg > 10.0) as u32;
        }
        assert!(high > 40, "{} of 400 samples with the polar relay above 10 degrees", high);
        assert_eq!(relay_sights(&a, et_from_unix(t0), 77.0, 78.0, 0.0).iter().map(|s| s.name).collect::<Vec<_>>(), [RELAY_NAME, RELAY2_NAME]);
    }

    #[test]
    fn three_bodies_at_mars_carry_the_data_when_no_single_relay_can_and_each_hop_adds_its_light_time_and_its_delay() {
        let Some(a) = astro() else { return };
        let t0 = unix_from_ymdhms(2021, 3, 10, 0, 0, 0.0);
        let (mut chains, mut checked) = (0, 0);
        for (lon, lat) in [(77.0, 0.0), (300.0, -8.0), (150.0, 15.0), (20.0, 5.0)] {
            for k in 0..(3 * 88775 / 60) {
                let et = et_from_unix(t0 + k as f64 * 60.0);
                let l = link_state(&a, et, lon, lat, 0.0, 0.5, &|_| 0.0).unwrap();
                checked += 1;
                assert!(l.route.nodes().len() <= 3, "at most three bodies at Mars: {:?}", l.route);
                assert!(l.delay_s <= MAX_RELAY_DELAY_S && l.delay_s >= 0.0);
                if l.kind != LinkKind::Chain {
                    continue;
                }
                chains += 1;
                let net = net(&a, et, Some(&RoverSite { lon, lat, alt_m: 0.0, tau: 0.5, mask: &|_| 0.0 }), &Storm::QUIET).unwrap();
                let [first, second] = [l.route.via[0].unwrap(), l.route.via[1].unwrap()];
                // the chain is taken only when Earth, the LMO alone and the MPO alone are all no way
                assert!(!net.sees_earth[0], "Earth is in view");
                assert!(!(net.pairs[0] && net.sees_earth[1]) && !(net.pairs[1] && net.sees_earth[2]), "a single relay would do");
                assert!(net.pairs[pair_index(Node::Rover, first)] && net.pairs[2] && net.sees_earth[second.index()]);
                // light time along the three hops, plus what the two relays hold the data
                let pos = |n: Node| net.pos[n.index()].unwrap();
                let path = (pos(first) - pos(Node::Rover)).norm() + (pos(second) - pos(first)).norm() + (net.earth - pos(second)).norm();
                assert!((l.owlt_s - (path / C_KM_S + first.relay_delay_s() + second.relay_delay_s())).abs() < 1e-6, "{} against {}", l.owlt_s, path / C_KM_S);
                assert!(l.owlt_s > l.distance_km / C_KM_S, "the way round is longer than the straight one");
                // and the link is weaker than a single relay at the same ranges would be: one more hop to lose in
                assert!(l.quality >= 0.08 && l.rate_kbps > 0.0 && l.rate_kbps <= 400.0 * 1.5 + 1e-3, "{} {}", l.quality, l.rate_kbps);
                // the line between the two orbiters passes clear of Mars and its air
                assert!(clear_of(pos(first), pos(second), MARS_MEAN_RADIUS_KM + CROSSLINK_CLEAR_KM));
            }
        }
        eprintln!("{} chains in {} minutes", chains, checked);
        assert!(chains > 50, "the three-body way is not tested when it never happens: {}", chains);
    }

    #[test]
    fn an_orbiter_sends_its_own_data_direct_or_through_the_other_orbiter_or_the_rover_and_never_through_more_than_two() {
        let Some(a) = astro() else { return };
        let t0 = unix_from_ymdhms(2021, 3, 10, 0, 0, 0.0);
        let flat = |_az: f64| 0.0;
        for from in [Node::Lmo, Node::Mpo] {
            let other = if from == Node::Lmo { Node::Mpo } else { Node::Lmo };
            let mut kinds = std::collections::HashMap::new();
            let (mut n, mut via_rover_without_rover) = (0, 0);
            for k in 0..(3 * 88775 / 60) {
                let et = et_from_unix(t0 + k as f64 * 60.0);
                let site = RoverSite { lon: 77.0, lat: 0.0, alt_m: 0.0, tau: 0.5, mask: &flat };
                let l = orbiter_link(&a, et, from, Some(&site), &Storm::QUIET).unwrap();
                let alone = orbiter_link(&a, et, from, None, &Storm::QUIET).unwrap();
                let net = net(&a, et, Some(&site), &Storm::QUIET).unwrap();
                n += 1;
                *kinds.entry(format!("{:?}", l.kind)).or_insert(0) += 1;
                assert_eq!(l.route.from, from);
                assert!(l.route.nodes().len() <= 3 && !l.route.relays().any(|r| r == from), "{:?}", l.route);
                assert!(!alone.route.relays().any(|r| r == Node::Rover), "there is no rover to pass it on");
                via_rover_without_rover += (alone.kind == LinkKind::ViaRover) as u32;
                // the order: direct, the other orbiter, the rover, then the chains
                let open = |r: &Route| net.open(r);
                let expect = candidates(from).into_iter().find(open);
                assert_eq!(l.kind != LinkKind::None, expect.is_some(), "minute {}", k);
                if let Some(e) = expect {
                    assert_eq!(l.route, e, "minute {}", k);
                }
                if l.kind == LinkKind::Direct {
                    assert!(net.sees_earth[from.index()]);
                    assert!((l.owlt_s - l.distance_km / C_KM_S).abs() < 1e-6 && l.delay_s == 0.0);
                }
                if l.kind == LinkKind::ViaRover {
                    assert!((l.delay_s - ROVER_RELAY_DELAY_S).abs() < 1e-12);
                }
                if l.route.via[0] == Some(other) && l.route.via[1].is_none() {
                    assert!(net.pairs[2] && net.sees_earth[other.index()] && !net.sees_earth[from.index()]);
                    assert!((l.delay_s - other.relay_delay_s()).abs() < 1e-12);
                }
            }
            eprintln!("{:?}: {:?} of {}", from, kinds, n);
            assert_eq!(via_rover_without_rover, 0);
            let direct = *kinds.get("Direct").unwrap_or(&0) as f64 / n as f64;
            match from {
                // the low orbiter is behind Mars for about a third of each orbit; the other orbiter takes its data then
                Node::Lmo => {
                    assert!((0.55..0.8).contains(&direct), "{}", direct);
                    assert!(*kinds.get("Relay2").unwrap_or(&0) > 0);
                }
                // the high one sees Earth nearly all the time
                _ => assert!(direct > 0.85, "{}", direct),
            }
        }
    }

    #[test]
    fn an_orbiter_is_where_its_orbit_puts_it_and_the_link_names_its_way() {
        let Some(a) = astro() else { return };
        let et = et_from_unix(unix_from_ymdhms(2021, 3, 10, 0, 0, 0.0));
        let f = a.frame(et);
        let lmo = orbiter_bf(&f, Node::Lmo).unwrap();
        assert!((lmo.norm() - relay_radius_km()).abs() < 1e-6);
        assert!(wrap180(lmo.y.atan2(lmo.x) / DEG - relay_lon_deg(&f)).abs() < 1e-6);
        let mpo = orbiter_bf(&f, Node::Mpo).unwrap();
        let (rp, ra) = relay2_radii_km();
        assert!(mpo.norm() >= rp - 1e-6 && mpo.norm() <= ra + 1e-6);
        assert!(orbiter_bf(&f, Node::Rover).is_none());
        assert_eq!(Route::direct(Node::Lmo).short_text(), "DIRECT");
        let r = Route { from: Node::Rover, via: [Some(Node::Mpo), Some(Node::Lmo)] };
        assert_eq!(r.short_text(), "VIA MPO+LMO");
        assert_eq!(r.bar_text(), "MPO+LMO");
        assert_eq!(Route { from: Node::Lmo, via: [Some(Node::Rover), None] }.bar_text(), "VIA ROVER");
        assert_eq!(r.text(), "via the polar orbiter MPO, then the equatorial orbiter LMO");
        assert_eq!(r.nodes(), [Node::Rover, Node::Mpo, Node::Lmo]);
        assert_eq!(LinkKind::of(&r), LinkKind::Chain);
        assert_eq!(LinkKind::of(&Route { from: Node::Lmo, via: [Some(Node::Rover), None] }), LinkKind::ViaRover);
        // a line from one side of Mars to the other does not pass; one beside it does
        let r0 = MARS_MEAN_RADIUS_KM;
        assert!(!clear_of(V3::new(-2.0 * r0, 0.0, 0.0), V3::new(2.0 * r0, 0.0, 0.0), r0));
        assert!(clear_of(V3::new(-2.0 * r0, 1.1 * r0, 0.0), V3::new(2.0 * r0, 1.1 * r0, 0.0), r0));
        assert!(clear_of(V3::new(2.0 * r0, 0.0, 0.0), V3::new(3.0 * r0, 0.0, 0.0), r0), "both on the same side");
    }

    #[test]
    fn the_relay_delay_builds_up_slower_than_time_runs() {
        let mut lag = 0.0;
        let mut steps = 0;
        while lag < RELAY2_DELAY_S {
            let next = lag_step(lag, RELAY2_DELAY_S, 0.1);
            assert!(next >= lag && next - lag <= 0.1 * RELAY2_LAG_RATE + 1e-12 && next - lag < 0.1, "a step of 0.1 s of time lets the delay grow by {}", next - lag);
            lag = next;
            steps += 1;
            assert!(steps < 1000);
        }
        assert_eq!(lag, RELAY2_DELAY_S, "it stops at the delay");
        assert!((steps as f64 * 0.1 - RELAY2_DELAY_S / RELAY2_LAG_RATE).abs() < 0.2, "{} steps", steps);
        assert!(lag_step(lag, 0.0, 0.1) < lag, "and it dies away when the link leaves the polar relay");
        assert_eq!(lag_step(0.0, 0.0, 0.1), 0.0);
        assert_eq!(lag_step(1.0, 1.0, 5.0), 1.0);
        assert_eq!(lag_step(0.5, 3.0, -5.0), 0.5, "time does not run backwards");
        assert_eq!(lag_step(0.0, 3.0, 1.0e6), 3.0, "no overshoot");
        assert_eq!(lag_step(3.0, 0.0, 1.0e6), 0.0);
    }
}
