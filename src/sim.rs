//! The game simulation.
//!
//! One clock rules everything: the Earth clock `earth` (UTC, 1 s per second). The rover lives on the same
//! timeline, so what it does "now" reaches the operator one light time later: the operator's screen shows the
//! rover as it was at `view_time() = earth - one_way_light_time`. A command sent at `earth` reaches the rover at
//! `earth + one_way_light_time` (and waits while the radio link is down); everything the rover reports (state
//! changes, telemetry, track points, messages) is stamped with the Earth time at which it can be seen.
//!
//! While the link is down the rover keeps its sensor history and path but the camera pictures are lost. The
//! operator's picture goes black ("blackout"); the simulation skips ahead until data flows again and the stored
//! sensor history arrives in one burst.
//!
//! The two relay orbiters are vehicles of their own on the same timeline (see `orbiter`): they sample their sensors as the
//! rover does and send them to Earth on their own way, so each has its own view time. Only a gap in the rover's data
//! blacks the screen out, and only while the operator watches the rover.

use crate::astro::Astro;
use crate::chaos::Chaos;
use crate::clock::et_from_unix;
use crate::comms::{link_state_in, orbiter_link, LinkState, Node, RoverSite};
use crate::orbiter::{OrbiterLog, ORBITERS};
use crate::env::{Env, Site};
use crate::ground::{Ground, HorizonMask};
use crate::objects::Catalog;
use crate::polar;
use crate::recover::{way_out, RecoverPlan};
use crate::rover::{is_slope_fault, DriveCtx, DriveOutcome, Limits, Rover, LOW_RANGE_MAX_LEG_M, LOW_RANGE_SPEED_MS};
use crate::telemetry::*;
use crate::util::*;
use crate::world;
use std::collections::{HashSet, VecDeque};
use std::sync::Arc;

pub const NEVER: f64 = f64::INFINITY;
pub const MAX_WAYPOINTS: usize = 10;
/// The farthest a waypoint may be from the point before it (the rover for the first one), metres: far enough for days
/// of driving, and well short of the other side of the planet, where a flat local map means nothing.
pub const MAX_LEG_M: f64 = 2_000_000.0;
/// Sensor history that exists before the game starts, seconds.
pub const PRE_HISTORY_S: f64 = 2.0 * 3600.0;
pub const LIVE_GAP_S: f64 = 2.0 * SAMPLE_PERIOD + 1.0;
/// How long the black screen of a blackout lasts at most, real seconds.
pub const BLACKOUT_SHOW_S: f64 = 60.0;
const LINK_PERIOD_S: f64 = 2.0;
/// What a command says that a fault dropped from the queue (the command that failed is the one before it).
const DROPPED_AFTER_FAULT: &str = "DROPPED AFTER A FAULT";
const POSE_PERIOD_S: f64 = 0.25;
/// The camera mast: a rigid carbon-fibre pole that lifts all the cameras of the rover (the point of view, not the rover)
/// up to 150 m above their place on it, at 0.15 m/s (1000 s from the bottom to the top).
pub const MAST_MAX_M: f64 = 150.0;
pub const MAST_SPEED_MS: f64 = 0.15;
/// The horizon of the radio links is drawn again when the mast has moved this much since it was last drawn.
const MASK_MAST_M: f64 = 1.0;
const RING_KEEP_S: f64 = 3600.0;
const REBASE_M: f64 = 25_000.0;
const MASK_REBUILD_M: f64 = 150.0;
const TRACK_STEP_M: f64 = 4.0;
const SCAN_PERIOD_S: f64 = 0.5;
/// The rover reports a gas jet that breaks out of the ice within this distance (farther ones are on the alerts page only), metres.
const JET_REPORT_M: f64 = 400.0;
const SIGHT_RANGE_M: f64 = 300.0;
/// The game start leaves machines within this distance out of the proximity stop; the exemption ends once the rover is farther away.
const START_EXEMPT_M: f64 = 60.0;
const FF_STEP_DRIVING_S: f64 = 0.25;
const FF_STEP_IDLE_S: f64 = 10.0;
/// The longest stretch one blackout skips; a longer gap shows as several blackouts in a row.
pub(crate) const FF_LIMIT_S: f64 = 21.0 * 86_400.0;
/// Live play is simulated in steps of this size, whatever the frame rate.
const STEP_S: f64 = 0.1;

/// A value together with the time it happened and the Earth time at which the operator can see it.
#[derive(Clone, Debug, PartialEq)]
pub struct Stamped<T> {
    pub t: f64,
    /// `NEVER` while the rover cannot send it (link down).
    pub known: f64,
    pub v: T,
}

#[derive(Clone, Debug, PartialEq)]
pub enum CmdKind {
    /// Drive through up to ten waypoints (lon, lat) at most `speed` m/s.
    Drive { wps: Vec<(f64, f64)>, speed: f64 },
    Stop,
    Speed(f64),
    Cancel(u32),
    /// Engage (`low`) or leave the low range, the reductor; the command waits in the queue like a drive.
    Gear { low: bool },
    /// Find a way out of a trap and drive it. The rover makes the plan when the command reaches it.
    Recover { plan: Option<RecoverPlan> },
    /// Raise or lower the camera mast to this height (m): it starts moving as soon as the command arrives, whatever the
    /// rover is doing, and a newer one takes over from it.
    Mast(f64),
}

impl CmdKind {
    pub fn label(&self) -> String {
        match self {
            CmdKind::Drive { wps, speed } => format!("DRIVE {} WP AT MOST {:.1} KM/H", wps.len(), speed * 3.6),
            CmdKind::Stop => "STOP AND CLEAR QUEUE".to_string(),
            CmdKind::Speed(v) => format!("SPEED LIMIT {:.1} KM/H", v * 3.6),
            CmdKind::Cancel(id) => format!("CANCEL COMMAND #{}", id),
            CmdKind::Gear { low: true } => "REDUCTOR ON: CLIMBS MORE, AT MOST 5 KM/H, ONE WP UP TO 1 KM".to_string(),
            CmdKind::Gear { low: false } => "REDUCTOR OFF: NORMAL DRIVING".to_string(),
            CmdKind::Recover { .. } => "RECOVER: WAY OUT, ONE WP UP TO 1 KM".to_string(),
            CmdKind::Mast(h) => format!("CAMERA MAST TO {:.1} M", h),
        }
    }

    /// The waypoints the rover drives for it: those of a drive, or the way out of a recovery once the rover has made its plan.
    pub fn route(&self) -> Vec<(f64, f64)> {
        match self {
            CmdKind::Drive { wps, .. } => wps.clone(),
            CmdKind::Recover { plan: Some(p) } => vec![(p.lon, p.lat)],
            _ => Vec::new(),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum CmdState {
    InFlight,
    Received,
    Executing,
    Completed,
    Aborted(String),
    Cancelled,
}

impl CmdState {
    pub fn label(&self) -> &'static str {
        match self {
            CmdState::InFlight => "IN FLIGHT",
            CmdState::Received => "RECEIVED",
            CmdState::Executing => "EXECUTING",
            CmdState::Completed => "COMPLETED",
            CmdState::Aborted(_) => "ABORTED",
            CmdState::Cancelled => "CANCELLED",
        }
    }
    pub fn is_final(&self) -> bool {
        matches!(self, CmdState::Completed | CmdState::Aborted(_) | CmdState::Cancelled)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum CmdEvent {
    State(CmdState),
    /// Number of waypoints reached so far.
    Reached(usize),
}

#[derive(Clone, Debug)]
pub struct Command {
    pub id: u32,
    pub kind: CmdKind,
    /// Earth time at which the operator sent it.
    pub sent: f64,
    /// Time it reaches the rover if the link is up.
    pub arrive: f64,
    pub events: Vec<Stamped<CmdEvent>>,
}

impl Command {
    /// What the rover is doing with it (not necessarily known on Earth yet).
    pub fn truth_state(&self) -> &CmdState {
        self.events.iter().rev().find_map(|e| if let CmdEvent::State(s) = &e.v { Some(s) } else { None }).unwrap_or(&CmdState::InFlight)
    }
    /// The state the operator knows at Earth time `e`.
    pub fn state_at(&self, e: f64) -> &CmdState {
        self.events.iter().rev().find_map(|ev| match &ev.v {
            CmdEvent::State(s) if ev.known <= e => Some(s),
            _ => None,
        })
        .unwrap_or(&CmdState::InFlight)
    }
    /// The time the rover received it, once Earth has heard of that (a command held by a blackout arrives later than planned).
    pub fn received_at(&self, e: f64) -> Option<f64> {
        self.events.iter().find(|ev| ev.known <= e && ev.v == CmdEvent::State(CmdState::Received)).map(|ev| ev.t)
    }
    /// The Earth time at which the first news of the command reached the operator (that the rover has it), if it has by `e`.
    pub fn news_at(&self, e: f64) -> Option<f64> {
        self.events.iter().find(|ev| ev.known <= e && ev.v == CmdEvent::State(CmdState::Received)).map(|ev| ev.known)
    }
    pub fn reached_at(&self, e: f64) -> usize {
        self.events.iter().filter(|ev| ev.known <= e).filter_map(|ev| if let CmdEvent::Reached(n) = ev.v { Some(n) } else { None }).max().unwrap_or(0)
    }
    /// The waypoints the operator can know the command to drive at Earth time `e`: those of a drive, and for a recovery the
    /// one waypoint of the rover's plan once Earth has heard that the rover is under way.
    pub fn route_at(&self, e: f64) -> Vec<(f64, f64)> {
        match &self.kind {
            CmdKind::Recover { .. } if !self.events.iter().any(|ev| ev.known <= e && ev.v == CmdEvent::State(CmdState::Executing)) => Vec::new(),
            k => k.route(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Info,
    Warn,
    Alert,
}

#[derive(Clone, Debug, PartialEq)]
pub struct LogLine {
    pub level: Level,
    pub text: String,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TrackPt {
    pub lon: f64,
    pub lat: f64,
    pub alt: f32,
}

/// A pose plus the few values that change quickly and are not part of `Pose`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RingPt {
    pub pose: Pose,
    pub use_w: f32,
    pub health: f32,
    /// The height of the camera mast (m).
    pub mast: f32,
}

/// The sample of a rover's reading: its channels, and the height of its mast at the moment.
fn rover_values(r: &Reading, rp: &RingPt) -> [f32; NCH] {
    let mut v = r.values();
    v[ch::CAM_MAST] = rp.mast;
    v
}

#[derive(Clone, Debug)]
pub struct Blackout {
    /// Operator-view time at which the picture was lost.
    pub from: f64,
    /// Operator-view time of the first picture after the gap; known once the simulation has caught up.
    pub to: Option<f64>,
    /// Real seconds of black screen so far.
    pub shown_s: f64,
    pub reason: &'static str,
    /// Simulated seconds skipped so far.
    pub skipped_s: f64,
}

impl Blackout {
    pub fn gap_s(&self) -> Option<f64> {
        self.to.map(|t| (t - self.from).max(0.0))
    }
    /// Real seconds the black screen stays: a minute, or the length of the gap when that is shorter.
    pub fn show_s(&self) -> f64 {
        self.gap_s().map_or(BLACKOUT_SHOW_S, |g| g.clamp(1.0, BLACKOUT_SHOW_S))
    }
    pub fn done(&self) -> bool {
        self.to.is_some() && self.shown_s >= self.show_s()
    }
    /// 0..1 progress of the black screen.
    pub fn progress(&self) -> f32 {
        (self.shown_s / self.show_s()).clamp(0.0, 1.0) as f32
    }
}

/// How the game starts.
#[derive(Clone, Copy, Debug)]
pub struct StartSpec {
    pub lon: f64,
    pub lat: f64,
    /// Earth date and time of the start, seconds since 1970 (UTC).
    pub unix: f64,
    pub heading_deg: f64,
    /// The steepest slope the rover climbs on loose sand, degrees (`rover::Limits`).
    pub max_slope_deg: f64,
    /// How high the camera mast is raised at the start, metres above the cameras' place on the rover (0..`MAST_MAX_M`).
    pub mast_m: f64,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Exec {
    pub cmd: usize,
    pub wp: usize,
}

/// Builds a ground whose map data is centred on a longitude and latitude (used when the rover has left the area the
/// current one covers); the third argument is the anchor of the current local frame, the fourth the randomness of the game
/// as it is then (it can change while the game runs), the fifth the 5 m tiles of the ground the rover is on.
pub type GroundFactory = Box<dyn Fn(f64, f64, (f64, f64), Chaos, Option<&crate::ctx::TileSet>) -> Option<Arc<dyn Ground>> + Send + Sync>;

pub struct Sim {
    pub astro: Arc<Astro>,
    pub catalog: Arc<Catalog>,
    pub chaos: Chaos,
    pub(crate) ground: Arc<dyn Ground>,
    pub(crate) factory: Option<GroundFactory>,
    /// Earth time at which the game started (the RTG is at 100 % then).
    pub start_e: f64,
    pub(crate) earth: f64,
    pub(crate) rover: Rover,
    pub cmds: Vec<Command>,
    pub(crate) inflight: VecDeque<usize>,
    pub(crate) queue: VecDeque<usize>,
    pub(crate) exec: Option<Exec>,
    pub(crate) speed_limit: f64,
    /// The low range (the reductor) is engaged.
    pub(crate) gear_low: bool,
    /// The camera mast: how high it is now (m), the height it is moving to, and the command that moves it (while it does).
    pub(crate) mast: f64,
    pub(crate) mast_goal: f64,
    pub(crate) mast_cmd: Option<usize>,
    pub history: Vec<Stamped<[f32; NCH]>>,
    pub(crate) hist_unsent: usize,
    pub(crate) next_sample_t: f64,
    pub(crate) ring: VecDeque<RingPt>,
    pub(crate) last_pose_t: f64,
    pub track: Vec<Stamped<TrackPt>>,
    pub(crate) track_unsent: usize,
    pub log: Vec<Stamped<LogLine>>,
    pub(crate) log_unsent: usize,
    pub(crate) pending_cmd: Vec<(usize, usize)>,
    pub(crate) link: LinkState,
    pub(crate) link_t: f64,
    /// The relay delay the link is heading for; `link.delay_s` follows it slowly (see `comms::lag_step`).
    pub(crate) lag_goal: f64,
    pub(crate) down_since: Option<f64>,
    pub(crate) mask: HorizonMask,
    pub(crate) mask_ground: u64,
    pub(crate) mask_samples: Option<crate::ground::HorizonSamples>,
    pub(crate) tau: f32,
    pub(crate) seen: HashSet<usize>,
    pub(crate) ignored: HashSet<usize>,
    pub(crate) scan_t: f64,
    pub(crate) next_cmd_id: u32,
    pub(crate) blackout: Option<Blackout>,
    pub(crate) game_over: Option<Stamped<String>>,
    pub(crate) rebased: bool,
    /// How many times the local frame was replaced: a picture built on an older one is out of date.
    pub(crate) ground_gen: u64,
    pub(crate) silent: bool,
    /// The front end builds the new local frame in the background (live play); otherwise `factory` is used at once.
    pub(crate) async_rebase: bool,
    pub(crate) rebase_req: Option<(f64, f64)>,
    pub(crate) rebase_pending: bool,
    /// No new attempt to move the map windows before this time (after a failed one).
    pub(crate) rebase_retry_t: f64,
    pub(crate) fast_forward: bool,
    /// Real time given to `update` that is not simulated yet (less than one step).
    pub(crate) step_acc: f64,
    /// The longest stretch of time one blackout skips (the next one begins at once if the link is still down).
    pub(crate) ff_limit_s: f64,
    /// The gas jet last seen near the rover (0: none); `None` until the first look, so that a jet already blowing when a game
    /// starts or is loaded is not taken for a new one (not saved).
    pub(crate) jet_id: Option<i64>,
    /// The relay orbiters as vehicles of their own, in the order of `orbiter::ORBITERS`: what each has measured and when
    /// Earth gets it.
    pub(crate) orbiters: Vec<OrbiterLog>,
    /// The operator watches the rover, not an orbiter: only then does a gap in the rover's data black the screen out
    /// (not saved; a game starts and is loaded watching the rover).
    pub(crate) watch_rover: bool,
}

impl Sim {
    pub fn new(astro: Arc<Astro>, catalog: Arc<Catalog>, ground: Arc<dyn Ground>, chaos: Chaos, spec: &StartSpec) -> Result<Sim, String> {
        let (x, y) = ground.to_xy(spec.lon, spec.lat);
        let mut rover = Rover::new(&*ground, x, y, spec.heading_deg);
        rover.max_slope = Limits::new(spec.max_slope_deg, false).max_slope;
        let mast = spec.mast_m.clamp(0.0, MAST_MAX_M);
        let mut mask_samples = None;
        let mask = HorizonMask::measured(&*ground, x, y, mast, &mut mask_samples);
        let (lon, lat) = ground.to_lonlat(x, y);
        let grid_deg = ground.convergence(x, y) / DEG;
        let storm = crate::env::solar_storm(spec.unix, &chaos);
        let link = link_state_in(&astro, et_from_unix(spec.unix), lon, lat, rover.z, 0.5, &storm, &|az| mask.at(az - grid_deg)).ok_or("the planetary ephemeris does not cover this date")?;
        let mask_ground = ground.id();
        let mut sim = Sim {
            astro,
            catalog,
            chaos,
            ground,
            factory: None,
            start_e: spec.unix,
            earth: spec.unix,
            rover,
            cmds: Vec::new(),
            inflight: VecDeque::new(),
            queue: VecDeque::new(),
            exec: None,
            speed_limit: MAX_SPEED_MS,
            gear_low: false,
            mast,
            mast_goal: mast,
            mast_cmd: None,
            history: Vec::new(),
            hist_unsent: 0,
            next_sample_t: 0.0,
            ring: VecDeque::new(),
            last_pose_t: f64::NEG_INFINITY,
            track: Vec::new(),
            track_unsent: 0,
            log: Vec::new(),
            log_unsent: 0,
            pending_cmd: Vec::new(),
            lag_goal: link.delay_s,
            link,
            link_t: spec.unix,
            down_since: None,
            mask,
            mask_ground,
            mask_samples,
            tau: 0.5,
            seen: HashSet::new(),
            ignored: HashSet::new(),
            scan_t: f64::NEG_INFINITY,
            next_cmd_id: 1,
            blackout: None,
            game_over: None,
            rebased: false,
            ground_gen: 0,
            silent: false,
            async_rebase: false,
            rebase_req: None,
            rebase_pending: false,
            rebase_retry_t: f64::NEG_INFINITY,
            fast_forward: false,
            step_acc: 0.0,
            ff_limit_s: FF_LIMIT_S,
            jet_id: None,
            orbiters: Vec::new(),
            watch_rover: true,
        };
        sim.prehistory()?;
        sim.check_blackout();
        Ok(sim)
    }

    pub fn set_ground_factory(&mut self, f: GroundFactory) {
        self.factory = Some(f);
    }

    /// Live play: ask the front end for a new local frame instead of building it inside `update`.
    pub fn set_async_rebase(&mut self, on: bool) {
        self.async_rebase = on;
    }

    /// Longitude and latitude the local frame should be re-centred on, once, when the rover has wandered far.
    pub fn take_rebase_request(&mut self) -> Option<(f64, f64)> {
        let r = self.rebase_req.take();
        if r.is_some() {
            self.rebase_pending = true;
        }
        r
    }

    /// The front end could not build the new frame: ask again later.
    pub fn rebase_failed(&mut self) {
        self.rebase_pending = false;
        self.rebase_req = None;
    }

    /// Switches to a ground built around the rover's current position.
    pub fn install_ground(&mut self, g: Arc<dyn Ground>) {
        let (lon, lat) = self.ground.to_lonlat(self.rover.x, self.rover.y);
        let (x, y) = g.to_xy(lon, lat);
        self.ground = g;
        self.rover.x = x;
        self.rover.y = y;
        self.rover.settle(&*self.ground);
        self.rebased = true;
        self.ground_gen += 1;
        self.rebase_pending = false;
        self.rebase_req = None;
    }

    /// Sensor history, poses and the first track point of the two hours before the game starts.
    fn prehistory(&mut self) -> Result<(), String> {
        let e0 = self.earth;
        let first = ((e0 - self.link.owlt_s - PRE_HISTORY_S) / SAMPLE_PERIOD).floor() * SAMPLE_PERIOD;
        let (lon, lat) = self.ground.to_lonlat(self.rover.x, self.rover.y);
        self.track.push(Stamped { t: first, known: first, v: TrackPt { lon, lat, alt: self.rover.z as f32 } });
        self.track_unsent = 1;
        self.refresh_link(first, false);
        let mut t = first;
        while t <= e0 {
            if t > first {
                self.refresh_link(t, false);
            }
            let rp = self.ring_point(t);
            self.ring.push_back(rp);
            let Some(values) = self.sample_values(t, &rp) else { return Err("the planetary ephemeris does not cover this date".to_string()) };
            self.push_sample(t, values);
            t += SAMPLE_PERIOD;
        }
        self.last_pose_t = e0;
        self.next_sample_t = t;
        self.refresh_link(e0, false);
        let rp = self.ring_point(e0);
        self.ring.push_back(rp);
        self.start_orbiters(first);
        let cat = self.catalog.clone();
        for p in cat.near(e0, lon, lat, 40.0) {
            self.ignored.insert(p.idx);
        }
        self.say_local(Level::Info, format!("GAME START {} UTC, LIGHT TIME {:.1} MIN", crate::clock::format_utc(e0), self.link.owlt_s / 60.0));
        Ok(())
    }

    // ---------------------------------------------------------------------------------------------
    // time and poses

    pub fn earth_time(&self) -> f64 {
        self.earth
    }

    /// The Mars time the operator sees right now: the rover as it was one light time ago.
    pub fn view_time(&self) -> f64 {
        self.earth - self.link.owlt_s
    }

    pub fn owlt(&self) -> f64 {
        self.link.owlt_s
    }

    pub fn ring_at(&self, t: f64) -> RingPt {
        let n = self.ring.len();
        let i = self.ring.partition_point(|p| p.pose.t <= t);
        if i == 0 {
            return self.ring[0];
        }
        if i == n {
            return self.ring[n - 1];
        }
        let (a, b) = (&self.ring[i - 1], &self.ring[i]);
        let f = if b.pose.t > a.pose.t { ((t - a.pose.t) / (b.pose.t - a.pose.t)).clamp(0.0, 1.0) } else { 0.0 };
        RingPt { pose: Pose::lerp(&a.pose, &b.pose, t), use_w: lerp(a.use_w, b.use_w, f as f32), health: lerp(a.health, b.health, f as f32), mast: lerp(a.mast, b.mast, f as f32) }
    }

    pub fn pose_at(&self, t: f64) -> Pose {
        self.ring_at(t).pose
    }

    /// The pose the operator sees now.
    pub fn view_pose(&self) -> Pose {
        self.pose_at(self.view_time())
    }

    /// Where the rover really is now (not visible on Earth for another light time).
    pub fn truth_pose(&self) -> Pose {
        self.ring_point(self.earth).pose
    }

    fn ring_point(&self, t: f64) -> RingPt {
        let (lon, lat) = self.ground.to_lonlat(self.rover.x, self.rover.y);
        RingPt {
            pose: Pose {
                t,
                lon,
                lat,
                alt: self.rover.z as f32,
                heading: wrap360(self.rover.heading / DEG) as f32,
                pitch: self.rover.pitch as f32,
                roll: self.rover.roll as f32,
                speed: self.rover.speed as f32,
                link_up: self.link.up(),
            },
            use_w: self.rover.power_use_w as f32,
            health: self.rover.health as f32,
            mast: self.mast as f32,
        }
    }

    /// How high the camera mast is in the pictures the operator sees now (m): it moves one light time before they show it.
    pub fn view_mast(&self) -> f64 {
        self.ring_at(self.view_time()).mast as f64
    }

    /// How high the camera mast really is now, and the height it is moving to (m).
    pub fn truth_mast(&self) -> (f64, f64) {
        (self.mast, self.mast_goal)
    }

    pub fn ground(&self) -> &Arc<dyn Ground> {
        &self.ground
    }

    /// The local frame was re-centred since the last call (the picture generator has to be rebuilt).
    pub fn take_rebased(&mut self) -> bool {
        std::mem::replace(&mut self.rebased, false)
    }

    /// Counts the frames the game has had; it grows whenever the ground is replaced.
    pub fn ground_gen(&self) -> u64 {
        self.ground_gen
    }

    pub fn rover(&self) -> &Rover {
        &self.rover
    }

    // ---------------------------------------------------------------------------------------------
    // the relay orbiters as vehicles

    /// The link of an orbiter's own data at `t`: direct, or passed on by the other orbiter or the rover where it is now
    /// (a lost rover passes nothing on).
    pub(crate) fn orbiter_link_at(&self, t: f64, node: Node) -> Option<LinkState> {
        let (lon, lat) = self.ground.to_lonlat(self.rover.x, self.rover.y);
        let grid_deg = self.ground.convergence(self.rover.x, self.rover.y) / DEG;
        let mask = &self.mask;
        let horizon = |az: f64| mask.at(az - grid_deg);
        let site = RoverSite { lon, lat, alt_m: self.rover.z, tau: self.tau, mask: &horizon };
        orbiter_link(&self.astro, et_from_unix(t), node, (self.rover.dead.is_none()).then_some(&site), &crate::env::solar_storm(t, &self.chaos))
    }

    /// Starts the records of the orbiters at `first` and samples them up to the game time, as the rover's prehistory does.
    pub(crate) fn start_orbiters(&mut self, first: f64) {
        let first = (first / SAMPLE_PERIOD).floor() * SAMPLE_PERIOD;
        self.orbiters = ORBITERS.iter().filter_map(|&node| self.orbiter_link_at(first, node).map(|ls| OrbiterLog::new(node, ls, first, first))).collect();
        let e0 = self.earth;
        self.sample_orbiters(e0);
    }

    /// Takes the sensor samples of the orbiters that are due by `t`, each with the link it has at its moment.
    fn sample_orbiters(&mut self, t: f64) {
        for k in 0..self.orbiters.len() {
            while self.orbiters[k].next_sample_t <= t {
                let (node, ts) = (self.orbiters[k].node, self.orbiters[k].next_sample_t);
                self.orbiters[k].next_sample_t += SAMPLE_PERIOD;
                if let Some(ls) = self.orbiter_link_at(ts, node) {
                    self.orbiters[k].set_link(ls, ts);
                }
                let link = self.orbiters[k].link;
                if let Some(r) = crate::orbiter::reading(&self.astro, &self.chaos, ts, node, link, self.start_e) {
                    self.orbiters[k].push(ts, r.values());
                }
            }
        }
    }

    /// What Earth has of an orbiter (None for the rover).
    pub fn orbiter(&self, node: Node) -> Option<&OrbiterLog> {
        self.orbiters.iter().find(|o| o.node == node)
    }

    /// Writes what the operator's camera of a vehicle shows (`cam`: its field of view, heading and tilt, degrees) into the
    /// samples of its history that have reached Earth, from the `from`-th on (the ones before have it already), and returns
    /// how many have reached it. A sample reaches Earth when the pictures show its moment, so the camera is the one that
    /// looked at that moment; one held back on board (no way to Earth then) gets the camera of the moment it comes.
    pub fn note_camera(&mut self, node: Node, from: usize, cam: [f32; 3]) -> usize {
        let earth = self.earth;
        let history = match node {
            Node::Rover => &mut self.history,
            _ => match self.orbiters.iter_mut().find(|o| o.node == node) {
                Some(o) => &mut o.history,
                None => return from,
            },
        };
        let n = history.partition_point(|s| s.known <= earth);
        for s in &mut history[from.min(n)..n] {
            s.v[ch::CAM_FOV] = cam[0];
            s.v[ch::CAM_AZ] = cam[1];
            s.v[ch::CAM_EL] = cam[2];
        }
        n
    }

    pub(crate) fn view_of(&self, node: Node) -> (f64, bool) {
        let Some(o) = self.orbiter(node) else { return (self.view_time(), node == Node::Rover) };
        let heard = o.visible(self.earth);
        let Some(last) = heard.last() else { return (self.earth - o.link.owlt_s, false) };
        let later = &o.history[heard.len()..];
        let Some(next) = later.first() else {
            let t = self.earth - o.link.owlt_s;
            return if t - last.t > LIVE_GAP_S { (last.t, false) } else { (t, true) };
        };
        // Buffered samples arrive together. Never extrapolate into that gap or interpolate across it.
        let interval = next.known - last.known;
        if interval > LIVE_GAP_S || later.get(1).is_some_and(|s| s.known == next.known) {
            return (last.t, false);
        }
        let fraction = (self.earth - last.known) / interval;
        (last.t + fraction * (next.t - last.t), true)
    }

    pub fn view_time_of(&self, node: Node) -> f64 {
        self.view_of(node).0
    }

    /// The light time (with the delays of the relays) of a vehicle's data now.
    pub fn owlt_of(&self, node: Node) -> f64 {
        let Some(o) = self.orbiter(node) else { return self.link.owlt_s };
        let (t, live) = self.view_of(node);
        if live { self.earth - t } else { o.link.owlt_s }
    }

    /// The sensor history of a vehicle that has reached Earth.
    pub fn history_of(&self, node: Node) -> &[Stamped<[f32; NCH]>] {
        match self.orbiter(node) {
            Some(o) => o.visible(self.earth),
            None => self.history_visible(),
        }
    }

    /// Whether the operator watches the rover (true) or an orbiter. An orbiter has no gap to black out: a blackout of the
    /// rover that is on ends when the operator turns to an orbiter (the time it has skipped stays skipped), and one begins,
    /// if the rover's data are still missing, when the operator turns back to the rover.
    pub fn set_watch_rover(&mut self, on: bool) {
        self.watch_rover = on;
        if on {
            self.check_blackout();
        } else {
            self.blackout = None;
        }
    }

    // ---------------------------------------------------------------------------------------------
    // what the operator can see

    pub fn history_visible(&self) -> &[Stamped<[f32; NCH]>] {
        let n = self.history.partition_point(|s| s.known <= self.earth);
        &self.history[..n]
    }

    pub fn track_visible(&self) -> &[Stamped<TrackPt>] {
        let n = self.track.partition_point(|s| s.known <= self.earth);
        &self.track[..n]
    }

    /// The newest `n` messages the operator can see, oldest first.
    pub fn log_recent(&self, n: usize) -> Vec<&Stamped<LogLine>> {
        let mut v: Vec<&Stamped<LogLine>> = self.log.iter().rev().filter(|l| l.known <= self.earth).take(n).collect();
        v.sort_by(|a, b| a.known.total_cmp(&b.known));
        v
    }

    /// The game is over once the loss of the rover has reached Earth.
    pub fn game_over(&self) -> Option<&str> {
        self.game_over.as_ref().filter(|g| g.known <= self.earth).map(|g| g.v.as_str())
    }

    pub fn blackout(&self) -> Option<&Blackout> {
        self.blackout.as_ref()
    }

    /// Everything the sensors report for the moment the operator is looking at.
    pub fn reading_at_view(&self) -> Option<Reading> {
        let tv = self.view_time();
        let rp = self.ring_at(tv);
        let link = self.link_at(tv, &rp.pose)?;
        self.reading_for(tv, &rp, link)
    }

    fn link_at(&self, t: f64, pose: &Pose) -> Option<LinkState> {
        // the mask is in the azimuths of the grid of the ground, the link in true ones
        let (x, y) = self.ground.to_xy(pose.lon, pose.lat);
        let grid_deg = self.ground.convergence(x, y) / DEG;
        link_state_in(&self.astro, et_from_unix(t), pose.lon, pose.lat, pose.alt as f64, self.tau, &crate::env::solar_storm(t, &self.chaos), &|az| self.mask.at(az - grid_deg))
    }

    fn reading_for(&self, t: f64, rp: &RingPt, link: LinkState) -> Option<Reading> {
        let (x, y) = self.ground.to_xy(rp.pose.lon, rp.pose.lat);
        let surf = self.ground.surface(x, y);
        let site = Site { lon: rp.pose.lon, lat: rp.pose.lat, alt_m: rp.pose.alt as f64 };
        let a = world::atmosphere(&self.astro, &self.chaos, &site, self.ground.convergence(x, y), t, &surf)?;
        let rtg_frac = rtg_fraction(t - self.start_e);
        let slope = (rp.pose.pitch as f64).to_radians().tan().hypot((rp.pose.roll as f64).to_radians().tan()).atan().to_degrees();
        Some(Reading {
            t,
            pose: rp.pose,
            env: a.env,
            sky: a.sky,
            link,
            earth_km: link.distance_km,
            slope_deg: slope as f32,
            use_w: rp.use_w as f64,
            rtg_w: RTG_ELECTRIC_W * rtg_frac,
            rtg_frac,
            health: rp.health,
            odometer: self.odometer_at(t),
            gravity: gravity_at(&self.astro.gravity, crate::gravity::Gauge::Ground, &rp.pose),
        })
    }

    /// The odometer at rover time `t`: what it reads now less the way driven since then (along the pose ring).
    pub(crate) fn odometer_at(&self, t: f64) -> f64 {
        let first_later = self.ring.partition_point(|p| p.pose.t <= t);
        let mut prev = self.pose_at(t);
        let mut since = 0.0;
        for p in self.ring.range(first_later..) {
            since += dist_bearing(prev.lon, prev.lat, p.pose.lon, p.pose.lat).0;
            prev = p.pose;
        }
        // and from the newest pose (a few seconds old) to where the rover is now
        let (lon, lat) = self.ground.to_lonlat(self.rover.x, self.rover.y);
        since += dist_bearing(prev.lon, prev.lat, lon, lat).0;
        (self.rover.odometer - since).max(0.0)
    }

    /// The sensors at rover time `t`. What they say about the ground (a slab of dry ice, how fast it thaws) is also what
    /// the wheels feel, so the rover is told as well; so is the pull of gravity there, which the drive works with.
    fn sample_reading(&mut self, t: f64, rp: &RingPt) -> Option<Reading> {
        let r = self.reading_for(t, rp, self.link)?;
        self.tau = r.env.tau;
        self.hold_ice(&r.env);
        self.rover.hold_gravity(r.gravity);
        Some(r)
    }

    /// What the rover holds of the ice under it until the next sensor sample.
    fn hold_ice(&mut self, env: &Env) {
        self.rover.frost = env.ice_cover as f64;
        // the sunlight that turns to gas, against the 120 W/m2 of a full thaw (nothing while the gas freezes out)
        self.rover.thaw = (env.sublimation as f64 / 3600.0 * polar::LATENT_J_KG / 120.0).clamp(0.0, 1.0);
    }

    /// For a game saved before the rover's hold of the ice was saved: the ice and the gas jet as the last sensor sample before
    /// the save found them, which is what the game held until its next sample.
    pub(crate) fn hold_last_sample(&mut self) {
        let ts = self.next_sample_t - SAMPLE_PERIOD;
        if self.silent || !ts.is_finite() {
            return;
        }
        let rp = self.ring_point(ts);
        if let Some(r) = self.reading_for(ts, &rp, self.link) {
            self.hold_ice(&r.env);
            self.jet_id = Some(if r.env.outburst >= 0.05 { r.env.outburst_id } else { 0 });
        }
    }

    fn sample_values(&mut self, t: f64, rp: &RingPt) -> Option<[f32; NCH]> {
        self.sample_reading(t, rp).map(|r| rover_values(&r, rp))
    }

    /// A jet of gas and dust bursting from the ice, seen once as it begins: one that is far is only reported, one that is
    /// close hurts the rover and stops what it is doing, and one that breaks out right under it is the end of the game.
    fn gas_jet(&mut self, t: f64, env: &Env) {
        let id = if env.outburst >= 0.05 { env.outburst_id } else { 0 };
        let before = self.jet_id.replace(id);
        if before.is_none() || before == Some(id) || id == 0 || self.rover.dead.is_some() {
            return;
        }
        let (dist, strength) = (env.outburst_m as f64, env.outburst_strength as f64);
        if polar::jet_breaks_ground(dist, strength) {
            let msg = "A GAS JET BURST THE GROUND UNDER THE ROVER AND THREW IT OVER".to_string();
            self.rover.die(&msg);
            self.lose_rover(t, msg);
        } else if dist < polar::JET_BLAST_M {
            let hurt = polar::jet_damage_pct(dist, strength);
            self.rover.halt();
            self.rover.health = (self.rover.health - hurt).max(1.0);
            let health = self.rover.health;
            self.say(t, Level::Alert, format!("GAS JET {:.0} m AWAY: BLAST AND DUST, HEALTH {:.0}%", dist, health));
            self.abort_exec(t, "GAS JET BLAST - ROVER IN SAFE MODE".to_string());
        } else if dist < JET_REPORT_M {
            self.say(t, Level::Warn, format!("GAS JET BREAKS OUT OF THE ICE {:.0} m AWAY", dist));
        }
    }

    // ---------------------------------------------------------------------------------------------
    // downlink: stamping what the rover reports

    fn stamp_now(&self, t: f64) -> f64 {
        if self.link.up() {
            t + self.link.owlt_s
        } else {
            NEVER
        }
    }

    fn push_sample(&mut self, t: f64, v: [f32; NCH]) {
        let idx = self.history.len();
        let known = self.stamp_now(t);
        self.history.push(Stamped { t, known, v });
        if known.is_finite() && self.hist_unsent == idx {
            self.hist_unsent = idx + 1;
        }
    }

    fn push_track(&mut self, t: f64, v: TrackPt) {
        let idx = self.track.len();
        let known = self.stamp_now(t);
        self.track.push(Stamped { t, known, v });
        if known.is_finite() && self.track_unsent == idx {
            self.track_unsent = idx + 1;
        }
    }

    /// A message from the rover.
    fn say(&mut self, t: f64, level: Level, text: impl Into<String>) {
        let known = self.stamp_now(t);
        self.push_log(Stamped { t, known, v: LogLine { level, text: text.into() } });
    }

    /// A message on the operator's side: visible at once.
    fn say_local(&mut self, level: Level, text: impl Into<String>) {
        let e = self.earth;
        self.push_log(Stamped { t: e, known: e, v: LogLine { level, text: text.into() } });
    }

    fn push_log(&mut self, line: Stamped<LogLine>) {
        let idx = self.log.len();
        let sent = line.known.is_finite();
        self.log.push(line);
        if sent && self.log_unsent == idx {
            self.log_unsent = idx + 1;
        }
    }

    fn event(&mut self, i: usize, t: f64, ev: CmdEvent) {
        let known = self.stamp_now(t);
        self.cmds[i].events.push(Stamped { t, known, v: ev });
        if !known.is_finite() {
            self.pending_cmd.push((i, self.cmds[i].events.len() - 1));
        }
    }

    /// Something the rover reported while it could not be heard still waits to be sent.
    pub(crate) fn has_unsent(&self) -> bool {
        self.hist_unsent < self.history.len()
            || self.track_unsent < self.track.len()
            || self.log_unsent < self.log.len()
            || !self.pending_cmd.is_empty()
            || self.game_over.as_ref().is_some_and(|g| !g.known.is_finite())
    }

    /// The link is back: everything the rover stored in the meantime arrives now.
    pub(crate) fn flush_downlink(&mut self, t_up: f64) {
        let known = t_up + self.link.owlt_s;
        for s in &mut self.history[self.hist_unsent..] {
            if !s.known.is_finite() {
                s.known = known;
            }
        }
        self.hist_unsent = self.history.len();
        for s in &mut self.track[self.track_unsent..] {
            if !s.known.is_finite() {
                s.known = known;
            }
        }
        self.track_unsent = self.track.len();
        for s in &mut self.log[self.log_unsent..] {
            if !s.known.is_finite() {
                s.known = known;
            }
        }
        self.log_unsent = self.log.len();
        for (i, k) in std::mem::take(&mut self.pending_cmd) {
            if let Some(e) = self.cmds.get_mut(i).and_then(|c| c.events.get_mut(k)) {
                e.known = known;
            }
        }
        if let Some(g) = self.game_over.as_mut().filter(|g| !g.known.is_finite()) {
            g.known = known;
        }
    }

    // ---------------------------------------------------------------------------------------------
    // radio link

    fn ensure_mask(&mut self) {
        let moved = (self.rover.x - self.mask.x).hypot(self.rover.y - self.mask.y);
        // the mast on its way: every metre; once it stops: from where it stopped
        let mast_off = (self.mast - self.mask.mast as f64).abs();
        if self.mask_ground != self.ground.id() || moved > MASK_REBUILD_M || mast_off > MASK_MAST_M || (self.mast == self.mast_goal && mast_off > 1e-3) {
            self.mask = HorizonMask::measured(&*self.ground, self.rover.x, self.rover.y, self.mast, &mut self.mask_samples);
            self.mask_ground = self.ground.id();
        }
    }

    fn refresh_link(&mut self, t: f64, announce: bool) {
        self.ensure_mask();
        let (lon, lat) = self.ground.to_lonlat(self.rover.x, self.rover.y);
        let grid_deg = self.ground.convergence(self.rover.x, self.rover.y) / DEG;
        let mask = &self.mask;
        let storm = crate::env::solar_storm(t, &self.chaos);
        let Some(ls) = link_state_in(&self.astro, et_from_unix(t), lon, lat, self.rover.z, self.tau, &storm, &|az| mask.at(az - grid_deg)) else { return };
        let was_up = self.link.up();
        // the delay of the polar relay builds up (and dies away) slowly, in `step`: the operator's view keeps moving forward
        self.lag_goal = ls.delay_s;
        self.link = LinkState { owlt_s: ls.owlt_s - ls.delay_s + self.link.delay_s, delay_s: self.link.delay_s, ..ls };
        self.link_t = t;
        if ls.up() && !was_up {
            self.flush_downlink(t);
            if announce && self.rover.dead.is_none() {
                let gap = self.down_since.map_or(0.0, |d| t - d);
                let via = ls.route.short_text();
                self.say(t, Level::Info, format!("LINK RESTORED {} AFTER {} - STORED SENSOR DATA RECEIVED, CAMERA PICTURES LOST", via, crate::units::fmt_duration(gap)));
            }
            self.down_since = None;
        } else if ls.up() && self.has_unsent() {
            // stored data that no change of the link delivers: the link was down when the game was saved and is up now
            // at the same moment of the loaded game
            self.flush_downlink(t);
            self.down_since = None;
        } else if !ls.up() && was_up {
            self.down_since = Some(t);
        }
    }

    // ---------------------------------------------------------------------------------------------
    // commands from the operator

    pub fn send_drive(&mut self, wps: Vec<(f64, f64)>, speed_ms: f64) -> Result<u32, String> {
        if wps.is_empty() {
            return Err("NO WAYPOINTS".to_string());
        }
        if wps.len() > MAX_WAYPOINTS {
            return Err(format!("AT MOST {} WAYPOINTS PER COMMAND", MAX_WAYPOINTS));
        }
        if wps.iter().any(|w| !w.0.is_finite() || !w.1.is_finite() || w.1.abs() > 90.0) {
            return Err("BAD WAYPOINT".to_string());
        }
        let (mut plon, mut plat) = self.ground.to_lonlat(self.rover.x, self.rover.y);
        for (i, w) in wps.iter().enumerate() {
            if dist_bearing(plon, plat, w.0, w.1).0 > MAX_LEG_M {
                return Err(format!("WAYPOINT {} IS OVER {:.0} KM FROM THE POINT BEFORE IT", i + 1, MAX_LEG_M / 1000.0));
            }
            (plon, plat) = *w;
        }
        let speed = if speed_ms.is_finite() { speed_ms.clamp(0.2, MAX_SPEED_MS) } else { MAX_SPEED_MS };
        let low = self.gear_commanded();
        if low {
            // the reductor drives one waypoint at a time, and that one is near
            let p = self.view_pose();
            if wps.len() > 1 {
                return Err("REDUCTOR MODE: ONE WAYPOINT AT A TIME".to_string());
            }
            if dist_bearing(p.lon, p.lat, wps[0].0, wps[0].1).0 > LOW_RANGE_MAX_LEG_M {
                return Err(format!("REDUCTOR MODE: THE WAYPOINT IS AT MOST {:.0} KM FROM THE ROVER", LOW_RANGE_MAX_LEG_M / 1000.0));
            }
        }
        let speed = if low { speed.min(LOW_RANGE_SPEED_MS) } else { speed };
        self.send(CmdKind::Drive { wps: wps.into_iter().map(|(lo, la)| (wrap180(lo), la)).collect(), speed })
    }

    /// Engages the low range (the reductor) or leaves it. Like a drive, the command waits for the one before it to end.
    pub fn send_gear(&mut self, low: bool) -> Result<u32, String> {
        self.send(CmdKind::Gear { low })
    }

    /// The panic button: the rover stops what it does, looks round for a way out of a trap and drives it (one waypoint,
    /// at most a kilometre away).
    pub fn send_recover(&mut self) -> Result<u32, String> {
        self.send(CmdKind::Recover { plan: None })
    }

    /// The gear the rover will be in when everything that was sent is done: the last reductor command that is not cancelled.
    pub fn gear_commanded(&self) -> bool {
        self.cmds
            .iter()
            .rev()
            .find_map(|c| match c.kind {
                CmdKind::Gear { low } if !matches!(c.truth_state(), CmdState::Cancelled | CmdState::Aborted(_)) => Some(low),
                _ => None,
            })
            .unwrap_or(false)
    }

    /// The gear of the rover as Earth knows it at Earth time `e` (true for the low range).
    pub fn gear_known(&self, e: f64) -> bool {
        self.cmds
            .iter()
            .rev()
            .find_map(|c| match c.kind {
                CmdKind::Gear { low } if matches!(c.state_at(e), CmdState::Completed) => Some(low),
                _ => None,
            })
            .unwrap_or(false)
    }

    /// The rover waits for the operator after a drive that a slope ended, and Earth knows it: time for the recovery. What a
    /// fault dropped from the queue comes after the command that failed, and does not hide it.
    pub fn slope_fault_known(&self) -> bool {
        self.game_over().is_none()
            && self
                .cmds
                .iter()
                .rev()
                .find(|c| !matches!(c.truth_state(), CmdState::Aborted(m) if m == DROPPED_AFTER_FAULT))
                .is_some_and(|c| matches!(c.kind, CmdKind::Drive { .. } | CmdKind::Recover { .. }) && matches!(c.state_at(self.earth), CmdState::Aborted(m) if is_slope_fault(m)))
    }

    /// The climb ability of the rover: the steepest slope it climbs on loose sand, degrees.
    pub fn max_slope(&self) -> f64 {
        self.rover.max_slope
    }

    pub fn set_max_slope(&mut self, deg: f64) {
        self.rover.max_slope = Limits::new(deg, false).max_slope;
    }

    pub fn send_stop(&mut self) -> Result<u32, String> {
        self.send(CmdKind::Stop)
    }

    pub fn send_speed(&mut self, speed_ms: f64) -> Result<u32, String> {
        self.send(CmdKind::Speed(speed_ms.clamp(0.2, MAX_SPEED_MS)))
    }

    /// Sends the camera mast to a height (m, 0..`MAST_MAX_M`).
    pub fn send_mast(&mut self, height_m: f64) -> Result<u32, String> {
        if !height_m.is_finite() {
            return Err("NO SUCH HEIGHT".to_string());
        }
        self.send(CmdKind::Mast(height_m.clamp(0.0, MAST_MAX_M)))
    }

    /// Cancels a command that was sent earlier; the cancellation itself needs a light time to arrive.
    pub fn send_cancel(&mut self, id: u32) -> Result<u32, String> {
        if !self.cmds.iter().any(|c| c.id == id) {
            return Err(format!("NO COMMAND #{}", id));
        }
        self.send(CmdKind::Cancel(id))
    }

    fn send(&mut self, kind: CmdKind) -> Result<u32, String> {
        if self.game_over().is_some() {
            return Err("THE ROVER IS LOST".to_string());
        }
        if self.blackout.is_some() {
            return Err("BLACKOUT - NO UPLINK".to_string());
        }
        let id = self.next_cmd_id;
        self.next_cmd_id = id.checked_add(1).ok_or("TOO MANY COMMANDS")?;
        let (sent, arrive) = (self.earth, self.earth + self.link.owlt_s);
        let label = kind.label();
        let idx = self.cmds.len();
        self.cmds.push(Command { id, kind, sent, arrive, events: vec![Stamped { t: sent, known: sent, v: CmdEvent::State(CmdState::InFlight) }] });
        self.inflight.push_back(idx);
        self.say_local(Level::Info, format!("CMD #{} SENT: {}", id, label));
        Ok(id)
    }

    fn receive(&mut self, i: usize, t: f64) {
        let (id, kind) = (self.cmds[i].id, self.cmds[i].kind.clone());
        self.event(i, t, CmdEvent::State(CmdState::Received));
        match kind {
            CmdKind::Drive { .. } => {
                self.say(t, Level::Info, format!("CMD #{} RECEIVED", id));
                self.queue.push_back(i);
            }
            CmdKind::Stop => {
                self.say(t, Level::Warn, format!("CMD #{} RECEIVED: STOP", id));
                self.halt_all(t, "STOPPED BY OPERATOR");
                self.event(i, t, CmdEvent::State(CmdState::Completed));
            }
            CmdKind::Speed(v) => {
                self.speed_limit = v;
                self.say(t, Level::Info, format!("CMD #{} RECEIVED: SPEED LIMIT {:.1} KM/H", id, v * 3.6));
                self.event(i, t, CmdEvent::State(CmdState::Completed));
            }
            CmdKind::Cancel(target) => self.cancel_target(i, target, t),
            CmdKind::Gear { low } => {
                self.say(t, Level::Info, format!("CMD #{} RECEIVED: REDUCTOR {}", id, if low { "ON" } else { "OFF" }));
                self.queue.push_back(i);
            }
            CmdKind::Recover { .. } => {
                self.say(t, Level::Warn, format!("CMD #{} RECEIVED: RECOVER", id));
                self.recover(i, t);
            }
            CmdKind::Mast(h) => {
                let h = h.clamp(0.0, MAST_MAX_M);
                if let Some(old) = self.mast_cmd.take() {
                    self.event(old, t, CmdEvent::State(CmdState::Cancelled));
                    self.say(t, Level::Info, format!("CMD #{} CANCELLED: COMMAND #{} MOVES THE MAST NOW", self.cmds[old].id, id));
                }
                self.mast_goal = h;
                if (h - self.mast).abs() < 1e-9 {
                    self.say(t, Level::Info, format!("CMD #{} RECEIVED: THE CAMERA MAST IS AT {:.1} M ALREADY", id, h));
                    self.event(i, t, CmdEvent::State(CmdState::Completed));
                } else {
                    self.say(t, Level::Info, format!("CMD #{} RECEIVED: CAMERA MAST {:.1} M -> {:.1} M, {:.0} S", id, self.mast, h, (h - self.mast).abs() / MAST_SPEED_MS));
                    self.event(i, t, CmdEvent::State(CmdState::Executing));
                    self.mast_cmd = Some(i);
                }
            }
        }
    }

    /// The camera mast moves towards the height it was sent to, and says so when it gets there.
    fn move_mast(&mut self, dt: f64, t: f64) {
        let left = self.mast_goal - self.mast;
        if left == 0.0 {
            return;
        }
        let step = MAST_SPEED_MS * dt;
        if left.abs() <= step {
            self.mast = self.mast_goal;
            if let Some(i) = self.mast_cmd.take() {
                self.event(i, t, CmdEvent::State(CmdState::Completed));
                self.say(t, Level::Info, format!("CMD #{} COMPLETED: CAMERA MAST AT {:.1} M", self.cmds[i].id, self.mast));
            }
        } else {
            self.mast += step * left.signum();
        }
    }

    /// The panic button reaches the rover: it stops and plans its way out on the ground it really stands on.
    fn recover(&mut self, i: usize, t: f64) {
        let id = self.cmds[i].id;
        self.halt_all(t, "RECOVER");
        let rtg_w = RTG_ELECTRIC_W * rtg_fraction(t - self.start_e);
        let ctx = DriveCtx { ground: &*self.ground, chaos: &self.chaos, rtg_w, sensing_m: self.sensing_m(), low_range: self.gear_low };
        match way_out(&self.rover, &ctx) {
            Ok(w) => {
                let (lon, lat) = self.ground.to_lonlat(w.x, w.y);
                let bearing = wrap360((w.x - self.rover.x).atan2(w.y - self.rover.y) / DEG);
                self.say(
                    t,
                    Level::Warn,
                    format!("CMD #{} PLAN: {:.0} M AT BEARING {:03.0}° AT MOST {:.1} KM/H{}", id, w.dist, bearing, w.speed * 3.6, if w.low_range { " IN THE LOW RANGE" } else { "" }),
                );
                self.cmds[i].kind = CmdKind::Recover { plan: Some(RecoverPlan { lon, lat, speed: w.speed, low_range: w.low_range }) };
                self.queue.push_back(i);
            }
            Err(msg) => {
                self.say(t, Level::Alert, format!("CMD #{} ABORTED: {}", id, msg));
                self.event(i, t, CmdEvent::State(CmdState::Aborted(msg)));
            }
        }
    }

    fn halt_all(&mut self, t: f64, why: &str) {
        self.rover.halt();
        if let Some(ex) = self.exec.take() {
            self.event(ex.cmd, t, CmdEvent::State(CmdState::Cancelled));
            self.say(t, Level::Warn, format!("CMD #{} CANCELLED: {}", self.cmds[ex.cmd].id, why));
        }
        for q in std::mem::take(&mut self.queue) {
            self.event(q, t, CmdEvent::State(CmdState::Cancelled));
        }
    }

    fn cancel_target(&mut self, i: usize, target: u32, t: f64) {
        let id = self.cmds[i].id;
        let Some(j) = self.cmds.iter().position(|c| c.id == target) else {
            self.say(t, Level::Warn, format!("CMD #{} ABORTED: NO COMMAND #{}", id, target));
            self.event(i, t, CmdEvent::State(CmdState::Aborted("UNKNOWN COMMAND".to_string())));
            return;
        };
        match self.cmds[j].truth_state().clone() {
            CmdState::Executing if self.mast_cmd == Some(j) => {
                self.mast_cmd = None;
                self.mast_goal = self.mast;
                self.event(j, t, CmdEvent::State(CmdState::Cancelled));
                self.say(t, Level::Warn, format!("CMD #{} CANCELLED: CAMERA MAST STOPPED AT {:.1} M", target, self.mast));
                self.event(i, t, CmdEvent::State(CmdState::Completed));
            }
            CmdState::Executing => {
                self.rover.halt();
                self.exec = None;
                self.event(j, t, CmdEvent::State(CmdState::Cancelled));
                self.say(t, Level::Warn, format!("CMD #{} CANCELLED WHILE DRIVING - ROVER HALTED", target));
                self.event(i, t, CmdEvent::State(CmdState::Completed));
            }
            CmdState::Received => {
                self.queue.retain(|&q| q != j);
                self.event(j, t, CmdEvent::State(CmdState::Cancelled));
                self.say(t, Level::Info, format!("CMD #{} CANCELLED BEFORE IT STARTED", target));
                self.event(i, t, CmdEvent::State(CmdState::Completed));
            }
            CmdState::InFlight => {
                self.inflight.retain(|&q| q != j);
                self.event(j, t, CmdEvent::State(CmdState::Cancelled));
                self.event(i, t, CmdEvent::State(CmdState::Completed));
            }
            done => {
                self.say(t, Level::Warn, format!("CMD #{} TOO LATE: COMMAND #{} IS ALREADY {}", id, target, done.label()));
                self.event(i, t, CmdEvent::State(CmdState::Aborted(format!("TOO LATE, #{} {}", target, done.label()))));
            }
        }
    }

    fn deliver(&mut self, t: f64) {
        // a lost rover acknowledges nothing
        while self.link.up() && self.rover.dead.is_none() {
            let Some(&i) = self.inflight.front() else { break };
            if self.cmds[i].arrive > t {
                break;
            }
            self.inflight.pop_front();
            self.receive(i, t);
        }
    }

    // ---------------------------------------------------------------------------------------------
    // rover

    fn sensing_m(&self) -> f64 {
        (22.0 / (1.0 + 0.4 * (self.tau as f64 - 1.0).max(0.0))).clamp(7.0, 22.0)
    }

    fn drive(&mut self, dt: f64, t: f64) {
        // the queue is worked through in order: a gear change takes no time, a drive or a way out keeps the rover busy
        while self.exec.is_none() {
            let Some(i) = self.queue.pop_front() else { break };
            let id = self.cmds[i].id;
            match self.cmds[i].kind.clone() {
                CmdKind::Gear { low } => {
                    self.gear_low = low;
                    self.event(i, t, CmdEvent::State(CmdState::Completed));
                    let text = if low { "REDUCTOR ON: LOW RANGE, MORE CLIMB, AT MOST 5 KM/H, ONE WAYPOINT UP TO 1 KM AT A TIME" } else { "REDUCTOR OFF: NORMAL DRIVING" };
                    self.say(t, Level::Info, format!("CMD #{} {}", id, text));
                }
                CmdKind::Drive { wps, speed } => {
                    // the rover has crept a little since the operator picked the waypoint: a hundredth over is still the same leg
                    let (lon, lat) = self.ground.to_lonlat(self.rover.x, self.rover.y);
                    if self.gear_low && (wps.len() != 1 || dist_bearing(lon, lat, wps[0].0, wps[0].1).0 > LOW_RANGE_MAX_LEG_M * 1.01) {
                        let msg = "REDUCTOR MODE: ONE WAYPOINT UP TO 1 KM FROM THE ROVER".to_string();
                        self.say(t, Level::Alert, format!("CMD #{} ABORTED: {}", id, msg));
                        self.event(i, t, CmdEvent::State(CmdState::Aborted(msg)));
                        continue;
                    }
                    // a speed limit the operator sent after this drive (ids count in sending order) is newer than the drive's own
                    let overridden = self.cmds.iter().any(|c| matches!(c.kind, CmdKind::Speed(_)) && c.id > id && matches!(c.truth_state(), CmdState::Completed));
                    if !overridden {
                        self.speed_limit = speed;
                    }
                    self.start_exec(i, t);
                }
                CmdKind::Recover { plan: Some(_) } => self.start_exec(i, t),
                _ => {}
            }
        }
        let Some(ex) = self.exec else {
            self.rover.coast(dt);
            return;
        };
        let (n, wp, speed, low_range) = match &self.cmds[ex.cmd].kind {
            CmdKind::Drive { wps, .. } => (wps.len(), wps[ex.wp.min(wps.len() - 1)], self.speed_limit, self.gear_low),
            // a way out is driven at its own speed, and in the low range when it needs it, for this drive only
            CmdKind::Recover { plan: Some(p) } => (1, (p.lon, p.lat), p.speed, self.gear_low || p.low_range),
            _ => return,
        };
        let target = self.ground.to_xy(wp.0, wp.1);
        let sensing_m = self.sensing_m();
        let rtg_w = RTG_ELECTRIC_W * rtg_fraction(t - self.start_e);
        let ctx = DriveCtx { ground: &*self.ground, chaos: &self.chaos, rtg_w, sensing_m, low_range };
        let out = self.rover.drive_step(dt, target, speed, &ctx);
        match out {
            DriveOutcome::Driving => {}
            DriveOutcome::Arrived => {
                let id = self.cmds[ex.cmd].id;
                self.event(ex.cmd, t, CmdEvent::Reached(ex.wp + 1));
                self.say(t, Level::Info, format!("CMD #{} WAYPOINT {}/{} REACHED", id, ex.wp + 1, n));
                if ex.wp + 1 >= n {
                    self.event(ex.cmd, t, CmdEvent::State(CmdState::Completed));
                    self.say(t, Level::Info, format!("CMD #{} COMPLETED", id));
                    self.exec = None;
                } else {
                    self.exec = Some(Exec { cmd: ex.cmd, wp: ex.wp + 1 });
                }
            }
            DriveOutcome::Aborted(msg) => self.abort_exec(t, msg),
            DriveOutcome::Died(msg) => self.lose_rover(t, msg),
        }
        if self.rover.dead.is_none() {
            self.after_move(t);
        }
    }

    fn start_exec(&mut self, i: usize, t: f64) {
        self.exec = Some(Exec { cmd: i, wp: 0 });
        self.event(i, t, CmdEvent::State(CmdState::Executing));
        let id = self.cmds[i].id;
        self.say(t, Level::Info, format!("CMD #{} EXECUTING", id));
    }

    fn abort_exec(&mut self, t: f64, msg: String) {
        if let Some(ex) = self.exec.take() {
            let id = self.cmds[ex.cmd].id;
            self.event(ex.cmd, t, CmdEvent::State(CmdState::Aborted(msg.clone())));
            self.say(t, Level::Alert, format!("CMD #{} ABORTED: {}", id, msg));
        }
        for q in std::mem::take(&mut self.queue) {
            let id = self.cmds[q].id;
            self.event(q, t, CmdEvent::State(CmdState::Aborted(DROPPED_AFTER_FAULT.to_string())));
            self.say(t, Level::Warn, format!("CMD #{} DROPPED: ROVER IN SAFE MODE AFTER A FAULT", id));
        }
    }

    fn lose_rover(&mut self, t: f64, msg: String) {
        if let Some(ex) = self.exec.take() {
            self.event(ex.cmd, t, CmdEvent::State(CmdState::Aborted(msg.clone())));
        }
        for q in std::mem::take(&mut self.queue) {
            self.event(q, t, CmdEvent::State(CmdState::Aborted("ROVER LOST".to_string())));
        }
        // the news travels like any other: it reaches Earth when the link allows
        let known = self.stamp_now(t);
        self.push_log(Stamped { t, known, v: LogLine { level: Level::Alert, text: format!("ROVER LOST: {}", msg) } });
        self.game_over = Some(Stamped { t, known, v: msg });
    }

    /// Moves the map windows to the rover when it has wandered far from their centre, and looks for other machines nearby.
    fn after_move(&mut self, t: f64) {
        let centre = self.ground.centre();
        let (cx, cy) = self.ground.to_xy(centre.0, centre.1);
        if (self.rover.x - cx).hypot(self.rover.y - cy) > REBASE_M && !self.rebase_pending && t >= self.rebase_retry_t {
            let (lon, lat) = self.ground.to_lonlat(self.rover.x, self.rover.y);
            if self.async_rebase && !self.fast_forward {
                self.rebase_req = Some((lon, lat));
            } else {
                // the 5 m tiles of the ground the rover is on: what the new ground has besides them stays off the ground under it
                let have = self.ground.generator().map(|g| g.tiles.clone());
                match self.factory.as_ref().and_then(|f| f(lon, lat, self.ground.origin(), self.chaos, have.as_deref())) {
                    Some(g) => self.install_ground(g),
                    None => self.rebase_retry_t = t + 600.0,
                }
            }
        }
        if t - self.scan_t >= SCAN_PERIOD_S {
            self.scan_t = t;
            self.scan_objects(t);
        }
    }

    fn scan_objects(&mut self, t: f64) {
        let (lon, lat) = self.ground.to_lonlat(self.rover.x, self.rover.y);
        let cat = self.catalog.clone();
        // the bearings of the machines are true ones, the heading of the rover is one of the grid
        let grid_deg = self.ground.convergence(self.rover.x, self.rover.y) / DEG;
        let heading = wrap360(self.rover.heading / DEG + grid_deg);
        let near = cat.near(t, lon, lat, SIGHT_RANGE_M);
        // a machine the game started beside is exempt from the proximity stop only until the rover has driven away from it
        self.ignored.retain(|i| near.iter().any(|p| p.idx == *i && p.dist_m < START_EXEMPT_M));
        for p in near {
            let o = &cat.items[p.idx];
            if self.seen.insert(p.idx) {
                self.say(t, Level::Info, format!("VISUAL CONTACT: {} {} ({}) {:.0} M, BEARING {:03.0}°", o.kind.label(), o.name, o.agency, p.dist_m, wrap360(p.bearing - grid_deg)));
            }
            let close = p.dist_m < o.radius as f64 + 4.0 + 1.5 * self.rover.speed;
            let ahead = wrap180(p.bearing - heading).abs() < 100.0;
            if self.exec.is_some() && close && ahead && !self.ignored.contains(&p.idx) {
                self.rover.halt();
                self.abort_exec(t, format!("PROXIMITY ALERT: {} {:.0} M AHEAD - HALTED", o.name, p.dist_m));
            }
        }
    }

    // ---------------------------------------------------------------------------------------------
    // stepping

    /// One simulation step of `dt` seconds.
    fn step(&mut self, dt: f64) {
        let t = self.earth + dt;
        if t - self.link_t >= LINK_PERIOD_S {
            self.refresh_link(t, true);
        }
        let lag = crate::comms::lag_step(self.link.delay_s, self.lag_goal, dt);
        self.link.owlt_s += lag - self.link.delay_s;
        self.link.delay_s = lag;
        for o in &mut self.orbiters {
            o.step_lag(dt);
        }
        self.deliver(t);
        if !self.silent {
            self.drive(dt, t);
            self.move_mast(dt, t);
            self.record(t);
            if self.rover.dead.is_some() {
                self.silent = true;
            }
        }
        self.sample_orbiters(t);
        self.earth = t;
    }

    fn record(&mut self, t: f64) {
        if t - self.last_pose_t >= POSE_PERIOD_S || self.rover.dead.is_some() {
            self.last_pose_t = t;
            let rp = self.ring_point(t);
            self.ring.push_back(rp);
            while self.ring.len() > 2 && self.ring[1].pose.t < t - RING_KEEP_S {
                self.ring.pop_front();
            }
            let moved = match self.track.last() {
                Some(l) => dist_bearing(l.v.lon, l.v.lat, rp.pose.lon, rp.pose.lat).0,
                None => f64::INFINITY,
            };
            if moved >= TRACK_STEP_M {
                self.push_track(t, TrackPt { lon: rp.pose.lon, lat: rp.pose.lat, alt: rp.pose.alt });
            }
        }
        while self.next_sample_t <= t && !self.silent {
            let ts = self.next_sample_t;
            self.next_sample_t += SAMPLE_PERIOD;
            let rp = self.ring_point(ts);
            if let Some(r) = self.sample_reading(ts, &rp) {
                self.push_sample(ts, rover_values(&r, &rp));
                self.gas_jet(ts, &r.env);
            }
        }
    }

    /// Advances live play by `dt` real seconds (at most half a second is simulated per call), in fixed steps so that
    /// a game does not depend on the frame rate.
    pub fn update(&mut self, dt: f64) {
        if self.blackout.is_some() {
            return;
        }
        self.step_acc += dt.clamp(0.0, 0.5);
        while self.step_acc >= STEP_S - 1e-9 {
            self.step(STEP_S);
            self.step_acc = (self.step_acc - STEP_S).max(0.0);
        }
        self.check_blackout();
    }

    fn check_blackout(&mut self) {
        if self.game_over().is_some() || self.blackout.is_some() || !self.watch_rover {
            return;
        }
        let tv = self.view_time();
        let rp = self.ring_at(tv);
        if !rp.pose.link_up {
            let reason = self.link_at(tv, &rp.pose).map_or("NO SIGNAL", |l| if l.reason.is_empty() { "NO SIGNAL" } else { l.reason });
            self.blackout = Some(Blackout { from: tv, to: None, shown_s: 0.0, reason, skipped_s: 0.0 });
        }
    }

    /// Runs a blackout: the black screen counts real seconds while the simulation skips (in slices of at most
    /// `budget_s` real seconds per call) to the moment data flows again.
    pub fn blackout_tick(&mut self, real_dt: f64, budget_s: f64) {
        let Some(mut b) = self.blackout.take() else { return };
        b.shown_s += real_dt.max(0.0);
        if b.to.is_none() {
            let t0 = std::time::Instant::now();
            let e0 = self.earth;
            self.fast_forward = true;
            loop {
                let dt = if self.exec.is_some() || !self.queue.is_empty() || !self.inflight.is_empty() { FF_STEP_DRIVING_S } else { FF_STEP_IDLE_S };
                self.step(dt);
                let tv = self.view_time();
                if self.pose_at(tv).link_up || self.game_over().is_some() || b.skipped_s + (self.earth - e0) > self.ff_limit_s {
                    b.to = Some(tv);
                    break;
                }
                if t0.elapsed().as_secs_f64() >= budget_s {
                    break;
                }
            }
            self.fast_forward = false;
            b.skipped_s += self.earth - e0;
        }
        if !b.done() {
            self.blackout = Some(b);
        } else {
            // a gap cut at the limit may still be going on: no live picture in between
            self.check_blackout();
        }
    }

    /// Light time as it will be when a command sent now reaches the rover.
    pub fn uplink_s(&self) -> f64 {
        self.link.owlt_s
    }

    pub fn commands_len(&self) -> usize {
        self.cmds.len()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::comms::link_state;
    use crate::clock::*;
    use crate::comms::LinkKind;
    use crate::ground::FnGround;
    use crate::rover::SLOPE_DEFAULT_DEG;
    use std::path::PathBuf;

    pub fn astro() -> Option<Arc<Astro>> {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("data/spice");
        if !dir.join("de440s.bsp").exists() || !dir.join("mar099s.bsp").exists() {
            eprintln!("SKIP: SPICE kernels not downloaded");
            return None;
        }
        Some(Arc::new(Astro::open(&dir).unwrap_or_else(|e| panic!("the SPICE kernels in {} do not open: {}", dir.display(), e))))
    }

    pub fn flat_sim(a: &Arc<Astro>, lon: f64, lat: f64, unix: f64, chaos: Chaos) -> Sim {
        let ground: Arc<dyn Ground> = Arc::new(FnGround::flat(lon, lat, 0.0));
        let spec = StartSpec { lon, lat, unix, heading_deg: 0.0, max_slope_deg: SLOPE_DEFAULT_DEG, mast_m: 0.0 };
        Sim::new(a.clone(), Arc::new(Catalog::builtin()), ground, chaos, &spec).expect("sim")
    }

    /// A start (UTC) at or after `from` from which the direct link or the relay stays up for `minutes` minutes.
    pub fn linked_start(a: &Astro, lon: f64, lat: f64, from: f64, minutes: usize) -> f64 {
        let flat = |_az: f64| 0.0;
        let mut start = from;
        while !(0..minutes).all(|k| link_state(a, et_from_unix(start + k as f64 * 60.0), lon, lat, 0.0, 0.5, &flat).unwrap().up()) {
            start += 600.0;
            assert!(start < from + 4.0 * 86_400.0, "no window with a link");
        }
        start
    }

    /// First time at or after `from` (UTC) at which the direct link or relay changes state, scanning every 30 s.
    pub fn next_link_change(a: &Astro, lon: f64, lat: f64, from: f64, span_s: f64) -> Option<(f64, bool)> {
        let flat = |_az: f64| 0.0;
        let up_at = |t: f64| link_state(a, et_from_unix(t), lon, lat, 0.0, 0.5, &flat).unwrap().up();
        let first = up_at(from);
        let mut t = from;
        while t < from + span_s {
            t += 30.0;
            if up_at(t) != first {
                return Some((t, up_at(t)));
            }
        }
        None
    }

    #[test]
    fn commands_take_a_light_time_to_arrive_and_another_to_be_confirmed() {
        let Some(a) = astro() else { return };
        // find a start with the link up for the next hour
        let (lon, lat) = (77.0, 0.0);
        let mut start = unix_from_ymdhms(2021, 3, 10, 0, 0, 0.0);
        loop {
            let flat = |_az: f64| 0.0;
            let ok = (0..80).all(|k| link_state(&a, et_from_unix(start + k as f64 * 60.0), lon, lat, 0.0, 0.5, &flat).unwrap().up());
            let ok2 = (0..80).all(|k| link_state(&a, et_from_unix(start + 4000.0 + k as f64 * 60.0), lon, lat, 0.0, 0.5, &flat).unwrap().up());
            if ok && ok2 {
                break;
            }
            start += 600.0;
            assert!(start < unix_from_ymdhms(2021, 3, 14, 0, 0, 0.0), "no window found");
        }
        let mut sim = flat_sim(&a, lon, lat, start, Chaos::deterministic());
        assert!(sim.blackout().is_none());
        let owlt = sim.owlt();
        assert!(owlt > 600.0 && owlt < 900.0, "Earth-Mars light time in March 2021: {}", owlt);
        let (lon1, lat1) = destination(lon, lat, 0.0, 60.0);
        let id = sim.send_drive(vec![(lon1, lat1)], 5.0).unwrap();
        assert_eq!(id, 1);
        let sent = sim.earth_time();
        let state = |s: &Sim| s.cmds[0].state_at(s.earth_time()).clone();
        let moved = |s: &Sim| dist_bearing(lon, lat, s.view_pose().lon, s.view_pose().lat).0;
        let mut checked = [false; 4];
        while sim.earth_time() < sent + 2.0 * owlt + 120.0 {
            sim.update(0.5);
            let e = sim.earth_time() - sent;
            if e < owlt - 1.0 {
                assert_eq!(state(&sim), CmdState::InFlight);
                assert!(sim.rover().odometer == 0.0);
                checked[0] = true;
            } else if e > owlt + 30.0 && e < 2.0 * owlt - 5.0 {
                // the rover is already driving, but nothing of it has reached Earth
                assert_eq!(state(&sim), CmdState::InFlight, "no news before the round trip is over (e={})", e);
                assert!(sim.rover().odometer > 1.0);
                assert!(moved(&sim) < 0.5, "the operator still sees the rover at the start");
                checked[1] = true;
            } else if e > 2.0 * owlt + 3.0 && e < 2.0 * owlt + 6.0 {
                assert!(matches!(state(&sim), CmdState::Executing | CmdState::Received), "{:?}", state(&sim));
                checked[2] = true;
            }
        }
        assert!(checked[0] && checked[1] && checked[2]);
        // the rover drove 60 m; the operator sees the arrival one light time after it happened
        assert_eq!(sim.cmds[0].truth_state(), &CmdState::Completed);
        let done_t = sim.cmds[0].events.iter().find(|e| e.v == CmdEvent::State(CmdState::Completed)).unwrap();
        assert!((done_t.known - done_t.t - owlt).abs() < 5.0);
        assert!(done_t.t - sent > owlt + 60.0 / MAX_SPEED_MS && done_t.t - sent < owlt + 60.0, "{}", done_t.t - sent);
        assert_eq!(sim.cmds[0].reached_at(sim.earth_time()), if sim.earth_time() >= done_t.known { 1 } else { 0 });
        assert!(sim.rover().odometer > 55.0 && sim.rover().odometer < 75.0);
    }

    #[test]
    fn the_operator_view_lags_by_the_light_time_and_history_is_dense() {
        let Some(a) = astro() else { return };
        let start = unix_from_ymdhms(2021, 3, 10, 10, 0, 0.0);
        let sim = flat_sim(&a, 77.0, 0.0, start, Chaos::deterministic());
        assert!((sim.view_time() - (start - sim.owlt())).abs() < 1e-6);
        // two hours of sensor history before the start, one sample per 10 s, all but the newest minutes already known
        let h = &sim.history;
        assert!(h.len() >= 720, "{}", h.len());
        for w in h.windows(2) {
            assert!((w[1].t - w[0].t - SAMPLE_PERIOD).abs() < 1e-6);
        }
        let vis = sim.history_visible();
        assert!(vis.last().unwrap().t <= start - sim.owlt() + 1e-6);
        assert!(vis.len() + 100 > h.len() - ((sim.owlt() / 10.0) as usize + 5), "{} {}", vis.len(), h.len());
        let r = sim.reading_at_view().unwrap();
        assert!((r.t - sim.view_time()).abs() < 1e-9);
        assert!((r.link.owlt_s - sim.owlt()).abs() < 5.0);
        assert!(r.env.pressure_pa > 300.0 && r.env.pressure_pa < 1300.0);
    }

    /// The moment Earth sets behind the horizon (no relay at 45 degrees), within a sol of 2021-03-10.
    fn earth_sets(a: &Astro, lon: f64, lat: f64) -> f64 {
        let from = unix_from_ymdhms(2021, 3, 10, 0, 0, 0.0);
        let mut found = None;
        let mut t = from;
        while found.is_none() && t < from + 86_400.0 {
            if let Some((tc, up)) = next_link_change(a, lon, lat, t, 7200.0) {
                if !up {
                    found = Some(tc);
                }
                t = tc + 60.0;
            } else {
                t += 7200.0;
            }
        }
        found.expect("Earth sets within a sol")
    }

    #[test]
    fn a_command_held_by_a_blackout_is_received_when_the_link_returns() {
        let Some(a) = astro() else { return };
        let (lon, lat) = (77.0, 45.0);
        let set = earth_sets(&a, lon, lat);
        let probe = flat_sim(&a, lon, lat, set - 300.0, Chaos::deterministic());
        let owlt = probe.owlt();
        // sent a minute before the operator learns that the link is gone, it reaches a rover that cannot hear it
        let mut sim = flat_sim(&a, lon, lat, set + owlt - 60.0, Chaos::deterministic());
        let id = sim.send_speed(2.0).unwrap();
        let idx = sim.cmds.len() - 1;
        let planned = sim.cmds[idx].arrive;
        assert_eq!(sim.cmds[idx].id, id);
        let mut real = 0.0;
        while sim.cmds[idx].truth_state() == &CmdState::InFlight {
            if sim.blackout().is_some() {
                sim.blackout_tick(1.0, 0.05);
                real += 1.0;
            } else {
                sim.update(0.5);
            }
            assert!(real < 400.0, "the command was never received");
        }
        let ev = sim.cmds[idx].events.iter().find(|e| e.v == CmdEvent::State(CmdState::Received)).unwrap().clone();
        assert!(ev.t > planned + 3600.0, "it waited for the link: planned {} received {}", planned, ev.t);
        // the news takes a light time to reach Earth; the table then shows when the rover really received it
        assert!((ev.known - ev.t - owlt).abs() < 5.0);
        assert_eq!(sim.cmds[idx].received_at(ev.known - 1.0), None);
        assert_eq!(sim.cmds[idx].received_at(ev.known + 1.0), Some(ev.t));
    }

    #[test]
    fn a_blackout_skips_the_gap_and_backfills_the_sensor_history() {
        let Some(a) = astro() else { return };
        let (lon, lat) = (77.0, 45.0);
        let set = earth_sets(&a, lon, lat);
        // start so that the link drops a little after the operator's view time reaches it
        let probe = flat_sim(&a, lon, lat, set - 300.0, Chaos::deterministic());
        let owlt = probe.owlt();
        let mut sim = flat_sim(&a, lon, lat, set + owlt - 120.0, Chaos::deterministic());
        assert!(sim.blackout().is_none());
        let e_before = sim.earth_time();
        let mut guard = 0;
        while sim.blackout().is_none() {
            sim.update(0.5);
            guard += 1;
            assert!(guard < 2000, "the blackout never began");
        }
        let b = sim.blackout().unwrap().clone();
        assert!((b.from - set).abs() < 60.0, "gap starts at the set time: {} vs {}", b.from, set);
        assert!(sim.send_stop().is_err(), "no uplink during a blackout");
        // commands, uplink and everything else wait; the black screen counts real seconds
        // (a generous budget per tick: how many ticks the skip takes must not depend on how busy the machine is)
        let mut real = 0.0;
        while sim.blackout().is_some() {
            sim.blackout_tick(1.0, 30.0);
            real += 1.0;
            assert!(real < 200.0, "blackout never ended");
        }
        assert!((59.0..=62.0).contains(&real), "a long gap shows about a minute of black: {}", real);
        let skipped = sim.earth_time() - e_before;
        assert!(skipped > 3.0 * 3600.0, "a long gap of hours was skipped: {} s", skipped);
        assert!(sim.pose_at(sim.view_time()).link_up, "live again");
        assert!(sim.blackout().is_none());
        // sensor history is gap free and the part recorded during the blackout is now visible
        let vis = sim.history_visible();
        let during: Vec<_> = vis.iter().filter(|s| s.t > b.from + 60.0 && s.t < b.from + 3.0 * 3600.0).collect();
        assert!(during.len() > 1000, "stored data of the blackout has arrived: {}", during.len());
        for w in sim.history.windows(2) {
            assert!((w[1].t - w[0].t - SAMPLE_PERIOD).abs() < 1e-6, "hole in the history at {}", w[0].t);
        }
        // the messages tell about it
        assert!(sim.log_recent(20).iter().any(|l| l.v.text.contains("LINK RESTORED")));
        assert!(sim.send_stop().is_ok(), "uplink works again");
    }

    #[test]
    fn a_blackout_cut_at_its_limit_goes_straight_into_the_next_stretch() {
        let Some(a) = astro() else { return };
        let (lon, lat) = (77.0, 45.0);
        let set = earth_sets(&a, lon, lat);
        let probe = flat_sim(&a, lon, lat, set - 300.0, Chaos::deterministic());
        let mut sim = flat_sim(&a, lon, lat, set + probe.owlt() - 120.0, Chaos::deterministic());
        // a gap of hours, skipped half an hour at a time
        sim.ff_limit_s = 1800.0;
        let mut guard = 0;
        while sim.blackout().is_none() {
            sim.update(0.5);
            guard += 1;
            assert!(guard < 2000, "the blackout never began");
        }
        let first = sim.blackout().unwrap().from;
        sim.blackout_tick(61.0, 30.0);
        let next = sim.blackout().expect("the gap goes on: not a live picture in between").clone();
        assert!(next.from > first + 1000.0 && next.to.is_none(), "the next stretch begins where the last one ended: {} then {}", first, next.from);
        assert!(!sim.pose_at(sim.view_time()).link_up);
        // the stretches follow each other until the link is back
        let mut slices = 1;
        while sim.blackout().is_some() {
            sim.blackout_tick(61.0, 30.0);
            slices += 1;
            assert!(slices < 100, "the blackout never ended");
        }
        assert!(slices > 4, "a gap of hours takes several stretches: {}", slices);
        assert!(sim.pose_at(sim.view_time()).link_up, "live again");
    }

    /// The first moment (UTC, in 30 s steps over three sols from 2021-03-10) at which the link of a place passes from one way to another.
    pub fn link_passes(a: &Astro, lon: f64, lat: f64, from: LinkKind, to: LinkKind) -> Option<f64> {
        let flat = |_az: f64| 0.0;
        let kind = |t: f64| link_state(a, et_from_unix(t), lon, lat, 0.0, 0.5, &flat).unwrap().kind;
        let t0 = unix_from_ymdhms(2021, 3, 10, 0, 0, 0.0);
        (1..3 * 88_775 / 30).map(|k| t0 + k as f64 * 30.0).find(|t| kind(t - 30.0) == from && kind(*t) == to)
    }

    #[test]
    fn the_delay_of_the_polar_relay_comes_and_goes_slowly_so_that_the_view_of_the_rover_does_not_jump() {
        let Some(a) = astro() else { return };
        let (lon, lat) = (77.0, 45.0);
        let goal = |k: LinkKind| if k == LinkKind::Relay2 { crate::comms::RELAY2_DELAY_S } else { 0.0 };
        for (from, to) in [(LinkKind::Direct, LinkKind::Relay2), (LinkKind::Relay2, LinkKind::Direct)] {
            let change = link_passes(&a, lon, lat, from, to).unwrap_or_else(|| panic!("no change from {:?} to {:?} in three sols", from, to));
            let mut sim = flat_sim(&a, lon, lat, change - 30.0, Chaos::deterministic());
            assert_eq!((sim.link.kind, sim.link.delay_s), (from, goal(from)), "the game begins with the full delay of the way it begins on");
            let light = sim.owlt() - goal(from);
            let (mut view, mut lag, mut steps_of_lag) = (sim.view_time(), sim.link.delay_s, 0);
            while sim.earth_time() < change + 40.0 {
                let e = sim.earth_time();
                sim.update(0.5);
                assert!(sim.blackout().is_none(), "the link stays up all along");
                let dt = sim.earth_time() - e;
                assert!((sim.link.delay_s - lag).abs() <= 0.25 * dt + 1e-4, "{:?} -> {:?}: the delay went from {} to {} in {} s", from, to, lag, sim.link.delay_s, dt);
                // the way through the satellite is longer than the straight one (up to 0.2 s of light), which is no ramp
                assert!(sim.view_time() > view + 0.7 * dt - 0.2, "the view went from {} to {}", view, sim.view_time());
                steps_of_lag += (sim.link.delay_s != lag) as u32;
                (view, lag) = (sim.view_time(), sim.link.delay_s);
            }
            assert!(steps_of_lag > 20, "{:?} -> {:?}: the delay took {} steps to change", from, to, steps_of_lag);
            assert_eq!((sim.link.kind, sim.link.delay_s), (to, goal(to)), "it has come all the way after 40 s");
            assert!((sim.owlt() - goal(to) - light).abs() < 0.3, "the light time and the delay: {} - {} against {}", sim.owlt(), goal(to), light);
        }
    }

    #[test]
    fn stop_cancel_and_speed_commands_work_after_their_light_time() {
        let Some(a) = astro() else { return };
        let (lon, lat) = (77.0, 0.0);
        let mut start = unix_from_ymdhms(2021, 3, 10, 0, 0, 0.0);
        loop {
            let flat = |_az: f64| 0.0;
            if (0..90).all(|k| link_state(&a, et_from_unix(start + k as f64 * 60.0), lon, lat, 0.0, 0.5, &flat).unwrap().up()) {
                break;
            }
            start += 600.0;
        }
        let mut sim = flat_sim(&a, lon, lat, start, Chaos::deterministic());
        let owlt = sim.owlt();
        let far = destination(lon, lat, 0.0, 15_000.0);
        let near = destination(lon, lat, 90.0, 100.0);
        let c1 = sim.send_drive(vec![far], 5.0).unwrap();
        let c2 = sim.send_drive(vec![near], 5.0).unwrap();
        assert_eq!((c1, c2), (1, 2));
        // run until the first command is executing, then cancel the second (queued) and the first (running)
        while sim.cmds[0].truth_state() != &CmdState::Executing {
            sim.update(0.5);
        }
        let c3 = sim.send_cancel(c2).unwrap();
        for _ in 0..(3 * 8) {
            sim.update(0.5);
        }
        let c4 = sim.send_cancel(c1).unwrap();
        assert!(sim.send_cancel(99).is_err());
        let before = sim.rover().odometer;
        let sent = sim.earth_time();
        while sim.earth_time() < sent + owlt - 2.0 {
            sim.update(0.5);
        }
        assert_eq!(sim.cmds[2].truth_state(), &CmdState::Completed, "the first cancel (queued command) has arrived");
        assert_eq!(sim.cmds[1].truth_state(), &CmdState::Cancelled);
        assert_eq!(sim.cmds[0].truth_state(), &CmdState::Executing);
        assert!(sim.rover().odometer > before + 20.0);
        while sim.earth_time() < sent + owlt + 4.0 {
            sim.update(0.5);
        }
        assert_eq!(sim.cmds[0].truth_state(), &CmdState::Cancelled);
        assert_eq!(sim.cmds[3].truth_state(), &CmdState::Completed);
        assert!(sim.rover().speed < 5.0);
        let od = sim.rover().odometer;
        for _ in 0..60 {
            sim.update(0.5);
        }
        assert!(sim.rover().odometer < od + 12.0, "the rover came to a halt");
        // a cancel that is too late is refused
        let late = sim.send_cancel(c1).unwrap();
        let t = sim.earth_time();
        while sim.earth_time() < t + owlt + 3.0 {
            sim.update(0.5);
        }
        let l = sim.cmds.iter().find(|c| c.id == late).unwrap();
        assert!(matches!(l.truth_state(), CmdState::Aborted(m) if m.contains("TOO LATE")), "{:?}", l.truth_state());
        // speed command
        let sp = sim.send_speed(2.0).unwrap();
        let t = sim.earth_time();
        while sim.earth_time() < t + owlt + 3.0 {
            sim.update(0.5);
        }
        assert_eq!(sim.cmds.iter().find(|c| c.id == sp).unwrap().truth_state(), &CmdState::Completed);
        assert!((sim.speed_limit - 2.0).abs() < 1e-9);
        assert_eq!((c3, c4), (3, 4));
        assert!(sim.send_drive(vec![], 5.0).is_err());
        assert!(sim.send_drive(vec![near; 11], 5.0).is_err());
        assert!(sim.send_drive(vec![near; 10], 5.0).is_ok());
    }

    #[test]
    fn a_fatal_fall_is_known_on_earth_one_light_time_later() {
        let Some(a) = astro() else { return };
        let (lon, lat) = (77.0, 0.0);
        let mut start = unix_from_ymdhms(2021, 3, 10, 0, 0, 0.0);
        loop {
            let flat = |_az: f64| 0.0;
            if (0..90).all(|k| link_state(&a, et_from_unix(start + k as f64 * 60.0), lon, lat, 0.0, 0.5, &flat).unwrap().up()) {
                break;
            }
            start += 600.0;
        }
        // a 40 m deep hole that perception misses with randomness 2 at some seed; find one
        let mut lost = None;
        for seed in 0..60u64 {
            let ground: Arc<dyn Ground> = Arc::new(FnGround::new(lon, lat, |_, y| if y > 60.0 { -40.0 } else { 0.0 }));
            let spec = StartSpec { lon, lat, unix: start, heading_deg: 0.0, max_slope_deg: SLOPE_DEFAULT_DEG, mast_m: 0.0 };
            let mut sim = Sim::new(a.clone(), Arc::new(Catalog::builtin()), ground, Chaos::new(2.0, seed), &spec).unwrap();
            let far = sim.ground().to_lonlat(0.0, 200.0);
            sim.send_drive(vec![far], 4.0).unwrap();
            let owlt = sim.owlt();
            let e0 = sim.earth_time();
            for _ in 0..((owlt * 2.0 + 200.0) * 2.0) as usize {
                sim.update(0.5);
            }
            if sim.rover().dead.is_some() {
                lost = Some((sim, owlt, e0));
                break;
            }
        }
        let (mut sim, owlt, e0) = lost.expect("some seed misses the hole at level 2");
        let g = sim.game_over.clone().unwrap();
        assert!((g.known - g.t - owlt).abs() < 5.0);
        // not visible before the light arrives: wind the clock back by checking at known - 1
        let keep = sim.earth;
        sim.earth = g.known - 1.0;
        assert!(sim.game_over().is_none());
        sim.earth = g.known + 1.0;
        assert!(sim.game_over().is_some());
        sim.earth = keep;
        assert!(sim.send_stop().is_err() || sim.game_over().is_none());
        assert!(g.t > e0 + owlt);
        // the telemetry ends with the loss
        let last = sim.history.last().unwrap().t;
        assert!(last <= g.t + 10.0, "no samples after the rover is lost: {} {}", last, g.t);
    }

    #[test]
    fn a_speed_limit_sent_after_a_queued_drive_is_not_undone_when_that_drive_starts() {
        let Some(a) = astro() else { return };
        let (lon, lat) = (77.0, 0.0);
        let start = linked_start(&a, lon, lat, unix_from_ymdhms(2021, 3, 10, 0, 0, 0.0), 120);
        let mut sim = flat_sim(&a, lon, lat, start, Chaos::deterministic());
        sim.send_drive(vec![destination(lon, lat, 0.0, 3000.0)], 4.0).unwrap();
        sim.send_drive(vec![destination(lon, lat, 90.0, 3000.0)], 4.0).unwrap();
        sim.send_speed(1.0).unwrap();
        let owlt = sim.owlt();
        let t = sim.earth_time();
        while sim.earth_time() < t + owlt + 20.0 {
            sim.update(0.5);
        }
        assert_eq!(sim.cmds[0].truth_state(), &CmdState::Executing);
        assert_eq!(sim.cmds[1].truth_state(), &CmdState::Received);
        assert!((sim.speed_limit - 1.0).abs() < 1e-9, "the speed limit {}", sim.speed_limit);
        // the first drive is cancelled: the second starts, with the newer, slower limit
        sim.send_cancel(1).unwrap();
        let t = sim.earth_time();
        while sim.earth_time() < t + owlt + 20.0 {
            sim.update(0.5);
        }
        assert_eq!(sim.cmds[0].truth_state(), &CmdState::Cancelled);
        assert_eq!(sim.cmds[1].truth_state(), &CmdState::Executing);
        assert!((sim.speed_limit - 1.0).abs() < 1e-9, "the older drive's 4 m/s came back: {}", sim.speed_limit);
        assert!(sim.rover().speed < 1.05);
    }

    /// A sim on a ground of the test's own, whose rover climbs `max_slope` degrees on loose sand.
    pub fn sim_on(a: &Arc<Astro>, ground: FnGround, lon: f64, lat: f64, unix: f64, max_slope: f64) -> Sim {
        let spec = StartSpec { lon, lat, unix, heading_deg: 0.0, max_slope_deg: max_slope, mast_m: 0.0 };
        Sim::new(a.clone(), Arc::new(Catalog::builtin()), Arc::new(ground), Chaos::deterministic(), &spec).expect("sim")
    }

    pub fn run_for(sim: &mut Sim, seconds: f64) {
        let end = sim.earth_time() + seconds;
        while sim.earth_time() < end {
            sim.update(0.5);
        }
    }

    pub fn logged(sim: &Sim, what: &str) -> bool {
        sim.log.iter().any(|l| l.v.text.contains(what))
    }

    /// Like `linked_start`, for a ground whose own horizon hides the sky: the link has to clear it.
    pub fn linked_start_on(a: &Astro, g: &FnGround, lon: f64, lat: f64, from: f64, minutes: usize) -> f64 {
        let (x, y) = g.to_xy(lon, lat);
        let mask = HorizonMask::build(g, x, y);
        let mut start = from;
        while !(0..minutes).all(|k| link_state(a, et_from_unix(start + k as f64 * 60.0), lon, lat, 0.0, 0.5, &|az| mask.at(az)).unwrap().up()) {
            start += 600.0;
            assert!(start < from + 4.0 * 86_400.0, "no window with a link");
        }
        start
    }

    #[test]
    fn the_console_lets_the_reductor_drive_one_waypoint_up_to_a_kilometre_at_five_km_h() {
        let Some(a) = astro() else { return };
        let (lon, lat) = (77.0, 0.0);
        let start = linked_start(&a, lon, lat, unix_from_ymdhms(2021, 3, 10, 0, 0, 0.0), 120);
        let mut sim = flat_sim(&a, lon, lat, start, Chaos::deterministic());
        let (near, near2, far) = (destination(lon, lat, 90.0, 800.0), destination(lon, lat, 90.0, 900.0), destination(lon, lat, 90.0, 1500.0));
        assert!(!sim.gear_commanded() && !sim.gear_known(sim.earth_time()), "the normal gear to begin with");
        let first = sim.send_drive(vec![near, far], 6.0).unwrap();
        assert_eq!(first, 1, "in the normal gear any route goes");
        let g = sim.send_gear(true).unwrap();
        assert!(sim.gear_commanded(), "from the moment it is sent the console plans for the reductor");
        assert!(!sim.gear_known(sim.earth_time()), "but Earth does not know that the rover is in it");
        assert!(sim.send_drive(vec![near, near2], 3.0).unwrap_err().contains("ONE WAYPOINT"));
        assert!(sim.send_drive(vec![far], 3.0).unwrap_err().contains("AT MOST 1 KM"));
        let d = sim.send_drive(vec![near], 6.0).unwrap();
        let sped = sim.cmds.iter().find(|c| c.id == d).map(|c| c.kind.clone());
        assert!(matches!(sped, Some(CmdKind::Drive { speed, .. }) if (speed - LOW_RANGE_SPEED_MS).abs() < 1e-9), "{:?}: 6 m/s asked, 5 km/h is the most", sped);
        // leaving the reductor restores the rules
        let off = sim.send_gear(false).unwrap();
        assert!(!sim.gear_commanded());
        assert!(sim.send_drive(vec![near, far], 6.0).is_ok());
        assert_eq!((g, d, off), (2, 3, 4), "refused commands take no number");
    }

    #[test]
    fn the_reductor_command_is_queued_like_a_drive_and_slows_the_rover_down() {
        let Some(a) = astro() else { return };
        let (lon, lat) = (77.0, 0.0);
        let start = linked_start(&a, lon, lat, unix_from_ymdhms(2021, 3, 10, 0, 0, 0.0), 120);
        let mut sim = flat_sim(&a, lon, lat, start, Chaos::deterministic());
        let owlt = sim.owlt();
        // behind a long drive it waits for the rover to be idle
        sim.send_drive(vec![destination(lon, lat, 0.0, 15_000.0)], 4.0).unwrap();
        let g = sim.send_gear(true).unwrap();
        run_for(&mut sim, owlt + 40.0);
        assert_eq!(sim.cmds[0].truth_state(), &CmdState::Executing);
        assert_eq!(sim.cmds[1].truth_state(), &CmdState::Received, "queued");
        assert!(!sim.gear_low && sim.gear_commanded());
        sim.send_cancel(1).unwrap();
        run_for(&mut sim, owlt + 10.0);
        assert_eq!(sim.cmds[0].truth_state(), &CmdState::Cancelled);
        assert_eq!(sim.cmds[1].truth_state(), &CmdState::Completed);
        assert!(sim.gear_low, "the drive is cancelled: the reductor goes on");
        assert!(logged(&sim, &format!("CMD #{} REDUCTOR ON", g)));
        // the rover is in the low range, and Earth learns of it one light time later
        assert!(!sim.gear_known(sim.earth_time()));
        run_for(&mut sim, owlt + 10.0);
        assert!(sim.gear_known(sim.earth_time()));
        // a drive in the low range: five times slower at the most
        let t0 = sim.rover().odometer;
        let p = sim.view_pose();
        let near = destination(p.lon, p.lat, 90.0, 300.0);
        sim.send_drive(vec![near], 6.0).unwrap();
        let (mut vmax, end) = (0.0f64, sim.earth_time() + owlt + 330.0);
        while sim.earth_time() < end {
            sim.update(0.5);
            vmax = vmax.max(sim.rover().speed);
        }
        assert!(vmax > 0.5 && vmax <= LOW_RANGE_SPEED_MS + 1e-6, "{}", vmax);
        assert_eq!(sim.cmds.last().unwrap().truth_state(), &CmdState::Completed, "{} m driven", sim.rover().odometer - t0);
        // and back to normal driving
        sim.send_gear(false).unwrap();
        run_for(&mut sim, owlt + 10.0);
        assert!(!sim.gear_low && !sim.gear_commanded());
        assert!(logged(&sim, "REDUCTOR OFF: NORMAL DRIVING"));
        sim.send_drive(vec![destination(lon, lat, 90.0, 3000.0), destination(lon, lat, 90.0, 6000.0)], 6.0).unwrap();
        let end = sim.earth_time() + owlt + 60.0;
        let mut vmax = 0.0f64;
        while sim.earth_time() < end {
            sim.update(0.5);
            vmax = vmax.max(sim.rover().speed);
        }
        assert!(vmax > 3.0, "the normal gear is the full speed again: {}", vmax);
    }

    #[test]
    fn a_drive_that_starts_in_the_low_range_with_more_than_the_rule_allows_is_refused_by_the_rover_alone() {
        let Some(a) = astro() else { return };
        let (lon, lat) = (77.0, 0.0);
        let start = linked_start(&a, lon, lat, unix_from_ymdhms(2021, 3, 10, 0, 0, 0.0), 120);
        let mut sim = flat_sim(&a, lon, lat, start, Chaos::deterministic());
        sim.gear_low = true;
        let (near, near2) = (destination(lon, lat, 90.0, 400.0), destination(lon, lat, 90.0, 500.0));
        // the console would not send these: the rover does not trust it
        sim.send(CmdKind::Drive { wps: vec![near, near2], speed: 3.0 }).unwrap();
        sim.send(CmdKind::Drive { wps: vec![destination(lon, lat, 90.0, 1500.0)], speed: 3.0 }).unwrap();
        sim.send(CmdKind::Drive { wps: vec![destination(lon, lat, 90.0, 1005.0)], speed: 3.0 }).unwrap();
        let owlt = sim.owlt();
        run_for(&mut sim, owlt + 20.0);
        assert!(matches!(sim.cmds[0].truth_state(), CmdState::Aborted(m) if m.contains("REDUCTOR MODE")), "{:?}", sim.cmds[0].truth_state());
        assert!(matches!(sim.cmds[1].truth_state(), CmdState::Aborted(m) if m.contains("ONE WAYPOINT UP TO 1 KM")), "{:?}", sim.cmds[1].truth_state());
        assert_eq!(sim.cmds[2].truth_state(), &CmdState::Executing, "a leg a hundredth over the kilometre is the same leg: the rover moved a little");
        assert!(logged(&sim, "ABORTED: REDUCTOR MODE"));
        assert!(sim.rover().speed <= LOW_RANGE_SPEED_MS + 1e-6);
    }

    #[test]
    fn a_recovery_gets_a_trapped_rover_out_and_earth_learns_of_the_plan_a_light_time_later() {
        let Some(a) = astro() else { return };
        let (lon, lat) = (77.0, 0.0);
        // a pit with steep walls, 8 m deep: the rover climbs 4 degrees on sand, 14 on this regolith, 24 in the low range
        let pit = || FnGround::new(lon, lat, |x, y| ((x.hypot(y) - 10.0).max(0.0) * 0.364).min(8.0) as f32);
        let start = linked_start_on(&a, &pit(), lon, lat, unix_from_ymdhms(2021, 3, 10, 0, 0, 0.0), 150);
        let mut sim = sim_on(&a, pit(), lon, lat, start, 4.0);
        let owlt = sim.owlt();
        sim.send_drive(vec![destination(lon, lat, 0.0, 2000.0)], 4.0).unwrap();
        run_for(&mut sim, 2.0 * owlt + 150.0);
        assert!(sim.slope_fault_known(), "the wall stopped the rover and Earth knows: {:?}", sim.cmds[0].state_at(sim.earth_time()));
        let before = sim.speed_limit;
        let r = sim.send_recover().unwrap();
        assert!(!sim.slope_fault_known(), "sent: the question is answered");
        assert!(matches!(sim.cmds.last().unwrap().kind, CmdKind::Recover { plan: None }));
        assert!(sim.cmds.last().unwrap().route_at(sim.earth_time()).is_empty(), "no plan yet");
        run_for(&mut sim, owlt + 5.0);
        let c = sim.cmds.iter().find(|c| c.id == r).unwrap().clone();
        let CmdKind::Recover { plan: Some(plan) } = c.kind else { panic!("the rover has made its plan: {:?}", c.kind) };
        assert!(plan.low_range && plan.speed <= LOW_RANGE_SPEED_MS, "{:?}", plan);
        assert!(!sim.gear_low, "the low range of a way out is for that drive only");
        assert_eq!(c.truth_state(), &CmdState::Executing);
        assert_eq!(c.state_at(sim.earth_time()), &CmdState::InFlight, "Earth has not heard yet");
        assert!(c.route_at(sim.earth_time()).is_empty(), "so the plan is not on the map yet");
        assert!(logged(&sim, "PLAN:") && logged(&sim, "IN THE LOW RANGE"));
        run_for(&mut sim, owlt + 5.0);
        let c = sim.cmds.iter().find(|c| c.id == r).unwrap().clone();
        assert_eq!(c.route_at(sim.earth_time()), vec![(plan.lon, plan.lat)], "now Earth knows that the rover is under way");
        run_for(&mut sim, 240.0);
        let c = sim.cmds.iter().find(|c| c.id == r).unwrap();
        assert_eq!(c.truth_state(), &CmdState::Completed, "{:?} at ({:.1}, {:.1})", c.truth_state(), sim.rover().x, sim.rover().y);
        let out = sim.rover().x.hypot(sim.rover().y);
        assert!(out > 20.0 && out < 1000.0, "the rover left the pit: {} m from where it was", out);
        assert!(sim.rover().dead.is_none() && !sim.gear_low);
        assert_eq!(sim.speed_limit, before, "the speed limit of the operator is not touched by the way out");
        assert!(logged(&sim, "COMPLETED"));
    }

    #[test]
    fn a_recovery_cancels_what_the_rover_does_and_what_waits_for_it() {
        let Some(a) = astro() else { return };
        let (lon, lat) = (77.0, 0.0);
        let start = linked_start(&a, lon, lat, unix_from_ymdhms(2021, 3, 10, 0, 0, 0.0), 120);
        let mut sim = flat_sim(&a, lon, lat, start, Chaos::deterministic());
        let owlt = sim.owlt();
        sim.send_drive(vec![destination(lon, lat, 0.0, 15_000.0)], 4.0).unwrap();
        run_for(&mut sim, owlt + 20.0);
        assert_eq!(sim.cmds[0].truth_state(), &CmdState::Executing);
        sim.send_drive(vec![destination(lon, lat, 90.0, 3000.0)], 4.0).unwrap();
        let r = sim.send_recover().unwrap();
        run_for(&mut sim, owlt + 3.0);
        assert_eq!(sim.cmds[0].truth_state(), &CmdState::Cancelled, "the drive that was running");
        assert_eq!(sim.cmds[1].truth_state(), &CmdState::Cancelled, "the drive that waited");
        assert!(logged(&sim, "CANCELLED: RECOVER"));
        let c = sim.cmds.iter().find(|c| c.id == r).unwrap();
        let CmdKind::Recover { plan: Some(plan) } = c.kind else { panic!("{:?}", c.kind) };
        assert!(!plan.low_range && plan.speed > 1.0, "level ground is no trouble: {:?}", plan);
        let (x, y) = (sim.rover().x, sim.rover().y);
        run_for(&mut sim, 90.0);
        assert_eq!(sim.cmds.iter().find(|c| c.id == r).unwrap().truth_state(), &CmdState::Completed);
        assert!((sim.rover().x - x).hypot(sim.rover().y - y) > 15.0, "and it went to the planned place");
    }

    #[test]
    fn a_recovery_where_there_is_no_way_out_says_so_and_asks_for_no_more_recovery() {
        let Some(a) = astro() else { return };
        let (lon, lat) = (77.0, 0.0);
        // a ring of ledges 1.2 m high round the rover: no gear climbs them
        let ledge = || FnGround::new(lon, lat, |x, y| if x.hypot(y) > 8.0 { 1.2 } else { 0.0 });
        let start = linked_start_on(&a, &ledge(), lon, lat, unix_from_ymdhms(2021, 3, 10, 0, 0, 0.0), 60);
        let mut sim = sim_on(&a, ledge(), lon, lat, start, 14.0);
        let owlt = sim.owlt();
        let r = sim.send_recover().unwrap();
        run_for(&mut sim, owlt + 5.0);
        let c = sim.cmds.iter().find(|c| c.id == r).unwrap();
        assert!(matches!(c.truth_state(), CmdState::Aborted(m) if m.contains("NO WAY OUT")), "{:?}", c.truth_state());
        assert!(sim.exec.is_none() && sim.queue.is_empty());
        assert!(logged(&sim, "ABORTED: NO WAY OUT"));
        run_for(&mut sim, owlt + 5.0);
        assert!(!sim.slope_fault_known(), "it was not a slope that stopped the rover: the button does not come back");
    }

    #[test]
    fn the_recover_button_comes_when_earth_knows_that_a_slope_stopped_the_rover_and_goes_when_something_is_sent() {
        let Some(a) = astro() else { return };
        let (lon, lat) = (77.0, 0.0);
        let t = 30.0f64.to_radians().tan();
        let slope = move || FnGround::new(lon, lat, move |_, y| ((y - 30.0).max(0.0) * t) as f32).with_sand(|_, _| true);
        let start = linked_start_on(&a, &slope(), lon, lat, unix_from_ymdhms(2021, 3, 10, 0, 0, 0.0), 120);
        let mut sim = sim_on(&a, slope(), lon, lat, start, 14.0);
        let owlt = sim.owlt();
        assert!(!sim.slope_fault_known());
        sim.send_drive(vec![destination(lon, lat, 0.0, 200.0)], 4.0).unwrap();
        assert!(!sim.slope_fault_known(), "a drive that is on its way");
        let mut truth_before_news = false;
        let end = sim.earth_time() + 2.0 * owlt + 150.0;
        while sim.earth_time() < end {
            sim.update(0.5);
            if matches!(sim.cmds[0].truth_state(), CmdState::Aborted(_)) && matches!(sim.cmds[0].state_at(sim.earth_time()), CmdState::InFlight | CmdState::Executing) {
                truth_before_news = true;
                assert!(!sim.slope_fault_known(), "the rover knows, Earth does not yet");
            }
        }
        assert!(truth_before_news);
        assert!(matches!(sim.cmds[0].state_at(sim.earth_time()), CmdState::Aborted(m) if m.contains("WHEELS SLIPPING")));
        assert!(sim.slope_fault_known());
        // whatever the operator sends next, the question is answered
        sim.send_speed(2.0).unwrap();
        assert!(!sim.slope_fault_known());
        // other ways for a drive to end are no slope faults
        let trench = || FnGround::new(lon, lat, |_, y| if y > 100.0 && y < 140.0 { -30.0 } else { 0.0 });
        let start = linked_start_on(&a, &trench(), lon, lat, unix_from_ymdhms(2021, 3, 10, 0, 0, 0.0), 120);
        let mut other = sim_on(&a, trench(), lon, lat, start, 14.0);
        other.send_drive(vec![destination(lon, lat, 0.0, 300.0)], 4.0).unwrap();
        run_for(&mut other, 2.0 * owlt + 200.0);
        assert!(matches!(other.cmds[0].state_at(other.earth_time()), CmdState::Aborted(_)), "{:?}", other.cmds[0].state_at(other.earth_time()));
        assert!(!other.slope_fault_known());
    }

    #[test]
    fn what_a_slope_fault_dropped_from_the_queue_does_not_hide_the_recover_button() {
        let Some(a) = astro() else { return };
        let (lon, lat) = (77.0, 0.0);
        let t = 30.0f64.to_radians().tan();
        let slope = move || FnGround::new(lon, lat, move |_, y| ((y - 30.0).max(0.0) * t) as f32).with_sand(|_, _| true);
        let start = linked_start_on(&a, &slope(), lon, lat, unix_from_ymdhms(2021, 3, 10, 0, 0, 0.0), 150);
        // a drive into the wall, then what the operator queued behind it: one drive; two drives and a gear change
        for (behind, lost) in [(1usize, false), (3, false), (1, true)] {
            let mut sim = sim_on(&a, slope(), lon, lat, start, 14.0);
            let owlt = sim.owlt();
            sim.send_drive(vec![destination(lon, lat, 0.0, 200.0)], 4.0).unwrap();
            for k in 0..behind {
                if k == 1 {
                    sim.send_gear(true).unwrap();
                } else {
                    sim.send_drive(vec![destination(lon, lat, 90.0, 100.0 + 50.0 * k as f64)], 4.0).unwrap();
                }
            }
            assert!(!sim.slope_fault_known(), "everything is still on its way");
            let mut truth_before_news = false;
            let end = sim.earth_time() + 2.0 * owlt + 200.0;
            while sim.earth_time() < end {
                sim.update(0.5);
                if matches!(sim.cmds[0].truth_state(), CmdState::Aborted(_)) && !matches!(sim.cmds[0].state_at(sim.earth_time()), CmdState::Aborted(_)) {
                    truth_before_news = true;
                    assert!(!sim.slope_fault_known(), "the rover knows, Earth does not yet");
                }
            }
            assert!(truth_before_news);
            assert!(matches!(sim.cmds[0].truth_state(), CmdState::Aborted(m) if is_slope_fault(m)), "{:?}", sim.cmds[0].truth_state());
            for c in &sim.cmds[1..] {
                assert!(matches!(c.truth_state(), CmdState::Aborted(m) if m == DROPPED_AFTER_FAULT), "{:?}", c.truth_state());
            }
            assert_eq!(sim.cmds.len(), 1 + behind);
            assert!(sim.slope_fault_known(), "{} queued behind the drive that failed", behind);
            if lost {
                // a rover that is lost is beyond any recovery
                let now = sim.earth_time();
                sim.lose_rover(now, "TEST LOSS".to_string());
                run_for(&mut sim, 2.0 * owlt + 5.0);
                assert!(sim.game_over().is_some() && !sim.slope_fault_known());
                continue;
            }
            // whatever the operator sends next, the question is answered, and the commands that were dropped do not bring it back:
            // with two drives and a gear change dropped it is R itself, which must still work, and the rover gets out
            if behind == 3 {
                let r = sim.send_recover().expect("R is usable after a fault that dropped the queue");
                assert!(!sim.slope_fault_known());
                run_for(&mut sim, owlt + 5.0);
                let c = sim.cmds.iter().find(|c| c.id == r).unwrap();
                assert!(matches!(c.kind, CmdKind::Recover { plan: Some(_) }), "the rover made a plan to get out: {:?}", c.kind);
                run_for(&mut sim, owlt + 240.0);
                let c = sim.cmds.iter().find(|c| c.id == r).unwrap();
                assert!(matches!(c.truth_state(), CmdState::Completed) && sim.rover().dead.is_none(), "{:?}", c.truth_state());
            } else {
                sim.send_speed(2.0).unwrap();
            }
            assert!(!sim.slope_fault_known());
            run_for(&mut sim, 2.0 * owlt + 10.0);
            assert!(!sim.slope_fault_known(), "an old fault is no new one");
        }
        // an ordinary obstacle is no reason for the recovery either, with a command dropped behind it
        let trench = || FnGround::new(lon, lat, |_, y| if y > 100.0 && y < 140.0 { -30.0 } else { 0.0 });
        let start = linked_start_on(&a, &trench(), lon, lat, unix_from_ymdhms(2021, 3, 10, 0, 0, 0.0), 150);
        let mut other = sim_on(&a, trench(), lon, lat, start, 14.0);
        let owlt = other.owlt();
        other.send_drive(vec![destination(lon, lat, 0.0, 300.0)], 4.0).unwrap();
        other.send_drive(vec![destination(lon, lat, 90.0, 100.0)], 4.0).unwrap();
        run_for(&mut other, 2.0 * owlt + 250.0);
        assert!(matches!(other.cmds[0].state_at(other.earth_time()), CmdState::Aborted(m) if !is_slope_fault(m)), "{:?}", other.cmds[0].state_at(other.earth_time()));
        assert!(matches!(other.cmds[1].state_at(other.earth_time()), CmdState::Aborted(m) if m == DROPPED_AFTER_FAULT), "{:?}", other.cmds[1].state_at(other.earth_time()));
        assert!(!other.slope_fault_known());
        assert!(other.send_recover().is_ok(), "R is there whether or not the prompt is");
    }

    #[test]
    fn the_climb_ability_is_set_at_the_start_and_may_be_changed_within_its_range() {
        let Some(a) = astro() else { return };
        let (lon, lat) = (77.0, 0.0);
        let start = unix_from_ymdhms(2021, 3, 10, 0, 0, 0.0);
        let mut sim = flat_sim(&a, lon, lat, start, Chaos::deterministic());
        assert_eq!((sim.max_slope(), sim.rover().max_slope), (SLOPE_DEFAULT_DEG, SLOPE_DEFAULT_DEG));
        sim.set_max_slope(33.5);
        assert_eq!((sim.max_slope(), sim.rover().max_slope), (33.5, 33.5));
        sim.set_max_slope(1.0);
        assert_eq!(sim.max_slope(), 4.0);
        sim.set_max_slope(99.0);
        assert_eq!(sim.max_slope(), 60.0);
        sim.set_max_slope(f64::NAN);
        assert_eq!(sim.max_slope(), SLOPE_DEFAULT_DEG);
        let s = sim_on(&a, FnGround::flat(lon, lat, 0.0), lon, lat, start, 45.0);
        assert_eq!(s.max_slope(), 45.0);
        assert_eq!(sim_on(&a, FnGround::flat(lon, lat, 0.0), lon, lat, start, 99.0).max_slope(), 60.0);
    }

    #[test]
    fn at_randomness_zero_the_frame_rate_does_not_change_the_game() {
        let Some(a) = astro() else { return };
        let (lon, lat) = (77.0, 0.0);
        let start = linked_start(&a, lon, lat, unix_from_ymdhms(2021, 3, 10, 0, 0, 0.0), 60);
        let run = |frame: f64| {
            let mut sim = flat_sim(&a, lon, lat, start, Chaos::deterministic());
            sim.send_drive(vec![destination(lon, lat, 30.0, 3000.0)], 4.0).unwrap();
            for _ in 0..(1000.0 / frame).round() as usize {
                sim.update(frame);
            }
            let p = sim.truth_pose();
            (sim.earth_time(), sim.rover().odometer, p.lon, p.lat, sim.history.len())
        };
        let (slow, fast) = (run(0.5), run(0.025));
        assert!(slow.1 > 100.0, "the rover drove: {} m", slow.1);
        assert_eq!(slow, fast, "the same game at 2 and at 40 frames per second");
    }

    #[test]
    fn a_machine_beside_the_start_stops_the_rover_only_after_the_rover_has_left_it() {
        let Some(a) = astro() else { return };
        // Viking 1 stands on Chryse Planitia in 1980; the game starts 20 m south of it
        let (lon, lat) = destination(-47.946, 22.273, 180.0, 20.0);
        let start = linked_start(&a, lon, lat, unix_from_ymdhms(1980, 3, 10, 0, 0, 0.0), 30);
        let mut sim = flat_sim(&a, lon, lat, start, Chaos::deterministic());
        assert!(!sim.ignored.is_empty(), "the lander beside the start is exempt");
        sim.send_drive(vec![destination(lon, lat, 0.0, 200.0)], 2.0).unwrap();
        sim.exec = Some(Exec { cmd: 0, wp: 0 });
        sim.rover.heading = 0.0;
        // 100 m further south the exemption ends
        sim.rover.y = -100.0;
        sim.scan_objects(sim.earth);
        assert!(sim.ignored.is_empty());
        assert!(sim.exec.is_some());
        // coming back to the lander, the rover is stopped as at any other machine
        sim.rover.y = 17.0;
        sim.scan_objects(sim.earth);
        assert!(sim.exec.is_none());
        assert!(matches!(sim.cmds[0].truth_state(), CmdState::Aborted(m) if m.contains("PROXIMITY")), "{:?}", sim.cmds[0].truth_state());
    }

    #[test]
    fn the_rover_drives_across_a_pole_to_the_other_side_and_keeps_its_bearings() {
        let Some(a) = astro() else { return };
        let now = unix_from_ymdhms(2026, 12, 21, 12, 0, 0.0);
        // 118 m from the pole (on the meridian 10), straight at it and 400 m on: through the pole and 282 m beyond
        for (lat, bearing) in [(89.998, 0.0), (-89.998, 180.0)] {
            let lon = 10.0;
            let t = crate::setup::best_moment_before(&a, lon, lat, now, Some(&Chaos::deterministic())).expect("a moment with the Sun and Earth up");
            let start = linked_start(&a, lon, lat, t, 25);
            let mut sim = flat_sim(&a, lon, lat, start, Chaos::deterministic());
            let target = destination(lon, lat, bearing, 400.0);
            assert!((dist_bearing(lon, lat, 0.0, lat.signum() * 90.0).0 - 0.002 * M_PER_DEG).abs() < 1.0);
            assert!(wrap180(target.0 - (lon + 180.0)).abs() < 1e-6 && target.1.abs() > 89.99, "the way beyond the pole leads along the opposite meridian: {:?}", target);
            sim.send_drive(vec![target], 2.0).unwrap();
            let mut steps = 0;
            while !sim.cmds[0].truth_state().is_final() && steps < 6000 {
                sim.update(0.5);
                steps += 1;
            }
            assert_eq!(sim.cmds[0].truth_state(), &CmdState::Completed, "pole {}: {:?} after {} steps", lat, sim.cmds[0].truth_state(), steps);
            let (lo, la) = sim.ground.to_lonlat(sim.rover.x, sim.rover.y);
            let off = dist_bearing(lo, la, target.0, target.1).0;
            assert!(off < 6.0, "pole {}: {} m from the target, now at {:?}", lat, off, (lo, la));
            assert!((sim.rover().odometer - 400.0).abs() < 20.0, "pole {}: odometer {}", lat, sim.rover().odometer);
        }
    }

    /// A moment (UTC) of Mars year 36 at solar longitude `ls`.
    fn at_ls(a: &Astro, ls: f64) -> f64 {
        let mut t = unix_from_ymdhms(2021, 2, 12, 0, 0, 0.0);
        while a.ls_deg(et_from_unix(t)).unwrap() < ls {
            t += 86_400.0;
        }
        t
    }

    fn jet(id: i64, shape: f32, dist_m: f32, strength: f32) -> Env {
        Env { outburst: shape, outburst_id: id, outburst_m: dist_m, outburst_strength: strength, ..Env::default() }
    }

    #[test]
    fn the_sensors_tell_the_wheels_about_the_ice_on_the_cap_in_spring_and_not_on_bare_ground() {
        let Some(a) = astro() else { return };
        let spring = flat_sim(&a, 20.0, 85.0, at_ls(&a, 45.0) + 12.0 * 3600.0, Chaos::deterministic());
        assert!(spring.rover().frost > 0.99, "a complete slab on the cap in the spring: {}", spring.rover().frost);
        assert!(spring.rover().thaw > 0.05 && spring.rover().thaw <= 1.0, "the Sun turns it to gas: {}", spring.rover().thaw);
        let summer = flat_sim(&a, 20.0, 85.0, at_ls(&a, 120.0), Chaos::deterministic());
        assert_eq!((summer.rover().frost, summer.rover().thaw), (0.0, 0.0), "bare ground in the northern summer");
        let equator = flat_sim(&a, 77.0, 0.0, at_ls(&a, 45.0), Chaos::deterministic());
        assert_eq!((equator.rover().frost, equator.rover().thaw), (0.0, 0.0));
    }

    /// The console keeps every line of a game however long it goes on (a save holds them all): the first is still there
    /// after thousands more, and the newest are the ones shown.
    #[test]
    fn the_console_log_keeps_every_line_of_a_long_game() {
        let Some(a) = astro() else { return };
        let mut sim = flat_sim(&a, 77.0, 0.0, unix_from_ymdhms(2021, 3, 10, 6, 0, 0.0), Chaos::deterministic());
        let before = sim.log.len();
        for k in 0..20_000 {
            sim.say_local(Level::Info, format!("LINE {}", k));
        }
        assert_eq!(sim.log.len(), before + 20_000);
        assert!(sim.log[0].v.text.starts_with("GAME START"), "{}", sim.log[0].v.text);
        let mut recent: Vec<&str> = sim.log_recent(2).iter().map(|l| l.v.text.as_str()).collect();
        recent.sort();
        assert_eq!(recent, ["LINE 19998", "LINE 19999"]);
        let back = crate::save::decode(&crate::save::encode(&sim.state())).unwrap();
        assert_eq!(back.log.len(), sim.log.len());
    }

    #[test]
    fn a_jet_far_away_is_reported_a_close_one_hurts_and_stops_the_rover_and_a_strong_one_under_it_ends_the_game() {
        let Some(a) = astro() else { return };
        let (lon, lat) = (77.0, 0.0);
        let start = linked_start(&a, lon, lat, unix_from_ymdhms(2021, 3, 10, 0, 0, 0.0), 30);
        let mut sim = flat_sim(&a, lon, lat, start, Chaos::deterministic());
        // the first look only learns what blows: a jet that is there when the game starts is not a new one
        sim.gas_jet(start, &jet(5, 0.9, 40.0, 1.0));
        assert_eq!(sim.rover().health, 100.0);
        assert!(!logged(&sim, "GAS JET"));
        sim.gas_jet(start + 10.0, &jet(0, 0.0, 0.0, 0.0));
        // a new one far away is a line in the log and no harm, and is told once
        sim.gas_jet(start + 20.0, &jet(6, 0.3, 300.0, 0.9));
        assert!(logged(&sim, "GAS JET BREAKS OUT OF THE ICE 300 m AWAY"));
        assert_eq!(sim.rover().health, 100.0);
        let lines = sim.log.len();
        sim.gas_jet(start + 30.0, &jet(6, 1.0, 300.0, 0.9));
        sim.gas_jet(start + 40.0, &jet(7, 0.5, 900.0, 1.0));
        sim.gas_jet(start + 50.0, &jet(8, 0.02, 20.0, 1.0));
        assert_eq!(sim.log.len(), lines, "a jet that has been told, a jet too far to tell, and one that has barely begun");
        // one that has begun and is close: the blast hurts, the drive is stopped, the rest of the queue is dropped
        sim.send_drive(vec![destination(lon, lat, 0.0, 2000.0)], 2.0).unwrap();
        sim.exec = Some(Exec { cmd: 0, wp: 0 });
        sim.rover.speed = 2.0;
        sim.gas_jet(start + 60.0, &jet(9, 0.5, 80.0, 1.0));
        let hurt = 100.0 - sim.rover().health;
        assert!((hurt - polar::jet_damage_pct(80.0, 1.0)).abs() < 1e-9 && hurt > 5.0 && hurt < 8.0, "{}", hurt);
        assert!(logged(&sim, "GAS JET 80 m AWAY: BLAST AND DUST, HEALTH 93%"), "{:?}", sim.log.last());
        assert!(sim.exec.is_none() && sim.rover().speed == 0.0 && sim.rover().dead.is_none());
        assert!(matches!(sim.cmds[0].truth_state(), CmdState::Aborted(m) if m.contains("GAS JET")), "{:?}", sim.cmds[0].truth_state());
        // the rover is never lost to the blast alone
        sim.rover.health = 2.0;
        sim.gas_jet(start + 70.0, &jet(10, 0.5, 10.0, 0.7));
        assert_eq!(sim.rover().health, 1.0);
        assert!(sim.game_over.is_none());
        // a strong one that bursts the ground under the wheels (the news is stamped to reach Earth a light time later)
        sim.gas_jet(start + 80.0, &jet(11, 0.5, 12.0, 0.9));
        assert!(sim.rover().dead.is_some());
        assert!(sim.game_over.as_ref().is_some_and(|g| g.v.contains("GAS JET")), "{:?}", sim.game_over);
        assert!(logged(&sim, "ROVER LOST: A GAS JET BURST THE GROUND"));
        // and a lost rover is not hurt again
        let lines = sim.log.len();
        sim.gas_jet(start + 90.0, &jet(12, 0.5, 50.0, 1.0));
        assert_eq!(sim.log.len(), lines);
    }

    #[test]
    fn a_day_on_the_thawing_cap_has_jets_that_the_rover_tells_of_and_a_day_at_the_equator_has_none() {
        let Some(a) = astro() else { return };
        let day = |lon: f64, lat: f64| {
            let mut sim = flat_sim(&a, lon, lat, at_ls(&a, 45.0), Chaos::deterministic());
            for _ in 0..8640 {
                sim.step(10.0);
            }
            sim
        };
        let cap = day(20.0, 85.0);
        let told = cap.log.iter().filter(|l| l.v.text.contains("GAS JET")).count();
        assert!(told >= 3, "{} jets told in a day on the cap", told);
        assert!(cap.rover().dead.is_none() || logged(&cap, "ROVER LOST: A GAS JET"));
        let equator = day(77.0, 0.0);
        assert!(!logged(&equator, "GAS JET") && equator.rover().health == 100.0);
    }

    #[test]
    fn a_waypoint_on_the_other_side_of_the_planet_is_refused() {
        let Some(a) = astro() else { return };
        let (lon, lat) = (77.0, 0.0);
        let start = linked_start(&a, lon, lat, unix_from_ymdhms(2021, 3, 10, 0, 0, 0.0), 10);
        let mut sim = flat_sim(&a, lon, lat, start, Chaos::deterministic());
        assert!(sim.send_drive(vec![(lon - 180.0, 0.0)], 4.0).unwrap_err().contains("KM"));
        assert!(sim.send_drive(vec![destination(lon, lat, 0.0, 100_000.0), (lon + 179.9, 0.0)], 4.0).is_err());
        assert!(sim.send_drive(vec![destination(lon, lat, 0.0, 1_500_000.0)], 4.0).is_ok());
    }

    #[test]
    fn a_start_in_the_viking_years_works() {
        let Some(a) = astro() else { return };
        // the moons' kernel starts in 1995; the sky and the game must not need it
        let (lon, lat) = (-47.946, 22.273);
        let sim = flat_sim(&a, lon, lat, unix_from_ymdhms(1976, 7, 20, 12, 0, 0.0), Chaos::default());
        assert!(sim.owlt() > 600.0 && sim.owlt() < 1200.0, "light time {}", sim.owlt());
        assert!(!sim.history.is_empty());
        let first = flat_sim(&a, 0.0, 0.0, 0.0, Chaos::default());
        assert!(!first.history.is_empty(), "1970-01-01 starts too");
    }

    #[test]
    fn the_odometer_and_health_on_earth_are_those_of_a_light_time_ago() {
        let Some(a) = astro() else { return };
        let (lon, lat) = (77.0, 0.0);
        let start = linked_start(&a, lon, lat, unix_from_ymdhms(2021, 3, 10, 0, 0, 0.0), 90);
        let mut sim = flat_sim(&a, lon, lat, start, Chaos::deterministic());
        let owlt = sim.owlt();
        sim.send_drive(vec![destination(lon, lat, 90.0, 20_000.0)], 5.0).unwrap();
        while sim.rover().odometer < 200.0 {
            sim.update(0.5);
            // not a metre of the way driven so far has reached Earth: the part of the way since the last pose does not show either
            let shown = sim.odometer_at(sim.view_time());
            assert!(shown < 0.01, "Earth sees {} m after {} m driven", shown, sim.rover().odometer);
        }
        // the rover has driven 200 m, and Earth has not been told that the drive began
        let live = sim.rover().odometer;
        let seen = sim.reading_at_view().unwrap().odometer;
        assert!(seen < 1.0, "Earth sees {} m while the rover is at {} m", seen, live);
        sim.rover.health = 80.0;
        sim.ring.back_mut().unwrap().health = 80.0;
        assert!(sim.reading_at_view().unwrap().health > 99.0, "damage is not known yet");
        // one light time later Earth sees what the rover had then
        let t = sim.earth_time();
        while sim.earth_time() < t + owlt + 2.0 {
            sim.update(0.5);
        }
        let seen = sim.reading_at_view().unwrap();
        assert!((seen.odometer - live).abs() < 40.0, "Earth sees {} m, the rover was at {} m", seen.odometer, live);
        assert!(seen.odometer < sim.rover().odometer - 100.0);
        assert!(seen.health < 90.0, "the damage is known now");
    }

    #[test]
    fn full_history_timing_report() {
        let Some(a) = astro() else { return };
        let t0 = std::time::Instant::now();
        let sim = flat_sim(&a, 77.0, 20.0, unix_from_ymdhms(2021, 3, 10, 6, 0, 0.0), Chaos::default());
        eprintln!("sim init {:.0} ms, {} samples, {} poses", t0.elapsed().as_secs_f64() * 1e3, sim.history.len(), sim.ring.len());
        assert!(t0.elapsed().as_secs_f64() < 30.0);
    }

    fn mast_state(sim: &Sim, id: u32) -> CmdState {
        sim.cmds.iter().find(|c| c.id == id).unwrap().truth_state().clone()
    }

    /// The camera mast is a command like any other: it reaches the rover a light time after it is sent, moves at 0.15 m/s
    /// whatever the rover does, and the operator sees it move one more light time later. A newer mast command takes over
    /// from an older one, a cancel stops it where it is, and a game saved while it moves goes on moving after it is loaded.
    #[test]
    fn the_camera_mast_moves_at_0_15_m_s_a_light_time_after_its_command_and_is_seen_a_light_time_after_that() {
        let Some(a) = astro() else { return };
        let (lon, lat) = (77.0, 0.0);
        let start = linked_start(&a, lon, lat, unix_from_ymdhms(2021, 3, 10, 0, 0, 0.0), 150);
        let mut sim = flat_sim(&a, lon, lat, start, Chaos::deterministic());
        assert_eq!((sim.truth_mast(), sim.view_mast()), ((0.0, 0.0), 0.0));
        let owl = sim.uplink_s();
        assert!(owl > 300.0, "{}", owl);
        // a drive on its way: the mast does not stop it
        let (wlon, wlat) = (lon, lat + 0.05);
        sim.send_drive(vec![(wlon, wlat)], 0.5).unwrap();
        let id = sim.send_mast(150.0).unwrap();
        let sent = sim.earth_time();
        run_for(&mut sim, owl - 5.0);
        assert_eq!((sim.truth_mast().0, mast_state(&sim, id)), (0.0, CmdState::InFlight), "on its way");
        run_for(&mut sim, 205.0);
        let up = sim.truth_mast().0;
        assert!((up - 0.15 * (sim.earth_time() - sent - owl)).abs() < 0.2, "0.15 m/s from its arrival: {}", up);
        assert_eq!(mast_state(&sim, id), CmdState::Executing);
        assert!(sim.exec.is_some() && sim.rover().speed > 0.1, "the rover drives on");
        assert_eq!(sim.view_mast(), 0.0, "Earth sees nothing of it yet");
        // a game saved now goes on: the mast keeps rising to the top and the command completes
        let st = crate::save::decode(&crate::save::encode(&sim.state())).unwrap();
        let mut back = Sim::restore(a.clone(), Arc::new(Catalog::builtin()), Arc::new(FnGround::flat(st.lon, st.lat, 0.0)), st).unwrap();
        assert_eq!((back.truth_mast(), back.view_mast(), mast_state(&back, id)), (sim.truth_mast(), 0.0, CmdState::Executing));
        let left = sent + owl + 1000.0 + 2.0 - back.earth_time();
        run_for(&mut back, left);
        assert_eq!((back.truth_mast(), mast_state(&back, id)), ((MAST_MAX_M, MAST_MAX_M), CmdState::Completed), "the whole way takes 1000 s");
        assert_eq!(back.mask.mast, MAST_MAX_M as f32, "the radio horizon is the one from the top of the mast");
        // one light time after the arrival the pictures show it rising
        let left = sent + 2.0 * owl + 100.0 - sim.earth_time();
        run_for(&mut sim, left);
        let seen = sim.view_mast();
        assert!((seen - 15.0).abs() < 0.3, "seen at {}", seen);
        assert!(sim.truth_mast().0 >= (seen + 0.15 * owl - 1.0).min(MAST_MAX_M));
        let left = sent + owl + 1000.0 + 2.0 - sim.earth_time();
        run_for(&mut sim, left.max(0.0));
        assert_eq!(sim.truth_mast().0, MAST_MAX_M);
        // a newer command takes over from one on its way: down to 0, and 300 s later back to 100 m
        let down = sim.send_mast(0.0).unwrap();
        run_for(&mut sim, 300.0);
        let back_up = sim.send_mast(100.0).unwrap();
        run_for(&mut sim, owl + 1.0);
        assert_eq!((mast_state(&sim, down), mast_state(&sim, back_up)), (CmdState::Cancelled, CmdState::Executing));
        assert!((sim.truth_mast().0 - (MAST_MAX_M - 0.15 * 301.0)).abs() < 0.3, "went down for 300 s and turns: {}", sim.truth_mast().0);
        run_for(&mut sim, 60.0);
        assert_eq!((sim.truth_mast(), mast_state(&sim, back_up)), ((100.0, 100.0), CmdState::Completed));
        // a cancel stops it where it is when it arrives
        let up = sim.send_mast(150.0).unwrap();
        run_for(&mut sim, 300.0);
        let cancel = sim.send_cancel(up).unwrap();
        run_for(&mut sim, owl + 1.0);
        let stopped = sim.truth_mast();
        assert_eq!((mast_state(&sim, up), mast_state(&sim, cancel)), (CmdState::Cancelled, CmdState::Completed));
        assert!(stopped.0 == stopped.1 && (stopped.0 - (100.0 + 0.15 * 300.0)).abs() < 0.3, "{:?}", stopped);
        run_for(&mut sim, 60.0);
        assert_eq!(sim.truth_mast(), stopped, "and there it stays");
        // a game can start with the mast up: the pictures show it from the first moment, and so does the radio horizon
        let spec = StartSpec { lon, lat, unix: start, heading_deg: 0.0, max_slope_deg: SLOPE_DEFAULT_DEG, mast_m: 75.0 };
        let raised = Sim::new(a.clone(), Arc::new(Catalog::builtin()), Arc::new(FnGround::flat(lon, lat, 0.0)), Chaos::deterministic(), &spec).unwrap();
        assert_eq!((raised.truth_mast(), raised.view_mast(), raised.mask.mast), ((75.0, 75.0), 75.0, 75.0));
    }

    /// The radio link needs a line of sight from where the cameras are: at the bottom of a crater whose wall stands higher
    /// than a relay orbiter, the rover has no link, and with its mast up it sees over the wall to the orbiter.
    #[test]
    fn a_relay_hidden_by_the_wall_of_a_crater_is_in_sight_from_the_top_of_the_camera_mast() {
        let Some(a) = astro() else { return };
        let (lon, lat) = (137.4417, -4.5895);
        // a wall 600 m high 2 km away all round: 16.6 degrees high from the floor, 12.6 from 150 m up
        let crater = || FnGround::new(lon, lat, |x, y| if x.hypot(y) > 2000.0 { 600.0 } else { 0.0 });
        let g = crater();
        let (low, high) = (HorizonMask::build(&g, 0.0, 0.0), HorizonMask::build_at(&g, 0.0, 0.0, MAST_MAX_M));
        assert!((low.at(0.0) - 16.6).abs() < 0.3 && (high.at(0.0) - 12.6).abs() < 0.3, "{} {}", low.at(0.0), high.at(0.0));
        let link = |t: f64, m: &HorizonMask| link_state(&a, et_from_unix(t), lon, lat, 0.0, 0.5, &|az| m.at(az)).unwrap();
        let mut t = unix_from_ymdhms(2021, 3, 10, 0, 0, 0.0);
        while !(link(t, &high).up() && !link(t, &low).up()) {
            t += 30.0;
            assert!(t < unix_from_ymdhms(2021, 3, 14, 0, 0, 0.0), "no pass of a relay over the wall");
        }
        let start = |mast_m: f64| {
            let spec = StartSpec { lon, lat, unix: t, heading_deg: 0.0, max_slope_deg: SLOPE_DEFAULT_DEG, mast_m };
            Sim::new(a.clone(), Arc::new(Catalog::builtin()), Arc::new(crater()), Chaos::deterministic(), &spec).unwrap()
        };
        let (floor, mast) = (start(0.0), start(MAST_MAX_M));
        assert!(!floor.link.up() && floor.link.reason.contains("RELAY"), "{:?}", floor.link.reason);
        assert!(mast.link.up() && mast.link.kind != LinkKind::Direct, "{:?}", mast.link.route);
    }
}
