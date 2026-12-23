//! The auto camera: a camera that looks around by itself, slowly and at random. Most of the time it turns round along the
//! skyline of the terrain; now and then it looks up at the sky or down at the ground, sweeps the whole circle through a
//! fish-eye lens 180 degrees wide, or stops to look at something worth a look (a body in the sky, a lander or a rover
//! nearby, the highest ridge, the way the rover is going). It zooms in and out, mostly in the usual range, and it changes
//! the kind of picture now and then, slowly and at random. On a relay orbiter it does the same along the limb of Mars, looks
//! straight down at the ground below, and at the rover and the landers on the side of Mars that it sees.
//!
//! This is a state machine that knows nothing of the game: `AutoCam::tick` moves a `CameraView`, and `Surroundings` says
//! what there is around the vehicle. Speeds are chosen on the screen (pixels a second), so that a view of 180 degrees and a
//! view of a few degrees both feel slow. Every movement is smooth: the azimuth, the elevation and the logarithm of the
//! field of view follow their goals at a limited speed and a limited acceleration.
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
/// The narrowest view that a look at something takes: the bodies are discs only in a view this narrow.
const LOOK_FOV_MIN: f64 = 5.0;
/// The seconds at the end of a look that the view widens again to the usual, still on the thing.
const RELEASE_S: f64 = 12.0;

/// Something worth a look.
#[derive(Clone, Debug)]
pub struct Interest {
    pub name: String,
    /// Where it is, in degrees: the azimuth from north and the elevation.
    pub az: f64,
    pub el: f64,
    /// The field of view (degrees) that shows it well.
    pub fov: f64,
    /// How much the camera likes to look at it.
    pub weight: f64,
    /// It is in the sky: only the pictures of light show it.
    pub sky: bool,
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
}

impl Surroundings {
    /// The rover's surroundings: its skyline, the Sun, and what there is to look at.
    pub fn rover(horizon: HorizonMask, sun_up: bool, interests: Vec<Interest>) -> Surroundings {
        Surroundings { horizon, sun_up, interests, floor: -30.0, ground: (-30.0, -12.0), ground_fov: (45.0, 85.0) }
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
    /// Turns to something, zooms in on it and stays with it a while.
    Look,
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
    looked: Vec<String>,
    /// How much narrower than the usual a look at something is, and whether it has turned to it and is zooming in.
    look_zoom: f64,
    framing: bool,
    arrived: bool,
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
            looked: Vec::new(),
            look_zoom: 1.0,
            framing: false,
            arrived: false,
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

    /// What the camera is doing, for the picture.
    pub fn status(&self) -> String {
        if self.held > 0.0 {
            return format!("HELD {:.0} S", self.held.ceil());
        }
        match (self.scene, &self.look) {
            (Scene::Look, Some(l)) => format!("LOOKING AT {}", l.name.to_uppercase()),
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
        while dt > 1e-9 {
            let h = dt.min(STEP_S);
            self.step(h, cam, sur);
            dt -= h;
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
        if self.mode_left <= 0.0 {
            cam.mode = self.next_mode(cam.mode, sur.sun_up);
            self.mode_left = self.rng.range(20.0, 70.0);
        }
        if self.scene == Scene::Look {
            let name = self.look.as_ref().map(|l| l.name.as_str());
            match sur.interests.iter().find(|i| Some(i.name.as_str()) == name) {
                Some(i) => self.look = Some(i.clone()),
                None => self.scene_left = 0.0,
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
        let sway = |f: f64| (0.05 * f * (self.age * 0.37 + self.sway).sin(), 0.04 * f * (self.age * 0.29 + 2.0 * self.sway).sin());
        let mut az = cam.az;
        let mut el = cam.el;
        let mut goal_fov = self.fov_goal;
        let mut zoom_cap = ZOOM_RATE;
        match (self.scene, self.look.clone()) {
            (Scene::Look, Some(l)) => {
                let frame = (l.fov * self.look_zoom).clamp(LOOK_FOV_MIN, 60.0);
                let (sway_az, sway_el) = sway(frame);
                let off = angle_between(cam.az, cam.el, l.az, l.el);
                if !self.framing && off <= (0.6 * frame).max(8.0) {
                    self.framing = true;
                }
                // far to go: first a wide enough view to turn in, then the view of the thing, and at the end a wider one again
                // (the view that the next scene starts from), still on the thing
                goal_fov = if self.arrived && self.scene_left < RELEASE_S {
                    self.release_fov
                } else if self.framing {
                    frame
                } else {
                    fov.clamp(60.0, 140.0)
                };
                let goal_az = az + wrap180(l.az + sway_az - az);
                az = self.az.follow(az, goal_az, turn_cap, turn_acc, dt);
                el = self.el.follow(el, (l.el + sway_el).clamp(sur.floor, 88.0), tilt_cap, tilt_acc, dt);
                if self.framing && !self.arrived && off < 0.1 * fov && (fov / frame).ln().abs() < 0.12 {
                    self.arrived = true;
                    self.scene_left = self.rng.range(10.0, 22.0) + RELEASE_S;
                    self.release_fov = self.log_range(55.0, 85.0);
                }
                zoom_cap = if self.arrived && self.scene_left < RELEASE_S { 0.13 } else { 0.1 };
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
        // the further a view is from the usual, the faster it comes back
        zoom_cap += 0.04 * (fov / 60.0).ln().abs().min(3.0);
        let ln_fov = self.zoom.follow(fov.ln(), goal_fov.clamp(CameraView::FOV_MIN, CameraView::FOV_MAX).ln(), zoom_cap, ZOOM_ACC, dt);
        if !(az.is_finite() && el.is_finite() && ln_fov.is_finite()) {
            self.az = Axis::default();
            self.el = Axis::default();
            self.zoom = Axis::default();
            return;
        }
        cam.az = wrap360(az);
        cam.el = el.clamp(cam.el_min, CameraView::EL_MAX);
        cam.fov = ln_fov.exp().clamp(CameraView::FOV_MIN, CameraView::FOV_MAX);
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
        let light = cam.mode.is_light();
        let usable: Vec<&Interest> = sur
            .interests
            .iter()
            .filter(|i| (light || !i.sky) && i.weight > 0.0 && i.az.is_finite() && i.el.is_finite() && i.fov.is_finite())
            .collect();
        let after_look = self.scene == Scene::Look;
        let w = [
            if after_look { 100.0 } else { 50.0 },
            if self.scene == Scene::Sweep { 0.0 } else { 8.0 },
            (if sur.sun_up { 16.0 } else { 28.0 }) * if light { 1.0 } else { 0.15 },
            if self.scene == Scene::Ground { 0.0 } else { 8.0 },
            if usable.is_empty() { 0.0 } else if after_look { 7.0 } else { 20.0 },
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
                let mut w: Vec<f64> = usable.iter().map(|i| if self.looked.contains(&i.name) { i.weight * 0.1 } else { i.weight }).collect();
                if w.iter().all(|x| *x <= 0.0) {
                    w = vec![1.0; usable.len()];
                }
                let pick = usable[self.pick(&w)].clone();
                self.looked.push(pick.name.clone());
                if self.looked.len() > 3 {
                    self.looked.remove(0);
                }
                self.look = Some(pick);
                self.look_zoom = self.rng.range(0.8, 1.4);
                self.framing = false;
                self.arrived = false;
                // the trip has a limit; the stay starts when the camera is there
                self.scene_left = 70.0;
            }
        }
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

/// The skyline's elevation (degrees) averaged over the middle of a view that looks to `az` with the field of view `fov`.
pub fn sky_mean(h: &HorizonMask, az: f64, fov: f64) -> f64 {
    let span = fov.min(120.0) * 0.3;
    (-2..=2).map(|k| h.at(az + k as f64 * span / 2.0)).sum::<f64>() / 5.0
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
        let item = |name: &str, az: f64, el: f64, fov: f64, weight: f64, sky: bool| Interest { name: name.to_string(), az, el, fov, weight, sky };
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
        let target = Interest { name: "Phobos".to_string(), az: 200.0, el: 30.0, fov: 10.0, weight: 1.0, sky: true };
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
        let target = Interest { name: "Lander".to_string(), az: 10.0, el: 1.0, fov: 20.0, weight: 1.0, sky: false };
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
}
