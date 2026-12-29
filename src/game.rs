//! A running game: the simulation, the 3D terrain around the rover, and everything the operator is looking at
//! (camera direction, plan, chart and map settings).

use crate::astro::{az_el, Astro};
use crate::audio::SoundParams;
use crate::autocam::{AutoCam, Interest, Surroundings};
use crate::chaos::Chaos;
use crate::comms::Node;
use crate::ctx::{GameTiles, Stage, TileId, TileSet, FRESH_KEEP_M};
use crate::env::{declination, Site};
use crate::ground::{Ground, PlanetGround};
use crate::mapview::MapState;
use crate::prefs::Prefs;
use crate::render::*;
use crate::rover::LOW_RANGE_MAX_LEG_M;
use crate::session::{self, Assets, Loaded};
use crate::sim::{Sim, MAX_WAYPOINTS};
use crate::sky::{Craft, SkyBody};
use crate::telemetry::{Pose, Reading};
use crate::terrain::{Terrain, MAT_SAND};
use crate::ui::Pace;
use crate::util::*;
use crate::world::{self, Conditions};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// Height of the cameras above the ground with the camera mast down, metres (the mast lifts them higher: `Game::eye_m`).
pub const EYE_M: f64 = 2.0;
/// How far a camera-direction waypoint goes (cycled with a key).
pub const AHEAD_M: [f64; 6] = [30.0, 100.0, 300.0, 1000.0, 3000.0, 10_000.0];
pub const RESOLUTIONS: [(usize, usize); 9] = [(320, 168), (480, 252), (640, 336), (800, 420), (1024, 538), (1280, 672), (1536, 806), (1600, 840), (2048, 1075)];
pub const CHART_WINDOWS_S: [f64; 7] = [300.0, 900.0, 3600.0, 3.0 * 3600.0, 6.0 * 3600.0, 24.0 * 3600.0, 0.0];
/// The shortest and the longest window that a chart can be zoomed or typed to, seconds: three samples of the ten-second
/// period, and some two months.
pub const CHART_WINDOW_MIN_S: f64 = 30.0;
pub const CHART_WINDOW_MAX_S: f64 = 6.0e6;
pub const MAX_SPEED_KMH: f64 = 25.0;
/// The slowest speed limit: the 0.2 m/s that the rover keeps as its slowest drive.
pub const MIN_SPEED_KMH: f64 = 0.72;
/// The drawn terrain is rebuilt around the rover when it is this far (times 1.2) from the centre of its map windows.
const REBASE_DRAWN_M: f64 = 25_000.0;
/// A tile whose download failed is asked for again after this long (game seconds).
const PREFETCH_RETRY_S: f64 = 600.0;
/// How long the ground takes to build, as long as no ground has been built yet (s).
const BUILD_SECS_GUESS: f64 = 5.0;
/// A ground built for imagery that arrived, which would change the ground under the rover (see `ctx::TileSet`), is built
/// again at once this many times in a row; after that the next try waits `GUARD_WAIT_S` more for every further one, up to
/// `GUARD_WAIT_MAX_S` (real seconds). Such a ground is never put in use.
const GUARD_TRIES_AT_ONCE: u32 = 3;
const GUARD_WAIT_S: f64 = 2.0;
const GUARD_WAIT_MAX_S: f64 = 20.0;
/// A machine of the catalogue weighs less for the auto camera the farther it is, down to a fifth this far away (m); the
/// auto camera is told what there is around the rover this often (real seconds).
const AUTO_LOOK_RANGE_M: f64 = 5_000.0;
const AUTO_SURROUNDINGS_S: f64 = 1.5;
/// The same for an orbiter, which flies some 3 km a second.
const ORBIT_SURROUNDINGS_S: f64 = 0.5;
/// Seconds in which the auto camera brings a picture that a hand turned about its line of sight upright again.
const AUTO_ROLL_S: f64 = 3.0;
/// How far the rover's camera draws the ground (m); the map draws the cone of its view this far, or to the edge of the map.
pub const CAMERA_RANGE_M: f64 = 380_000.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Camera,
    Sensors,
    Map,
    Charts,
    Commands,
    System,
    Objects,
    Settings,
}

impl Page {
    pub const ALL: [Page; 8] = [Page::Camera, Page::Sensors, Page::Map, Page::Charts, Page::Commands, Page::System, Page::Objects, Page::Settings];

    pub fn label(self) -> &'static str {
        match self {
            Page::Camera => "CAMERA",
            Page::Sensors => "SENSORS",
            Page::Map => "MAP",
            Page::Charts => "CHARTS",
            Page::Commands => "COMMANDS",
            Page::System => "SYSTEM",
            Page::Objects => "OBJECTS",
            Page::Settings => "SETTINGS",
        }
    }

    pub fn from_f(n: u8) -> Option<Page> {
        Page::ALL.get((n as usize).checked_sub(1)?).copied()
    }

    pub fn number(self) -> u8 {
        Page::ALL.iter().position(|p| *p == self).unwrap_or(0) as u8 + 1
    }
}

#[derive(Clone, Copy, Debug)]
pub struct CameraView {
    /// Compass bearing the camera looks at, degrees clockwise from north.
    pub az: f64,
    /// Degrees above the horizon: up to 90, the zenith.
    pub el: f64,
    /// Horizontal field of view, degrees.
    pub fov: f64,
    pub mode: CamMode,
    pub ahead: usize,
    /// Names of the bodies in the sky are written on the picture.
    pub labels: bool,
    /// The body in the sky that the camera was last pointed at (empty: none).
    pub body: &'static str,
    /// How far down the camera turns, degrees: the rover's mast camera 45 below the horizon (straight down from a camera
    /// mast of `MAST_NADIR_M` or more: `Game::fit_el_min`), an orbiter's straight down.
    pub el_min: f64,
    /// The camera of an orbiter, which turns freely (`free`).
    pub orbit: bool,
    /// Two exposures in one picture (`render::Settings::two_exposures`): on at first for the orbiters, whose sky goes black
    /// as soon as some of lit Mars is in the picture, off for the rover; X switches it.
    pub two_exposures: bool,
    /// How far the picture is turned about the line of sight, degrees (`Projector::rolled`): always 0 on the rover, whose
    /// camera turns about the vertical and tilts; an orbiter's camera turns freely (`look`), and what it does to the
    /// picture is kept here.
    pub roll: f64,
    /// G: the camera looks the way the vehicle goes and turns with it (`Game::drive_forward`), off to a side by what a hand
    /// turned it; `None` when it does not.
    pub forward: Option<Forward>,
}

/// The forward view of a camera: how far a hand has turned it from the way the vehicle goes (degrees, clockwise, and
/// degrees up) and the bearing and elevation the view gave the camera last (a camera that is not there now was turned by
/// a hand since).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Forward {
    pub offset: f64,
    pub set_az: f64,
    pub offset_el: f64,
    pub set_el: f64,
}

impl CameraView {
    /// One second of arc is the telescope at its longest: from Mars the planets (Neptune 2.2" at the least) and the large moons
    /// (Ganymede 1.1 to 2.1", Titan 0.6 to 1.0") fill the picture, while Pluto, the moons of Uranus and the asteroids stay
    /// smaller than the view even at 1" (where the maps run out of detail the picture is only magnified: the terrain has
    /// nothing finer than its 12 cm cells); 180 degrees is a fish-eye that shows the whole sky down to the horizon.
    pub const FOV_MIN: f64 = 1.0 / 3600.0;
    pub const FOV_MAX: f64 = 180.0;
    pub const EL_MAX: f64 = 90.0;
    pub const EL_MIN: f64 = -45.0;
    /// From this height of the camera mast up (metres, as the pictures show it) the rover's camera turns straight down: the
    /// rover is no longer in the way.
    pub const MAST_NADIR_M: f64 = 5.0;
    /// Where an orbiter's camera looks at first and after HOME: straight down, with this field of view.
    pub const ORBIT_FOV: f64 = 40.0;

    pub fn new(heading: f64) -> CameraView {
        CameraView { az: heading, el: 0.0, fov: 70.0, mode: CamMode::Visible, ahead: 1, labels: false, body: "", el_min: Self::EL_MIN, orbit: false, roll: 0.0, two_exposures: false, forward: None }
    }

    /// The camera of a relay orbiter: it looks straight down at first, north at the top of the picture, and turns all the way
    /// round.
    pub fn orbiter() -> CameraView {
        CameraView { az: 0.0, el: -90.0, fov: Self::ORBIT_FOV, el_min: -90.0, orbit: true, two_exposures: true, ..CameraView::new(0.0) }
    }

    /// Decimals of the degrees of the aim in a readout: a view of a few degrees is aimed in steps of a few thousandths, one of
    /// a second of arc (a pixel is 0.0000004 degree) in ten-millionths.
    pub fn aim_decimals(&self) -> usize {
        match self.fov {
            f if f < 0.001 => 7,
            f if f < 0.01 => 6,
            f if f < 0.1 => 5,
            f if f < 1.0 => 3,
            f if f < 10.0 => 2,
            _ => 1,
        }
    }

    /// Degrees that one press of an arrow key turns the camera: a fourteenth of the view at the coarse step (Shift), what a
    /// plain key turned before; a tenth of that at the plain key (some six pixels of the picture), a hundredth at the finest (Ctrl).
    pub fn turn_step(&self, pace: Pace) -> f64 {
        self.fov / 14.0 * pace.pick(0.01, 0.1, 1.0)
    }

    /// What one press of a zoom key (or one turn of the wheel) multiplies the field of view by: 15 % narrower at the coarse
    /// step (Shift), what a plain key did before, a fifth of that at the plain key and a twentieth at the finest (Ctrl). A
    /// turn of the wheel goes further than a key press.
    pub fn zoom_factor(pace: Pace, wheel: bool) -> f64 {
        if wheel {
            pace.pick(0.98, 0.92, 0.8)
        } else {
            pace.pick(0.85f64.powf(0.04), 0.85f64.powf(0.2), 0.85)
        }
    }

    pub fn turn(&mut self, d_az: f64, d_el: f64) {
        self.az = wrap360(self.az + d_az);
        self.el = (self.el + d_el).clamp(self.el_min, Self::EL_MAX);
    }

    /// Whether the camera turns freely, all the way round in every direction (an orbiter's), or about the vertical and up
    /// and down to its limits like the camera of a first-person game (the rover's, also when it may look straight down).
    pub fn free(&self) -> bool {
        self.orbit
    }

    /// Turns the camera by what the mouse or an arrow key asks: `right` degrees to the right and `up` degrees up of the
    /// picture as it is. The rover's camera turns about the vertical and tilts (`turn`); a free one turns about the axes of
    /// its own picture (`look`), so that a drag moves the picture the same way wherever the camera points, the nadir too.
    pub fn steer(&mut self, right: f64, up: f64) {
        if self.free() {
            self.look(right, up);
        } else {
            self.turn(right, up);
        }
    }

    /// The directions of the camera (east, north, up): where it looks, the right and the top of its picture.
    pub fn frame(&self) -> (V3, V3, V3) {
        let p = crate::sky::Projector::new(self.az * DEG, self.el * DEG, 1.0, 2, 2).rolled(self.roll * DEG);
        (p.fwd, p.right, p.up)
    }

    /// Turns the camera about the top of its picture by `right` degrees and then about its right by `up` degrees, and keeps
    /// the result as an azimuth, an elevation and the roll of the picture. Straight down or up, where the azimuth means
    /// nothing, the picture keeps its top where it was.
    pub fn look(&mut self, right: f64, up: f64) {
        let (f, r, u) = self.frame();
        let (sa, ca) = (right * DEG).sin_cos();
        let (f, r) = (f * ca + r * sa, r * ca - f * sa);
        let (sb, cb) = (up * DEG).sin_cos();
        let (f, u) = (f * cb + u * sb, u * cb - f * sb);
        let _ = r;
        self.set_frame(f.unit(), u.unit());
    }

    /// Takes the direction `f` the camera looks in and the top `u` of its picture as an azimuth, an elevation and a roll.
    fn set_frame(&mut self, f: V3, u: V3) {
        let horizontal = f.x.hypot(f.y);
        let el = f.z.atan2(horizontal) / DEG;
        let az = if horizontal > 32.0 * f64::EPSILON {
            f.x.atan2(f.y) / DEG
        } else {
            // straight down the top of the picture is the azimuth of the camera, straight up its bottom
            let a = u.x.atan2(u.y) / DEG;
            if f.z < 0.0 { a } else { a + 180.0 }
        };
        let base = crate::sky::Projector::new(az * DEG, el * DEG, 1.0, 2, 2);
        let roll = (-u.dot(base.right)).atan2(u.dot(base.up)) / DEG;
        self.az = wrap360(az);
        self.el = el;
        self.roll = if roll.abs() < 1e-9 { 0.0 } else { roll };
    }

    pub fn zoom(&mut self, factor: f64) {
        self.fov = (self.fov * factor).clamp(Self::FOV_MIN, Self::FOV_MAX);
    }
}

/// What the camera picture shows of the sky, kept with the picture: the labels follow the picture, not the controls
/// (which move on while the game is paused or between two pictures).
#[derive(Clone, Debug)]
pub struct SkyShot {
    pub az: f64,
    pub el: f64,
    pub fov: f64,
    pub roll: f64,
    pub bodies: Vec<SkyBody>,
    /// Where the picture was taken from (for what lies under its cross: `Game::under_cross`).
    pub eye: Eye,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ChartState {
    pub sel: usize,
    /// The preset of `CHART_WINDOWS_S` that gives the length of the window, unless `custom_s` does.
    pub window: usize,
    /// The length of the window in seconds after a zoom or a typed length (0: that of the preset).
    pub custom_s: f64,
    /// Seconds the window is scrolled back from the newest sample.
    pub back_s: f64,
    /// Newest sample time at the previous draw, used to keep a scrolled-back window in place.
    pub last_seen: f64,
}

impl ChartState {
    /// The length of the window in seconds; `all` is the length of the whole history, which the last preset shows.
    pub fn window_s(&self, all: f64) -> f64 {
        if self.custom_s > 0.0 {
            return self.custom_s;
        }
        match CHART_WINDOWS_S[self.window.min(CHART_WINDOWS_S.len() - 1)] {
            w if w > 0.0 => w,
            _ => all.max(10.0),
        }
    }

    /// Takes one of the presets (and goes back to the newest samples).
    pub fn set_preset(&mut self, i: usize) {
        self.window = i.min(CHART_WINDOWS_S.len() - 1);
        self.custom_s = 0.0;
        self.back_s = 0.0;
    }

    /// A window of the typed length: 0 or less shows the whole history, others stay between the shortest and the longest window
    /// (the length of a preset is the preset).
    pub fn set_window_s(&mut self, s: f64) {
        if s.is_nan() {
            return;
        }
        if s <= 0.0 {
            self.window = CHART_WINDOWS_S.len() - 1;
            self.custom_s = 0.0;
            return;
        }
        let s = s.clamp(CHART_WINDOW_MIN_S, CHART_WINDOW_MAX_S);
        match CHART_WINDOWS_S[..CHART_WINDOWS_S.len() - 1].iter().position(|w| (w - s).abs() < 1e-6) {
            Some(i) => {
                self.window = i;
                self.custom_s = 0.0;
            }
            None => self.custom_s = s,
        }
    }

    /// The window one step longer or shorter: a tenth of its length, three times at the coarse pace (Shift; about what the
    /// steps between the presets were), a hundredth at the finest (Ctrl). `all` as for `window_s`.
    pub fn zoom_window(&mut self, longer: bool, pace: Pace, all: f64) {
        let factor = pace.pick(1.01, 1.1, 3.0);
        let now = self.window_s(all);
        self.set_window_s(if longer { now * factor } else { now / factor });
    }
}

struct CondCache {
    t: f64,
    x: f64,
    y: f64,
    gen_id: usize,
    cond: Conditions,
    lut: ThermalLut,
    /// The moment the bodies of `cond.model` are placed for (`t` when it was made; see `Game::retime_sky`).
    sky_t: f64,
}

struct RebaseJob {
    result: Mutex<Option<Result<(Arc<dyn Ground>, Terrain), String>>>,
    done: AtomicBool,
    /// The frame of the simulation (see `Sim::ground_gen`) when the job began.
    gen: u64,
    /// The randomness the terrain of the job is built with.
    chaos: Chaos,
    started: std::time::Instant,
    /// The job was begun for imagery that has arrived (`Game::refresh_terrain`): a job that fails asks for it again.
    refresh: bool,
}

pub struct Game {
    pub assets: Arc<Assets>,
    pub sim: Sim,
    pub terrain: Terrain,
    pub page: Page,
    pub cam: CameraView,
    /// The camera that looks around by itself (key A).
    pub auto: AutoCam,
    auto_sur: Option<(f64, Surroundings)>,
    auto_width: usize,
    /// What the auto camera has found to show from the vehicle on show (`programme`).
    prog: programme::Programme,
    /// What the cameras follow (keys C, F and K: see `target`) and whether they follow it now.
    target: Option<Target>,
    object_point: Option<(usize, V3)>,
    follow: bool,
    /// Where the following put the camera last (azimuth, elevation, roll): a camera that is elsewhere has been turned by a
    /// hand, and the following ends.
    aimed: Option<(f64, f64, f64)>,
    /// The body followed is a moon of Mars dark in the shadow of Mars (it is said once).
    dark: bool,
    pub plan: Vec<(f64, f64)>,
    pub speed_kmh: f64,
    /// The height the next command of the camera mast sends it to, metres.
    pub mast_m: f64,
    pub cmd_sel: usize,
    pub sens_sel: usize,
    pub chart: ChartState,
    /// What the chart drew last, kept while its window and samples stay (`charts::ChartCache`).
    pub(crate) chart_cache: Option<crate::charts::ChartCache>,
    pub map: MapState,
    pub obj_sel: usize,
    pub set_sel: usize,
    pub paused: bool,
    pub frame: u32,
    pub picture: Option<Image>,
    camera: camera::CameraState,
    /// The sky of `picture`: where the camera looked and which bodies were where.
    pub sky_shot: Option<SkyShot>,
    /// Real time (seconds in this game) at which `picture` was drawn.
    pub picture_at: f64,
    pub render_ms: f32,
    /// Picture size index chosen by the frame rate.
    pub auto_res: usize,
    pub dirty: bool,
    pub toast: Option<(String, f64)>,
    /// Real seconds this game has been running.
    pub real_t: f64,
    /// Real seconds spent playing (not paused).
    pub play_t: f64,
    cond: Option<CondCache>,
    /// Metres (east, north) the wind has carried the clouds since this game was opened, and the view time it is up to date for.
    cloud_shift: (f64, f64),
    cloud_t: f64,
    reading: Option<(f64, Reading)>,
    forecast: Option<(f64, Vec<(f64, bool)>)>,
    rebase: Option<Arc<RebaseJob>>,
    /// No new terrain rebuild before this game time (after a failed one).
    rebase_retry_at: f64,
    prefetch: HashMap<TileId, f64>,
    views: motion::Views,
    view_jobs: HashMap<TileId, crate::ctx::Claim>,
    view_wanted: Vec<TileId>,
    view_page: Option<(Page, CamMode)>,
    detail_time: f64,
    prefetch_at: f64,
    /// The tiles of the 5 m imagery that the game has not taken in and whose ground the rover's camera showed with pixels
    /// finer than the global maps: they are taken in when they are here, however far away (`want_view_imagery`).
    view_tiles: Vec<TileId>,
    /// When the chunks of the 5 m imagery that failed to decode are tried again (`CtxStore::retry_failed`), and how many
    /// were readable after all when the ground was last asked to be built for them.
    ctx_retry_at: f64,
    ctx_recoveries: u64,
    refresh_terrain: bool,
    /// How long the last ground took to build (s): the rover drives on while it is being built.
    build_secs: f64,
    /// How often in a row a finished ground was built again because the rover had driven out of the place where it leaves
    /// the ground alone (see `ctx::TileSet`): such a ground is never put in use, and after a few tries the next one waits a
    /// little.
    guard_tries: u32,
    /// The 5 m imagery of this game: the tiles its ground is made from and the arrivals it keeps the old ground for.
    pub tiles: Arc<GameTiles>,
    slow_frames: u32,
    fast_frames: u32,
    /// The vehicle the operator looks through: the rover, or one of the relay orbiters (key O).
    pub vehicle: Node,
    /// The cameras of the vehicles, as they were left when the operator turned to another (in the order of `Node::ALL`).
    parked: [vehicles::Parked; 3],
    /// The vehicles share their target, following, body of K, sensor row, map, charts and units (`look_through`); the
    /// preference `sharevehicles`, off by default.
    pub shared_views: bool,
    orbit: vehicles::OrbitCache,
    /// The ground model read for a map of a place far from the rover's ground.
    map_model: vehicles::MapModel,
    /// How many samples of each vehicle's history (in the order of `Node::ALL`) have the readings of its camera
    /// (`Sim::note_camera`): the ones that had reached Earth before the game was started or loaded keep what they have.
    cam_noted: [usize; 3],
}

impl Game {
    pub fn new(assets: Arc<Assets>, loaded: Loaded) -> Game {
        let Loaded { sim, terrain, tiles } = loaded;
        // the detail of the bodies of the sky below their maps follows the randomness of the game
        assets.bodies.set_chaos(sim.chaos);
        let mast_m = sim.truth_mast().1;
        let heading = sim.view_pose().heading as f64;
        let seed = sim.chaos.seed ^ 0xA070_CA3D;
        let ctx_recoveries = assets.geo.ctx.recoveries();
        let cam_noted = Node::ALL.map(|n| sim.history_of(n).len());
        Game {
            assets,
            sim,
            terrain,
            page: Page::Camera,
            cam: CameraView::new(heading),
            auto: AutoCam::new(seed),
            auto_sur: None,
            auto_width: crate::gfx::W,
            prog: programme::Programme::default(),
            target: None,
            object_point: None,
            follow: false,
            aimed: None,
            dark: false,
            plan: Vec::new(),
            speed_kmh: 12.0,
            mast_m,
            cmd_sel: 0,
            sens_sel: 0,
            chart: ChartState::default(),
            chart_cache: None,
            map: MapState::default(),
            obj_sel: 0,
            set_sel: 0,
            paused: false,
            frame: 0,
            picture: None,
            camera: camera::CameraState::default(),
            sky_shot: None,
            picture_at: -1.0,
            render_ms: 50.0,
            auto_res: 1,
            dirty: true,
            toast: None,
            real_t: 0.0,
            play_t: 0.0,
            cond: None,
            cloud_shift: (0.0, 0.0),
            cloud_t: f64::NEG_INFINITY,
            reading: None,
            forecast: None,
            rebase: None,
            rebase_retry_at: 0.0,
            prefetch: HashMap::new(),
            views: motion::Views::default(),
            view_jobs: HashMap::new(),
            view_wanted: Vec::new(),
            view_page: None,
            detail_time: Prefs::default().detail_use_time_s,
            prefetch_at: -100.0,
            view_tiles: Vec::new(),
            ctx_retry_at: crate::ctx::RETRY_DECODE.as_secs_f64(),
            ctx_recoveries,
            refresh_terrain: false,
            build_secs: BUILD_SECS_GUESS,
            guard_tries: 0,
            tiles,
            slow_frames: 0,
            fast_frames: 0,
            vehicle: Node::Rover,
            parked: [vehicles::Parked::new(CameraView::new(heading)), vehicles::Parked::new(CameraView::orbiter()), vehicles::Parked::new(CameraView::orbiter())],
            shared_views: false,
            orbit: vehicles::OrbitCache::default(),
            map_model: vehicles::MapModel::default(),
            cam_noted,
        }
    }

    pub fn say(&mut self, text: &str) {
        self.toast = Some((text.to_string(), self.real_t + 4.0));
    }

    pub fn toast_text(&self) -> Option<&str> {
        self.toast.as_ref().filter(|(_, until)| *until > self.real_t).map(|(t, _)| t.as_str())
    }

    // ---------------------------------------------------------------------------------------------
    // time

    /// Advances the game by `dt` real seconds.
    pub fn update(&mut self, dt: f64) {
        self.real_t += dt;
        if self.paused {
            return;
        }
        self.play_t += dt;
        if self.sim.blackout().is_some() {
            self.sim.blackout_tick(dt, 0.025);
        } else {
            let mut left = dt.clamp(0.0, 10.0);
            while left > 1e-9 && self.sim.blackout().is_none() {
                let d = left.min(0.5);
                self.sim.update(d);
                left -= d;
            }
        }
        self.manage_rebase();
        self.poll_patch();
        self.fit_el_min();
        let pose = self.sim.view_pose();
        let (x, y) = self.terrain.gen.world.to_xy(pose.lon, pose.lat);
        self.terrain.update(x, y);
        if self.real_t - self.prefetch_at > 3.0 {
            self.prefetch_at = self.real_t;
            self.prefetch_neighbours();
        }
        self.follow_target();
        self.drive_forward();
        self.drive_auto_camera(dt);
        self.note_cameras();
    }

    /// The way the vehicle on show goes (compass degrees): the rover's heading, an orbiter's ground track.
    pub fn travel_heading(&self) -> f64 {
        self.travel_dir().0
    }

    /// The way the vehicle on show goes at its view time, as the bearing and the elevation of its camera (degrees): the
    /// rover's heading, tilted up or down as the ground under it slopes along it (`Pose::pitch`; a rover that stands still
    /// looks the same way, the way it would drive off); an orbiter's velocity over the ground below it, which climbs or
    /// sinks against its local horizontal as an elliptic orbit goes out or in (`orbiter::flight_dir`).
    pub fn travel_dir(&self) -> (f64, f64) {
        match crate::orbiter::flight_dir(&self.assets.astro, self.view_time(), self.vehicle) {
            Some(d) if self.on_orbiter() => d,
            _ => {
                let pose = self.sim.view_pose();
                (pose.heading as f64, pose.pitch as f64)
            }
        }
    }

    /// G: the camera looks the way the vehicle goes and turns with it (`travel_dir`: the bearing and the elevation, with
    /// the horizon level in the picture), or stays where it is. It ends the following of a target and the auto camera, as
    /// they end it.
    pub fn toggle_forward(&mut self) {
        if self.cam.forward.take().is_some() {
            self.say("forward view off: the camera stays where it is (G looks forward again)");
            return;
        }
        self.stop_tracking();
        self.auto.set_on(false);
        let (az, el) = self.travel_dir();
        let (az, el) = (wrap360(az), el.clamp(self.cam.el_min, CameraView::EL_MAX));
        (self.cam.az, self.cam.el, self.cam.roll) = (az, el, 0.0);
        self.cam.forward = Some(Forward { offset: 0.0, set_az: az, offset_el: 0.0, set_el: el });
        self.dirty = true;
        let who = if self.on_orbiter() { format!("{} flies", self.vehicle.short()) } else { "the rover drives".to_string() };
        self.say(&format!("forward view: the camera looks the way {} and turns with it (arrows or a drag turn it off to a side or up and down, it keeps that; G stops it)", who));
    }

    /// Keeps the camera of the forward view (`toggle_forward`) turned the way the vehicle goes, off to the side and up or
    /// down by what a hand has turned it since. Following a target or the auto camera end it.
    fn drive_forward(&mut self) {
        let Some(f) = self.cam.forward else { return };
        if self.following().is_some() || self.auto.on {
            self.cam.forward = None;
            return;
        }
        let offset = wrap180(f.offset + wrap180(self.cam.az - f.set_az));
        let offset_el = f.offset_el + (self.cam.el - f.set_el);
        let (way, climb) = self.travel_dir();
        let az = wrap360(way + offset);
        let el = (climb + offset_el).clamp(self.cam.el_min, CameraView::EL_MAX);
        if wrap180(az - self.cam.az).abs().max((el - self.cam.el).abs()) > self.cam.fov / 320.0 {
            self.dirty = true;
        }
        (self.cam.az, self.cam.el) = (az, el);
        self.cam.forward = Some(Forward { offset, set_az: az, offset_el, set_el: el });
    }

    /// Lets the auto camera move the camera of the vehicle on show, when it is on and there is something to see (not in a
    /// blackout, not after the loss of the rover, not while the camera follows a target). What there is to show is listed
    /// anew every second or so (`programme`); where the thing looked at is, is worked out in every frame.
    fn drive_auto_camera(&mut self, dt: f64) {
        if !self.auto.on || self.following().is_some() || self.orbiter_unheard() || self.sim.blackout().is_some() || self.sim.game_over().is_some() {
            return;
        }
        self.programme_step();
        // an orbiter flies some 3 km a second: what it sees is worked out more often
        let every = if self.on_orbiter() { ORBIT_SURROUNDINGS_S } else { AUTO_SURROUNDINGS_S };
        if self.auto_sur.as_ref().is_none_or(|(at, _)| self.real_t - at >= every) {
            let show = if self.on_orbiter() { self.orbit_show() } else { self.rover_show() };
            self.take_show(show);
        }
        self.follow_look();
        let Some((_, sur)) = self.auto_sur.as_ref() else { return };
        if self.auto.tick(dt, &mut self.cam, sur) {
            // a picture that a hand turned about its line of sight (an orbiter's) comes upright again as the camera moves
            if self.cam.roll != 0.0 {
                self.cam.roll *= (1.0 - dt / AUTO_ROLL_S).max(0.0);
                if self.cam.roll.abs() < 0.05 {
                    self.cam.roll = 0.0;
                }
            }
            self.dirty = true;
        }
        self.say_look();
    }

    /// What there is around the rover for the auto camera to show (`programme::rover_show`).
    #[cfg(test)]
    fn surroundings(&self) -> Option<Surroundings> {
        self.rover_show().map(|show| show.0)
    }

    fn manage_rebase(&mut self) {
        if let Some(job) = self.rebase.clone() {
            if job.done.load(Ordering::Acquire) {
                self.rebase = None;
                // the simulation has moved its own ground since (it skipped ahead through a blackout): what the job built
                // belongs to a frame that is gone, and the picture is built again on the new one
                if job.gen != self.sim.ground_gen() {
                    return;
                }
                // the randomness was changed while the terrain was being built: its details are those of the old level
                if job.chaos != self.sim.chaos {
                    self.sim.rebase_failed();
                    self.refresh_terrain = true;
                    return;
                }
                match job.result.lock().ok().and_then(|mut r| r.take()) {
                    Some(Ok((ground, terrain))) => {
                        self.build_secs = (0.5 * self.build_secs + 0.5 * job.started.elapsed().as_secs_f64()).clamp(1.0, 60.0);
                        // The rover has driven on while the ground was built. A tile that this ground has and the one the
                        // rover drives on lacks must not count at the place where the rover is now (see `ctx::TileSet`), or
                        // the ground would change under it: it is built again around the place the rover is going to be at.
                        let p = self.sim.truth_pose();
                        let have = self.sim.ground().generator().map(|g| g.tiles.clone());
                        let arrived: Vec<TileId> = match (ground.generator(), &have) {
                            (Some(new), Some(have)) => new
                                .tiles
                                .sorted()
                                .into_iter()
                                .filter(|t| !have.contains(*t) && new.tiles.fresh().iter().find(|f| f.tile == *t).is_none_or(|f| dist_bearing(f.lon, f.lat, p.lon, p.lat).0 > 0.6 * FRESH_KEEP_M))
                                .collect(),
                            _ => Vec::new(),
                        };
                        // a tile both grounds have that counts otherwise where the rover is (the game forgot its arrival
                        // while the rover was far, and the rover came back): it counts as on the rover's ground again
                        let changed: Vec<TileId> = match (ground.generator(), &have) {
                            (Some(new), Some(have)) => new.tiles.blended_otherwise(have, p.lon, p.lat),
                            _ => Vec::new(),
                        };
                        if let (false, Some(have)) = (changed.is_empty(), &have) {
                            self.tiles.keep_as(have, &changed);
                        }
                        if !arrived.is_empty() || !changed.is_empty() {
                            // such a ground is never put in use, however often it comes out so: the rover's ground stays as
                            // it is, and the tile waits for a ground built around where the rover is going to be next (after
                            // a few tries in a row, a little later: the rover turns or stops in ways the guess cannot know)
                            self.guard_tries += 1;
                            let (lon, lat) = destination(p.lon, p.lat, p.heading as f64, p.speed as f64 * self.build_secs);
                            if !arrived.is_empty() {
                                self.tiles.reanchor(&arrived, lon, lat);
                            }
                            self.refresh_terrain = true;
                            if self.guard_tries >= GUARD_TRIES_AT_ONCE {
                                self.rebase_retry_at = self.real_t + (GUARD_WAIT_S * (self.guard_tries + 1 - GUARD_TRIES_AT_ONCE) as f64).min(GUARD_WAIT_MAX_S);
                            }
                            return;
                        }
                        self.guard_tries = 0;
                        self.sim.install_ground(ground);
                        // this one is the picture's own doing: it is not a reason to build the picture again
                        let _ = self.sim.take_rebased();
                        self.terrain = terrain;
                        self.cond = None;
                        self.dirty = true;
                    }
                    Some(Err(e)) => {
                        self.say(&format!("terrain rebuild failed: {}", e));
                        self.sim.rebase_failed();
                        self.rebase_retry_at = self.real_t + 30.0;
                        self.refresh_terrain |= job.refresh;
                    }
                    None => {
                        self.sim.rebase_failed();
                        self.rebase_retry_at = self.real_t + 30.0;
                        self.refresh_terrain |= job.refresh;
                    }
                }
            }
            return;
        }
        if self.real_t < self.rebase_retry_at {
            return;
        }
        let mut anchor = (self.terrain.gen.world.lon0, self.terrain.gen.world.lat0);
        let region = (self.terrain.gen.region.lon, self.terrain.gen.region.lat);
        let pose = self.sim.view_pose();
        let refresh_asked = self.refresh_terrain;
        // the simulation asks for it, or the drawn terrain is far from the rover (the simulation skipped ahead)
        let mut request = self
            .sim
            .take_rebase_request()
            .or_else(|| (crate::util::dist_bearing(region.0, region.1, pose.lon, pose.lat).0 > 1.2 * REBASE_DRAWN_M).then_some((pose.lon, pose.lat)))
            // imagery that arrived after the ground was drawn is worked in by building the ground again here
            .or_else(|| std::mem::take(&mut self.refresh_terrain).then_some((pose.lon, pose.lat)));
        // the job that takes the request of the imagery with it asks for it again if it fails
        let refresh = refresh_asked && !self.refresh_terrain;
        if self.sim.take_rebased() {
            // the simulation moved its own ground (it skipped ahead through a blackout): the picture is built on the same
            // frame, so that what is drawn is what the rover drives on, and the frame is not re-anchored a second time
            anchor = self.sim.ground().origin();
            request = request.or(Some((pose.lon, pose.lat)));
        }
        if let Some((lon, lat)) = request {
            let chaos = self.sim.chaos;
            let job = Arc::new(RebaseJob { result: Mutex::new(None), done: AtomicBool::new(false), gen: self.sim.ground_gen(), chaos, started: std::time::Instant::now(), refresh });
            let (j, assets, tiles) = (job.clone(), self.assets.clone(), self.tiles.view());
            std::thread::spawn(move || {
                let r = crate::region::on_raster_workers(|| build_world(&assets, tiles, chaos, anchor, lon, lat));
                if let Ok(mut g) = j.result.lock() {
                    *g = Some(r);
                }
                j.done.store(true, Ordering::Release);
            });
            self.rebase = Some(job);
        }
    }

    /// Link changes at the rover in the next 36 hours as (rover time, link up afterwards), for a flat horizon.
    /// Recomputed at most every ten seconds.
    pub fn link_forecast(&mut self) -> &[(f64, bool)] {
        if self.forecast.as_ref().is_none_or(|(at, _)| self.real_t - at > 10.0) {
            let p = self.sim.truth_pose();
            let t0 = self.sim.earth_time();
            let mut out = Vec::new();
            let mut prev: Option<bool> = None;
            let mut t = t0;
            while t < t0 + 36.0 * 3600.0 && out.len() < 8 {
                let up = crate::comms::link_state(&self.assets.astro, crate::clock::et_from_unix(t), p.lon, p.lat, p.alt as f64, 0.5, &|_| 0.0).is_some_and(|l| l.up());
                if let Some(was) = prev {
                    if was != up {
                        out.push((t, up));
                    }
                }
                prev = Some(up);
                t += 90.0;
            }
            self.forecast = Some((self.real_t, out));
        }
        self.forecast.as_ref().map_or(&[][..], |(_, v)| v.as_slice())
    }

    pub fn rebuilding(&self) -> bool {
        self.rebase.is_some()
    }

    /// A terrain job that has finished, as if it had been running since the simulation was at frame `gen`.
    #[cfg(test)]
    pub(crate) fn inject_finished_rebase(&mut self, built: (Arc<dyn Ground>, Terrain), gen: u64) {
        let chaos = self.sim.chaos;
        self.rebase = Some(Arc::new(RebaseJob { result: Mutex::new(Some(Ok(built))), done: AtomicBool::new(true), gen, chaos, started: std::time::Instant::now(), refresh: false }));
    }

    /// A terrain job that has failed (begun for imagery that had arrived when `refresh`).
    #[cfg(test)]
    pub(crate) fn inject_failed_rebase(&mut self, refresh: bool) {
        let chaos = self.sim.chaos;
        let result = Mutex::new(Some(Err("the ground could not be built".to_string())));
        self.rebase = Some(Arc::new(RebaseJob { result, done: AtomicBool::new(true), gen: self.sim.ground_gen(), chaos, started: std::time::Instant::now(), refresh }));
    }

    /// Takes in the 5 m imagery that has arrived, and starts the download of the CTX tiles around the rover when it
    /// nears them (or stands on one that is missing): the tile under the rover first, the others in the order they were
    /// asked for. The ground is built again for a tile that has arrived, and what the rover stands on does not change
    /// (see `ctx::TileSet`).
    fn prefetch_neighbours(&mut self) {
        let p = self.sim.truth_pose();
        let ctx = self.assets.geo.ctx.clone();
        ctx.notice_arrivals();
        // chunks that could not be decoded are tried again now and then, but not near the rover: the ground under it stays
        // as it is. One that is readable now is in every ground at once, and the ground is built again, so that what is
        // drawn is what the rover drives on
        if self.real_t >= self.ctx_retry_at {
            self.ctx_retry_at = self.real_t + crate::ctx::RETRY_DECODE.as_secs_f64();
            ctx.retry_failed(p.lon, p.lat, crate::ctx::FRESH_FULL_M);
        }
        let recovered = ctx.recoveries();
        if recovered != self.ctx_recoveries {
            self.ctx_recoveries = recovered;
            self.refresh_terrain = true;
        }
        // the place the ground is going to be put in use at: the rover drives on while it is built
        let (alon, alat) = destination(p.lon, p.lat, p.heading as f64, p.speed as f64 * self.build_secs);
        let before = self.tiles.view();
        let arrived = self.tiles.take_in_also(alon, alat, &self.view_tiles);
        let have = self.tiles.view();
        self.view_tiles.retain(|t| !have.contains(*t));
        // an arrival forgotten far behind the rover is forgotten by its ground too, while the rover is away: the tile
        // counts in full there when the rover comes back
        if !Arc::ptr_eq(&before, &self.tiles.view()) {
            self.refresh_terrain = true;
        }
        if !arrived.is_empty() {
            self.refresh_terrain = true;
            let names: Vec<String> = arrived.iter().map(|t| t.name()).collect();
            for t in &arrived {
                self.prefetch.remove(t);
            }
            self.say(&format!("5 m imagery {} is here: it shows beyond {:.0} m from you, and nearer as you drive on", names.join(", "), FRESH_KEEP_M));
        }
        // how far ahead tiles are asked for: 8 km, and what the rover covers in half an hour when it is fast
        let reach = (p.speed as f64 * 1800.0).clamp(8_000.0, 25_000.0);
        let (dlat, dlon) = (reach / M_PER_DEG, reach / (M_PER_DEG * (p.lat * DEG).cos().abs().max(0.05)));
        let here = TileId::containing(p.lon, p.lat);
        let mut wanted: Vec<TileId> = Vec::new();
        for (a, b) in [(0.0, 0.0), (dlon, 0.0), (-dlon, 0.0), (0.0, dlat), (0.0, -dlat), (dlon, dlat), (-dlon, dlat), (dlon, -dlat), (-dlon, -dlat)] {
            if let Some(t) = TileId::containing(p.lon + a, p.lat + b) {
                if !wanted.contains(&t) {
                    wanted.push(t);
                }
            }
        }
        for t in wanted {
            if self.view_jobs.contains_key(&t) {
                self.assets.geo.ctx.ensure(t);
            }
            if let Some(msg) = self.ask_tile_unsaid(t, Some(t) == here, "", false) {
                self.say(&msg);
            }
        }
    }

    fn release_obsolete(&mut self) {
        self.view_jobs.retain(|t, claim| {
            if claim.progress().is_finished() { return false; }
            if self.view_wanted.contains(t) { return true; }
            if self.prog.ahead.contains(t) {
                claim.visible(None);
                return true;
            }
            self.prefetch.remove(t);
            false
        });
    }

    fn request_view(&mut self, tiles: &[(TileId, bool)], why: &str) {
        self.view_wanted.clear();
        self.view_wanted.extend(tiles.iter().map(|p| p.0).take(48));
        self.release_obsolete();
        let said: Vec<_> = tiles.iter().take(48).filter_map(|&(t, middle)| self.ask_tile_unsaid(t, middle, why, true)).collect();
        for m in said.iter().rev() { self.say(m); }
    }

    pub(crate) fn sync_view(&mut self, prefs: &Prefs, showing: bool) {
        self.detail_time = prefs.detail_use_time_s;
        let page = showing.then_some((self.page, self.cam.mode));
        if self.view_page != page {
            self.view_page = page;
            if !showing || self.page != Page::Map { self.map.leave(); }
            self.leave_camera();
            if let Some(maps) = self.assets.sky.as_ref().and_then(|s| s.milkyway.as_ref()).and_then(|m| m.maps.as_ref()) {
                maps.retain_bands(&[]);
            }
        }
        if showing && self.page == Page::Camera { self.track_direction(prefs); }
        if !self.auto.on || !showing || self.page != Page::Camera {
            self.prog.ahead.clear();
            if let Some(maps) = self.assets.sky.as_ref().and_then(|s| s.milkyway.as_ref()).and_then(|m| m.maps.as_ref()) {
                maps.clear_ahead();
            }
        }
        self.release_obsolete();
    }

    /// Asks for the CTX tile `t` in the background unless it is here, is being made, or failed less than
    /// `PREFETCH_RETRY_S` ago; `first` puts it ahead of the tiles that wait for their turn (the one the rover stands on, the
    /// place an orbiter looks at closely). Offline it says once that nothing is downloaded. `why` ends the message.
    fn ask_tile_unsaid(&mut self, t: TileId, first: bool, why: &str, for_view: bool) -> Option<String> {
        let ctx = self.assets.geo.ctx.clone();
        let why = if why.is_empty() { String::new() } else { format!(" {}", why) };
        if ctx.is_ready(t) {
            return None;
        }
        if ctx.is_offline() {
            if !self.prefetch.contains_key(&t) {
                self.prefetch.insert(t, self.real_t);
                return Some(format!("5 m imagery {} is not here and nothing is downloaded (offline): the 232 m map is used", t.name()));
            }
            return None;
        }
        let retry = match self.prefetch.get(&t) {
            None => true,
            Some(at) => ctx.job(t).is_none_or(|j| j.stage() == Stage::Failed) && self.real_t - at > PREFETCH_RETRY_S,
        };
        if retry {
            self.prefetch.insert(t, self.real_t);
            if for_view {
                let claim = ctx.claim_view(t);
                claim.visible(self.view_wanted.contains(&t).then_some(first));
                self.view_jobs.insert(t, claim);
            } else if first {
                ctx.ensure_first(t);
            } else {
                ctx.ensure(t);
            }
            return Some(format!("downloading 5 m imagery {} in the background{}", t.name(), why));
        } else if for_view {
            if self.view_wanted.contains(&t) && ctx.job(t).is_some_and(|p| !p.is_finished()) {
                self.view_jobs.entry(t).or_insert_with(|| ctx.claim_view(t)).visible(Some(first));
            }
        } else {
            if let Some(claim) = self.view_jobs.get(&t) { claim.keep(); }
            if first { ctx.prioritize(t); }
        }
        None
    }

    /// Tiles that are fetched in the background, or that could not be, with what is going on.
    pub fn downloads(&self) -> Vec<(TileId, String)> {
        let ctx = &self.assets.geo.ctx;
        let mut v: Vec<(TileId, String)> = self
            .prefetch
            .iter()
            .filter(|(t, _)| !ctx.is_ready(**t))
            .map(|(t, at)| {
                let text = match ctx.job(*t) {
                    Some(j) if j.stage() == Stage::Failed => format!("{}, asks again in {:.0} min", j.label(), ((PREFETCH_RETRY_S - (self.real_t - at)).max(0.0) / 60.0).ceil()),
                    Some(j) => format!("{} {:.0}%", j.label(), j.fraction() * 100.0),
                    None if ctx.is_offline() => "offline: not downloaded, the 232 m map is used".to_string(),
                    None => "waiting".to_string(),
                };
                (*t, text)
            })
            .collect();
        // and the jobs that something else asked for (a view from afar, a game that is being prepared)
        for (t, j) in self.background_jobs() {
            if !self.prefetch.contains_key(&t) {
                v.push((t, format!("{} {:.0}%", j.label(), j.fraction() * 100.0)));
            }
        }
        v.sort_by_key(|(t, _)| t.name());
        v
    }

    /// The tiles of the maps of the sky behind the stars that are being downloaded for the views (`skymaps`), if any.
    pub fn sky_downloads(&self) -> Option<crate::skymaps::Activity> {
        self.assets.sky.as_ref()?.milkyway.as_ref()?.maps.as_ref()?.activity()
    }

    /// The data made in the background right now: the CTX tiles that are downloaded, unpacked or converted to JPEG XL,
    /// or wait for their turn (the one under the rover first).
    pub fn background_jobs(&self) -> Vec<(TileId, Arc<crate::ctx::Progress>)> {
        self.assets.geo.ctx.running()
    }

    // ---------------------------------------------------------------------------------------------
    // what the rover reports

    /// The telemetry of the vehicle on show at the operator's view time, recomputed about once a second.
    pub fn reading(&mut self) -> Option<&Reading> {
        if self.on_orbiter() {
            return self.orbiter_reading();
        }
        let tv = self.sim.view_time();
        let stale = self.reading.as_ref().is_none_or(|(t, _)| (tv - t).abs() >= 1.0);
        if stale {
            if let Some(r) = self.sim.reading_at_view() {
                self.reading = Some((tv, r));
            }
        }
        self.reading.as_ref().map(|(_, r)| r)
    }

    /// The quality of the radio link as the operator gets it now: the real `link` quality after the radio level of the
    /// preferences (see `radio`).
    pub fn radio_of(&self, prefs: &Prefs, link: f32) -> f32 {
        crate::radio::quality(prefs.radio, link, &self.sim.chaos, self.real_t)
    }

    /// Changes how random this game is while it runs (the settings do it when the game was started with
    /// `--allow-params-edit`; the seed stays). The weather, the hazards and the noise of the sensors follow from the next
    /// moment, the details of the terrain when it has been built again, which starts at once. A saved game keeps the new
    /// level.
    pub fn set_random_level(&mut self, level: f32) {
        let chaos = Chaos::new(level, self.sim.chaos.seed);
        if chaos == self.sim.chaos {
            return;
        }
        self.sim.chaos = chaos;
        self.assets.bodies.set_chaos(chaos);
        self.cond = None;
        self.reading = None;
        self.refresh_terrain = true;
        self.forget_models();
        self.dirty = true;
    }

    pub fn sound_params(&mut self, prefs: &Prefs) -> SoundParams {
        let blackout = self.sim.blackout().is_some();
        // the ground under the wheels as the operator sees the rover, not as it is now
        let pose = self.sim.view_pose();
        let (x, y) = self.sim.ground().to_xy(pose.lon, pose.lat);
        let sand = if self.sim.ground().material(x, y) == MAT_SAND { 1.0 } else { 0.35 };
        let speed = if self.on_orbiter() { 0.0 } else { self.sim.view_pose().speed };
        let base = SoundParams { volume: prefs.volume, muted: prefs.muted, blackout, sand, speed_ms: speed, ..Default::default() };
        let seen = self.reading().map(|r| (r.env.wind_ms, r.env.pressure_pa, r.env.tau, r.link.quality));
        match seen {
            Some((wind_ms, pressure_pa, dust_tau, link)) => SoundParams { wind_ms, pressure_pa, dust_tau, link_quality: self.radio_of(prefs, link), ..base },
            None => base,
        }
    }

    // ---------------------------------------------------------------------------------------------
    // the camera

    fn refresh_conditions(&mut self, tv: f64, pose: &Pose, x: f64, y: f64) {
        let gen_id = self.terrain.gen.as_ref() as *const _ as usize;
        let fresh = self.cond.as_ref().is_some_and(|c| c.gen_id == gen_id && (tv - c.t).abs() < 5.0 && (c.x - x).hypot(c.y - y) < 300.0);
        if fresh {
            return;
        }
        let ground = self.terrain.sample(x, y);
        let surf = world::surface_of(ground.albedo, ground.ti);
        let site = Site { lon: pose.lon, lat: pose.lat, alt_m: ground.h as f64 };
        let grid = self.terrain.gen.world.convergence(x, y);
        if let Some(cond) = world::conditions(&self.assets.astro, &self.sim.chaos, site, grid, tv, &surf) {
            let lut = ThermalLut::new(
                pose.lat,
                declination(cond.sky.ls_deg),
                cond.sky.sun_au,
                cond.env.tau as f64,
                cond.env.pressure_pa as f64,
                (cond.sky.ltst_h - 12.0) * TAU / 24.0,
                cond.env.air_temp_c + 273.15,
                // ground under frost is held at the frost point: the sensor value says nothing about the bare ground
                if cond.env.ice_cover > 0.05 { None } else { Some((surf.albedo, surf.ti, cond.env.ground_temp_c + 273.15)) },
            );
            self.cond = Some(CondCache { t: tv, x, y, gen_id, cond, lut, sky_t: tv });
        }
    }

    /// Moves the bodies of the cached sky to the view time `tv` when they were placed more than `max_age` seconds from it. The
    /// sky is made for a place and a moment and kept for five seconds, which a camera magnifying the sky a thousand times
    /// cannot do with: the planets move 0.004 degrees in a second.
    fn retime_sky(&mut self, tv: f64, max_age: f64) {
        let Some(cc) = self.cond.as_mut() else { return };
        if (tv - cc.sky_t).abs() > max_age && cc.cond.retime(&self.assets.astro, tv) {
            cc.sky_t = tv;
        }
    }

    /// The age of the sky that a picture of this field of view (degrees) may be drawn from, seconds: the bodies move less than
    /// a pixel of the picture in it, and never more than the sky is kept anyway.
    fn sky_age_for(fov: f64) -> f64 {
        (fov * 0.2).clamp(1e-4, 5.0)
    }

    /// The picture size to render at under the quality preference.
    pub fn resolution(&self, prefs: &Prefs) -> (usize, usize) {
        let (w, h) = match prefs.quality {
            0 => RESOLUTIONS[self.auto_res.min(Self::auto_top(prefs))],
            q => RESOLUTIONS[(q as usize - 1).min(RESOLUTIONS.len() - 1)],
        };
        prefs.camera_pixels.map_or((w, h), |(cols, rows)| (w.min(cols), h.min(rows)))
    }

    pub fn auto_top(prefs: &Prefs) -> usize {
        let cols = prefs.camera_pixels.map_or_else(|| (crate::gfx::W as f32 * prefs.view_scale).round() as usize, |p| p.0);
        RESOLUTIONS.iter().position(|r| r.0 >= cols).unwrap_or(RESOLUTIONS.len() - 1)
    }

    /// How high the cameras of the rover are above the ground in the pictures the operator sees now (m): on the mast.
    pub fn eye_m(&self) -> f64 {
        EYE_M + self.sim.view_mast()
    }

    /// How far down the rover's camera turns as the pictures show the mast: 45 degrees below the horizon on the rover and a
    /// mast lower than `CameraView::MAST_NADIR_M`, straight down above it; a camera below the limit (the mast came down)
    /// tilts up to it. An orbiter's camera always turns all the way.
    pub fn fit_el_min(&mut self) {
        if self.on_orbiter() {
            return;
        }
        self.cam.el_min = if self.sim.view_mast() >= CameraView::MAST_NADIR_M { -90.0 } else { CameraView::EL_MIN };
        self.cam.el = self.cam.el.max(self.cam.el_min);
    }

    /// Whether a new camera picture should be drawn now.
    pub fn render_due(&self) -> bool {
        let age = self.real_t - self.picture_at;
        self.picture.is_none() || age >= 0.12 || (self.dirty && age >= 0.04)
    }

    fn prepare_rover(&mut self, prefs: &Prefs, epoch: Option<u64>, cancel: Arc<crate::detail::Cancel>) -> Option<camera::Draw> {
        let pose = self.sim.view_pose();
        let tv = self.sim.view_time();
        let (x, y) = self.terrain.gen.world.to_xy(pose.lon, pose.lat);
        self.refresh_conditions(tv, &pose, x, y);
        self.retime_sky(tv, Self::sky_age_for(self.cam.fov));
        let interactive = self.interactive();
        let cc = self.cond.as_ref()?;
        let (w, h) = self.resolution(prefs);
        let world = self.terrain.gen.world;
        let cat = self.sim.catalog.clone();
        let placed = cat.near(tv, pose.lon, pose.lat, CAMERA_RANGE_M);
        // the wind carries the clouds along, so their pattern moves smoothly even when the wind changes
        if self.cloud_t.is_finite() {
            let (dx, dy) = cc.cond.model.cloud_drift((tv - self.cloud_t).clamp(0.0, 6.0 * 3600.0));
            self.cloud_shift = (self.cloud_shift.0 + dx, self.cloud_shift.1 + dy);
        }
        self.cloud_t = tv;
        let crafts = crafts_in_sky(&self.assets.astro, &cc.cond, tv, &pose, self.eye_m());
        let model = if prefs.no_air() { cc.cond.model.without_air() } else { cc.cond.model.clone() };
        let bodies = model.bodies(&crafts);
        let cam = Camera { x, y, z: self.terrain.height(x, y) as f64 + self.eye_m(), yaw: self.cam.az * DEG, pitch: self.cam.el * DEG, fov: self.cam.fov * DEG };
        self.frame = self.frame.wrapping_add(1);
        let set = Settings { w, h, mode: self.cam.mode, gain: auto_gain(&model, self.cam.mode), frame: self.frame, speckle: crate::radio::noise(prefs.radio), max_range: CAMERA_RANGE_M, two_exposures: self.cam.two_exposures };
        let camera = crate::sky::Projector::new(cam.yaw, cam.pitch, cam.fov, w, h);
        let rover = Some((V3::new(x, y, cam.z), self.rover_range(&camera)));
        let target = self.camera_target();
        let mut detail = self.views.camera(motion::View { now: self.real_t, observed: self.view_time(), time: prefs.detail_use_time_s, camera, sky: &model, target, aim: None, speed: motion::rover_speed(&camera, &pose), rover });
        detail.sky_epoch = epoch;
        detail.turning &= interactive;
        self.views.detail.turning = detail.turning;
        let terrain = self.terrain.snapshot();
        let (env, thermal, cloud_shift) = (cc.cond.env, cc.lut, self.cloud_shift);
        let assets = self.assets.clone();
        let shot = SkyShot { az: self.cam.az, el: self.cam.el, fov: self.cam.fov, roll: self.cam.roll, bodies, eye: Eye::Rover { lon: pose.lon, lat: pose.lat, z: cam.z } };
        Some(Box::new(move || {
            let sky = assets.sky.as_ref();
            let insts: Vec<ObjInst> = placed
                .iter()
                .map(|p| {
                    let (ox, oy) = world.to_xy(p.lon, p.lat);
                    ObjInst { parts: &cat.items[p.idx].parts, x: ox, y: oy, z: terrain.height(ox, oy) as f64, heading: p.heading * DEG, dust: ((p.age_s / (SOL_S * 500.0)).min(1.0) * 0.8) as f32, warm: p.active }
                })
                .collect();
            let scene = Scene { terrain: &terrain, sky: &model, stars: sky.map(|s| &s.catalog), milky: sky.and_then(|s| s.milkyway.as_ref()), objects: &insts, env: &env, thermal: &thermal, cloud_shift, crafts, bodies: Some(&assets.bodies) };
            let (img, mut centre) = render_live(&scene, &cam, &set, detail, &cancel)?;
            if let Some((idx, _)) = &mut centre.object { *idx = placed[*idx].idx; }
            let tiles = Self::rover_tiles(&img, &shot, world, detail.ground);
            Some(camera::Frame::new(img, centre, shot, model, move |g| g.want_rover_tiles(tiles)))
        }))
    }

    /// Chooses the picture size from the frame time: smaller when slow, larger when there is room.
    fn adapt_resolution(&mut self, prefs: &Prefs) {
        if prefs.quality != 0 {
            return;
        }
        self.auto_res = self.auto_res.min(Self::auto_top(prefs));
        if self.render_ms > 120.0 {
            self.slow_frames += 1;
            self.fast_frames = 0;
        } else if self.render_ms < 45.0 {
            self.fast_frames += 1;
            self.slow_frames = 0;
        } else {
            self.slow_frames = 0;
            self.fast_frames = 0;
        }
        if self.slow_frames >= 5 && self.auto_res > 0 {
            self.auto_res -= 1;
            self.slow_frames = 0;
            self.render_ms *= 0.45;
        } else if self.fast_frames >= 40 && self.auto_res < Self::auto_top(prefs) {
            self.auto_res += 1;
            self.fast_frames = 0;
            self.render_ms *= 2.2;
        }
    }

    pub fn conditions_at_camera(&self) -> Option<&Conditions> {
        self.cond.as_ref().map(|c| &c.cond)
    }

    /// What is in view now: the other vehicles first (the relay orbiters seen from the rover, the other orbiter and the
    /// rover seen from an orbiter), then the Sun, lit moons, planets and the smaller bodies, as seen from the rover (above its
    /// horizon) or from the orbiter on show (not behind Mars); then the named stars and the galaxies, nebulae and clusters.
    pub fn sky_bodies(&self) -> Vec<SkyBody> {
        if self.on_orbiter() {
            return self.orbit.sky.as_ref().filter(|s| s.node == self.vehicle).map_or_else(Vec::new, |s| s.bodies.clone());
        }
        let Some(cc) = self.cond.as_ref() else { return Vec::new() };
        let crafts = crafts_in_sky(&self.assets.astro, &cc.cond, self.sim.view_time(), &self.sim.view_pose(), self.eye_m());
        let mut v = cc.cond.model.bodies(&crafts);
        if let Some(sky) = self.assets.sky.as_ref() {
            v.extend(cc.cond.model.named_bodies(&sky.catalog));
        }
        v
    }

    /// Moves the sky of the vehicle on show to its view time when it was placed more than `max_age` seconds from it.
    fn retime_view(&mut self, max_age: f64) {
        if self.on_orbiter() {
            self.refresh_orbit(self.view_time(), max_age);
        } else {
            self.retime_sky(self.sim.view_time(), max_age);
        }
    }

    /// Where a moon of Mars is while it is dark in the shadow of Mars, in the sky of the vehicle on show.
    fn dark_moon(&self, name: &str) -> Option<V3> {
        if self.on_orbiter() {
            let s = self.orbit.sky.as_ref().filter(|s| s.node == self.vehicle)?;
            let eye = Eye::Orbit { pos: s.fix.pos, enu: s.enu };
            return eye.dark_moons(&s.model).find(|g| g.name == name).map(|g| g.dir);
        }
        self.cond.as_ref().and_then(|c| c.cond.model.moon_in_shadow(name))
    }

    /// Turns the camera to the next (`step` 1) or previous (-1) body in the sky. Returns what it points at: the name, the
    /// elevation (degrees), the magnitude and the distance (km, when it is known: a vehicle, the Sun, a planet or a moon);
    /// `None` when the sky is not known yet.
    pub fn point_at_body(&mut self, step: i32) -> Option<(&'static str, f64, f32, Option<f64>)> {
        if self.orbiter_unheard() { return None; }
        // the camera is aimed where the body is now, not where it was when the sky was made
        self.retime_view(0.0);
        let bodies = self.sky_bodies();
        if bodies.is_empty() {
            return None;
        }
        let n = bodies.len() as i32;
        let at = bodies.iter().position(|b| b.name == self.cam.body).map_or(if step > 0 { -1 } else { 0 }, |i| i as i32);
        let b = &bodies[(at + step).rem_euclid(n) as usize];
        let (name, dir, mag) = (b.name, b.dir, b.mag);
        let range = b.range_km.or_else(|| self.sky_model().and_then(|m| m.globes.iter().find(|g| g.name == name)).map(|g| g.dist_km));
        self.take_target(Target::Body(name));
        self.mark_selection(Target::Body(name));
        self.aim_at(dir);
        self.dirty = true;
        Some((name, az_el(dir).1 / DEG, mag, range))
    }

    // ---------------------------------------------------------------------------------------------
    // commands

    pub fn add_waypoint(&mut self, lon: f64, lat: f64) -> Result<(), String> {
        let low = self.sim.gear_commanded();
        if self.plan.len() >= MAX_WAYPOINTS && !low {
            return Err(format!("a command holds at most {} waypoints: send or clear the plan first", MAX_WAYPOINTS));
        }
        let (lon, lat) = (wrap180(lon), lat.clamp(-90.0, 90.0));
        let rover = self.sim.view_pose();
        if low {
            // the reductor drives one waypoint at a time, from the rover: a new one takes the place of the one planned
            if dist_bearing(rover.lon, rover.lat, lon, lat).0 > LOW_RANGE_MAX_LEG_M {
                return Err(format!("reductor mode: a waypoint is at most {:.0} km from the rover", LOW_RANGE_MAX_LEG_M / 1000.0));
            }
            self.plan.clear();
            self.plan.push((lon, lat));
            return Ok(());
        }
        let from = self.plan.last().copied().unwrap_or((rover.lon, rover.lat));
        if dist_bearing(from.0, from.1, lon, lat).0 > crate::sim::MAX_LEG_M {
            return Err(format!("too far: a waypoint is at most {:.0} km from the one before it (or from the rover)", crate::sim::MAX_LEG_M / 1000.0));
        }
        self.plan.push((lon, lat));
        Ok(())
    }

    /// A waypoint straight ahead along the camera bearing from the rover as the operator sees it.
    pub fn add_waypoint_ahead(&mut self) -> Result<(), String> {
        let p = self.sim.view_pose();
        let from = if self.sim.gear_commanded() { (p.lon, p.lat) } else { self.plan.last().copied().unwrap_or((p.lon, p.lat)) };
        let (lon, lat) = destination(from.0, from.1, self.cam.az + self.grid_deg(from.0, from.1), AHEAD_M[self.cam.ahead]);
        self.add_waypoint(lon, lat)
    }

    /// The true azimuth, degrees, of the north of the grid the camera and the rover heading are in, at a place: near a
    /// pole the meridians converge, and a bearing of the grid is not one measured from the north of the place.
    pub fn grid_deg(&self, lon: f64, lat: f64) -> f64 {
        let world = &self.terrain.gen.world;
        let (x, y) = world.to_xy(lon, lat);
        world.convergence(x, y) / DEG
    }

    pub fn send_plan(&mut self) -> Result<u32, String> {
        if self.plan.is_empty() {
            return Err("no waypoints in the plan: click the map or press W in the camera view".to_string());
        }
        let id = self.sim.send_drive(self.plan.clone(), self.speed_kmh / 3.6)?;
        self.plan.clear();
        Ok(id)
    }

    pub fn send_stop(&mut self) -> Result<u32, String> {
        self.sim.send_stop()
    }

    /// Engages the reductor (the low range) or leaves it. When it is engaged with exactly one waypoint in the plan, that
    /// drive is sent behind it, so that one key does both.
    pub fn toggle_reductor(&mut self) -> Result<String, String> {
        let low = !self.sim.gear_commanded();
        let id = self.sim.send_gear(low)?;
        if !low {
            return Ok(format!("reductor off #{}: normal driving once it has arrived", id));
        }
        if self.plan.len() != 1 {
            return Ok(format!("reductor on #{}: now plan one waypoint up to 1 km away and send it", id));
        }
        match self.send_plan() {
            Ok(drive) => Ok(format!("reductor on #{} and the drive #{} sent", id, drive)),
            Err(e) => Ok(format!("reductor on #{}, but the drive was not sent: {}", id, e)),
        }
    }

    /// The panic button: the rover stops, finds a way out within a kilometre and drives it.
    pub fn send_recover(&mut self) -> Result<u32, String> {
        self.sim.send_recover()
    }

    /// The panic key: sends the recovery and says so (not while an orbiter is on show: it is sent from the rover, like every command).
    pub fn press_recover(&mut self) {
        if self.on_orbiter() {
            let text = self.viewer_only_text();
            self.say(&text);
            return;
        }
        let text = match self.send_recover() {
            Ok(id) => format!("RECOVER #{} sent: the rover plans its way out when it arrives, in {}", id, crate::units::fmt_duration(self.sim.uplink_s())),
            Err(e) => e,
        };
        self.say(&text);
    }

    /// Changes the climb ability of the rover while the game runs (the settings do it when the game was started with
    /// `--allow-params-edit`). The rover feels it at once, and a saved game keeps the new value.
    pub fn set_max_slope(&mut self, deg: f64) {
        self.sim.set_max_slope(deg);
    }

    pub fn send_speed(&mut self) -> Result<u32, String> {
        self.sim.send_speed(self.speed_kmh / 3.6)
    }

    pub fn send_mast(&mut self) -> Result<u32, String> {
        self.sim.send_mast(self.mast_m)
    }

    /// One step of the height for the next mast command up (`dir` +1) or down (-1): a metre, ten at the coarse step (Shift),
    /// a tenth at the finest (Ctrl).
    pub fn adjust_mast(&mut self, pace: Pace, dir: f64) {
        self.set_mast(self.mast_m + dir * pace.pick(0.1, 1.0, 10.0));
    }

    /// Sets the height the next mast command sends the cameras to, metres, to a hundredth and within the mast.
    pub fn set_mast(&mut self, m: f64) {
        if m.is_finite() {
            self.mast_m = ((m * 100.0).round() / 100.0).clamp(0.0, crate::sim::MAST_MAX_M);
        }
    }

    pub fn cancel_selected(&mut self) -> Result<u32, String> {
        let n = self.sim.cmds.len();
        let Some(c) = n.checked_sub(1 + self.cmd_sel).and_then(|i| self.sim.cmds.get(i)) else { return Err("select a command first".to_string()) };
        let id = c.id;
        self.sim.send_cancel(id)
    }

    /// One step of the speed limit up (`dir` +1) or down (-1): a tenth of a km/h, a whole one at the coarse step (Shift,
    /// what a plain key did before), a hundredth at the finest (Ctrl).
    pub fn adjust_speed(&mut self, pace: Pace, dir: f64) {
        self.set_speed(self.speed_kmh + dir * pace.pick(0.01, 0.1, 1.0));
    }

    /// Sets the speed limit of the next drives, km/h, to a hundredth and within what the rover can do.
    pub fn set_speed(&mut self, kmh: f64) {
        if kmh.is_finite() {
            self.speed_kmh = ((kmh * 100.0).round() / 100.0).clamp(MIN_SPEED_KMH, MAX_SPEED_KMH);
        }
    }
}

/// The relay orbiters in the sky of the rover's cameras (`eye_m` over the ground at `pose`) at a time, those above the
/// horizon, lit by the Sun or not: where they are (in the grid of the camera) and how far.
fn crafts_in_sky(astro: &Astro, cond: &Conditions, unix: f64, pose: &Pose, eye_m: f64) -> Vec<Craft> {
    let sights = crate::comms::relay_sights(astro, crate::clock::et_from_unix(unix), pose.lon, pose.lat, pose.alt as f64 + eye_m);
    sights.into_iter().filter(|s| s.dir.z > 0.0).map(|s| Craft { name: s.name, dir: crate::astro::to_grid(s.dir, cond.grid), range_km: s.range_km }).collect()
}

/// Generator, ground and terrain with the map windows centred on a place, in the frame anchored at `anchor` (the heavy
/// part of following the rover).
pub fn build_world(assets: &Assets, tiles: Arc<TileSet>, chaos: Chaos, anchor: (f64, f64), lon: f64, lat: f64) -> Result<(Arc<dyn Ground>, Terrain), String> {
    let gen = session::build_generator(&assets.geo, tiles, chaos, anchor, lon, lat)?;
    let (x, y) = gen.world.to_xy(lon, lat);
    let terrain = Terrain::build(gen.clone(), x, y, &|_| {});
    let ground: Arc<dyn Ground> = Arc::new(PlanetGround::new(gen));
    Ok((ground, terrain))
}

#[cfg(test)]
mod ctx_flow;
mod camera;
mod motion;
mod programme;
mod target;
mod vehicles;
pub use target::{Eye, Target, PICK_PX};
pub use vehicles::{OrbiterOnMap, LIVE_GAP_S};

#[cfg(test)]
mod orbit_flow;

#[cfg(test)]
mod map_flow;

#[cfg(test)]
mod sky_flow;

#[cfg(test)]
mod target_flow;

#[cfg(test)]
mod tests {
    use super::*;

    /// The automatic camera resolution grows up to the pixels that the picture has in the window: 800x420 in the 800x600
    /// one, 1024x538 in 1024x768, 1600x840 in 1600x1200 and 2048x1075 in 2048x1536 (and no more on a larger screen).
    #[test]
    fn the_automatic_resolution_grows_up_to_the_pixels_of_the_picture_in_the_window() {
        let top = |s: f32| RESOLUTIONS[Game::auto_top(&Prefs { view_scale: s, ..Prefs::default() })];
        assert_eq!([top(1.0), top(1.28), top(2.0), top(2.56), top(5.12), top(0.5)], [(800, 420), (1024, 538), (1600, 840), (2048, 1075), (2048, 1075), (480, 252)]);
    }

    #[test]
    fn pages_map_to_function_keys() {
        for (i, p) in Page::ALL.iter().enumerate() {
            assert_eq!(p.number() as usize, i + 1);
            assert_eq!(Page::from_f(p.number()), Some(*p));
        }
        assert_eq!(Page::from_f(0), None);
        assert_eq!(Page::from_f(9), None);
    }

    /// A drag moves what an orbiter's picture shows by as many pixels as the mouse moved, the same way wherever the camera
    /// points: straight down, a hair from the nadir (where turning about the vertical only spun the picture round its middle),
    /// across the nadir, at the horizon, straight up, and with the picture already turned.
    #[test]
    fn an_orbiters_camera_turns_about_its_own_picture_so_a_drag_moves_the_picture_alike_wherever_it_looks() {
        use crate::sky::Projector;
        let (w, h) = (800usize, 440usize);
        let proj = |c: &CameraView| Projector::new(c.az * DEG, c.el * DEG, c.fov * DEG, w, h).rolled(c.roll * DEG);
        for (az, el, roll) in [(0.0, -90.0, 0.0), (30.0, -89.5, 0.0), (0.0, -85.0, 0.0), (200.0, -60.0, 0.0), (10.0, 0.0, 0.0), (45.0, -89.9, 37.0), (0.0, 90.0, 0.0)] {
            for (dx, dy) in [(40.0, 0.0), (-60.0, 0.0), (0.0, 40.0), (0.0, -200.0), (-25.0, 30.0)] {
                let mut c = CameraView { az, el, roll, fov: 40.0, ..CameraView::orbiter() };
                let per_px = c.fov / w as f64;
                let (x0, y0) = (300.5, 150.5);
                let d = proj(&c).dir(x0, y0);
                c.steer(-dx * per_px, dy * per_px);
                let (x, y) = proj(&c).project(d).expect("the point is still in front of the camera");
                let tol = 0.1 * f64::hypot(dx, dy) + 1.0;
                assert!((x - (x0 + dx)).abs() < tol && (y - (y0 + dy)).abs() < tol, "from az {} el {} roll {}, a drag of ({}, {}) moved the point to ({:.1}, {:.1})", az, el, roll, dx, dy, x - x0, y - y0);
                assert!((-90.0..=90.0).contains(&c.el) && (0.0..360.0).contains(&c.az), "{:?}", c);
            }
        }
        // there and back again: the camera looks straight down, north at the top of the picture, as before
        let mut c = CameraView::orbiter();
        c.look(10.0, 0.0);
        assert!((c.el + 80.0).abs() < 1e-9 && (c.az - 90.0).abs() < 1e-9, "the right of a picture of the nadir with the north up is the east: {:?}", c);
        c.look(-10.0, 0.0);
        assert!((c.el + 90.0).abs() < 1e-4 && c.az.min(360.0 - c.az) < 1e-4 && c.roll.abs() < 1e-4, "{:?}", c);
        // the rover's camera stays a first-person camera: it turns about the vertical, its picture is never turned, and it
        // does not look further down than its mast lets it
        let mut r = CameraView::new(10.0);
        assert!(!r.free() && CameraView::orbiter().free());
        r.steer(5.0, -200.0);
        assert_eq!((r.az, r.el, r.roll), (15.0, CameraView::EL_MIN, 0.0));
    }

    #[test]
    fn one_pixel_at_full_zoom_moves_an_orbiters_picture_even_at_the_nadir_and_zenith() {
        let step = CameraView::FOV_MIN / 2048.0;
        for el in [-90.0, -89.99999, 89.99999, 90.0] {
            for (az, roll) in [(0.0, 0.0), (155.0, -37.0), (270.0, 90.0)] {
                for (dx, dy) in [(1.0, 0.0), (0.0, -1.0), (-1.0, 1.0)] {
                    let mut c = CameraView { az, el, roll, fov: CameraView::FOV_MIN, ..CameraView::orbiter() };
                    let (f, r, u) = c.frame();
                    c.steer(dx * step, dy * step);
                    let d = (c.frame().0 - f) * (1.0 / (step * DEG));
                    assert!((d.dot(r) - dx).abs() < 1e-5 && (d.dot(u) - dy).abs() < 1e-5, "from {az} {el} {roll}, expected {dx} {dy}, got {} {}", d.dot(r), d.dot(u));
                    c.steer(-dx * step, -dy * step);
                    let (back, _, top) = c.frame();
                    assert!((back - f).norm() < 1e-5 * step * DEG && (top - u).norm() < 1e-10);
                }
            }
        }
    }

    #[test]
    fn the_camera_turns_and_zooms_within_limits() {
        let mut c = CameraView::new(350.0);
        c.turn(20.0, 0.0);
        assert!((c.az - 10.0).abs() < 1e-9);
        c.turn(0.0, 500.0);
        assert_eq!(c.el, 90.0, "the camera can look straight up");
        c.turn(0.0, -500.0);
        assert_eq!(c.el, -45.0);
        for _ in 0..50 {
            c.zoom(0.5);
        }
        assert_eq!(c.fov, CameraView::FOV_MIN);
        for _ in 0..50 {
            c.zoom(2.0);
        }
        assert_eq!(c.fov, CameraView::FOV_MAX);

        // one press of + or - zooms by 15 %: the whole range, one degree to the whole sky, takes about 30 presses
        let mut c = CameraView::new(0.0);
        let mut presses = 0;
        while c.fov > 1.0 {
            c.zoom(0.85);
            presses += 1;
            assert!(presses <= 30, "the default view is still {} degrees wide after 30 presses", c.fov);
        }
        let mut presses = 0;
        while c.fov < 180.0 {
            c.zoom(1.0 / 0.85);
            presses += 1;
            assert!(presses <= 36, "one degree is still {} degrees wide after 36 presses", c.fov);
        }
    }

    /// A game at Gale on the real data at a moment, or `None` when the data or Gale's CTX tile is not on this computer.
    /// Waits (a few minutes at most) for the global map, which is loaded in the background; false when it cannot be had.
    pub(super) fn overview_ready(g: &Game) -> bool {
        g.assets.start_overview();
        let t0 = std::time::Instant::now();
        while g.assets.overview().is_none() && t0.elapsed().as_secs() < 300 {
            if g.assets.overview_status().is_some_and(|s| s.contains("unavailable")) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        if g.assets.overview().is_none() {
            eprintln!("SKIP: the global map is not on this computer ({:?})", g.assets.overview_status());
            return false;
        }
        true
    }

    pub(super) fn gale_game(unix: f64) -> Option<Game> {
        gale_at_height(unix, 0.0)
    }

    pub(super) fn gale_at_height(unix: f64, mast_m: f64) -> Option<Game> {
        let data = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("data");
        let assets = Arc::new(session::test_assets(&data)?);
        let (lon, lat) = (137.4417, -4.5895);
        if !assets.geo.ctx.is_ready(crate::ctx::TileId::containing(lon, lat).unwrap()) {
            eprintln!("SKIP: the Gale CTX tile is not on this computer");
            return None;
        }
        assets.geo.ctx.set_offline(true);
        let spec = crate::sim::StartSpec { lon, lat, unix, heading_deg: 0.0, max_slope_deg: crate::rover::SLOPE_DEFAULT_DEG, mast_m };
        let loaded = session::load_blocking(assets.clone(), session::Request::New { spec, chaos: Chaos::deterministic() }).unwrap_or_else(|e| panic!("the game at Gale does not load: {}", e));
        Some(Game::new(assets, loaded))
    }

    #[test]
    fn camera_modes_use_the_visible_pixels_and_keep_their_setting_across_fullscreen() {
        use crate::gl::Gl;
        use crate::gfx::{W, H};

        let Some(mut g) = gale_game(crate::clock::unix_from_ymdhms(2021, 3, 10, 6, 0, 0.0)) else { return };
        let mut app = crate::app::App::with_assets(g.assets.clone(), std::env::temp_dir().join(format!("marsrover_view_test_{}", std::process::id())));
        for quality in [0, 1, 4, RESOLUTIONS.len() as u8] {
            app.prefs.quality = quality;
            g.auto_res = RESOLUTIONS.len() - 1;
            let ceiling = RESOLUTIONS[if quality == 0 { g.auto_res } else { quality as usize - 1 }];
            for (w, h) in [(400, 300), (512, 384), (640, 480), (800, 600), (1024, 768), (1600, 1200), (2048, 1536), (2880, 1800), (1920, 1080), (1367, 841), (400, 300)] {
                app.prefs.fullscreen = w == 2880 || w == 1920;
                app.set_view_scale(Gl::view_scale(W, H, w, h, 4096));
                let (_, _, vw, vh) = Gl::letterbox(W, H, w, h).unwrap();
                let c = &app.canvas;
                assert_eq!((c.pw, c.ph), (vw as usize, vh as usize));
                assert!(c.pw <= 2048 && c.ph <= 1536);
                let actual = g.resolution(&app.prefs);
                g.track_direction(&app.prefs);
                assert_eq!(g.auto_width, actual.0);
                assert_eq!(actual, (ceiling.0.min(c.pw), ceiling.1.min((c.sy(462) - c.sy(42)) as usize)));
                assert_eq!(app.prefs.quality, quality);
            }
        }
    }

    #[test]
    fn a_new_random_level_keeps_the_seed_and_the_terrain_is_built_again_with_it() {
        let Some(mut g) = gale_game(crate::clock::unix_from_ymdhms(2021, 3, 10, 6, 0, 0.0)) else { return };
        let seed = g.sim.chaos.seed;
        assert_eq!(g.sim.chaos.level(), 0.0, "the helper starts a deterministic game");
        g.dirty = false;
        g.set_random_level(0.0);
        assert!(!g.refresh_terrain && !g.dirty, "the same level changes nothing");
        g.set_random_level(1.5);
        assert_eq!((g.sim.chaos.level(), g.sim.chaos.seed), (1.5, seed), "the level is new and the seed is the game's");
        assert!(g.assets.bodies.chaos() == g.sim.chaos, "the bodies are given their made-up detail at the new level");
        let saved = g.sim.state();
        assert_eq!((saved.level, saved.seed), (1.5, seed), "a saved game keeps the new level");
        assert!(g.refresh_terrain && g.dirty);
        assert_eq!(g.terrain.gen.chaos.level(), 0.0, "the ground on show is the old one until the new one is built");
        let wait_until_built = |g: &mut Game| {
            let t0 = std::time::Instant::now();
            while (g.terrain.gen.chaos != g.sim.chaos || g.rebuilding()) && t0.elapsed().as_secs() < 180 {
                g.update(0.05);
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            assert!(g.terrain.gen.chaos == g.sim.chaos && !g.rebuilding(), "the ground was built again for the level of the game");
        };
        wait_until_built(&mut g);
        assert_eq!(g.terrain.gen.chaos.level(), 1.5);

        // a terrain that finishes after the level changed again belongs to the old level: it is dropped, and built once more
        let (anchor, pose) = ((g.terrain.gen.world.lon0, g.terrain.gen.world.lat0), g.sim.view_pose());
        let stale = build_world(&g.assets, g.tiles.view(), g.sim.chaos, anchor, pose.lon, pose.lat).expect("a world for the stale job");
        let gen = g.sim.ground_gen();
        let on_show = Arc::as_ptr(&g.terrain.gen);
        g.inject_finished_rebase(stale, gen);
        g.set_random_level(0.5);
        g.update(0.05);
        assert!(!g.rebuilding(), "the finished job is gone");
        assert_eq!(Arc::as_ptr(&g.terrain.gen), on_show, "the terrain of the old level was not installed");
        assert!(g.refresh_terrain, "it is asked for again");
        wait_until_built(&mut g);
        assert_eq!(g.terrain.gen.chaos.level(), 0.5);
    }

    #[test]
    fn the_camera_goes_to_each_body_of_the_sky_in_turn_and_looks_straight_up() {
        // local morning at Gale: the Sun is up
        let Some(mut g) = gale_game(crate::clock::unix_from_ymdhms(2021, 3, 10, 6, 0, 0.0)) else { return };
        let prefs = Prefs::default();
        assert!(g.render_camera(&prefs));
        let bodies = g.sky_bodies();
        let names: Vec<&str> = bodies.iter().map(|b| b.name).collect();
        // the relay orbiters above the horizon come first, then the Sun
        let crafts = bodies.iter().take_while(|b| b.range_km.is_some()).count();
        assert!(crafts <= 2 && bodies[..crafts].iter().all(|b| [crate::sky::RELAY_NAME, crate::sky::RELAY2_NAME].contains(&b.name)), "{:?}", names);
        assert_eq!(names.get(crafts), Some(&"Sun"), "{:?}", names);
        let sun = g.conditions_at_camera().unwrap().sky.sun_el.to_degrees();
        assert!(sun > 5.0, "the Sun is up: {}", sun);

        let mut first = None;
        for _ in 0..=crafts {
            first = g.point_at_body(1);
        }
        let (name, el, mag, range) = first.expect("the sky is known");
        assert_eq!(name, "Sun");
        assert!((el - sun).abs() < 0.3 && (g.cam.el - sun).abs() < 0.3, "{} {} {}", el, g.cam.el, sun);
        assert!(mag < -20.0, "{}", mag);
        assert!(range.is_some_and(|d| (2.0e8..2.5e8).contains(&d)), "the Sun is 1.38 to 1.67 AU from Mars: {:?}", range);
        let n = names.len();
        for _ in 0..n {
            g.point_at_body(1);
        }
        assert_eq!(g.cam.body, "Sun", "after {} presses the list is round again", n);
        for _ in 0..crafts {
            g.point_at_body(-1);
        }
        let (last, ..) = g.point_at_body(-1).unwrap();
        assert_eq!(last, *names.last().unwrap(), "Shift+K goes backwards from the first body to the last");
        assert!(g.point_at_body(1).is_some_and(|(first, ..)| first == names[0]));

        g.cam.turn(0.0, 500.0);
        assert_eq!(g.cam.el, 90.0);
        assert!(g.render_camera(&prefs));
        let img = g.picture.as_ref().unwrap();
        assert!(img.depth.iter().all(|d| d.is_infinite()), "nothing but sky overhead");
    }

    #[test]
    fn the_sky_labels_belong_to_the_picture_they_are_drawn_on() {
        let Some(mut g) = gale_game(crate::clock::unix_from_ymdhms(2021, 3, 10, 6, 0, 0.0)) else { return };
        let prefs = Prefs::default();
        assert!(g.render_camera(&prefs));
        let shot = g.sky_shot.clone().expect("a picture has its sky");
        assert_eq!((shot.az, shot.el, shot.fov), (g.cam.az, g.cam.el, g.cam.fov));
        assert_eq!(shot.bodies.iter().find(|b| b.range_km.is_none()).map(|b| b.name), Some("Sun"));
        // the controls move on (a paused game does not draw): the picture and its sky stay together
        g.point_at_body(1);
        g.cam.turn(30.0, 10.0);
        let kept = g.sky_shot.as_ref().unwrap();
        assert_eq!((kept.az, kept.el, kept.fov), (shot.az, shot.el, shot.fov));
        assert_ne!((kept.az, kept.el), (g.cam.az, g.cam.el));
        // the next picture brings the sky along
        assert!(g.render_camera(&prefs));
        let now = g.sky_shot.as_ref().unwrap();
        assert_eq!((now.az, now.el, now.fov), (g.cam.az, g.cam.el, g.cam.fov));
    }

    /// All cameras of the rover ride the mast: once the pictures show it up (a light time after it moved), they look from
    /// its top. Looking 30 degrees down, the ground in the middle is 4 m away from the rover and 304 m from 150 m up.
    #[test]
    fn the_cameras_look_from_the_top_of_the_mast_as_the_pictures_show_it() {
        let Some(mut g) = gale_game(crate::clock::unix_from_ymdhms(2021, 3, 10, 6, 0, 0.0)) else { return };
        let prefs = Prefs::default();
        (g.cam.el, g.cam.fov) = (-30.0, 10.0);
        let mid = |g: &mut Game| {
            assert!(g.render_camera(&prefs));
            let img = g.picture.as_ref().unwrap();
            img.depth[(img.h / 2) * img.w + img.w / 2] as f64
        };
        let low = mid(&mut g);
        assert_eq!(g.eye_m(), EYE_M);
        assert!((low - 4.0).abs() < 1.5, "{}", low);
        // the mast went up long enough ago for the pictures to show it, though not yet for the rover as it is now
        for p in g.sim.ring.iter_mut() {
            p.mast = 150.0;
        }
        assert_eq!((g.eye_m(), g.sim.truth_mast().0), (EYE_M + 150.0, 0.0));
        let high = mid(&mut g);
        assert!((high - 304.0).abs() < 40.0, "{}", high);
    }

    /// The rover's camera turns 45 degrees down on the rover and up a mast lower than 5 m (as the pictures show it); from 5 m
    /// up it turns straight down, still like the camera of a first-person game (no roll), and the ground right under the
    /// mast is as far as the mast is high. When the mast comes down again the camera tilts up to its limit.
    #[test]
    fn from_a_camera_mast_of_5_m_up_the_rover_camera_looks_straight_down() {
        let Some(mut g) = gale_game(crate::clock::unix_from_ymdhms(2021, 3, 10, 6, 0, 0.0)) else { return };
        let prefs = Prefs::default();
        let set_mast = |g: &mut Game, m: f32| {
            for p in g.sim.ring.iter_mut() {
                p.mast = m;
            }
            g.update(0.01);
        };
        for (mast, lowest) in [(0.0, CameraView::EL_MIN), (4.9, CameraView::EL_MIN), (5.0, -90.0), (150.0, -90.0)] {
            set_mast(&mut g, mast);
            g.cam.turn(0.0, -180.0);
            assert_eq!((g.cam.el_min, g.cam.el), (lowest, lowest), "a mast of {} m", mast);
        }
        g.cam.el = 0.0;
        assert!(crate::pages::camera_key(&mut g, crate::ui::Key::Char('u'), crate::ui::Mods::SHIFT), "Shift+U: the lowest");
        g.cam.steer(30.0, 0.0);
        assert_eq!((g.cam.el, g.cam.roll, g.cam.free()), (-90.0, 0.0, false), "straight down, turning about the vertical");
        g.cam.fov = 10.0;
        assert!(g.render_camera(&prefs));
        let img = g.picture.as_ref().unwrap();
        let below = img.depth[(img.h / 2) * img.w + img.w / 2] as f64;
        assert!((below - g.eye_m()).abs() < 5.0, "the ground under the mast is {} m away from {} m up", below, g.eye_m());
        set_mast(&mut g, 2.0);
        assert_eq!((g.cam.el_min, g.cam.el), (CameraView::EL_MIN, CameraView::EL_MIN), "the mast came down: the camera tilts up");
    }

    #[test]
    fn the_camera_draws_every_field_of_view_from_one_degree_to_the_whole_sky() {
        let Some(mut g) = gale_game(crate::clock::unix_from_ymdhms(2021, 3, 10, 6, 0, 0.0)) else { return };
        let fovs = [1.0, 6.0, 70.0, 110.0, 111.0, 150.0, 180.0];
        let prefs = Prefs { quality: 3, ..Prefs::default() };

        // the same direction is the middle of the picture at any field of view, so it sees the same ground
        g.cam.el = -3.0;
        let mut ahead = Vec::new();
        for fov in fovs {
            g.cam.fov = fov;
            assert!(g.render_camera(&prefs), "{} degrees", fov);
            let img = g.picture.as_ref().unwrap();
            assert_eq!((img.w, img.h), RESOLUTIONS[2]);
            ahead.push(img.depth[(img.h / 2) * img.w + img.w / 2]);
            eprintln!("fov {:5.1}: the ground in the middle is {:.1} m away, {:.0} ms", fov, ahead.last().unwrap(), g.render_ms);
        }
        assert!(ahead.iter().all(|d| d.is_finite() && (d / ahead[0] - 1.0).abs() < 0.25), "{:?}", ahead);

        // looking straight up through a fish-eye: the whole sky to the horizon, and a little ground in the corners
        g.cam.el = 90.0;
        g.cam.fov = 180.0;
        assert!(g.render_camera(&prefs));
        let img = g.picture.as_ref().unwrap();
        let at = |x: usize, y: usize| img.depth[y * img.w + x];
        assert!(at(img.w / 2, img.h / 2).is_infinite(), "the zenith is sky");
        for (x, y) in [(0, 0), (img.w - 1, 0), (0, img.h - 1), (img.w - 1, img.h - 1)] {
            assert!(at(x, y).is_finite(), "the corner ({}, {}) is below the horizon", x, y);
        }

        // the Sun in the middle of the picture, as a disc that fills a 1 degree view and a point in a fish-eye: a disc that
        // fills the picture is metered for itself (a mid grey with its limb darker), a small one saturates
        g.cam.el = 0.0;
        for _ in 0..3 {
            if g.cam.body != "Sun" {
                g.point_at_body(1);
            }
        }
        assert_eq!(g.cam.body, "Sun");
        for fov in fovs {
            g.cam.fov = fov;
            assert!(g.render_camera(&prefs));
            let img = g.picture.as_ref().unwrap();
            let i = ((img.h / 2) * img.w + img.w / 2) * 3;
            let middle = &img.rgb[i..i + 3];
            if fov <= 6.0 {
                assert!(middle.iter().all(|&v| (100..200).contains(&v)), "{} degrees: the middle of the picture is {:?}", fov, middle);
            } else if fov >= 70.0 {
                assert!(middle.iter().all(|&v| v > 240), "{} degrees: the middle of the picture is {:?}", fov, middle);
            } else {
                assert!(middle.iter().all(|&v| v > 100), "{} degrees: the middle of the picture is {:?}", fov, middle);
            }
        }
    }

    #[test]
    fn the_reductor_takes_one_waypoint_up_to_a_kilometre_from_the_rover_and_one_key_sends_it_with_the_gear() {
        let Some(mut g) = gale_game(crate::clock::unix_from_ymdhms(2021, 3, 10, 20, 42, 0.0)) else { return };
        let rover = g.sim.view_pose();
        let at = |bearing: f64, m: f64| destination(rover.lon, rover.lat, bearing, m);
        let kinds = |g: &Game| g.sim.cmds.iter().map(|c| c.kind.clone()).collect::<Vec<_>>();
        assert!(!g.sim.gear_commanded());
        // normal driving: up to ten waypoints, each reached from the one before it
        for k in 1..=3 {
            let (lon, lat) = at(90.0, 400.0 * k as f64);
            g.add_waypoint(lon, lat).unwrap();
        }
        assert_eq!(g.plan.len(), 3);

        // the reductor key with a plan of three: the gear is sent and the plan is left for the operator to cut down to one
        let said = g.toggle_reductor().unwrap();
        assert!(said.contains("reductor on") && said.contains("plan one waypoint"), "{}", said);
        assert_eq!((g.plan.len(), kinds(&g).len()), (3, 1));
        assert!(matches!(kinds(&g)[0], crate::sim::CmdKind::Gear { low: true }) && g.sim.gear_commanded());
        let e = g.send_plan().unwrap_err();
        assert!(e.contains("ONE WAYPOINT") && g.sim.cmds.len() == 1, "{}", e);

        // the waypoints now: one at a time, from the rover (not from the one before), at most a kilometre away; a new one replaces it
        let far = at(90.0, 1500.0);
        let e = g.add_waypoint(far.0, far.1).unwrap_err();
        assert!(e.contains("at most 1 km"), "{}", e);
        assert_eq!(g.plan.len(), 3, "a refused waypoint changes nothing");
        let (a, b) = (at(0.0, 400.0), at(180.0, 900.0));
        g.add_waypoint(a.0, a.1).unwrap();
        assert_eq!(g.plan, vec![a]);
        g.add_waypoint(b.0, b.1).unwrap();
        assert_eq!(g.plan, vec![b], "the new waypoint takes the place of the one planned");
        let beyond_the_first = at(180.0, 1000.0 - 1.0);
        g.add_waypoint(beyond_the_first.0, beyond_the_first.1).unwrap();
        assert_eq!(g.plan.len(), 1, "up to a kilometre from the rover, however far from the waypoint it replaces");
        g.plan.clear();
        g.cam.ahead = 4;
        assert!(g.add_waypoint_ahead().unwrap_err().contains("at most 1 km"), "3 km ahead is too far for the reductor");
        g.cam.ahead = 2;
        g.add_waypoint_ahead().unwrap();
        g.add_waypoint_ahead().unwrap();
        assert_eq!(g.plan.len(), 1, "300 m ahead of the rover again, not 600 m ahead of the first");
        let ahead = g.plan[0];
        assert!((dist_bearing(rover.lon, rover.lat, ahead.0, ahead.1).0 - 300.0).abs() < 1.0);

        // the key again: the reductor is left (the plan stays); and once more: with ONE waypoint planned the same key sends the drive
        let said = g.toggle_reductor().unwrap();
        assert!(said.contains("reductor off") && !g.sim.gear_commanded() && g.plan.len() == 1, "{}", said);
        let said = g.toggle_reductor().unwrap();
        assert!(said.contains("reductor on") && said.contains("drive #"), "{}", said);
        let k = kinds(&g);
        assert_eq!(k.len(), 4, "{:?}", k);
        assert!(matches!(k[2], crate::sim::CmdKind::Gear { low: true }) && matches!(&k[3], crate::sim::CmdKind::Drive { wps, .. } if wps.len() == 1));
        assert!(g.plan.is_empty(), "the plan was sent");
    }

    #[test]
    fn the_panic_key_says_what_it_sent_and_the_max_slope_follows_the_settings_within_its_range() {
        let Some(mut g) = gale_game(crate::clock::unix_from_ymdhms(2021, 3, 10, 20, 42, 0.0)) else { return };
        g.press_recover();
        let said = g.toast_text().unwrap_or_default().to_string();
        assert!(said.starts_with("RECOVER #1 sent") && said.contains("plans its way out"), "{}", said);
        assert!(matches!(g.sim.cmds.last().map(|c| &c.kind), Some(crate::sim::CmdKind::Recover { plan: None })), "the rover makes the plan when it arrives");
        g.press_recover();
        assert!(g.toast_text().unwrap().starts_with("RECOVER #2"), "it can be pressed again: nothing is refused");

        assert_eq!(g.sim.max_slope(), crate::rover::SLOPE_DEFAULT_DEG);
        for (asked, got) in [(30.0, 30.0), (3.0, 4.0), (100.0, 60.0), (f64::NAN, crate::rover::SLOPE_DEFAULT_DEG)] {
            g.set_max_slope(asked);
            assert_eq!(g.sim.max_slope(), got, "{}", asked);
        }
        g.set_max_slope(33.0);
        assert_eq!(g.sim.state().max_slope, 33.0, "a saved game keeps the one it has");
    }

    #[test]
    fn the_relay_orbiters_cross_the_sky_of_the_rover_lit_or_not_and_the_mast_lifts_the_eye_they_are_seen_from() {
        let Some(mut g) = gale_game(crate::clock::unix_from_ymdhms(2021, 3, 10, 5, 0, 0.0)) else { return };
        assert!(g.render_camera(&Prefs::default()));
        let (cc, pose) = (g.cond.as_ref().unwrap(), g.sim.view_pose());
        let t0 = g.sim.view_time();
        let seen: Vec<Vec<Craft>> = (0..360).map(|k| crafts_in_sky(&g.assets.astro, &cc.cond, t0 + k as f64 * 60.0, &pose, EYE_M)).collect();
        let n = seen.iter().filter(|v| v.iter().any(|c| c.name == crate::sky::RELAY_NAME)).count();
        assert!((8..120).contains(&n), "the equatorial orbiter is above the horizon for {} of 360 minutes", n);
        assert!(seen.iter().flatten().all(|c| (c.name == crate::sky::RELAY_NAME || c.name == crate::sky::RELAY2_NAME) && c.dir.z > 0.0));
        let low: Vec<f64> = seen.iter().flatten().filter(|c| c.name == crate::sky::RELAY_NAME).map(|c| c.range_km).collect();
        assert!(low.iter().all(|r| (250.0..4000.0).contains(r)), "{:?}", low);
        assert!(seen.iter().flatten().any(|c| c.name == crate::sky::RELAY2_NAME), "the polar orbiter comes up too");
        // 150 m up the mast the orbiter overhead is 150 m nearer
        let k = seen.iter().position(|v| v.iter().any(|c| c.name == crate::sky::RELAY_NAME)).unwrap();
        let t = t0 + k as f64 * 60.0;
        let at = |eye: f64| crafts_in_sky(&g.assets.astro, &cc.cond, t, &pose, eye).into_iter().find(|c| c.name == crate::sky::RELAY_NAME).unwrap();
        let (ground, mast) = (at(EYE_M), at(EYE_M + 150.0));
        let nearer = (ground.range_km - mast.range_km) * 1000.0;
        assert!(nearer > 150.0 * ground.dir.z - 1.0 && nearer < 151.0, "{} m nearer at elevation {:.1}", nearer, ground.dir.z.asin() / DEG);
    }

    #[test]
    fn the_auto_camera_is_told_what_there_is_to_look_at() {
        // local morning at Gale: the Sun is up
        let Some(mut g) = gale_game(crate::clock::unix_from_ymdhms(2021, 3, 10, 6, 0, 0.0)) else { return };
        assert!(g.surroundings().is_none(), "nothing is known of the sky before the first picture");
        assert!(g.render_camera(&Prefs::default()));
        let sur = g.surroundings().expect("the sky is known");
        let sun_el = g.conditions_at_camera().unwrap().sky.sun_el.to_degrees();
        assert!(sur.sun_up && sun_el > 5.0, "{}", sun_el);
        let mut names: Vec<&str> = sur.interests.iter().map(|i| i.name.as_str()).collect();
        let n = names.len();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), n, "a name stands for one thing: {:?}", sur.interests);
        assert!(sur.interests.iter().all(|i| i.az.is_finite() && (0.0..360.0).contains(&i.az) && i.el.is_finite() && i.fov > 0.0 && i.weight > 0.0), "{:?}", sur.interests);
        // the sky: the bodies that the K key goes through, above the horizon
        let sky: Vec<&Interest> = sur.interests.iter().filter(|i| i.sky).collect();
        assert_eq!(sky.len(), g.sky_bodies().len());
        assert!(sky.iter().any(|i| i.name == "Sun" && (i.el - sun_el).abs() < 0.3), "{:?}", sky);
        assert!(sky.iter().all(|i| i.el > -0.5), "{:?}", sky);
        // the way the rover is going is always there; the machines of the catalogue are on the ground, not in the sky
        let ahead = sur.interests.iter().find(|i| i.name == "the way ahead").expect("it can always look the way the rover goes");
        assert!(crate::autocam::angle_between(ahead.az, 0.0, g.sim.view_pose().heading as f64, 0.0) < 1e-6 && !ahead.sky);
        assert!(sur.interests.iter().filter(|i| !i.sky).all(|i| i.el.abs() < 45.0), "{:?}", sur.interests);
        // the skyline is the one the radio link is judged with
        assert_eq!(sur.horizon.el_deg, g.sim.mask.el_deg);
    }

    #[test]
    fn the_auto_camera_turns_zooms_and_changes_the_picture_by_itself_and_leaves_the_clocks_alone() {
        let Some(mut g) = gale_game(crate::clock::unix_from_ymdhms(2021, 3, 10, 6, 0, 0.0)) else { return };
        assert!(g.render_camera(&Prefs::default()));
        let (t0, real0) = (g.sim.earth_time(), g.real_t);
        let steps = |g: &mut Game, n: usize| (0..n).for_each(|_| g.update(0.05));
        // off: the camera is the operator's alone
        let start = g.cam;
        steps(&mut g, 200);
        assert_eq!((g.cam.az, g.cam.el, g.cam.fov, g.cam.mode), (start.az, start.el, start.fov, start.mode));

        // on: three minutes of game time
        g.auto.set_on(true);
        let (mut turned, mut changes) = (0.0, 0);
        let (mut fov_lo, mut fov_hi) = (g.cam.fov, g.cam.fov);
        for _ in 0..3600 {
            let before = g.cam;
            g.dirty = false;
            g.update(0.05);
            if (g.cam.az, g.cam.el, g.cam.fov) != (before.az, before.el, before.fov) {
                assert!(g.dirty, "a camera that moved is drawn again");
            }
            turned += wrap180(g.cam.az - before.az).abs();
            (fov_lo, fov_hi) = (fov_lo.min(g.cam.fov), fov_hi.max(g.cam.fov));
            assert!((CameraView::FOV_MIN..=CameraView::FOV_MAX).contains(&g.cam.fov) && (-45.0..=CameraView::EL_MAX).contains(&g.cam.el) && (0.0..360.0).contains(&g.cam.az), "{:?}", g.cam);
            changes += (g.cam.mode != before.mode) as usize;
        }
        eprintln!("auto camera, 180 s: turned {:.0} degrees, field of view {:.0} to {:.0}, {} changes of the picture, now {}", turned, fov_lo, fov_hi, changes, g.auto.status());
        assert!(turned > 30.0, "it turns: {}", turned);
        assert!(fov_hi > fov_lo * 1.2, "it zooms: {} to {}", fov_lo, fov_hi);
        assert!((1..=9).contains(&changes), "it changes the picture now and then, slowly: {} times in 180 s", changes);
        // the game went on as it does without it: one game second per second, nothing sent, nothing moved by the camera
        assert!((g.sim.earth_time() - t0 - 180.0 - 10.0).abs() < 1e-3, "{}", g.sim.earth_time() - t0);
        assert!((g.real_t - real0 - 190.0).abs() < 1e-6);
        assert!(g.sim.cmds.is_empty() && g.plan.is_empty());

        // a paused game keeps its camera still
        let held = g.cam;
        g.paused = true;
        steps(&mut g, 200);
        assert_eq!((g.cam.az, g.cam.el, g.cam.fov, g.cam.mode), (held.az, held.el, held.fov, held.mode), "paused");
        g.paused = false;

        // a hand on the camera holds the auto camera, and the camera stays where the hand left it
        g.cam.turn(7.0, 0.0);
        let hand = g.cam;
        g.update(0.05);
        assert!(g.auto.held_s() > 19.0 && g.auto.status().starts_with("HELD"), "{} {}", g.auto.held_s(), g.auto.status());
        steps(&mut g, 100);
        assert_eq!((g.cam.az, g.cam.el, g.cam.fov, g.cam.mode), (hand.az, hand.el, hand.fov, hand.mode), "held");
        steps(&mut g, 400);
        assert!(g.auto.held_s() == 0.0 && (g.cam.az, g.cam.el, g.cam.fov) != (hand.az, hand.el, hand.fov), "after twenty seconds it goes on");

        // and off again: the camera stays
        g.auto.set_on(false);
        let off = g.cam;
        steps(&mut g, 200);
        assert_eq!((g.cam.az, g.cam.el, g.cam.fov, g.cam.mode), (off.az, off.el, off.fov, off.mode));
    }

    /// The search of the ground on a made-up land: a plain with a peak 600 m high 12 km to the north-east, a cliff 150 m
    /// high 3 km to the west and a long ridge 80 m high 2 km to the south.
    #[test]
    fn the_search_of_the_ground_finds_a_peak_a_cliff_the_farthest_ground_and_the_land_below_and_tells_what_is_in_sight() {
        use super::programme::{features, in_sight, scan_ray, Anchor, Item};
        use crate::ground::{MASK_N, MASK_STEP_DEG};
        let land = |x: f64, y: f64| -> f32 {
            let peak = 600.0 * (-((x - 8500.0).powi(2) + (y - 8500.0).powi(2)) / (2.0 * 1500.0f64.powi(2))).exp();
            let cliff = 150.0 * ((-3000.0 - x) / 150.0).clamp(0.0, 1.0);
            // (the ridge ends before the cliff: where it climbed the land over the cliff it would be a peak of its own)
            let ridge = if x > -2500.0 { 80.0 * (1.0 - ((y + 2000.0) / 150.0).abs()).max(0.0) } else { 0.0 };
            (peak + cliff + ridge) as f32
        };
        let terrain = Terrain::from_fn(137.4, -4.6, land);
        let world = terrain.gen.world;
        let round = |eye: (f64, f64, f64)| -> Vec<_> { (0..MASK_N).map(|k| scan_ray(&terrain, eye, k as f64 * MASK_STEP_DEG, CAMERA_RANGE_M)).collect() };
        let place = |i: &Item| match i.at {
            Anchor::Ground { lon, lat, h_m } => {
                let (x, y) = world.to_xy(lon, lat);
                (x, y, h_m)
            }
            _ => panic!("{} is not a place on the ground", i.what.name),
        };
        let eye = (0.0, 0.0, EYE_M);
        let t0 = std::time::Instant::now();
        let rays = round(eye);
        eprintln!("a round of {} bearings out to {:.0} km: {:.2} ms", MASK_N, CAMERA_RANGE_M / 1000.0, t0.elapsed().as_secs_f64() * 1000.0);
        let found = features(&rays, &world, None);
        let names: Vec<&str> = found.iter().map(|i| i.what.name.as_str()).collect();
        let named = |start: &str| found.iter().find(|i| i.what.name.starts_with(start));
        // the peak, and it alone: the long ridge and the cliff are no peaks
        let peak = named("the peak").unwrap_or_else(|| panic!("the peak is found: {:?}", names));
        let (px, py, ph) = place(peak);
        assert!(peak.what.name.ends_with("to the north-east") && (px - 8500.0).hypot(py - 8500.0) < 1500.0 && ph > 450.0, "{} at {:.0} {:.0}, {:.0} m high", peak.what.name, px, py, ph);
        assert_eq!(names.iter().filter(|n| n.starts_with("the peak")).count(), 1, "{:?}", names);
        // framed by an eighth of how far it is: some 1.4 km of it in a view of 7 degrees
        assert!((5.0..9.0).contains(&peak.what.fov), "{}", peak.what.fov);
        let cliff = named("the steepest slope").unwrap_or_else(|| panic!("the cliff is found: {:?}", names));
        assert!((-3200.0..=-2950.0).contains(&place(cliff).0) && cliff.what.note.contains("to the west"), "{:?} at {:?}", cliff.what.note, place(cliff));
        // the upper slopes of the peak stand over the horizon of the plain, which is 3.7 km away
        let far = named("the farthest ground").unwrap_or_else(|| panic!("the farthest ground is found: {:?}", names));
        assert!(place(far).0.hypot(place(far).1) > 9000.0, "{:?}", place(far));
        assert!(named("the ground far below").is_none(), "nothing lies below a camera on the plain: {:?}", names);
        // from a mast on the peak the plain lies 750 m below
        let from_peak = features(&round((8500.0, 8500.0, 600.0 + EYE_M + 150.0)), &world, None);
        let below = from_peak.iter().find(|i| i.what.name == "the ground far below").expect("the plain below the peak");
        assert!(place(below).2 < 200.0 && below.what.note.contains("down"), "{:?} {:?}", place(below), below.what.note);
        // the peak that is the highest ridge of the skyline is not named a second time
        assert!(features(&rays, &world, Some(44.0)).iter().all(|i| !i.what.name.starts_with("the peak")));

        // the line of sight: over the plain, not through the ridge, the peak or the cliff
        let sees = |from: (f64, f64, f64), x: f64, y: f64, up: f64| in_sight(&terrain, from, (x, y, terrain.height(x, y) as f64 + up));
        assert!(sees(eye, 0.0, -1000.0, 2.0), "a place this side of the ridge");
        assert!(!sees(eye, 0.0, -5000.0, 2.0), "a place behind the ridge");
        assert!(sees((0.0, 0.0, EYE_M + 150.0), 0.0, -5000.0, 2.0), "the top of the mast looks over the ridge");
        assert!(sees(eye, 8100.0, 8100.0, 1.0), "a lander on the near slope of the peak");
        assert!(!sees(eye, 15_000.0, 15_000.0, 1.0), "a lander behind the peak");
        assert!(!sees(eye, -4000.0, 0.0, 1.0) && sees(eye, -3140.0, 0.0, 1.0), "the land over the cliff is out of sight from below, its edge is not");
    }

    /// What the rover's auto camera has to show on a night at Gale, on the real data: the whole sky that K goes through,
    /// each body at its frame and its finest, the land and the machines in sight, and what all of it costs.
    #[test]
    fn the_programme_of_the_rover_lists_the_whole_sky_and_the_land_in_sight_each_thing_at_its_frame_and_its_finest() {
        use super::programme::{in_sight, Anchor};
        use crate::autocam::{fit_fov, texel_fov_at};
        use crate::bodies::{Band, Body};
        // Jupiter and Saturn are 37 and 44 degrees up in the west, the Sun is 34 degrees below the horizon
        let Some(mut g) = gale_game(crate::clock::unix_from_ymdhms(2020, 10, 15, 13, 0, 0.0)) else { return };
        assert!(g.render_camera(&Prefs::default()));
        let t0 = std::time::Instant::now();
        g.settle_programme();
        let settle = t0.elapsed().as_secs_f64() * 1000.0;
        let t0 = std::time::Instant::now();
        let (sur, anchors) = g.rover_show().expect("the sky is known");
        let first = t0.elapsed().as_secs_f64() * 1000.0;
        let (mut step, mut list) = (0.0f64, 0.0f64);
        for _ in 0..400 {
            let t0 = std::time::Instant::now();
            g.programme_step();
            g.follow_look();
            step = step.max(t0.elapsed().as_secs_f64() * 1000.0);
            let t0 = std::time::Instant::now();
            let _ = g.rover_show();
            list = list.max(t0.elapsed().as_secs_f64() * 1000.0);
        }
        let ground: Vec<&str> = sur.interests.iter().filter(|i| !i.sky).map(|i| i.name.as_str()).collect();
        eprintln!("the rover at Gale by night: {} things to show ({} of the sky); the first list {:.2} ms (with the search of the ground and the sizes of the maps {:.0} ms), later a list {:.2} ms at the most and a frame {:.3} ms; not of the sky: {:?}", sur.interests.len(), sur.interests.len() - ground.len(), first, settle, list, step, ground);
        assert_eq!(anchors.len(), sur.interests.len());
        let of = |name: &str| sur.interests.iter().find(|i| i.name == name);
        // the sky: every body that K goes through, once
        let k = g.sky_bodies();
        assert!(k.len() > 100, "{} bodies in the sky", k.len());
        assert_eq!(sur.interests.iter().filter(|i| i.sky).count(), k.len());
        assert!(k.iter().all(|b| of(b.name).is_some_and(|i| i.sky)));
        // a planet: its disc fills three quarters of the height of the picture, and its map holds more than that shows
        let model = g.sky_model().unwrap();
        let jupiter = of("Jupiter").expect("Jupiter is up");
        let r = model.globes.iter().find(|x| x.name == "Jupiter").unwrap().angular_radius() / DEG;
        assert!((jupiter.fov / fit_fov(r) - 1.0).abs() < 1e-9 && jupiter.fov < 0.1 && (jupiter.radius / r - 1.0).abs() < 1e-9, "{:?}", jupiter);
        assert!(jupiter.left_s > 600.0 && jupiter.note.contains("\u{b0} up"), "{:?}", jupiter);
        if g.assets.bodies.has(Body::Jupiter) {
            let widths = super::programme::map_widths(&g.assets.data);
            let w = *widths.get(&(Body::Jupiter, Band::Vis)).expect("the size of the map of Jupiter") as f64;
            assert!(jupiter.modes.contains(&CamMode::Visible) && jupiter.deep > 0.0 && jupiter.deep < jupiter.fov, "{:?}", jupiter);
            assert!((jupiter.deep / texel_fov_at(TAU * r / w, g.picture.as_ref().unwrap().w)).ln().abs() < 0.7, "a texel of a map {} round to a pixel: {} against {}", w, jupiter.deep, texel_fov_at(TAU * r / w, g.picture.as_ref().unwrap().w));
            assert!(jupiter.note.starts_with(" with ") || jupiter.wide == 40.0, "its moons beside it are in its wide view: {:?}", jupiter);
        } else {
            eprintln!("SKIP: the maps of the bodies are not on this computer (the finest of Jupiter is not checked)");
        }
        // the stars and the deep sky show at night: a point with its surroundings, a galaxy by its size
        let stars: Vec<&Interest> = sur.interests.iter().filter(|i| i.sky && i.modes == [CamMode::LowLight] && i.radius == 0.0).collect();
        assert!(stars.len() > 30 && stars.iter().all(|i| i.fov == 1.5) && stars.iter().any(|i| i.left_s > 60.0), "{} stars", stars.len());
        let deep: Vec<&Interest> = sur.interests.iter().filter(|i| i.sky && i.note.contains("a galaxy")).collect();
        assert!(!deep.is_empty() && deep.iter().all(|i| (i.fov / (6.4 * i.radius) - 1.0).abs() < 1e-6 || i.fov == 0.05 || i.fov == 40.0), "{:?}", deep.first());
        // the land: what is the rover's own, and what the search of the ground found
        assert!(of("the ground at the wheels").is_some() && of("the way ahead").is_some());
        assert!(ground.iter().any(|n| n.starts_with("the peak") || *n == "the farthest ground in sight"), "{:?}", ground);
        // a place or a machine is listed when the camera draws it and nothing stands in the way
        let pose = g.sim.view_pose();
        let world = g.terrain.gen.world;
        let (cx, cy) = world.to_xy(pose.lon, pose.lat);
        let eye = (cx, cy, g.terrain.height(cx, cy) as f64 + g.eye_m());
        let mut places = 0;
        for (i, at) in sur.interests.iter().zip(&anchors) {
            let Anchor::Ground { lon, lat, h_m } = *at else { continue };
            let (x, y) = world.to_xy(lon, lat);
            assert!((x - cx).hypot(y - cy) <= CAMERA_RANGE_M, "{} is beyond what the camera draws", i.name);
            // (a place is some hundred metres of land: it counts with what is 100 m over it)
            let place = crate::setup::PRESETS.iter().any(|p| p.name == i.name);
            if place || g.sim.catalog.items.iter().any(|o| o.name == i.name) {
                places += 1;
                assert!(in_sight(&g.terrain, eye, (x, y, h_m + if place { 100.0 } else { 0.0 })), "{} is listed and not in sight", i.name);
            }
        }
        eprintln!("{} places and machines in sight of the rover", places);
        // by day the stars have no turn, the Sun has
        let Some(mut day) = gale_game(crate::clock::unix_from_ymdhms(2021, 3, 10, 6, 0, 0.0)) else { return };
        assert!(day.render_camera(&Prefs::default()));
        day.settle_programme();
        let (sur, _) = day.rover_show().unwrap();
        assert!(sur.interests.iter().filter(|i| i.sky && i.modes == [CamMode::LowLight]).all(|i| i.left_s == 0.0), "a star by day");
        let sun = sur.interests.iter().find(|i| i.name == "Sun").expect("the Sun is up");
        assert!(sun.left_s > 600.0 && sun.fov < 1.5 && sun.modes.contains(&CamMode::Visible), "{:?}", sun);
        if day.assets.bodies.has(Body::Sun) {
            assert!(sun.deep > 0.0 && sun.deep < 0.5 * sun.fov, "the picture of the Sun holds more than its frame shows: {:?}", sun);
        }
    }
}
