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
use crate::sky::SkyModel;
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
/// A window that could not be read is asked for again after this long (real seconds).
const PATCH_RETRY_S: f64 = 30.0;
/// The data of an orbiter come in live while the newest sample on Earth is at most this much older than its moment (s).
pub const LIVE_GAP_S: f64 = 2.0 * SAMPLE_PERIOD + 1.0;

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
    /// The other orbiter as a point of light, when it is in view and lit.
    pub relay: Vec<Point>,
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

fn index(n: Node) -> usize {
    Node::ALL.iter().position(|x| *x == n).unwrap_or(0)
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

    /// Looks through a vehicle: each keeps its camera as it was left. An orbiter has no gap of the rover's to black out: a
    /// blackout of the rover ends while the operator watches an orbiter, and one begins again on the way back if the rover's
    /// data are still missing then.
    pub fn look_through(&mut self, node: Node) {
        if node == self.vehicle || (node != Node::Rover && self.sim.orbiter(node).is_none()) {
            return;
        }
        self.parked[index(self.vehicle)] = self.cam;
        self.cam = self.parked[index(node)];
        self.vehicle = node;
        self.track = None;
        self.picture = None;
        self.sky_shot = None;
        self.orbit.aim = None;
        self.chart.last_seen = 0.0;
        self.dirty = true;
        self.sim.set_watch_rover(node == Node::Rover);
    }

    /// The moment of the vehicle that the operator sees now, and whether its data come in live. An orbiter's moment is one
    /// light time of its own way ago; while it has no way to Earth its data stay on board and the console holds the last
    /// moment that came.
    pub fn view(&self) -> (f64, bool) {
        match self.vehicle {
            Node::Rover => (self.sim.view_time(), true),
            n => {
                let live = self.sim.view_time_of(n);
                let up = self.sim.orbiter(n).is_some_and(|o| o.link.up());
                match self.sim.history_of(n).last() {
                    Some(s) if live - s.t > LIVE_GAP_S => (s.t, false),
                    None if !up => (live, false),
                    _ => (live, true),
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
        if !self.orbit.sky.as_ref().is_some_and(|s| s.node == n && (tv - s.t).abs() <= max_age) {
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
        let other: Vec<(Point, f64)> = ORBITERS
            .iter()
            .copied()
            .filter(|o| *o != n)
            .filter_map(|o| orbiter::fix(astro, tv, o).and_then(|of| orbview::other_orbiter(&model, &fix, &of, &e, o == Node::Mpo)))
            .collect();
        let bodies = orbview::visible_bodies(&model, &fix, &e, &other, self.assets.sky.as_ref().map(|s| &s.catalog));
        let relay = other.into_iter().map(|(p, _)| p).collect();
        Some(OrbitSky { node: n, t: tv, fix, enu: e, model, bodies, relay })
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
        let scene = OrbitScene {
            fix: &os.fix,
            enu: os.enu,
            sky: &os.model,
            stars: sky.map(|s| &s.catalog),
            milky: sky.and_then(|s| s.milkyway.as_ref()),
            bodies: Some(&*self.assets.bodies),
            relay: os.relay.clone(),
            ground: orbview::Ground { overview: overview.as_deref(), regions, terrain: Some(&self.terrain), gens },
            weather: &weather,
            thermal: &thermal,
            seed: self.orbit_seed(),
        };
        let cam = OrbitCam { yaw: self.cam.az * DEG, pitch: self.cam.el * DEG, fov: self.cam.fov * DEG };
        let set = Settings { w, h, mode: self.cam.mode, gain: 1.0, frame: self.frame.wrapping_add(1), max_range: 0.0 };
        let t0 = std::time::Instant::now();
        let img = orbview::render(&scene, &cam, &set);
        let ms = t0.elapsed().as_secs_f32() * 1000.0;
        let aim = orbview::aim(&os.fix, &os.enu, &cam, w, overview.as_deref());
        let bodies = os.bodies.clone();
        self.frame = set.frame;
        self.render_ms = if self.picture.is_some() { 0.8 * self.render_ms + 0.2 * ms } else { ms };
        self.picture = Some(img);
        self.sky_shot = Some(SkyShot { az: self.cam.az, el: self.cam.el, fov: self.cam.fov, bodies });
        self.picture_at = self.real_t;
        self.dirty = false;
        self.orbit.aim = aim;
        self.adapt_resolution(prefs);
        self.want_patch(aim);
        self.want_close_imagery(aim);
        true
    }

    /// The 5 m imagery (CTX) of the place the orbiter looks at closely is downloaded and made in the background when it is
    /// not here: the best data for a pixel finer than the 200 m windows can give (`orbview::GEN_FP_M`).
    fn want_close_imagery(&mut self, aim: Option<(f64, f64, f64)>) {
        let Some((lon, lat, _)) = aim.filter(|a| a.2 <= orbview::GEN_FP_M) else { return };
        if let Some(t) = TileId::containing(lon, lat) {
            let why = format!("for the close look of {}", self.vehicle.short());
            self.ask_tile(t, true, &why);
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

    /// Takes in the windows read in the background once they are there.
    pub(super) fn poll_patch(&mut self) {
        let Some(job) = self.orbit.job.as_ref() else { return };
        if !job.done.load(Ordering::Acquire) {
            return;
        }
        let result = job.result.lock().ok().and_then(|mut g| g.take());
        self.orbit.job = None;
        match result {
            Some(Ok(r)) => {
                // the ground model of the place (the rover's, with every tile of 5 m imagery that is here or comes)
                let ctx = self.assets.geo.ctx.clone();
                let tiles = ctx.view();
                self.orbit.patch = Some(Arc::new(Generator::with_tiles(World::new(r.lon, r.lat), r, ctx, tiles, self.sim.chaos)));
                self.dirty = true;
            }
            _ => self.orbit.patch_retry_at = self.real_t + PATCH_RETRY_S,
        }
    }

    /// Whether windows of the global rasters are being read for a close look of an orbiter.
    pub fn reading_patch(&self) -> bool {
        self.orbit.job.is_some()
    }

    /// Where a place on the ground is in the orbiter's picture (on a screen rectangle of `w` x `h`) and how far it is (km).
    pub fn orbit_project(&self, lon: f64, lat: f64, h_m: f64, w: usize, h: usize) -> Option<(f64, f64, f64)> {
        let s = self.orbit.sky.as_ref().filter(|s| s.node == self.vehicle)?;
        let cam = OrbitCam { yaw: self.cam.az * DEG, pitch: self.cam.el * DEG, fov: self.cam.fov * DEG };
        orbview::project_ground(&s.fix, &s.enu, &cam, w, h, lon, lat, h_m)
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
        let cam = OrbitCam { yaw: self.cam.az * DEG, pitch: self.cam.el * DEG, fov: self.cam.fov * DEG };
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
