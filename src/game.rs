//! A running game: the simulation, the 3D terrain around the rover, and everything the operator is looking at
//! (camera direction, plan, chart and map settings).

use crate::audio::SoundParams;
use crate::chaos::Chaos;
use crate::ctx::{Stage, TileId};
use crate::env::{declination, Site};
use crate::ground::{Ground, PlanetGround};
use crate::mapview::MapState;
use crate::prefs::Prefs;
use crate::render::*;
use crate::session::{self, Assets, Loaded};
use crate::sim::{Sim, MAX_WAYPOINTS};
use crate::telemetry::{Pose, Reading};
use crate::terrain::{Terrain, MAT_SAND};
use crate::util::*;
use crate::world::{self, Conditions};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

/// Height of the camera mast above the ground, metres.
pub const EYE_M: f64 = 2.0;
/// How far a camera-direction waypoint goes (cycled with a key).
pub const AHEAD_M: [f64; 6] = [30.0, 100.0, 300.0, 1000.0, 3000.0, 10_000.0];
/// Picture sizes (width, height) the camera is rendered at; the screen shows them scaled up.
pub const RESOLUTIONS: [(usize, usize); 3] = [(320, 176), (480, 264), (640, 352)];
pub const CHART_WINDOWS_S: [f64; 7] = [300.0, 900.0, 3600.0, 3.0 * 3600.0, 6.0 * 3600.0, 24.0 * 3600.0, 0.0];
pub const MAX_SPEED_KMH: f64 = 25.0;
/// The drawn terrain is rebuilt around the rover when it is this far (times 1.2) from the centre of its map windows.
const REBASE_DRAWN_M: f64 = 25_000.0;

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
    pub el: f64,
    /// Horizontal field of view, degrees.
    pub fov: f64,
    pub mode: CamMode,
    pub ahead: usize,
}

impl CameraView {
    pub const FOV_MIN: f64 = 6.0;
    pub const FOV_MAX: f64 = 110.0;

    pub fn new(heading: f64) -> CameraView {
        CameraView { az: heading, el: 0.0, fov: 70.0, mode: CamMode::Visible, ahead: 1 }
    }

    pub fn turn(&mut self, d_az: f64, d_el: f64) {
        self.az = wrap360(self.az + d_az);
        self.el = (self.el + d_el).clamp(-45.0, 85.0);
    }

    pub fn zoom(&mut self, factor: f64) {
        self.fov = (self.fov * factor).clamp(Self::FOV_MIN, Self::FOV_MAX);
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct ChartState {
    pub sel: usize,
    pub window: usize,
    /// Seconds the window is scrolled back from the newest sample.
    pub back_s: f64,
    /// Newest sample time at the previous draw, used to keep a scrolled-back window in place.
    pub last_seen: f64,
}

struct CondCache {
    t: f64,
    x: f64,
    y: f64,
    gen_id: usize,
    cond: Conditions,
    lut: ThermalLut,
}

struct RebaseJob {
    result: Mutex<Option<Result<(Arc<dyn Ground>, Terrain), String>>>,
    done: AtomicBool,
    /// The frame of the simulation (see `Sim::ground_gen`) when the job began.
    gen: u64,
}

pub struct Game {
    pub assets: Arc<Assets>,
    pub sim: Sim,
    pub terrain: Terrain,
    pub page: Page,
    pub cam: CameraView,
    pub plan: Vec<(f64, f64)>,
    pub speed_kmh: f64,
    pub cmd_sel: usize,
    pub sens_sel: usize,
    pub chart: ChartState,
    pub map: MapState,
    pub obj_sel: usize,
    pub set_sel: usize,
    pub paused: bool,
    pub frame: u32,
    pub picture: Option<Image>,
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
    prefetch_at: f64,
    /// The imagery store's tile count when last looked at: a new tile means the drawn ground can be refined.
    ctx_epoch: u64,
    refresh_terrain: bool,
    slow_frames: u32,
    fast_frames: u32,
}

impl Game {
    pub fn new(assets: Arc<Assets>, loaded: Loaded) -> Game {
        let Loaded { sim, terrain } = loaded;
        let heading = sim.view_pose().heading as f64;
        let ctx_epoch = assets.geo.ctx.epoch();
        Game {
            assets,
            sim,
            terrain,
            page: Page::Camera,
            cam: CameraView::new(heading),
            plan: Vec::new(),
            speed_kmh: 12.0,
            cmd_sel: 0,
            sens_sel: 0,
            chart: ChartState::default(),
            map: MapState::default(),
            obj_sel: 0,
            set_sel: 0,
            paused: false,
            frame: 0,
            picture: None,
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
            prefetch_at: -100.0,
            ctx_epoch,
            refresh_terrain: false,
            slow_frames: 0,
            fast_frames: 0,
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
        let pose = self.sim.view_pose();
        let (x, y) = self.terrain.gen.world.to_xy(pose.lon, pose.lat);
        self.terrain.update(x, y);
        if self.real_t - self.prefetch_at > 3.0 {
            self.prefetch_at = self.real_t;
            self.prefetch_neighbours();
        }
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
                match job.result.lock().ok().and_then(|mut r| r.take()) {
                    Some(Ok((ground, terrain))) => {
                        self.sim.install_ground(ground);
                        // this one is the picture's own doing: it is not a reason to build the picture again
                        let _ = self.sim.take_rebased();
                        self.terrain = terrain;
                        self.cond = None;
                        self.map.forget();
                    }
                    Some(Err(e)) => {
                        self.say(&format!("terrain rebuild failed: {}", e));
                        self.sim.rebase_failed();
                        self.rebase_retry_at = self.real_t + 30.0;
                    }
                    None => {
                        self.sim.rebase_failed();
                        self.rebase_retry_at = self.real_t + 30.0;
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
        // the simulation asks for it, or the drawn terrain is far from the rover (the simulation skipped ahead)
        let mut request = self
            .sim
            .take_rebase_request()
            .or_else(|| (crate::util::dist_bearing(region.0, region.1, pose.lon, pose.lat).0 > 1.2 * REBASE_DRAWN_M).then_some((pose.lon, pose.lat)))
            // imagery that arrived after the ground was drawn is worked in by building the ground again here
            .or_else(|| std::mem::take(&mut self.refresh_terrain).then_some((pose.lon, pose.lat)));
        if self.sim.take_rebased() {
            // the simulation moved its own ground (it skipped ahead through a blackout): the picture is built on the same
            // frame, so that what is drawn is what the rover drives on, and the frame is not re-anchored a second time
            anchor = self.sim.ground().origin();
            request = request.or(Some((pose.lon, pose.lat)));
        }
        if let Some((lon, lat)) = request {
            let job = Arc::new(RebaseJob { result: Mutex::new(None), done: AtomicBool::new(false), gen: self.sim.ground_gen() });
            let (j, assets, chaos) = (job.clone(), self.assets.clone(), self.sim.chaos);
            std::thread::spawn(move || {
                let r = build_world(&assets, chaos, anchor, lon, lat);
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
        self.rebase = Some(Arc::new(RebaseJob { result: Mutex::new(Some(Ok(built))), done: AtomicBool::new(true), gen }));
    }

    /// Starts the download of the CTX tiles around the rover when it nears them (or stands on one that is missing).
    fn prefetch_neighbours(&mut self) {
        let p = self.sim.truth_pose();
        let ctx = self.assets.geo.ctx.clone();
        ctx.notice_arrivals();
        if ctx.epoch() != self.ctx_epoch {
            self.ctx_epoch = ctx.epoch();
            self.refresh_terrain = true;
        }
        let (dlat, dlon) = (8000.0 / M_PER_DEG, 8000.0 / (M_PER_DEG * (p.lat * DEG).cos().abs().max(0.05)));
        let mut wanted: Vec<TileId> = Vec::new();
        for (a, b) in [(0.0, 0.0), (dlon, 0.0), (-dlon, 0.0), (0.0, dlat), (0.0, -dlat), (dlon, dlat), (-dlon, dlat), (dlon, -dlat), (-dlon, -dlat)] {
            if let Some(t) = TileId::containing(p.lon + a, p.lat + b) {
                if !wanted.contains(&t) {
                    wanted.push(t);
                }
            }
        }
        for t in wanted {
            if ctx.is_ready(t) {
                continue;
            }
            let retry = match self.prefetch.get(&t) {
                None => true,
                Some(at) => ctx.job(t).is_some_and(|j| j.stage() == Stage::Failed) && self.real_t - at > 600.0,
            };
            if retry {
                self.prefetch.insert(t, self.real_t);
                let _ = ctx.ensure(t);
                self.say(&format!("downloading 5 m imagery {} in the background", t.name()));
            }
        }
    }

    /// Tiles being fetched in the background with their progress text.
    pub fn downloads(&self) -> Vec<(TileId, String)> {
        let ctx = &self.assets.geo.ctx;
        let mut v: Vec<(TileId, String)> = self
            .prefetch
            .keys()
            .filter_map(|t| {
                let j = ctx.job(*t)?;
                Some((*t, format!("{} {:.0}%", j.label(), j.fraction() * 100.0)))
            })
            .collect();
        v.sort_by_key(|(t, _)| t.name());
        v
    }

    // ---------------------------------------------------------------------------------------------
    // what the rover reports

    /// The telemetry at the operator's view time, recomputed about once a second.
    pub fn reading(&mut self) -> Option<&Reading> {
        let tv = self.sim.view_time();
        let stale = self.reading.as_ref().is_none_or(|(t, _)| (tv - t).abs() >= 1.0);
        if stale {
            if let Some(r) = self.sim.reading_at_view() {
                self.reading = Some((tv, r));
            }
        }
        self.reading.as_ref().map(|(_, r)| r)
    }

    pub fn sound_params(&mut self, prefs: &Prefs) -> SoundParams {
        let blackout = self.sim.blackout().is_some();
        // the ground under the wheels as the operator sees the rover, not as it is now
        let pose = self.sim.view_pose();
        let (x, y) = self.sim.ground().to_xy(pose.lon, pose.lat);
        let sand = if self.sim.ground().material(x, y) == MAT_SAND { 1.0 } else { 0.35 };
        let speed = self.sim.view_pose().speed;
        let base = SoundParams { volume: prefs.volume, muted: prefs.muted, blackout, sand, speed_ms: speed, ..Default::default() };
        match self.reading() {
            Some(r) => SoundParams { wind_ms: r.env.wind_ms, pressure_pa: r.env.pressure_pa, dust_tau: r.env.tau, link_quality: r.link.quality, ..base },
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
        if let Some(cond) = world::conditions(&self.assets.astro, &self.sim.chaos, site, tv, &surf) {
            let lut = ThermalLut::new(
                pose.lat,
                declination(cond.sky.ls_deg),
                cond.sky.sun_au,
                cond.env.tau as f64,
                cond.env.pressure_pa as f64,
                (cond.sky.ltst_h - 12.0) * TAU / 24.0,
                cond.env.air_temp_c + 273.15,
                Some((surf.albedo, surf.ti, cond.env.ground_temp_c + 273.15)),
            );
            self.cond = Some(CondCache { t: tv, x, y, gen_id, cond, lut });
        }
    }

    /// The picture size to render at under the quality preference.
    pub fn resolution(&self, prefs: &Prefs) -> (usize, usize) {
        match prefs.quality {
            0 => RESOLUTIONS[self.auto_res.min(RESOLUTIONS.len() - 1)],
            q => RESOLUTIONS[(q as usize - 1).min(RESOLUTIONS.len() - 1)],
        }
    }

    /// Whether a new camera picture should be drawn now.
    pub fn render_due(&self) -> bool {
        let age = self.real_t - self.picture_at;
        self.picture.is_none() || age >= 0.12 || (self.dirty && age >= 0.04)
    }

    /// Draws the camera picture for the current view time.
    pub fn render_camera(&mut self, prefs: &Prefs) -> bool {
        let pose = self.sim.view_pose();
        let tv = self.sim.view_time();
        let (x, y) = self.terrain.gen.world.to_xy(pose.lon, pose.lat);
        self.refresh_conditions(tv, &pose, x, y);
        let Some(cc) = self.cond.as_ref() else { return false };
        let (w, h) = self.resolution(prefs);
        let world = self.terrain.gen.world;
        let cat = self.sim.catalog.clone();
        let placed = cat.near(tv, pose.lon, pose.lat, 30_000.0);
        let insts: Vec<ObjInst> = placed
            .iter()
            .map(|p| {
                let (ox, oy) = world.to_xy(p.lon, p.lat);
                ObjInst { parts: &cat.items[p.idx].parts, x: ox, y: oy, z: self.terrain.height(ox, oy) as f64, heading: p.heading * DEG, dust: ((p.age_s / (SOL_S * 500.0)).min(1.0) * 0.8) as f32, warm: p.active }
            })
            .collect();
        // the wind carries the clouds along, so their pattern moves smoothly even when the wind changes
        if self.cloud_t.is_finite() {
            let (dx, dy) = cc.cond.model.cloud_drift((tv - self.cloud_t).clamp(0.0, 6.0 * 3600.0));
            self.cloud_shift = (self.cloud_shift.0 + dx, self.cloud_shift.1 + dy);
        }
        self.cloud_t = tv;
        let sky = self.assets.sky.as_ref();
        let scene = Scene { terrain: &self.terrain, sky: &cc.cond.model, stars: sky.map(|s| &s.catalog), milky: sky.and_then(|s| s.milkyway.as_ref()), objects: &insts, env: &cc.cond.env, thermal: &cc.lut, cloud_shift: self.cloud_shift };
        let cam = Camera { x, y, z: self.terrain.height(x, y) as f64 + EYE_M, yaw: self.cam.az * DEG, pitch: self.cam.el * DEG, fov: self.cam.fov * DEG };
        self.frame = self.frame.wrapping_add(1);
        let set = Settings { w, h, mode: self.cam.mode, gain: auto_gain(&cc.cond.model, self.cam.mode), frame: self.frame, max_range: 80_000.0 };
        let t0 = std::time::Instant::now();
        let img = render(&scene, &cam, &set);
        let ms = t0.elapsed().as_secs_f32() * 1000.0;
        self.render_ms = if self.picture.is_some() { 0.8 * self.render_ms + 0.2 * ms } else { ms };
        self.picture = Some(img);
        self.picture_at = self.real_t;
        self.dirty = false;
        self.adapt_resolution(prefs);
        true
    }

    /// Chooses the picture size from the frame time: smaller when slow, larger when there is room.
    fn adapt_resolution(&mut self, prefs: &Prefs) {
        if prefs.quality != 0 {
            return;
        }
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
        } else if self.fast_frames >= 40 && self.auto_res + 1 < RESOLUTIONS.len() {
            self.auto_res += 1;
            self.fast_frames = 0;
            self.render_ms *= 2.2;
        }
    }

    pub fn conditions_at_camera(&self) -> Option<&Conditions> {
        self.cond.as_ref().map(|c| &c.cond)
    }

    // ---------------------------------------------------------------------------------------------
    // commands

    pub fn add_waypoint(&mut self, lon: f64, lat: f64) -> Result<(), String> {
        if self.plan.len() >= MAX_WAYPOINTS {
            return Err(format!("a command holds at most {} waypoints: send or clear the plan first", MAX_WAYPOINTS));
        }
        let (lon, lat) = (wrap180(lon), lat.clamp(-89.0, 89.0));
        let from = self.plan.last().copied().unwrap_or_else(|| {
            let p = self.sim.view_pose();
            (p.lon, p.lat)
        });
        if dist_bearing(from.0, from.1, lon, lat).0 > crate::sim::MAX_LEG_M {
            return Err(format!("too far: a waypoint is at most {:.0} km from the one before it (or from the rover)", crate::sim::MAX_LEG_M / 1000.0));
        }
        self.plan.push((lon, lat));
        Ok(())
    }

    /// A waypoint straight ahead along the camera bearing from the rover as the operator sees it.
    pub fn add_waypoint_ahead(&mut self) -> Result<(), String> {
        let p = self.sim.view_pose();
        let from = self.plan.last().copied().unwrap_or((p.lon, p.lat));
        let (lon, lat) = destination(from.0, from.1, self.cam.az, AHEAD_M[self.cam.ahead]);
        self.add_waypoint(lon, lat)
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

    pub fn send_speed(&mut self) -> Result<u32, String> {
        self.sim.send_speed(self.speed_kmh / 3.6)
    }

    pub fn cancel_selected(&mut self) -> Result<u32, String> {
        let n = self.sim.cmds.len();
        let Some(c) = n.checked_sub(1 + self.cmd_sel).and_then(|i| self.sim.cmds.get(i)) else { return Err("select a command first".to_string()) };
        let id = c.id;
        self.sim.send_cancel(id)
    }

    pub fn adjust_speed(&mut self, delta_kmh: f64) {
        self.speed_kmh = (self.speed_kmh + delta_kmh).clamp(1.0, MAX_SPEED_KMH);
    }
}

/// Generator, ground and terrain with the map windows centred on a place, in the frame anchored at `anchor` (the heavy
/// part of following the rover).
pub fn build_world(assets: &Assets, chaos: Chaos, anchor: (f64, f64), lon: f64, lat: f64) -> Result<(Arc<dyn Ground>, Terrain), String> {
    let gen = session::build_generator(&assets.geo, chaos, anchor, lon, lat)?;
    let (x, y) = gen.world.to_xy(lon, lat);
    let terrain = Terrain::build(gen.clone(), x, y, &|_| {});
    let ground: Arc<dyn Ground> = Arc::new(PlanetGround::new(gen));
    Ok((ground, terrain))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_map_to_function_keys() {
        for (i, p) in Page::ALL.iter().enumerate() {
            assert_eq!(p.number() as usize, i + 1);
            assert_eq!(Page::from_f(p.number()), Some(*p));
        }
        assert_eq!(Page::from_f(0), None);
        assert_eq!(Page::from_f(9), None);
    }

    #[test]
    fn the_camera_turns_and_zooms_within_limits() {
        let mut c = CameraView::new(350.0);
        c.turn(20.0, 0.0);
        assert!((c.az - 10.0).abs() < 1e-9);
        c.turn(0.0, 500.0);
        assert_eq!(c.el, 85.0);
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
    }
}
