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

use crate::astro::Astro;
use crate::chaos::Chaos;
use crate::clock::et_from_unix;
use crate::comms::{link_state, LinkKind, LinkState};
use crate::env::Site;
use crate::ground::{Ground, HorizonMask};
use crate::objects::Catalog;
use crate::rover::{DriveCtx, DriveOutcome, Rover};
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
/// How long the black screen of a blackout lasts at most, real seconds.
pub const BLACKOUT_SHOW_S: f64 = 60.0;
const LINK_PERIOD_S: f64 = 2.0;
const POSE_PERIOD_S: f64 = 0.25;
const RING_KEEP_S: f64 = 3600.0;
const REBASE_M: f64 = 25_000.0;
const MASK_REBUILD_M: f64 = 150.0;
const TRACK_STEP_M: f64 = 4.0;
const SCAN_PERIOD_S: f64 = 0.5;
const SIGHT_RANGE_M: f64 = 300.0;
/// The game start leaves machines within this distance out of the proximity stop; the exemption ends once the rover is farther away.
const START_EXEMPT_M: f64 = 60.0;
const FF_STEP_DRIVING_S: f64 = 0.25;
const FF_STEP_IDLE_S: f64 = 10.0;
/// The longest stretch one blackout skips; a longer gap shows as several blackouts in a row.
pub(crate) const FF_LIMIT_S: f64 = 21.0 * 86_400.0;
/// Live play is simulated in steps of this size, whatever the frame rate.
const STEP_S: f64 = 0.1;
const LOG_KEEP: usize = 4000;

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
}

impl CmdKind {
    pub fn label(&self) -> String {
        match self {
            CmdKind::Drive { wps, speed } => format!("DRIVE {} WP AT MOST {:.1} KM/H", wps.len(), speed * 3.6),
            CmdKind::Stop => "STOP AND CLEAR QUEUE".to_string(),
            CmdKind::Speed(v) => format!("SPEED LIMIT {:.1} KM/H", v * 3.6),
            CmdKind::Cancel(id) => format!("CANCEL COMMAND #{}", id),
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
    pub fn reached_at(&self, e: f64) -> usize {
        self.events.iter().filter(|ev| ev.known <= e).filter_map(|ev| if let CmdEvent::Reached(n) = ev.v { Some(n) } else { None }).max().unwrap_or(0)
    }
    pub fn waypoints(&self) -> usize {
        match &self.kind {
            CmdKind::Drive { wps, .. } => wps.len(),
            _ => 0,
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
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Exec {
    pub cmd: usize,
    pub wp: usize,
}

/// Builds a ground whose map data is centred on a longitude and latitude (used when the rover has left the area the
/// current one covers); the third argument is the anchor of the current local frame.
pub type GroundFactory = Box<dyn Fn(f64, f64, (f64, f64)) -> Option<Arc<dyn Ground>> + Send + Sync>;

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
    pub(crate) down_since: Option<f64>,
    pub(crate) mask: HorizonMask,
    pub(crate) mask_ground: u64,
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
}

impl Sim {
    pub fn new(astro: Arc<Astro>, catalog: Arc<Catalog>, ground: Arc<dyn Ground>, chaos: Chaos, spec: &StartSpec) -> Result<Sim, String> {
        let (x, y) = ground.to_xy(spec.lon, spec.lat);
        let rover = Rover::new(&*ground, x, y, spec.heading_deg);
        let mask = HorizonMask::build(&*ground, x, y);
        let (lon, lat) = ground.to_lonlat(x, y);
        let link = link_state(&astro, et_from_unix(spec.unix), lon, lat, rover.z, 0.5, &|az| mask.at(az)).ok_or("the planetary ephemeris does not cover this date")?;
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
            link,
            link_t: spec.unix,
            down_since: None,
            mask,
            mask_ground,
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
        RingPt { pose: Pose::lerp(&a.pose, &b.pose, t), use_w: lerp(a.use_w, b.use_w, f as f32), health: lerp(a.health, b.health, f as f32) }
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
        }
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
        link_state(&self.astro, et_from_unix(t), pose.lon, pose.lat, pose.alt as f64, self.tau, &|az| self.mask.at(az))
    }

    fn reading_for(&self, t: f64, rp: &RingPt, link: LinkState) -> Option<Reading> {
        let (x, y) = self.ground.to_xy(rp.pose.lon, rp.pose.lat);
        let surf = self.ground.surface(x, y);
        let site = Site { lon: rp.pose.lon, lat: rp.pose.lat, alt_m: rp.pose.alt as f64 };
        let a = world::atmosphere(&self.astro, &self.chaos, &site, t, &surf)?;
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
        })
    }

    /// The odometer at rover time `t`: what it reads now less the way driven since then (along the pose ring).
    fn odometer_at(&self, t: f64) -> f64 {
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

    fn sample_values(&mut self, t: f64, rp: &RingPt) -> Option<[f32; NCH]> {
        let r = self.reading_for(t, rp, self.link)?;
        self.tau = r.env.tau;
        Some(r.values())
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
        if self.log.len() > LOG_KEEP + 500 {
            let cut = self.log.len() - LOG_KEEP;
            self.log.drain(..cut);
            self.log_unsent = self.log_unsent.saturating_sub(cut);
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
        if self.mask_ground != self.ground.id() || moved > MASK_REBUILD_M {
            self.mask = HorizonMask::build(&*self.ground, self.rover.x, self.rover.y);
            self.mask_ground = self.ground.id();
        }
    }

    fn refresh_link(&mut self, t: f64, announce: bool) {
        self.ensure_mask();
        let (lon, lat) = self.ground.to_lonlat(self.rover.x, self.rover.y);
        let mask = &self.mask;
        let Some(ls) = link_state(&self.astro, et_from_unix(t), lon, lat, self.rover.z, self.tau, &|az| mask.at(az)) else { return };
        let was_up = self.link.up();
        self.link = ls;
        self.link_t = t;
        if ls.up() && !was_up {
            self.flush_downlink(t);
            if announce && self.rover.dead.is_none() {
                let gap = self.down_since.map_or(0.0, |d| t - d);
                let via = if ls.kind == LinkKind::Relay { "VIA RELAY ORBITER" } else { "DIRECT" };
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
        self.send(CmdKind::Drive { wps: wps.into_iter().map(|(lo, la)| (wrap180(lo), la)).collect(), speed })
    }

    pub fn send_stop(&mut self) -> Result<u32, String> {
        self.send(CmdKind::Stop)
    }

    pub fn send_speed(&mut self, speed_ms: f64) -> Result<u32, String> {
        self.send(CmdKind::Speed(speed_ms.clamp(0.2, MAX_SPEED_MS)))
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
        if self.exec.is_none() {
            if let Some(i) = self.queue.pop_front() {
                if let CmdKind::Drive { speed, .. } = &self.cmds[i].kind {
                    // a speed limit the operator sent after this drive (ids count in sending order) is newer than the drive's own
                    let id = self.cmds[i].id;
                    let overridden = self.cmds.iter().any(|c| matches!(c.kind, CmdKind::Speed(_)) && c.id > id && matches!(c.truth_state(), CmdState::Completed));
                    if !overridden {
                        self.speed_limit = *speed;
                    }
                }
                self.exec = Some(Exec { cmd: i, wp: 0 });
                self.event(i, t, CmdEvent::State(CmdState::Executing));
                let id = self.cmds[i].id;
                self.say(t, Level::Info, format!("CMD #{} EXECUTING", id));
            }
        }
        let Some(ex) = self.exec else {
            self.rover.coast(dt);
            return;
        };
        let (n, wp) = match &self.cmds[ex.cmd].kind {
            CmdKind::Drive { wps, .. } => (wps.len(), wps[ex.wp.min(wps.len() - 1)]),
            _ => return,
        };
        let target = self.ground.to_xy(wp.0, wp.1);
        let sensing_m = self.sensing_m();
        let rtg_w = RTG_ELECTRIC_W * rtg_fraction(t - self.start_e);
        let ctx = DriveCtx { ground: &*self.ground, chaos: &self.chaos, rtg_w, sensing_m };
        let out = self.rover.drive_step(dt, target, self.speed_limit, &ctx);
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

    fn abort_exec(&mut self, t: f64, msg: String) {
        if let Some(ex) = self.exec.take() {
            let id = self.cmds[ex.cmd].id;
            self.event(ex.cmd, t, CmdEvent::State(CmdState::Aborted(msg.clone())));
            self.say(t, Level::Alert, format!("CMD #{} ABORTED: {}", id, msg));
        }
        for q in std::mem::take(&mut self.queue) {
            let id = self.cmds[q].id;
            self.event(q, t, CmdEvent::State(CmdState::Aborted("DROPPED AFTER A FAULT".to_string())));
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
                match self.factory.as_ref().and_then(|f| f(lon, lat, self.ground.origin())) {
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
        let heading = wrap360(self.rover.heading / DEG);
        let near = cat.near(t, lon, lat, SIGHT_RANGE_M);
        // a machine the game started beside is exempt from the proximity stop only until the rover has driven away from it
        self.ignored.retain(|i| near.iter().any(|p| p.idx == *i && p.dist_m < START_EXEMPT_M));
        for p in near {
            let o = &cat.items[p.idx];
            if self.seen.insert(p.idx) {
                self.say(t, Level::Info, format!("VISUAL CONTACT: {} {} ({}) {:.0} M, BEARING {:03.0}°", o.kind.label(), o.name, o.agency, p.dist_m, p.bearing));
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
        self.deliver(t);
        if !self.silent {
            self.drive(dt, t);
            self.record(t);
            if self.rover.dead.is_some() {
                self.silent = true;
            }
        }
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
            if let Some(v) = self.sample_values(ts, &rp) {
                self.push_sample(ts, v);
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
        if self.game_over().is_some() || self.blackout.is_some() {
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
    use crate::clock::*;
    use crate::ground::FnGround;
    use std::path::PathBuf;

    pub fn astro() -> Option<Arc<Astro>> {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("data/spice");
        if !dir.join("de440s.bsp").exists() || !dir.join("mar099s.bsp").exists() {
            eprintln!("SKIP: SPICE kernels not downloaded");
            return None;
        }
        Astro::open(&dir).ok().map(Arc::new)
    }

    pub fn flat_sim(a: &Arc<Astro>, lon: f64, lat: f64, unix: f64, chaos: Chaos) -> Sim {
        let ground: Arc<dyn Ground> = Arc::new(FnGround::flat(lon, lat, 0.0));
        let spec = StartSpec { lon, lat, unix, heading_deg: 0.0 };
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
        let mut real = 0.0;
        while sim.blackout().is_some() {
            sim.blackout_tick(1.0, 0.05);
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
            let spec = StartSpec { lon, lat, unix: start, heading_deg: 0.0 };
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
}
