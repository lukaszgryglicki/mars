//! The relay orbiters as vehicles of the console: the operator looks through LMO or MPO (key O) as through the rover, with
//! the same cameras, sensors and charts, "a rover in orbit". They take no commands and keep to their orbits; what the
//! operator sees of one is what its own way to Earth has brought (`Sim::view_time_of`), and while it has none its data stay
//! on board and the console holds its last moment.

use super::*;
use crate::astro::{enu, Enu};
use crate::clock::et_from_unix;
use crate::comms::Node;
use crate::ctx::TileId;
use crate::orbiter::{self, Fix, ORBITERS};
use crate::orbview::{self, OrbitCam, OrbitScene, ThermalTable, Weather};
use crate::overview::Overview;
use crate::region::Region;
use crate::sim::Stamped;
use crate::sky::{Craft, SkyModel};
use crate::telemetry::{NCH, SAMPLE_PERIOD};
use crate::terrain::{Generator, World};

/// The weather of the planet seen from orbit is worked out again after this much game time (s).
const WEATHER_AGE_S: f64 = 600.0;
/// The surface temperatures of the season are worked out again when the season has moved on by this much (degrees of Ls) or
/// the dust of the planet by this much.
const THERMAL_LS_DEG: f64 = 1.0;
const THERMAL_TAU: f32 = 0.05;
/// The windows of the global rasters around where an orbiter looks closely are read when a pixel there is smaller than this (m).
const PATCH_FP_M: f64 = 2500.0;
/// The orbiter's picture is cut into this many parts along each side: the places on the ground under their corners tell
/// which tiles of the 5 m imagery its fine pixels need (`orbview::ground_grid`).
const CLOSE_GRID: usize = 8;
/// A window that could not be read is asked for again after this long (real seconds).
const PATCH_RETRY_S: f64 = 30.0;
/// The auto camera of an orbiter looks at the ground with pixels no finer than this (m): about what the global maps give
/// (`orbview::GEN_FP_M`), so that its own looks do not download the 5 m imagery of every place they pass.
const AUTO_ORBIT_FP_M: f64 = 1.3 * orbview::GEN_FP_M;
/// The data of an orbiter come in live while the newest sample on Earth is at most this much older than its moment (s).
pub const LIVE_GAP_S: f64 = 2.0 * SAMPLE_PERIOD + 1.0;
/// A ground model read around a place far from the rover shares the frame of the rover's ground (`World`, which the
/// made-up detail is keyed on) within this distance of that frame's origin, where the frame is true to a few per cent.
const PATCH_FRAME_M: f64 = 1_500_000.0;

/// The frame of the made-up detail of a ground model read around (`lon`, `lat`) in a game whose ground has the frame
/// `rover`: that frame within `PATCH_FRAME_M` of its origin, so that every ground model of the game makes up the same
/// detail at a place, wherever its windows are centred and however often they are read again; farther away the frame of
/// the nearest point of a fixed lattice over the planet (30 degrees apart, 60 in the high latitudes, and the poles).
pub(super) fn patch_world(rover: &World, lon: f64, lat: f64) -> World {
    if dist_bearing(rover.lon0, rover.lat0, lon, lat).0 <= PATCH_FRAME_M {
        return *rover;
    }
    let node_lat = (lat / 30.0).round() * 30.0;
    let step = if node_lat.abs() > 75.0 {
        360.0
    } else if node_lat.abs() > 45.0 {
        60.0
    } else {
        30.0
    };
    World::new((lon / step).round() * step, node_lat)
}

/// The windows of the global rasters read in the background around a place an orbiter looks at closely.
struct PatchJob {
    result: Mutex<Option<std::io::Result<Region>>>,
    done: AtomicBool,
}

/// An orbiter's place and sky at a moment, kept while its camera can use it.
pub(super) struct OrbitSky {
    pub node: Node,
    pub t: f64,
    pub fix: Fix,
    pub enu: Enu,
    pub model: SkyModel,
    /// What it sees of the sky (not behind Mars): the K list.
    pub bodies: Vec<SkyBody>,
    /// The other vehicles in view (the other orbiter, the rover), drawn as black spheres.
    pub crafts: Vec<Craft>,
    /// The field of view of the camera it was made for (degrees): the rover stands on the ground that the picture draws at
    /// the size of its pixels.
    pub fov: f64,
}

#[derive(Default)]
pub(super) struct OrbitCache {
    weather: Option<Arc<Weather>>,
    /// The random level and whether the global map was there when the weather was made.
    weather_made: Option<(Chaos, bool)>,
    thermal: Option<Arc<ThermalTable>>,
    /// The ground model over the windows of the global rasters read around where the orbiter looks closely.
    patch: Option<Arc<Generator>>,
    job: Option<Arc<PatchJob>>,
    patch_retry_at: f64,
    pub sky: Option<OrbitSky>,
    reading: Option<(Node, f64, Reading)>,
    /// Where the middle of the last picture met the ground: longitude, latitude and the size of a pixel there (m).
    pub aim: Option<(f64, f64, f64)>,
}

/// The ground model read in the background around the middle of a map that shows a place no other ground model holds at the
/// size of its pixels (`Game::want_map_detail`).
#[derive(Default)]
pub(super) struct MapModel {
    model: Option<Arc<Generator>>,
    job: Option<Arc<PatchJob>>,
    retry_at: f64,
}

fn index(n: Node) -> usize {
    Node::ALL.iter().position(|x| *x == n).unwrap_or(0)
}

/// What the operator set up on one vehicle and finds again on the way back to it: its camera (where it looks, its picture and
/// field of view) and auto camera always; the target, the following, the body of K, the rows of the sensors and the objects,
/// the map, the charts and the units too, unless the views are shared (`Game::shared_views`), when those go along from
/// vehicle to vehicle.
#[derive(Clone)]
pub(super) struct Parked {
    cam: CameraView,
    auto: bool,
    target: Option<Target>,
    follow: bool,
    obj_sel: usize,
    sens_sel: usize,
    chart: ChartState,
    map: (crate::mapview::Layer, f64, Option<(f64, f64)>, Option<f64>),
    /// The units and the logarithmic charts of the preferences (`Game::carry_prefs`); `None` until the vehicle is left once.
    units: Option<(crate::units::Units, u64)>,
}

impl Parked {
    pub(super) fn new(cam: CameraView) -> Parked {
        let m = crate::mapview::MapState::default();
        Parked { cam, auto: false, target: None, follow: false, obj_sel: 0, sens_sel: 0, chart: ChartState::default(), map: (m.layer, m.extent_km, m.centre, m.polar_up), units: None }
    }
}

impl Game {
    /// Whether the operator looks through a relay orbiter.
    pub fn on_orbiter(&self) -> bool {
        self.vehicle != Node::Rover
    }

    /// What the console says when a command is given while the operator looks through an orbiter.
    pub fn viewer_only_text(&self) -> String {
        format!("{} is a viewer only: it keeps to its orbit and takes no commands (O turns back to the rover)", self.vehicle.short())
    }

    /// Looks through the next (`step` 1) or the previous (-1) of the rover, LMO and MPO.
    pub fn switch_vehicle(&mut self, step: i32) -> Node {
        let next = Node::ALL[(index(self.vehicle) as i32 + step).rem_euclid(Node::ALL.len() as i32) as usize];
        self.look_through(next);
        self.vehicle
    }

    /// Looks through a vehicle: each keeps its camera and its auto camera as they were left, and its own target, following,
    /// body of K, rows, map and charts unless the views are shared (`shared_views`), when those stay as they are (and the
    /// vehicle left keeps its own for when they are apart again). An orbiter has no gap of the rover's to black out: a
    /// blackout of the rover ends while the operator watches an orbiter, and one begins again on the way back if the rover's
    /// data are still missing then.
    pub fn look_through(&mut self, node: Node) {
        if node == self.vehicle || (node != Node::Rover && self.sim.orbiter(node).is_none()) {
            return;
        }
        let from = index(self.vehicle);
        let left = if self.shared_views {
            let own = &self.parked[from];
            Parked { cam: CameraView { body: own.cam.body, ..self.cam }, auto: self.auto.on, ..own.clone() }
        } else {
            Parked { units: self.parked[from].units.clone(), ..self.settings() }
        };
        self.parked[from] = left;
        let p = self.parked[index(node)].clone();
        if self.shared_views {
            self.cam = CameraView { body: self.cam.body, ..p.cam };
        } else {
            self.cam = p.cam;
            self.put_settings(&p);
        }
        self.vehicle = node;
        self.fit_el_min();
        // the camera of this vehicle follows its target; its auto camera starts again from this camera
        self.aimed = None;
        self.dark = false;
        self.auto_sur = None;
        if p.auto || self.auto.on {
            self.auto.set_on(p.auto);
        }
        (self.map.cursor, self.map.drag_from, self.map.drag_moved) = (None, None, false);
        self.picture = None;
        self.sky_shot = None;
        self.orbit.aim = None;
        self.chart.last_seen = 0.0;
        self.dirty = true;
        self.sim.set_watch_rover(node == Node::Rover);
    }

    /// The settings on show, as a vehicle parks them (without the units: `carry_prefs`).
    fn settings(&self) -> Parked {
        let m = &self.map;
        Parked {
            cam: self.cam,
            auto: self.auto.on,
            target: self.target,
            follow: self.follow,
            obj_sel: self.obj_sel,
            sens_sel: self.sens_sel,
            chart: self.chart,
            map: (m.layer, m.extent_km, m.centre, m.polar_up),
            units: None,
        }
    }

    /// Puts the settings of a vehicle that are its own only while the views are apart on show (the K body among them).
    fn put_settings(&mut self, p: &Parked) {
        (self.target, self.follow, self.obj_sel, self.sens_sel, self.chart, self.cam.body) = (p.target, p.follow, p.obj_sel, p.sens_sel, p.chart, p.cam.body);
        (self.map.layer, self.map.extent_km, self.map.centre, self.map.polar_up) = p.map;
        self.aimed = None;
        self.chart.last_seen = 0.0;
    }

    /// Hands the units and the logarithmic charts of the preferences over from the vehicle `from` to the one looked through
    /// now (after `look_through`): the vehicle left keeps its own, and the one on show brings back its own (it starts with
    /// those of the vehicle left). While the views are shared the preferences stay as they are.
    pub fn carry_prefs(&mut self, from: Node, prefs: &mut Prefs) {
        if self.shared_views || from == self.vehicle {
            return;
        }
        self.parked[index(from)].units = Some((prefs.units.clone(), prefs.chart_log));
        let own = &mut self.parked[index(self.vehicle)].units;
        match own {
            Some((u, log)) => (prefs.units, prefs.chart_log) = (u.clone(), *log),
            None => *own = Some((prefs.units.clone(), prefs.chart_log)),
        }
    }

    /// Shares the views of the vehicles (on: the settings on show go along to every vehicle, see `look_through`) or gives
    /// each its own again (off: the vehicle on show gets back at once what it had when the sharing began, and so does each
    /// of the others when it is looked through). The camera of each vehicle is always its own.
    pub fn share_views(&mut self, on: bool, prefs: &mut Prefs) {
        if on == self.shared_views {
            return;
        }
        let i = index(self.vehicle);
        if on {
            self.parked[i] = Parked { units: Some((prefs.units.clone(), prefs.chart_log)), ..self.settings() };
        } else {
            let p = self.parked[i].clone();
            self.put_settings(&p);
            if let Some((u, log)) = p.units {
                (prefs.units, prefs.chart_log) = (u, log);
            }
        }
        self.shared_views = on;
        self.dirty = true;
    }

    /// The moment of the vehicle that the operator sees now, and whether its data come in live. An orbiter's moment is one
    /// light time of its own way ago; while it has no way to Earth its data stay on board and the console holds the last
    /// moment that came. An orbiter nothing of which has reached Earth yet (a game begun in a solar conjunction) has no
    /// moment to show, also once its way is open again and its first data are on their way.
    pub fn view(&self) -> (f64, bool) {
        match self.vehicle {
            Node::Rover => (self.sim.view_time(), true),
            n => {
                let live = self.sim.view_time_of(n);
                match self.sim.history_of(n).last() {
                    Some(s) if live - s.t > LIVE_GAP_S => (s.t, false),
                    Some(_) => (live, true),
                    None => (live, false),
                }
            }
        }
    }

    /// Whether nothing at all of the orbiter on show has reached Earth and it has no way there now (a game begun in a solar
    /// conjunction): it has no picture and no readings to show.
    pub fn orbiter_unheard(&self) -> bool {
        self.on_orbiter() && self.history().is_empty() && !self.view().1
    }

    /// The moment of the vehicle that the operator sees now.
    pub fn view_time(&self) -> f64 {
        self.view().0
    }

    /// Writes the camera of each vehicle (the one on show, or as it was left) into its samples that have just reached
    /// Earth: the channels `telemetry::ch::CAM_FOV`, `CAM_AZ` and `CAM_EL` of the sensors and the charts.
    pub(super) fn note_cameras(&mut self) {
        for (i, node) in Node::ALL.into_iter().enumerate() {
            let cam = if node == self.vehicle { &self.cam } else { &self.parked[i].cam };
            let values = [cam.fov as f32, cam.az as f32, cam.el as f32];
            self.cam_noted[i] = self.sim.note_camera(node, self.cam_noted[i], values);
        }
    }

    /// The light time (and the delays of the relays) of the data of the vehicle on show.
    pub fn owlt(&self) -> f64 {
        self.sim.owlt_of(self.vehicle)
    }

    /// The sensor history of the vehicle on show that has reached Earth.
    pub fn history(&self) -> &[Stamped<[f32; NCH]>] {
        self.sim.history_of(self.vehicle)
    }

    /// Where the orbiter on show is at its moment (None for the rover, or before its first picture).
    pub fn orbiter_fix(&self) -> Option<&Fix> {
        self.orbit.sky.as_ref().filter(|s| s.node == self.vehicle).map(|s| &s.fix)
    }

    /// Where the middle of the orbiter's picture meets the ground, and the size of a pixel there (m).
    pub fn orbit_aim(&self) -> Option<(f64, f64, f64)> {
        self.orbit.aim.filter(|_| self.on_orbiter())
    }

    /// The readings of the orbiter on show at its moment, worked out about once a second.
    pub(super) fn orbiter_reading(&mut self) -> Option<&Reading> {
        if self.orbiter_unheard() {
            return None;
        }
        let n = self.vehicle;
        let tv = self.view_time();
        if self.orbit.reading.as_ref().is_none_or(|(m, t, _)| *m != n || (tv - t).abs() >= 1.0) {
            let link = self.sim.orbiter_link_at(tv, n).or_else(|| self.sim.orbiter(n).map(|o| o.link));
            if let Some(r) = link.and_then(|link| orbiter::reading(&self.assets.astro, &self.sim.chaos, tv, n, link, self.sim.start_e)) {
                self.orbit.reading = Some((n, tv, r));
            }
        }
        self.orbit.reading.as_ref().filter(|(m, ..)| *m == n).map(|(.., r)| r)
    }

    /// The sky of the orbiter on show at `tv`, made again when the one kept is more than `max_age` seconds from it; with the
    /// weather of the planet and the temperatures of its season, made again as they change.
    pub(super) fn refresh_orbit(&mut self, tv: f64, max_age: f64) {
        let n = self.vehicle;
        if n == Node::Rover {
            return;
        }
        if !self.orbit.sky.as_ref().is_some_and(|s| s.node == n && (tv - s.t).abs() <= max_age && s.fov == self.cam.fov) {
            if let Some(s) = self.orbit_sky(n, tv) {
                self.orbit.sky = Some(s);
            }
        }
        let overview = self.assets.overview();
        let made = (self.sim.chaos, overview.is_some());
        let weather_due = self.orbit.weather.as_ref().is_none_or(|w| (tv - w.unix).abs() > WEATHER_AGE_S) || self.orbit.weather_made != Some(made);
        if weather_due {
            if let Some(w) = Weather::new(&self.assets.astro, &self.sim.chaos, tv, overview.as_deref()) {
                self.orbit.weather = Some(Arc::new(w));
                self.orbit.weather_made = Some(made);
            }
        }
        if let Some(w) = self.orbit.weather.as_ref() {
            if self.orbit.thermal.as_ref().is_none_or(|t| (t.ls_deg - w.ls_deg).abs() > THERMAL_LS_DEG || (t.tau - w.mean_tau).abs() > THERMAL_TAU) {
                self.orbit.thermal = Some(Arc::new(ThermalTable::new(w.ls_deg, w.sun_au, w.mean_tau)));
            }
        }
    }

    fn orbit_sky(&self, n: Node, tv: f64) -> Option<OrbitSky> {
        let astro = &self.assets.astro;
        let fix = orbiter::fix(astro, tv, n)?;
        let e = enu(fix.lon, fix.lat);
        let snap = astro.snapshot(et_from_unix(tv))?;
        let model = SkyModel::space(&Site { lon: fix.lon, lat: fix.lat, alt_m: fix.alt_m }, &snap, &e, fix.sunlit, self.orbit_seed());
        // the other vehicles: the other orbiter, and the rover where it is at this moment, on the ground the picture draws there
        let mut crafts: Vec<Craft> = ORBITERS
            .iter()
            .copied()
            .filter(|o| *o != n)
            .filter_map(|o| orbiter::fix(astro, tv, o).and_then(|of| orbview::other_orbiter(&fix, &of, &e, o == Node::Mpo)))
            .collect();
        if self.sim.game_over().is_none() {
            let p = self.sim.pose_at(tv);
            let near = orbview::rover_craft(&fix, &e, p.lon, p.lat, p.alt as f64).map_or(fix.alt_m, |c| c.range_km * 1000.0);
            crafts.extend(orbview::rover_craft(&fix, &e, p.lon, p.lat, self.orbit_ground_height(p.lon, p.lat, near)));
        }
        let bodies = orbview::visible_bodies(&model, &fix, &e, &crafts, self.assets.sky.as_ref().map(|s| &s.catalog));
        Some(OrbitSky { node: n, t: tv, fix, enu: e, model, bodies, crafts, fov: self.cam.fov })
    }

    fn orbit_seed(&self) -> u32 {
        (self.sim.chaos.seed ^ (self.sim.chaos.seed >> 32)) as u32 ^ 0x0B17_C10D
    }

    /// Draws the picture of the orbiter on show for its moment.
    pub(super) fn render_orbit(&mut self, prefs: &Prefs) -> bool {
        if self.orbiter_unheard() {
            return false;
        }
        let tv = self.view_time();
        // the orbiter moves some 3 km a second: its place is that of the picture's own moment
        self.refresh_orbit(tv, 0.01);
        let (Some(weather), Some(thermal)) = (self.orbit.weather.clone(), self.orbit.thermal.clone()) else { return false };
        let Some(os) = self.orbit.sky.as_ref().filter(|s| s.node == self.vehicle) else { return false };
        let (w, h) = self.resolution(prefs);
        let overview = self.assets.overview();
        let patch = self.orbit.patch.clone();
        let mut regions: Vec<&Region> = patch.as_deref().map(|g| &g.region).into_iter().collect();
        regions.push(&self.terrain.gen.region);
        let mut gens: Vec<&Generator> = patch.as_deref().into_iter().collect();
        gens.push(&self.terrain.gen);
        let sky = self.assets.sky.as_ref();
        let clear = prefs.no_air().then(|| os.model.without_air());
        let scene = OrbitScene {
            fix: &os.fix,
            enu: os.enu,
            sky: clear.as_ref().unwrap_or(&os.model),
            stars: sky.map(|s| &s.catalog),
            milky: sky.and_then(|s| s.milkyway.as_ref()),
            bodies: Some(&*self.assets.bodies),
            crafts: os.crafts.clone(),
            ground: orbview::Ground { overview: overview.as_deref(), regions, terrain: Some(&self.terrain), gens },
            weather: &weather,
            thermal: &thermal,
            seed: self.orbit_seed(),
        };
        let cam = OrbitCam { yaw: self.cam.az * DEG, pitch: self.cam.el * DEG, fov: self.cam.fov * DEG, roll: self.cam.roll * DEG };
        let set = Settings { w, h, mode: self.cam.mode, gain: 1.0, frame: self.frame.wrapping_add(1), speckle: crate::radio::noise(prefs.radio), max_range: 0.0, two_exposures: self.cam.two_exposures };
        let t0 = std::time::Instant::now();
        let img = orbview::render(&scene, &cam, &set);
        let ms = t0.elapsed().as_secs_f32() * 1000.0;
        let aim = orbview::aim(&os.fix, &os.enu, &cam, w, overview.as_deref());
        let fine = orbview::ground_grid(&os.fix, &os.enu, &cam, w, h, CLOSE_GRID, overview.as_deref());
        let bodies = os.bodies.clone();
        let eye = Eye::Orbit { pos: os.fix.pos, enu: os.enu };
        self.frame = set.frame;
        self.render_ms = if self.picture.is_some() { 0.8 * self.render_ms + 0.2 * ms } else { ms };
        self.picture = Some(img);
        self.sky_shot = Some(SkyShot { az: self.cam.az, el: self.cam.el, fov: self.cam.fov, roll: self.cam.roll, bodies, eye });
        self.picture_at = self.real_t;
        self.dirty = false;
        self.orbit.aim = aim;
        self.adapt_resolution(prefs);
        self.want_patch(aim);
        self.want_close_imagery(aim, &fine);
        true
    }

    /// The 5 m imagery (CTX) under the pixels of the orbiter's picture finer than the 200 m windows can give
    /// (`orbview::GEN_FP_M`) is downloaded and made in the background where it is not here: the tile in the middle of the
    /// picture first, then the others that its fine pixels (`fine`, `orbview::ground_grid`) fall on, one after another.
    /// The tiles wait for their turn however many there are; quitting drops the ones that wait. The console says what the
    /// one in the middle is last, so that it is the line on show.
    fn want_close_imagery(&mut self, aim: Option<(f64, f64, f64)>, fine: &[(f64, f64, f64)]) {
        let why = format!("for the close look of {}", self.vehicle.short());
        let middle = aim.filter(|a| a.2 <= orbview::GEN_FP_M).and_then(|a| TileId::containing(a.0, a.1));
        let lead = middle.and_then(|t| self.ask_tile_unsaid(t, true, &why));
        let mut more: Vec<TileId> = fine.iter().filter(|p| p.2 <= orbview::GEN_FP_M).filter_map(|p| TileId::containing(p.0, p.1)).filter(|t| Some(*t) != middle).collect();
        more.sort();
        more.dedup();
        let said: Vec<String> = more.into_iter().filter_map(|t| self.ask_tile_unsaid(t, false, &why)).collect();
        for m in said.iter().chain(&lead) {
            self.say(m);
        }
    }

    /// The 5 m imagery (CTX) of the ground that the rover's picture shows with pixels finer than the global maps give
    /// (`orbview::GEN_FP_M`) is downloaded in the background where it is not here, as for an orbiter's close look: the
    /// tile under the cross first (ahead of the tiles that wait, unless the rover's own tile is missing), then the others
    /// that the points of a grid over the picture fall on, however far from the rover that ground is (a distant mountain
    /// seen from the top of the mast). The game takes such a tile in when it is here (`view_tiles`,
    /// `ctx::GameTiles::take_in_also`), so the picture shows it without the rover driving closer; the ones the rover's
    /// drive asked for already are not asked for again (`ask_tile`).
    pub(super) fn want_view_imagery(&mut self) {
        let (Some(img), Some(shot)) = (self.picture.as_ref(), self.sky_shot.as_ref()) else { return };
        let Eye::Rover { lon, lat, .. } = shot.eye else { return };
        let (w, h) = (img.w, img.h);
        if w == 0 || h == 0 || img.depth.len() != w * h {
            return;
        }
        let proj = crate::sky::Projector::new(shot.az * DEG, shot.el * DEG, shot.fov * DEG, w, h).rolled(shot.roll * DEG);
        let px = shot.fov * DEG / w as f64;
        let world = self.terrain.gen.world;
        let (ex, ey) = world.to_xy(lon, lat);
        let ground = |i: usize, j: usize| {
            let d = img.depth[j * w + i] as f64;
            let dir = proj.dir(i as f64 + 0.5, j as f64 + 0.5);
            d.is_finite().then(|| (world.to_lonlat(ex + dir.x * d, ey + dir.y * d), d * px))
        };
        let n = CLOSE_GRID;
        let points = std::iter::once((w / 2, h / 2)).chain((0..(n + 1) * (n + 1)).map(|k| ((w - 1) * (k % (n + 1)) / n, (h - 1) * (k / (n + 1)) / n)));
        let mut tiles: Vec<(TileId, bool)> = Vec::new();
        for (k, (i, j)) in points.enumerate() {
            let Some(((plon, plat), fp)) = ground(i, j) else { continue };
            match TileId::containing(plon, plat) {
                Some(t) if fp <= orbview::GEN_FP_M && !tiles.iter().any(|v| v.0 == t) => tiles.push((t, k == 0)),
                _ => {}
            }
        }
        let have = self.tiles.view();
        for (t, _) in &tiles {
            if !have.contains(*t) && !self.view_tiles.contains(t) {
                self.view_tiles.push(*t);
            }
        }
        let ctx = self.assets.geo.ctx.clone();
        let own_here = TileId::containing(lon, lat).is_none_or(|t| ctx.is_ready(t));
        let why = "for the view of the rover's camera";
        let said: Vec<String> = tiles.into_iter().filter_map(|(t, middle)| self.ask_tile_unsaid(t, middle && own_here, why)).collect();
        // the line about the tile in the middle is the one on show
        for m in said.iter().rev() {
            self.say(m);
        }
    }

    /// Reads the windows of the global rasters around the place the orbiter looks at closely, in the background, when
    /// neither the rover's windows nor the last ones read hold it at the size of its pixels.
    fn want_patch(&mut self, aim: Option<(f64, f64, f64)>) {
        self.poll_patch();
        let Some((lon, lat, fp)) = aim else { return };
        if fp > PATCH_FP_M || self.orbit.job.is_some() || self.real_t < self.orbit.patch_retry_at {
            return;
        }
        // a close look needs the place in the 200 m part of a ground model (`orbview::within_near`)
        let holds = |g: &Generator| match fp {
            f if f <= orbview::GEN_FP_M => orbview::within_near(g, lon, lat),
            f if f <= 600.0 => g.region.dem_near.contains(lon, lat),
            _ => g.region.dem_far.contains(lon, lat),
        };
        if holds(&self.terrain.gen) || self.orbit.patch.as_deref().is_some_and(holds) {
            return;
        }
        let job = Arc::new(PatchJob { result: Mutex::new(None), done: AtomicBool::new(false) });
        let (j, geo) = (job.clone(), self.assets.geo.clone());
        std::thread::spawn(move || {
            let r = Region::load(&geo, lon, lat);
            if let Ok(mut g) = j.result.lock() {
                *g = Some(r);
            }
            j.done.store(true, Ordering::Release);
        });
        self.orbit.job = Some(job);
    }

    /// The ground models of places far from the rover's ground, for the map: the one read for the map itself, then the one of
    /// the place an orbiter looks at closely.
    pub fn map_models(&self) -> Vec<Arc<Generator>> {
        self.map_model.model.iter().chain(self.orbit.patch.iter()).cloned().collect()
    }

    /// The map shows `view`: what its pixels need and is not here is fetched in the background, as for an orbiter's close
    /// look. Where no ground model holds the middle of the map at the size of its pixels (the rover's, the one read for an
    /// earlier map, the one of an orbiter's close look), the windows of the global rasters around it are read; and the 5 m
    /// imagery (CTX) under pixels finer than the global maps give (`orbview::GEN_FP_M`) is downloaded where it is not
    /// here, the tile in the middle of the map first. The game takes the tiles of the rover's own ground in when they are
    /// here (`view_tiles`).
    pub fn want_map_detail(&mut self, view: &crate::mapview::Geom) {
        self.poll_map_model();
        // a map that follows an orbiter moves on by kilometres a second: it shows what is here and asks for nothing
        if self.map.centre.is_none() && self.on_orbiter() {
            return;
        }
        let fp = view.m_per_px();
        if fp > PATCH_FP_M {
            return;
        }
        let (lon, lat) = (view.lon_c, view.lat_c);
        let holds = |g: &Generator| match fp {
            f if f <= orbview::GEN_FP_M => orbview::within_near(g, lon, lat),
            f if f <= 600.0 => g.region.dem_near.contains(lon, lat),
            _ => g.region.dem_far.contains(lon, lat),
        };
        let held = holds(&self.terrain.gen) || self.map_models().iter().any(|g| holds(g));
        if !held && self.map_model.job.is_none() && self.real_t >= self.map_model.retry_at {
            let job = Arc::new(PatchJob { result: Mutex::new(None), done: AtomicBool::new(false) });
            let (j, geo) = (job.clone(), self.assets.geo.clone());
            std::thread::spawn(move || {
                let r = Region::load(&geo, lon, lat);
                if let Ok(mut g) = j.result.lock() {
                    *g = Some(r);
                }
                j.done.store(true, Ordering::Release);
            });
            self.map_model.job = Some(job);
        }
        if fp > orbview::GEN_FP_M {
            return;
        }
        // the tiles under the middle of the map and under a grid of its pixels
        let n = CLOSE_GRID;
        let points = std::iter::once((0.5, 0.5)).chain((0..(n + 1) * (n + 1)).map(|k| ((k % (n + 1)) as f64 / n as f64, (k / (n + 1)) as f64 / n as f64)));
        let mut tiles: Vec<(TileId, bool)> = Vec::new();
        let have = self.tiles.view();
        for (k, (u, v)) in points.enumerate() {
            let (x, y) = (u * view.w as f64, v * view.h as f64);
            if !view.on_planet(x, y) {
                continue;
            }
            let (plon, plat) = view.to_lonlat(x, y);
            let Some(t) = TileId::containing(plon, plat) else { continue };
            if !tiles.iter().any(|v| v.0 == t) {
                tiles.push((t, k == 0));
            }
            // the rover's ground draws the place: the game takes the tile in when it is here
            if !have.contains(t) && !self.view_tiles.contains(&t) && orbview::within_near(&self.terrain.gen, plon, plat) {
                self.view_tiles.push(t);
            }
        }
        let said: Vec<String> = tiles.into_iter().filter_map(|(t, middle)| self.ask_tile_unsaid(t, middle, "for the map")).collect();
        for m in said.iter().rev() {
            self.say(m);
        }
    }

    /// Whether windows of the global rasters are being read for the map.
    pub fn reading_map_model(&self) -> bool {
        self.map_model.job.is_some()
    }

    /// Takes in the windows read in the background for the map once they are there.
    fn poll_map_model(&mut self) {
        let Some(job) = self.map_model.job.as_ref() else { return };
        if !job.done.load(Ordering::Acquire) {
            return;
        }
        let result = job.result.lock().ok().and_then(|mut g| g.take());
        self.map_model.job = None;
        match result {
            Some(Ok(r)) => {
                let ctx = self.assets.geo.ctx.clone();
                let tiles = ctx.view();
                let world = patch_world(&self.terrain.gen.world, r.lon, r.lat);
                self.map_model.model = Some(Arc::new(Generator::with_tiles(world, r, ctx, tiles, self.sim.chaos)));
            }
            _ => self.map_model.retry_at = self.real_t + PATCH_RETRY_S,
        }
    }

    /// Takes in the windows read in the background once they are there.
    pub(super) fn poll_patch(&mut self) {
        self.poll_map_model();
        let Some(job) = self.orbit.job.as_ref() else { return };
        if !job.done.load(Ordering::Acquire) {
            return;
        }
        let result = job.result.lock().ok().and_then(|mut g| g.take());
        self.orbit.job = None;
        match result {
            Some(Ok(r)) => {
                // the ground model of the place (the rover's, with every tile of 5 m imagery that is here or comes), in the
                // frame that gives the place the same made-up detail whenever it is read (`patch_world`)
                let ctx = self.assets.geo.ctx.clone();
                let tiles = ctx.view();
                let world = patch_world(&self.terrain.gen.world, r.lon, r.lat);
                self.orbit.patch = Some(Arc::new(Generator::with_tiles(world, r, ctx, tiles, self.sim.chaos)));
                self.dirty = true;
            }
            _ => self.orbit.patch_retry_at = self.real_t + PATCH_RETRY_S,
        }
    }

    /// Whether windows of the global rasters are being read for a close look of an orbiter.
    pub fn reading_patch(&self) -> bool {
        self.orbit.job.is_some()
    }

    /// The ground model read around the place an orbiter looked at closely, for the tests.
    #[cfg(test)]
    pub(super) fn orbit_patch(&self) -> Option<Arc<Generator>> {
        self.orbit.patch.clone()
    }

    /// Where a place on the ground is in the orbiter's picture (on a screen rectangle of `w` x `h`) and how far it is (km).
    pub fn orbit_project(&self, lon: f64, lat: f64, h_m: f64, w: usize, h: usize) -> Option<(f64, f64, f64)> {
        let s = self.orbit.sky.as_ref().filter(|s| s.node == self.vehicle)?;
        let cam = OrbitCam { yaw: self.cam.az * DEG, pitch: self.cam.el * DEG, fov: self.cam.fov * DEG, roll: self.cam.roll * DEG };
        orbview::project_ground(&s.fix, &s.enu, &cam, w, h, lon, lat, h_m)
    }

    /// What there is around the orbiter on show for the auto camera to look at: the limb of Mars all round as its skyline, the
    /// bodies of the sky that Mars does not hide, the ground straight below, the limb ahead on its ground track, and the rover
    /// and the landers of the catalogue on the side of Mars that it sees. Its own looks at the ground keep a pixel no finer
    /// than the global maps give (`AUTO_ORBIT_FP_M`): the 5 m imagery of a place is downloaded when the operator zooms in
    /// on it, not at every look of the auto camera. `None` until the orbiter has drawn its first picture.
    pub(super) fn orbit_surroundings(&self) -> Option<Surroundings> {
        let os = self.orbit.sky.as_ref().filter(|s| s.node == self.vehicle)?;
        let fix = &os.fix;
        let r_km = crate::astro::MARS_A / 1000.0;
        let dip = (r_km / fix.pos.norm()).clamp(-1.0, 1.0).acos() / DEG;
        let limb = -dip;
        let floor_fov = (2.0 * (AUTO_ORBIT_FP_M * crate::gfx::W as f64 / 2.0 / fix.alt_m.max(1.0)).atan() / DEG).max(1.0);
        let disc_fov = (2.4 * (90.0 - dip)).clamp(2.0 * floor_fov, 70.0);
        let mut interests = self.sky_interests();
        let toward = |lon: f64, lat: f64, h_m: f64| {
            let q = enu(lon, lat).u * ((crate::astro::surface_radius(lat) + h_m) / 1000.0);
            // the place sees the orbiter above its horizon
            ((fix.pos - q).dot(q.unit()) > 0.0).then(|| {
                let (az, el) = crate::astro::az_el(os.enu.local((q - fix.pos).unit()));
                (wrap360(az / DEG), el / DEG)
            })
        };
        let tv = self.view_time();
        if self.sim.game_over().is_none() {
            let p = self.sim.pose_at(tv);
            if let Some((az, el)) = toward(p.lon, p.lat, p.alt as f64) {
                interests.push(Interest { name: "the rover".to_string(), az, el, fov: (1.5 * floor_fov).max(5.0), weight: 3.5, sky: false });
            }
        }
        // the landers within the arc of Mars that it sees, the nearest first
        let reach = r_km * 1000.0 * dip * DEG;
        let mut near: Vec<(f64, Interest)> = Vec::new();
        for p in self.sim.catalog.near(tv, fix.lon, fix.lat, reach) {
            let name = self.sim.catalog.items[p.idx].name.clone();
            if near.iter().any(|(_, i)| i.name == name) {
                continue;
            }
            let h = self.assets.overview().map_or(0.0, |o| o.elevation(p.lon, p.lat) as f64);
            if let Some((az, el)) = toward(p.lon, p.lat, h) {
                near.push((dist_bearing(fix.lon, fix.lat, p.lon, p.lat).0, Interest { name, az, el, fov: (1.5 * floor_fov).max(8.0), weight: 2.0, sky: false }));
            }
        }
        near.sort_by(|a, b| a.0.total_cmp(&b.0));
        interests.extend(near.into_iter().take(6).map(|(_, i)| i));
        interests.push(Interest { name: "the ground below".to_string(), az: wrap360(fix.heading_deg), el: -90.0, fov: disc_fov, weight: 2.5, sky: false });
        interests.push(Interest { name: "the limb ahead".to_string(), az: wrap360(fix.heading_deg), el: limb + 4.0, fov: 50.0, weight: 2.0, sky: false });
        let horizon = crate::ground::HorizonMask { x: 0.0, y: 0.0, mast: 0.0, el_deg: [limb as f32; crate::ground::MASK_N] };
        Some(Surroundings { horizon, sun_up: fix.sunlit, interests, floor: -90.0, ground: (-90.0, (limb - 2.0).max(-89.0)), ground_fov: (floor_fov, disc_fov) })
    }

    /// The height of the ground (m) at a place as the orbiter on show draws it from `dist_m` away: from the finest data that
    /// its picture has for pixels of that size there (`orbview::ground_height`).
    pub(super) fn orbit_ground_height(&self, lon: f64, lat: f64, dist_m: f64) -> f64 {
        let overview = self.assets.overview();
        let patch = self.orbit.patch.clone();
        let mut regions: Vec<&Region> = patch.as_deref().map(|g| &g.region).into_iter().collect();
        regions.push(&self.terrain.gen.region);
        let mut gens: Vec<&Generator> = patch.as_deref().into_iter().collect();
        gens.push(&self.terrain.gen);
        let ground = orbview::Ground { overview: overview.as_deref(), regions, terrain: Some(&self.terrain), gens };
        let w = self.picture.as_ref().map_or(640, |p| p.w).max(1);
        orbview::ground_height(&ground, lon, lat, dist_m * self.cam.fov * DEG / w as f64)
    }

    /// The global map, for the overlays of an orbiter's picture.
    pub fn overview_map(&self) -> Option<Arc<Overview>> {
        self.assets.overview()
    }

    /// Where the vehicle on show is over the planet at its moment, for the map that follows it: the rover's place as last
    /// reported, the place under an orbiter.
    pub fn vehicle_place(&self) -> (f64, f64) {
        match self.on_orbiter().then(|| orbiter::fix(&self.assets.astro, self.view_time(), self.vehicle)).flatten() {
            Some(f) => (f.lon, f.lat),
            None => {
                let p = self.sim.view_pose();
                (p.lon, p.lat)
            }
        }
    }

    /// The orbiter on show at its moment as the map draws it: where it is, the outline of the ground in its picture (`w` x `h`,
    /// `orbview::footprint`) and the places under it from `track_s` before to `track_s` after its moment, every `step_s`.
    pub fn orbiter_on_map(&self, w: usize, h: usize, track_s: f64, step_s: f64) -> Option<OrbiterOnMap> {
        if !self.on_orbiter() {
            return None;
        }
        let (astro, tv, n) = (&self.assets.astro, self.view_time(), self.vehicle);
        let fix = orbiter::fix(astro, tv, n)?;
        let cam = OrbitCam { yaw: self.cam.az * DEG, pitch: self.cam.el * DEG, fov: self.cam.fov * DEG, roll: self.cam.roll * DEG };
        let overview = self.assets.overview();
        let outline = orbview::footprint(&fix, &enu(fix.lon, fix.lat), &cam, w, h, orbview::FOOTPRINT_PER_SIDE, overview.as_deref());
        let steps = (track_s / step_s.max(1.0)).ceil() as i64;
        let track = (-steps..=steps).filter_map(|k| orbiter::fix(astro, tv + k as f64 * step_s, n)).map(|f| (f.lon, f.lat)).collect();
        Some(OrbiterOnMap { fix, outline, track })
    }
}

/// An orbiter as the map draws it (`Game::orbiter_on_map`).
pub struct OrbiterOnMap {
    pub fix: Fix,
    /// The ground in its picture: longitude, latitude, and whether the ray meets the ground there (false: on the limb).
    pub outline: Vec<(f64, f64, bool)>,
    /// The places under it before and after its moment, oldest first.
    pub track: Vec<(f64, f64)>,
}
