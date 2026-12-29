//! Saved games: any number of slots, each a folder `saves/slotN/` with `meta.txt` (readable summary for the slot
//! list) and `state.bin` (the complete simulation state, compressed and checksummed). The world itself is not stored:
//! terrain, weather and hazards are pure functions of the seed and randomness level, of the anchor of the local frame and
//! of the 5 m imagery tiles the ground was made from, which are part of the state.
//!
//! The histories of the sensors are kept whole, however long the game: months of samples, one every 10 s per vehicle.
//! What of them no longer changes (the samples that reached Earth more than a day before) goes in blocks of `SEG` samples,
//! each a file of its own in the slot named after its content (`seg-<hash>.bin`), written once: a later save into the
//! slot writes only the blocks that are new and the samples after them (`snapshot`, `Snapshot::write`).

use crate::chaos::Chaos;
use crate::comms::{LinkKind, Node};
use crate::ctx::{Fresh, TileId, TileSet};
use crate::ground::{Ground, HorizonMask, MASK_N};
use crate::objects::Catalog;
use crate::orbiter::{OrbiterLog, ORBITERS};
use crate::recover::RecoverPlan;
use crate::rover::{Plan, Rover, SLOPE_DEFAULT_DEG, SLOPE_MAX_DEG, SLOPE_MIN_DEG};
use crate::sim::*;
use crate::telemetry::*;
use crate::util::*;
use std::collections::{HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};

const MAGIC: &[u8; 8] = b"MARSSAVE";
const VERSION: u32 = 11;

/// The samples of a history in a block (`SegRef`): about 7.6 days of them, one every 10 s.
pub const SEG: usize = 1 << 16;
/// A block holds only samples that reached Earth at least this long before the save: nothing changes them any more (the
/// camera of a sample is written when it reaches Earth, the time it reaches Earth when it is sent).
const SETTLED_S: f64 = 86_400.0;
const SEG_MAGIC: &[u8; 8] = b"MARSSEG1";
/// The zstd levels of the state, written at every save, and of a block, written once (on all the cores).
const STATE_LEVEL: i32 = 3;
const SEG_LEVEL: i32 = 3;

/// A block of `SEG` samples of a history in a file of its own in the slot, named after the hash of its content
/// (`seg_name`), with the times of its first and last samples.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SegRef {
    pub hash: u64,
    pub t0: f64,
    pub t1: f64,
}

/// The blocks of each history of a game that a slot holds: the rover's, then each orbiter's in order.
pub type Blocks = Vec<Vec<SegRef>>;

fn seg_name(hash: u64) -> String {
    format!("seg-{:016x}.bin", hash)
}
/// The manual slots are 1..=MAX_SLOT. Slot 0 is the one autosave of the versions before every game had its own: it is
/// still listed and loaded, never written.
pub const MAX_SLOT: u32 = 20;
/// The autosaves, one per game (`auto_slot`): slots AUTO_FIRST and up, as many as there are games (no game ever takes
/// another's).
pub const AUTO_FIRST: u32 = 101;

/// Whether a slot is one that the player saves into (1..=MAX_SLOT).
pub fn is_manual(slot: u32) -> bool {
    (1..=MAX_SLOT).contains(&slot)
}

/// Whether a slot holds an autosave: the old shared one (0) or that of a game.
pub fn is_auto(slot: u32) -> bool {
    slot == 0 || slot >= AUTO_FIRST
}

/// The slots that have a folder in the saves folder (`slot_dir`), manual or autosave, by number.
fn slot_numbers(root: &Path) -> Vec<u32> {
    let mut out: Vec<u32> = std::fs::read_dir(root)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.file_name().to_str()?.strip_prefix("slot")?.parse::<u32>().ok())
        .filter(|&n| (is_manual(n) || is_auto(n)) && slot_dir(root, n).is_dir())
        .collect();
    out.sort_unstable();
    out.dedup();
    out
}
const REASONS: [&str; 6] = ["SOLAR CONJUNCTION", "EARTH BELOW HORIZON, NO RELAY IN VIEW", "TERRAIN MASKS EARTH, NO RELAY IN VIEW", "NO SIGNAL", "EARTH TOO LOW, NO RELAY IN VIEW", crate::comms::BLINDED_REASON];

/// Everything needed to resume a game.
#[derive(Clone, Debug)]
pub struct SimState {
    pub level: f32,
    pub seed: u64,
    pub start_e: f64,
    pub earth: f64,
    pub lon: f64,
    pub lat: f64,
    pub heading: f64,
    pub speed: f64,
    pub odometer: f64,
    pub health: f64,
    pub dead: Option<String>,
    pub struggle: f64,
    pub power_use_w: f64,
    pub plan: (f64, f64, bool, bool),
    pub cmds: Vec<Command>,
    pub inflight: Vec<usize>,
    pub queue: Vec<usize>,
    pub exec: Option<(usize, usize)>,
    pub speed_limit: f64,
    pub next_cmd_id: u32,
    pub history: Vec<Stamped<[f32; NCH]>>,
    pub next_sample_t: f64,
    pub ring: Vec<RingPt>,
    pub last_pose_t: f64,
    pub track: Vec<Stamped<TrackPt>>,
    pub log: Vec<Stamped<LogLine>>,
    pub seen: Vec<usize>,
    pub ignored: Vec<usize>,
    pub scan_t: f64,
    pub link_t: f64,
    pub down_since: Option<f64>,
    pub tau: f32,
    pub blackout: Option<Blackout>,
    pub game_over: Option<Stamped<String>>,
    pub silent: bool,
    /// Longitude and latitude of the origin of the local frame (where the procedural detail is anchored).
    pub anchor: (f64, f64),
    /// The horizon mask in use: longitude and latitude of its centre, the height of the camera mast it was made for and
    /// the elevation per 2 degrees of azimuth. Saves before version 9 have it per 10 degrees (interpolated) and no mast.
    pub mask: Option<(f64, f64, f32, [f32; MASK_N])>,
    /// Real time that was given to the simulation and not yet stepped (less than one step).
    pub step_acc: f64,
    /// The climb ability of the rover, degrees (`rover::Limits`). Saves before version 4 have the default.
    pub max_slope: f64,
    /// The low range (the reductor) is engaged. Saves before version 4 are in the normal range.
    pub gear_low: bool,
    /// The radio level of the game (`radio`). No simulation uses it, so `Sim::state` leaves it out and the saver puts it in
    /// (`save_slot`). None in saves before version 5: the game keeps the level of the run that loads it.
    pub radio: Option<f32>,
    /// The delay of the polar relay orbiter at this moment and the one it is heading for, seconds: the delay builds up and dies
    /// away slowly (`comms::lag_step`), so a game saved on the way must go on from there, or the operator's view jumps. None in
    /// saves before version 6: they start with the full delay of the link they are on.
    pub lag: Option<(f64, f64)>,
    /// What the rover holds between sensor samples and at the ground it has looked at. None in saves before version 7: the
    /// game takes them from the last sensor sample before the save (`Sim::hold_last_sample`).
    pub held: Option<Held>,
    /// The 5 m imagery tiles the ground the rover drives on was made from, with the arrivals it kept the old ground for
    /// (`ctx::TileSet`): a game that is loaded drives on the same ground. None for a ground without imagery and in saves
    /// before version 7: such a game is made from every tile that is here.
    pub tiles: Option<TileSet>,
    /// What Earth has of the two relay orbiters (`orbiter::OrbiterLog`). None in saves before version 8: the game starts
    /// their records two hours before the moment of the save, as a new game does.
    pub orbiters: Option<Vec<OrbiterState>>,
    /// The camera mast: its height, the height it is moving to (m), and the command moving it. None in saves before
    /// version 9: the mast is down, as it was on every rover then (and the poses have it down: `RingPt::mast` is 0).
    pub mast: Option<(f64, f64, Option<usize>)>,
}

/// The record of a relay orbiter in a save: its sensor history, its sampling clock, when its link was last worked out and
/// the delay of the relays on its way now and the one it is heading for.
#[derive(Clone, Debug)]
pub struct OrbiterState {
    pub node: Node,
    pub history: Vec<Stamped<[f32; NCH]>>,
    pub next_sample_t: f64,
    pub link_t: f64,
    pub lag: (f64, f64),
}

/// The state of the ice under the rover that the physics of driving use between two sensor samples, and the latches of the
/// polar dangers: a game that is loaded must drive on the ground the one that went on drives on.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Held {
    /// `Rover::frost`, 0..1.
    pub frost: f64,
    /// `Rover::thaw`, 0..1.
    pub thaw: f64,
    /// The cell of the ground where the crust was last looked at: it is not looked at again while the rover stays in it.
    pub crust_cell: Option<(i64, i64)>,
    /// The gas jet seen at the last sensor sample (0 for none): one that goes on is not reported again.
    pub jet_id: Option<i64>,
}

impl Sim {
    pub fn state(&self) -> SimState {
        self.state_after(&[])
    }

    /// The state with the histories cut: `skip[0]` samples of the rover's and `skip[k]` of the k-th orbiter's are left
    /// out (none of those without a number), the ones a slot holds already in blocks (`snapshot`).
    pub fn state_after(&self, skip: &[usize]) -> SimState {
        let after = |h: &[Stamped<[f32; NCH]>], k: usize| h[skip.get(k).copied().unwrap_or(0).min(h.len())..].to_vec();
        let (lon, lat) = self.ground.to_lonlat(self.rover.x, self.rover.y);
        SimState {
            level: self.chaos.level(),
            seed: self.chaos.seed,
            start_e: self.start_e,
            earth: self.earth,
            lon,
            lat,
            heading: self.rover.heading,
            speed: self.rover.speed,
            odometer: self.rover.odometer,
            health: self.rover.health,
            dead: self.rover.dead.clone(),
            struggle: self.rover.struggle,
            power_use_w: self.rover.power_use_w,
            plan: (self.rover.plan.offset, self.rover.plan.since_check, self.rover.plan.missed, self.rover.plan.fresh),
            cmds: self.cmds.clone(),
            inflight: self.inflight.iter().copied().collect(),
            queue: self.queue.iter().copied().collect(),
            exec: self.exec.map(|e| (e.cmd, e.wp)),
            speed_limit: self.speed_limit,
            next_cmd_id: self.next_cmd_id,
            history: after(&self.history, 0),
            next_sample_t: self.next_sample_t,
            ring: self.ring.iter().copied().collect(),
            last_pose_t: self.last_pose_t,
            track: self.track.clone(),
            log: self.log.clone(),
            seen: self.seen.iter().copied().collect(),
            ignored: self.ignored.iter().copied().collect(),
            scan_t: self.scan_t,
            link_t: self.link_t,
            down_since: self.down_since,
            tau: self.tau,
            blackout: self.blackout.clone(),
            game_over: self.game_over.clone(),
            silent: self.silent,
            anchor: self.ground.origin(),
            mask: {
                let (lon, lat) = self.ground.to_lonlat(self.mask.x, self.mask.y);
                Some((lon, lat, self.mask.mast, self.mask.el_deg))
            },
            step_acc: self.step_acc,
            max_slope: self.rover.max_slope,
            gear_low: self.gear_low,
            radio: None,
            lag: Some((self.link.delay_s, self.lag_goal)),
            held: Some(Held { frost: self.rover.frost, thaw: self.rover.thaw, crust_cell: self.rover.crust_cell, jet_id: self.jet_id }),
            tiles: self.ground.generator().map(|g| (*g.tiles).clone()),
            orbiters: Some(self.orbiters.iter().enumerate().map(|(k, o)| OrbiterState { node: o.node, history: after(&o.history, k + 1), next_sample_t: o.next_sample_t, link_t: o.link_t, lag: (o.link.delay_s, o.lag_goal) }).collect()),
            mast: Some((self.mast, self.mast_goal, self.mast_cmd)),
        }
    }

    /// Rebuilds a game. `ground` must be a local frame around the saved position (any origin will do).
    pub fn restore(astro: Arc<crate::astro::Astro>, catalog: Arc<Catalog>, ground: Arc<dyn Ground>, st: SimState) -> Result<Sim, String> {
        validate(&st)?;
        let chaos = Chaos::new(st.level, st.seed);
        let (x, y) = ground.to_xy(st.lon, st.lat);
        let mut rover = Rover::new(&*ground, x, y, st.heading / DEG);
        rover.heading = st.heading;
        rover.speed = st.speed;
        rover.odometer = st.odometer;
        rover.health = st.health;
        rover.dead = st.dead.clone();
        rover.struggle = st.struggle;
        rover.power_use_w = st.power_use_w;
        rover.plan = Plan { offset: st.plan.0, since_check: st.plan.1, missed: st.plan.2, fresh: st.plan.3 };
        rover.max_slope = st.max_slope;
        if let Some(h) = st.held {
            (rover.frost, rover.thaw, rover.crust_cell) = (h.frost, h.thaw, h.crust_cell);
        }
        let n = st.cmds.len();
        if st.inflight.iter().chain(st.queue.iter()).any(|&i| i >= n) || st.exec.is_some_and(|(c, _)| c >= n) {
            return Err("damaged save: command index out of range".to_string());
        }
        if st.ring.is_empty() {
            return Err("damaged save: no poses".to_string());
        }
        for c in &st.cmds {
            if matches!(&c.kind, CmdKind::Drive { wps, .. } if wps.is_empty()) {
                return Err("damaged save: a drive command without waypoints".to_string());
            }
        }
        if let Some((c, w)) = st.exec {
            if w >= st.cmds[c].kind.route().len() {
                return Err("damaged save: the running command is not a route".to_string());
            }
        }
        let (mast, mast_goal, mast_cmd) = st.mast.unwrap_or((0.0, 0.0, None));
        let mut mask_samples = None;
        let mask = match st.mask {
            Some((lon, lat, saved_mast, el_deg)) => {
                if mast_goal != mast {
                    mask_samples = Some(crate::ground::HorizonSamples::new(&*ground, x, y));
                }
                let (mx, my) = ground.to_xy(lon, lat);
                HorizonMask { x: mx, y: my, mast: saved_mast, el_deg }
            }
            None => HorizonMask::measured(&*ground, x, y, mast, &mut mask_samples),
        };
        let mask_ground = ground.id();
        let grid_deg = ground.convergence(x, y) / DEG;
        let storm = crate::env::solar_storm(st.link_t, &chaos);
        let mut link = crate::comms::link_state_in(&astro, crate::clock::et_from_unix(st.link_t), st.lon, st.lat, rover.z, st.tau, &storm, &|az| mask.at(az - grid_deg)).ok_or("the planetary ephemeris does not cover the saved date")?;
        // a game saved while the delay of the polar relay was building up or dying away goes on from there
        let (lag, lag_goal) = st.lag.unwrap_or((link.delay_s, link.delay_s));
        link.owlt_s += lag - link.delay_s;
        link.delay_s = lag;
        let first_pending = |v: &[f64]| v.iter().position(|k| !k.is_finite()).unwrap_or(v.len());
        let hist_unsent = first_pending(&st.history.iter().map(|s| s.known).collect::<Vec<_>>());
        let track_unsent = first_pending(&st.track.iter().map(|s| s.known).collect::<Vec<_>>());
        let log_unsent = first_pending(&st.log.iter().map(|s| s.known).collect::<Vec<_>>());
        let mut pending_cmd = Vec::new();
        for (i, c) in st.cmds.iter().enumerate() {
            for (k, e) in c.events.iter().enumerate() {
                if !e.known.is_finite() {
                    pending_cmd.push((i, k));
                }
            }
        }
        let mut sim = Sim {
            astro,
            catalog,
            chaos,
            ground,
            factory: None,
            start_e: st.start_e,
            earth: st.earth,
            rover,
            cmds: st.cmds,
            inflight: st.inflight.into_iter().collect(),
            queue: st.queue.into_iter().collect(),
            exec: st.exec.map(|(cmd, wp)| Exec { cmd, wp }),
            speed_limit: st.speed_limit,
            gear_low: st.gear_low,
            mast,
            mast_goal,
            mast_cmd,
            history: st.history,
            hist_unsent,
            next_sample_t: st.next_sample_t,
            ring: st.ring.into_iter().collect::<VecDeque<_>>(),
            last_pose_t: st.last_pose_t,
            track: st.track,
            track_unsent,
            log: st.log,
            log_unsent,
            pending_cmd,
            lag_goal,
            link,
            link_t: st.link_t,
            down_since: st.down_since,
            mask,
            mask_ground,
            mask_samples,
            tau: st.tau,
            seen: st.seen.into_iter().collect::<HashSet<_>>(),
            ignored: st.ignored.into_iter().collect::<HashSet<_>>(),
            scan_t: st.scan_t,
            next_cmd_id: st.next_cmd_id,
            blackout: st.blackout,
            game_over: st.game_over,
            rebased: false,
            ground_gen: 0,
            silent: st.silent,
            async_rebase: false,
            rebase_req: None,
            rebase_pending: false,
            rebase_retry_t: f64::NEG_INFINITY,
            fast_forward: false,
            step_acc: st.step_acc,
            ff_limit_s: FF_LIMIT_S,
            jet_id: st.held.and_then(|h| h.jet_id),
            orbiters: Vec::new(),
            watch_rover: true,
        };
        if st.held.is_none() {
            sim.hold_last_sample();
        }
        // a save holds no gravity: it is worked out again from the positions, and the rover holds what its last sample read
        let astro = sim.astro.clone();
        regravitate(&astro.gravity, crate::gravity::Gauge::Ground, &mut sim.history);
        if let Some(last) = sim.history.last() {
            sim.rover.hold_gravity(last.v[ch::GRAVITY]);
        }
        // the link was down when the game was saved and is up now: what was stored arrives before anything new is stamped
        if sim.link.up() && sim.has_unsent() {
            sim.flush_downlink(sim.earth);
            sim.down_since = None;
        }
        match st.orbiters {
            Some(list) => {
                for o in list {
                    let mut link = sim.orbiter_link_at(o.link_t, o.node).ok_or("the planetary ephemeris does not cover the saved date")?;
                    let (lag, lag_goal) = o.lag;
                    link.owlt_s += lag - link.delay_s;
                    link.delay_s = lag;
                    let unsent = first_pending(&o.history.iter().map(|s| s.known).collect::<Vec<_>>());
                    let mut history = o.history;
                    regravitate(&astro.gravity, crate::gravity::Gauge::Orbit, &mut history);
                    let mut log = OrbiterLog { node: o.node, history, unsent, link, link_t: o.link_t, lag_goal, next_sample_t: o.next_sample_t };
                    // as for the rover: stored data whose way is open now arrive before anything new
                    log.flush(sim.earth);
                    sim.orbiters.push(log);
                }
            }
            None => sim.start_orbiters(sim.earth - PRE_HISTORY_S),
        }
        Ok(sim)
    }
}

/// Refuses a state that no game could have produced (a hand-made or damaged file that passed its checksum): numbers
/// that are not numbers, times that make the simulation wait for ever or catch up for ever, commands that would be
/// delivered twice.
fn validate(st: &SimState) -> Result<(), String> {
    let bad = |what: &str| Err(format!("damaged save: {}", what));
    let day = 86_400.0;
    let scalars = [
        st.level as f64, st.start_e, st.earth, st.lon, st.lat, st.heading, st.speed, st.odometer, st.health, st.struggle, st.power_use_w, st.plan.0, st.plan.1, st.speed_limit, st.next_sample_t, st.last_pose_t,
        st.link_t, st.tau as f64, st.anchor.0, st.anchor.1, st.step_acc, st.max_slope,
    ];
    if scalars.iter().any(|v| !v.is_finite()) || st.scan_t.is_nan() || st.down_since.is_some_and(|d| !d.is_finite()) {
        return bad("a number is not a number");
    }
    if st.lat.abs() > 90.0 || st.anchor.1.abs() > 90.0 || st.lon.abs() > 360.0 || st.speed < 0.0 || st.odometer < 0.0 || !(0.0..=100.0).contains(&st.health) || st.speed_limit <= 0.0 || !(0.0..=1.0).contains(&st.step_acc) {
        return bad("a value is out of range");
    }
    if !(SLOPE_MIN_DEG..=SLOPE_MAX_DEG).contains(&st.max_slope) {
        return bad("the climb ability is out of range");
    }
    if st.radio.is_some_and(|r| !(0.0..=crate::radio::MAX_LEVEL).contains(&r)) {
        return bad("the radio level is out of range");
    }
    if st.lag.is_some_and(|(now, goal)| ![now, goal].iter().all(|d| (0.0..=crate::comms::RELAY2_DELAY_S).contains(d))) {
        return bad("the relay delay is out of range");
    }
    if st.held.is_some_and(|h| !(0.0..=1.0).contains(&h.frost) || !(0.0..=1.0).contains(&h.thaw)) {
        return bad("the ice under the rover is out of range");
    }
    let mast_ok = |h: f64| (0.0..=MAST_MAX_M).contains(&h);
    if st.mast.is_some_and(|(h, goal, cmd)| !mast_ok(h) || !mast_ok(goal) || cmd.is_some_and(|c| !st.cmds.get(c).is_some_and(|c| matches!(c.kind, CmdKind::Mast(_)))))
        || st.ring.iter().any(|p| !mast_ok(p.mast as f64))
        || st.mask.as_ref().is_some_and(|m| !mast_ok(m.2 as f64) || m.3.iter().any(|e| !e.is_finite()))
    {
        return bad("the camera mast is out of range");
    }
    if st.tiles.as_ref().is_some_and(|s| s.fresh().iter().any(|f| !f.lon.is_finite() || !f.lat.is_finite() || f.lat.abs() > 90.0 || !s.contains(f.tile))) {
        return bad("an arrival of 5 m imagery is not a place of a tile of the ground");
    }
    // the clocks of the simulation never run ahead of the game, and the sampling of sensors keeps up with it
    if st.last_pose_t > st.earth + 1.0 || st.link_t > st.earth + 1.0 || st.scan_t > st.earth + 1.0 {
        return bad("a clock runs ahead of the game");
    }
    if !st.silent && (st.next_sample_t < st.earth - day || st.next_sample_t > st.earth + day) {
        return bad("the sensor clock is far from the game's");
    }
    let times_ok = |t: f64, known: f64| t.is_finite() && !known.is_nan();
    if st.history.iter().any(|s| !times_ok(s.t, s.known)) || st.track.iter().any(|s| !times_ok(s.t, s.known) || !s.v.lon.is_finite() || !s.v.lat.is_finite()) || st.log.iter().any(|s| !times_ok(s.t, s.known)) {
        return bad("a time is not a time");
    }
    if st.game_over.as_ref().is_some_and(|g| !times_ok(g.t, g.known)) {
        return bad("a time is not a time");
    }
    if st.ring.iter().any(|p| !p.pose.t.is_finite() || !p.pose.lon.is_finite() || !p.pose.lat.is_finite()) || st.ring.windows(2).any(|w| w[1].pose.t < w[0].pose.t) {
        return bad("the poses are not in order");
    }
    if let Some(b) = &st.blackout {
        if !b.from.is_finite() || b.to.is_some_and(|t| !t.is_finite()) || !b.shown_s.is_finite() || !b.skipped_s.is_finite() {
            return bad("a time is not a time");
        }
    }
    let mut ids = HashSet::new();
    for c in &st.cmds {
        let kind_ok = match &c.kind {
            CmdKind::Drive { wps, speed } => speed.is_finite() && wps.iter().all(|w| w.0.is_finite() && w.1.is_finite() && w.1.abs() <= 90.0),
            CmdKind::Speed(v) => v.is_finite(),
            CmdKind::Mast(h) => (0.0..=MAST_MAX_M).contains(h),
            CmdKind::Stop | CmdKind::Cancel(_) | CmdKind::Gear { .. } | CmdKind::Recover { plan: None } => true,
            CmdKind::Recover { plan: Some(p) } => p.lon.is_finite() && p.lat.is_finite() && p.lat.abs() <= 90.0 && p.speed.is_finite() && p.speed > 0.0,
        };
        if !kind_ok || !c.sent.is_finite() || !c.arrive.is_finite() || c.events.iter().any(|e| !times_ok(e.t, e.known)) {
            return bad("a command is not a command");
        }
        if !ids.insert(c.id) || c.id >= st.next_cmd_id {
            return bad("command numbers repeat");
        }
    }
    // each command is in at most one place: on its way, waiting, or running
    let mut placed = HashSet::new();
    let places = st.inflight.iter().chain(st.queue.iter()).copied().chain(st.exec.map(|(c, _)| c));
    if places.into_iter().any(|i| !placed.insert(i)) {
        return bad("a command is in two places");
    }
    if let Some(list) = &st.orbiters {
        // both orbiters, once each, in their order
        if list.iter().map(|o| o.node).ne(ORBITERS.iter().copied()) {
            return bad("the orbiters are not the two relay orbiters");
        }
        for o in list {
            if ![o.next_sample_t, o.link_t, o.lag.0, o.lag.1].iter().all(|v| v.is_finite()) || o.history.iter().any(|s| !times_ok(s.t, s.known)) {
                return bad("a time of an orbiter is not a time");
            }
            if ![o.lag.0, o.lag.1].iter().all(|d| (0.0..=crate::comms::MAX_RELAY_DELAY_S).contains(d)) {
                return bad("the relay delay of an orbiter is out of range");
            }
            if o.link_t > st.earth + 1.0 || o.next_sample_t < st.earth - day || o.next_sample_t > st.earth + day {
                return bad("the clock of an orbiter is far from the game's");
            }
        }
    }
    Ok(())
}

// -------------------------------------------------------------------------------------------------
// binary codec

struct W(Vec<u8>);

impl W {
    fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    fn bool(&mut self, v: bool) {
        self.u8(v as u8);
    }
    fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn f32(&mut self, v: f32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn f64(&mut self, v: f64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn len(&mut self, n: usize) {
        self.u32(n as u32);
    }
    fn str(&mut self, s: &str) {
        self.len(s.len());
        self.0.extend_from_slice(s.as_bytes());
    }
    fn opt_f64(&mut self, v: Option<f64>) {
        self.bool(v.is_some());
        self.f64(v.unwrap_or(0.0));
    }
    fn opt_str(&mut self, v: &Option<String>) {
        self.bool(v.is_some());
        if let Some(s) = v {
            self.str(s);
        }
    }
}

struct R<'a> {
    b: &'a [u8],
    i: usize,
}

type Res<T> = Result<T, String>;

impl<'a> R<'a> {
    fn take(&mut self, n: usize) -> Res<&'a [u8]> {
        if self.i + n > self.b.len() {
            return Err("damaged save: truncated".to_string());
        }
        let s = &self.b[self.i..self.i + n];
        self.i += n;
        Ok(s)
    }
    fn u8(&mut self) -> Res<u8> {
        Ok(self.take(1)?[0])
    }
    fn bool(&mut self) -> Res<bool> {
        Ok(self.u8()? != 0)
    }
    fn u32(&mut self) -> Res<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn u64(&mut self) -> Res<u64> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
    fn f32(&mut self) -> Res<f32> {
        Ok(f32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }
    fn f64(&mut self) -> Res<f64> {
        Ok(f64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }
    /// A length that cannot exceed what is left of the file (each element needs at least `min` bytes).
    fn len(&mut self, min: usize) -> Res<usize> {
        let n = self.u32()? as usize;
        if n.saturating_mul(min.max(1)) > self.b.len() - self.i {
            return Err("damaged save: bad length".to_string());
        }
        Ok(n)
    }
    fn str(&mut self) -> Res<String> {
        let n = self.len(1)?;
        String::from_utf8(self.take(n)?.to_vec()).map_err(|_| "damaged save: bad text".to_string())
    }
    fn opt_f64(&mut self) -> Res<Option<f64>> {
        let some = self.bool()?;
        let v = self.f64()?;
        Ok(some.then_some(v))
    }
    fn opt_str(&mut self) -> Res<Option<String>> {
        if self.bool()? {
            Ok(Some(self.str()?))
        } else {
            Ok(None)
        }
    }
}

fn fnv64(data: &[u8]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    for &b in data {
        h ^= b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

fn put_state(w: &mut W, s: &CmdState) {
    match s {
        CmdState::InFlight => w.u8(0),
        CmdState::Received => w.u8(1),
        CmdState::Executing => w.u8(2),
        CmdState::Completed => w.u8(3),
        CmdState::Aborted(m) => {
            w.u8(4);
            w.str(m);
        }
        CmdState::Cancelled => w.u8(5),
    }
}

fn get_state(r: &mut R) -> Res<CmdState> {
    Ok(match r.u8()? {
        0 => CmdState::InFlight,
        1 => CmdState::Received,
        2 => CmdState::Executing,
        3 => CmdState::Completed,
        4 => CmdState::Aborted(r.str()?),
        5 => CmdState::Cancelled,
        _ => return Err("damaged save: command state".to_string()),
    })
}

fn put_pose(w: &mut W, p: &RingPt) {
    let q = &p.pose;
    w.f64(q.t);
    w.f64(q.lon);
    w.f64(q.lat);
    for v in [q.alt, q.heading, q.pitch, q.roll, q.speed, p.use_w, p.health] {
        w.f32(v);
    }
    w.bool(q.link_up);
}

fn get_pose(r: &mut R) -> Res<RingPt> {
    let (t, lon, lat) = (r.f64()?, r.f64()?, r.f64()?);
    let (alt, heading, pitch, roll, speed, use_w, health) = (r.f32()?, r.f32()?, r.f32()?, r.f32()?, r.f32()?, r.f32()?, r.f32()?);
    let link_up = r.bool()?;
    Ok(RingPt { pose: Pose { t, lon, lat, alt, heading, pitch, roll, speed, link_up }, use_w, health, mast: 0.0 })
}

/// A save with every sample in it (no blocks).
pub fn encode(s: &SimState) -> Vec<u8> {
    encode_with(s, &[])
}

/// A save of the current version: the magic, the version, the length of the body and the body compressed (zstd), and
/// the checksum of all that. The body is what version 10 held (`put_body`: the histories are the samples after their
/// blocks) and then the blocks of each history (`put_blocks`).
fn encode_with(s: &SimState, blocks: &[Vec<SegRef>]) -> Vec<u8> {
    let mut w = W(Vec::with_capacity(s.history.len() * 160 + s.ring.len() * 60 + 4096));
    put_body(&mut w, s);
    put_blocks(&mut w, blocks);
    let mut out = Vec::with_capacity(w.0.len() / 3 + 64);
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&VERSION.to_le_bytes());
    out.extend_from_slice(&(w.0.len() as u64).to_le_bytes());
    zstd::stream::copy_encode(&w.0[..], &mut out, STATE_LEVEL).expect("compressing into memory cannot fail");
    let sum = fnv64(&out);
    out.extend_from_slice(&sum.to_le_bytes());
    out
}

/// The blocks of each history (version 11): how many histories, then for each how many blocks and each block's hash and
/// the times of its first and last samples.
fn put_blocks(w: &mut W, blocks: &[Vec<SegRef>]) {
    w.len(blocks.len());
    for list in blocks {
        w.len(list.len());
        for b in list {
            w.u64(b.hash);
            w.f64(b.t0);
            w.f64(b.t1);
        }
    }
}

fn get_blocks(r: &mut R) -> Res<Blocks> {
    let n = r.len(4)?;
    let mut out = Vec::with_capacity(n);
    for _ in 0..n {
        let m = r.len(24)?;
        let mut list = Vec::with_capacity(m);
        for _ in 0..m {
            list.push(SegRef { hash: r.u64()?, t0: r.f64()?, t1: r.f64()? });
        }
        out.push(list);
    }
    Ok(out)
}

/// Everything a save of version 10 holds after its version, in the order of the versions that added it.
fn put_body(w: &mut W, s: &SimState) {
    w.f32(s.level);
    w.u64(s.seed);
    for v in [s.start_e, s.earth, s.lon, s.lat, s.heading, s.speed, s.odometer, s.health, s.struggle, s.power_use_w, s.plan.0, s.plan.1, s.speed_limit, s.next_sample_t, s.last_pose_t, s.scan_t, s.link_t] {
        w.f64(v);
    }
    w.bool(s.plan.2);
    w.bool(s.plan.3);
    w.opt_str(&s.dead);
    w.u32(s.next_cmd_id);
    w.f32(s.tau);
    w.opt_f64(s.down_since);
    w.bool(s.silent);
    w.len(s.cmds.len());
    for c in &s.cmds {
        w.u32(c.id);
        match &c.kind {
            CmdKind::Drive { wps, speed } => {
                w.u8(0);
                w.f64(*speed);
                w.len(wps.len());
                for &(lo, la) in wps {
                    w.f64(lo);
                    w.f64(la);
                }
            }
            CmdKind::Stop => w.u8(1),
            CmdKind::Speed(v) => {
                w.u8(2);
                w.f64(*v);
            }
            CmdKind::Cancel(id) => {
                w.u8(3);
                w.u32(*id);
            }
            CmdKind::Gear { low } => {
                w.u8(4);
                w.bool(*low);
            }
            CmdKind::Mast(h) => {
                w.u8(6);
                w.f64(*h);
            }
            CmdKind::Recover { plan } => {
                w.u8(5);
                w.bool(plan.is_some());
                if let Some(p) = plan {
                    w.f64(p.lon);
                    w.f64(p.lat);
                    w.f64(p.speed);
                    w.bool(p.low_range);
                }
            }
        }
        w.f64(c.sent);
        w.f64(c.arrive);
        w.len(c.events.len());
        for e in &c.events {
            w.f64(e.t);
            w.f64(e.known);
            match &e.v {
                CmdEvent::State(st) => {
                    w.u8(0);
                    put_state(w, st);
                }
                CmdEvent::Reached(n) => {
                    w.u8(1);
                    w.u32(*n as u32);
                }
            }
        }
    }
    for list in [&s.inflight, &s.queue, &s.seen, &s.ignored] {
        w.len(list.len());
        for &i in list {
            w.u32(i as u32);
        }
    }
    w.bool(s.exec.is_some());
    let (ec, ew) = s.exec.unwrap_or((0, 0));
    w.u32(ec as u32);
    w.u32(ew as u32);
    w.len(s.history.len());
    for h in &s.history {
        w.f64(h.t);
        w.f64(h.known);
        for &v in h.v[..SAVED].iter() {
            w.f32(v);
        }
    }
    w.len(s.ring.len());
    for p in &s.ring {
        put_pose(w, p);
    }
    w.len(s.track.len());
    for t in &s.track {
        w.f64(t.t);
        w.f64(t.known);
        w.f64(t.v.lon);
        w.f64(t.v.lat);
        w.f32(t.v.alt);
    }
    w.len(s.log.len());
    for l in &s.log {
        w.f64(l.t);
        w.f64(l.known);
        w.u8(match l.v.level {
            Level::Info => 0,
            Level::Warn => 1,
            Level::Alert => 2,
        });
        w.str(&l.v.text);
    }
    match &s.blackout {
        Some(b) => {
            w.bool(true);
            w.f64(b.from);
            w.opt_f64(b.to);
            w.f64(b.shown_s);
            w.f64(b.skipped_s);
            w.u8(REASONS.iter().position(|r| *r == b.reason).unwrap_or(3) as u8);
        }
        None => w.bool(false),
    }
    match &s.game_over {
        Some(g) => {
            w.bool(true);
            w.f64(g.t);
            w.f64(g.known);
            w.str(&g.v);
        }
        None => w.bool(false),
    }
    w.f64(s.anchor.0);
    w.f64(s.anchor.1);
    // the mask per 10 degrees, as the versions before 9 had it; the full one is at the end
    match &s.mask {
        Some((lon, lat, _, el)) => {
            w.bool(true);
            w.f64(*lon);
            w.f64(*lat);
            for v in el.iter().step_by(MASK_N / 36) {
                w.f32(*v);
            }
        }
        None => w.bool(false),
    }
    w.f64(s.step_acc);
    w.f64(s.max_slope);
    w.bool(s.gear_low);
    w.f32(s.radio.unwrap_or(crate::radio::DEFAULT_LEVEL));
    match s.lag {
        Some((now, goal)) => {
            w.bool(true);
            w.f64(now);
            w.f64(goal);
        }
        None => w.bool(false),
    }
    match s.held {
        Some(h) => {
            w.bool(true);
            w.f64(h.frost);
            w.f64(h.thaw);
            w.bool(h.crust_cell.is_some());
            let (cx, cy) = h.crust_cell.unwrap_or((0, 0));
            w.u64(cx as u64);
            w.u64(cy as u64);
            w.bool(h.jet_id.is_some());
            w.u64(h.jet_id.unwrap_or(0) as u64);
        }
        None => w.bool(false),
    }
    match &s.tiles {
        Some(set) => {
            w.bool(true);
            let tiles = set.sorted();
            w.len(tiles.len());
            for t in tiles {
                w.u32(t.lon0 as u32);
                w.u32(t.lat0 as u32);
            }
            w.len(set.fresh().len());
            for f in set.fresh() {
                w.u32(f.tile.lon0 as u32);
                w.u32(f.tile.lat0 as u32);
                w.f64(f.lon);
                w.f64(f.lat);
            }
        }
        None => w.bool(false),
    }
    put_orbiters(w, &s.orbiters);
    put_mast(w, s);
    put_cameras(w, s);
}

/// The camera mast (version 9): its height, its goal and its command, the height in every pose, and the horizon mask per 2
/// degrees with the height it was made for.
fn put_mast(w: &mut W, s: &SimState) {
    let (h, goal, cmd) = s.mast.unwrap_or((0.0, 0.0, None));
    w.f64(h);
    w.f64(goal);
    w.bool(cmd.is_some());
    w.u64(cmd.unwrap_or(0) as u64);
    w.len(s.ring.len());
    for p in &s.ring {
        w.f32(p.mast);
    }
    match &s.mask {
        Some((_, _, mast, el)) => {
            w.bool(true);
            w.f32(*mast);
            for &v in el {
                w.f32(v);
            }
        }
        None => w.bool(false),
    }
}

/// The channels of the camera in every sample (version 10, `telemetry::CAMERA`): of the rover's history, then of the
/// history of each orbiter in the order of `put_orbiters`, each with its length.
fn put_cameras(w: &mut W, s: &SimState) {
    for h in std::iter::once(&s.history).chain(s.orbiters.iter().flatten().map(|o| &o.history)) {
        w.len(h.len());
        for x in h {
            for &v in &x.v[CAMERA] {
                w.f32(v);
            }
        }
    }
}

/// The records of the orbiters (version 8): whether there are any, then of each its node, its clocks, its delays and its
/// sensor history.
fn put_orbiters(w: &mut W, orbiters: &Option<Vec<OrbiterState>>) {
    let Some(list) = orbiters else {
        w.bool(false);
        return;
    };
    w.bool(true);
    w.len(list.len());
    for o in list {
        w.u8(match o.node {
            Node::Rover => 0,
            Node::Lmo => 1,
            Node::Mpo => 2,
        });
        for v in [o.next_sample_t, o.link_t, o.lag.0, o.lag.1] {
            w.f64(v);
        }
        w.len(o.history.len());
        for h in &o.history {
            w.f64(h.t);
            w.f64(h.known);
            for &v in h.v[..SAVED].iter() {
                w.f32(v);
            }
        }
    }
}

fn get_orbiters(r: &mut R) -> Res<Option<Vec<OrbiterState>>> {
    if !r.bool()? {
        return Ok(None);
    }
    let n = r.len(1 + 32 + 4)?;
    let mut list = Vec::with_capacity(n);
    for _ in 0..n {
        let node = match r.u8()? {
            1 => Node::Lmo,
            2 => Node::Mpo,
            _ => return Err("damaged save: not an orbiter".to_string()),
        };
        let (next_sample_t, link_t, lag, goal) = (r.f64()?, r.f64()?, r.f64()?, r.f64()?);
        let nh = r.len(16 + 4 * SAVED)?;
        let mut history = Vec::with_capacity(nh);
        for _ in 0..nh {
            let (t, known) = (r.f64()?, r.f64()?);
            let v = get_sample(r)?;
            history.push(Stamped { t, known, v });
        }
        list.push(OrbiterState { node, history, next_sample_t, link_t, lag: (lag, goal) });
    }
    Ok(Some(list))
}

/// The channels of one sample that a save holds (`SAVED`); the gravity is worked out again by `Sim::restore`.
fn get_sample(r: &mut R) -> Res<[f32; NCH]> {
    let mut v = [f32::NAN; NCH];
    for x in v[..SAVED].iter_mut() {
        *x = r.f32()?;
    }
    Ok(v)
}

/// The gravimeter's reading of every sample of a history that has none, from its position (see `telemetry::gravity_of`):
/// a save holds it only in its blocks. A rover that stands still has many samples at one place; they are worked out once.
fn regravitate(field: &crate::gravity::Field, gauge: crate::gravity::Gauge, history: &mut [Stamped<[f32; NCH]>]) {
    use rayon::prelude::*;
    history.par_chunks_mut(256).for_each(|part| {
        let mut last: Option<([u32; 3], f32)> = None;
        for s in part.iter_mut().filter(|s| s.v[ch::GRAVITY].is_nan()) {
            let key = [s.v[ch::LON].to_bits(), s.v[ch::LAT].to_bits(), s.v[ch::ALTITUDE].to_bits()];
            let g = match last {
                Some((k, g)) if k == key => g,
                _ => gravity_of(field, gauge, &s.v),
            };
            last = Some((key, g));
            s.v[ch::GRAVITY] = g;
        }
    });
}

/// A save that has all its samples in it (`encode`).
pub fn decode(bytes: &[u8]) -> Res<SimState> {
    decode_with(bytes, &|_| Err("damaged save: its samples are in blocks of its slot".to_string())).map(|(s, _)| s)
}

/// The samples of a block, as `read_block` reads them.
type BlockReader<'a> = dyn Fn(&SegRef) -> Res<Vec<Stamped<[f32; NCH]>>> + Sync + 'a;

/// A save with the samples of its blocks (read by `block`) before the ones it holds, and its blocks.
fn decode_with(bytes: &[u8], block: &BlockReader) -> Res<(SimState, Blocks)> {
    if bytes.len() < 28 || &bytes[..8] != MAGIC {
        return Err("not a saved game".to_string());
    }
    let (body, tail) = bytes.split_at(bytes.len() - 8);
    if fnv64(body) != u64::from_le_bytes(tail.try_into().unwrap()) {
        return Err("damaged save: checksum mismatch".to_string());
    }
    let version = u32::from_le_bytes(body[8..12].try_into().unwrap());
    if !(1..=VERSION).contains(&version) {
        return Err(format!("save version {} is not supported", version));
    }
    // from version 11 on the body is compressed
    let inflated: Vec<u8>;
    let mut r = if version >= 11 {
        let raw = u64::from_le_bytes(body[12..20].try_into().unwrap());
        inflated = zstd::stream::decode_all(&body[20..]).map_err(|_| "damaged save: it cannot be decompressed".to_string())?;
        if inflated.len() as u64 != raw {
            return Err("damaged save: truncated".to_string());
        }
        R { b: &inflated, i: 0 }
    } else {
        R { b: body, i: 12 }
    };
    let level = r.f32()?;
    let seed = r.u64()?;
    let mut f = [0.0f64; 17];
    for v in f.iter_mut() {
        *v = r.f64()?;
    }
    let (plan_missed, plan_fresh) = (r.bool()?, r.bool()?);
    let dead = r.opt_str()?;
    let next_cmd_id = r.u32()?;
    let tau = r.f32()?;
    let down_since = r.opt_f64()?;
    let silent = r.bool()?;
    let ncmd = r.len(24)?;
    let mut cmds = Vec::with_capacity(ncmd);
    for _ in 0..ncmd {
        let id = r.u32()?;
        let kind = match r.u8()? {
            0 => {
                let speed = r.f64()?;
                let n = r.len(16)?;
                let mut wps = Vec::with_capacity(n);
                for _ in 0..n {
                    wps.push((r.f64()?, r.f64()?));
                }
                CmdKind::Drive { wps, speed }
            }
            1 => CmdKind::Stop,
            2 => CmdKind::Speed(r.f64()?),
            3 => CmdKind::Cancel(r.u32()?),
            4 if version >= 4 => CmdKind::Gear { low: r.bool()? },
            6 if version >= 9 => CmdKind::Mast(r.f64()?),
            5 if version >= 4 => {
                let plan = if r.bool()? {
                    let (lon, lat, speed) = (r.f64()?, r.f64()?, r.f64()?);
                    Some(RecoverPlan { lon, lat, speed, low_range: r.bool()? })
                } else {
                    None
                };
                CmdKind::Recover { plan }
            }
            _ => return Err("damaged save: command kind".to_string()),
        };
        let (sent, arrive) = (r.f64()?, r.f64()?);
        let ne = r.len(17)?;
        let mut events = Vec::with_capacity(ne);
        for _ in 0..ne {
            let (t, known) = (r.f64()?, r.f64()?);
            let v = match r.u8()? {
                0 => CmdEvent::State(get_state(&mut r)?),
                1 => CmdEvent::Reached(r.u32()? as usize),
                _ => return Err("damaged save: command event".to_string()),
            };
            events.push(Stamped { t, known, v });
        }
        cmds.push(Command { id, kind, sent, arrive, events });
    }
    let mut lists: [Vec<usize>; 4] = Default::default();
    for l in lists.iter_mut() {
        let n = r.len(4)?;
        for _ in 0..n {
            l.push(r.u32()? as usize);
        }
    }
    let [inflight, queue, seen, ignored] = lists;
    let has_exec = r.bool()?;
    let (ec, ew) = (r.u32()? as usize, r.u32()? as usize);
    let nh = r.len(16 + 4 * SAVED)?;
    let mut history = Vec::with_capacity(nh);
    for _ in 0..nh {
        let (t, known) = (r.f64()?, r.f64()?);
        let v = get_sample(&mut r)?;
        history.push(Stamped { t, known, v });
    }
    let np = r.len(53)?;
    let mut ring = Vec::with_capacity(np);
    for _ in 0..np {
        ring.push(get_pose(&mut r)?);
    }
    let nt = r.len(36)?;
    let mut track = Vec::with_capacity(nt);
    for _ in 0..nt {
        let (t, known, lon, lat, alt) = (r.f64()?, r.f64()?, r.f64()?, r.f64()?, r.f32()?);
        track.push(Stamped { t, known, v: TrackPt { lon, lat, alt } });
    }
    let nl = r.len(21)?;
    let mut log = Vec::with_capacity(nl);
    for _ in 0..nl {
        let (t, known) = (r.f64()?, r.f64()?);
        let level = match r.u8()? {
            0 => Level::Info,
            1 => Level::Warn,
            _ => Level::Alert,
        };
        let text = r.str()?;
        log.push(Stamped { t, known, v: LogLine { level, text } });
    }
    let blackout = if r.bool()? {
        let (from, to, shown_s, skipped_s) = (r.f64()?, r.opt_f64()?, r.f64()?, r.f64()?);
        let reason = REASONS[(r.u8()? as usize).min(REASONS.len() - 1)];
        Some(Blackout { from, to, shown_s, reason, skipped_s })
    } else {
        None
    };
    let game_over = if r.bool()? {
        let (t, known, v) = (r.f64()?, r.f64()?, r.str()?);
        Some(Stamped { t, known, v })
    } else {
        None
    };
    // version 1 saves have no anchor (the frame was centred on the rover) and no horizon mask
    let (anchor, mask) = if version >= 2 {
        let anchor = (r.f64()?, r.f64()?);
        let mask = if r.bool()? {
            let (lon, lat) = (r.f64()?, r.f64()?);
            let mut el = [0.0f32; 36];
            for v in el.iter_mut() {
                *v = r.f32()?;
            }
            Some((lon, lat, 0.0, HorizonMask::from_samples(0.0, 0.0, 0.0, &el).el_deg))
        } else {
            None
        };
        (anchor, mask)
    } else {
        ((f[2], f[3]), None)
    };
    // saves before version 3 do not know the remainder of a step
    let step_acc = if version >= 3 { r.f64()? } else { 0.0 };
    // saves before version 4 know neither the climb ability nor the low range: the rover is as it always was
    let (max_slope, gear_low) = if version >= 4 { (r.f64()?, r.bool()?) } else { (SLOPE_DEFAULT_DEG, false) };
    // saves before version 5 do not know the radio level: it stays what it is in the run that loads them
    let radio = if version >= 5 { Some(r.f32()?) } else { None };
    // saves before version 6 do not know the delay of the polar relay at the moment of the save
    let lag = if version >= 6 && r.bool()? { Some((r.f64()?, r.f64()?)) } else { None };
    // saves before version 7 do not know what the rover held of the ice between two samples
    let held = if version >= 7 && r.bool()? {
        let (frost, thaw) = (r.f64()?, r.f64()?);
        let has_cell = r.bool()?;
        let cell = (r.u64()? as i64, r.u64()? as i64);
        let has_jet = r.bool()?;
        let jet = r.u64()? as i64;
        Some(Held { frost, thaw, crust_cell: has_cell.then_some(cell), jet_id: has_jet.then_some(jet) })
    } else {
        None
    };
    let tiles = if version >= 7 && r.bool()? {
        let tile = |r: &mut R| -> Res<TileId> {
            let (lon0, lat0) = (r.u32()? as i32, r.u32()? as i32);
            TileId::parse(&TileId { lon0, lat0 }.name()).filter(|t| *t == TileId { lon0, lat0 }).ok_or_else(|| "damaged save: not a CTX tile".to_string())
        };
        let n = r.len(8)?;
        let mut tiles = Vec::with_capacity(n);
        for _ in 0..n {
            tiles.push(tile(&mut r)?);
        }
        let n = r.len(24)?;
        let mut fresh = Vec::with_capacity(n);
        for _ in 0..n {
            let t = tile(&mut r)?;
            fresh.push(Fresh { tile: t, lon: r.f64()?, lat: r.f64()? });
        }
        Some(TileSet::from_parts(tiles, fresh))
    } else {
        None
    };
    // saves before version 8 have no records of the orbiters
    let orbiters = if version >= 8 { get_orbiters(&mut r)? } else { None };
    // saves before version 9 have no camera mast: it is down, and their horizon mask is the one of the camera of the rover
    let mut mask = mask;
    let mast = if version >= 9 {
        let (h, goal) = (r.f64()?, r.f64()?);
        let has_cmd = r.bool()?;
        let cmd = r.u64()?;
        let cmd = if has_cmd { Some(usize::try_from(cmd).map_err(|_| "damaged save: the command of the mast".to_string())?) } else { None };
        if r.len(4)? != ring.len() {
            return Err("damaged save: the heights of the mast".to_string());
        }
        for p in ring.iter_mut() {
            p.mast = r.f32()?;
        }
        if r.bool()? {
            let m = r.f32()?;
            let mut el = [0.0f32; MASK_N];
            for v in el.iter_mut() {
                *v = r.f32()?;
            }
            let Some((lon, lat, ..)) = mask else { return Err("damaged save: a horizon mask without its place".to_string()) };
            mask = Some((lon, lat, m, el));
        }
        Some((h, goal, cmd))
    } else {
        None
    };
    // saves before version 10 have no readings of the camera: their samples have none
    let mut orbiters = orbiters;
    if version >= 10 {
        for h in std::iter::once(&mut history).chain(orbiters.iter_mut().flatten().map(|o| &mut o.history)) {
            if r.len(4 * CAMERA.len())? != h.len() {
                return Err("damaged save: the readings of the camera".to_string());
            }
            for s in h.iter_mut() {
                for v in &mut s.v[CAMERA] {
                    *v = r.f32()?;
                }
            }
        }
    }
    let blocks = if version >= 11 { get_blocks(&mut r)? } else { Vec::new() };
    let mut st = SimState {
        level,
        seed,
        start_e: f[0],
        earth: f[1],
        lon: f[2],
        lat: f[3],
        heading: f[4],
        speed: f[5],
        odometer: f[6],
        health: f[7],
        dead,
        struggle: f[8],
        power_use_w: f[9],
        plan: (f[10], f[11], plan_missed, plan_fresh),
        cmds,
        inflight,
        queue,
        exec: has_exec.then_some((ec, ew)),
        speed_limit: f[12],
        next_cmd_id,
        history,
        next_sample_t: f[13],
        ring,
        last_pose_t: f[14],
        track,
        log,
        seen,
        ignored,
        scan_t: f[15],
        link_t: f[16],
        down_since,
        tau,
        blackout,
        game_over,
        silent,
        anchor,
        mask,
        step_acc,
        max_slope,
        gear_low,
        radio,
        lag,
        held,
        tiles,
        orbiters,
        mast,
    };
    put_back_blocks(&mut st, &blocks, block)?;
    Ok((st, blocks))
}

/// Puts the samples of the blocks of each history (read by `block`, all at once on all the cores) before the samples the
/// save holds of it, and checks that they follow each other.
fn put_back_blocks(st: &mut SimState, blocks: &[Vec<SegRef>], block: &BlockReader) -> Res<()> {
    use rayon::prelude::*;
    if blocks.iter().all(|b| b.is_empty()) {
        return Ok(());
    }
    if blocks.len() != 1 + st.orbiters.as_ref().map_or(0, |o| o.len()) {
        return Err("damaged save: the blocks are not those of its histories".to_string());
    }
    let all: Vec<&SegRef> = blocks.iter().flatten().collect();
    let mut read = all.par_iter().map(|b| block(b)).collect::<Res<Vec<_>>>()?.into_iter();
    let histories = std::iter::once(&mut st.history).chain(st.orbiters.iter_mut().flatten().map(|o| &mut o.history));
    for (list, h) in blocks.iter().zip(histories) {
        let mut whole = Vec::with_capacity(list.len() * SEG + h.len());
        for _ in list {
            whole.extend(read.next().expect("one read per block"));
        }
        whole.append(h);
        // each block follows the one before it, and the samples after the last follow it
        if (1..=list.len()).map(|k| k * SEG).any(|i| i < whole.len() && whole[i - 1].t >= whole[i].t) {
            return Err("damaged save: the blocks of a history are not in order".to_string());
        }
        *h = whole;
    }
    Ok(())
}

// -------------------------------------------------------------------------------------------------
// slots on disk

#[derive(Clone, Debug)]
pub struct SlotInfo {
    pub slot: u32,
    pub label: String,
    /// The name of the game the save belongs to (empty in the saves of the versions before games had names).
    pub game: String,
    /// Wall-clock time of the save (UTC text).
    pub saved: String,
    /// Earth date of the game at the time of the save.
    pub game_time: String,
    pub lon: f64,
    pub lat: f64,
    pub odometer_km: f64,
    pub health: f64,
    pub level: f32,
    pub dead: bool,
}

pub fn slot_dir(root: &Path, slot: u32) -> PathBuf {
    root.join(format!("slot{}", slot))
}

fn meta_text(s: &SimState, label: &str, game: &str) -> String {
    format!(
        "label={}\ngame={}\nsaved={}\ngame_time={}\nlon={:.6}\nlat={:.6}\nodometer_km={:.3}\nhealth={:.1}\nlevel={}\nseed={}\ncommands={}\ndead={}\n",
        label.replace('\n', " "),
        game.replace('\n', " "),
        crate::clock::format_utc(crate::clock::now_unix()),
        crate::clock::format_utc(s.earth),
        s.lon,
        s.lat,
        s.odometer / 1000.0,
        s.health,
        s.level,
        s.seed,
        s.cmds.len(),
        s.dead.is_some()
    )
}

/// Saves a game into a slot. `radio` is the radio level that goes with it.
pub fn save_slot(sim: &Sim, radio: f32, root: &Path, slot: u32, label: &str) -> Result<(), String> {
    save_game(sim, radio, root, slot, label, "")
}

/// Saves a game into a slot with the name of the game it belongs to (`game`), which a load gives back (`SlotInfo::game`)
/// so that the game goes on with its own autosave.
pub fn save_game(sim: &Sim, radio: f32, root: &Path, slot: u32, label: &str, game: &str) -> Result<(), String> {
    snapshot(sim, radio, None, root, slot, label, game).write().map(|_| ())
}

/// A game taken for a save into a slot (`snapshot`), written by `Snapshot::write` on any thread.
pub struct Snapshot {
    state: SimState,
    /// The blocks of each history that the slot holds already: `state` has the samples after them.
    have: Blocks,
    root: PathBuf,
    slot: u32,
    label: String,
    game: String,
    report: String,
}

/// What a save wrote: the blocks of each history that the slot holds now, and the bytes that went to disk.
#[derive(Clone, Debug)]
pub struct Written {
    pub blocks: Blocks,
    pub bytes: u64,
}

/// Takes a game for a save into a slot, on the thread of the game. The blocks of its histories that the slot holds already
/// (`have`: what the last save into it or the load from it gave, of this very game) are not copied, so that taking even a
/// game of many months is quick; a block whose file is not in the slot any more, or whose samples are not the game's, is.
pub fn snapshot(sim: &Sim, radio: f32, have: Option<&Blocks>, root: &Path, slot: u32, label: &str, game: &str) -> Snapshot {
    let dir = slot_dir(root, slot);
    let histories = std::iter::once(&sim.history).chain(sim.orbiters.iter().map(|o| &o.history));
    let have: Blocks = histories
        .enumerate()
        .map(|(i, h)| {
            let list = have.and_then(|b| b.get(i)).map_or(&[][..], |l| &l[..]);
            let still = |j: usize, b: &SegRef| h.len() >= (j + 1) * SEG && h[j * SEG].t == b.t0 && h[(j + 1) * SEG - 1].t == b.t1 && dir.join(seg_name(b.hash)).is_file();
            list.iter().enumerate().take_while(|(j, b)| still(*j, b)).map(|(_, b)| *b).collect()
        })
        .collect();
    let skip: Vec<usize> = have.iter().map(|l| l.len() * SEG).collect();
    let mut state = sim.state_after(&skip);
    state.radio = Some(crate::radio::clamp_level(radio));
    let t = sim.view_time();
    let seen = sim.ring_at(t);
    let report = format!(
        "view_lon={:.6}\nview_lat={:.6}\nview_odometer_km={:.3}\nview_health={:.1}\nview_dead={}\n",
        seen.pose.lon, seen.pose.lat, sim.odometer_at(t) / 1000.0, seen.health, sim.game_over().is_some()
    );
    Snapshot { state, have, root: root.to_path_buf(), slot, label: label.to_string(), game: game.to_string(), report }
}

impl Snapshot {
    /// A state to save whole (its histories have all their samples).
    #[cfg(test)]
    fn of_state(state: &SimState, root: &Path, slot: u32, label: &str, game: &str) -> Snapshot {
        let n = 1 + state.orbiters.as_ref().map_or(0, |o| o.len());
        Snapshot { state: state.clone(), have: vec![Vec::new(); n], root: root.to_path_buf(), slot, label: label.to_string(), game: game.to_string(), report: String::new() }
    }

    pub fn slot(&self) -> u32 {
        self.slot
    }

    /// Writes the save: the blocks of samples that settled since the slot's last save (or a link to the same block in
    /// another slot), then the state and the summary, then removes the blocks no save of the slot needs any more.
    pub fn write(self) -> Result<Written, String> {
        self.write_for_game().map(|(_, written)| written)
    }

    pub(crate) fn write_for_game(self) -> Result<(u32, Written), String> {
        use rayon::prelude::*;
        let Snapshot { mut state, have, root, mut slot, label, game, report } = self;
        if !is_manual(slot) && !is_auto(slot) {
            return Err(format!("slot {} does not exist (0..{}, {} and up)", slot, MAX_SLOT, AUTO_FIRST));
        }
        // A different game may have claimed this first autosave since the snapshot was taken.
        let (dir, _lock) = loop {
            let dir = slot_dir(&root, slot);
            std::fs::create_dir_all(&dir).map_err(|e| format!("cannot create {}: {}", dir.display(), e))?;
            let lock = SlotLock::take(&dir)?;
            if slot < AUTO_FIRST || game.is_empty() || !dir.join("state.bin").try_exists().map_err(|e| format!("cannot check {}: {}", dir.display(), e))? {
                break (dir, lock);
            }
            let meta = std::fs::read_to_string(dir.join("meta.txt")).map_err(|e| format!("cannot check the game in {}: {}", dir.display(), e))?;
            if meta.lines().find_map(|l| l.strip_prefix("game=")) == Some(game.as_str()) {
                break (dir, lock);
            }
            let next = auto_slot(&root, &game);
            if next == slot { return Err(format!("cannot find a free autosave slot for {}", game)); }
            slot = next;
        };
        if let Some(b) = have.iter().flatten().find(|b| !dir.join(seg_name(b.hash)).is_file()) {
            return Err(format!("a block of the histories ({}) is not in {} any more", seg_name(b.hash), dir.display()));
        }
        // the full blocks of settled samples at the start of what was taken of each history
        let settled = state.earth - SETTLED_S;
        let histories: Vec<&Vec<Stamped<[f32; NCH]>>> = std::iter::once(&state.history).chain(state.orbiters.iter().flatten().map(|o| &o.history)).collect();
        if histories.len() != have.len() {
            return Err("the blocks of the save are not those of its histories".to_string());
        }
        let ready = |h: &[Stamped<[f32; NCH]>]| h.chunks_exact(SEG).take_while(|b| b.iter().all(|s| s.known.is_finite() && s.known <= settled)).count();
        let counts: Vec<usize> = histories.iter().map(|h| ready(h)).collect();
        let jobs: Vec<(usize, usize)> = counts.iter().enumerate().flat_map(|(i, &n)| (0..n).map(move |j| (i, j))).collect();
        let made = jobs
            .par_iter()
            .map(|&(i, j)| {
                let b = &histories[i][j * SEG..(j + 1) * SEG];
                let raw = block_bytes(b);
                let hash = hash64(&raw);
                let bytes = write_block(&root, &dir, hash, &raw)?;
                Ok((SegRef { hash, t0: b[0].t, t1: b[SEG - 1].t }, bytes))
            })
            .collect::<Result<Vec<_>, String>>()?;
        let mut blocks = have;
        let mut bytes = 0;
        for (&(i, _), (b, n)) in jobs.iter().zip(made) {
            blocks[i].push(b);
            bytes += n;
        }
        let state_histories = std::iter::once(&mut state.history).chain(state.orbiters.iter_mut().flatten().map(|o| &mut o.history));
        for (h, n) in state_histories.zip(&counts) {
            h.drain(..n * SEG);
        }
        let bin = encode_with(&state, &blocks);
        bytes += bin.len() as u64;
        let meta = meta_text(&state, &label, &game) + &report;
        replace_files(&dir, &[("state.bin", &bin[..]), ("meta.txt", meta.as_bytes())])?;
        // the blocks of the earlier saves of the slot that this one does not hold (another game's, a branch's)
        let keep: HashSet<String> = blocks.iter().flatten().map(|b| seg_name(b.hash)).collect();
        if let Ok(list) = std::fs::read_dir(&dir) {
            for e in list.flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                if is_block_name(&name) && !keep.contains(&name) {
                    let _ = std::fs::remove_file(e.path());
                }
            }
        }
        Ok((slot, Written { blocks, bytes }))
    }
}

/// Whether a file name is that of a block (`seg_name`).
fn is_block_name(name: &str) -> bool {
    name.strip_prefix("seg-").and_then(|r| r.strip_suffix(".bin")).is_some_and(|h| h.len() == 16 && h.bytes().all(|c| c.is_ascii_hexdigit()))
}

/// A 64-bit hash of bytes, word by word (the name of a block, and the check of what is read back).
fn hash64(data: &[u8]) -> u64 {
    let mix = |mut h: u64| {
        h ^= h >> 33;
        h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
        h ^= h >> 33;
        h = h.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
        h ^ (h >> 33)
    };
    let mut h = 0x9e37_79b9_7f4a_7c15u64 ^ data.len() as u64;
    let mut words = data.chunks_exact(8);
    for w in &mut words {
        h = (h ^ u64::from_le_bytes(w.try_into().unwrap())).wrapping_mul(0x9e37_79b9_7f4a_7c15).rotate_left(31);
    }
    for &b in words.remainder() {
        h = (h ^ b as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15).rotate_left(31);
    }
    mix(h)
}

/// The bytes of a sample in a block: the time, the time it reached Earth and every channel.
const SAMPLE_BYTES: usize = 16 + 4 * NCH;

/// The samples of a block as bytes, column by column (the times, the times they reached Earth, then each channel), and in
/// each column the first bytes of all its values, then the second bytes...: bytes next to each other are alike, and
/// compress well.
fn block_bytes(b: &[Stamped<[f32; NCH]>]) -> Vec<u8> {
    let n = b.len();
    let mut out = vec![0u8; n * SAMPLE_BYTES];
    let column = |out: &mut [u8], width: usize, value: &dyn Fn(usize) -> u64| {
        for i in 0..n {
            let v = value(i);
            for k in 0..width {
                out[k * n + i] = (v >> (8 * k)) as u8;
            }
        }
    };
    let (times, rest) = out.split_at_mut(16 * n);
    column(&mut times[..8 * n], 8, &|i| b[i].t.to_bits());
    column(&mut times[8 * n..], 8, &|i| b[i].known.to_bits());
    for (c, col) in rest.chunks_exact_mut(4 * n).enumerate() {
        column(col, 4, &|i| b[i].v[c].to_bits() as u64);
    }
    out
}

/// The samples of the bytes of a block (`block_bytes`).
fn block_samples(raw: &[u8], n: usize) -> Res<Vec<Stamped<[f32; NCH]>>> {
    if raw.len() != n * SAMPLE_BYTES {
        return Err("damaged save: a block of samples has the wrong size".to_string());
    }
    let get = |at: usize, width: usize, i: usize| (0..width).fold(0u64, |v, k| v | (raw[at + k * n + i] as u64) << (8 * k));
    let mut out: Vec<Stamped<[f32; NCH]>> = (0..n).map(|i| Stamped { t: f64::from_bits(get(0, 8, i)), known: f64::from_bits(get(8 * n, 8, i)), v: [0.0; NCH] }).collect();
    for c in 0..NCH {
        let at = 16 * n + 4 * n * c;
        for (i, s) in out.iter_mut().enumerate() {
            s.v[c] = f32::from_bits(get(at, 4, i) as u32);
        }
    }
    Ok(out)
}

/// Writes a block into the slot directory `dir` unless it is there; a block that another slot holds is linked to (a game
/// saved into another slot), else it is compressed and written. The bytes written.
fn write_block(root: &Path, dir: &Path, hash: u64, raw: &[u8]) -> Result<u64, String> {
    let name = seg_name(hash);
    let path = dir.join(&name);
    if path.is_file() {
        return Ok(0);
    }
    for slot in slot_numbers(root) {
        let other = slot_dir(root, slot).join(&name);
        if other != path && other.is_file() && std::fs::hard_link(&other, &path).is_ok() {
            return Ok(0);
        }
    }
    let mut bytes = Vec::with_capacity(raw.len() / 3 + 32);
    bytes.extend_from_slice(SEG_MAGIC);
    bytes.extend_from_slice(&((raw.len() / SAMPLE_BYTES) as u32).to_le_bytes());
    bytes.extend_from_slice(&hash.to_le_bytes());
    zstd::stream::copy_encode(raw, &mut bytes, SEG_LEVEL).map_err(|e| format!("cannot compress {}: {}", name, e))?;
    let tmp = write_beside(&path, &bytes)?;
    std::fs::rename(&tmp, &path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        format!("cannot finish {}: {}", path.display(), e)
    })?;
    Ok(bytes.len() as u64)
}

/// The samples of a block of the slot directory `dir`, checked against its name and its place in the history.
fn read_block(dir: &Path, b: &SegRef) -> Res<Vec<Stamped<[f32; NCH]>>> {
    let path = dir.join(seg_name(b.hash));
    let bytes = std::fs::read(&path).map_err(|e| format!("damaged save: cannot read {}: {}", path.display(), e))?;
    let bad = || format!("damaged save: {} is damaged", path.display());
    if bytes.len() < 20 || &bytes[..8] != SEG_MAGIC || u64::from_le_bytes(bytes[12..20].try_into().unwrap()) != b.hash {
        return Err(bad());
    }
    let n = u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize;
    let raw = zstd::stream::decode_all(&bytes[20..]).map_err(|_| bad())?;
    if n != SEG || raw.len() != n * SAMPLE_BYTES || hash64(&raw) != b.hash {
        return Err(bad());
    }
    let samples = block_samples(&raw, n)?;
    if samples[0].t != b.t0 || samples[n - 1].t != b.t1 {
        return Err(bad());
    }
    Ok(samples)
}

/// The autosave slot of the game named `game`: the one that holds it already, else the first free one from AUTO_FIRST
/// up (there is no last one: every game keeps its own autosave, another game's is never taken).
pub fn auto_slot(root: &Path, game: &str) -> u32 {
    let autos: Vec<SlotInfo> = list_slots(root).into_iter().filter(|s| s.slot >= AUTO_FIRST).collect();
    if let Some(s) = autos.iter().find(|s| s.game == game) {
        return s.slot;
    }
    (AUTO_FIRST..=u32::MAX).find(|n| !autos.iter().any(|s| s.slot == *n)).unwrap_or(u32::MAX)
}

static WRITES: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Writes `bytes` to a file of its own beside `path` (`<name>.tmp-<process>-<number>`) and flushes it to disk: two
/// programs saving at once never write into the same file.
fn write_beside(path: &Path, bytes: &[u8]) -> Result<PathBuf, String> {
    use std::io::Write;
    let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let tmp = path.with_file_name(format!("{}.tmp-{}-{}", name, std::process::id(), WRITES.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
    match std::fs::File::create(&tmp).and_then(|mut f| f.write_all(bytes).and_then(|_| f.sync_all())) {
        Ok(()) => Ok(tmp),
        Err(e) => {
            let _ = std::fs::remove_file(&tmp);
            Err(format!("cannot write {}: {}", tmp.display(), e))
        }
    }
}

/// Replaces the files (name, content) of `dir`. Every file is written out beside its place first, and only then are
/// they renamed over the old ones: a file that cannot be written (the disk is full) fails the save with all of them as
/// they were, and a reader sees an old file or a new one, never a mix.
fn replace_files(dir: &Path, files: &[(&str, &[u8])]) -> Result<(), String> {
    let mut written: Vec<(PathBuf, PathBuf)> = Vec::new();
    let mut outcome = Ok(());
    for (name, bytes) in files {
        let path = dir.join(name);
        match write_beside(&path, bytes) {
            Ok(tmp) => written.push((tmp, path)),
            Err(e) => {
                outcome = Err(e);
                break;
            }
        }
    }
    if outcome.is_ok() {
        outcome = written.iter().try_for_each(|(tmp, path)| std::fs::rename(tmp, path).map_err(|e| format!("cannot finish the save: {}", e)));
    }
    // nothing stays behind that was not renamed
    for (tmp, _) in &written {
        let _ = std::fs::remove_file(tmp);
    }
    outcome
}

static SAVING: Mutex<Vec<Arc<Path>>> = Mutex::new(Vec::new());
static SLOT_FREE: Condvar = Condvar::new();

struct SlotTurn(Arc<Path>);

impl Drop for SlotTurn {
    fn drop(&mut self) {
        SAVING.lock().unwrap_or_else(|e| e.into_inner()).retain(|p| !Arc::ptr_eq(&self.0, p));
        SLOT_FREE.notify_all();
    }
}

struct SlotLock {
    _file: std::fs::File,
    _turn: SlotTurn,
}

const LOCK_FILE: &str = "save.lock";
const LOCK_WAIT: std::time::Duration = std::time::Duration::from_secs(10);

impl SlotLock {
    fn take(dir: &Path) -> Result<SlotLock, String> {
        SlotLock::take_for(dir, LOCK_WAIT)
    }

    fn take_for(dir: &Path, wait: std::time::Duration) -> Result<SlotLock, String> {
        // A writer saving repeatedly could take flock again before any sleeping waiter ran.
        let t0 = std::time::Instant::now();
        let busy = || format!("{} is being saved by another program", dir.display());
        let turn = SlotTurn(Arc::from(dir));
        let mut pending = SAVING.lock().unwrap_or_else(|e| e.into_inner());
        pending.push(turn.0.clone());
        let (pending, timeout) = SLOT_FREE.wait_timeout_while(pending, wait, |q| {
            q.iter().find(|p| p.as_ref() == dir).is_some_and(|p| !Arc::ptr_eq(&turn.0, p))
        }).unwrap_or_else(|e| e.into_inner());
        drop(pending);
        if timeout.timed_out() { return Err(busy()); }
        let path = dir.join(LOCK_FILE);
        let file = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(&path).map_err(|e| format!("cannot open {}: {}", path.display(), e))?;
        loop {
            match file.try_lock() {
                Err(std::fs::TryLockError::WouldBlock) if t0.elapsed() < wait => std::thread::sleep(std::time::Duration::from_millis(10)),
                Err(std::fs::TryLockError::WouldBlock) => return Err(busy()),
                Err(std::fs::TryLockError::Error(e)) if e.kind() != std::io::ErrorKind::Unsupported => return Err(format!("cannot lock {}: {}", path.display(), e)),
                _ => return Ok(SlotLock { _file: file, _turn: turn }),
            }
        }
    }
}

#[cfg(test)]
fn save_state(state: &SimState, root: &Path, slot: u32, label: &str) -> Result<(), String> {
    save_state_of(state, root, slot, label, "")
}

#[cfg(test)]
fn save_state_of(state: &SimState, root: &Path, slot: u32, label: &str, game: &str) -> Result<(), String> {
    Snapshot::of_state(state, root, slot, label, game).write().map(|_| ())
}

pub fn load_slot(root: &Path, slot: u32) -> Result<SimState, String> {
    load_slot_blocks(root, slot).map(|(s, _)| s)
}

/// A saved game and the blocks of its histories that its slot holds (for the next save into it: `snapshot`).
pub fn load_slot_blocks(root: &Path, slot: u32) -> Result<(SimState, Blocks), String> {
    let dir = slot_dir(root, slot);
    let path = dir.join("state.bin");
    let bytes = std::fs::read(&path).map_err(|e| format!("cannot read {}: {}", path.display(), e))?;
    decode_with(&bytes, &|b| read_block(&dir, b))
}

/// Whether a file of a slot directory is one of the game's own: the two files of a save, its blocks of samples, what an
/// interrupted save left beside them (`state.bin.tmp-<process>-<number>`, see `write_beside`) and the lock.
fn is_slot_file(name: &str) -> bool {
    let temporary = |base: &str| {
        name.strip_prefix(base).and_then(|r| r.strip_prefix(".tmp-")).is_some_and(|r| {
            let parts: Vec<&str> = r.split('-').collect();
            parts.len() == 2 && parts.iter().all(|p| !p.is_empty() && p.bytes().all(|c| c.is_ascii_digit()))
        })
    };
    let block_tmp = name.split_once(".tmp-").is_some_and(|(base, _)| is_block_name(base) && temporary(base));
    name == "state.bin" || name == "meta.txt" || name == LOCK_FILE || temporary("state.bin") || temporary("meta.txt") || is_block_name(name) || block_tmp
}

pub fn delete_slot(root: &Path, slot: u32) -> Result<(), String> {
    let dir = slot_dir(root, slot);
    // (a directory that cannot be looked at is not one that is not there)
    match dir.try_exists() {
        Ok(false) => return Ok(()),
        Ok(true) => {}
        Err(e) => return Err(format!("cannot look at {}: {}", dir.display(), e)),
    }
    // the lock file and the directory stay: a save that waits for the lock has that very file open and writes into that
    // very directory, so removing either would lose the save, or let two programs write the slot at once
    let _lock = SlotLock::take(&dir)?;
    // the state goes first, and a state that stays stops the delete: a slot that is still listed keeps its summary
    let state = dir.join("state.bin");
    match std::fs::remove_file(&state) {
        Err(err) if err.kind() != std::io::ErrorKind::NotFound => return Err(format!("cannot remove {}: {}", state.display(), err)),
        _ => {}
    }
    let mut failed = None;
    for e in std::fs::read_dir(&dir).map_err(|e| format!("cannot read {}: {}", dir.display(), e))? {
        let e = e.map_err(|e| format!("cannot read {}: {}", dir.display(), e))?;
        let name = e.file_name().to_string_lossy().to_string();
        if name != LOCK_FILE && is_slot_file(&name) {
            match std::fs::remove_file(e.path()) {
                Err(err) if err.kind() != std::io::ErrorKind::NotFound => {
                    failed.get_or_insert(format!("cannot remove {}: {}", e.path().display(), err));
                }
                _ => {}
            }
        }
    }
    failed.map_or(Ok(()), Err)
}

/// Slot summaries as received on Earth. Older saves have only the actual rover state.
pub(crate) fn operator_slots(root: &Path) -> Vec<SlotInfo> {
    read_slots(root, true)
}

/// The saved games: the manual slots and the autosaves (0 and AUTO_FIRST and up), by slot.
pub fn list_slots(root: &Path) -> Vec<SlotInfo> {
    read_slots(root, false)
}

fn read_slots(root: &Path, operator: bool) -> Vec<SlotInfo> {
    let mut out = Vec::new();
    for slot in slot_numbers(root) {
        let dir = slot_dir(root, slot);
        if !dir.join("state.bin").exists() {
            continue;
        }
        let meta = std::fs::read_to_string(dir.join("meta.txt")).unwrap_or_default();
        let get = |k: &str| meta.lines().find_map(|l| l.strip_prefix(k)?.strip_prefix('=')).unwrap_or("");
        let reported = operator && !get("view_lon").is_empty();
        let num = |k: &str| get(k).parse::<f64>().unwrap_or(0.0);
        out.push(SlotInfo {
            slot,
            label: get("label").to_string(),
            game: get("game").to_string(),
            saved: get("saved").to_string(),
            game_time: get("game_time").to_string(),
            lon: num(if reported { "view_lon" } else { "lon" }),
            lat: num(if reported { "view_lat" } else { "lat" }),
            odometer_km: num(if reported { "view_odometer_km" } else { "odometer_km" }),
            health: num(if reported { "view_health" } else { "health" }),
            level: num("level") as f32,
            dead: get(if reported { "view_dead" } else { "dead" }) == "true",
        });
    }
    out
}

/// First free manual slot.
pub fn next_free_slot(root: &Path) -> Option<u32> {
    (1..=MAX_SLOT).find(|s| !slot_dir(root, *s).join("state.bin").exists())
}

impl LinkKind {
    pub fn label(self) -> &'static str {
        match self {
            LinkKind::None => "NO LINK",
            LinkKind::Direct => "DIRECT",
            LinkKind::Relay => "RELAY",
            LinkKind::Relay2 => "POLAR RELAY",
            LinkKind::ViaRover => "VIA ROVER",
            LinkKind::Chain => "TWO RELAYS",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::*;
    use crate::ground::FnGround;
    use crate::sim::tests::*;

    fn temp_dir(name: &str) -> PathBuf {
        let d = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("data/_work").join(name);
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// A game finds its own autosave by its name; a new game takes a free autosave slot, past the 99 of the older
    /// versions too, and never another game's. Manual saves and the old shared autosave (slot 0) are no game's autosave.
    #[test]
    fn every_game_has_its_own_autosave_slot_and_none_is_ever_taken_by_another_game() {
        let dir = temp_dir("auto_slots");
        let put = |slot: u32, game: &str, saved: &str| {
            let d = slot_dir(&dir, slot);
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join("state.bin"), b"x").unwrap();
            std::fs::write(d.join("meta.txt"), format!("label={}\ngame={}\nsaved={}\n", game, game, saved)).unwrap();
        };
        assert_eq!(auto_slot(&dir, "a"), AUTO_FIRST);
        put(AUTO_FIRST, "a", "2026-12-01 10:00:00");
        put(0, "b", "2026-11-01 10:00:00");
        put(1, "b", "2026-12-02 10:00:00");
        assert_eq!((auto_slot(&dir, "a"), auto_slot(&dir, "b")), (AUTO_FIRST, AUTO_FIRST + 1));
        put(AUTO_FIRST + 1, "b", "2026-12-02 11:00:00");
        let last = AUTO_FIRST + 198;
        for (k, slot) in (AUTO_FIRST + 2..=last).enumerate() {
            put(slot, &format!("g{}", k), &format!("2026-12-{:02} 1{}:00:00", 3 + k % 20, k % 10));
        }
        assert_eq!(auto_slot(&dir, "g5"), AUTO_FIRST + 7, "its own");
        assert_eq!(auto_slot(&dir, "g196"), last, "its own, past the old last slot 199");
        assert_eq!(auto_slot(&dir, "new"), last + 1, "all taken: the next one, never the oldest game's");
        std::fs::remove_dir_all(slot_dir(&dir, AUTO_FIRST + 50)).unwrap();
        assert_eq!(auto_slot(&dir, "new"), AUTO_FIRST + 50, "a deleted autosave's slot is free again");
        let listed = list_slots(&dir);
        assert_eq!(listed.len(), 2 + 198, "slots 0, 1 and every autosave");
        assert_eq!(listed.iter().find(|s| s.slot == last).map(|s| s.game.as_str()), Some("g196"));
        assert!(is_manual(1) && is_manual(MAX_SLOT) && !is_manual(0) && !is_manual(AUTO_FIRST));
        assert!(is_auto(0) && is_auto(AUTO_FIRST) && is_auto(last + 1000) && !is_auto(MAX_SLOT + 1) && !is_auto(AUTO_FIRST - 1));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The autosaves of 100 and of 101 games written by the saves of the game: each game keeps its own, the first game's
    /// still loads, and a game resumed from a manual save of it goes on in its own autosave, not in a new one.
    #[test]
    fn a_hundred_and_one_games_keep_their_own_autosaves() {
        let Some(a) = astro() else { return };
        let state = flat_sim(&a, 77.0, 0.0, unix_from_ymdhms(2021, 3, 10, 6, 0, 0.0), Chaos::new(1.0, 3)).state();
        let dir = temp_dir("hundred_games");
        let name = |k: usize| format!("game {:03}", k);
        let autos = || list_slots(&dir).into_iter().filter(|s| is_auto(s.slot)).map(|s| (s.slot, s.game)).collect::<Vec<_>>();
        for k in 0..101 {
            let slot = auto_slot(&dir, &name(k));
            save_state_of(&state, &dir, slot, &name(k), &name(k)).unwrap();
            if k == 99 || k == 100 {
                let expect: Vec<(u32, String)> = (0..=k).map(|j| (AUTO_FIRST + j as u32, name(j))).collect();
                assert_eq!(autos(), expect, "after {} games every one has its own autosave", k + 1);
            }
        }
        let oldest = auto_slot(&dir, &name(0));
        assert_eq!(oldest, AUTO_FIRST);
        assert_eq!(load_slot(&dir, oldest).unwrap().odometer, state.odometer, "the first game still loads");
        // the first game saved by hand, then resumed from that slot (the game of a slot is in its summary)
        save_state_of(&state, &dir, 1, "by hand", &name(0)).unwrap();
        let game = list_slots(&dir).into_iter().find(|s| s.slot == 1).map(|s| s.game).unwrap();
        let mut later = state.clone();
        later.odometer += 4321.0;
        save_state_of(&later, &dir, auto_slot(&dir, &game), &game, &game).unwrap();
        assert_eq!(autos().len(), 101, "no new autosave");
        assert_eq!(load_slot(&dir, AUTO_FIRST).unwrap().odometer, later.odometer, "the resumed game is in its own autosave");
        assert_eq!(load_slot(&dir, AUTO_FIRST + 1).unwrap().odometer, state.odometer, "the next game's is as it was");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_loss_is_not_visible_in_the_slot_list_ahead_of_its_radio_report() {
        let Some(a) = astro() else { return };
        let dir = temp_dir("save_downlink");
        let mut sim = busy_sim(&a);
        let t = sim.earth_time();
        let arrives = t + sim.owlt();
        sim.rover.health = 0.0;
        sim.rover.dead = Some("damage".to_string());
        sim.game_over = Some(Stamped { t, known: arrives, v: "damage".to_string() });
        save_game(&sim, 1.0, &dir, AUTO_FIRST, "test", "test").unwrap();
        let shown = &operator_slots(&dir)[0];
        assert!(!shown.dead && shown.health == 100.0);
        let actual = &list_slots(&dir)[0];
        assert!(actual.dead && actual.health == 0.0);
        for _ in 0..(2.0 * sim.owlt()) as usize + 8 {
            sim.update(0.5);
        }
        save_game(&sim, 1.0, &dir, AUTO_FIRST, "test", "test").unwrap();
        let shown = &operator_slots(&dir)[0];
        assert!(shown.dead && shown.health == 0.0);
        Snapshot::of_state(&sim.state(), &dir, 1, "old", "").write().unwrap();
        let old = &operator_slots(&dir)[0];
        assert_eq!((old.slot, old.lon, old.lat, old.health, old.dead), (1, actual.lon, actual.lat, actual.health, actual.dead));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_saved_game_resumes_exactly() {
        let Some(a) = astro() else { return };
        let (lon, lat) = (77.0, 0.0);
        let mut start = unix_from_ymdhms(2021, 3, 10, 0, 0, 0.0);
        loop {
            let flat = |_az: f64| 0.0;
            if (0..90).all(|k| crate::comms::link_state(&a, et_from_unix(start + k as f64 * 60.0), lon, lat, 0.0, 0.5, &flat).unwrap().up()) {
                break;
            }
            start += 600.0;
        }
        let mut sim = flat_sim(&a, lon, lat, start, Chaos::deterministic());
        let wp = destination(lon, lat, 30.0, 4000.0);
        sim.send_drive(vec![wp], 4.0).unwrap();
        let c2 = destination(lon, lat, 90.0, 300.0);
        sim.send_drive(vec![c2, wp], 3.0).unwrap();
        for _ in 0..(2 * 900) {
            sim.update(0.5);
        }
        assert!(sim.rover().odometer > 100.0);
        sim.send_cancel(2).unwrap();

        let dir = temp_dir("save_test");
        save_slot(&sim, 1.0, &dir, 3, "test game").unwrap();
        let slots = list_slots(&dir);
        assert_eq!(slots.len(), 1);
        assert_eq!((slots[0].slot, slots[0].label.as_str()), (3, "test game"));
        assert!(slots[0].odometer_km > 0.05 && !slots[0].dead);
        let view = sim.reading_at_view().unwrap();
        let shown = &operator_slots(&dir)[0];
        assert!((shown.lon - view.pose.lon).abs() <= 0.0000005 && (shown.lat - view.pose.lat).abs() <= 0.0000005, "{shown:?} vs {:?}", view.pose);
        assert!((shown.odometer_km * 1000.0 - view.odometer).abs() <= 0.5);
        assert!((shown.health - view.health as f64).abs() <= 0.05 && !shown.dead);
        assert_ne!((shown.lon, shown.lat), (slots[0].lon, slots[0].lat));
        assert_eq!(next_free_slot(&dir), Some(1));

        let st = load_slot(&dir, 3).unwrap();
        let mut b = Sim::restore(a.clone(), Arc::new(Catalog::builtin()), Arc::new(FnGround::flat(lon, lat, 0.0)), st).unwrap();
        assert_eq!(b.earth_time(), sim.earth_time());
        assert_eq!(b.history.len(), sim.history.len());
        assert_eq!(b.cmds.len(), sim.cmds.len());
        assert_eq!(b.cmds[0].events, sim.cmds[0].events);
        assert_eq!(b.log.len(), sim.log.len());
        assert_eq!(b.track.len(), sim.track.len());
        assert!((b.rover().odometer - sim.rover().odometer).abs() < 1e-9);
        // the save holds no gravity (35 channels a sample): it is worked out again from the positions, the same to the bit,
        // for the rover and the orbiters, and the rover drives on with the pull its last sample read
        let g = |s: &Stamped<[f32; NCH]>| s.v[ch::GRAVITY];
        assert!(sim.history.iter().all(|s| (3.6..3.8).contains(&g(s))), "the rover's gravimeter reads about 3.7 m/s^2");
        assert!(b.history.iter().zip(&sim.history).all(|(p, q)| g(p).to_bits() == g(q).to_bits()));
        for (o, p) in b.orbiters.iter().zip(&sim.orbiters) {
            assert!(o.history.iter().zip(&p.history).all(|(x, y)| g(x).to_bits() == g(y).to_bits() && (0.05..3.2).contains(&g(x))), "{:?}", o.node);
        }
        assert!(b.rover().g == sim.rover().g && b.rover().g == g(sim.history.last().unwrap()) as f64 && sim.rover().g != MARS_G, "{} {}", b.rover().g, sim.rover().g);
        let bytes = encode(&sim.state());
        let samples = sim.history.len() + sim.orbiters.iter().map(|o| o.history.len()).sum::<usize>();
        let mut fewer = sim.state();
        for s in fewer.history.iter_mut() {
            s.v[ch::GRAVITY] = 1.0;
        }
        assert_eq!(encode(&fewer), bytes, "the gravity of a sample is not written ({} samples)", samples);
        // both continue identically (flat ground, level 0)
        for _ in 0..(2 * 1700) {
            sim.update(0.5);
            b.update(0.5);
        }
        assert!((b.rover().odometer - sim.rover().odometer).abs() < 0.5, "{} vs {}", b.rover().odometer, sim.rover().odometer);
        let (pa, pb) = (sim.truth_pose(), b.truth_pose());
        assert!(dist_bearing(pa.lon, pa.lat, pb.lon, pb.lat).0 < 1.0);
        assert_eq!(b.cmds.iter().map(|c| c.truth_state().clone()).collect::<Vec<_>>(), sim.cmds.iter().map(|c| c.truth_state().clone()).collect::<Vec<_>>());
        assert_eq!(b.history.len(), sim.history.len());
        assert_eq!(b.history.last().unwrap().t, sim.history.last().unwrap().t);
        assert_eq!(b.history.last().unwrap().v[ch::PRESSURE], sim.history.last().unwrap().v[ch::PRESSURE]);
        delete_slot(&dir, 3).unwrap();
        assert!(list_slots(&dir).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn two_first_autosaves_that_chose_the_same_free_slot_preserve_both_games() {
        let Some(a) = astro() else { return };
        let mut state = flat_sim(&a, 77.0, 0.0, unix_from_ymdhms(2021, 3, 10, 6, 0, 0.0), Chaos::new(1.0, 3)).state();
        let dir = temp_dir("first_autosaves");
        let take = |state: &SimState, game: &str| Snapshot::of_state(state, &dir, auto_slot(&dir, game), game, game);
        let first = take(&state, "one");
        state.odometer = 107.0;
        let second = take(&state, "two");
        assert_eq!(first.slot(), second.slot());
        assert_eq!(first.write_for_game().unwrap().0, AUTO_FIRST);
        assert_eq!(second.write_for_game().unwrap().0, AUTO_FIRST + 1);
        let one = auto_slot(&dir, "one");
        let two = auto_slot(&dir, "two");
        assert_eq!((one, two), (AUTO_FIRST, AUTO_FIRST + 1));
        assert_eq!(load_slot(&dir, one).unwrap().odometer, 0.0);
        assert_eq!(load_slot(&dir, two).unwrap().odometer, 107.0);
        state.odometer = 825.0;
        take(&state, "two").write().unwrap();
        assert_eq!(load_slot(&dir, two).unwrap().odometer, 825.0);
        assert_eq!(list_slots(&dir).len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn saves_into_one_slot_at_the_same_time_never_mix_and_leave_nothing_behind() {
        let Some(a) = astro() else { return };
        let start = unix_from_ymdhms(2021, 3, 10, 6, 0, 0.0);
        let states: Vec<SimState> = [(0.5, 1u64), (1.5, 2u64)]
            .iter()
            .map(|&(level, seed)| {
                let mut sim = flat_sim(&a, 77.0, 0.0, start, Chaos::new(level, seed));
                for _ in 0..1500 {
                    sim.update(0.5);
                }
                sim.state()
            })
            .collect();
        let dir = temp_dir("save_race");
        let done = std::sync::atomic::AtomicBool::new(false);
        let reads = std::sync::atomic::AtomicU32::new(0);
        std::thread::scope(|s| {
            let writers: Vec<_> = (0..4)
                .map(|w| {
                    let (states, dir) = (&states, &dir);
                    s.spawn(move || {
                        for _ in 0..40 {
                            save_state(&states[w % 2], dir, 5, "race").unwrap();
                        }
                    })
                })
                .collect();
            let reader = s.spawn(|| {
                while !done.load(std::sync::atomic::Ordering::Relaxed) {
                    if slot_dir(&dir, 5).join("state.bin").exists() {
                        let st = load_slot(&dir, 5).expect("a save that is being replaced is read as a whole, old or new");
                        assert!(st.seed == 1 || st.seed == 2);
                        reads.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                    std::thread::sleep(std::time::Duration::from_micros(200));
                }
            });
            // the reader is stopped whatever became of the writers
            let results: Vec<_> = writers.into_iter().map(|w| w.join()).collect();
            done.store(true, std::sync::atomic::Ordering::Relaxed);
            let read = reader.join();
            for r in results {
                r.unwrap();
            }
            read.unwrap();
        });
        assert!(reads.load(std::sync::atomic::Ordering::Relaxed) > 0);
        let mut names: Vec<_> = std::fs::read_dir(slot_dir(&dir, 5)).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().to_string()).collect();
        names.sort();
        assert_eq!(names, vec!["meta.txt", "save.lock", "state.bin"], "no temporary file is left");
        // both files are from one save
        let (st, meta) = (load_slot(&dir, 5).unwrap(), std::fs::read_to_string(slot_dir(&dir, 5).join("meta.txt")).unwrap());
        assert!(meta.contains(&format!("seed={}\n", st.seed)) && meta.contains(&format!("level={}\n", st.level)), "{} against seed {} level {}", meta, st.seed, st.level);
        // a save that cannot be finished leaves nothing behind either (here a directory sits where the save belongs)
        let blocked = slot_dir(&dir, 6);
        std::fs::create_dir_all(blocked.join("state.bin")).unwrap();
        assert!(save_state(&states[0], &dir, 6, "blocked").is_err());
        let mut left: Vec<_> = std::fs::read_dir(&blocked).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().to_string()).collect();
        left.sort();
        assert_eq!(left, vec!["save.lock", "state.bin"]);
        std::fs::remove_dir(blocked.join("state.bin")).unwrap();
        // deleting a slot removes what an interrupted save left in it
        std::fs::write(blocked.join("state.bin.tmp-123-4"), b"half").unwrap();
        std::fs::write(blocked.join("meta.txt.tmp-123-5"), b"half").unwrap();
        delete_slot(&dir, 6).unwrap();
        let left: Vec<_> = std::fs::read_dir(&blocked).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().to_string()).collect();
        assert_eq!(left, vec!["save.lock"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn deleting_a_slot_removes_its_own_files_only() {
        let dir = temp_dir("save_delete");
        let slot = slot_dir(&dir, 3);
        std::fs::create_dir_all(&slot).unwrap();
        let ours = ["state.bin", "meta.txt", "save.lock", "state.bin.tmp-123-4", "meta.txt.tmp-5-67"];
        let not_ours = ["state.bin.bak", "meta.txt.old", "state.bin.tmp-x-1", "state.bin.tmp-1", "state.bin.tmp-1-2-3", "meta.txt.tmp--2", "notes.txt"];
        for n in ours.iter().chain(&not_ours) {
            std::fs::write(slot.join(n), b"x").unwrap();
        }
        delete_slot(&dir, 3).unwrap();
        let mut left: Vec<_> = std::fs::read_dir(&slot).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().to_string()).collect();
        left.sort();
        // the lock file stays, see `delete_slot`
        let mut want: Vec<String> = not_ours.iter().map(|n| n.to_string()).chain(["save.lock".to_string()]).collect();
        want.sort();
        assert_eq!(left, want);
        assert!(list_slots(&dir).is_empty(), "the slot is gone for the game");
        // with nothing else in it the lock file is all that stays
        for n in not_ours {
            std::fs::remove_file(slot.join(n)).unwrap();
        }
        std::fs::write(slot.join("state.bin"), b"x").unwrap();
        delete_slot(&dir, 3).unwrap();
        let left: Vec<_> = std::fs::read_dir(&slot).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().to_string()).collect();
        assert_eq!(left, vec!["save.lock"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_delete_keeps_the_lock_file_that_a_waiting_save_has_open() {
        use std::os::unix::fs::MetadataExt;
        let dir = temp_dir("save_delete_lock");
        let slot = slot_dir(&dir, 4);
        std::fs::create_dir_all(&slot).unwrap();
        std::fs::write(slot.join("state.bin"), b"x").unwrap();
        std::fs::write(slot.join("notes.txt"), b"not the game's").unwrap();
        drop(SlotLock::take(&slot).unwrap());
        let before = std::fs::metadata(slot.join("save.lock")).unwrap().ino();
        delete_slot(&dir, 4).unwrap();
        // a save that waited for the lock holds this very file; another one must meet the same file
        assert_eq!(std::fs::metadata(slot.join("save.lock")).unwrap().ino(), before);
        std::fs::remove_file(slot.join("notes.txt")).unwrap();
        delete_slot(&dir, 4).unwrap();
        assert_eq!(std::fs::metadata(slot.join("save.lock")).unwrap().ino(), before, "also when nothing else is left");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_delete_that_cannot_remove_the_games_files_says_so() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp_dir("save_delete_fails");
        let slot = slot_dir(&dir, 2);
        std::fs::create_dir_all(&slot).unwrap();
        for n in ["state.bin", "meta.txt"] {
            std::fs::write(slot.join(n), b"x").unwrap();
        }
        drop(SlotLock::take(&slot).unwrap());
        std::fs::set_permissions(&slot, std::fs::Permissions::from_mode(0o555)).unwrap();
        // the super-user can remove files from any directory
        if std::fs::write(slot.join("probe"), b"x").is_ok() {
            std::fs::set_permissions(&slot, std::fs::Permissions::from_mode(0o755)).unwrap();
            let _ = std::fs::remove_dir_all(&dir);
            eprintln!("skipped: the directory cannot be made read-only for this user");
            return;
        }
        let result = delete_slot(&dir, 2);
        std::fs::set_permissions(&slot, std::fs::Permissions::from_mode(0o755)).unwrap();
        let e = result.expect_err("nothing could be removed, so the delete did not happen");
        assert!(e.contains("cannot remove") && (e.contains("state.bin") || e.contains("meta.txt")), "{}", e);
        assert_eq!(list_slots(&dir).len(), 1, "the slot is still there");
        // once it can be done, it is
        delete_slot(&dir, 2).unwrap();
        assert!(list_slots(&dir).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_save_that_cannot_be_written_out_leaves_the_slot_as_it_was() {
        let dir = temp_dir("save_all_or_nothing");
        let slot = slot_dir(&dir, 1);
        std::fs::create_dir_all(&slot).unwrap();
        std::fs::write(slot.join("state.bin"), b"old state").unwrap();
        std::fs::write(slot.join("meta.txt"), b"old summary").unwrap();
        let names = || {
            let mut n: Vec<String> = std::fs::read_dir(&slot).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().to_string()).collect();
            n.sort();
            n
        };
        // the second file cannot be written (a full disk is the same): the first one must not be replaced all the same
        let e = replace_files(&slot, &[("state.bin", b"new state"), ("missing/meta.txt", b"new summary")]).unwrap_err();
        assert!(e.contains("cannot write"), "{}", e);
        assert_eq!(std::fs::read(slot.join("state.bin")).unwrap(), b"old state");
        assert_eq!(std::fs::read(slot.join("meta.txt")).unwrap(), b"old summary");
        assert_eq!(names(), vec!["meta.txt", "state.bin"], "no temporary file stays behind");
        // when both can be written, both are replaced
        replace_files(&slot, &[("state.bin", b"new state"), ("meta.txt", b"new summary")]).unwrap();
        assert_eq!(std::fs::read(slot.join("state.bin")).unwrap(), b"new state");
        assert_eq!(std::fs::read(slot.join("meta.txt")).unwrap(), b"new summary");
        assert_eq!(names(), vec!["meta.txt", "state.bin"]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_delete_that_cannot_look_at_the_slot_says_so() {
        use std::os::unix::fs::PermissionsExt;
        let dir = temp_dir("save_delete_no_access");
        let slot = slot_dir(&dir, 2);
        std::fs::create_dir_all(&slot).unwrap();
        std::fs::write(slot.join("state.bin"), b"x").unwrap();
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o000)).unwrap();
        // the super-user looks everywhere
        let blind = slot.metadata().is_err();
        let result = if blind { Some(delete_slot(&dir, 2)) } else { None };
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        let Some(result) = result else {
            let _ = std::fs::remove_dir_all(&dir);
            eprintln!("skipped: the directory cannot be hidden from this user");
            return;
        };
        let e = result.expect_err("nothing could be looked at, so nothing was deleted");
        assert!(e.contains("cannot look at"), "{}", e);
        assert_eq!(list_slots(&dir).len(), 1, "the slot is still there");
        delete_slot(&dir, 2).unwrap();
        assert!(list_slots(&dir).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_save_whose_summary_cannot_be_written_leaves_the_old_slot_whole() {
        let Some(a) = astro() else { return };
        let start = unix_from_ymdhms(2021, 3, 10, 6, 0, 0.0);
        let old = flat_sim(&a, 77.0, 0.0, start, Chaos::new(1.0, 3)).state();
        let mut new = old.clone();
        new.odometer += 1234.0;
        let dir = temp_dir("save_summary_fails");
        let slot = slot_dir(&dir, 6);
        save_state(&old, &dir, 6, "old").unwrap();
        let (old_bytes, old_meta) = (std::fs::read(slot.join("state.bin")).unwrap(), std::fs::read(slot.join("meta.txt")).unwrap());
        // every name the summary could be written under is taken by a directory (other tests save at the same time and
        // move the counter on, so a good many names are blocked)
        let first = WRITES.load(std::sync::atomic::Ordering::Relaxed);
        let blocked: Vec<PathBuf> = (first..first + 400).map(|n| slot.join(format!("meta.txt.tmp-{}-{}", std::process::id(), n))).collect();
        for b in &blocked {
            std::fs::create_dir(b).unwrap();
        }
        let e = save_state(&new, &dir, 6, "new").unwrap_err();
        assert!(e.contains("cannot write"), "{}", e);
        assert_eq!(std::fs::read(slot.join("state.bin")).unwrap(), old_bytes, "the state was replaced although the save failed");
        assert_eq!(std::fs::read(slot.join("meta.txt")).unwrap(), old_meta);
        assert!(load_slot(&dir, 6).unwrap().odometer < new.odometer);
        for b in &blocked {
            std::fs::remove_dir(b).unwrap();
        }
        let left: Vec<String> = std::fs::read_dir(&slot).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().to_string()).filter(|n| n.contains(".tmp-")).collect();
        assert!(left.is_empty(), "temporary files stay behind: {:?}", left);
        save_state(&new, &dir, 6, "new").unwrap();
        assert_eq!(load_slot(&dir, 6).unwrap().odometer, new.odometer);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_delete_waits_for_a_save_that_holds_the_slot() {
        let dir = temp_dir("save_delete_waits");
        let slot = slot_dir(&dir, 5);
        std::fs::create_dir_all(&slot).unwrap();
        for n in ["state.bin", "meta.txt"] {
            std::fs::write(slot.join(n), b"x").unwrap();
        }
        let held = SlotLock::take(&slot).unwrap();
        std::thread::scope(|s| {
            let deleter = s.spawn(|| delete_slot(&dir, 5));
            std::thread::sleep(std::time::Duration::from_millis(300));
            assert!(!deleter.is_finished() && slot.join("state.bin").exists(), "the delete waits for the save");
            drop(held);
            deleter.join().unwrap().unwrap();
        });
        assert!(list_slots(&dir).is_empty() && !slot.join("meta.txt").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_delete_that_cannot_remove_the_state_leaves_the_summary_of_the_slot() {
        let dir = temp_dir("save_delete_state_stays");
        let slot = slot_dir(&dir, 3);
        // whatever sits at the name of the state and cannot be removed as a file keeps the slot listed
        std::fs::create_dir_all(slot.join("state.bin")).unwrap();
        std::fs::write(slot.join("meta.txt"), b"label=kept\n").unwrap();
        let e = delete_slot(&dir, 3).expect_err("the state could not be removed");
        assert!(e.contains("cannot remove") && e.contains("state.bin"), "{}", e);
        assert_eq!(std::fs::read_to_string(slot.join("meta.txt")).unwrap(), "label=kept\n", "the slot is listed, so it keeps its summary");
        assert_eq!(list_slots(&dir).len(), 1);
        // once the state is an ordinary file again the delete goes through
        std::fs::remove_dir_all(slot.join("state.bin")).unwrap();
        std::fs::write(slot.join("state.bin"), b"x").unwrap();
        delete_slot(&dir, 3).unwrap();
        assert!(list_slots(&dir).is_empty() && !slot.join("meta.txt").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_save_that_waits_while_the_slot_is_deleted_is_not_lost() {
        let Some(a) = astro() else { return };
        let start = unix_from_ymdhms(2021, 3, 10, 6, 0, 0.0);
        let state = flat_sim(&a, 77.0, 0.0, start, Chaos::new(1.0, 3)).state();
        let dir = temp_dir("save_vs_delete");
        let slot = slot_dir(&dir, 4);
        std::fs::create_dir_all(&slot).unwrap();
        for round in 0..20 {
            let held = SlotLock::take(&slot).unwrap();
            std::thread::scope(|s| {
                let saver = s.spawn(|| save_state(&state, &dir, 4, "racing"));
                let deleter = s.spawn(|| delete_slot(&dir, 4));
                // both are waiting for the lock when it is let go; which one gets it first is not known
                std::thread::sleep(std::time::Duration::from_millis(60));
                drop(held);
                saver.join().unwrap().unwrap_or_else(|e| panic!("round {}: the save was lost: {}", round, e));
                deleter.join().unwrap().unwrap();
            });
            // the slot is either saved whole or deleted, never half
            let listed = list_slots(&dir);
            let gone = !slot.join("state.bin").exists() && !slot.join("meta.txt").exists();
            assert!(gone == listed.is_empty() && (gone || (listed.len() == 1 && slot.join("meta.txt").exists() && load_slot(&dir, 4).is_ok())), "round {}", round);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn repeated_writes_take_turns_without_blocking_another_slot() {
        use std::time::{Duration, Instant};
        let dir = temp_dir("save_turns");
        let slot = slot_dir(&dir, 4);
        let other = slot_dir(&dir, 5);
        std::fs::create_dir_all(&slot).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let held = SlotLock::take(&slot).unwrap();
        let order = Mutex::new(Vec::new());
        let queued = || SAVING.lock().unwrap().iter().filter(|p| p.as_ref() == slot).count();
        std::thread::scope(|s| {
            for i in 0..4 {
                let (slot, order) = (&slot, &order);
                s.spawn(move || {
                    let _write = SlotLock::take(slot).unwrap();
                    order.lock().unwrap().push(i);
                });
                let started = Instant::now();
                while queued() < i + 2 {
                    assert!(started.elapsed() < LOCK_WAIT);
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
            assert!(SlotLock::take_for(&slot, Duration::ZERO).is_err());
            assert_eq!(queued(), 5);
            drop(SlotLock::take_for(&other, Duration::ZERO).unwrap());
            drop(held);
        });
        assert_eq!(*order.lock().unwrap(), [0, 1, 2, 3]);
        let external = std::fs::File::open(slot.join(LOCK_FILE)).unwrap();
        external.try_lock().unwrap();
        assert!(SlotLock::take_for(&slot, Duration::ZERO).is_err());
        assert_eq!(queued(), 0);
        drop(external);
        drop(SlotLock::take_for(&slot, Duration::ZERO).unwrap());
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_save_waits_while_another_program_is_saving_into_the_slot() {
        let Some(a) = astro() else { return };
        let start = unix_from_ymdhms(2021, 3, 10, 6, 0, 0.0);
        let state = flat_sim(&a, 77.0, 0.0, start, Chaos::new(1.0, 3)).state();
        let dir = temp_dir("save_lock");
        let slot = slot_dir(&dir, 7);
        std::fs::create_dir_all(&slot).unwrap();
        let held = SlotLock::take(&slot).unwrap();
        assert!(SlotLock::take_for(&slot, std::time::Duration::from_millis(60)).is_err(), "the wait ends");
        std::thread::scope(|s| {
            let saver = s.spawn(|| save_state(&state, &dir, 7, "waiting"));
            std::thread::sleep(std::time::Duration::from_millis(300));
            assert!(!saver.is_finished(), "the save waits for the lock");
            assert!(!slot.join("state.bin").exists());
            drop(held);
            saver.join().unwrap().unwrap();
        });
        assert!(slot.join("state.bin").exists() && slot.join("meta.txt").exists());
        // the lock is free again, and a delete takes it too
        drop(SlotLock::take_for(&slot, std::time::Duration::from_millis(60)).unwrap());
        delete_slot(&dir, 7).unwrap();
        assert!(list_slots(&dir).is_empty() && slot.join("save.lock").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Restores a state on a flat ground around its position.
    fn restore_state(a: &Arc<crate::astro::Astro>, st: SimState) -> Result<Sim, String> {
        let ground = Arc::new(FnGround::flat(st.lon, st.lat, 0.0));
        Sim::restore(a.clone(), Arc::new(Catalog::builtin()), ground, st)
    }

    /// Puts `n` samples before the oldest of a history, 10 s apart, every channel a value of its own (the gravity too),
    /// sent to Earth 700 s after they were taken.
    fn older_samples(h: &mut Vec<Stamped<[f32; NCH]>>, n: usize, seed: f32) {
        let first = h[0].clone();
        let mut older: Vec<_> = (0..n)
            .map(|k| {
                let mut s = first.clone();
                s.t = first.t - (n - k) as f64 * SAMPLE_PERIOD;
                s.known = s.t + 700.0;
                for (c, x) in s.v.iter_mut().enumerate() {
                    *x = seed + c as f32 + (k % 9973) as f32 * 1e-3;
                }
                s.v[ch::CAM_FOV] = if k % 5 == 0 { f32::NAN } else { 1.5 };
                s
            })
            .collect();
        older.append(h);
        *h = older;
    }

    fn blocks_in(dir: &Path) -> Vec<String> {
        let mut v: Vec<String> = std::fs::read_dir(dir).unwrap().flatten().map(|e| e.file_name().to_string_lossy().to_string()).filter(|n| is_block_name(n)).collect();
        v.sort();
        v
    }

    fn bits(h: &[Stamped<[f32; NCH]>], gravity: bool) -> Vec<(u64, u64, Vec<u32>)> {
        h.iter().map(|s| (s.t.to_bits(), s.known.to_bits(), s.v.iter().enumerate().filter(|(c, _)| gravity || *c != ch::GRAVITY).map(|(_, v)| v.to_bits()).collect())).collect()
    }

    /// Weeks of samples: what reached Earth more than a day ago goes in blocks written once into the slot, the next save
    /// writes only what is new, a block that settles later is added, and the game comes back whole, the gravity and the
    /// camera of every sample of a block as they were.
    #[test]
    fn a_long_game_is_saved_in_blocks_written_once_and_comes_back_whole() {
        let Some(a) = astro() else { return };
        let mut sim = busy_sim(&a);
        older_samples(&mut sim.history, SEG * 5 / 2, 100.0);
        for (k, o) in sim.orbiters.iter_mut().enumerate() {
            older_samples(&mut o.history, SEG + SEG / 5, 200.0 + k as f32);
        }
        // the samples of the second block of the rover were held on board: not yet sent
        for s in &mut sim.history[SEG * 3 / 2..SEG * 5 / 2] {
            s.known = NEVER;
        }
        let dir = temp_dir("save_blocks");
        let first = snapshot(&sim, 1.0, None, &dir, 3, "long", "a long game").write().unwrap();
        assert_eq!(first.blocks.iter().map(|b| b.len()).collect::<Vec<_>>(), [1, 1, 1], "the settled blocks of the rover and of each orbiter");
        assert_eq!(blocks_in(&slot_dir(&dir, 3)).len(), 3);
        let state_bytes = std::fs::metadata(slot_dir(&dir, 3).join("state.bin")).unwrap().len();
        assert!(first.bytes > state_bytes + 3 * 1000, "{} {}", first.bytes, state_bytes);
        // the next save takes only the samples after the blocks, writes no block and keeps them all
        let snap = snapshot(&sim, 1.0, Some(&first.blocks), &dir, 3, "long", "a long game");
        assert_eq!((snap.state.history.len(), snap.state.orbiters.as_ref().unwrap()[0].history.len()), (sim.history.len() - SEG, sim.orbiters[0].history.len() - SEG));
        let names = blocks_in(&slot_dir(&dir, 3));
        let again = snap.write().unwrap();
        assert_eq!((again.blocks.clone(), blocks_in(&slot_dir(&dir, 3))), (first.blocks.clone(), names.clone()));
        let state_len = |slot: u32| std::fs::metadata(slot_dir(&dir, slot).join("state.bin")).unwrap().len();
        assert_eq!(again.bytes, state_len(3), "only the state is written");
        // the held samples are sent: their block is added, the others stay
        for s in &mut sim.history[SEG * 3 / 2..SEG * 5 / 2] {
            s.known = s.t + 700.0;
        }
        let later = snapshot(&sim, 1.0, Some(&again.blocks), &dir, 3, "long", "a long game").write().unwrap();
        assert_eq!(later.blocks.iter().map(|b| b.len()).collect::<Vec<_>>(), [2, 1, 1]);
        assert_eq!(later.blocks[0][0], first.blocks[0][0]);
        assert_eq!(blocks_in(&slot_dir(&dir, 3)).len(), 4);
        // it comes back whole: every channel of every sample of a block as it was, the gravity of the others from their place
        let (st, blocks) = load_slot_blocks(&dir, 3).unwrap();
        assert_eq!(blocks, later.blocks);
        let back = restore_state(&a, st).unwrap();
        assert_eq!(bits(&back.history[..2 * SEG], true), bits(&sim.history[..2 * SEG], true));
        assert_eq!(bits(&back.history, false), bits(&sim.history, false));
        for (o, p) in back.orbiters.iter().zip(&sim.orbiters) {
            assert_eq!(bits(&o.history[..SEG], true), bits(&p.history[..SEG], true), "{:?}", o.node);
            assert_eq!(bits(&o.history, false), bits(&p.history, false), "{:?}", o.node);
        }
        assert!(back.history[2 * SEG].v[ch::GRAVITY] != sim.history[2 * SEG].v[ch::GRAVITY], "a sample after the blocks gets the gravity of its place");
        // a save into another slot links to the blocks this one holds, and writes only its state
        let other = snapshot(&sim, 1.0, None, &dir, 4, "copy", "a long game").write().unwrap();
        assert_eq!(other.blocks, later.blocks);
        assert_eq!(other.bytes, state_len(4));
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let name = seg_name(later.blocks[0][0].hash);
            assert_eq!(std::fs::metadata(slot_dir(&dir, 4).join(&name)).unwrap().ino(), std::fs::metadata(slot_dir(&dir, 3).join(&name)).unwrap().ino());
        }
        // a game whose history is no longer the one of the blocks (its samples are at other times) writes its own, and the
        // slot keeps only those
        let mut branch = busy_sim(&a);
        older_samples(&mut branch.history, SEG * 5 / 2 + 1, 300.0);
        let own = snapshot(&branch, 1.0, Some(&later.blocks), &dir, 3, "branch", "a branch").write().unwrap();
        assert_eq!(own.blocks.iter().map(|b| b.len()).collect::<Vec<_>>(), [2, 0, 0]);
        let mut expect: Vec<String> = own.blocks.iter().flatten().map(|b| seg_name(b.hash)).collect();
        expect.sort();
        assert_eq!(blocks_in(&slot_dir(&dir, 3)), expect);
        assert_eq!(bits(&load_slot(&dir, 3).unwrap().history, false)[..2 * SEG], bits(&branch.history, false)[..2 * SEG]);
        assert_eq!(blocks_in(&slot_dir(&dir, 4)).len(), 4, "the other slot keeps its own");
        // a block that is damaged or gone is said, not guessed
        let path = slot_dir(&dir, 4).join(seg_name(later.blocks[0][1].hash));
        let mut bytes = std::fs::read(&path).unwrap();
        let mid = bytes.len() / 2;
        bytes[mid] ^= 0x10;
        std::fs::remove_file(&path).unwrap();
        std::fs::write(&path, &bytes).unwrap();
        assert!(load_slot(&dir, 4).unwrap_err().contains("is damaged"));
        // a block that is whole as a file but holds other samples than its name says (one reading changed before it was
        // compressed, its first and last times as they were) is damaged too
        let mut good = bytes.clone();
        good[mid] ^= 0x10;
        let mut raw = zstd::stream::decode_all(&good[20..]).unwrap();
        let mid = raw.len() / 2;
        raw[mid] ^= 0x10;
        let mut forged = good[..20].to_vec();
        forged.extend(zstd::stream::encode_all(&raw[..], 3).unwrap());
        std::fs::remove_file(&path).unwrap();
        std::fs::write(&path, &forged).unwrap();
        assert!(load_slot(&dir, 4).unwrap_err().contains("is damaged"));
        std::fs::remove_file(&path).unwrap();
        assert!(load_slot(&dir, 4).unwrap_err().contains("cannot read"));
        // deleting a slot removes its blocks
        delete_slot(&dir, 4).unwrap();
        assert!(blocks_in(&slot_dir(&dir, 4)).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A game on its way: two commands are in flight, the link is up.
    fn busy_sim(a: &Arc<crate::astro::Astro>) -> Sim {
        let (lon, lat) = (77.0, 0.0);
        let start = linked_start(a, lon, lat, unix_from_ymdhms(2021, 3, 10, 0, 0, 0.0), 90);
        let mut sim = flat_sim(a, lon, lat, start, Chaos::deterministic());
        sim.send_drive(vec![destination(lon, lat, 90.0, 500.0)], 3.0).unwrap();
        sim.send_stop().unwrap();
        for _ in 0..40 {
            sim.update(0.5);
        }
        sim
    }

    #[test]
    fn a_save_that_no_game_could_have_made_is_refused() {
        let Some(a) = astro() else { return };
        let good = busy_sim(&a).state();
        assert!(restore_state(&a, good.clone()).is_ok());
        let cases: Vec<(&str, fn(&mut SimState))> = vec![
            ("a sensor clock at minus infinity (the game froze)", |s| s.next_sample_t = f64::NEG_INFINITY),
            ("a sensor clock days behind", |s| s.next_sample_t = s.earth - 3.0 * 86_400.0),
            ("a heading that is not a number", |s| s.heading = f64::NAN),
            ("a pose clock ahead of the game", |s| s.last_pose_t = s.earth + 1e6),
            ("a link clock ahead of the game", |s| s.link_t = s.earth + 1e6),
            ("a step remainder of seven seconds", |s| s.step_acc = 7.0),
            ("a latitude of 123 degrees", |s| s.lat = 123.0),
            ("a negative speed limit", |s| s.speed_limit = -1.0),
            ("a climb ability of 3 degrees", |s| s.max_slope = 3.0),
            ("a climb ability of 61 degrees", |s| s.max_slope = 61.0),
            ("a climb ability that is not a number", |s| s.max_slope = f64::NAN),
            ("a way out that stands still", |s| s.cmds[0].kind = CmdKind::Recover { plan: Some(crate::recover::RecoverPlan { lon: 1.0, lat: 2.0, speed: 0.0, low_range: false }) }),
            ("a way out at the 100th parallel", |s| s.cmds[0].kind = CmdKind::Recover { plan: Some(crate::recover::RecoverPlan { lon: 1.0, lat: 100.0, speed: 1.0, low_range: false }) }),
            ("a way out that is not a number", |s| s.cmds[0].kind = CmdKind::Recover { plan: Some(crate::recover::RecoverPlan { lon: f64::NAN, lat: 2.0, speed: 1.0, low_range: false }) }),
            ("the same command twice on its way", |s| s.inflight = vec![0, 0]),
            ("a command on its way and in the queue", |s| {
                s.inflight = vec![0];
                s.queue = vec![0];
            }),
            ("repeated command numbers", |s| s.cmds[1].id = s.cmds[0].id),
            ("a command counter behind the commands", |s| s.next_cmd_id = 1),
            ("poses out of order", |s| {
                let n = s.ring.len();
                s.ring.swap(0, n - 1);
            }),
            ("a time that is not a number in the history", |s| s.history[3].t = f64::NAN),
            ("a waypoint that is not a number", |s| {
                if let CmdKind::Drive { wps, .. } = &mut s.cmds[0].kind {
                    wps[0].0 = f64::NAN;
                }
            }),
        ];
        for (what, change) in cases {
            let mut s = good.clone();
            change(&mut s);
            let e = restore_state(&a, s).err().unwrap_or_else(|| panic!("{} was accepted", what));
            assert!(e.contains("damaged save"), "{}: {}", what, e);
        }
        // a game that has used up its command numbers refuses the next command instead of overflowing
        let mut s = good.clone();
        s.next_cmd_id = u32::MAX;
        let mut full = restore_state(&a, s).unwrap();
        assert!(full.send_stop().is_err());
    }

    #[test]
    fn a_game_loaded_with_the_link_up_gets_what_was_stored_while_it_was_down() {
        let Some(a) = astro() else { return };
        let mut st = busy_sim(&a).state();
        // what the rover reported while it could not be heard: no time at which Earth knows it
        let n = st.history.len();
        for s in st.history.iter_mut().skip(n - 30) {
            s.known = NEVER;
        }
        st.track.last_mut().unwrap().known = NEVER;
        for l in st.log.iter_mut().rev().take(3) {
            l.known = NEVER;
        }
        st.cmds[0].events.last_mut().unwrap().known = NEVER;
        // the saved link had been checked a while before: after the load it is up, and no change of the link follows
        st.link_t = st.earth - 100.0;
        let mut b = restore_state(&a, st.clone()).unwrap();
        b.update(0.5);
        assert!(b.history.iter().all(|s| s.known.is_finite()), "stored sensor data is delivered");
        assert!(b.track.iter().all(|s| s.known.is_finite()));
        assert!(b.log.iter().all(|s| s.known.is_finite()));
        assert!(b.cmds[0].events.iter().all(|e| e.known.is_finite()));
        assert!(!b.has_unsent());
        // checked a moment before the save, so that the next check is some seconds away: the stored data is delivered
        // at the load, before the first new report is stamped, and the reports arrive in the order they were made
        st.link_t = st.earth - 1.0;
        let mut c = restore_state(&a, st).unwrap();
        assert!(!c.has_unsent(), "delivered at the load");
        for _ in 0..60 {
            c.update(0.5);
        }
        assert!(c.history.windows(2).all(|w| w[0].known <= w[1].known), "sensor data arrives in order");
        assert!(c.track.windows(2).all(|w| w[0].known <= w[1].known), "the track arrives in order");
    }

    #[test]
    fn the_remainder_of_a_step_survives_a_save() {
        let Some(a) = astro() else { return };
        let mut sim = busy_sim(&a);
        sim.update(0.06);
        let mut b = restore_state(&a, decode(&encode(&sim.state())).unwrap()).unwrap();
        // 0.06 + 0.05 s are one whole step of 0.1 s, whether or not the game was saved in between
        let t0 = sim.earth_time();
        sim.update(0.05);
        b.update(0.05);
        // (times are seconds since 1970: a few hundred nanoseconds are all a number of that size can tell apart)
        assert!((sim.earth_time() - t0 - 0.1).abs() < 1e-5);
        assert_eq!(sim.earth_time(), b.earth_time());
    }

    /// A save as version 10 wrote it: not compressed, with every sample in it.
    fn plain(st: &SimState) -> Vec<u8> {
        let mut w = W(MAGIC.to_vec());
        w.u32(10);
        put_body(&mut w, st);
        let sum = fnv64(&w.0);
        w.u64(sum);
        w.0
    }

    /// The bytes of a save as an older version wrote it: what the newer versions append to the body is cut off, and the
    /// version and the checksum are put right.
    fn as_version(current: &[u8], version: u32, cut: usize) -> Vec<u8> {
        let mut v = current[..current.len() - 8 - cut].to_vec();
        v[8..12].copy_from_slice(&version.to_le_bytes());
        let sum = fnv64(&v);
        v.extend_from_slice(&sum.to_le_bytes());
        v
    }

    #[test]
    fn saves_of_the_older_versions_load_with_the_default_climb_ability_the_normal_gear_and_no_radio_level() {
        let Some(a) = astro() else { return };
        let mut sim = busy_sim(&a);
        sim.set_max_slope(40.0);
        sim.gear_low = true;
        (sim.mast, sim.mast_goal) = (40.0, 60.0);
        sim.ring.back_mut().unwrap().mast = 40.0;
        let mut st = sim.state();
        assert_eq!((st.max_slope, st.gear_low, st.radio), (40.0, true, None), "the simulation does not know the radio level");
        st.radio = Some(1.75);
        // the camera of the operator in the samples that have reached Earth, the mast in every sample of the rover
        let fov = |h: &[Stamped<[f32; NCH]>]| h.iter().map(|s| s.v[ch::CAM_FOV].to_bits()).collect::<Vec<_>>();
        for (i, s) in st.history.iter_mut().enumerate() {
            s.v[ch::CAM_FOV] = if i % 3 == 0 { f32::NAN } else { 0.25 + i as f32 };
        }
        for o in st.orbiters.iter_mut().flatten() {
            o.history.last_mut().unwrap().v[ch::CAM_AZ] = 123.5;
        }
        assert!(st.history.iter().all(|s| s.v[ch::CAM_MAST] == 40.0 || s.v[ch::CAM_MAST] == 0.0));
        // version 10 is version 11 not compressed and without the blocks
        let now = plain(&st);
        let (back11, back10) = (decode(&encode(&st)).unwrap(), decode(&now).unwrap());
        assert_eq!(format!("{:?}", back11), format!("{:?}", back10), "version 11 holds what version 10 held");
        // what version 10 appends to version 9: the readings of the camera in every sample, with the length of each history
        let v10 = {
            let mut w = W(Vec::new());
            put_cameras(&mut w, &st);
            w.0.len()
        };
        let orbiter_samples: usize = st.orbiters.iter().flatten().map(|o| o.history.len()).sum();
        assert_eq!(v10, 4 * 3 + 16 * (st.history.len() + orbiter_samples));
        // what version 9 appends to version 8: the camera mast, its height in every pose and the horizon per 2 degrees
        let v9 = v10 + {
            let mut w = W(Vec::new());
            put_mast(&mut w, &st);
            w.0.len()
        };
        assert_eq!(v9 - v10, 16 + 1 + 8 + 4 + 4 * st.ring.len() + 1 + 4 + 4 * MASK_N);
        // what version 8 appends to version 7: the records of the two orbiters
        let v8 = v9 + {
            let mut w = W(Vec::new());
            put_orbiters(&mut w, &st.orbiters);
            w.0.len()
        };
        assert!(v8 > 1 + 4 + 2 * (1 + 32 + 4), "the records of both orbiters are written");
        // what version 7 appends to version 6: whether the hold of the ice is known (1 byte), frost and thaw (16 bytes), the
        // crust cell (1 + 16 bytes) and the gas jet (1 + 8 bytes), and whether the 5 m tiles of the ground are known (1 byte:
        // this ground has no imagery)
        let v7 = 44 + v8;
        // what version 6 appends to version 5: whether the relay delay is known (1 byte), and the two delays (16 bytes)
        let lag = 17 + v7;
        // the current version keeps all three
        let same = decode(&now).unwrap();
        assert_eq!((same.max_slope, same.gear_low, same.radio, same.lag, same.held), (40.0, true, Some(1.75), st.lag, st.held));
        assert_eq!((same.mast, same.ring.last().unwrap().mast, same.mask.as_ref().map(|m| m.3)), (Some((40.0, 60.0, None)), 40.0, st.mask.as_ref().map(|m| m.3)));
        let camera = |h: &[Stamped<[f32; NCH]>]| h.iter().map(|s| s.v[CAMERA].iter().map(|v| v.to_bits()).collect::<Vec<_>>()).collect::<Vec<_>>();
        assert_eq!(camera(&same.history), camera(&st.history), "the camera and the mast of every sample come back, the missing ones too");
        assert_eq!(fov(&same.history), fov(&st.history));
        for (o, back) in st.orbiters.iter().flatten().zip(same.orbiters.iter().flatten()) {
            assert_eq!(camera(&back.history), camera(&o.history));
            assert_eq!(back.history.last().unwrap().v[ch::CAM_AZ], 123.5);
        }
        // version 9 is the current one without the camera: its samples have none, and the rest is all there
        let back = decode(&as_version(&now, 9, v10)).unwrap();
        assert!(back.history.iter().chain(back.orbiters.iter().flatten().flat_map(|o| &o.history)).all(|s| s.v[CAMERA].iter().all(|v| v.is_nan())));
        assert_eq!((back.mast, back.history.len()), (same.mast, st.history.len()));
        // version 8 is the current one without the mast: it is down, in every pose too, and the horizon is the one per 10
        // degrees of the older versions
        let back = decode(&as_version(&now, 8, v9)).unwrap();
        assert!(back.mast.is_none() && back.ring.iter().all(|p| p.mast == 0.0) && back.orbiters.is_some());
        let (el, old) = (back.mask.as_ref().unwrap().3, st.mask.as_ref().unwrap().3);
        assert!((0..36).all(|i| el[i * 5] == old[i * 5]), "the samples of the older versions are kept and the ones between them interpolated");
        let sim8 = restore_state(&a, back).unwrap();
        assert_eq!((sim8.truth_mast(), sim8.view_mast()), ((0.0, 0.0), 0.0));
        // version 7 is the current one without the orbiters: their records start two hours before the save
        let back = decode(&as_version(&now, 7, v8)).unwrap();
        assert_eq!((back.lag, back.held, back.orbiters.is_none()), (st.lag, st.held, true));
        let sim7 = restore_state(&a, back).unwrap();
        assert_eq!(sim7.orbiters.len(), 2);
        for o in &sim7.orbiters {
            assert!((o.history[0].t - (sim7.earth_time() - PRE_HISTORY_S)).abs() <= SAMPLE_PERIOD, "the record of {:?} starts two hours back", o.node);
            assert!(o.history.last().unwrap().t <= sim7.earth_time() && o.next_sample_t > sim7.earth_time());
        }
        // version 6 is the current one without the hold of the ice: it is taken from the last sensor sample
        let back = decode(&as_version(&now, 6, v7)).unwrap();
        assert_eq!((back.lag, back.held), (st.lag, None));
        assert!(restore_state(&a, back).is_ok());
        // version 5 is the current one without the relay delay: the game starts with the full delay of its link
        let back = decode(&as_version(&now, 5, lag)).unwrap();
        assert_eq!((back.max_slope, back.gear_low, back.radio, back.lag), (40.0, true, Some(1.75), None));
        assert!(restore_state(&a, back).is_ok());
        // version 4 is that without the radio level (4 bytes): the run keeps its own level
        let back = decode(&as_version(&now, 4, lag + 4)).unwrap();
        assert_eq!((back.max_slope, back.gear_low, back.radio), (40.0, true, None));
        assert!(restore_state(&a, back).is_ok());
        // version 3 knows neither the climb ability (8 bytes) nor the gear (1 byte)
        let back = decode(&as_version(&now, 3, lag + 13)).unwrap();
        assert_eq!((back.max_slope, back.gear_low, back.radio, back.step_acc, back.earth, back.cmds.len()), (SLOPE_DEFAULT_DEG, false, None, st.step_acc, st.earth, st.cmds.len()));
        assert!(restore_state(&a, back).is_ok());
        // version 2 knows no step remainder either
        let back = decode(&as_version(&now, 2, lag + 21)).unwrap();
        assert_eq!((back.max_slope, back.gear_low, back.radio, back.step_acc, back.earth, back.cmds.len()), (SLOPE_DEFAULT_DEG, false, None, 0.0, st.earth, st.cmds.len()));
        assert!(restore_state(&a, back).is_ok());
        // a version that is cut at the wrong place is damaged, not guessed
        assert!(decode(&as_version(&now, 4, lag + 9)).is_err());
        assert!(decode(&as_version(&now, 5, lag + 4)).is_err());
        assert!(decode(&as_version(&now, 6, v7 + 9)).is_err());
        assert!(decode(&as_version(&now, 7, v8 + 9)).is_err());
        assert!(decode(&as_version(&now, 8, v9 + 9)).is_err());
        assert!(decode(&as_version(&now, 9, v10 + 9)).is_err());
        assert!(decode(&as_version(&now, 10, 9)).is_err());
        // and so is one with a history of the camera longer than the history it belongs to
        let mut long = now[..now.len() - 8 - v10].to_vec();
        long.extend_from_slice(&(st.history.len() as u32 + 1).to_le_bytes());
        long.extend(std::iter::repeat_n(0u8, 16 * (st.history.len() + 1) + v10));
        let sum = fnv64(&long);
        long.extend_from_slice(&sum.to_le_bytes());
        assert_eq!(decode(&long).unwrap_err(), "damaged save: the readings of the camera");
    }

    #[test]
    fn the_5_m_tiles_of_the_ground_and_their_arrivals_are_saved_and_a_damaged_list_is_refused() {
        let Some(a) = astro() else { return };
        let mut st = busy_sim(&a).state();
        assert!(st.tiles.is_none(), "a ground without imagery has no tiles");
        let (t1, t2) = (TileId { lon0: 136, lat0: -8 }, TileId { lon0: -180, lat0: 84 });
        st.tiles = Some(TileSet::from_parts(vec![t2, t1], vec![Fresh { tile: t2, lon: -179.5, lat: 85.25 }]));
        let back = decode(&encode(&st)).unwrap();
        let set = back.tiles.as_ref().expect("the tiles come back");
        assert_eq!(set.sorted(), st.tiles.as_ref().unwrap().sorted());
        assert_eq!(set.fresh().iter().map(|f| (f.tile, f.lon, f.lat)).collect::<Vec<_>>(), vec![(t2, -179.5, 85.25)]);
        assert!(restore_state(&a, back).is_ok());
        // an arrival of a tile the ground is not made from, or at no place, is refused
        for fresh in [Fresh { tile: TileId { lon0: 0, lat0: 0 }, lon: 1.0, lat: 1.0 }, Fresh { tile: t1, lon: f64::NAN, lat: -6.0 }, Fresh { tile: t1, lon: 137.0, lat: 95.0 }] {
            let mut bad = st.clone();
            bad.tiles = Some(TileSet::from_parts(vec![t1], vec![fresh]));
            let e = restore_state(&a, decode(&encode(&bad)).unwrap()).err().expect("refused");
            assert!(e.contains("5 m imagery"), "{}", e);
        }
        // a name that is no tile of the 4 degree grid is damage
        let mut bad = st.clone();
        bad.tiles = Some(TileSet::from_parts(vec![TileId { lon0: 137, lat0: -8 }], vec![]));
        assert!(decode(&encode(&bad)).err().is_some_and(|e| e.contains("not a CTX tile")));
    }

    #[test]
    fn a_drive_on_thawing_polar_ice_saved_between_two_sensor_samples_goes_on_as_if_it_had_not_been_saved() {
        use crate::rover::DriveCtx;
        use crate::sim::{CmdState, StartSpec};
        let Some(a) = astro() else { return };
        let cat = Arc::new(Catalog::builtin());
        let mut spring = unix_from_ymdhms(2021, 2, 12, 0, 0, 0.0);
        while a.ls_deg(et_from_unix(spring)).unwrap() < 45.0 {
            spring += 86_400.0;
        }
        // a sandy slope of 11 degrees climbed with an ability of 14: near the north pole in its spring (a slab of CO2 ice
        // that thaws, which costs the wheels 4 degrees) and on the equator, with no ice (the control)
        for (lon, lat, icy) in [(20.0, 85.0, true), (77.0, 0.0, false)] {
            let slope = 11f64.to_radians().tan();
            let g = FnGround::new(lon, lat, move |_, y| (y * slope) as f32).with_sand(|_, _| true);
            let start = linked_start_on(&a, &g, lon, lat, spring, 100);
            let g: Arc<dyn Ground> = Arc::new(g);
            let spec = StartSpec { lon, lat, unix: start, heading_deg: 0.0, max_slope_deg: 14.0, mast_m: 0.0 };
            let mut live = Sim::new(a.clone(), cat.clone(), g.clone(), Chaos::deterministic(), &spec).unwrap();
            live.send_drive(vec![destination(lon, lat, 0.0, 2000.0)], 4.0).unwrap();
            let begun = live.cmds[0].arrive + 2.0;
            while live.earth_time() < begun || live.state().next_sample_t - live.earth_time() < 3.0 {
                live.update(0.5);
            }
            assert!(matches!(live.cmds[0].truth_state(), CmdState::Executing));
            let r = live.rover();
            assert!(if icy { r.frost > 0.99 && r.thaw > 0.05 } else { r.frost == 0.0 && r.thaw == 0.0 }, "{}: frost {} thaw {}", lat, r.frost, r.thaw);
            let saved = live.state();
            let mut back = Sim::restore(a.clone(), cat.clone(), g.clone(), decode(&encode(&saved)).unwrap()).unwrap();
            let chaos = Chaos::deterministic();
            let ctx = DriveCtx { ground: &*g, chaos: &chaos, rtg_w: 52_000.0, sensing_m: 22.0, low_range: false };
            let held = |s: &Sim| {
                let r = s.rover();
                (r.frost, r.thaw, r.crust_cell, s.jet_id, r.limits(&ctx).climb(r.mat))
            };
            assert_eq!(held(&back), held(&live), "{}: the ice under the wheels as it was held", lat);
            if icy {
                assert!(held(&live).4 < 14.0 - 3.0, "the ice takes some of the climb ability: {}", held(&live).4);
            }
            let pose = |s: &Sim| {
                let r = s.rover();
                [r.x, r.y, r.z, r.pitch, r.roll, r.speed]
            };
            assert!(pose(&back).iter().zip(pose(&live)).all(|(b, l)| (b - l).abs() < 1e-6), "{}: settled as it was: {:?} {:?}", lat, pose(&back), pose(&live));
            // through the next sensor sample and on: the same speed, place and command
            let next = saved.next_sample_t;
            while live.earth_time() < next + 6.0 {
                live.update(0.5);
                back.update(0.5);
                let (l, b) = (pose(&live), pose(&back));
                assert!((l[0] - b[0]).hypot(l[1] - b[1]) < 1e-3 && (l[5] - b[5]).abs() < 1e-3, "{}: the loaded game drove elsewhere: {:?} against {:?}", lat, b, l);
                assert_eq!(held(&back), held(&live));
                assert_eq!(live.cmds[0].truth_state(), back.cmds[0].truth_state());
            }
            assert!(live.rover().odometer > 1.0, "the rover drove");
            // a save of an older version does not know the hold of the ice: it is taken from the last sensor sample
            let mut old = saved.clone();
            old.held = None;
            let c = Sim::restore(a.clone(), cat.clone(), g.clone(), old).unwrap();
            let (want, got) = (saved.held.unwrap(), (c.rover().frost, c.rover().thaw));
            assert!((got.0 - want.frost).abs() < 1e-3 && (got.1 - want.thaw).abs() < 1e-3, "{}: {:?} against {:?}", lat, got, want);
            assert_eq!(c.jet_id, Some(0), "no jet was seen at the last sample");
        }
    }

    #[test]
    fn a_game_saved_while_the_relay_delay_builds_up_or_dies_away_goes_on_at_the_same_view_time() {
        let Some(a) = astro() else { return };
        let (lon, lat) = (77.0, 45.0);
        let full = crate::comms::RELAY2_DELAY_S;
        for (from, to) in [(LinkKind::Direct, LinkKind::Relay2), (LinkKind::Relay2, LinkKind::Direct)] {
            let change = crate::sim::tests::link_passes(&a, lon, lat, from, to).unwrap_or_else(|| panic!("no change from {:?} to {:?} in three sols", from, to));
            let mut sim = flat_sim(&a, lon, lat, change - 30.0, Chaos::deterministic());
            // on the way: neither the delay it began with nor the one it is heading for
            while !(sim.link.delay_s > 0.1 && sim.link.delay_s < full - 0.1) {
                assert!(sim.earth_time() < change + 40.0, "{:?} -> {:?}: the delay is never half way ({})", from, to, sim.link.delay_s);
                sim.update(0.5);
            }
            let (view, lag, goal) = (sim.view_time(), sim.link.delay_s, sim.lag_goal);
            assert_ne!(lag, goal);
            let mut b = restore_state(&a, decode(&encode(&sim.state())).unwrap()).unwrap();
            assert!((b.view_time() - view).abs() < 1e-6, "{:?} -> {:?}: the view jumped from {} to {}", from, to, view, b.view_time());
            assert_eq!((b.link.delay_s, b.lag_goal), (lag, goal));
            // both go on alike, the view time forward all the way, to the same end
            let mut last = view;
            for _ in 0..100 {
                sim.update(0.5);
                b.update(0.5);
                assert!((sim.view_time() - b.view_time()).abs() < 1e-6, "{:?} -> {:?}: {} against {}", from, to, sim.view_time(), b.view_time());
                assert!(b.view_time() > last, "the view went back");
                last = b.view_time();
            }
            assert_eq!((b.link.delay_s, b.link.kind), (sim.link.delay_s, to));
            // a save of an older version does not know the delay: it starts with the full delay of its link
            let mut old = sim.state();
            old.lag = None;
            let c = restore_state(&a, old).unwrap();
            assert_eq!(c.link.delay_s, if to == LinkKind::Relay2 { full } else { 0.0 });
        }
    }

    /// What Earth has been told, and when (the answers to commands, the telemetry, the track and the log), of a game and of the
    /// same game after a save: down to the stamps of the news that has not arrived yet.
    fn assert_same_news(x: &Sim, y: &Sim, what: &str) {
        let close = |p: f64, q: f64| p == q || (p - q).abs() < 1e-6;
        assert_eq!(x.cmds.len(), y.cmds.len(), "{}: the commands", what);
        for (c, d) in x.cmds.iter().zip(&y.cmds) {
            assert!(c.id == d.id && c.kind == d.kind && close(c.sent, d.sent) && close(c.arrive, d.arrive), "{}: command {} sent {} arrives {} against {} {}", what, c.id, c.sent, c.arrive, d.sent, d.arrive);
            assert_eq!(c.events.len(), d.events.len(), "{}: the news of command {}", what, c.id);
            for (e, f) in c.events.iter().zip(&d.events) {
                assert!(e.v == f.v && close(e.t, f.t) && close(e.known, f.known), "{}: command {}: {:?} against {:?}", what, c.id, e, f);
            }
        }
        assert_eq!(x.history.len(), y.history.len(), "{}: the telemetry", what);
        for (p, q) in x.history.iter().zip(&y.history) {
            let bits = |v: &[f32]| v.iter().map(|f| f.to_bits()).collect::<Vec<_>>();
            assert!(close(p.t, q.t) && close(p.known, q.known) && bits(&p.v) == bits(&q.v), "{}: telemetry at {}: known {} against {}", what, p.t, p.known, q.known);
        }
        assert_eq!(x.track.len(), y.track.len(), "{}: the track", what);
        assert!(x.track.iter().zip(&y.track).all(|(p, q)| close(p.t, q.t) && close(p.known, q.known)), "{}: the track", what);
        assert_eq!(x.log.len(), y.log.len(), "{}: the log", what);
        assert!(x.log.iter().zip(&y.log).all(|(p, q)| p.v == q.v && close(p.t, q.t) && close(p.known, q.known)), "{}: the log", what);
        assert_eq!((x.hist_unsent, x.track_unsent, x.log_unsent, x.pending_cmd.len()), (y.hist_unsent, y.track_unsent, y.log_unsent, y.pending_cmd.len()), "{}: what waits for the link", what);
        // and of the orbiters: their telemetry, its stamps and their own delays
        assert_eq!(x.orbiters.len(), y.orbiters.len(), "{}: the orbiters", what);
        for (o, p) in x.orbiters.iter().zip(&y.orbiters) {
            assert_eq!((o.node, o.history.len(), o.unsent), (p.node, p.history.len(), p.unsent), "{}: the record of {:?}", what, o.node);
            for (s, q) in o.history.iter().zip(&p.history) {
                let bits = |v: &[f32]| v.iter().map(|f| f.to_bits()).collect::<Vec<_>>();
                assert!(close(s.t, q.t) && close(s.known, q.known) && bits(&s.v) == bits(&q.v), "{}: {:?} telemetry at {}: known {} against {}", what, o.node, s.t, s.known, q.known);
            }
            assert!(close(o.link.owlt_s, p.link.owlt_s) && close(o.link.delay_s, p.link.delay_s) && close(o.lag_goal, p.lag_goal), "{}: the link of {:?}", what, o.node);
        }
    }

    #[test]
    fn a_game_saved_in_the_relay_ramp_hears_the_same_answers_and_telemetry_as_one_that_went_on() {
        let Some(a) = astro() else { return };
        let (lon, lat) = (77.0, 45.0);
        for (from, to) in [(LinkKind::Direct, LinkKind::Relay2), (LinkKind::Relay2, LinkKind::Direct)] {
            let what = format!("{:?} -> {:?}", from, to);
            let change = crate::sim::tests::link_passes(&a, lon, lat, from, to).unwrap_or_else(|| panic!("no change from {:?} to {:?} in three sols", from, to));
            let mut sim = flat_sim(&a, lon, lat, change - 30.0, Chaos::deterministic());
            let owlt = sim.owlt();
            // a drive that is on its way to the rover when the delay changes
            sim.send_drive(vec![destination(lon, lat, 0.0, 40.0)], 3.0).unwrap();
            while !(sim.link.delay_s > 0.1 && sim.link.delay_s < crate::comms::RELAY2_DELAY_S - 0.1) {
                assert!(sim.earth_time() < change + 40.0, "{}: the delay is never half way", what);
                sim.update(0.5);
            }
            let mut b = restore_state(&a, decode(&encode(&sim.state())).unwrap()).unwrap();
            assert_same_news(&sim, &b, &format!("{} right after the save", what));
            // and what the operator sends in the ramp goes the same way to both
            for s in [&mut sim, &mut b] {
                s.send_speed(2.0).unwrap();
                s.send_drive(vec![destination(lon, lat, 90.0, 40.0)], 3.0).unwrap();
            }
            // until the answers to all of it have come back to Earth
            let end = sim.earth_time() + 3.0 * owlt + 600.0;
            while sim.earth_time() < end && !sim.cmds.iter().all(|c| c.state_at(sim.earth_time()).is_final()) {
                sim.update(0.5);
                b.update(0.5);
            }
            assert!(sim.cmds.iter().all(|c| c.state_at(sim.earth_time()).is_final()), "{}: {:?}", what, sim.cmds.iter().map(|c| c.state_at(sim.earth_time()).label()).collect::<Vec<_>>());
            assert_same_news(&sim, &b, &what);
            assert_eq!(sim.earth_time(), b.earth_time());
            // the answers to the drive that was on its way all came back, each a light time after it happened
            assert!(sim.cmds[0].events.len() >= 4 && sim.cmds[0].events.iter().skip(1).all(|e| e.known.is_finite() && e.known - e.t > 700.0), "{}: {:?}", what, sim.cmds[0].events);
        }
    }

    #[test]
    fn a_relay_delay_that_no_game_could_have_is_refused() {
        let Some(a) = astro() else { return };
        let good = busy_sim(&a).state();
        assert!(good.lag.is_some() && restore_state(&a, good.clone()).is_ok());
        for lag in [(-0.5, 0.0), (0.0, 3.5), (f64::NAN, 0.0), (0.0, f64::INFINITY)] {
            let mut st = good.clone();
            st.lag = Some(lag);
            let e = restore_state(&a, st).err().unwrap_or_default();
            assert!(e.contains("relay delay"), "{:?}: {:?}", lag, e);
        }
    }

    #[test]
    fn the_radio_level_goes_into_a_saved_game_and_comes_back_and_a_level_that_is_no_level_is_refused() {
        let Some(a) = astro() else { return };
        let dir = temp_dir("save_radio_level");
        let sim = busy_sim(&a);
        for (given, kept) in [(0.0f32, 0.0f32), (0.755, 0.755), (2.0, 2.0), (1.0, 1.0), (3.5, 2.0), (-1.0, 0.0), (f32::NAN, 1.0)] {
            save_slot(&sim, given, &dir, 2, "radio").unwrap();
            assert_eq!(load_slot(&dir, 2).unwrap().radio, Some(kept), "{}", given);
        }
        let _ = std::fs::remove_dir_all(&dir);
        // a hand-made file with a level outside 0..2 does not load
        let mut st = sim.state();
        for bad in [2.5f32, -0.5, f32::NAN, f32::INFINITY] {
            st.radio = Some(bad);
            let e = restore_state(&a, decode(&encode(&st)).unwrap()).err().unwrap_or_default();
            assert!(e.contains("radio level"), "{}: {:?}", bad, e);
        }
        st.radio = Some(2.0);
        assert!(restore_state(&a, decode(&encode(&st)).unwrap()).is_ok());
    }

    #[test]
    fn the_climb_ability_the_gear_and_the_commands_for_them_survive_a_save() {
        let Some(a) = astro() else { return };
        let mut sim = busy_sim(&a);
        sim.set_max_slope(33.5);
        sim.gear_low = true;
        let (on, off, rec) = (sim.send_gear(true).unwrap(), sim.send_gear(false).unwrap(), sim.send_recover().unwrap());
        let mut st = sim.state();
        let plan = crate::recover::RecoverPlan { lon: 77.001, lat: 0.002, speed: 1.2, low_range: true };
        st.cmds.last_mut().unwrap().kind = CmdKind::Recover { plan: Some(plan) };
        let back = decode(&encode(&st)).unwrap();
        assert_eq!((back.max_slope, back.gear_low), (33.5, true));
        assert_eq!(back.cmds.len(), st.cmds.len());
        for (x, y) in back.cmds.iter().zip(&st.cmds) {
            assert_eq!((x.id, &x.kind), (y.id, &y.kind));
        }
        assert_eq!(back.cmds.iter().find(|c| c.id == on).unwrap().kind, CmdKind::Gear { low: true });
        assert_eq!(back.cmds.iter().find(|c| c.id == off).unwrap().kind, CmdKind::Gear { low: false });
        assert_eq!(back.cmds.iter().find(|c| c.id == rec).unwrap().kind, CmdKind::Recover { plan: Some(plan) });
        // a recovery that has no plan yet comes back without one, in a game that goes on from there
        let mut b = restore_state(&a, decode(&encode(&sim.state())).unwrap()).unwrap();
        assert_eq!((b.max_slope(), b.gear_low), (33.5, true));
        assert!(matches!(b.cmds.iter().find(|c| c.id == rec).unwrap().kind, CmdKind::Recover { plan: None }));
        assert_eq!(b.gear_commanded(), sim.gear_commanded());
        let owlt = b.owlt();
        run_for(&mut b, owlt + 30.0);
        assert!(b.gear_low, "the recovery sent after the gear commands cancelled them: the reductor stays on");
        assert!(matches!(b.cmds.iter().find(|c| c.id == on).unwrap().truth_state(), CmdState::Cancelled));
        assert!(matches!(b.cmds.iter().find(|c| c.id == off).unwrap().truth_state(), CmdState::Cancelled));
        assert!(matches!(&b.cmds.iter().find(|c| c.id == rec).unwrap().kind, CmdKind::Recover { plan: Some(p) } if p.low_range), "and its way out is planned in the low range");
    }

    #[test]
    fn a_recovery_in_progress_survives_a_save() {
        let Some(a) = astro() else { return };
        let (lon, lat) = (77.0, 0.0);
        let pit = || FnGround::new(lon, lat, |x, y| ((x.hypot(y) - 10.0).max(0.0) * 0.364).min(8.0) as f32);
        let start = linked_start_on(&a, &pit(), lon, lat, unix_from_ymdhms(2021, 3, 10, 0, 0, 0.0), 60);
        let mut sim = sim_on(&a, pit(), lon, lat, start, 4.0);
        let owlt = sim.owlt();
        let id = sim.send_recover().unwrap();
        run_for(&mut sim, owlt + 10.0);
        assert_eq!(sim.cmds[0].truth_state(), &CmdState::Executing);
        let st = sim.state();
        assert!(st.exec.is_some());
        let mut b = Sim::restore(a.clone(), Arc::new(Catalog::builtin()), Arc::new(pit()), decode(&encode(&st)).unwrap()).unwrap();
        assert!(matches!(&b.cmds[0].kind, CmdKind::Recover { plan: Some(p) } if p.low_range));
        run_for(&mut b, 240.0);
        let c = b.cmds.iter().find(|c| c.id == id).unwrap();
        assert_eq!(c.truth_state(), &CmdState::Completed, "the loaded game finishes the way out");
        assert!(b.rover().x.hypot(b.rover().y) > 20.0);
    }

    #[test]
    fn damaged_saves_are_rejected_not_trusted() {
        let Some(a) = astro() else { return };
        let sim = flat_sim(&a, 77.0, 0.0, unix_from_ymdhms(2021, 3, 10, 6, 0, 0.0), Chaos::new(0.755, 99));
        let bytes = encode(&sim.state());
        let st = decode(&bytes).unwrap();
        assert_eq!((st.level, st.seed), (0.755, 99));
        assert_eq!(st.history.len(), sim.history.len());
        let mut bad = bytes.clone();
        bad[100] ^= 0x40;
        assert!(decode(&bad).unwrap_err().contains("checksum"));
        assert!(decode(&bytes[..bytes.len() / 2]).is_err());
        assert!(decode(b"hello").is_err());
        assert!(decode(&[]).is_err());
        let mut wrong = bytes.clone();
        wrong[8] = VERSION as u8 + 1;
        assert!(decode(&wrong).is_err());
    }

    #[test]
    fn the_frame_anchor_and_the_horizon_mask_survive_a_save_in_any_frame() {
        let Some(a) = astro() else { return };
        let (lon, lat) = (77.0, 0.0);
        let mut sim = flat_sim(&a, lon, lat, unix_from_ymdhms(2021, 3, 10, 6, 0, 0.0), Chaos::default());
        // a ridge to the east so that the mask is not flat
        sim.mask.el_deg = std::array::from_fn(|i| if (30..60).contains(&i) { 12.5 } else { 0.5 });
        let st = decode(&encode(&sim.state())).unwrap();
        assert_eq!(st.anchor, sim.ground().origin());
        let (mlon, mlat, _, el) = st.mask.expect("the mask is saved");
        assert_eq!(el, sim.mask.el_deg);
        // restored on a ground whose frame is somewhere else: the same ridge in the same place
        let other: Arc<dyn Ground> = Arc::new(FnGround::flat(lon + 0.002, lat - 0.001, 0.0));
        let b = Sim::restore(a.clone(), Arc::new(Catalog::builtin()), other, st).unwrap();
        let (rlon, rlat) = b.ground().to_lonlat(b.mask.x, b.mask.y);
        assert!((rlon - mlon).abs() < 1e-9 && (rlat - mlat).abs() < 1e-9);
        assert_eq!(b.mask.el_deg, el);
        let (pa, pb) = (sim.truth_pose(), b.truth_pose());
        assert!(dist_bearing(pa.lon, pa.lat, pb.lon, pb.lat).0 < 0.01, "the rover stays where it was");
    }

    #[test]
    fn a_save_with_impossible_commands_is_refused_instead_of_crashing_later() {
        let Some(a) = astro() else { return };
        let (lon, lat) = (77.0, 0.0);
        let start = linked_start(&a, lon, lat, unix_from_ymdhms(2021, 3, 10, 0, 0, 0.0), 10);
        let mut sim = flat_sim(&a, lon, lat, start, Chaos::deterministic());
        sim.send_stop().unwrap();
        let st = sim.state();
        let restore = |st: SimState| Sim::restore(a.clone(), Arc::new(Catalog::builtin()), Arc::new(FnGround::flat(lon, lat, 0.0)), st);
        assert!(restore(st.clone()).is_ok());
        let mut bad = st.clone();
        bad.inflight.clear();
        bad.exec = Some((0, 0));
        assert!(restore(bad).err().unwrap().contains("not a route"));
        let mut bad = st.clone();
        bad.inflight.clear();
        bad.exec = Some((0, 0));
        bad.cmds[0].kind = CmdKind::Recover { plan: None };
        assert!(restore(bad).err().unwrap().contains("not a route"), "a recovery that has no plan has no route to drive");
        let mut bad = st;
        bad.cmds[0].kind = CmdKind::Drive { wps: vec![], speed: 1.0 };
        assert!(restore(bad).err().unwrap().contains("without waypoints"));
    }

    #[test]
    fn a_blackout_in_progress_and_a_lost_rover_survive_a_save() {
        let Some(a) = astro() else { return };
        let (lon, lat) = (77.0, 45.0);
        let from = unix_from_ymdhms(2021, 3, 10, 0, 0, 0.0);
        let mut t = from;
        let mut set = None;
        while set.is_none() && t < from + 86_400.0 {
            match next_link_change(&a, lon, lat, t, 7200.0) {
                Some((tc, false)) => set = Some(tc),
                Some((tc, true)) => t = tc + 60.0,
                None => t += 7200.0,
            }
        }
        let set = set.unwrap();
        let owlt = flat_sim(&a, lon, lat, set - 300.0, Chaos::deterministic()).owlt();
        let mut sim = flat_sim(&a, lon, lat, set + owlt - 60.0, Chaos::deterministic());
        while sim.blackout().is_none() {
            sim.update(0.5);
        }
        sim.blackout_tick(5.0, 0.001);
        let st = decode(&encode(&sim.state())).unwrap();
        assert!(st.blackout.is_some());
        let mut b = Sim::restore(a.clone(), Arc::new(Catalog::builtin()), Arc::new(FnGround::flat(lon, lat, 0.0)), st).unwrap();
        assert!(b.blackout().is_some());
        // each tick skips what 0.05 s of this computer can: a busy machine needs more ticks, so the bound is the time
        let start = std::time::Instant::now();
        while b.blackout().is_some() && start.elapsed().as_secs() < 120 {
            b.blackout_tick(1.0, 0.05);
        }
        assert!(b.blackout().is_none(), "the restored blackout finishes");
        assert!(b.pose_at(b.view_time()).link_up);
        // sim.pending data flushed after the restore: nothing is stuck at NEVER
        assert!(b.history.iter().all(|h| h.known.is_finite() || h.t > b.earth_time() - 10.0));
    }
}
