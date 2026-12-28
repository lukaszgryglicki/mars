//! The programme of the auto camera (`autocam`): everything there is to show from the vehicle on show - the rover, or a
//! relay orbiter - and what each thing is (`Anchor`), so that the camera finds it again at every moment while the sky
//! turns, the rover drives and an orbiter flies. `Game::rover_show` and `Game::orbit_show` make the list: every body of
//! the sky that K goes through, framed by its size and down to the finest of its maps; the places of the New game list
//! and the machines of the catalogue that are in sight; what the elevation data show of the ground; and what the sky,
//! the weather and the radio link do at the moment. The searches that take time (the ground around the rover, how long a
//! body stays in sight, the sizes of the maps) go a little at a time or in a thread of their own, and what they found is
//! kept in `Programme`.

use super::*;
use crate::astro::{enu, surface_radius, Enu, BODY_CALLISTO, BODY_DEIMOS, BODY_EARTH, BODY_EUROPA, BODY_GANYMEDE, BODY_IO, BODY_MOON, BODY_PHOBOS, BODY_SUN, BODY_TITAN, MARS_A};
use crate::autocam::{fit_fov, texel_fov_at};
use crate::bodies::{Band, Body, Library};
use crate::clock::et_from_unix;
use crate::globe::Globe;
use crate::ground::{HorizonMask, MASK_N, MASK_STEP_DEG};
use crate::orbiter::{Fix, ORBITERS};
use crate::orbview::hidden_from;
use crate::setup::PRESETS;
use crate::sky::{SkyModel, RELAY2_NAME, RELAY_NAME, ROVER_NAME};
use crate::stars::DeepKind;
use crate::terrain::World;
use std::io::Read;
use std::sync::OnceLock;

/// The view that shows where a thing is, and the view of a point of light with its surroundings (degrees).
const WIDE_FOV: f64 = 40.0;
const POINT_FOV: f64 = 1.5;
/// A body of the sky has its turn when it stands this high over the skyline (degrees), lower only on its way down, and
/// never nearer the skyline than `CLEAR_DEG`; from an orbiter it stands this far over the limb of Mars, clear of its air.
const WELL_UP_DEG: f64 = 8.0;
const CLEAR_DEG: f64 = 1.0;
const ORBIT_AIR_DEG: f64 = 4.0;
/// The pictures draw the machines of the catalogue up to this far (m, `render::render`): farther ones are framed as places.
const MACHINE_DRAWN_M: f64 = crate::game::CAMERA_RANGE_M;
/// A place is framed by this many metres, or by this share of how far it is when that is more.
const PLACE_FRAME_M: f64 = 400.0;
const FEATURE_SHARE: f64 = 0.12;
/// An orbiter shows a place that sees it this high over its horizon (the sine of 30 degrees): from lower the place is
/// seen too much from the side.
const PLACE_UP_SIN: f64 = 0.5;
/// How long a body stays in sight is worked out again after this long (real seconds), the ground around the rover is
/// searched again after `SCAN_AGAIN_S`, and what the moons of Mars are about to do is looked for every `EVENTS_S`.
const STAY_AGE_S: f64 = 600.0;
const SCAN_AGAIN_S: f64 = 90.0;
const EVENTS_S: f64 = 30.0;
/// The 5 m imagery of the places that the programme is going to show is asked for ahead, this many tiles at a time (a
/// tile is some 2 GB), looked at during play.
pub(super) const AHEAD_TILES: usize = 3;
/// The search of the ground begins this far from the rover (m); a slope counts from `SLOPE_FROM_M` on, where the cells of
/// the ground are metres wide, and when it rises `SLOPE_RISE_M` at the least.
const SCAN_FROM_M: f64 = 30.0;
const SLOPE_FROM_M: f64 = 200.0;
const SLOPE_RISE_M: f64 = 10.0;
/// The centre of the Milky Way: right ascension and declination (degrees, ICRF).
const GALACTIC_CENTRE: (f64, f64) = (266.416_83, -29.007_81);

/// What a thing of the programme is: where it is found again at any moment.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Anchor {
    /// A body of the ephemeris, by its code.
    Body(i32),
    /// A direction among the stars (ICRF, a unit vector).
    Stars(V3),
    /// Another vehicle of the game, by its name in the sky.
    Craft(&'static str),
    /// A place on Mars: longitude and latitude (degrees) and the height of what is looked at there (m).
    Ground { lon: f64, lat: f64, h_m: f64 },
    /// A direction of the vehicle's own (the way ahead, the ground below, the limb): it is where the list says.
    Fixed,
}

/// One thing to show: what the auto camera is told of it, and what it is.
#[derive(Clone)]
pub(super) struct Item {
    pub what: Interest,
    pub at: Anchor,
}

impl Item {
    fn new(name: &str, at: Anchor, (az, el): (f64, f64), fov: f64, weight: f64) -> Item {
        Item { what: Interest { name: name.to_string(), az, el, fov, weight, ..Interest::default() }, at }
    }

    fn with(mut self, f: impl FnOnce(&mut Interest)) -> Item {
        f(&mut self.what);
        self
    }
}

/// What a camera sees of the ground along one bearing: a spot of it is its elevation (degrees), how far it is (m) and where
/// it is (x, y and height of the ground, m).
type Spot = (f64, f64, [f64; 3]);

/// The ground along one bearing from the camera (`scan_ray`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) struct Ray {
    pub az: f64,
    /// The skyline: the highest ground that the camera sees there, which is the farthest too.
    pub crest: Spot,
    /// The steepest face in sight: its slope (degrees) in place of an elevation.
    pub steep: Spot,
    /// The ground in sight that lies lowest under the camera: how far below it (m) in place of an elevation.
    pub low: Spot,
}

/// The search of the ground around the rover, one bearing at a time.
#[derive(Default)]
struct Scan {
    rays: Vec<Ray>,
    /// The ground model and the height of the camera the rays were cast for.
    made_for: Option<(usize, f64)>,
    done_at: f64,
}

/// What the auto camera has found around the vehicle on show and keeps between its looks.
#[derive(Default)]
pub(super) struct Programme {
    /// What the interests of `Game::auto_sur` are, in their order.
    anchors: Vec<Anchor>,
    /// The thing of the running look, and the name the console was told last.
    current: Option<(Interest, Anchor)>,
    said: String,
    /// The vehicle all of this was found for.
    seat: Option<Node>,
    scan: Scan,
    features: Vec<Item>,
    /// What the moons of Mars are about to do (`moon_events`), and when that was looked for (real seconds).
    events: Vec<Item>,
    events_at: f64,
    /// Until when (Unix time) a thing stays in sight, whether it is still on its way up, and when that was worked out
    /// (real seconds).
    stays: Mutex<HashMap<String, (f64, bool, f64)>>,
    /// The highest and the lowest ground and the weather under an orbiter, and when they were looked for (real seconds).
    below: Mutex<Option<(f64, Node, Vec<Item>)>>,
    /// How many texels round the finest map of each body is (`map_widths`), read in a thread of its own.
    maps: Arc<OnceLock<HashMap<(Body, Band), usize>>>,
    maps_asked: bool,
    /// The tiles of the 5 m imagery that the programme has asked for ahead and that are still on their way, and when it
    /// looked last (real seconds).
    pub(super) ahead: Vec<TileId>,
    ahead_at: f64,
}

/// "2 h 10 min", "25 min", "50 s".
fn span_words(s: f64) -> String {
    let s = s.max(0.0);
    if s >= 3600.0 {
        format!("{:.0} h {:02.0} min", (s / 3600.0).floor(), (s % 3600.0 / 60.0).floor())
    } else if s >= 90.0 {
        format!("{:.0} min", (s / 60.0).round())
    } else {
        format!("{:.0} s", s.round())
    }
}

/// "12 km", "2.4 km", "850 m".
fn far_words(m: f64) -> String {
    if m >= 9500.0 {
        format!("{:.0} km", m / 1000.0)
    } else if m >= 950.0 {
        format!("{:.1} km", m / 1000.0)
    } else {
        format!("{:.0} m", (m / 10.0).round() * 10.0)
    }
}

fn compass(az: f64) -> &'static str {
    ["north", "north-east", "east", "south-east", "south", "south-west", "west", "north-west"][((wrap360(az) + 22.5) / 45.0) as usize % 8]
}

/// "19\u{b0}N 134\u{b0}W".
fn place_words(lon: f64, lat: f64) -> String {
    let lon = wrap180(lon);
    format!("{:.0}\u{b0}{} {:.0}\u{b0}{}", lat.abs(), if lat < 0.0 { 'S' } else { 'N' }, lon.abs(), if lon < 0.0 { 'W' } else { 'E' })
}

/// The code of a body of the sky in the ephemeris, by its name there (`Astro::snapshot`).
fn naif(name: &str) -> Option<i32> {
    Some(match name {
        "Sun" => BODY_SUN,
        "Phobos" => BODY_PHOBOS,
        "Deimos" => BODY_DEIMOS,
        "Earth" => BODY_EARTH,
        "Moon" => BODY_MOON,
        "Mercury" => 199,
        "Venus" => 299,
        "Jupiter" => 5,
        "Saturn" => 6,
        "Uranus" => 7,
        "Neptune" => 8,
        "Io" => BODY_IO,
        "Europa" => BODY_EUROPA,
        "Ganymede" => BODY_GANYMEDE,
        "Callisto" => BODY_CALLISTO,
        "Titan" => BODY_TITAN,
        _ => return crate::astro::SMALL_BODIES.iter().find(|b| b.1 == name).map(|b| b.0),
    })
}

/// How many texels round the finest copy of each map of the bodies on this computer is: the map, its finer copy or its
/// copy at the full size of its data (`bodies::Library`), by the index of each (a map that is still a PNG file: by its
/// header). Nothing is decoded.
pub(super) fn map_widths(data: &std::path::Path) -> HashMap<(Body, Band), usize> {
    let dir = data.join("bodies").join("maps");
    let mut out = HashMap::new();
    let Some(listed) = std::fs::read(dir.join("bodies.json")).ok().and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok()) else { return out };
    let width = |name: &str| -> Option<usize> {
        let path = dir.join(name);
        if let Some((_, index)) = crate::mosaic::whole_set(&path) {
            return Some(index.layout.width);
        }
        let mut head = [0u8; 24];
        std::fs::File::open(&path).ok()?.read_exact(&mut head).ok()?;
        Some(u32::from_be_bytes([head[16], head[17], head[18], head[19]]) as usize)
    };
    for body in Body::ALL {
        for band in Band::ALL {
            let Some(e) = listed.get("bodies").and_then(|b| b.get(body.key())).and_then(|b| b.get(band.key())) else { continue };
            let of = |key: &str| e.get(key).and_then(|f| f.as_str()).and_then(width);
            // a copy at the full size of the data holds no more detail than was measured on it
            let native = of("native").map(|w| e.get("native_measured").and_then(|m| m.as_u64()).map_or(w, |m| w.min(m as usize)));
            if let Some(w) = [of("file"), of("fine"), native].into_iter().flatten().max() {
                out.insert((body, band), w);
            }
        }
    }
    out
}

/// The kinds of picture that show something of a body with a face (the light it sends back, and what was measured of it
/// in the near infrared and the ultraviolet, of its temperatures, by radar and of its relief), four at the most, the
/// one with the finest map last; and how many texels round that map is, when the sizes of the maps are known.
pub(super) fn body_kinds(lib: &Library, widths: Option<&HashMap<(Body, Band), usize>>, body: Body) -> (Vec<CamMode>, Option<usize>) {
    let real = |band: Band| lib.meta(body, band).is_some_and(|m| m.real);
    let mut kinds = vec![(CamMode::Visible, Band::Vis)];
    if real(Band::Nir) {
        kinds.push((CamMode::Nir, Band::Nir));
    }
    if real(Band::Uv) {
        kinds.push((CamMode::Uv, Band::Uv));
    }
    if let Some(band) = [Band::TDay, Band::TNight].into_iter().find(|b| lib.meta(body, *b).is_some()) {
        kinds.push((CamMode::Thermal, band));
    }
    if real(Band::Radar) {
        kinds.push((CamMode::Radar, Band::Radar));
    }
    if lib.meta(body, Band::Elev).is_some() {
        kinds.push((CamMode::Elevation3d, Band::Elev));
    }
    let width = |band: Band| widths.and_then(|w| w.get(&(body, band)).copied()).unwrap_or(0);
    let best = (0..kinds.len()).max_by_key(|k| (width(kinds[*k].1), std::cmp::Reverse(*k))).unwrap_or(0);
    let last = kinds.remove(best);
    kinds.truncate(3);
    kinds.push(last);
    (kinds.iter().map(|k| k.0).collect(), Some(width(last.1)).filter(|w| *w > 0))
}

/// What a camera at (`x`, `y`) with its eye at the height `eye` (m) sees of the ground along the bearing `az` (degrees)
/// out to `reach` metres: ground is in sight when nothing nearer stands higher against the sky (the planet is round:
/// `render::sag`). The ground is read as closely as the horizon of the radio link is (`ground::HorizonMask`): every 2.5 %
/// of the distance.
pub(super) fn scan_ray(terrain: &Terrain, (x, y, eye): (f64, f64, f64), az: f64, reach: f64) -> Ray {
    let (s, c) = (az * DEG).sin_cos();
    let mut ray = Ray { az, crest: (f64::MIN, 0.0, [x, y, eye]), ..Ray::default() };
    let mut before: Option<(f64, f64)> = None;
    let mut d = SCAN_FROM_M;
    while d <= reach {
        let (px, py) = (x + s * d, y + c * d);
        let h = terrain.height(px, py) as f64;
        let el = ((h - sag(d) - eye) / d).atan() / DEG;
        if el >= ray.crest.0 {
            ray.crest = (el, d, [px, py, h]);
            if let Some((d0, h0)) = before.filter(|b| d >= SLOPE_FROM_M && h - b.1 >= SLOPE_RISE_M) {
                let slope = ((h - h0) / (d - d0)).atan() / DEG;
                if slope > ray.steep.0 {
                    ray.steep = (slope, d, [px, py, h]);
                }
            }
            let drop = eye - (h - sag(d));
            if d >= SLOPE_FROM_M && el <= -1.5 && drop > ray.low.0 {
                ray.low = (drop, d, [px, py, h]);
            }
        }
        before = Some((d, h));
        d += (d / 40.0).max(2.0);
    }
    ray
}

/// Whether a camera at `from` (x, y and the height of its eye, m) sees the point `to` (x, y, height) over the ground
/// between them.
pub(super) fn in_sight(terrain: &Terrain, from: (f64, f64, f64), to: (f64, f64, f64)) -> bool {
    let (dx, dy) = (to.0 - from.0, to.1 - from.1);
    let dist = dx.hypot(dy);
    if dist < 1.0 {
        return true;
    }
    let slope = (to.2 - sag(dist) - from.2) / dist;
    let mut d = 3.0;
    while d < dist - 1.0 {
        let h = terrain.height(from.0 + dx * d / dist, from.1 + dy * d / dist) as f64;
        if (h - sag(d) - from.2) / d > slope + 1e-4 {
            return false;
        }
        d += (d / 40.0).max(2.0);
    }
    true
}

/// The view (degrees) that frames `width` metres of ground `d` metres away.
fn ground_fov(width: f64, d: f64) -> f64 {
    (2.0 * (0.5 * width / d.max(1.0)).atan() / DEG).clamp(CameraView::FOV_MIN, 60.0)
}

/// What a whole round of rays shows of the ground (`scan_ray`): the peaks and rims that stand over the skyline around
/// them (not the one at `ridge`, the bearing of the highest of all, which has its own name), the farthest ground, the
/// steepest face and the lowest ground in sight. Each is a place on the ground (`world` gives its longitude and latitude).
pub(super) fn features(rays: &[Ray], world: &World, ridge: Option<f64>) -> Vec<Item> {
    let n = rays.len();
    let mut out = Vec::new();
    if n < 8 {
        return out;
    }
    let spot = |name: String, s: &Spot, frame: f64, weight: f64, modes: &[CamMode], note: String| {
        let (lon, lat) = world.to_lonlat(s.2[0], s.2[1]);
        Item::new(&name, Anchor::Ground { lon, lat, h_m: s.2[2] }, (0.0, 0.0), ground_fov(frame.max(PLACE_FRAME_M), s.1), weight).with(|i| {
            i.wide = 55.0;
            i.modes = modes.to_vec();
            i.note = note;
        })
    };
    // the peaks: where the skyline stands over what is 16 degrees to either side of it
    let el = |k: i64| rays[k.rem_euclid(n as i64) as usize].crest.0;
    let reach = (16.0 / (360.0 / n as f64)).round().max(1.0) as i64;
    let mut peaks: Vec<(f64, usize)> = (0..n as i64)
        .filter(|&k| el(k) > el(k - 1) && el(k) >= el(k + 1))
        .map(|k| {
            let (left, right) = ((1..=reach).map(|j| el(k - j)).fold(f64::MAX, f64::min), (1..=reach).map(|j| el(k + j)).fold(f64::MAX, f64::min));
            (el(k) - left.max(right), k as usize)
        })
        .filter(|p| p.0 >= 0.4 && rays[p.1].crest.1 >= 5.0 * SCAN_FROM_M)
        .collect();
    peaks.sort_by(|a, b| b.0.total_cmp(&a.0));
    let mut taken: Vec<f64> = ridge.into_iter().collect();
    for (over, k) in peaks {
        let r = &rays[k];
        if taken.len() >= 5 || taken.iter().any(|az| wrap180(az - r.az).abs() < 24.0) {
            continue;
        }
        taken.push(r.az);
        out.push(spot(format!("the peak {} to the {}", far_words(r.crest.1), compass(r.az)), &r.crest, FEATURE_SHARE * r.crest.1, 1.2 + 0.5 * over.min(3.0), &[CamMode::Elevation3d, CamMode::Visible], format!(", {:.1}\u{b0} over the skyline beside it", over)));
    }
    if let Some(r) = rays.iter().max_by(|a, b| a.crest.1.total_cmp(&b.crest.1)).filter(|r| r.crest.1 >= 3000.0) {
        out.push(spot("the farthest ground in sight".to_string(), &r.crest, 0.08 * r.crest.1, 1.5, &[CamMode::Nir, CamMode::Visible], format!(", {} to the {}", far_words(r.crest.1), compass(r.az))));
    }
    if let Some(r) = rays.iter().max_by(|a, b| a.steep.0.total_cmp(&b.steep.0)).filter(|r| r.steep.0 >= 25.0) {
        out.push(spot("the steepest slope in sight".to_string(), &r.steep, FEATURE_SHARE * r.steep.1, 1.6, &[CamMode::Slope3d, CamMode::Visible], format!(", {:.0}\u{b0} steep, {} to the {}", r.steep.0, far_words(r.steep.1), compass(r.az))));
    }
    if let Some(r) = rays.iter().max_by(|a, b| a.low.0.total_cmp(&b.low.0)).filter(|r| r.low.0 >= 30.0) {
        out.push(spot("the ground far below".to_string(), &r.low, FEATURE_SHARE * r.low.1, 1.6, &[CamMode::Elevation3d, CamMode::Visible], format!(", {} down, {} to the {}", far_words(r.low.0), far_words(r.low.1), compass(r.az))));
    }
    out
}

/// The direction of the centre of the Milky Way (ICRF, a unit vector).
fn galactic_centre() -> V3 {
    let (ra, dec) = (GALACTIC_CENTRE.0 * DEG, GALACTIC_CENTRE.1 * DEG);
    V3::new(dec.cos() * ra.cos(), dec.cos() * ra.sin(), dec.sin())
}

/// The list as the auto camera takes it: the first of each name (it finds a thing again by its name), and what each is.
fn unique(items: Vec<Item>) -> (Vec<Interest>, Vec<Anchor>) {
    let (mut interests, mut anchors): (Vec<Interest>, Vec<Anchor>) = (Vec::new(), Vec::new());
    for i in items {
        if !interests.iter().any(|x| x.name == i.what.name) {
            interests.push(i.what);
            anchors.push(i.at);
        }
    }
    (interests, anchors)
}

/// Where the camera of the vehicle on show is at a moment, for the sky: its place (body-fixed, km from the centre of
/// Mars), the axes of its pictures and, on an orbiter, where that is.
struct Seat {
    pos: V3,
    enu: Enu,
    fix: Option<Fix>,
}

impl Game {
    fn seat(&self, tv: f64) -> Option<Seat> {
        if self.on_orbiter() {
            let fix = crate::orbiter::fix(&self.assets.astro, tv, self.vehicle)?;
            return Some(Seat { pos: fix.pos, enu: enu(fix.lon, fix.lat), fix: Some(fix) });
        }
        let cc = self.cond.as_ref()?;
        let site = &cc.cond.site;
        Some(Seat { pos: cc.cond.enu.u * ((surface_radius(site.lat) + site.alt_m) / 1000.0), enu: cc.cond.enu, fix: None })
    }

    /// Where a thing of the programme is from the vehicle on show at the moment `tv`, as an azimuth and an elevation
    /// (degrees): only that one thing is worked out. `None` when it is not to be seen then (it has set behind the skyline,
    /// Mars hides it, an orbiter stands too low over the place) and for a direction that is the vehicle's own.
    pub(super) fn anchor_dir_at(&self, at: Anchor, tv: f64) -> Option<(f64, f64)> {
        let seat = self.seat(tv)?;
        let astro = &self.assets.astro;
        let seen = |dir: V3, dist_km: f64| -> Option<(f64, f64)> {
            let (az, el) = az_el(dir);
            let (az, el) = (wrap360(az / DEG), el / DEG);
            let clear = match &seat.fix {
                Some(f) => !hidden_from(f.pos, (seat.enu.e * dir.x + seat.enu.n * dir.y + seat.enu.u * dir.z).unit(), dist_km),
                None => el > 0.0 && el > self.sim.mask.at(az) - 0.2,
            };
            clear.then_some((az, el))
        };
        match at {
            Anchor::Fixed => None,
            Anchor::Body(id) => {
                let et = et_from_unix(tv);
                match astro.mars_to(id, et) {
                    Some(v) => {
                        let rel = astro.frame(et).m.mulv(v) - seat.pos;
                        seen(seat.enu.local(rel).unit(), rel.norm())
                    }
                    // a moon of Mars beyond its kernel is where the sky of the pictures has it
                    None => self.sky_model().and_then(|m| m.discs.iter().find(|d| naif(d.name) == Some(id))).and_then(|d| seen(d.dir, f64::INFINITY)),
                }
            }
            Anchor::Stars(icrf) => seen(seat.enu.local(astro.frame(et_from_unix(tv)).m.mulv(icrf)).unit(), f64::INFINITY),
            Anchor::Craft(name) => match &seat.fix {
                Some(f) if name == ROVER_NAME => {
                    let p = self.sim.pose_at(tv);
                    let near = crate::orbview::rover_craft(f, &seat.enu, p.lon, p.lat, p.alt as f64).map_or(f.alt_m, |c| c.range_km * 1000.0);
                    let c = crate::orbview::rover_craft(f, &seat.enu, p.lon, p.lat, self.orbit_ground_height(p.lon, p.lat, near))?;
                    let (az, el) = az_el(c.dir);
                    Some((wrap360(az / DEG), el / DEG))
                }
                Some(f) => {
                    let other = ORBITERS.iter().copied().find(|o| *o != self.vehicle && (name == RELAY2_NAME) == (*o == Node::Mpo))?;
                    let c = crate::orbview::other_orbiter(f, &crate::orbiter::fix(astro, tv, other)?, &seat.enu, other == Node::Mpo)?;
                    let (az, el) = az_el(c.dir);
                    Some((wrap360(az / DEG), el / DEG))
                }
                None => {
                    let cc = self.cond.as_ref()?;
                    let c = crafts_in_sky(astro, &cc.cond, tv, &self.sim.pose_at(tv), self.eye_m()).into_iter().find(|c| c.name == name)?;
                    seen(c.dir, f64::INFINITY)
                }
            },
            Anchor::Ground { lon, lat, h_m } => match &seat.fix {
                Some(f) => {
                    let at = |h: f64| enu(lon, lat).u * ((surface_radius(lat) + h) / 1000.0);
                    let q = at(h_m);
                    if (f.pos - q).unit().dot(q.unit()) <= PLACE_UP_SIN {
                        return None;
                    }
                    // the ground as the picture of the moment draws it there
                    let q = if tv == self.view_time() { at(self.orbit_ground_height(lon, lat, (q - f.pos).norm() * 1000.0)) } else { q };
                    let (az, el) = az_el(seat.enu.local((q - f.pos).unit()));
                    Some((wrap360(az / DEG), el / DEG))
                }
                None => {
                    let p = self.sim.view_pose();
                    let world = self.terrain.gen.world;
                    let ((cx, cy), (px, py)) = (world.to_xy(p.lon, p.lat), world.to_xy(lon, lat));
                    let (dx, dy) = (px - cx, py - cy);
                    let d = dx.hypot(dy);
                    let eye = self.terrain.height(cx, cy) as f64 + self.eye_m();
                    (d > 1.0).then(|| (wrap360(dx.atan2(dy) / DEG), ((h_m - sag(d) - eye) / d).atan() / DEG))
                }
            },
        }
    }

    /// How many seconds a thing stays in sight from `tv` on, looked for every `step` seconds as far as `span` ahead
    /// (infinite: longer than that; 0: it is not in sight), and whether it is on its way up.
    fn stay(&self, at: Anchor, tv: f64, step: f64, span: f64) -> (f64, bool) {
        let Some((_, el)) = self.anchor_dir_at(at, tv) else { return (0.0, false) };
        let rising = self.anchor_dir_at(at, tv + 120.0).is_some_and(|d| d.1 > el);
        let mut t = step;
        while t <= span && self.anchor_dir_at(at, tv + t).is_some() {
            t += step;
        }
        if t > span {
            return (f64::INFINITY, rising);
        }
        let (mut lo, mut hi) = (t - step, t);
        for _ in 0..6 {
            let mid = 0.5 * (lo + hi);
            if self.anchor_dir_at(at, tv + mid).is_some() {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        (lo, rising)
    }

    /// `stay` as it was worked out last, or anew (at most `budget` things a call: the others are told of when their turn
    /// comes): the seconds left and whether the thing is on its way up.
    fn stay_of(&self, name: &str, at: Anchor, tv: f64, budget: &mut usize) -> Option<(f64, bool)> {
        let mut stays = self.prog.stays.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(&(until, rising, made)) = stays.get(name) {
            // what was not in sight is looked for again sooner
            if self.real_t >= made && self.real_t - made < if until > tv { STAY_AGE_S } else { 0.2 * STAY_AGE_S } {
                return Some(((until - tv).max(0.0), rising));
            }
        }
        if *budget == 0 {
            return None;
        }
        *budget -= 1;
        // the sky turns once a sol; a moon of Mars, an orbiter over the rover and the ground under an orbiter go by faster
        let (step, span) = match (self.vehicle, at) {
            (Node::Rover, Anchor::Craft(_)) => (15.0, 3600.0),
            (Node::Rover, Anchor::Body(BODY_PHOBOS)) => (120.0, 0.5 * SOL_S),
            (Node::Rover, _) => (600.0, SOL_S),
            (_, Anchor::Ground { .. }) | (_, Anchor::Craft(_)) => (20.0, 1800.0),
            (Node::Lmo, _) => (crate::comms::relay_period_s() / 90.0, crate::comms::relay_period_s()),
            (Node::Mpo, _) => (crate::comms::relay2_period_s() / 90.0, crate::comms::relay2_period_s()),
        };
        let (left, rising) = self.stay(at, tv, step, span);
        stays.insert(name.to_string(), (tv + left, rising, self.real_t));
        Some((left, rising))
    }

    /// What carries the data of the vehicle on show to Earth at the moment, by its name in the sky, and what to say of
    /// it: the Earth on the direct way, the first relay on a way through the others.
    fn carriers(&self) -> Vec<(&'static str, String)> {
        let link = match self.vehicle {
            Node::Rover => Some(self.sim.link),
            n => self.sim.orbiter(n).map(|o| o.link),
        };
        let Some(link) = link.filter(|l| l.up()) else { return Vec::new() };
        let name = |n: Node| match n {
            Node::Rover => ROVER_NAME,
            Node::Lmo => RELAY_NAME,
            Node::Mpo => RELAY2_NAME,
        };
        let time = span_words(link.owlt_s);
        let relay = link.route.relays().next();
        match relay {
            Some(relay) => vec![(name(relay), format!(", which passes the data on to Earth: {} on the way", time))],
            None => vec![("Earth", format!(", where the data go straight: {} at the speed of light", time))],
        }
    }

    /// The moons of a planet that stand beside its disc, or the body of the solar system that stands close to it, in
    /// words (" with Io and Europa"), and the view (degrees) that holds them with it.
    fn company(model: &SkyModel, g: &Globe, fit: f64) -> (String, f64) {
        let moons: &[&str] = match g.name {
            "Earth" => &["Moon"],
            "Jupiter" => &["Io", "Europa", "Ganymede", "Callisto"],
            "Saturn" => &["Titan", "Rhea", "Dione", "Tethys", "Iapetus", "Enceladus", "Mimas"],
            "Uranus" => &["Titania", "Oberon", "Ariel", "Umbriel", "Miranda"],
            "Neptune" => &["Triton"],
            "Pluto" => &["Charon"],
            _ => &[],
        };
        let apart = |d: V3| g.dir.cross(d).norm().atan2(g.dir.dot(d)) / DEG;
        let r = g.angular_radius() / DEG;
        let beside: Vec<(&str, f64)> = model.points.iter().filter(|p| moons.contains(&p.name)).map(|p| (p.name, apart(p.dir))).filter(|m| m.1 > 1.2 * r && m.1 < 3.0).take(4).collect();
        // the picture is half as high as it is wide: the farthest of them is well inside it
        let hold = |far: f64| (4.4 * far).clamp((1.5 * fit).min(WIDE_FOV), WIDE_FOV);
        if let Some(far) = beside.iter().map(|m| m.1).reduce(f64::max) {
            let names: Vec<&str> = beside.iter().map(|m| if m.0 == "Moon" { "the Moon" } else { m.0 }).collect();
            let words = match names.split_last() {
                Some((last, [])) => last.to_string(),
                Some((last, rest)) => format!("{} and {}", rest.join(", "), last),
                None => String::new(),
            };
            return (format!(" with {}", words), hold(far));
        }
        // two wanderers close together
        let near = model.points.iter().filter(|p| p.name != g.name && !moons.contains(&p.name) && p.mag < 6.0).map(|p| (p.name, apart(p.dir))).filter(|p| p.1 < 3.0 && p.1 > 1.2 * r).min_by(|a, b| a.1.total_cmp(&b.1));
        match near {
            Some((name, sep)) if !["Io", "Europa", "Ganymede", "Callisto", "Titan", "Moon"].contains(&g.name) => (format!(", {:.1}\u{b0} from {}", sep, name), hold(sep)),
            _ => (String::new(), WIDE_FOV),
        }
    }

    /// The bodies of the sky of the vehicle on show as the auto camera shows them: every body that K goes through
    /// (`sky_bodies`), each once and by its name there. A body with a face is framed by its disc (`autocam::fit_fov`)
    /// and has a look at the finest of its maps where they hold more than that frame shows (`body_kinds`); another
    /// vehicle is framed by its sphere of 2 m; a point of light has a narrow view with its surroundings and a galaxy,
    /// nebula or cluster one fitted to its size in the catalogue. Each says how long it stays (`left_s`): a body near
    /// the skyline, behind it, or still low on its way up has no turn now, and the stars none by day.
    pub(super) fn sky_items(&self) -> Vec<Item> {
        let Some(model) = self.sky_model() else { return Vec::new() };
        let tv = self.view_time();
        let orbit = self.orbit.sky.as_ref().filter(|s| self.on_orbiter() && s.node == self.vehicle);
        let lib = &self.assets.bodies;
        let widths = self.prog.maps.get();
        let crafts: Vec<Craft> = match (orbit, self.cond.as_ref()) {
            (Some(os), _) => os.crafts.clone(),
            (None, Some(cc)) => crafts_in_sky(&self.assets.astro, &cc.cond, tv, &self.sim.view_pose(), self.eye_m()),
            _ => Vec::new(),
        };
        let limb = orbit.map_or(0.0, |os| -(MARS_A / 1000.0 / os.fix.pos.norm()).clamp(-1.0, 1.0).acos() / DEG);
        // how far (degrees) a direction is clear of the skyline, or of the air over the limb of Mars
        let room = |az: f64, el: f64| match orbit {
            Some(_) => el - limb - ORBIT_AIR_DEG + CLEAR_DEG,
            None => el - self.sim.mask.at(az),
        };
        let listed = |dir: V3, dist_km: f64| match orbit {
            Some(os) => !hidden_from(os.fix.pos, (os.enu.e * dir.x + os.enu.n * dir.y + os.enu.u * dir.z).unit(), dist_km),
            None => dir.z > 0.0,
        };
        // the stars and the faint points show at night, and in space
        let dark = orbit.is_some() || model.sun_el < (-3.0f32).to_radians() || model.lux_total < 400.0;
        let link = self.carriers();
        let mut budget = if orbit.is_some() { 2 } else { 6 };
        let mut out: Vec<Item> = Vec::new();
        let mut put = |name: &'static str, at: Anchor, dir: V3, mut what: Interest, shows: bool| {
            let (az, el) = az_el(dir);
            let (az, el) = (wrap360(az / DEG), el / DEG);
            // the rover is on the ground, in front of Mars: its place is what the look is at
            let clear = if orbit.is_some() && at == Anchor::Craft(ROVER_NAME) { f64::INFINITY } else { room(az, el) - what.radius };
            let (left, rising) = self.stay_of(name, at, tv, &mut budget).unwrap_or((f64::INFINITY, false));
            what.left_s = if !shows || clear < CLEAR_DEG || (orbit.is_none() && rising && clear < WELL_UP_DEG) { 0.0 } else { left };
            what.note += &match orbit {
                None if left < 0.5 * SOL_S => format!(", {:.0}\u{b0} up, sets in {}", el, span_words(left)),
                None => format!(", {:.0}\u{b0} up", el),
                Some(_) if left < 3600.0 => format!(", behind Mars in {}", span_words(left)),
                Some(_) => String::new(),
            };
            if let Some((_, words)) = link.iter().find(|l| l.0 == name) {
                what.note += words;
                what.weight *= 2.5;
            }
            out.push(Item { what: Interest { name: name.to_string(), az, el, sky: true, ..what }, at });
        };
        for c in &crafts {
            let r = c.angular_radius() / DEG;
            let what = Interest { fov: fit_fov(r), radius: r, wide: WIDE_FOV, weight: 4.0, modes: vec![CamMode::Visible], note: format!(", {} away", crate::pages::sky_distance(c.range_km)), ..Interest::default() };
            put(c.name, Anchor::Craft(c.name), c.dir, what, true);
        }
        for b in model.all_bodies(&[]) {
            let globe = model.globes.iter().find(|g| g.name == b.name);
            if !listed(b.dir, globe.map_or(f64::INFINITY, |g| g.dist_km)) {
                continue;
            }
            let weight = match b.name {
                "Sun" => 1.2,
                "Phobos" | "Deimos" => 2.5,
                _ => (1.8 - 0.35 * b.mag as f64).clamp(0.4, 2.2),
            };
            let at = naif(b.name).map_or(Anchor::Fixed, Anchor::Body);
            match globe.filter(|g| lib.has(g.body)) {
                Some(g) => {
                    let r = g.angular_radius() / DEG;
                    let fov = fit_fov(r);
                    let (modes, texels) = body_kinds(lib, widths, g.body);
                    // a texel of a map round the body, or of the picture of the Sun's disc, as the camera sees it
                    let texel = texels.map(|n| (if g.body == Body::Sun { 2.0 * crate::globe::SUN_PICTURE_REACH * r } else { TAU * r }) / n as f64);
                    let (note, wide) = Self::company(model, g, fov);
                    put(b.name, at, b.dir, Interest { fov, radius: r, deep: texel.map_or(0.0, |t| texel_fov_at(t, self.auto_width)), wide, weight: 1.5 * weight, modes, note, ..Interest::default() }, true);
                }
                None => put(b.name, at, b.dir, Interest { fov: POINT_FOV, wide: WIDE_FOV, weight, modes: vec![CamMode::LowLight], ..Interest::default() }, dark),
            }
        }
        if let Some(cat) = self.assets.sky.as_ref().map(|s| &s.catalog) {
            for n in &cat.named {
                let icrf = V3::new(n.dir[0], n.dir[1], n.dir[2]);
                let dir = model.to_local.mulv(icrf);
                if !listed(dir, f64::INFINITY) {
                    continue;
                }
                let what = match n.deep {
                    Some(kind) => {
                        let size = (n.major_deg as f64).max(0.02);
                        let words = match kind {
                            DeepKind::Galaxy => ", a galaxy",
                            DeepKind::OpenCluster => ", an open cluster",
                            DeepKind::GlobularCluster => ", a globular cluster",
                            DeepKind::Nebula => ", a nebula",
                            DeepKind::ReflectionNebula => ", a reflection nebula",
                            DeepKind::PlanetaryNebula => ", a planetary nebula",
                        };
                        Interest { fov: (3.2 * size).clamp(0.05, WIDE_FOV), radius: 0.5 * size, wide: WIDE_FOV, weight: (1.6 - 0.2 * n.mag as f64).clamp(0.3, 1.2), modes: vec![CamMode::LowLight], note: words.to_string(), ..Interest::default() }
                    }
                    None => Interest { fov: POINT_FOV, wide: WIDE_FOV, weight: 0.6 * (1.8 - 0.35 * n.mag as f64).clamp(0.4, 2.2), modes: vec![CamMode::LowLight], ..Interest::default() },
                };
                put(n.name, Anchor::Stars(icrf), dir, what, dark);
            }
        }
        out
    }

    /// What the moons of Mars are about to do within ten minutes, seen from the vehicle on show: one that goes into the
    /// shadow of Mars, one that crosses the Sun. Such a thing cannot wait (`left_s`).
    fn moon_events(&self, tv: f64) -> Vec<Item> {
        let (astro, mut out) = (&self.assets.astro, Vec::new());
        let Some(model) = self.sky_model() else { return out };
        let vector = |(az, el): (f64, f64)| V3::new((az * DEG).sin() * (el * DEG).cos(), (az * DEG).cos() * (el * DEG).cos(), (el * DEG).sin());
        for (id, name) in [(BODY_PHOBOS, "Phobos"), (BODY_DEIMOS, "Deimos")] {
            let Some(here) = self.anchor_dir_at(Anchor::Body(id), tv) else { continue };
            let Some(disc) = model.discs.iter().find(|d| d.name == name) else { continue };
            let r = disc.radius / DEG;
            let shadow = |t: f64| {
                let et = et_from_unix(t);
                match (astro.mars_to(BODY_SUN, et), astro.mars_to(id, et)) {
                    (Some(sun), Some(m)) => {
                        let along = m.dot(sun.unit());
                        along < 0.0 && (m - sun.unit() * along).norm() < MARS_A / 1000.0
                    }
                    _ => false,
                }
            };
            if !shadow(tv) {
                if let Some(k) = (1..=30).find(|k| shadow(tv + 20.0 * *k as f64)) {
                    let left = 20.0 * k as f64;
                    out.push(Item::new(&format!("{} going into the shadow of Mars", name), Anchor::Body(id), here, fit_fov(r), 5.0).with(|i| {
                        i.radius = r;
                        i.wide = WIDE_FOV;
                        i.left_s = left + 20.0;
                        i.modes = vec![CamMode::Visible];
                        i.note = format!(", in {}", span_words(left));
                    }));
                }
            }
            // across the Sun: the two discs touch at some moment of the next ten minutes
            let touch = model.sun_radius as f64 / DEG + r;
            let apart = |t: f64| match (self.anchor_dir_at(Anchor::Body(BODY_SUN), t), self.anchor_dir_at(Anchor::Body(id), t)) {
                (Some(s), Some(m)) => {
                    let (s, m) = (vector(s), vector(m));
                    Some(s.cross(m).norm().atan2(s.dot(m)) / DEG)
                }
                _ => None,
            };
            if apart(tv).is_some_and(|a| a < 5.0) {
                let on: Vec<f64> = (0..=120).map(|k| 5.0 * k as f64).filter(|t| apart(tv + t).is_some_and(|a| a < touch)).collect();
                if let (Some(first), Some(last), Some(sun)) = (on.first(), on.last(), self.anchor_dir_at(Anchor::Body(BODY_SUN), tv)) {
                    out.push(Item::new(&format!("{} crossing the Sun", name), Anchor::Body(BODY_SUN), sun, fit_fov(model.sun_radius as f64 / DEG), 6.0).with(|i| {
                        i.left_s = last + 30.0;
                        i.modes = vec![CamMode::Visible];
                        i.note = if *first > 0.0 { format!(", in {}", span_words(*first)) } else { ", now".to_string() };
                    }));
                }
            }
        }
        out
    }

    /// What the moons were found to be about to do (`moon_events`), where they are now and with the time that is left.
    fn event_items(&self, tv: f64) -> Vec<Item> {
        let since = self.real_t - self.prog.events_at;
        self.prog.events.iter().filter_map(|e| self.anchor_dir_at(e.at, tv).map(|(az, el)| Item { what: Interest { az, el, left_s: e.what.left_s - since, ..e.what.clone() }, at: e.at })).collect()
    }

    /// What the sky and the weather of the rover do at the moment: the Sun on the skyline, the twilight after it, the
    /// clouds, the fog, the dust and the frost where the weather has them, the Milky Way over the horizon at night, and
    /// what the moons are about to do (`moon_events`).
    fn rover_events(&self, cc: &CondCache, horizon: &HorizonMask) -> Vec<Item> {
        let (model, env) = (&cc.cond.model, &cc.cond.env);
        let (sun_az, sun_el) = az_el(model.sun);
        let (sun_az, sun_el) = (wrap360(sun_az / DEG), sun_el / DEG);
        let over = sun_el - horizon.at(sun_az);
        let morning = cc.cond.sky.ltst_h < 12.0;
        // the Sun climbs and sinks as the planet turns, slower far from the equator
        let rate = 360.0 / SOL_S * (cc.cond.site.lat * DEG).cos().abs().max(0.2);
        let fixed = |name: &str, az: f64, el: f64, fov: f64, weight: f64, modes: &[CamMode], note: String| Item::new(name, Anchor::Fixed, (wrap360(az), el), fov, weight).with(|i| {
            i.modes = modes.to_vec();
            i.note = note;
        });
        let mut out = Vec::new();
        if (-0.3..8.0).contains(&over) && model.e_dir_n > 0.0 {
            let left = if morning { (8.0 - over) / rate } else { over.max(0.0) / rate + 60.0 };
            out.push(Item::new(if morning { "the sunrise" } else { "the sunset" }, Anchor::Body(BODY_SUN), (sun_az, sun_el.max(0.1)), 38.0, 4.0).with(|i| {
                i.wide = 80.0;
                i.left_s = left;
                i.modes = vec![CamMode::Visible];
                i.note = format!(", the Sun {:.0}\u{b0} over the skyline", over.max(0.0));
            }));
        } else if over < -0.3 && sun_el > -12.0 {
            let mut glow = fixed(if morning { "the dawn" } else { "the twilight" }, sun_az, horizon.at(sun_az) + 8.0, 75.0, 2.5, &[CamMode::Visible, CamMode::LowLight], format!(", the Sun {:.0}\u{b0} under the horizon", -sun_el));
            glow.what.left_s = if morning { (-sun_el).max(0.0) / rate + 60.0 } else { (sun_el + 12.0) / rate };
            out.push(glow);
        }
        let c = &env.clouds;
        let kind = match c.kind {
            crate::env::CloudKind::Cirrus => "thin ice clouds",
            crate::env::CloudKind::Orographic => "clouds off the volcano",
            crate::env::CloudKind::PolarHood => "the polar hood",
            crate::env::CloudKind::Noctilucent => "night-shining clouds",
            crate::env::CloudKind::Fog => "ice fog",
            crate::env::CloudKind::Clear => "",
        };
        if c.kind == crate::env::CloudKind::Fog && c.cover > 0.2 {
            out.push(fixed("the fog", sun_az + 150.0, horizon.at(sun_az + 150.0) + 3.0, 60.0, 2.0, &[CamMode::Visible, CamMode::Nir], format!(", {}", kind)));
        } else if !kind.is_empty() && c.cover > 0.15 && c.tau > 0.01 {
            out.push(fixed("the clouds", c.wind_dir_deg as f64, 38.0, 85.0, 1.5 + c.cover as f64, &[CamMode::Visible, CamMode::Uv], format!(", {}", kind)));
        }
        if env.tau > 1.2 {
            out.push(fixed("the dust in the air", sun_az, sun_el.clamp(12.0, 40.0), 90.0, 2.0, &[CamMode::Visible, CamMode::Nir], format!(", opacity {:.1}", env.tau)));
        }
        if env.dust_devil {
            let mut devil = fixed("the dust devil", env.wind_dir_deg as f64 + 180.0, horizon.at(env.wind_dir_deg as f64 + 180.0) + 4.0, 70.0, 4.0, &[CamMode::Visible], ", passing the rover".to_string());
            devil.what.left_s = 180.0;
            out.push(devil);
        }
        if env.frost || env.ice_cover > 0.05 {
            out.push(fixed("the frost on the ground", self.sim.view_pose().heading as f64 - 40.0, -12.0, 55.0, 1.8, &[CamMode::Visible, CamMode::Thermal], String::new()));
        }
        // the Milky Way over the land, at night: its centre between the skyline and half way up
        if sun_el < -12.0 {
            let icrf = galactic_centre();
            let (az, el) = az_el(model.to_local.mulv(icrf));
            let (az, el) = (wrap360(az / DEG), el / DEG);
            if el > horizon.at(az) + 5.0 && el < 40.0 {
                out.push(Item::new("the Milky Way", Anchor::Stars(icrf), (az, el), 85.0, 2.0).with(|i| {
                    i.modes = vec![CamMode::LowLight];
                    i.note = format!(", its centre {:.0}\u{b0} up", el);
                }));
            }
        }
        out
    }

    /// What there is around the rover for the auto camera to show, and what each thing is: the bodies of the sky
    /// (`sky_items`), what the sky and the weather do at the moment (`rover_events`), the machines of the catalogue and
    /// the places of the New game list that the camera draws (within `CAMERA_RANGE_M`) and that are in line of sight over
    /// the ground (`in_sight`: a machine by its size, a place by a few hundred metres), what the search of the ground
    /// found (`features`), the ground at the wheels, the track behind the rover, the highest ridge of the skyline and the
    /// way the rover is going. A place or a machine whose 5 m imagery is not on this computer waits for it as from an
    /// orbiter (`orbit_show`). `None` until the sky has been drawn once.
    pub(super) fn rover_show(&self) -> Option<(Surroundings, Vec<Anchor>)> {
        let cc = self.cond.as_ref()?;
        let pose = self.sim.view_pose();
        let world = self.terrain.gen.world;
        let (cx, cy) = world.to_xy(pose.lon, pose.lat);
        let eye = self.terrain.height(cx, cy) as f64 + self.eye_m();
        let horizon = self.sim.mask.clone();
        let tv = self.sim.view_time();
        let mut items = self.sky_items();
        items.extend(self.rover_events(cc, &horizon));
        items.extend(self.event_items(tv));
        // a place on the ground from the camera: its bearing, its elevation, how far it is and its height (`up_m` over the
        // ground), when the camera draws it and nothing stands in the way of it or of what is `slack_m` above it
        let sight = |lon: f64, lat: f64, up_m: f64, slack_m: f64| -> Option<(f64, f64, f64, f64)> {
            if dist_bearing(pose.lon, pose.lat, lon, lat).0 > CAMERA_RANGE_M {
                return None;
            }
            let (px, py) = world.to_xy(lon, lat);
            let (dx, dy) = (px - cx, py - cy);
            let d = dx.hypot(dy);
            // one right under the camera is not worth turning to
            if d < 20.0 {
                return None;
            }
            let h = self.terrain.height(px, py) as f64 + up_m;
            in_sight(&self.terrain, (cx, cy, eye), (px, py, h + slack_m)).then(|| (wrap360(dx.atan2(dy) / DEG), ((h - sag(d) - eye) / d).atan() / DEG, d, h))
        };
        // the 5 m imagery of a place is not on this computer and can be had: the place waits for it
        let ctx = &self.assets.geo.ctx;
        let awaited = |lon: f64, lat: f64| !ctx.is_offline() && TileId::containing(lon, lat).is_some_and(|t| !ctx.is_ready(t));
        for p in self.sim.catalog.all_at(tv, pose.lon, pose.lat) {
            let o = &self.sim.catalog.items[p.idx];
            let Some((az, el, d, h)) = sight(p.lon, p.lat, 1.0, 0.0) else { continue };
            let fov = if d <= MACHINE_DRAWN_M { fit_fov(1.6 * (o.radius as f64 / d).atan() / DEG) } else { ground_fov(PLACE_FRAME_M, d) };
            let weight = 3.0 * (1.0 - d / AUTO_LOOK_RANGE_M).max(0.2) * if p.active { 1.5 } else { 1.0 };
            items.push(Item::new(&o.name, Anchor::Ground { lon: p.lon, lat: p.lat, h_m: h }, (az, el), fov, weight).with(|i| {
                i.coming = awaited(p.lon, p.lat);
                // These are 3D models. After framing the whole machine, inspect its centre at full zoom.
                i.deep = CameraView::FOV_MIN;
                i.wide = 55.0;
                i.modes = if p.active { vec![CamMode::Radar, CamMode::Thermal, CamMode::Visible] } else { vec![CamMode::Radar, CamMode::Visible] };
                i.note = format!(", {}, {} away", o.kind.label(), far_words(d));
            }));
        }
        for p in PRESETS.iter() {
            // a place is some hundred metres of land: a summit that its own shoulder hides from below is in sight all the same
            let Some((az, el, d, h)) = sight(p.lon, p.lat, 2.0, 0.25 * PLACE_FRAME_M) else { continue };
            if d < 2.0 * PLACE_FRAME_M {
                continue;
            }
            items.push(Item::new(p.name, Anchor::Ground { lon: p.lon, lat: p.lat, h_m: h }, (az, el), ground_fov(PLACE_FRAME_M, d), 1.5).with(|i| {
                i.coming = awaited(p.lon, p.lat);
                i.wide = 55.0;
                i.modes = vec![CamMode::Thermal, CamMode::Elevation3d, CamMode::Visible];
                i.note = format!(", {} away", far_words(d));
            }));
        }
        items.extend(self.prog.features.iter().filter_map(|f| {
            let (az, el) = self.anchor_dir_at(f.at, tv)?;
            Some(Item { what: Interest { az, el, ..f.what.clone() }, at: f.at })
        }));
        let heading = pose.heading as f64;
        // the ground at the wheels in a close view: its rocks and ripples
        items.push(Item::new("the ground at the wheels", Anchor::Fixed, (wrap360(heading + 40.0), (self.cam.el_min + 8.0).max(-34.0)), 24.0, 1.2).with(|i| i.modes = vec![CamMode::Lidar, CamMode::Visible]));
        // the track behind the rover: the place it passed some 30 m back
        let passed = self.sim.track_visible().iter().rev().map(|s| s.v).find(|p| dist_bearing(pose.lon, pose.lat, p.lon, p.lat).0 > 30.0);
        if let Some((p, (az, el, d, h))) = passed.and_then(|p| sight(p.lon, p.lat, 0.0, 0.0).map(|s| (p, s))).filter(|s| s.1 .2 < 400.0) {
            items.push(Item::new("the track behind the rover", Anchor::Ground { lon: p.lon, lat: p.lat, h_m: h }, (az, el), ground_fov(40.0, d).max(20.0), if pose.speed > 0.1 { 2.0 } else { 1.0 }).with(|i| i.modes = vec![CamMode::Elevation3d, CamMode::Visible]));
        }
        let (ridge_az, ridge_el) = horizon.el_deg.iter().enumerate().fold((0.0, 0.0), |best, (i, e)| if *e as f64 > best.1 { (i as f64 * MASK_STEP_DEG, *e as f64) } else { best });
        if ridge_el > 3.0 {
            items.push(Item::new("the highest ridge", Anchor::Fixed, (ridge_az, ridge_el), 45.0, 1.5 + (ridge_el / 10.0).min(1.5)));
        }
        items.push(Item::new("the way ahead", Anchor::Fixed, (wrap360(heading), horizon.at(heading)), 70.0, if pose.speed > 0.1 { 2.5 } else { 0.8 }));
        let (interests, anchors) = unique(items);
        Some((Surroundings::rover(horizon, cc.cond.model.sun_el > 0.0, interests), anchors))
    }

    /// The highest and the lowest ground and the weather in the part of Mars that an orbiter sees well (where it stands
    /// 20 degrees and more over the horizon), from the global map and the weather of the planet: looked for anew every 20
    /// seconds.
    fn orbit_below(&self, fix: &Fix) -> Vec<Item> {
        let mut kept = self.prog.below.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((at, node, items)) = kept.as_ref() {
            if *node == self.vehicle && self.real_t >= *at && self.real_t - at < 20.0 {
                return items.clone();
            }
        }
        let mut out = Vec::new();
        let r = MARS_A / 1000.0;
        // the arc of Mars from the place below to where the orbiter stands 20 degrees up
        let rho = ((r / fix.pos.norm() * (20.0 * DEG).cos()).clamp(-1.0, 1.0).acos() / DEG - 20.0).max(1.0);
        let step = (rho / 40.0).max(0.125);
        let n = (rho / step).floor() as i64;
        let places = (-n..=n).flat_map(|i| (-n..=n).map(move |j| (i as f64 * step, j as f64 * step))).filter(|p| p.0.hypot(p.1) <= rho).map(|(e, nn)| destination(fix.lon, fix.lat, e.atan2(nn) / DEG, e.hypot(nn) * M_PER_DEG));
        let overview = self.assets.overview();
        let weather = self.orbit_weather();
        let (mut high, mut low, mut dust, mut cloud) = ((f64::MIN, 0.0, 0.0), (f64::MAX, 0.0, 0.0), (0.0f32, 0.0, 0.0), (0.0f32, 0.0, 0.0));
        for (lon, lat) in places {
            if let Some(o) = overview.as_ref() {
                let h = o.elevation(lon, lat) as f64;
                if h > high.0 {
                    high = (h, lon, lat);
                }
                if h < low.0 {
                    low = (h, lon, lat);
                }
            }
            if let Some(w) = weather.as_ref() {
                let [tau, cover, cloud_tau, _] = w.at(lon, lat);
                if tau > dust.0 {
                    dust = (tau, lon, lat);
                }
                if cover * cloud_tau.min(1.0) > cloud.0 {
                    cloud = (cover * cloud_tau.min(1.0), lon, lat);
                }
            }
        }
        let place = |name: String, (lon, lat): (f64, f64), h_m: f64, note: String, modes: &[CamMode]| Item::new(&name, Anchor::Ground { lon, lat, h_m }, (0.0, 0.0), 30.0, 1.8).with(|i| {
            i.modes = modes.to_vec();
            i.note = note;
        });
        if high.0 >= 3000.0 {
            out.push(place(format!("the high ground at {}", place_words(high.1, high.2)), (high.1, high.2), high.0, format!(", {:.1} km up", high.0 / 1000.0), &[CamMode::Elevation3d, CamMode::Thermal, CamMode::Visible]));
        }
        if low.0 <= -3000.0 {
            out.push(place(format!("the low ground at {}", place_words(low.1, low.2)), (low.1, low.2), low.0, format!(", {:.1} km down", -low.0 / 1000.0), &[CamMode::Elevation3d, CamMode::Thermal, CamMode::Visible]));
        }
        let mean = weather.as_ref().map_or(0.0, |w| w.mean_tau);
        if dust.0 > 1.0 && dust.0 > 2.0 * mean {
            out.push(place(format!("the dust storm at {}", place_words(dust.1, dust.2)), (dust.1, dust.2), 10_000.0, format!(", opacity {:.1}", dust.0), &[CamMode::Nir, CamMode::Thermal, CamMode::Visible]));
        }
        if cloud.0 > 0.25 {
            out.push(place(format!("the clouds at {}", place_words(cloud.1, cloud.2)), (cloud.1, cloud.2), 20_000.0, String::new(), &[CamMode::Visible, CamMode::Uv]));
        }
        *kept = Some((self.real_t, self.vehicle, out.clone()));
        out
    }

    /// What there is around the orbiter on show for the auto camera to show, and what each thing is: the limb of Mars
    /// all round as its skyline; the bodies of the sky that Mars does not hide (`sky_items`: the rover and the other
    /// orbiter among them, at the view that shows their 2 m); the places of the New game list and the machines of the
    /// catalogue that see the orbiter 30 degrees and more over their horizon; the highest and the lowest ground, a dust
    /// storm and the clouds in view (`orbit_below`); the polar caps, the line between day and night, the night side; the
    /// Milky Way; the ground straight below and the limb ahead on the ground track.
    ///
    /// A look at a place frames it with the pixels that the global maps give (`vehicles::AUTO_ORBIT_FP_M`) and goes down
    /// to the 5 m imagery (one of its pixels to a pixel of the picture) where the tile of the place is on this computer.
    /// Where it is not, the place waits for it (`Interest::coming`): the programme asks for the tiles of such places ahead,
    /// a few at a time (`ask_ahead`), shows the other things meanwhile and the place when its tile has come; a place that
    /// is looked at all the same (nothing else is left) is looked at down to that zoom too, where its pictures ask for the
    /// tile as the operator's own zoom does (`want_close_imagery`). Offline nothing is asked for and no look goes closer
    /// than the global maps give. The looks that are not at a place keep pixels no finer than that, as before. `None`
    /// until the orbiter has drawn its first picture.
    pub(super) fn orbit_show(&self) -> Option<(Surroundings, Vec<Anchor>)> {
        let os = self.orbit.sky.as_ref().filter(|s| s.node == self.vehicle)?;
        let fix = &os.fix;
        let dip = (MARS_A / 1000.0 / fix.pos.norm()).clamp(-1.0, 1.0).acos() / DEG;
        let limb = -dip;
        let w = self.auto_width as f64;
        let floor_fov = (2.0 * (vehicles::AUTO_ORBIT_FP_M * w / 2.0 / fix.alt_m.max(1.0)).atan() / DEG).clamp(1.0, 60.0);
        let disc_fov = (2.4 * (90.0 - dip)).max(2.0 * floor_fov).min(70.0);
        let tv = self.view_time();
        let overview = self.assets.overview();
        let height = |lon: f64, lat: f64| overview.as_ref().map_or(0.0, |o| o.elevation(lon, lat) as f64);
        // a place from here: its bearing and elevation, how far it is (m) and how high the orbiter stands over it (a sine)
        let toward = |lon: f64, lat: f64, h_m: f64| {
            let q = enu(lon, lat).u * ((surface_radius(lat) + h_m) / 1000.0);
            let up = (fix.pos - q).unit().dot(q.unit());
            (up > PLACE_UP_SIN).then(|| {
                let (az, el) = az_el(os.enu.local((q - fix.pos).unit()));
                (wrap360(az / DEG), el / DEG, (q - fix.pos).norm() * 1000.0, up)
            })
        };
        // the view in which a pixel of the picture is `fp_m` metres of ground that far away
        let view = |fp_m: f64, range_m: f64| texel_fov_at(fp_m / range_m / DEG, self.auto_width).min(60.0);
        let ctx = &self.assets.geo.ctx;
        let mut budget = 3;
        let mut items = self.sky_items();
        items.extend(self.event_items(tv));
        let mut placed: Vec<(f64, f64)> = Vec::new();
        let mut ground = |items: &mut Vec<Item>, placed: &mut Vec<(f64, f64)>, name: &str, (lon, lat): (f64, f64), h_m: f64, weight: f64, note: String, asks: bool| {
            let Some((az, el, range, up)) = toward(lon, lat, h_m) else { return };
            let at = Anchor::Ground { lon, lat, h_m };
            let tile = TileId::containing(lon, lat);
            let ready = tile.is_some_and(|t| ctx.is_ready(t));
            // its 5 m imagery is here, or it is on its way or can be asked for, or the place is left as the global maps have it
            let coming = asks && !ready && !ctx.is_offline() && tile.is_some();
            let fit = view(vehicles::AUTO_ORBIT_FP_M, range);
            let left = self.stay_of(name, at, tv, &mut budget).map_or(f64::INFINITY, |s| s.0);
            placed.push((lon, lat));
            items.push(Item::new(name, at, (az, el), fit, weight * (0.5 + up)).with(|i| {
                i.deep = if ready || coming { view(crate::ctx::PIXEL_M, range) } else { 0.0 };
                i.coming = coming;
                i.wide = (3.0 * fit).clamp(20.0, 60.0);
                i.left_s = left;
                i.modes = vec![CamMode::Elevation3d, CamMode::Thermal, CamMode::Visible];
                i.note = format!("{}, {} away", note, crate::pages::sky_distance(range / 1000.0));
            }));
        };
        for p in PRESETS.iter() {
            ground(&mut items, &mut placed, p.name, (p.lon, p.lat), height(p.lon, p.lat), 2.0, String::new(), true);
        }
        // a machine beside a place that is listed is shown with it
        for p in self.sim.catalog.all_at(tv, fix.lon, fix.lat) {
            let o = &self.sim.catalog.items[p.idx];
            if !placed.iter().any(|q| dist_bearing(q.0, q.1, p.lon, p.lat).0 < 5000.0) {
                ground(&mut items, &mut placed, &o.name, (p.lon, p.lat), height(p.lon, p.lat), if p.active { 3.0 } else { 2.0 }, format!(", {}", o.kind.label()), true);
            }
        }
        for f in self.orbit_below(fix) {
            let Anchor::Ground { lon, lat, h_m } = f.at else { continue };
            if !placed.iter().any(|q| dist_bearing(q.0, q.1, lon, lat).0 < 150_000.0) {
                ground(&mut items, &mut placed, &f.what.name, (lon, lat), h_m, f.what.weight, f.what.note.clone(), false);
                if let Some(i) = items.last_mut().filter(|i| i.what.name == f.what.name) {
                    i.what.modes = f.what.modes.clone();
                }
            }
        }
        // the polar caps, the line between day and night, and the night side
        let wide_place = |name: &str, (lon, lat): (f64, f64), across_m: f64, weight: f64, modes: &[CamMode], note: &str| {
            toward(lon, lat, height(lon, lat)).map(|(az, el, range, _)| {
                Item::new(name, Anchor::Ground { lon, lat, h_m: height(lon, lat) }, (az, el), view(across_m / w, range).max(view(vehicles::AUTO_ORBIT_FP_M, range)), weight).with(|i| {
                    i.wide = disc_fov;
                    i.modes = modes.to_vec();
                    i.note = note.to_string();
                })
            })
        };
        items.extend(wide_place("the north polar cap", (0.0, 90.0), 1.2e6, 2.5, &[CamMode::Thermal, CamMode::Elevation3d, CamMode::Visible], ""));
        items.extend(wide_place("the south polar cap", (0.0, -90.0), 1.2e6, 2.5, &[CamMode::Thermal, CamMode::Elevation3d, CamMode::Visible], ""));
        let below = fix.pos.unit();
        let noon = below.dot(fix.sun).clamp(-1.0, 1.0).acos() / DEG;
        let to_sun = (fix.sun - below * below.dot(fix.sun)).unit();
        // where the Sun stands on the horizon, the nearest of it: from the place below towards the Sun, or away from it
        let edge = (below * ((90.0 - noon).abs() * DEG).cos() + to_sun * ((noon - 90.0) * DEG).sin()).unit();
        let lonlat = |q: V3| (q.y.atan2(q.x) / DEG, q.z.clamp(-1.0, 1.0).asin() / DEG);
        if to_sun.norm() > 0.5 {
            items.extend(wide_place("the edge of the night", lonlat(edge), 8.0e5, 2.5, &[CamMode::Thermal, CamMode::LowLight, CamMode::Visible], ", where the Sun is on the horizon"));
            let night = (below * (0.5 * dip * DEG).cos() - to_sun * (0.5 * dip * DEG).sin()).unit();
            if night.dot(fix.sun) < -0.1 {
                items.extend(wide_place("the night side", lonlat(night), 1.5e6, 2.0, &[CamMode::LowLight, CamMode::Thermal], ", the ground as it cools"));
            }
        }
        // the Milky Way, where its centre stands well clear of Mars
        let (way_az, way_el) = az_el(os.model.to_local.mulv(galactic_centre()));
        if way_el / DEG - limb > 35.0 {
            items.push(Item::new("the Milky Way", Anchor::Stars(galactic_centre()), (wrap360(way_az / DEG), way_el / DEG), 70.0, 2.0).with(|i| i.modes = vec![CamMode::LowLight]));
        }
        // the ground below a low orbiter is another ground within minutes: it does not wait
        let below_s = fix.alt_m * (0.5 * disc_fov * DEG).tan() / (fix.speed_kms * 1000.0).max(1.0);
        items.push(Item::new("the ground below", Anchor::Fixed, (wrap360(fix.heading_deg), -90.0), disc_fov, 2.5).with(|i| i.left_s = below_s.max(60.0)));
        items.push(Item::new("the limb ahead", Anchor::Fixed, (wrap360(fix.heading_deg), limb + 4.0), 50.0, 2.0));
        // the air over the limb where the Sun stands near it
        let (sun_az, sun_el) = az_el(os.enu.local(fix.sun));
        if (sun_el / DEG - limb).abs() < 25.0 {
            items.push(Item::new("the limb towards the Sun", Anchor::Fixed, (wrap360(sun_az / DEG), limb + 1.5), 14.0, 2.0).with(|i| {
                i.wide = 50.0;
                i.modes = vec![CamMode::Visible];
                i.note = ", the air of Mars against the light".to_string();
            }));
        }
        let (interests, anchors) = unique(items);
        let horizon = HorizonMask { x: 0.0, y: 0.0, mast: 0.0, el_deg: [limb as f32; MASK_N] };
        Some((Surroundings { horizon, sun_up: fix.sunlit, interests, floor: -90.0, ground: (-90.0, (limb - 2.0).max(-89.0)), ground_fov: (floor_fov, disc_fov), vantage: vehicles::index(self.vehicle) }, anchors))
    }

    /// The searches of the programme that go a little at a time, once a frame: one bearing more of the ground around the
    /// rover (a whole round of them gives its `features`, and the round begins again after `SCAN_AGAIN_S`, or when the
    /// ground was built again or the camera mast has moved), what the moons of Mars are about to do every `EVENTS_S`,
    /// and the sizes of the maps of the bodies, once, in a thread of their own.
    pub(super) fn programme_step(&mut self) {
        if !self.prog.maps_asked {
            self.prog.maps_asked = true;
            let (slot, data) = (self.prog.maps.clone(), self.assets.data.clone());
            std::thread::spawn(move || {
                let _ = slot.set(map_widths(&data));
            });
        }
        if self.prog.seat != Some(self.vehicle) {
            self.prog.seat = Some(self.vehicle);
            self.prog.current = None;
            self.prog.said.clear();
            self.prog.events.clear();
            self.prog.events_at = f64::NEG_INFINITY;
            // how long a thing stays in sight is another matter from another vehicle
            self.prog.stays.lock().unwrap_or_else(|e| e.into_inner()).clear();
        }
        let tv = self.view_time();
        if self.real_t - self.prog.events_at >= EVENTS_S || self.real_t < self.prog.events_at {
            self.prog.events = self.moon_events(tv);
            self.prog.events_at = self.real_t;
        }
        if self.page == Page::Camera && (self.real_t - self.prog.ahead_at >= (self.detail_time * (2.0 / 3.0)).max(0.1) || self.real_t < self.prog.ahead_at) {
            self.prog.ahead_at = self.real_t;
            self.ask_ahead();
        }
        if self.on_orbiter() {
            return;
        }
        let pose = self.sim.view_pose();
        let (x, y) = self.terrain.gen.world.to_xy(pose.lon, pose.lat);
        let eye = self.terrain.height(x, y) as f64 + self.eye_m();
        let made_for = (Arc::as_ptr(&self.terrain.gen) as usize, self.eye_m());
        let scan = &mut self.prog.scan;
        if scan.made_for.is_none_or(|m| m.0 != made_for.0 || (m.1 - made_for.1).abs() > 1.0) || (scan.rays.len() >= MASK_N && self.real_t - scan.done_at > SCAN_AGAIN_S) {
            scan.made_for = Some(made_for);
            scan.rays.clear();
        }
        if scan.rays.len() < MASK_N {
            let az = scan.rays.len() as f64 * MASK_STEP_DEG;
            scan.rays.push(scan_ray(&self.terrain, (x, y, eye), az, CAMERA_RANGE_M));
            if scan.rays.len() == MASK_N {
                scan.done_at = self.real_t;
                let mask = &self.sim.mask;
                let ridge = mask.el_deg.iter().enumerate().max_by(|a, b| a.1.total_cmp(b.1)).filter(|r| *r.1 > 3.0).map(|r| r.0 as f64 * MASK_STEP_DEG);
                self.prog.features = features(&scan.rays, &self.terrain.gen.world, ridge);
            }
        }
    }

    /// Asks ahead for the most detailed data of what the programme is going to show, while the camera is busy with other
    /// things: the 5 m imagery of the places that wait for theirs (`Interest::coming`) - the one planned next first, then
    /// the weightiest -, through the queue of the store (`ask_tile`) and never more than `AHEAD_TILES` tiles on their way
    /// at a time; and the finer tiles of the maps of the sky behind the next star, galaxy, nebula or cluster, which the
    /// views fetch when they need them (`skymaps::SkyMaps::view`). Offline nothing is asked for.
    fn ask_ahead(&mut self) {
        let ctx = self.assets.geo.ctx.clone();
        let failed = |t: TileId| ctx.job(t).is_some_and(|j| j.stage() == crate::ctx::Stage::Failed);
        self.prog.ahead.retain(|t| !ctx.is_ready(*t) && !failed(*t));
        let Some((_, sur)) = self.auto_sur.as_ref() else { return };
        let next = self.auto.next_up();
        if let Some(maps) = self.assets.sky.as_ref().and_then(|s| s.milkyway.as_ref()).and_then(|m| m.maps.as_ref()) {
            maps.clear_ahead();
        }
        if let (Some(maps), Some(k)) = (self.assets.sky.as_ref().and_then(|s| s.milkyway.as_ref()).and_then(|m| m.maps.as_ref()), sur.interests.iter().position(|i| Some(i.name.as_str()) == next)) {
            if let Some(Anchor::Stars(icrf)) = self.prog.anchors.get(k).filter(|_| sur.interests[k].left_s >= self.detail_time) {
                let i = &sur.interests[k];
                let band = i.modes.first().and_then(|m| crate::skymaps::band_of_mode(*m)).unwrap_or(crate::skymaps::SkyBand::Visible);
                if self.views.detail.sky.seconds >= self.detail_time {
                    maps.ahead(band, i.fov * DEG / self.auto_width as f64, *icrf);
                }
            }
        }
        if ctx.is_offline() {
            return;
        }
        let mut places: Vec<(bool, f64, TileId)> = sur
            .interests
            .iter()
            .zip(&self.prog.anchors)
            .filter(|(i, _)| i.coming && i.left_s >= self.detail_time)
            .filter_map(|(i, at)| match at {
                Anchor::Ground { lon, lat, .. } => TileId::containing(*lon, *lat).map(|t| (Some(i.name.as_str()) == next, i.weight, t)),
                _ => None,
            })
            .filter(|p| !failed(p.2))
            .collect();
        places.sort_by(|a, b| b.0.cmp(&a.0).then(b.1.total_cmp(&a.1)));
        self.prog.ahead.retain(|t| places.iter().any(|p| p.2 == *t) || ctx.current().is_some_and(|(active, _)| active == *t));
        self.release_obsolete();
        for (_, _, tile) in places {
            if self.prog.ahead.len() >= AHEAD_TILES {
                break;
            }
            if !self.prog.ahead.contains(&tile) {
                self.prog.ahead.push(tile);
                if let Some(msg) = self.ask_tile_unsaid(tile, false, "for what the auto camera is going to show", true) { self.say(&msg); }
            }
        }
    }

    /// Puts a new list in use (`rover_show`, `orbit_show`). The thing of the running look stays in it: by its name, with
    /// what is known of it now, or as it was when the new list does not name it (a peak that the search of the ground
    /// names otherwise now).
    pub(super) fn take_show(&mut self, show: Option<(Surroundings, Vec<Anchor>)>) {
        let Some((mut sur, mut anchors)) = show else {
            self.auto_sur = None;
            self.prog.anchors.clear();
            return;
        };
        if let Some((look, at)) = self.prog.current.clone() {
            match sur.interests.iter().position(|i| i.name == look.name) {
                Some(k) => self.prog.current = Some((sur.interests[k].clone(), anchors[k])),
                None => {
                    sur.interests.push(look);
                    anchors.push(at);
                }
            }
        }
        self.prog.anchors = anchors;
        self.auto_sur = Some((self.real_t, sur));
    }

    /// Where the thing of the running look is at this very moment (`anchor_dir_at`): it is the one thing whose direction
    /// is worked out in every frame, so that a camera of one arc second stays on a planet, a moon or an orbiter that
    /// crosses the sky. A thing that is not to be seen any more leaves the list, and the look ends.
    pub(super) fn follow_look(&mut self) {
        let Some(name) = self.auto.looking_at().map(|l| l.name.clone()) else {
            self.prog.current = None;
            return;
        };
        let Some(k) = self.auto_sur.as_ref().and_then(|(_, sur)| sur.interests.iter().position(|i| i.name == name)) else { return };
        let Some(&at) = self.prog.anchors.get(k) else { return };
        if self.prog.current.as_ref().is_none_or(|c| c.0.name != name) {
            self.prog.current = self.auto_sur.as_ref().map(|(_, sur)| (sur.interests[k].clone(), at));
        }
        if at == Anchor::Fixed {
            return;
        }
        let dir = self.anchor_dir_at(at, self.view_time());
        let Some((_, sur)) = self.auto_sur.as_mut() else { return };
        match dir {
            Some((az, el)) => (sur.interests[k].az, sur.interests[k].el) = (az, el),
            None => {
                sur.interests.remove(k);
                self.prog.anchors.remove(k);
                self.prog.current = None;
            }
        }
    }

    pub(super) fn camera_target(&self) -> Option<Target> {
        self.following().or_else(|| {
            let look = self.auto.inspecting()?;
            let (_, anchor) = self.prog.current.as_ref().filter(|(i, _)| i.name == look.name)?;
            match *anchor {
                Anchor::Ground { lon, lat, h_m } => Some(Target::Ground { lon, lat, h_m }),
                Anchor::Body(_) => Some(Target::Body(Body::from_name(&look.name)?.name())),
                Anchor::Stars(dir) => Some(Target::Stars(dir)),
                _ => None,
            }
        })
    }

    /// Tells the console what the auto camera turns to and what comes after it, once for each look, when no other
    /// message is on show.
    pub(super) fn say_look(&mut self) {
        let Some((name, note)) = self.auto.looking_at().map(|l| (l.name.clone(), l.note.clone())) else {
            self.prog.said.clear();
            return;
        };
        if name == self.prog.said {
            return;
        }
        self.prog.said = name.clone();
        if self.toast_text().is_none() {
            let next = self.auto.next_up().map_or(String::new(), |n| format!(" - next: {}", n));
            self.say(&format!("auto camera: {}{}{}", name, note, next));
        }
    }
}

#[cfg(test)]
impl Game {
    /// For the tests: the searches of the programme done at once (the sizes of the maps read, the ground searched all
    /// round) and a new list put in use.
    pub(super) fn settle_programme(&mut self) {
        let _ = self.prog.maps.set(map_widths(&self.assets.data));
        self.prog.maps_asked = true;
        for _ in 0..=MASK_N {
            self.programme_step();
        }
        let show = if self.on_orbiter() { self.orbit_show() } else { self.rover_show() };
        self.take_show(show);
    }

    /// For the tests: the list in use holds nothing but the things called `names`, which cannot wait (the first of them
    /// the least), and no new list is made from then on.
    pub(super) fn show_these(&mut self, names: &[&str]) -> Option<Vec<Interest>> {
        let (_, sur) = self.auto_sur.as_mut()?;
        let at: Vec<usize> = names.iter().map(|n| sur.interests.iter().position(|i| i.name == *n)).collect::<Option<_>>()?;
        let these: Vec<Interest> = at.iter().enumerate().map(|(n, &k)| Interest { left_s: 300.0 * (n + 1) as f64, ..sur.interests[k].clone() }).collect();
        sur.interests = these.clone();
        self.prog.anchors = at.iter().map(|&k| self.prog.anchors[k]).collect();
        self.auto_sur.as_mut()?.0 = f64::INFINITY;
        Some(these)
    }

    /// For the tests: the tiles that the programme has asked for ahead and that are still on their way.
    pub(super) fn asked_ahead(&self) -> Vec<TileId> {
        self.prog.ahead.clone()
    }
}
