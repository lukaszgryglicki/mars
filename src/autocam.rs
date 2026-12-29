//! The auto camera: a camera that looks around by itself, slowly, as a director would show the place to an operator on
//! Earth. Between its looks it turns round along the skyline of the terrain, looks up at the sky or down at the ground and
//! sweeps the whole circle through a fish-eye lens 180 degrees wide; and it goes through a programme of everything worth a
//! look that its surroundings name (the bodies of the sky, the places and the machines on the ground, the features of the
//! terrain, what the weather and the sky do at the moment): each thing once before any comes again, what is gone soonest
//! first. A look is a little sequence: the camera turns to the thing, shows where it is in a wide view, frames it, shows it
//! in the kinds of picture that have something of it, goes down to the finest that its data hold and stays there a while,
//! and lets go. On a relay orbiter it does the same along the limb of Mars.
//!
//! This is a state machine that knows nothing of the game: `AutoCam::tick` moves a `CameraView`, and `Surroundings` says
//! what there is around the vehicle. Speeds are chosen on the screen (pixels a second), so that a view of 180 degrees and a
//! view of a second of arc both feel slow. Every movement is smooth: the azimuth, the elevation and the logarithm of the
//! field of view follow their goals at a limited speed and a limited acceleration. A thing that moves across the sky (a
//! planet, a moon, an orbiter) carries the camera with it: only what the camera is off its aim is turned with those limits.
//!
//! A hand on the camera (a key, the mouse, a typed aim) holds the auto camera for `HOLD_S` seconds, and it goes on from
//! where the hand left the camera. The hand is seen in the camera itself: it is anything the auto camera did not leave there.

use crate::game::CameraView;
use crate::gfx::W;
use crate::ground::HorizonMask;
use crate::pages::CAM_H;
use crate::render::CamMode;
use crate::sky::Projector;
use crate::util::*;

/// Seconds that a hand on the controls holds the auto camera.
pub const HOLD_S: f64 = 20.0;
/// Seconds of a pause between two calls that the camera lives through at most: a longer one (the window was hidden) is
/// taken as this long, so that the camera does not leap.
const MAX_FRAME_S: f64 = 1.0;
/// The steps that the movement is calculated in, whatever the frame rate.
const STEP_S: f64 = 0.05;
const PICTURE_W: f64 = W as f64;

/// The speed of a turn on the screen (pixels a second): the slowest and the fastest a pan is, and the most that any turn goes.
const PAN_PX_S: (f64, f64) = (14.0, 40.0);
const TURN_CAP_PX_S: f64 = 90.0;
const TURN_ACC_PX_S2: f64 = 24.0;
/// The most degrees a second and degrees a second squared that a turn has, whatever the view.
const TURN_CAP_DEG_S: f64 = 12.0;
const TURN_ACC_DEG_S2: f64 = 6.0;
const TILT_CAP_DEG_S: f64 = 8.0;
const TILT_ACC_DEG_S2: f64 = 5.0;
const TILT_CAP_PX_S: f64 = 45.0;
const TILT_ACC_PX_S2: f64 = 14.0;
/// A zoom changes the field of view by this fraction a second at most (more when it is far from the usual range), and
/// accelerates by this much a second squared.
const ZOOM_RATE: f64 = 0.08;
const ZOOM_ACC: f64 = 0.05;
/// A look whose view has further to go than this (in the logarithm of the field of view: 33 times, more than from the
/// fish-eye to `LOOK_FOV_MIN`) zooms faster, by a seventh of what is beyond it a second, and a view closer than 3 degrees
/// by `ZOOM_CLOSE` more for each time it is e times closer still: from the fish-eye to a second of arc and back within
/// the time of a look.
const ZOOM_FAR: f64 = 3.5;
const ZOOM_FAR_S: f64 = 7.0;
const ZOOM_CLOSE: f64 = 0.06;
/// The narrowest view that a look takes at a thing that asks for a wider one; below it the turns are counted on the sky,
/// not on the compass (a body near the zenith).
const LOOK_FOV_MIN: f64 = 5.0;
/// The seconds at the end of a look that the view widens again to the usual, still on the thing.
const RELEASE_S: f64 = 12.0;
/// The share of the height of the picture that a disc fills in the view that fits it.
const FIT_SHARE: f64 = 0.75;
/// The finest of a thing is worth a stage of its own when it is this much narrower than its frame.
const DEEP_WORTH: f64 = 0.6;
/// The view is never narrower than this many times what the aim is off: the camera does not zoom in blind.
const AIM_SHARE: f64 = 12.0;
/// A thing that is gone within this many seconds has its turn before the others, and one that is gone within `MIN_LEFT_S`
/// is not turned to any more.
const URGENT_S: f64 = 900.0;
const MIN_LEFT_S: f64 = 45.0;
/// The seconds that a kind of picture stays at the least, and the trip to a thing at the most.
const KIND_S: f64 = 20.0;
const TRIP_S: f64 = 70.0;
/// A thing that is this much (degrees) elsewhere from one step to the next has not moved there: the camera turns to it.
const JUMP_DEG: f64 = 3.0;
/// The most characters of what the camera says it does (the line of the picture holds them after its heading).
const STATUS_MAX: usize = 112;

/// Something worth a look.
#[derive(Clone, Debug)]
pub struct Interest {
    pub name: String,
    /// Where it is, in degrees: the azimuth from north and the elevation.
    pub az: f64,
    pub el: f64,
    /// The field of view (degrees) that shows it well: its frame.
    pub fov: f64,
    /// How much the camera likes to look at it.
    pub weight: f64,
    /// It is a body of the sky: only the pictures of light show it, unless it names its own (`modes`).
    pub sky: bool,
    /// The field of view (degrees) that shows where it is, held for a moment before the frame (0: none).
    pub wide: f64,
    /// The narrowest field of view (degrees) that its data fill: a pixel of the picture is a texel of its map there
    /// (0: its frame shows all there is).
    pub deep: f64,
    /// Half of its size on the sky (degrees): a look at its finest picks a spot within it.
    pub radius: f64,
    /// The seconds that it can still be seen (it sets, passes, ends); infinite when it stays, 0 when it is not to be seen
    /// now (not risen high enough yet).
    pub left_s: f64,
    /// The kinds of picture that show something of it, its main one (the one with its finest data) last: a look begins
    /// in the picture of visible light when that is one of them (else in the main one), goes through the others and
    /// ends in the main one, for the finest (none: the picture changes by chance, as between the looks).
    pub modes: Vec<CamMode>,
    /// What there is to say of it after its name (" with Io and Europa, 37 degrees up, sets in 2 h 10 min").
    pub note: String,
    /// Finer data of it are on their way to this computer: it waits for them while there is something else to show; a
    /// look at it all the same waits a little at its finest, and it has another turn once the data are here.
    pub coming: bool,
}

impl Default for Interest {
    fn default() -> Interest {
        Interest { name: String::new(), az: 0.0, el: 0.0, fov: 60.0, weight: 1.0, sky: false, wide: 0.0, deep: 0.0, radius: 0.0, left_s: f64::INFINITY, modes: Vec::new(), note: String::new(), coming: false }
    }
}

impl Interest {
    /// Whether the camera can turn to it now, with a picture of light or without.
    fn usable(&self, light: bool) -> bool {
        (light || !self.sky || !self.modes.is_empty()) && self.weight > 0.0 && self.az.is_finite() && self.el.is_finite() && self.fov.is_finite() && self.left_s >= MIN_LEFT_S
    }

    /// The view that frames it, `zoom` times its own.
    fn frame(&self, zoom: f64) -> f64 {
        let want = if self.fov.is_finite() && self.fov > 0.0 { self.fov } else { 60.0 };
        let lo = LOOK_FOV_MIN.min(want).max(CameraView::FOV_MIN);
        (want * zoom).clamp(lo, lo.max(60.0))
    }

    /// The narrowest view of it, when that is well under its frame.
    fn deepest(&self, frame: f64) -> Option<f64> {
        (self.deep > 0.0 && self.deep < DEEP_WORTH * frame).then(|| self.deep.max(CameraView::FOV_MIN))
    }
}

/// What the auto camera needs to know about the surroundings of the vehicle: the rover's, or an orbiter's.
#[derive(Clone, Debug)]
pub struct Surroundings {
    /// The elevation of the terrain's skyline in every direction (an orbiter's: the limb of Mars).
    pub horizon: HorizonMask,
    pub sun_up: bool,
    pub interests: Vec<Interest>,
    /// The lowest elevation (degrees) that the camera turns to by itself: the rover's a little down, an orbiter's straight
    /// down.
    pub floor: f64,
    /// The elevations (degrees, lowest first) of a look at the ground, and its fields of view (degrees, narrowest first).
    pub ground: (f64, f64),
    pub ground_fov: (f64, f64),
    /// Whose surroundings these are (the rover's 0, an orbiter's its own number): each has its own programme.
    pub vantage: usize,
}

impl Surroundings {
    /// The rover's surroundings: its skyline, the Sun, and what there is to look at.
    pub fn rover(horizon: HorizonMask, sun_up: bool, interests: Vec<Interest>) -> Surroundings {
        Surroundings { horizon, sun_up, interests, floor: -30.0, ground: (-30.0, -12.0), ground_fov: (45.0, 85.0), vantage: 0 }
    }

    /// A flat plain by day with nothing to see.
    pub fn flat() -> Surroundings {
        Surroundings::rover(HorizonMask::flat(0.0, 0.0), true, Vec::new())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scene {
    /// Turns slowly and keeps the skyline in the picture.
    Horizon,
    /// A steady turn all the way round, through a fish-eye lens.
    Sweep,
    Sky,
    Ground,
    /// Turns to something, shows it down to its finest and stays with it a while.
    Look,
}

/// How far a look at something has come.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    /// On the way to it, through a view wide enough to turn in.
    Turn,
    /// The view that shows where it is.
    Wide,
    /// Its frame.
    Fit,
    /// Its frame in each of its kinds of picture.
    Kinds,
    /// The finest that its data hold.
    Deep,
    /// The view widens to the usual again, still on it.
    Release,
}

/// What one vantage has been shown in this round of its programme.
#[derive(Clone, Debug, Default)]
struct Round {
    shown: Vec<String>,
    /// The last few that were shown, the latest last: they do not come first in the next round.
    recent: Vec<String>,
    /// What was waiting for finer data when it was listed or looked at last: it has its turn first once they are here.
    awaited: Vec<String>,
}

/// The camera as the auto camera left it.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Shot {
    az: f64,
    el: f64,
    fov: f64,
    mode: CamMode,
}

impl Shot {
    fn of(cam: &CameraView) -> Shot {
        Shot { az: cam.az, el: cam.el, fov: cam.fov, mode: cam.mode }
    }
}

/// The speed of one axis of the camera.
#[derive(Clone, Copy, Debug, Default)]
struct Axis {
    v: f64,
}

impl Axis {
    /// Moves `x` towards `goal` and returns where it is: at most `vmax` a second, accelerating at most `acc`, and slowing
    /// down early enough to arrive without overshooting.
    fn follow(&mut self, x: f64, goal: f64, vmax: f64, acc: f64, dt: f64) -> f64 {
        let err = goal - x;
        let want = err.signum() * vmax.min(0.7 * (2.0 * acc * err.abs()).sqrt()).min(2.0 * err.abs());
        self.v += (want - self.v).clamp(-acc * dt, acc * dt);
        x + self.v * dt
    }

    /// Moves `x` at the speed `rate`, getting there at most `acc` at a time.
    fn drift(&mut self, x: f64, rate: f64, acc: f64, dt: f64) -> f64 {
        self.v += (rate - self.v).clamp(-acc * dt, acc * dt);
        x + self.v * dt
    }
}

#[derive(Clone, Debug)]
pub struct AutoCam {
    pub on: bool,
    rng: Rng,
    last: Option<Shot>,
    held: f64,
    scene: Scene,
    scene_left: f64,
    age: f64,
    look: Option<Interest>,
    /// The programmes of the vantages, and what the next look of the one on show is planned to be.
    rounds: Vec<Round>,
    vantage: usize,
    next: Option<String>,
    /// How much narrower than the usual a look at something is, and how far it has come.
    look_zoom: f64,
    stage: Stage,
    stage_age: f64,
    /// The seconds left of the stay of the stage, once the camera is where the stage wants it.
    stay: Option<f64>,
    /// The look has shown the thing in its frame; the thing left the surroundings; the look waits for finer data of it.
    arrived: bool,
    gone: bool,
    waited: bool,
    /// Where the look at the finest aims, off the middle of the thing (degrees of azimuth and elevation), and how much
    /// wider than the finest it is.
    spot: V3,
    deep_zoom: f64,
    /// The kinds of picture that the look has shown the thing in.
    kinds: Vec<CamMode>,
    /// Where the thing looked at was at the last step, how far it has carried the camera in this call, and its speed.
    seen: Option<(f64, f64)>,
    moved: (f64, f64),
    rate: (f64, f64),
    release_fov: f64,
    az: Axis,
    el: Axis,
    zoom: Axis,
    /// The speed of a pan on the screen (pixels a second, positive: to the east) and the seconds it goes on.
    pan_px_s: f64,
    leg_left: f64,
    /// Where the skyline sits in the picture: this fraction of the picture's height below the middle.
    off: f64,
    /// The elevation of a look up or down.
    tilt: f64,
    fov_goal: f64,
    fov_left: f64,
    mode_left: f64,
    /// Seconds since the kind of picture changed.
    mode_age: f64,
    sway: f64,
}

impl AutoCam {
    pub fn new(seed: u64) -> AutoCam {
        AutoCam {
            on: false,
            rng: Rng::new(seed),
            last: None,
            held: 0.0,
            scene: Scene::Horizon,
            scene_left: 0.0,
            age: 0.0,
            look: None,
            rounds: Vec::new(),
            vantage: 0,
            next: None,
            look_zoom: 1.0,
            stage: Stage::Turn,
            stage_age: 0.0,
            stay: None,
            arrived: false,
            gone: false,
            waited: false,
            spot: V3::new(0.0, 0.0, 0.0),
            deep_zoom: 1.0,
            kinds: Vec::new(),
            seen: None,
            moved: (0.0, 0.0),
            rate: (0.0, 0.0),
            release_fov: 70.0,
            az: Axis::default(),
            el: Axis::default(),
            zoom: Axis::default(),
            pan_px_s: 0.0,
            leg_left: 0.0,
            off: 0.1,
            tilt: 0.0,
            fov_goal: 70.0,
            fov_left: 0.0,
            mode_left: 0.0,
            mode_age: KIND_S,
            sway: 0.0,
        }
    }

    /// Switches the auto camera on or off; when it goes on it starts a new scene from where the camera is.
    pub fn set_on(&mut self, on: bool) {
        self.on = on;
        self.last = None;
        self.held = 0.0;
        self.restart();
        self.mode_left = self.rng.range(15.0, 40.0);
    }

    /// Seconds that a hand on the camera still holds the auto camera.
    pub fn held_s(&self) -> f64 {
        self.held
    }

    pub fn scene(&self) -> Scene {
        self.scene
    }

    /// What the camera looks at, while it does.
    pub fn looking_at(&self) -> Option<&Interest> {
        self.look.as_ref().filter(|_| self.on && self.scene == Scene::Look && self.held <= 0.0)
    }

    /// How far the look has come.
    pub fn stage(&self) -> Stage {
        self.stage
    }

    pub(crate) fn framed_sky(&self) -> bool {
        self.looking_at().is_some_and(|l| l.sky)
            && (self.stage == Stage::Kinds || (self.stay.is_some() && matches!(self.stage, Stage::Fit | Stage::Deep)))
    }

    pub(crate) fn inspecting(&self) -> Option<&Interest> {
        self.looking_at().filter(|l| self.stage == Stage::Deep && self.stay.is_some() && self.native(l))
    }

    fn native(&self, l: &Interest) -> bool {
        self.deep_zoom == 1.0 || l.deep == CameraView::FOV_MIN
    }

    /// What the next look is planned to be (it changes when something cannot wait).
    pub fn next_up(&self) -> Option<&str> {
        self.next.as_deref()
    }

    /// What the camera is doing, for the picture.
    pub fn status(&self) -> String {
        if self.held > 0.0 {
            return format!("HELD {:.0} S", self.held.ceil());
        }
        match (self.scene, &self.look) {
            (Scene::Look, Some(l)) => {
                let mut s = format!("LOOKING AT {}{}", l.name.to_uppercase(), l.note.to_uppercase());
                if self.stage == Stage::Deep {
                    s += if l.coming { ": WAITS FOR ITS FINEST DATA" } else { ": DEEPEST ZOOM" };
                }
                let next = self.next.as_ref().map(|n| format!(" - NEXT: {}", n.to_uppercase()));
                match next {
                    Some(n) if s.chars().count() + n.chars().count() <= STATUS_MAX => s + &n,
                    _ => s.chars().take(STATUS_MAX).collect(),
                }
            }
            (Scene::Sweep, _) => "WIDE SWEEP".to_string(),
            (Scene::Sky, _) => "SKY".to_string(),
            (Scene::Ground, _) => "GROUND".to_string(),
            _ => "HORIZON".to_string(),
        }
    }

    /// Starts a new scene at the next step, from the camera as it is.
    fn restart(&mut self) {
        self.scene_left = 0.0;
        self.fov_left = 0.0;
        self.az = Axis::default();
        self.el = Axis::default();
        self.zoom = Axis::default();
        self.look = None;
        self.stage = Stage::Turn;
        self.stay = None;
        self.seen = None;
        self.rate = (0.0, 0.0);
    }

    /// Advances the auto camera by `dt` seconds and moves the camera; true when the camera changed.
    pub fn tick(&mut self, dt: f64, cam: &mut CameraView, sur: &Surroundings) -> bool {
        if !self.on || dt.is_nan() || dt <= 0.0 || !(cam.az.is_finite() && cam.el.is_finite() && cam.fov.is_finite() && cam.fov > 0.0) {
            return false;
        }
        let mut dt = dt.min(MAX_FRAME_S);
        if self.last.is_some_and(|s| s != Shot::of(cam)) {
            self.held = HOLD_S;
        }
        if self.held > 0.0 {
            self.held -= dt;
            self.last = Some(Shot::of(cam));
            if self.held <= 0.0 {
                self.held = 0.0;
                self.restart();
                self.mode_left = self.rng.range(25.0, 60.0);
            }
            return false;
        }
        let before = Shot::of(cam);
        let whole = dt;
        self.moved = (0.0, 0.0);
        while dt > 1e-9 {
            let h = dt.min(STEP_S);
            self.step(h, cam, sur);
            dt -= h;
        }
        if self.scene == Scene::Look && self.seen.is_some() {
            self.rate = (self.moved.0 / whole, self.moved.1 / whole);
        }
        self.last = Some(Shot::of(cam));
        self.last != Some(before)
    }

    fn step(&mut self, dt: f64, cam: &mut CameraView, sur: &Surroundings) {
        self.age += dt;
        self.scene_left -= dt;
        self.leg_left -= dt;
        self.fov_left -= dt;
        self.mode_left -= dt;
        self.mode_age += dt;
        // a look at a thing that names its kinds of picture goes through those; else the picture changes by chance
        let own_kinds = self.scene == Scene::Look && self.look.as_ref().is_some_and(|l| !l.modes.is_empty());
        if self.mode_left <= 0.0 && !own_kinds {
            cam.mode = self.next_mode(cam.mode, sur.sun_up);
            self.mode_left = self.rng.range(20.0, 70.0);
            self.mode_age = 0.0;
        }
        if self.scene == Scene::Look {
            let name = self.look.as_ref().map(|l| l.name.as_str());
            match sur.interests.iter().find(|i| Some(i.name.as_str()) == name) {
                Some(i) => self.look = Some(i.clone()),
                None => {
                    self.gone = true;
                    self.scene_left = 0.0;
                }
            }
        }
        if self.scene_left <= 0.0 || (self.scene == Scene::Look && self.look.is_none()) {
            self.begin_scene(cam, sur);
        }
        if self.scene != Scene::Look {
            if self.leg_left <= 0.0 {
                self.new_leg();
            }
            if self.fov_left <= 0.0 {
                self.new_fov_goal(sur);
            }
        }
        let fov = cam.fov.clamp(CameraView::FOV_MIN, CameraView::FOV_MAX);
        let deg_px = fov / PICTURE_W;
        let half_v = half_vfov(fov);
        let turn_cap = (TURN_CAP_PX_S * deg_px).min(TURN_CAP_DEG_S);
        let turn_acc = (TURN_ACC_PX_S2 * deg_px).clamp(1e-9, TURN_ACC_DEG_S2);
        let tilt_cap = (TILT_CAP_PX_S * deg_px).min(TILT_CAP_DEG_S);
        let tilt_acc = (TILT_ACC_PX_S2 * deg_px).clamp(1e-9, TILT_ACC_DEG_S2);
        // a slow sway keeps a view that stays on one thing from being quite still
        let (sway_a, sway_e) = ((self.age * 0.37 + self.sway).sin(), (self.age * 0.29 + 2.0 * self.sway).sin());
        let sway = |f: f64| (0.05 * f * sway_a, 0.04 * f * sway_e);
        // the further a view is from the usual, the faster it comes back
        let usual = (fov / 60.0).ln().abs();
        let bonus = 0.04 * usual.min(3.0);
        let mut az = cam.az;
        let mut el = cam.el;
        let mut goal_fov = self.fov_goal;
        let mut zoom_cap = ZOOM_RATE;
        let mut zoom_acc = ZOOM_ACC;
        match (self.scene, self.look.clone()) {
            (Scene::Look, Some(l)) => {
                // the thing moves across the sky: it carries the camera with it, and only what the camera is off its aim
                // is turned with the limits
                if let Some((az0, el0)) = self.seen {
                    if angle_between(az0, el0, l.az, l.el) <= JUMP_DEG {
                        let (mut d_az, mut d_el) = (wrap180(l.az - az0), l.el - el0);
                        // At a pole even a small step can reverse the bearing.
                        if el0.abs().max(l.el.abs()) > 80.0 {
                            let f = cam.frame().0 + (direction(l.az, l.el) - direction(az0, el0));
                            let (a, e) = bearing_of(f, az);
                            (d_az, d_el) = (wrap180(a - az), e - el);
                        }
                        az += d_az;
                        el += d_el;
                        self.moved = (self.moved.0 + d_az, self.moved.1 + d_el);
                    }
                }
                self.seen = Some((l.az, l.el));
                self.stage_age += dt;
                let fit = l.frame(self.look_zoom);
                let deep = l.deepest(fit);
                let wide = (l.wide > fit).then(|| l.wide.min(140.0));
                let (aim_az, aim_el, frame) = match (self.stage, deep) {
                    (Stage::Deep, Some(d)) => {
                        let (a, e) = bearing_of(direction(l.az, l.el) + self.spot, l.az);
                        (a, e, if d == CameraView::FOV_MIN { d } else { (d * self.deep_zoom).min(fit) })
                    }
                    _ => (l.az, l.el, fit),
                };
                let off = angle_between(az, el, aim_az, aim_el);
                let there = |view: f64| off < 0.1 * fov && (fov / view).ln().abs() < 0.12;
                // its first kind of picture, as soon as the one that is on has had its time
                if let Some(&main) = l.modes.last().filter(|_| !l.modes.contains(&cam.mode) && self.mode_age >= KIND_S) {
                    cam.mode = if l.modes.contains(&CamMode::Visible) { CamMode::Visible } else { main };
                    self.mode_age = 0.0;
                }
                if l.modes.contains(&cam.mode) && !self.kinds.contains(&cam.mode) {
                    self.kinds.push(cam.mode);
                }
                match self.stage {
                    Stage::Turn => {
                        if off <= (0.6 * fit).max(8.0) {
                            // the trip had its limit; the way down to the frame has its own
                            self.scene_left = TRIP_S;
                            self.enter_stage(if wide.is_some() { Stage::Wide } else { Stage::Fit });
                        }
                    }
                    Stage::Wide => {
                        if there(wide.unwrap_or(fit)) && self.stay.is_none() {
                            self.stay = Some(self.rng.range(3.0, 5.0));
                        }
                        if self.stayed(dt) || wide.is_none() {
                            self.enter_stage(Stage::Fit);
                        }
                    }
                    Stage::Fit => {
                        if there(fit) && self.stay.is_none() {
                            // it has had its turn; from here the stages end the look
                            let more = deep.is_some() || l.modes.iter().any(|m| !self.kinds.contains(m));
                            self.stay = Some(if more { self.rng.range(5.0, 9.0) } else { self.rng.range(10.0, 22.0) });
                            self.release_fov = self.log_range(55.0, 85.0);
                            self.scene_left = f64::INFINITY;
                            self.arrived = true;
                            self.note_shown(&l);
                        }
                        if self.stayed(dt) {
                            self.enter_stage(if !l.modes.is_empty() { Stage::Kinds } else { Stage::Deep });
                        }
                    }
                    Stage::Kinds => {
                        if deep.is_some() && l.left_s < MIN_LEFT_S && l.modes.last() == Some(&cam.mode) && l.modes.iter().all(|m| self.kinds.contains(m)) {
                            self.enter_stage(Stage::Deep);
                        } else if self.mode_age >= KIND_S {
                            // each of its kinds in turn, and the main one at the end
                            match l.modes.iter().find(|m| !self.kinds.contains(m)).or(l.modes.last().filter(|m| **m != cam.mode)) {
                                Some(&m) => {
                                    cam.mode = m;
                                    self.mode_age = 0.0;
                                    self.kinds.push(m);
                                }
                                None => self.enter_stage(Stage::Deep),
                            }
                        }
                    }
                    Stage::Deep => {
                        if deep.is_none() || (self.stay.is_none() && self.stage_age > TRIP_S) {
                            self.enter_stage(Stage::Release);
                        } else if there(frame) && self.stay.is_none() {
                            self.waited = l.coming;
                            self.stay = Some(if l.coming { self.rng.range(20.0, 30.0) } else { self.rng.range(12.0, 20.0) });
                        } else if self.waited && !l.coming {
                            // its data came while the camera waited for them: the stay begins again
                            self.waited = false;
                            self.stay = Some(self.rng.range(12.0, 20.0));
                        }
                        if self.stayed(dt) {
                            if l.coming {
                                self.note_awaited(&l.name);
                            }
                            self.enter_stage(Stage::Release);
                        }
                    }
                    Stage::Release => {
                        if self.stage_age >= RELEASE_S && ((fov / self.release_fov).ln().abs() < 0.6 || self.stage_age >= 4.0 * RELEASE_S) {
                            self.scene_left = 0.0;
                        }
                    }
                }
                let (sway_az, sway_el) = if self.stage == Stage::Deep && self.native(&l) { (0.0, 0.0) } else { sway(frame) };
                // far to go: first a wide enough view to turn in, then the views of the thing (the view closes in only as
                // the camera nears its aim), and at the end a wider one again (the view that the next scene starts from),
                // still on the thing
                goal_fov = match self.stage {
                    Stage::Turn => fov.clamp(60.0, 140.0),
                    Stage::Wide => wide.unwrap_or(fit),
                    Stage::Release => self.release_fov,
                    Stage::Deep => frame.max((AIM_SHARE * off).min(fov)),
                    Stage::Fit | Stage::Kinds => fit.max((AIM_SHARE * off).min(fov)),
                };
                // in a close view the turn is counted on the sky: near the zenith the azimuth runs far for a little of it
                let on_sky = if fov < 0.9 * LOOK_FOV_MIN { 1.0 / (el * DEG).cos().abs().max(0.05) } else { 1.0 };
                let goal_az = az + wrap180(aim_az + sway_az - az);
                az = self.az.follow(az, goal_az, turn_cap * on_sky, turn_acc * on_sky, dt);
                el = self.el.follow(el, (aim_el + sway_el).clamp(cam.el_min, CameraView::EL_MAX), tilt_cap, tilt_acc, dt);
                // a view with far to go (down to a disc of seconds of arc, and back) goes faster, and so does a close one
                let end = match self.stage {
                    Stage::Turn | Stage::Wide | Stage::Release => goal_fov,
                    _ => frame,
                };
                let far = ((fov / end.clamp(CameraView::FOV_MIN, CameraView::FOV_MAX)).ln().abs() - ZOOM_FAR).max(0.0) / ZOOM_FAR_S;
                let base = if self.stage == Stage::Release { 0.13 } else { 0.1 };
                zoom_cap = (base + ZOOM_CLOSE * (usual - 3.0).max(0.0)).max(far - bonus);
                zoom_acc = zoom_acc.max(0.4 * far).max(if fov < 0.9 * LOOK_FOV_MIN { 0.5 * (zoom_cap + bonus) } else { 0.0 });
            }
            (scene, _) => {
                let (_, sway_el) = sway(fov);
                let rate = (self.pan_px_s * deg_px).clamp(-TURN_CAP_DEG_S, TURN_CAP_DEG_S);
                az = self.az.drift(az, rate, turn_acc, dt);
                let (goal_el, top) = match scene {
                    Scene::Sky => (self.tilt + sway_el, 88.0),
                    Scene::Ground => (self.tilt + sway_el, 60.0),
                    _ => (sky_mean(&sur.horizon, az, fov) + self.off * 2.0 * half_v, 60.0),
                };
                el = self.el.follow(el, goal_el.clamp(sur.floor, top), tilt_cap, tilt_acc, dt);
            }
        }
        zoom_cap += bonus;
        let ln_fov = self.zoom.follow(fov.ln(), goal_fov.clamp(CameraView::FOV_MIN, CameraView::FOV_MAX).ln(), zoom_cap, zoom_acc, dt);
        if !(az.is_finite() && el.is_finite() && ln_fov.is_finite()) {
            self.az = Axis::default();
            self.el = Axis::default();
            self.zoom = Axis::default();
            return;
        }
        cam.az = wrap360(az);
        cam.el = el.clamp(cam.el_min, CameraView::EL_MAX);
        cam.fov = ln_fov.exp().clamp(CameraView::FOV_MIN, CameraView::FOV_MAX);
        if (cam.fov - goal_fov).abs() <= goal_fov * 1e-12 {
            cam.fov = goal_fov.clamp(CameraView::FOV_MIN, CameraView::FOV_MAX);
        }
    }

    /// The look goes on to its next stage; the look at the finest picks its spot on the thing.
    fn enter_stage(&mut self, stage: Stage) {
        self.stage = stage;
        self.stage_age = 0.0;
        self.stay = None;
        if stage == Stage::Deep {
            let (r, a) = (self.rng.f64().sqrt(), self.rng.range(0.0, TAU));
            if let Some(l) = &self.look {
                let p = Projector::new(l.az * DEG, l.el * DEG, 1.0, 2, 2);
                self.spot = (p.right * a.sin() + p.up * a.cos()) * (0.6 * l.radius.max(0.0) * r * DEG).tan();
            }
            self.deep_zoom = self.rng.range(0.6, 1.4).max(1.0);
        }
    }

    /// Counts the stay of the stage down once it has begun; true when it is over.
    fn stayed(&mut self, dt: f64) -> bool {
        match self.stay.as_mut() {
            Some(s) => {
                *s -= dt;
                *s <= 0.0
            }
            None => false,
        }
    }

    fn round(&mut self) -> &mut Round {
        if self.rounds.len() <= self.vantage {
            self.rounds.resize(self.vantage + 1, Round::default());
        }
        &mut self.rounds[self.vantage]
    }

    /// The thing has had its turn in this round.
    fn note_shown(&mut self, l: &Interest) {
        let round = self.round();
        if !round.shown.contains(&l.name) {
            round.shown.push(l.name.clone());
        }
        if !l.coming {
            round.awaited.retain(|n| *n != l.name);
        }
        round.recent.retain(|n| *n != l.name);
        round.recent.push(l.name.clone());
        if round.recent.len() > 3 {
            round.recent.remove(0);
        }
    }

    /// The thing waits for finer data: it has a turn of its own when they are here (the list keeps the latest 64).
    fn note_awaited(&mut self, name: &str) {
        let round = self.round();
        if !round.awaited.iter().any(|n| n == name) {
            round.awaited.push(name.to_string());
            if round.awaited.len() > 64 {
                round.awaited.remove(0);
            }
        }
    }

    /// The next thing to look at among `usable` (not `skip`): what waited for its finest data and has them now, then what has not
    /// had its turn in this round - the one that is gone soonest when one cannot wait, the one that was planned, or one by
    /// chance, as much as it weighs; a thing whose data are still on their way comes after all the others. When all have
    /// had their turn a new round begins.
    fn choose<'a>(&mut self, usable: &[&'a Interest], skip: Option<&str>) -> Option<&'a Interest> {
        let round = self.round().clone();
        let free: Vec<&'a Interest> = usable.iter().copied().filter(|i| Some(i.name.as_str()) != skip).collect();
        if let Some(i) = free.iter().find(|i| !i.coming && round.awaited.contains(&i.name)) {
            return Some(*i);
        }
        let mut cand: Vec<&'a Interest> = free.iter().copied().filter(|i| !round.shown.contains(&i.name)).collect();
        if cand.is_empty() {
            let last = round.recent.last();
            cand = free.iter().copied().filter(|i| usable.len() < 3 || Some(&i.name) != last).collect();
            if skip.is_none() {
                self.round().shown.clear();
            }
        }
        if cand.iter().any(|i| !i.coming) {
            cand.retain(|i| !i.coming);
        }
        if let Some(i) = cand.iter().filter(|i| i.left_s < URGENT_S).min_by(|a, b| a.left_s.total_cmp(&b.left_s)) {
            return Some(*i);
        }
        if let (None, Some(planned)) = (skip, self.next.take()) {
            if let Some(i) = cand.iter().find(|i| i.name == planned) {
                return Some(*i);
            }
        }
        if cand.is_empty() {
            return None;
        }
        let mut w: Vec<f64> = cand.iter().map(|i| if round.recent.contains(&i.name) { i.weight * 0.1 } else { i.weight }).collect();
        if w.iter().all(|x| *x <= 0.0) {
            w = vec![1.0; cand.len()];
        }
        Some(cand[self.pick(&w)])
    }

    /// How many of `usable` have not had their turn in this round (not counting those whose data are on their way), and
    /// whether one of them cannot wait.
    fn waiting(&mut self, usable: &[&Interest]) -> (usize, bool) {
        let round = self.round();
        let fresh: Vec<&&Interest> = usable.iter().filter(|i| !i.coming && !round.shown.contains(&i.name)).collect();
        let urgent = fresh.iter().any(|i| i.left_s < URGENT_S) || usable.iter().any(|i| !i.coming && round.awaited.contains(&i.name));
        (fresh.len(), urgent)
    }

    /// The next kind of picture: not the one that is on, the favourites likelier, the low-light camera at night.
    fn next_mode(&mut self, now: CamMode, sun_up: bool) -> CamMode {
        let mut w: Vec<f64> = CamMode::ALL
            .iter()
            .map(|m| match m {
                CamMode::Visible => 5.0,
                CamMode::LowLight => {
                    if sun_up {
                        1.0
                    } else {
                        4.0
                    }
                }
                CamMode::Nir | CamMode::Thermal | CamMode::Multispectrum => 2.0,
                CamMode::ThermalTriple => 1.5,
                CamMode::Elevation3d | CamMode::Slope3d => 1.2,
                CamMode::Uv | CamMode::Radar | CamMode::Lidar => 1.0,
            })
            .collect();
        if let Some(i) = CamMode::ALL.iter().position(|m| *m == now) {
            w[i] = 0.0;
        }
        CamMode::ALL[self.pick(&w)]
    }

    /// The next scene, from the camera as it is.
    fn begin_scene(&mut self, cam: &CameraView, sur: &Surroundings) {
        // a fish-eye does not stay long after the sweep that it was for
        if self.scene == Scene::Sweep {
            self.fov_left = self.fov_left.min(self.rng.range(2.0, 8.0));
        }
        let after_look = self.scene == Scene::Look;
        if after_look {
            self.end_look();
        }
        self.vantage = sur.vantage;
        let light = cam.mode.is_light();
        let usable: Vec<&Interest> = sur.interests.iter().filter(|i| i.usable(light)).collect();
        for i in usable.iter().filter(|i| i.coming) {
            self.note_awaited(&i.name);
        }
        // the more there is that has not had its turn, the more often the camera turns to its programme; at once when
        // something cannot wait, with one scene of another kind between two such looks
        let (fresh, urgent) = self.waiting(&usable);
        let more = fresh.min(15) as f64;
        let w = [
            if after_look && !urgent { 100.0 } else { 50.0 },
            if self.scene == Scene::Sweep { 0.0 } else { 8.0 },
            (if sur.sun_up { 16.0 } else { 28.0 }) * if light { 1.0 } else { 0.15 },
            if self.scene == Scene::Ground { 0.0 } else { 8.0 },
            if usable.is_empty() || (urgent && after_look) {
                0.0
            } else if urgent {
                1e9
            } else if after_look {
                7.0 + 3.0 * more
            } else {
                20.0 + 6.0 * more
            },
        ];
        let kind = [Scene::Horizon, Scene::Sweep, Scene::Sky, Scene::Ground, Scene::Look][self.pick(&w)];
        self.scene = kind;
        self.age = 0.0;
        self.sway = self.rng.range(0.0, std::f64::consts::TAU);
        self.look = None;
        self.leg_left = 0.0;
        match kind {
            Scene::Horizon => {
                self.scene_left = self.rng.range(18.0, 45.0);
                self.off = self.rng.range(0.03, 0.2);
            }
            Scene::Sweep => {
                self.scene_left = self.rng.range(25.0, 50.0);
                self.off = self.rng.range(0.05, 0.22);
                self.pan_px_s = self.pan_sign() * self.rng.range(PAN_PX_S.0, 0.75 * PAN_PX_S.1);
                self.leg_left = self.scene_left + 1.0;
                self.fov_left = 0.0;
            }
            Scene::Sky => {
                self.scene_left = self.rng.range(12.0, 30.0);
                self.tilt = if self.rng.chance(0.12) { self.rng.range(70.0, 88.0) } else { self.rng.range(20.0, 65.0) };
            }
            Scene::Ground => {
                self.scene_left = self.rng.range(6.0, 14.0);
                self.tilt = -self.rng.range(-sur.ground.1, -sur.ground.0);
            }
            Scene::Look => {
                let pick = self.choose(&usable, None).cloned();
                self.next = pick.as_ref().and_then(|p| self.choose(&usable, Some(&p.name))).map(|n| n.name.clone());
                self.look = pick;
                self.look_zoom = self.rng.range(0.8, 1.4);
                self.stage = Stage::Turn;
                self.stage_age = 0.0;
                self.stay = None;
                (self.arrived, self.gone, self.waited) = (false, false, false);
                self.kinds.clear();
                // the trip has a limit; the stay starts when the camera is there
                self.scene_left = TRIP_S;
            }
        }
    }

    /// A look is over: a thing the camera never got to has had its turn all the same (it does not try again at once), the
    /// picture changes by chance again, and the camera goes on at the speed it had with the thing.
    fn end_look(&mut self) {
        if let Some(l) = self.look.take() {
            if !self.arrived && !self.gone {
                self.note_shown(&l);
            }
            if !l.modes.is_empty() {
                self.mode_left = self.rng.range(20.0, 70.0);
            }
        }
        self.az.v += self.rate.0.clamp(-TURN_CAP_DEG_S, TURN_CAP_DEG_S);
        self.el.v += self.rate.1.clamp(-TILT_CAP_DEG_S, TILT_CAP_DEG_S);
        self.rate = (0.0, 0.0);
        self.seen = None;
    }

    /// The direction of the next pan: the way it went before, more often than not.
    fn pan_sign(&mut self) -> f64 {
        let before = if self.pan_px_s < 0.0 { -1.0 } else { 1.0 };
        if self.rng.chance(0.6) {
            before
        } else {
            -before
        }
    }

    /// A new stretch of one pan: a new speed, a pause now and then, and a nudge of the skyline's place in the picture.
    fn new_leg(&mut self) {
        self.leg_left = self.rng.range(4.0, 14.0);
        self.pan_px_s = if self.rng.chance(0.18) {
            0.0
        } else {
            let slow = if matches!(self.scene, Scene::Sky | Scene::Ground) { 0.5 } else { 1.0 };
            self.pan_sign() * self.rng.range(PAN_PX_S.0, PAN_PX_S.1) * slow
        };
        if self.rng.chance(0.3) {
            self.off = (self.off + self.rng.range(-0.05, 0.05)).clamp(0.0, 0.24);
        }
    }

    /// A new field of view for a while: mostly the usual, now and then a wide one (up to the fish-eye) or a close one.
    fn new_fov_goal(&mut self, sur: &Surroundings) {
        let r = self.rng.f64();
        self.fov_goal = match self.scene {
            Scene::Sweep => {
                if r < 0.4 {
                    CameraView::FOV_MAX
                } else {
                    self.rng.range(120.0, 175.0)
                }
            }
            Scene::Sky => self.log_range(60.0, 120.0),
            Scene::Ground => self.log_range(sur.ground_fov.0, sur.ground_fov.1),
            _ => {
                if r < 0.84 {
                    self.log_range(55.0, 90.0)
                } else if r < 0.92 {
                    self.log_range(100.0, 180.0)
                } else {
                    self.log_range(26.0, 50.0)
                }
            }
        };
        self.fov_left = self.rng.range(12.0, 35.0);
    }

    fn log_range(&mut self, lo: f64, hi: f64) -> f64 {
        self.rng.range(lo.ln(), hi.ln()).exp()
    }

    /// One of the weights, by chance, in proportion to its size (never one that is zero).
    fn pick(&mut self, w: &[f64]) -> usize {
        let total: f64 = w.iter().sum();
        let mut r = self.rng.f64() * total;
        let mut last = 0;
        for (i, x) in w.iter().enumerate() {
            if *x > 0.0 {
                last = i;
                if r < *x {
                    return i;
                }
                r -= *x;
            }
        }
        last
    }
}

/// Half of the vertical field of view (degrees) of the picture when its horizontal field of view is `fov`.
pub fn half_vfov(fov: f64) -> f64 {
    let p = Projector::new(0.0, 0.0, fov * DEG, W, CAM_H as usize);
    p.dir(PICTURE_W * 0.5, 0.0).z.clamp(-1.0, 1.0).asin() / DEG
}

/// The field of view (degrees) that fits a disc of the angular radius `radius` (degrees): the disc fills three quarters of
/// the height of the picture; no narrower than the cameras go, no wider than 60 degrees.
pub fn fit_fov(radius: f64) -> f64 {
    let half_v = (radius.max(0.0) / FIT_SHARE).min(80.0) * DEG;
    (2.0 * (half_v.tan() * PICTURE_W / CAM_H as f64).atan() / DEG).clamp(CameraView::FOV_MIN, 60.0)
}

/// The field of view (degrees) in which a pixel of the picture is as large as a texel of `texel` degrees of the data of
/// what it shows: a narrower view only magnifies them.
pub fn texel_fov(texel: f64) -> f64 {
    texel_fov_at(texel, W)
}

pub(crate) fn texel_fov_at(texel: f64, width: usize) -> f64 {
    (2.0 * (texel * DEG * width as f64 * 0.5).atan() / DEG).clamp(CameraView::FOV_MIN, CameraView::FOV_MAX)
}

/// The skyline's elevation (degrees) averaged over the middle of a view that looks to `az` with the field of view `fov`.
pub fn sky_mean(h: &HorizonMask, az: f64, fov: f64) -> f64 {
    let span = fov.min(120.0) * 0.3;
    (-2..=2).map(|k| h.at(az + k as f64 * span / 2.0)).sum::<f64>() / 5.0
}

fn direction(az: f64, el: f64) -> V3 {
    let (a, b) = (az * DEG).sin_cos();
    let (s, c) = (el * DEG).sin_cos();
    V3::new(a * c, b * c, s)
}

fn bearing_of(f: V3, fallback: f64) -> (f64, f64) {
    let h = f.x.hypot(f.y);
    (if h > 1e-12 { f.x.atan2(f.y) / DEG } else { fallback }, f.z.atan2(h) / DEG)
}

/// The angle (degrees) between two directions given as an azimuth and an elevation.
pub fn angle_between(az1: f64, el1: f64, az2: f64, el2: f64) -> f64 {
    let (a1, e1, a2, e2) = (az1 * DEG, el1 * DEG, az2 * DEG, el2 * DEG);
    (e1.sin() * e2.sin() + e1.cos() * e2.cos() * (a1 - a2).cos()).clamp(-1.0, 1.0).acos() / DEG
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Hills with a ridge to the south-east, a plain to the west.
    fn hills() -> Surroundings {
        let mut el_deg = [0.0f32; 36];
        for (i, e) in el_deg.iter_mut().enumerate() {
            let az = i as f64 * 10.0;
            *e = (1.0 + 2.5 * (1.0 + ((az - 90.0) * DEG).sin()) + 7.0 * (-((az - 130.0) / 25.0).powi(2)).exp()) as f32;
        }
        let item = |name: &str, az: f64, el: f64, fov: f64, weight: f64, sky: bool| Interest { name: name.to_string(), az, el, fov, weight, sky, ..Interest::default() };
        Surroundings::rover(
            HorizonMask::from_samples(0.0, 0.0, 0.0, &el_deg),
            true,
            vec![
                item("Phobos", 250.0, 35.0, 8.0, 1.6, true),
                item("Earth", 80.0, 22.0, 8.0, 2.5, true),
                item("Lander", 300.0, 0.5, 20.0, 3.0, false),
                item("THE RIDGE", 130.0, 10.0, 30.0, 1.2, false),
            ],
        )
    }

    struct Sample {
        t: f64,
        cam: CameraView,
        scene: Scene,
    }

    /// Runs an auto camera for `seconds` in steps of `dt` from a camera looking north with the usual view.
    fn run(seed: u64, seconds: f64, dt: f64, sur: &Surroundings) -> Vec<Sample> {
        let mut a = AutoCam::new(seed);
        a.set_on(true);
        let mut cam = CameraView::new(0.0);
        let mut out = Vec::new();
        let mut t = 0.0;
        while t < seconds {
            a.tick(dt, &mut cam, sur);
            t += dt;
            out.push(Sample { t, cam, scene: a.scene() });
        }
        out
    }

    fn share(s: &[Sample], f: impl Fn(&Sample) -> bool) -> f64 {
        s.iter().filter(|x| f(x)).count() as f64 / s.len() as f64
    }

    #[test]
    fn a_long_run_stays_inside_its_limits_and_moves_smoothly() {
        let dt = STEP_S;
        for seed in 1..=3u64 {
            let s = run(seed, 7200.0, dt, &hills());
            for x in &s {
                let c = &x.cam;
                assert!(c.az.is_finite() && (0.0..360.0).contains(&c.az), "azimuth {}", c.az);
                assert!(c.el.is_finite() && (-45.0..=90.0).contains(&c.el), "elevation {}", c.el);
                assert!(c.fov.is_finite() && (CameraView::FOV_MIN..=CameraView::FOV_MAX).contains(&c.fov), "field of view {}", c.fov);
            }
            let mut last = None;
            for w in s.windows(2) {
                let (a, b) = (&w[0].cam, &w[1].cam);
                let v = (wrap180(b.az - a.az) / dt, (b.el - a.el) / dt, (b.fov.ln() - a.fov.ln()) / dt);
                assert!(v.0.abs() <= TURN_CAP_DEG_S + 1e-6, "turns {:.2} degrees a second at {:.0} s", v.0, w[1].t);
                assert!(v.0.abs() * PICTURE_W / b.fov <= TURN_CAP_PX_S * 1.3, "turns {:.0} pixels a second at {:.0} s", v.0.abs() * PICTURE_W / b.fov, w[1].t);
                assert!(v.1.abs() <= TILT_CAP_DEG_S + 1e-6, "tilts {:.2} degrees a second at {:.0} s", v.1, w[1].t);
                assert!(v.2.abs() <= 0.23, "zooms {:.3} a second at {:.0} s", v.2, w[1].t);
                // it never jerks: the speed changes by a small step each time
                if let Some(l) = last {
                    let l: (f64, f64, f64) = l;
                    assert!((v.0 - l.0).abs() <= TURN_ACC_DEG_S2 * dt + 1e-6, "turn speed jumps {:.3} at {:.0} s", v.0 - l.0, w[1].t);
                    assert!((v.1 - l.1).abs() <= TILT_ACC_DEG_S2 * dt + 1e-6, "tilt speed jumps {:.3} at {:.0} s", v.1 - l.1, w[1].t);
                    assert!((v.2 - l.2).abs() <= ZOOM_ACC * dt + 1e-6, "zoom speed jumps {:.4} at {:.0} s", v.2 - l.2, w[1].t);
                }
                last = Some(v);
            }
        }
    }

    #[test]
    fn it_turns_both_ways_and_looks_all_round() {
        for seed in 1..=3u64 {
            let s = run(seed, 3600.0, 0.1, &hills());
            let mut sectors = [false; 12];
            for x in &s {
                sectors[(x.cam.az / 30.0) as usize % 12] = true;
            }
            assert!(sectors.iter().all(|v| *v), "seed {}: a direction never looked at: {:?}", seed, sectors);
            let speed: Vec<f64> = s.windows(2).map(|w| wrap180(w[1].cam.az - w[0].cam.az) / 0.1).collect();
            let (east, west) = (speed.iter().filter(|v| **v > 0.05).count() as f64, speed.iter().filter(|v| **v < -0.05).count() as f64);
            assert!(east > 0.25 * (east + west) && west > 0.25 * (east + west), "seed {}: {} steps to the east, {} to the west", seed, east, west);
            // it also stands still now and then: not the whole time on the move
            let still = speed.iter().filter(|v| v.abs() < 0.05).count() as f64 / speed.len() as f64;
            assert!(still > 0.01 && still < 0.5, "seed {}: still {:.2} of the time", seed, still);
        }
    }

    #[test]
    fn it_keeps_the_skyline_in_the_picture_most_of_the_time_and_looks_up_and_down_now_and_then() {
        let sur = hills();
        let (mut up, mut down) = (f64::MIN, f64::MAX);
        for seed in 1..=3u64 {
            let s = run(seed, 7200.0, 0.1, &sur);
            let along = share(&s, |x| matches!(x.scene, Scene::Horizon | Scene::Sweep));
            assert!((0.5..0.9).contains(&along), "seed {}: {:.2} of the time along the skyline", seed, along);
            let other = share(&s, |x| matches!(x.scene, Scene::Sky | Scene::Ground | Scene::Look));
            assert!(other > 0.1, "seed {}: only {:.2} of the time away from it", seed, other);
            // along the skyline, the skyline sits in the lower part of the picture (not too high, never out of it)
            let (mut settled, mut run_of_horizon) = (0, 0);
            for x in s.iter() {
                up = up.max(x.cam.el);
                down = down.min(x.cam.el);
                run_of_horizon = if x.scene == Scene::Horizon { run_of_horizon + 1 } else { 0 };
                // a scene needs its time to get there: a turn back from the zenith to the skyline takes a good twenty seconds
                if run_of_horizon > 250 {
                    settled += 1;
                    let below_middle = (sky_mean(&sur.horizon, x.cam.az, x.cam.fov) - x.cam.el) / (2.0 * half_vfov(x.cam.fov));
                    assert!(below_middle > -0.45 && below_middle < 0.15, "seed {}: the skyline is not in the lower part of the picture at {:.0} s: {:.2} of its height off the middle", seed, x.t, below_middle);
                }
            }
            assert!(settled > 300, "seed {}: only {} settled samples", seed, settled);
        }
        assert!(up > 30.0, "highest it ever looks: {:.0}", up);
        assert!(down < -10.0, "lowest it ever looks: {:.0}", down);
    }

    #[test]
    fn the_zoom_is_mostly_the_usual_with_wide_and_close_views_now_and_then() {
        for seed in 1..=3u64 {
            let s = run(seed, 7200.0, 0.1, &hills());
            let usual = share(&s, |x| (50.0..=95.0).contains(&x.cam.fov));
            let wide = share(&s, |x| x.cam.fov >= 120.0);
            let close = share(&s, |x| x.cam.fov <= 30.0);
            assert!(usual > 0.5, "seed {}: the usual view {:.2} of the time", seed, usual);
            assert!(wide > 0.04, "seed {}: a wide view {:.2} of the time", seed, wide);
            assert!(close > 0.03, "seed {}: a close view {:.2} of the time", seed, close);
            let (lo, hi) = s.iter().fold((f64::MAX, 0.0f64), |(lo, hi), x| (lo.min(x.cam.fov), hi.max(x.cam.fov)));
            assert!(hi > 170.0, "seed {}: the widest view is {:.0}", seed, hi);
            assert!(lo > LOOK_FOV_MIN * 0.97 && lo < 20.0, "seed {}: the closest view is {:.1}", seed, lo);
        }
    }

    #[test]
    fn the_pictures_change_slowly_in_a_random_order_and_all_eleven_come() {
        for seed in 1..=3u64 {
            let s = run(seed, 3.0 * 3600.0, 0.1, &hills());
            let mut seen = [false; 11];
            let mut since = 0.0;
            let mut changes = 0;
            for w in s.windows(2) {
                seen[CamMode::ALL.iter().position(|m| *m == w[1].cam.mode).unwrap()] = true;
                if w[1].cam.mode != w[0].cam.mode {
                    changes += 1;
                    if changes > 1 {
                        let stay = w[1].t - since;
                        assert!((19.8..=70.2).contains(&stay), "seed {}: a picture stayed {:.1} s", seed, stay);
                    }
                    since = w[1].t;
                }
            }
            assert!(seen.iter().all(|v| *v), "seed {}: pictures that never came: {:?}", seed, seen);
            assert!(changes > 100 && changes < 600, "seed {}: {} changes in 3 hours", seed, changes);
        }
    }

    #[test]
    fn the_low_light_camera_is_for_the_night() {
        let (mut day, mut night) = (hills(), hills());
        night.sun_up = false;
        day.sun_up = true;
        let low = |sur: &Surroundings| {
            let all: Vec<Sample> = (1..=3u64).flat_map(|seed| run(seed, 3.0 * 3600.0, 0.1, sur)).collect();
            share(&all, |x| x.cam.mode == CamMode::LowLight)
        };
        let (d, n) = (low(&day), low(&night));
        assert!(n > 2.0 * d, "low light {:.3} of the day, {:.3} of the night", d, n);
        assert!(d > 0.01, "low light never comes by day: {:.3}", d);
    }

    #[test]
    fn a_hand_on_the_camera_holds_it_for_twenty_seconds_and_it_goes_on_from_there() {
        let sur = hills();
        let mut a = AutoCam::new(5);
        a.set_on(true);
        let mut cam = CameraView::new(0.0);
        for _ in 0..300 {
            a.tick(0.1, &mut cam, &sur);
        }
        assert_eq!(a.held_s(), 0.0);
        // a hand: a turn, a zoom and a picture of its own choice
        cam.az = wrap360(cam.az + 17.0);
        cam.fov = 33.0;
        cam.mode = CamMode::Radar;
        let hand = cam;
        assert!(!a.tick(0.1, &mut cam, &sur), "the step that sees the hand does not move the camera");
        assert!(a.held_s() > 19.8 && a.status().starts_with("HELD 2"), "held {:.1}: {}", a.held_s(), a.status());
        for i in 0..190 {
            assert!(!a.tick(0.1, &mut cam, &sur), "moved {:.1} s into the hold", i as f64 * 0.1);
            assert_eq!((cam.az, cam.el, cam.fov, cam.mode), (hand.az, hand.el, hand.fov, hand.mode));
        }
        // a second hand during the hold starts the twenty seconds again
        cam.el += 3.0;
        a.tick(0.1, &mut cam, &sur);
        assert!(a.held_s() > 19.8);
        let hand = cam;
        let mut moved_at = None;
        for i in 0..260 {
            if a.tick(0.1, &mut cam, &sur) {
                moved_at = Some(i as f64 * 0.1);
                break;
            }
        }
        let t = moved_at.expect("the auto camera never went on");
        assert!((19.5..=20.6).contains(&t), "it went on after {:.1} s", t);
        // from where the hand left the camera, smoothly, and the hand's picture stays a good while
        assert!(angle_between(cam.az, cam.el, hand.az, hand.el) < 1.0 && (cam.fov / hand.fov).ln().abs() < 0.05, "{:?} after {:?}", cam, hand);
        for _ in 0..240 {
            a.tick(0.1, &mut cam, &sur);
        }
        assert_eq!(cam.mode, CamMode::Radar, "the picture the hand chose is kept for at least 24 s more");
    }

    #[test]
    fn it_is_the_same_for_the_same_seed_in_any_frame_rate_and_safe_in_odd_frames() {
        let sur = hills();
        let a = run(7, 900.0, 0.1, &sur);
        let b = run(7, 900.0, 0.1, &sur);
        let c = run(8, 900.0, 0.1, &sur);
        let key = |s: &[Sample]| s.iter().map(|x| (x.cam.az.to_bits(), x.cam.el.to_bits(), x.cam.fov.to_bits(), x.cam.mode as u8)).collect::<Vec<_>>();
        assert_eq!(key(&a), key(&b));
        assert_ne!(key(&a), key(&c));
        // one frame of a tenth of a second is two steps of a twentieth
        let (mut one, mut two) = (AutoCam::new(9), AutoCam::new(9));
        one.set_on(true);
        two.set_on(true);
        let (mut c1, mut c2) = (CameraView::new(10.0), CameraView::new(10.0));
        for _ in 0..4000 {
            one.tick(0.1, &mut c1, &sur);
            two.tick(0.05, &mut c2, &sur);
            two.tick(0.05, &mut c2, &sur);
        }
        assert_eq!((c1.az.to_bits(), c1.el.to_bits(), c1.fov.to_bits()), (c2.az.to_bits(), c2.el.to_bits(), c2.fov.to_bits()));
        // odd frames: nothing to do, or a long pause that is taken as one second
        let mut a = AutoCam::new(3);
        a.set_on(true);
        let mut cam = CameraView::new(100.0);
        a.tick(1.0, &mut cam, &sur);
        for dt in [0.0, -1.0, f64::NAN, f64::NEG_INFINITY] {
            let before = cam;
            assert!(!a.tick(dt, &mut cam, &sur), "dt {}", dt);
            assert_eq!((cam.az, cam.el, cam.fov), (before.az, before.el, before.fov));
        }
        for dt in [1e9, f64::INFINITY, 3.0, 1e-9] {
            let before = cam;
            a.tick(dt, &mut cam, &sur);
            assert!(angle_between(before.az, before.el, cam.az, cam.el) <= 13.0 && cam.fov.is_finite(), "dt {}: {:?} after {:?}", dt, cam, before);
        }
        // a camera that holds nonsense is left alone
        for bad in [f64::NAN, f64::INFINITY] {
            let mut odd = CameraView::new(0.0);
            odd.fov = bad;
            assert!(!a.tick(0.1, &mut odd, &sur));
        }
    }

    /// An auto camera that is in the middle of a look at `at`, started from `cam`.
    fn looking(seed: u64, at: &Interest) -> AutoCam {
        let mut a = AutoCam::new(seed);
        a.set_on(true);
        a.mode_left = 1e9;
        a.scene = Scene::Look;
        a.scene_left = 70.0;
        a.look = Some(at.clone());
        a.look_zoom = 1.0;
        a
    }

    #[test]
    fn a_look_zooms_out_to_turn_far_and_in_to_see_the_thing_and_stays_a_while() {
        let target = Interest { name: "Phobos".to_string(), az: 200.0, el: 30.0, fov: 10.0, weight: 1.0, sky: true, ..Interest::default() };
        let mut sur = Surroundings::flat();
        sur.interests.push(target.clone());
        let mut a = looking(1, &target);
        let mut cam = CameraView::new(20.0);
        cam.fov = 8.0;
        a.last = Some(Shot::of(&cam));
        let (mut widest, mut arrived_at, mut t, mut over) = (0.0f64, None, 0.0, false);
        while t < 150.0 && !over {
            let age = a.age;
            a.tick(0.1, &mut cam, &sur);
            t += 0.1;
            // a new scene starts the count of its age again
            over = a.age < age;
            if arrived_at.is_none() {
                widest = widest.max(cam.fov);
                if angle_between(cam.az, cam.el, target.az, target.el) < 1.0 && (cam.fov / 10.0).ln().abs() < 0.2 {
                    arrived_at = Some(t);
                }
            }
            if let (Some(at), false) = (arrived_at, over) {
                // it stays with the thing, a little off the middle now and then, not drifting away
                assert!(angle_between(cam.az, cam.el, target.az, target.el) < 1.0 + 0.1 * cam.fov, "{:.1} s after arriving: {:?}", t - at, cam);
            }
        }
        let arrived = arrived_at.expect("it never got there");
        assert!(widest > 45.0, "it turned 180 degrees through a view only {:.0} wide", widest);
        assert!(arrived < 80.0, "it took {:.0} s", arrived);
        assert!(over, "it stayed for ever");
        assert!((20.0..=36.0).contains(&(t - arrived)), "it stayed {:.1} s", t - arrived);
        // the next scene starts from a wide view, not from the close one of the look
        assert!(cam.fov > 40.0, "the look ended in a view {:.0} wide", cam.fov);
    }

    #[test]
    fn a_look_ends_when_the_thing_is_gone_and_does_not_come_back_at_once() {
        let target = Interest { name: "Lander".to_string(), az: 10.0, el: 1.0, fov: 20.0, weight: 1.0, sky: false, ..Interest::default() };
        let mut sur = Surroundings::flat();
        sur.interests.push(target.clone());
        let mut a = looking(2, &target);
        let mut cam = CameraView::new(0.0);
        a.last = Some(Shot::of(&cam));
        for _ in 0..200 {
            a.tick(0.1, &mut cam, &sur);
        }
        assert_eq!(a.scene(), Scene::Look);
        assert!(a.status().contains("LOOKING AT LANDER"), "{}", a.status());
        sur.interests.clear();
        a.tick(0.1, &mut cam, &sur);
        assert_ne!(a.scene(), Scene::Look, "the thing is gone");
        // the same thing, back in the list, is not the next thing to look at (the weight is a tenth)
        sur.interests.push(target);
        let mut looks = 0;
        let mut was = Scene::Horizon;
        for _ in 0..3000 {
            a.tick(0.1, &mut cam, &sur);
            if a.scene() == Scene::Look && was != Scene::Look {
                looks += 1;
            }
            was = a.scene();
        }
        assert!(looks > 0, "it never looks at the one thing there is");
    }

    #[test]
    fn a_picture_without_a_sky_has_nothing_to_look_up_at() {
        let mut sur = hills();
        sur.interests.retain(|i| i.sky);
        for seed in 1..=3u64 {
            let mut a = AutoCam::new(seed);
            a.set_on(true);
            a.mode_left = 1e12;
            let mut cam = CameraView::new(0.0);
            cam.mode = CamMode::Radar;
            let (mut looks, mut sky) = (0, 0.0);
            for _ in 0..36000 {
                a.tick(0.1, &mut cam, &sur);
                looks += (a.scene() == Scene::Look) as i32;
                sky += (a.scene() == Scene::Sky) as i32 as f64;
            }
            assert_eq!(looks, 0, "seed {}: a look at the sky with a picture that has none", seed);
            assert!(sky / 36000.0 < 0.06, "seed {}: {:.3} of the time with its head in a sky that is not there", seed, sky / 36000.0);
        }
    }

    #[test]
    fn it_can_be_switched_off_and_on_and_says_what_it_does() {
        let sur = hills();
        let mut a = AutoCam::new(11);
        let mut cam = CameraView::new(90.0);
        assert!(!a.tick(1.0, &mut cam, &sur), "off: the camera is not touched");
        assert_eq!((cam.az, cam.fov), (90.0, 70.0));
        a.set_on(true);
        let mut moved = false;
        for _ in 0..600 {
            moved |= a.tick(0.1, &mut cam, &sur);
        }
        assert!(moved && cam.az != 90.0);
        let kinds: Vec<(Scene, &str)> = vec![(Scene::Horizon, "HORIZON"), (Scene::Sweep, "WIDE SWEEP"), (Scene::Sky, "SKY"), (Scene::Ground, "GROUND")];
        for (scene, text) in kinds {
            a.scene = scene;
            assert_eq!(a.status(), text);
        }
        a.set_on(false);
        let was = cam;
        assert!(!a.tick(1.0, &mut cam, &sur));
        assert_eq!((cam.az, cam.el, cam.fov), (was.az, was.el, was.fov));
        // on again: a fresh start from the camera as it is, whatever a hand did meanwhile
        cam.az = 12.0;
        a.set_on(true);
        assert_eq!(a.held_s(), 0.0);
        a.tick(0.1, &mut cam, &sur);
        assert_eq!(a.held_s(), 0.0, "a camera moved while the auto camera was off is not a hand on it");
    }

    #[test]
    fn a_very_close_view_zooms_out_by_itself_and_a_view_of_the_ground_comes_back_to_the_horizon() {
        let sur = Surroundings::flat();
        let mut a = AutoCam::new(21);
        a.set_on(true);
        let mut cam = CameraView::new(0.0);
        cam.fov = 0.05;
        let mut t = 0.0;
        let mut last = cam.fov;
        while t < 120.0 {
            a.tick(0.1, &mut cam, &sur);
            t += 0.1;
            if t > 5.0 && t < 40.0 {
                assert!(cam.fov >= last * 0.999, "the zoom turned back at {:.1} s: {:.3} after {:.3}", t, cam.fov, last);
            }
            last = cam.fov;
        }
        assert!(cam.fov > 20.0, "after two minutes the view is still {:.2} wide", cam.fov);
        let mut cam = CameraView::new(0.0);
        cam.el = -45.0;
        let mut a = AutoCam::new(22);
        a.set_on(true);
        for _ in 0..1200 {
            a.tick(0.1, &mut cam, &sur);
        }
        assert!(cam.el > -35.0, "still looking {:.0} degrees down after two minutes", cam.el);
    }

    #[test]
    fn the_axes_arrive_without_overshooting_and_within_their_limits() {
        for (from, goal) in [(0.0, 50.0), (10.0, -30.0), (0.0, 0.3), (5.0, 5.0)] {
            let mut ax = Axis::default();
            let (mut x, mut v_max, mut over, mut last_v) = (from, 0.0f64, 0.0f64, 0.0);
            for i in 0..6000 {
                x = ax.follow(x, goal, 10.0, 4.0, 0.05);
                v_max = v_max.max(ax.v.abs());
                over = over.max((x - goal) * (goal - from).signum());
                assert!((ax.v - last_v).abs() <= 4.0 * 0.05 + 1e-9, "step {}", i);
                last_v = ax.v;
            }
            assert!(v_max <= 10.0 + 1e-9, "speed {}", v_max);
            assert!(over < 0.02, "{} -> {} overshoots by {}", from, goal, over);
            assert!((x - goal).abs() < 1e-3, "{} -> {} stops at {}", from, goal, x);
        }
        let mut ax = Axis::default();
        let mut x = 0.0;
        for _ in 0..400 {
            x = ax.drift(x, 3.0, 1.0, 0.05);
        }
        assert!((ax.v - 3.0).abs() < 1e-9 && x > 40.0, "{} {}", ax.v, x);
    }

    #[test]
    fn the_view_geometry_helpers_are_right() {
        assert!((half_vfov(70.0) - 20.2).abs() < 0.3, "{}", half_vfov(70.0));
        assert!(half_vfov(10.0) < half_vfov(70.0) && half_vfov(70.0) < half_vfov(110.0) && half_vfov(110.0) < half_vfov(180.0));
        assert!(half_vfov(180.0) > 55.0 && half_vfov(180.0) < 90.0, "{}", half_vfov(180.0));
        assert!((angle_between(0.0, 0.0, 90.0, 0.0) - 90.0).abs() < 1e-9);
        assert!((angle_between(350.0, 0.0, 10.0, 0.0) - 20.0).abs() < 1e-9, "across north");
        assert!((angle_between(123.0, 90.0, 321.0, 90.0)).abs() < 1e-6, "the zenith is one point");
        assert!((angle_between(45.0, 10.0, 45.0, 55.0) - 45.0).abs() < 1e-9);
        let sur = hills();
        // over the ridge (to the south-east) the skyline is higher than over the plain to the west
        assert!(sky_mean(&sur.horizon, 130.0, 70.0) > sky_mean(&sur.horizon, 300.0, 70.0) + 3.0);
        assert!(sky_mean(&Surroundings::flat().horizon, 77.0, 180.0).abs() < 1e-9);
    }

    /// A thing to look at, with nothing but its place and its frame.
    fn thing(name: &str, az: f64, el: f64, fov: f64) -> Interest {
        Interest { name: name.to_string(), az, el, fov, ..Interest::default() }
    }

    /// Runs an auto camera for `seconds` in steps of `dt` and gives the things it turned to, in order; `each` is called
    /// with the time before every step (it may change the surroundings) and with the camera after it.
    fn programme(a: &mut AutoCam, cam: &mut CameraView, sur: &mut Surroundings, seconds: f64, dt: f64, mut each: impl FnMut(f64, &mut Surroundings, Option<(&AutoCam, &CameraView)>)) -> Vec<String> {
        // a new scene starts the count of its age again (the first scene of a camera that was just switched on is one)
        let (mut out, mut t, mut age) = (Vec::new(), 0.0, if a.last.is_none() { f64::INFINITY } else { a.age });
        while t < seconds {
            each(t, sur, None);
            a.tick(dt, cam, sur);
            t += dt;
            if a.age < age {
                if let Some(l) = a.looking_at() {
                    out.push(l.name.clone());
                }
            }
            age = a.age;
            each(t, sur, Some((a, cam)));
        }
        out
    }

    #[test]
    fn a_disc_is_framed_to_fill_three_quarters_of_the_picture_height_and_a_finer_map_takes_the_look_deeper() {
        // the Sun from Mars (21 minutes of arc across), Jupiter (40 seconds of arc), a moon half a degree in radius
        for r in [0.175, 20.0 / 3600.0, 0.5] {
            let fov = fit_fov(r);
            assert!((half_vfov(fov) * 0.75 / r - 1.0).abs() < 1e-6, "a disc of {} degrees in a view of {}: half the height is {}", r, fov, half_vfov(fov));
        }
        assert_eq!(fit_fov(0.05 / 3600.0), CameraView::FOV_MIN, "a disc smaller than the narrowest view fills what it can");
        assert_eq!(fit_fov(50.0), 60.0);
        // a picture of the Sun 4096 texels across its disc: a texel is a pixel in a view of 0.07 degrees, 13 times closer
        let texel = 2.0 * 0.175 / 4096.0;
        let (fit, deep) = (fit_fov(0.175), texel_fov(texel));
        assert!((deep - 0.0684).abs() < 1e-3 && deep < fit / 10.0, "{} in {}", deep, fit);
        assert_eq!(texel_fov(1e-12), CameraView::FOV_MIN);
        // the look: down to the frame, and on to the finest only where the data have well more than the frame shows
        let sun = Interest { radius: 0.175, deep, ..thing("Sun", 120.0, 40.0, fit) };
        let plain = Interest { deep: 0.0, ..sun.clone() };
        let coarse = Interest { deep: 0.8 * fit, ..sun.clone() };
        for (item, deeper) in [(&sun, true), (&plain, false), (&coarse, false)] {
            let mut sur = Surroundings::flat();
            sur.interests.push(item.clone());
            let mut a = looking(3, item);
            let mut cam = CameraView::new(60.0);
            a.last = Some(Shot::of(&cam));
            let (mut closest, mut at_frame, mut at_finest, mut off_middle, mut t) = (f64::MAX, 0.0, 0.0, 0.0f64, 0.0);
            loop {
                let age = a.age;
                a.tick(0.05, &mut cam, &sur);
                t += 0.05;
                if a.age < age || t > 400.0 {
                    break;
                }
                closest = closest.min(cam.fov);
                let off = angle_between(cam.az, cam.el, item.az, item.el);
                if (cam.fov / fit).ln().abs() < 0.13 && a.stage() == Stage::Fit {
                    at_frame += 0.05;
                    assert!(off < 0.15 * cam.fov, "in its frame the disc is in the middle: {} off in a view of {}", off, cam.fov);
                }
                if a.stage() == Stage::Deep && cam.fov < 1.65 * deep {
                    at_finest += 0.05;
                    off_middle = off_middle.max(off);
                    assert!(off < 0.6 * 0.175 + 0.2 * cam.fov, "the look at the finest stays on the disc: {} off its middle", off);
                }
            }
            assert!(t < 400.0, "the look at {:?} never ended", item);
            assert!(cam.fov > 25.0, "it ended in a view {} wide", cam.fov);
            if deeper {
                assert!(at_frame >= 4.9, "its frame was on for {:.1} s", at_frame);
                assert!(closest >= 0.97 * deep && closest < 1.45 * deep, "the closest view was {} for a finest of {}", closest, deep);
                assert!(at_finest >= 11.9, "it stayed {:.1} s at its finest", at_finest);
                assert!(off_middle > 0.0);
            } else {
                assert!(at_frame >= 9.9 && closest > 0.9 * fit, "the frame was on for {:.1} s and the closest view was {} of a frame of {}", at_frame, closest, fit);
            }
        }
    }

    #[test]
    fn the_last_orbital_sensor_can_zoom_before_the_site_passes_out_of_view() {
        let target = Interest {
            deep: 0.84, left_s: 39.0, modes: vec![CamMode::Elevation3d, CamMode::Thermal, CamMode::Visible],
            ..thing("Danielson crater", 330.0, -39.0, 27.5)
        };
        let mut sur = Surroundings::flat();
        sur.interests.push(target.clone());
        for seed in 0..8 {
            let mut a = looking(seed, &target);
            a.enter_stage(Stage::Kinds);
            a.kinds = target.modes[..2].to_vec();
            a.mode_age = 0.0;
            let mut cam = CameraView::new(target.az);
            (cam.el, cam.fov, cam.mode) = (target.el, target.fov, CamMode::Visible);
            let mut fine = 0;
            for step in 0..780 {
                sur.interests[0].left_s = target.left_s - step as f64 * 0.05;
                a.tick(0.05, &mut cam, &sur);
                assert_eq!(cam.mode, CamMode::Visible);
                if a.stage == Stage::Deep && (cam.fov / (target.deep * a.deep_zoom) - 1.0).abs() < 0.01 { fine += 1; }
            }
            assert!(fine >= 100, "only {} seconds within 1% of the requested scale", fine as f64 * 0.05);
        }
    }

    #[test]
    fn deep_stops_can_hold_one_map_texel_per_camera_pixel_at_every_size() {
        let texel = 0.35 / 4096.0;
        for w in [320, 400, 640, 800, 1024, 1440, 2048] {
            let h = w * 420 / 800;
            let deep = texel_fov_at(texel, w);
            let target = Interest { deep, ..thing("Sun", 120.0, 40.0, fit_fov(0.175)) };
            let mut sur = Surroundings::flat();
            sur.interests.push(target.clone());
            let mut native = 0;
            for seed in 0..16 {
                let mut a = looking(seed, &target);
                a.enter_stage(Stage::Deep);
                let mut cam = CameraView::new(target.az);
                (cam.el, cam.fov) = (target.el, deep);
                a.last = Some(Shot::of(&cam));
                for _ in 0..160 { a.tick(0.05, &mut cam, &sur); }
                assert_eq!(a.stage(), Stage::Deep);
                let p = Projector::new(0.0, 0.0, cam.fov * DEG, w, h);
                let scale = p.footprint(w as f64 * 0.5, h as f64 * 0.5) / (DEG * texel);
                if a.inspecting().is_some() {
                    native += 1;
                    assert!((scale - 1.0).abs() < 1e-6, "{w}: {scale}");
                    let before = (cam.az, cam.el, cam.fov);
                    a.tick(0.05, &mut cam, &sur);
                    assert_eq!((cam.az, cam.el, cam.fov), before);
                } else {
                    assert!((1.0..=1.401).contains(&scale));
                }
            }
            assert!((1..16).contains(&native), "both native and wider looks at {w}");
        }
    }

    #[test]
    fn tracking_survives_a_reversed_bearing_at_the_zenith() {
        let body = thing("Body", 27.0, 89.95, CameraView::FOV_MIN);
        let mut sur = Surroundings::flat();
        sur.interests.push(body.clone());
        let mut a = looking(4, &body);
        let mut cam = CameraView::new(body.az);
        cam.el = body.el;
        cam.fov = body.fov;
        a.stage = Stage::Fit;
        a.seen = Some((body.az, body.el));
        for n in -10..=10 {
            let at = &mut sur.interests[0];
            at.el = 90.0 - 0.005 * (n as f64).abs();
            at.az = if n > 0 { 207.0 } else { 27.0 };
            let (az, el) = (at.az, at.el);
            a.tick(0.05, &mut cam, &sur);
            assert!(angle_between(cam.az, cam.el, az, el) < cam.fov * 0.15, "{n} {} {}", cam.az, cam.el);
        }
    }

    #[test]
    fn a_thing_that_crosses_the_sky_like_a_planet_or_like_an_orbiter_stays_in_a_picture_of_one_arc_second() {
        // the sky turns 0.004 degrees a second, and a low orbiter overhead goes half a degree a second: 15 and 1800 times
        // the width of the picture each second
        for (rate_az, rate_el, dt) in [(0.0035, 0.002, 0.05), (-0.0035, 0.002, 1.0 / 3.0), (0.45, 0.2, 0.05), (-0.4, 0.25, 0.031), (0.3, -0.1, 1.0)] {
            let mut body = Interest { radius: 0.3 / 3600.0, ..thing("Body", 200.0, 30.0, CameraView::FOV_MIN) };
            let mut sur = Surroundings::flat();
            sur.interests.push(body.clone());
            let mut a = looking(4, &body);
            let mut cam = CameraView::new(150.0);
            a.last = Some(Shot::of(&cam));
            let (mut t, mut held, mut worst) = (0.0, 0.0, 0.0f64);
            loop {
                t += dt;
                (body.az, body.el) = (wrap360(200.0 + rate_az * t), 30.0 + rate_el * t);
                sur.interests[0] = body.clone();
                let age = a.age;
                a.tick(dt, &mut cam, &sur);
                if a.age < age || t > 400.0 {
                    break;
                }
                // once it is in its frame it stays in the picture (a quarter of its width is half its height) to the end
                if a.arrived {
                    let off = angle_between(cam.az, cam.el, body.az, body.el) / cam.fov;
                    worst = worst.max(off);
                    assert!(off < 0.2, "{} and {} degrees a second in steps of {} s: {:.2} of the view off at {:.1} s ({:?}, view {})", rate_az, rate_el, dt, off, t, a.stage(), cam.fov);
                    if cam.fov < 1.15 * CameraView::FOV_MIN {
                        held += dt;
                    }
                }
            }
            assert!(t < 400.0 && a.rounds[0].shown.contains(&body.name), "{} degrees a second: the look never got there", rate_az);
            assert!(held >= 9.0, "{} degrees a second: {:.1} s at one arc second", rate_az, held);
            eprintln!("a thing at {} and {} degrees a second, steps of {:.3} s: {:.1} s at one arc second, at most {:.3} of the view off its middle", rate_az, rate_el, dt, held, worst);
        }
    }

    #[test]
    fn the_programme_shows_everything_once_before_anything_comes_again_and_what_is_gone_soonest_first() {
        let names = ["Alba", "Beta", "Crater", "Dune", "Earth", "Fog", "Gully", "Hill", "Io"];
        let things = |sky: bool| -> Vec<Interest> { names.iter().enumerate().map(|(k, n)| Interest { weight: 0.5 + k as f64, sky, ..thing(n, 40.0 * k as f64, 3.0 + 4.0 * k as f64, 20.0) }).collect() };
        for seed in 1..=3u64 {
            let mut sur = Surroundings::flat();
            sur.interests = things(false);
            let mut a = AutoCam::new(seed);
            a.set_on(true);
            let mut cam = CameraView::new(0.0);
            let shown = programme(&mut a, &mut cam, &mut sur, 4.0 * 3600.0, 0.1, |_, _, _| {});
            assert!(shown.len() >= 4 * names.len(), "seed {}: {} looks in four hours", seed, shown.len());
            for (k, round) in shown.chunks(names.len()).enumerate() {
                let mut seen: Vec<&str> = round.iter().map(|s| s.as_str()).collect();
                seen.sort();
                seen.dedup();
                assert_eq!(seen.len(), round.len(), "seed {}: round {} shows a thing twice: {:?}", seed, k, round);
            }
            assert!(shown.windows(2).all(|w| w[0] != w[1]), "seed {}: the same thing twice in a row: {:?}", seed, shown);
            // the rounds are not all in one order
            assert_ne!(shown[..names.len()], shown[names.len()..2 * names.len()], "seed {}", seed);
        }
        // three of them are on their way out: the one that is gone soonest comes first and at once, then the next; one
        // that is gone within the minute is not turned to any more
        let mut sur = Surroundings::flat();
        sur.interests = things(false);
        let left = [(6, 400.0), (2, 150.0), (4, 30.0)];
        let mut a = AutoCam::new(7);
        a.set_on(true);
        let mut cam = CameraView::new(0.0);
        let shown = programme(&mut a, &mut cam, &mut sur, 2400.0, 0.1, |t, sur, _| {
            for (k, s) in left {
                sur.interests[k].left_s = s - t;
            }
        });
        assert_eq!(&shown[..2], ["Crater", "Gully"], "{:?}", shown);
        assert!(!shown.contains(&"Earth".to_string()), "{:?}", shown);
        assert!(shown.len() >= 8 && shown[2..].iter().all(|n| n != "Crater" && n != "Gully"), "what is gone is not looked for: {:?}", shown);
        // a thing whose data are on their way waits while there is anything else to show: it comes last in its round
        let mut sur = Surroundings::flat();
        sur.interests = things(false);
        sur.interests[1].coming = true;
        let mut a = AutoCam::new(11);
        a.set_on(true);
        let shown = programme(&mut a, &mut cam, &mut sur, 3600.0, 0.1, |_, _, _| {});
        assert_eq!(shown.iter().position(|n| n == "Beta"), Some(names.len() - 1), "{:?}", shown);
        // and it has its turn as soon as they are here: the scene that is on ends, and the next one is a look at it
        let mut sur = Surroundings::flat();
        sur.interests = things(false);
        sur.interests[1].coming = true;
        let mut a = AutoCam::new(12);
        a.set_on(true);
        let mut turn = None;
        let shown = programme(&mut a, &mut cam, &mut sur, 900.0, 0.1, |t, sur, seen| {
            sur.interests[1].coming = t < 300.0;
            if turn.is_none() && seen.is_some_and(|s| s.0.looking_at().is_some_and(|l| l.name == "Beta")) {
                turn = Some(t);
            }
        });
        assert!(turn.is_some_and(|t| (300.0..460.0).contains(&t)), "its data came after 300 s and it was looked at after {:?} s: {:?}", turn, shown);
        // each vantage has its own programme: what the rover's camera has shown is new to an orbiter's
        let mut sur = Surroundings::flat();
        sur.interests = things(false);
        let mut a = AutoCam::new(9);
        a.set_on(true);
        // Switch vantage partway through the first round.
        let first = programme(&mut a, &mut cam, &mut sur, 600.0, 0.1, |_, _, _| {});
        sur.vantage = 2;
        let other = programme(&mut a, &mut cam, &mut sur, 900.0, 0.1, |_, _, _| {});
        assert!(first.len() >= 3 && first.len() < names.len() && other.len() >= 3, "{:?} {:?}", first, other);
        assert_eq!(a.rounds.len(), 3);
        assert!(other.iter().all(|n| a.rounds[2].shown.contains(n) || Some(n) == other.last()) && a.rounds[0].shown.len() >= first.len() - 1, "{:?}", a.rounds);
    }

    #[test]
    fn a_machine_can_fill_the_narrowest_view_and_a_sweep_can_open_all_the_way() {
        let machine = Interest { wide: 55.0, deep: CameraView::FOV_MIN, ..thing("Lander", 0.0, 0.0, 0.04) };
        let mut sur = Surroundings::flat();
        sur.interests = vec![machine.clone()];
        let mut a = looking(6, &machine);
        let mut cam = CameraView::new(0.0);
        a.last = Some(Shot::of(&cam));
        let mut closest = cam.fov;
        for _ in 0..8000 {
            a.tick(0.05, &mut cam, &sur);
            closest = closest.min(cam.fov);
            if closest == CameraView::FOV_MIN {
                break;
            }
        }
        assert_eq!(closest, CameraView::FOV_MIN);
        a.scene = Scene::Sweep;
        a.look = None;
        for _ in 0..100 {
            a.new_fov_goal(&sur);
            if a.fov_goal == CameraView::FOV_MAX {
                break;
            }
        }
        assert_eq!(a.fov_goal, 180.0);
    }

    #[test]
    fn a_look_goes_from_the_wide_view_through_the_frame_and_its_kinds_of_picture_down_to_the_finest_and_lets_go() {
        let venus = Interest { wide: 40.0, deep: 0.004, radius: 0.007, modes: vec![CamMode::Visible, CamMode::Uv, CamMode::Radar], note: ", 25\u{b0} up, sets in 2 h 10 min".to_string(), ..thing("Venus", 250.0, 25.0, 0.035) };
        let mut sur = Surroundings::flat();
        sur.interests = vec![venus.clone(), thing("Rock", 10.0, -5.0, 30.0)];
        let mut a = looking(6, &venus);
        a.next = Some("Rock".to_string());
        let mut cam = CameraView::new(0.0);
        a.last = Some(Shot::of(&cam));
        let dt = 0.05;
        let (mut stages, mut kinds): (Vec<Stage>, Vec<(CamMode, f64)>) = (vec![a.stage()], vec![(cam.mode, 0.0)]);
        let (mut t, mut wide, mut framed, mut finest, mut closest, mut said) = (0.0, 0.0, 0.0, 0.0, f64::MAX, String::new());
        loop {
            let age = a.age;
            a.tick(dt, &mut cam, &sur);
            t += dt;
            if a.age < age || t > 600.0 {
                break;
            }
            if stages.last() != Some(&a.stage()) {
                stages.push(a.stage());
            }
            match kinds.last_mut() {
                Some((m, s)) if *m == cam.mode => *s += dt,
                _ => kinds.push((cam.mode, dt)),
            }
            closest = closest.min(cam.fov);
            // the view closes in only as the camera nears the thing: it is in the picture all the way down
            let off = angle_between(cam.az, cam.el, venus.az, venus.el);
            match a.stage() {
                Stage::Fit | Stage::Kinds => assert!(off < 0.2 * cam.fov, "{:?}: Venus is {} off the middle of a view of {}", a.stage(), off, cam.fov),
                Stage::Deep => assert!(off < 0.6 * venus.radius + 0.2 * cam.fov, "at the finest Venus is {} off the middle of a view of {}", off, cam.fov),
                _ => {}
            }
            let near = |view: f64| (cam.fov / view).ln().abs() < 0.13;
            match a.stage() {
                Stage::Wide if near(40.0) => wide += dt,
                Stage::Fit if near(0.035) => framed += dt,
                Stage::Deep if cam.fov < 0.0066 => {
                    finest += dt;
                    said = a.status();
                }
                _ => {}
            }
            assert!(a.status().starts_with("LOOKING AT VENUS, 25\u{b0} UP, SETS IN 2 H 10 MIN"), "{}", a.status());
        }
        assert!(t < 600.0, "the look never ended: {:?}", stages);
        assert_eq!(stages, [Stage::Turn, Stage::Wide, Stage::Fit, Stage::Kinds, Stage::Deep, Stage::Release]);
        assert!(wide >= 2.9 && framed >= 4.9 && finest >= 11.9, "the wide view {:.1} s, the frame {:.1} s, the finest {:.1} s", wide, framed, finest);
        assert!((0.97 * 0.004..0.0057).contains(&closest), "the closest view was {}", closest);
        // its kinds of picture in their order and no other, each for twenty seconds at the least
        assert_eq!(kinds.iter().map(|k| k.0).collect::<Vec<_>>(), venus.modes, "{:?}", kinds);
        assert!(kinds.iter().all(|k| k.1 >= KIND_S - 0.1), "{:?}", kinds);
        assert_eq!(said, "LOOKING AT VENUS, 25\u{b0} UP, SETS IN 2 H 10 MIN: DEEPEST ZOOM - NEXT: ROCK");
        assert!(cam.fov > 25.0 && a.rounds[0].shown == ["Venus"], "{} {:?}", cam.fov, a.rounds);
        eprintln!("a look through all its stages took {:.0} s: {:?}", t, kinds);

        // finer data of a place are on their way: the look at its finest waits a little, the place counts as shown, and it
        // has its turn again before the others once the data are here
        let place = Interest { deep: 0.5, coming: true, ..thing("Gale crater", 90.0, -40.0, 12.0) };
        let mut sur = Surroundings::flat();
        sur.floor = -90.0;
        sur.interests = vec![place.clone(), thing("Hill", 200.0, 2.0, 25.0), thing("Dune", 300.0, 1.0, 25.0), thing("Ridge", 20.0, 3.0, 25.0)];
        let mut a = AutoCam::new(5);
        a.set_on(true);
        let mut cam = CameraView::orbiter();
        let mut waited = 0.0;
        let mut arrived_at = None;
        let shown = programme(&mut a, &mut cam, &mut sur, 3000.0, 0.1, |t, sur, seen| {
            if let Some((a, cam)) = seen {
                if a.looking_at().is_some_and(|l| l.name == "Gale crater" && l.coming) && a.stage() == Stage::Deep && cam.fov < 0.85 {
                    waited += 0.1;
                    assert!(a.status().ends_with("WAITS FOR ITS FINEST DATA") || a.status().contains("WAITS FOR ITS FINEST DATA - NEXT"), "{}", a.status());
                }
                // the data arrive some time after that look is over
                if waited > 0.0 && a.looking_at().is_none_or(|l| l.name != "Gale crater") && arrived_at.is_none() {
                    arrived_at = Some(t + 60.0);
                }
            }
            if arrived_at.is_some_and(|at| t >= at) {
                sur.interests[0].coming = false;
            }
        });
        assert!((19.0..=36.0).contains(&waited), "it waited {:.1} s at the finest for the data", waited);
        let first = shown.iter().position(|n| n == "Gale crater").expect("the place had its turn");
        assert_eq!(first, 3, "after the three things that waited for nothing: {:?}", shown);
        let again = shown.iter().skip(first + 1).position(|n| n == "Gale crater").map(|k| k + first + 1).expect("and another one when its data were here");
        let between = &shown[first + 1..again];
        assert!(between.len() <= 2, "it came back at once when its data were here: {:?}", shown);
        let third = shown.iter().skip(again + 1).position(|n| n == "Gale crater");
        assert!(third.is_none_or(|k| k >= 1), "after that it waits for its turn like the others: {:?}", shown);
    }
}
