//! The display thread owns the live game. A single worker draws an immutable snapshot at a time.
use super::*;
use crate::detail::Cancel;
use crate::fx::Signal;
use crate::gfx::Canvas;
use crate::memcap::{reserve, Hold, Work};
use crate::sky::SkyModel;
use std::sync::mpsc::{channel, Receiver, Sender, TryRecvError};
use std::time::Instant;

type Finish = Box<dyn FnOnce(&mut Game) + Send>;
type Job<T> = Box<dyn FnOnce() -> T + Send>;
pub(super) type Draw = Job<Option<Frame>>;

pub(super) struct Frame {
    image: Image,
    centre: Centre,
    sky: SkyShot,
    model: SkyModel,
    interest: Finish,
    memory: Hold,
    screen: Option<(Display, Canvas)>,
}

impl Frame {
    pub(super) fn new(image: Image, centre: Centre, sky: SkyShot, model: SkyModel, interest: impl FnOnce(&mut Game) + Send + 'static) -> Self {
        let memory = reserve(Work::Frame, image.rgb.capacity() + image.depth.capacity() * 4);
        Self { image, centre, sky, model, interest: Box::new(interest), memory, screen: None }
    }
}

#[derive(Clone, Copy, Default)]
pub(crate) struct Marks {
    pub time: f64,
    pub earth: f64,
    pub no_air: bool,
    pub fix: Option<crate::orbiter::Fix>,
    pub weather: Option<(crate::env::SkyState, f32, crate::env::CloudKind)>,
    target: Option<(Target, V3)>,
}

struct Ticket {
    marks: Marks,
    cancel: Arc<Cancel>,
    moving: bool,
    target: Option<Target>,
    size: (usize, usize),
    started: Instant,
    vehicle: Node,
    generation: u64,
    epoch: u64,
    noise: f32,
    double: bool,
}

impl Drop for Ticket {
    fn drop(&mut self) { self.cancel.stop(); }
}

struct Worker<T, U> {
    send: Sender<Job<T>>,
    receive: Mutex<Receiver<T>>,
    busy: Option<U>,
}

impl<T: Send + 'static, U> Worker<T, U> {
    fn new(name: &str) -> std::io::Result<Self> {
        let (send, input) = channel::<Job<T>>();
        let (output, receive) = channel();
        std::thread::Builder::new().name(name.into()).spawn(move || {
            while let Ok(draw) = input.recv() {
                if output.send(draw()).is_err() { break; }
            }
        })?;
        Ok(Self { send, receive: Mutex::new(receive), busy: None })
    }

    fn poll(&mut self) -> Result<Option<(U, T)>, ()> {
        if self.busy.is_none() { return Ok(None); }
        match self.receive.get_mut().unwrap_or_else(|e| e.into_inner()).try_recv() {
            Ok(output) => Ok(Some((self.busy.take().unwrap(), output))),
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => Err(()),
        }
    }

    fn start(&mut self, ticket: U, job: Job<T>) -> bool {
        debug_assert!(self.busy.is_none());
        if self.send.send(job).is_err() { return false; }
        self.busy = Some(ticket);
        true
    }
}

#[derive(Clone, Copy, PartialEq)]
struct Display {
    size: (usize, usize),
    tv: u8,
    radio: f32,
    scanlines: bool,
    filtered: bool,
    generation: u64,
}

type Exposure = (Ticket, Frame);
type Transmission = (Canvas, (Vec<u8>, Hold), Option<Exposure>);
type Monitor = Worker<Transmission, Display>;

fn transmit(signal: Signal, size: (usize, usize), current: Option<&Image>, next: Option<Exposure>) -> Job<Transmission> {
    let copy = |img: &Image| {
        let memory = reserve(Work::Frame, img.rgb.len());
        (img.w, img.h, img.rgb.clone(), memory)
    };
    let held = current.map(copy);
    Box::new(move || {
        let (w, h, mut rgb, memory) = held.unwrap_or_else(|| copy(&next.as_ref().unwrap().1.image));
        signal.paint(&mut rgb, w, h);
        (Canvas::camera(size, w, h, &rgb), (rgb, memory), next)
    })
}

#[derive(Clone, Copy, PartialEq)]
struct HeldSources {
    overview: bool,
    mid: bool,
    patch: Option<(f64, f64)>,
    bodies: usize,
    sky: u64,
}

#[derive(Clone, Copy, PartialEq)]
struct Capture {
    time: f64,
    view: [f64; 4],
    mode: CamMode,
    target: Option<Target>,
    resolution: (usize, usize),
    no_air: bool,
    double: bool,
    radio: f32,
    useful: f64,
    sky: Option<u64>,
    imagery: u64,
    held: Option<HeldSources>,
    display: Option<Display>,
}

#[derive(Default)]
pub(super) struct CameraState {
    worker: Option<Worker<Option<Frame>, Ticket>>,
    monitor: Option<Monitor>,
    failed_monitor: bool,
    display: Option<(Display, Canvas)>,
    signal_rgb: Option<(Vec<u8>, Hold)>,
    generation: u64,
    attempted: bool,
    last: Option<Capture>,
    sampled: Option<[f64; 4]>,
    memory: Option<Hold>,
    pub(super) exposed_sky: Option<SkyModel>,
    pub(super) centre: Centre,
    marks: Marks,
    epoch: u64,
    direction: Option<(CameraView, (usize, usize), Option<Target>)>,
}

impl Game {
    pub(crate) fn interactive_camera(&mut self) {
        if self.camera.attempted { return; }
        self.camera.attempted = true;
        match Worker::new("camera") {
            Ok(worker) => self.camera.worker = Some(worker),
            Err(e) => eprintln!("camera worker unavailable, rendering synchronously ({e})"),
        }
    }

    pub(crate) fn interactive(&self) -> bool {
        self.camera.attempted
    }

    pub(super) fn invalidate_camera(&mut self) {
        self.camera.epoch = self.camera.epoch.wrapping_add(1);
        self.camera.direction = None;
        self.camera.last = None;
        self.view_wanted.clear();
    }

    pub(super) fn leave_camera(&mut self) {
        if let Some(ticket) = self.camera.worker.as_ref().and_then(|w| w.busy.as_ref()) { ticket.cancel.stop(); }
        self.invalidate_camera();
        self.camera.generation = self.camera.generation.wrapping_add(1);
        self.camera.sampled = None;
    }

    pub(crate) fn aim_entered(&mut self) {
        self.leave_camera();
        self.views.reset_camera();
        if let Some(maps) = self.sky_maps() { maps.turn_away(); }
    }

    pub(super) fn forget_picture(&mut self) {
        self.leave_camera();
        self.picture = None;
        self.camera.signal_rgb = None;
        self.camera.display = None;
        self.camera.memory = None;
        self.camera.exposed_sky = None;
        self.camera.centre = Centre::default();
        self.camera.marks = Marks::default();
    }

    pub(crate) fn picture_target(&self) -> Option<V3> {
        let (t, dir) = self.camera.marks.target?;
        (Some(t) == self.target && !self.ground_behind_mars(t)).then_some(dir)
    }

    pub(super) fn ground_behind_mars(&self, t: Target) -> bool {
        let Target::Ground { lon, lat, .. } = t else { return false };
        let Some(SkyShot { eye: Eye::Orbit { enu, .. }, .. }) = &self.sky_shot else { return false };
        self.camera.marks.target.is_some_and(|(marked, d)| marked == t && d.dot(enu.local(crate::astro::enu(lon, lat).u)) >= 0.0)
    }

    pub(super) fn mark_selection(&mut self, t: Target) {
        let (Some(shot), Some(img)) = (&self.sky_shot, &self.picture) else { return };
        let dir = match t {
            Target::Body(name) => shot.bodies.iter().find(|b| b.name == name).map(|b| b.dir).or_else(|| {
                let model = self.camera.exposed_sky.as_ref()?;
                if let Some(g) = shot.eye.dark_moons(model).find(|g| g.name == name) { return Some(g.dir); }
                if self.on_orbiter() { return None; }
                model.named_bodies(&self.assets.sky.as_ref()?.catalog).into_iter().find(|b| b.name == name).map(|b| b.dir)
            }),
            _ => Some(super::target::centre_ray(&shot.projector(img.w, img.h), img, self.camera.centre.depth).0),
        };
        self.camera.marks.target = dir.map(|d| (t, d));
    }

    pub(crate) fn picture_time(&self) -> f64 {
        self.camera.marks.time
    }

    pub(crate) fn picture_marks(&self) -> Option<&Marks> {
        self.picture.as_ref().map(|_| &self.camera.marks)
    }

    fn set_camera_width(&mut self, prefs: &Prefs) -> (usize, usize) {
        let size = self.resolution(prefs);
        if self.auto_width != size.0 {
            self.auto_width = size.0;
            self.auto_sur = None;
        }
        size
    }

    pub(super) fn track_direction(&mut self, prefs: &Prefs) {
        let size = self.set_camera_width(prefs);
        let dir = |c: CameraView| crate::sky::Projector::new(c.az * DEG, c.el * DEG, c.fov * DEG, size.0, size.1).rolled(c.roll * DEG);
        let target = self.camera_target();
        let b = dir(self.cam);
        self.views.controls(self.real_t, prefs.detail_use_time_s, b);
        let framed = self.auto.framed_sky();
        // Track the subject in its own frame. Its motion across the local sky is not mouse input.
        if framed { self.views.controls = Default::default(); }
        if let Some(ticket) = self.camera.worker.as_ref().and_then(|w| w.busy.as_ref()) {
            // A short drag can interrupt a still exposure without invalidating nearby tiles.
            let turn = !ticket.moving && target.is_none() && self.views.controls.seconds.is_finite();
            if turn || ticket.target != target || ticket.size != size || ticket.double != self.cam.two_exposures || ticket.marks.no_air != prefs.no_air() || ticket.noise != crate::radio::noise(prefs.radio) {
                ticket.cancel.stop();
            }
        }
        if let Some((old, dims, previous)) = self.camera.direction {
            let f = self.cam.fov.min(old.fov);
            let a = dir(old);
            let obsolete = !self.views.controls.fetch && self.views.controls.seconds.is_finite();
            let nearby = !obsolete && (a.fwd - b.fwd).norm() < f * DEG * 0.125 && (a.right - b.right).norm() < 0.25;
            if size == dims && target == previous && (old.fov - self.cam.fov).abs() < f * 0.125 && (target.is_some() || framed || nearby) {
                return;
            }
            if let Some(ticket) = self.camera.worker.as_ref().and_then(|w| w.busy.as_ref()) {
                if !ticket.moving {
                    ticket.cancel.stop();
                }
            }
            self.invalidate_camera();
            if let Some(maps) = self.sky_maps() { maps.turn_away(); }
        }
        self.camera.direction = Some((self.cam, size, target));
    }

    fn sky_maps(&self) -> Option<&crate::skymaps::SkyMaps> {
        self.assets.sky.as_ref()?.milkyway.as_ref()?.maps.as_deref()
    }

    fn prepare(&mut self, prefs: &Prefs) -> Option<(Ticket, Draw)> {
        let size = self.set_camera_width(prefs);
        let cancel = Arc::new(Cancel::default());
        let angles = [self.cam.az, self.cam.el, self.cam.roll, self.cam.fov];
        let moving = self.camera.sampled.replace(angles).is_some_and(|old| old != angles)
            || self.views.controls.seconds.is_finite() || self.views.controls.scale > 1.0;
        self.detail_time = prefs.detail_use_time_s;
        let epoch = self.sky_maps().map(|m| m.epoch());
        let started = Instant::now();
        let draw = if self.on_orbiter() { self.prepare_orbit(prefs, epoch, cancel.clone())? } else { self.prepare_rover(prefs, epoch, cancel.clone())? };
        let marks = Marks {
            time: self.view_time(),
            earth: self.sim.earth_time(),
            no_air: prefs.no_air(),
            fix: self.orbiter_fix().copied(),
            weather: self.reading().map(|r| (r.sky, r.env.tau, r.env.clouds.kind)),
            target: self.target.and_then(|t| self.target_dir(t).ok().map(|(d, _)| (t, d))),
        };
        let ticket = Ticket {
            marks, cancel, moving, target: self.camera_target(), size,
            started, vehicle: self.vehicle, epoch: self.camera.epoch, generation: self.camera.generation,
            noise: crate::radio::noise(prefs.radio), double: self.cam.two_exposures,
        };
        Some((ticket, draw))
    }

    fn present(&mut self, prefs: &Prefs, ticket: Ticket, frame: Frame) -> bool {
        if ticket.cancel.stopped() || ticket.target != self.camera_target() || ticket.generation != self.camera.generation || ticket.vehicle != self.vehicle || frame.image.mode != self.cam.mode || ticket.marks.no_air != prefs.no_air()
            || ticket.double != self.cam.two_exposures || ticket.noise != crate::radio::noise(prefs.radio)
            || (frame.image.w, frame.image.h) != self.resolution(prefs) {
            self.dirty = true;
            return false;
        }
        let first = self.picture.is_none();
        let same = ticket.epoch == self.camera.epoch;
        self.dirty = !same || frame.sky.az != self.cam.az || frame.sky.el != self.cam.el || frame.sky.fov != self.cam.fov || frame.sky.roll != self.cam.roll;
        self.camera.display = frame.screen;
        self.camera.signal_rgb = None;
        self.camera.marks = ticket.marks;
        self.camera.centre = frame.centre;
        self.orbit.aim = frame.sky.orbit_aim(&frame.image, frame.centre.depth);
        self.picture = Some(frame.image);
        self.camera.memory = Some(frame.memory);
        self.sky_shot = Some(frame.sky);
        self.camera.exposed_sky = Some(frame.model);
        self.picture_at = self.real_t;
        if same { (frame.interest)(self); }
        let ms = ticket.started.elapsed().as_secs_f32() * 1000.0;
        self.render_ms = if first { ms } else { 0.8 * self.render_ms + 0.2 * ms };
        self.adapt_resolution(prefs);
        true
    }

    /// Synchronous for exports, screenshots and callers that need this exact instant.
    pub fn render_camera(&mut self, prefs: &Prefs) -> bool {
        let Some((mut ticket, draw)) = self.prepare(prefs) else { return false };
        self.camera.generation = self.camera.generation.wrapping_add(1);
        self.camera.display = None;
        ticket.generation = self.camera.generation;
        draw().is_some_and(|frame| self.present(prefs, ticket, frame))
    }

    fn exposure(&mut self, prefs: &Prefs, live: bool) -> Option<Exposure> {
        if !live { return None; }
        let Some(worker) = self.camera.worker.as_mut() else {
            if self.render_due() { self.render_camera(prefs); }
            return None;
        };
        match worker.poll() {
            Ok(result) => result.and_then(|(ticket, frame)| frame.map(|f| (ticket, f))),
            Err(()) => {
                self.camera.worker = None;
                self.say("Camera worker stopped, switching to synchronous rendering");
                None
            }
        }
    }

    fn start_exposure(&mut self, prefs: &Prefs, ideal: Option<Display>) {
        if !self.camera.worker.as_ref().is_some_and(|w| w.busy.is_none()) { return; }
        let (time, live) = self.view();
        let key = Capture {
            time, view: [self.cam.az, self.cam.el, self.cam.roll, self.cam.fov], mode: self.cam.mode,
            target: self.camera_target(), resolution: self.resolution(prefs), no_air: prefs.no_air(), double: self.cam.two_exposures,
            radio: prefs.radio, useful: prefs.detail_use_time_s, sky: self.sky_maps().map(|m| m.epoch()),
            imagery: self.assets.geo.ctx.epoch(), display: ideal,
            held: (!live).then(|| HeldSources {
                overview: self.assets.overview().is_some(), mid: self.assets.mid().is_some(),
                patch: self.orbit_patch().map(|g| (g.region.lon, g.region.lat)),
                bodies: crate::bodies::finished_reads(), sky: self.sky_maps().map_or(0, |m| m.loaded_tiles()),
            }),
        };
        let detail = self.views.detail;
        let settled = if live {
            self.on_orbiter() || !detail.turning
        } else {
            [detail.ground, detail.sky, detail.body].iter().all(|l| l.scale == 1.0 && l.fetch)
        };
        if settled && prefs.detail_use_time_s > 0.0 && !self.dirty && self.picture.is_some() && self.camera.last == Some(key) && self.cam.mode != CamMode::Radar {
            return;
        }
        if let Some((ticket, draw)) = self.prepare(prefs) {
            self.camera.last = Some(key);
            let draw: Draw = Box::new(move || {
                let mut frame = draw()?;
                if let Some(key) = ideal {
                    let img = &frame.image;
                    frame.screen = Some((key, Canvas::camera(key.size, img.w, img.h, &img.rgb)));
                }
                Some(frame)
            });
            if !self.camera.worker.as_mut().unwrap().start(ticket, draw) {
                self.camera.worker = None;
                self.say("Camera worker unavailable, switching to synchronous rendering");
            }
        }
    }

    pub(crate) fn camera_tick(&mut self, prefs: &Prefs, live: bool, effects: Option<(Signal, (usize, usize))>) {
        let effects = effects.filter(|_| self.camera.worker.is_some() && !self.camera.failed_monitor);
        let display = effects.map(|(signal, size)| Display {
            size, tv: prefs.tv, radio: prefs.radio, scanlines: prefs.scanlines, generation: self.camera.generation, filtered: signal.active(),
        });
        let effects = effects.filter(|(signal, _)| signal.active());
        if effects.is_none() { self.camera.signal_rgb = None; }
        // Keep the last complete screen while the radio processes a new band or setting.
        if self.camera.display.as_ref().is_some_and(|(old, _)| display.is_none_or(|next| old.size != next.size || (!next.filtered && *old != next))) {
            self.camera.display = None;
        }
        if let Some(monitor) = &mut self.camera.monitor {
            match monitor.poll() {
                Ok(Some((key, (screen, rgb, next)))) if Some(key) == display => {
                    if next.is_none_or(|(ticket, frame)| live && self.present(prefs, ticket, frame)) {
                        self.camera.signal_rgb = Some(rgb);
                        self.camera.display = Some((key, screen));
                    }
                }
                Ok(None) if effects.is_some() && monitor.busy.is_some() => return,
                Err(()) => self.monitor_failed(),
                _ => {}
            }
        }
        let next = self.exposure(prefs, live);
        if let (Some((signal, size)), Some(key)) = (effects, display) {
            if self.camera.monitor.is_none() && !self.camera.failed_monitor {
                match Worker::new("radio") {
                    Ok(worker) => self.camera.monitor = Some(worker),
                    Err(_) => self.monitor_failed(),
                }
            }
            if let Some(monitor) = &mut self.camera.monitor {
                let current = if next.is_none() { self.picture.as_ref() } else { None };
                if (next.is_some() || current.is_some()) && !monitor.start(key, transmit(signal, size, current, next)) {
                    self.monitor_failed();
                }
            } else if let Some((ticket, frame)) = next {
                self.present(prefs, ticket, frame);
            }
        } else if let Some((ticket, mut frame)) = next {
            if frame.screen.as_ref().is_some_and(|(key, _)| Some(*key) != display) {
                frame.screen = None;
            }
            self.present(prefs, ticket, frame);
        }
        if live { self.start_exposure(prefs, display.filter(|d| !d.filtered)); }
    }

    fn monitor_failed(&mut self) {
        self.camera.monitor = None;
        self.camera.failed_monitor = true;
        self.camera.signal_rgb = None;
        self.camera.display = None;
        self.say("Radio worker unavailable, switching to synchronous effects");
    }

    pub(crate) fn signal_picture(&self) -> Option<&Canvas> {
        self.camera.display.as_ref().map(|(_, screen)| screen)
    }

    pub(crate) fn signal_rgb(&self) -> Option<&[u8]> {
        self.camera.signal_rgb.as_ref().map(|(rgb, _)| rgb.as_slice())
    }

    pub(crate) fn signal_pending(&self) -> bool {
        self.camera.monitor.as_ref().is_some_and(|m| m.busy.is_some())
    }

}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn a_pending_exposure_keeps_the_previous_pictures_labels_until_it_is_presented() {
        use crate::pages::{camera, camera_key, utc, Draw, CONTENT_Y};
        use crate::ui::{Key, Mods, Ui};
        use crate::units::fmt_duration;
        let Some(mut g) = super::super::tests::gale_game(crate::clock::unix_from_ymdhms(2021, 3, 10, 6, 0, 0.0)) else { return };
        let mut prefs = Prefs { quality: 1, radio: 0.0, params_edit: true, ..Default::default() };
        let labels = |g: &mut Game, prefs: &Prefs| {
            let mut c = Canvas::new(800, 600);
            c.marks = Some(Vec::new());
            camera(&mut Draw { c: &mut c, ui: &mut Ui::default(), prefs, frame: 1, t: 0.0 }, g);
            let marks = c.marks.unwrap();
            let tape: Vec<_> = marks.iter().filter(|m| m.r[1] < CONTENT_Y + 18 && m.text.is_some()).cloned().collect();
            let text: Vec<_> = marks.into_iter().filter_map(|m| m.text).collect();
            (tape, text)
        };
        g.interactive_camera();
        for node in [Node::Rover, Node::Lmo, Node::Mpo] {
            g.look_through(node);
            prefs.no_atmosphere = false;
            (g.cam.az, g.cam.el, g.cam.fov, g.cam.mode) = (0.0, 40.0, 20.0, CamMode::Visible);
            assert!(g.render_camera(&prefs));
            let time = g.picture_time();
            let rgb = g.picture.as_ref().unwrap().rgb.clone();
            g.paused = true;
            let (tape, before) = labels(&mut g, &prefs);
            g.paused = false;
            if node == Node::Rover {
                let age = before.iter().find(|t| t.starts_with("LIVE - SHOWS")).unwrap();
                g.update(0.1);
                g.paused = true;
                let (_, tick) = labels(&mut g, &prefs);
                assert!(tick.contains(age), "the age flickered after a single simulation tick");
                g.paused = false;
            }
            for key in ['4', 'b', '+'] {
                camera_key(&mut g, Key::Char(key), Mods::NONE);
            }
            prefs.no_atmosphere = true;
            g.update(3.0);
            let (ticket, draw) = g.prepare(&prefs).unwrap();
            let new_time = ticket.marks.time;
            g.camera.worker.as_mut().unwrap().busy = Some(ticket);
            let (pending, texts) = labels(&mut g, &prefs);
            assert!(g.picture.as_ref().unwrap().rgb == rgb);
            assert!(texts.contains(&format!("VISIBLE  {}", utc(time))), "{node:?} {texts:?}");
            assert_eq!(pending, tape);
            let age = fmt_duration(g.sim.earth_time() - time);
            assert!(texts.iter().any(|t| t.contains(&format!("SHOWS {age} AGO")) || t.contains(&format!("LAST FRAME {age} OLD"))));
            let az = format!("AZ {:05.1}", g.cam.az);
            assert_ne!(g.cam.az, 0.0);
            assert!(texts.iter().any(|s| s.starts_with(&az) && s.contains(&prefs.units.fov(g.cam.fov))), "{node:?} {texts:?}");
            assert!(!texts.iter().any(|s| s.starts_with("NO ATMOSPHERE")));
            for s in before.iter().filter(|s| s.starts_with("BELOW ") || s.contains(" KM/S  TRACK ")) {
                assert!(texts.contains(s), "{node:?} {s}");
            }
            let ticket = g.camera.worker.as_mut().unwrap().busy.take().unwrap();
            assert!(g.present(&prefs, ticket, draw().unwrap()));
            g.paused = true;
            let (new_tape, after) = labels(&mut g, &prefs);
            assert!(after.contains(&format!("THERMAL IR  {}", utc(new_time))));
            assert!(after.iter().any(|s| s.starts_with("NO ATMOSPHERE")));
            assert_ne!(new_tape, tape);
            assert!(g.picture.as_ref().unwrap().rgb != rgb);
            g.paused = false;
        }
    }

    #[test]
    fn one_exposure_at_a_time_keeps_the_game_running_and_late_frames_cannot_replace_the_new_mode() {
        let Some(mut g) = super::super::tests::gale_game(crate::clock::unix_from_ymdhms(2021, 3, 10, 6, 0, 0.0)) else { return };
        let mut prefs = Prefs { quality: 1, radio: 0.0, ..Default::default() };
        g.interactive_camera();
        g.page = Page::Camera;
        g.cam.el = 50.0;
        g.sync_view(&prefs, true);
        let (ticket, draw) = g.prepare(&prefs).unwrap();
        let cancelled = ticket.cancel.clone();
        let (release, hold) = channel();
        let worker = g.camera.worker.as_mut().unwrap();
        worker.busy = Some(ticket);
        worker.send.send(Box::new(move || {
            hold.recv_timeout(Duration::from_secs(30)).unwrap();
            draw()
        })).unwrap();
        let (first, clock) = (g.frame, g.sim.earth_time());
        for i in 0..10 {
            g.cam.turn(i as f64 * 8.0, 0.0);
            g.update(0.1);
            g.sync_view(&prefs, true);
            g.camera_tick(&prefs, true, None);
            assert!(g.picture.is_none());
            assert_eq!(g.frame, first);
        }
        assert!(g.sim.earth_time() > clock);
        g.cam.mode = CamMode::Radar;
        g.cam.el = -35.0;
        prefs.quality = 2;
        g.sync_view(&prefs, true);
        assert!(cancelled.stopped());
        release.send(()).unwrap();
        let t = Instant::now();
        while g.picture.is_none() {
            assert!(t.elapsed() < Duration::from_secs(60));
            g.camera_tick(&prefs, true, None);
            std::thread::sleep(Duration::from_millis(5));
        }
        let img = g.picture.as_ref().unwrap();
        assert_eq!((img.mode, img.w, img.h), (CamMode::Radar, 480, 252));
        assert_eq!(g.cam.az, g.sky_shot.as_ref().unwrap().az);
        assert!(img.rgb.iter().any(|&v| v != 0));
        assert_eq!(g.frame, first + 2, "one drawn and one in progress, no queue of intermediate views");
    }

    #[test]
    fn turning_interrupts_a_still_exposure_and_allows_the_next_moving_one_to_finish() {
        let Some(mut g) = super::super::tests::gale_game(crate::clock::unix_from_ymdhms(2021, 3, 10, 6, 0, 0.0)) else { return };
        let prefs = Prefs { quality: 1, radio: 0.0, ..Default::default() };
        g.interactive_camera();
        g.page = Page::Camera;
        g.cam.el = -30.0;
        g.sync_view(&prefs, true);
        let (ticket, still) = g.prepare(&prefs).unwrap();
        g.camera.worker.as_mut().unwrap().busy = Some(ticket);
        let pan = |g: &mut Game| {
            g.cam.turn(32.0, 0.0);
            g.update(0.1);
            g.sync_view(&prefs, true);
        };
        pan(&mut g);
        assert!(still().is_none());
        let (ticket, moving) = g.prepare(&prefs).unwrap();
        assert!(ticket.moving);
        g.camera.worker.as_mut().unwrap().busy = Some(ticket);
        pan(&mut g);
        pan(&mut g);
        let frame = moving().unwrap();
        let ticket = g.camera.worker.as_mut().unwrap().busy.take().unwrap();
        assert!(g.present(&prefs, ticket, frame));
        assert!(g.dirty && g.view_wanted.is_empty());
        assert_eq!(g.picture.as_ref().map(|img| img.w), Some(320));
        g.leave_camera();
    }

    #[test]
    fn short_drags_release_a_still_exposure_without_forgetting_nearby_tiles() {
        let Some(mut g) = super::super::tests::gale_game(crate::clock::unix_from_ymdhms(2021, 3, 10, 6, 0, 0.0)) else { return };
        let prefs = Prefs { quality: 1, radio: 0.0, ..Default::default() };
        g.interactive_camera();
        g.page = Page::Camera;
        g.cam.el = -30.0;
        g.sync_view(&prefs, true);
        let epoch = g.camera.epoch;
        let (ticket, still) = g.prepare(&prefs).unwrap();
        assert!(!ticket.moving);
        g.camera.worker.as_mut().unwrap().busy = Some(ticket);
        let nudge = |g: &mut Game| {
            g.cam.turn(g.cam.fov / 960.0, 0.0);
            g.update(1.0 / 60.0);
            g.sync_view(&prefs, true);
            assert_eq!(g.camera.epoch, epoch);
        };
        nudge(&mut g);
        assert!(still().is_none());
        let (ticket, moving) = g.prepare(&prefs).unwrap();
        assert!(ticket.moving);
        g.camera.worker.as_mut().unwrap().busy = Some(ticket);
        nudge(&mut g);
        assert!(moving().is_some());
        g.leave_camera();
    }

    #[test]
    fn wheel_events_between_exposures_do_not_keep_cancelling_the_zoom() {
        let Some(mut g) = super::super::tests::gale_game(crate::clock::unix_from_ymdhms(2021, 3, 10, 6, 0, 0.0)) else { return };
        let prefs = Prefs { quality: 1, detail_use_time_s: 0.3, ..Default::default() };
        g.interactive_camera();
        g.page = Page::Camera;
        g.sync_view(&prefs, true);
        assert!(g.render_camera(&prefs));
        let zoom = |g: &mut Game| {
            g.cam.zoom(0.92);
            for _ in 0..5 {
                g.update(1.0 / 60.0);
                g.sync_view(&prefs, true);
            }
        };
        zoom(&mut g);
        assert!(!g.views.controls.seconds.is_finite());
        assert_eq!(g.views.controls.scale, 1.0);
        let (ticket, draw) = g.prepare(&prefs).unwrap();
        assert!(ticket.moving);
        g.camera.worker.as_mut().unwrap().busy = Some(ticket);
        zoom(&mut g);
        zoom(&mut g);
        let frame = draw().expect("show progress even while more wheel events arrive");
        let ticket = g.camera.worker.as_mut().unwrap().busy.take().unwrap();
        assert!(g.present(&prefs, ticket, frame));
        assert!(g.dirty);
        g.leave_camera();
    }

    #[test]
    fn tracking_during_a_long_exposure_keeps_the_ground_request_until_the_operator_turns_away() {
        let Some(mut g) = super::super::tests::gale_game(crate::clock::unix_from_ymdhms(2021, 3, 10, 6, 0, 0.0)) else { return };
        if !super::super::tests::overview_ready(&g) { return; }
        let prefs = Prefs { quality: 1, radio: 0.0, ..Default::default() };
        g.look_through(Node::Lmo);
        g.page = Page::Camera;
        let f = crate::orbiter::fix(&g.assets.astro, g.view_time(), g.vehicle).unwrap();
        let target = Target::Ground { lon: f.lon, lat: f.lat, h_m: 0.0 };
        (g.cam.az, g.cam.el, g.cam.fov) = (0.0, -90.0, 0.2);
        g.take_target(target);
        g.update(0.1);
        g.sync_view(&prefs, true);
        let (ticket, draw) = g.prepare(&prefs).unwrap();
        assert!(g.views.detail.ground.fetch);
        let before = g.cam.frame().0;
        for _ in 0..10 {
            g.update(0.1);
            g.sync_view(&prefs, true);
        }
        assert_eq!(g.following(), Some(target));
        assert!((g.cam.frame().0 - before).norm() > g.cam.fov * DEG);
        assert!(g.present(&prefs, ticket, draw().unwrap()));
        assert!(g.reading_patch() || crate::orbview::within_near(&g.terrain.gen, f.lon, f.lat));
        let (ticket, draw) = g.prepare(&prefs).unwrap();
        g.stop_tracking();
        g.sync_view(&prefs, true);
        assert!(!g.present(&prefs, ticket, draw().unwrap()));
        assert!(g.view_wanted.is_empty());
    }

    #[test]
    fn driving_detail_uses_the_range_and_velocity_along_the_new_aim() {
        let Some(mut g) = super::super::tests::gale_game(crate::clock::unix_from_ymdhms(2021, 3, 10, 6, 0, 0.0)) else { return };
        let prefs = Prefs { quality: 1, radio: 0.0, ..Default::default() };
        (g.cam.az, g.cam.el, g.cam.fov) = (0.0, -20.0, 83.0);
        assert!(g.render_camera(&prefs));
        let img = g.picture.as_mut().unwrap();
        let old = crate::sky::Projector::new(g.cam.az * DEG, g.cam.el * DEG, g.cam.fov * DEG, img.w, img.h);
        let mut offset = old;
        offset.fwd = old.dir(17.5, 23.5);
        img.depth.fill(20.0);
        img.depth[23 * img.w + 17] = 1700.0;
        assert_eq!(g.rover_range(&old), 20.0);
        assert_eq!(g.rover_range(&offset), 1700.0);
        let behind = crate::sky::Projector::new((g.cam.az + 180.0) * DEG, -30.0 * DEG, 0.2 * DEG, old.w, old.h);
        assert!((g.rover_range(&behind) - 2.0 * g.eye_m()).abs() < 1e-8);
        let mut pose = g.sim.view_pose();
        pose.heading = (g.cam.az + 180.0) as f32;
        pose.pitch = -30.0;
        pose.speed = 1.1;
        let along = motion::rover_speed(&behind, &pose);
        assert!((along - 1.1 * (0.1 * DEG).tan()).abs() < 1e-6);
        pose.heading += 90.0;
        pose.pitch = 0.0;
        let across = motion::rover_speed(&behind, &pose);
        assert!((across - 1.1).abs() < 1e-6);
    }

    #[test]
    fn typed_aim_is_a_new_stationary_view_even_after_a_fast_turn() {
        let Some(mut g) = super::super::tests::gale_game(crate::clock::unix_from_ymdhms(2021, 3, 10, 6, 0, 0.0)) else { return };
        let mut prefs = Prefs { params_edit: true, no_atmosphere: true, scanlines: false, radio: 0.0, quality: 1, ..Default::default() };
        g.page = Page::Camera;
        (g.cam.el, g.cam.fov) = (-20.0, 83.0);
        g.sync_view(&prefs, true);
        assert!(g.render_camera(&prefs));
        g.update(0.02);
        g.cam.turn(35.0, 0.0);
        g.sync_view(&prefs, true);
        let (old, pending) = g.prepare(&prefs).unwrap();
        assert!(!g.views.detail.ground.fetch);
        let old_frame = pending().unwrap();
        let mut entry = crate::entry::open(crate::entry::Target::Aim, &g, &prefs).unwrap();
        entry.set_focus(2);
        entry.text("180");
        g.update(0.02);
        crate::entry::apply(&entry, &mut g, &mut prefs).unwrap();
        g.sync_view(&prefs, true);
        let (ticket, draw) = g.prepare(&prefs).unwrap();
        assert!(g.present(&prefs, ticket, draw().unwrap()));
        let level = g.views.detail.ground;
        assert!(level.fetch && level.scale == 1.0, "{level:?}");
        assert!(!g.present(&prefs, old, old_frame));
        assert_eq!(g.sky_shot.as_ref().unwrap().fov, 180.0);
        g.update(0.02);
        g.cam.turn(-35.0, 0.0);
        g.sync_view(&prefs, true);
        assert!(!g.views.controls.fetch);
        for key in ['g', 'b', 'h', 'n', 'u'] {
            let mods = crate::ui::Mods::NONE;
            assert!(crate::pages::camera_key(&mut g, crate::ui::Key::Char(key), mods));
            g.sync_view(&prefs, true);
            assert!(g.prepare(&prefs).is_some());
            let level = g.views.detail.ground;
            assert!(level.fetch && level.scale == 1.0, "{key} {level:?}");
            g.update(0.02);
        }
    }

    #[test]
    fn ideal_frames_are_scaled_with_their_own_direction_and_reused_only_for_an_unchanged_instant() {
        let Some(mut g) = super::super::tests::gale_game(crate::clock::unix_from_ymdhms(2021, 3, 10, 6, 0, 0.0)) else { return };
        let prefs = Prefs { params_edit: true, no_atmosphere: true, scanlines: false, radio: 0.0, quality: 1, ..Default::default() };
        g.interactive_camera();
        g.page = Page::Camera;
        g.cam.el = 50.0;
        g.cam.two_exposures = true;
        let signal = Signal {
            tv: crate::fx::Tv { quality: 1.0, t: 1.0, frame: 17, scanlines: false, noise: 0.0 },
            enabled: false, particles: 0.0,
        };
        let mut previous = None;
        for (az, size) in [(0.0, (601, 316)), (1.0, (601, 316)), (1.0, (245, 128))] {
            g.cam.az = az;
            g.sync_view(&prefs, true);
            let start = Instant::now();
            let first = g.frame;
            loop {
                g.camera_tick(&prefs, true, Some((signal, size)));
                if g.frame != first && g.camera.worker.as_ref().unwrap().busy.is_none() { break; }
                assert!(start.elapsed() < Duration::from_secs(60));
                std::thread::sleep(Duration::from_millis(4));
            }
            let image = g.picture.as_ref().unwrap();
            let mut reference = Canvas::new(size.0, size.1);
            reference.blit_rgb_scaled(0, 0, size.0 as i32, size.1 as i32, image.w, image.h, &image.rgb);
            assert!(reference.px == g.signal_picture().unwrap().px);
            assert_eq!(g.sky_shot.as_ref().unwrap().az, az);
            for _ in 0..10 { g.camera_tick(&prefs, true, Some((signal, size))); }
            if let Some(prev) = previous { assert_eq!(first, prev); }
            assert_eq!(g.frame, first + 1);
            previous = Some(g.frame);
        }
    }

    #[test]
    fn radio_refreshes_while_held_and_cannot_replace_the_ideal_signal() {
        let Some(mut g) = super::super::tests::gale_game(crate::clock::unix_from_ymdhms(2021, 3, 10, 6, 0, 0.0)) else { return };
        let mut prefs = Prefs { quality: 1, radio: 1.0, ..Default::default() };
        g.interactive_camera();
        g.page = Page::Camera;
        g.cam.el = 50.0;
        g.sync_view(&prefs, true);
        let dims = (401, 211);
        let tv = crate::fx::Tv { quality: 0.9, t: 1.0, frame: 17, scanlines: true, noise: 1.0 };
        let mut signal = Signal { tv, enabled: true, particles: 0.0007 };
        let start = Instant::now();
        while g.signal_picture().is_none() {
            assert!(start.elapsed() < Duration::from_secs(60));
            g.camera_tick(&prefs, true, Some((signal, dims)));
            std::thread::sleep(Duration::from_millis(5));
        }
        let current = g.picture.as_ref().unwrap();
        let mut rgb = current.rgb.clone();
        signal.paint(&mut rgb, current.w, current.h);
        let mut expected = Canvas::new(dims.0, dims.1);
        expected.blit_rgb_scaled(0, 0, dims.0 as i32, dims.1 as i32, current.w, current.h, &rgb);
        assert!(expected.px == g.signal_picture().unwrap().px);
        g.cam.mode = CamMode::Thermal;
        g.sync_view(&prefs, true);
        g.camera_tick(&prefs, false, Some((signal, dims)));
        assert!(g.signal_picture().is_some_and(|pic| pic.px == expected.px));
        prefs.tv = if prefs.tv == 2 { 3 } else { 2 };
        g.camera_tick(&prefs, false, Some((signal, dims)));
        assert!(g.signal_picture().is_some_and(|pic| pic.px == expected.px));
        let at = g.picture_at;
        signal.tv.frame += 1;
        while expected.px == g.signal_picture().unwrap().px {
            assert!(start.elapsed() < Duration::from_secs(60));
            g.camera_tick(&prefs, false, Some((signal, dims)));
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(g.picture_at, at);
        let displayed = g.signal_rgb().unwrap().to_vec();
        g.camera_tick(&prefs, false, Some((signal, (640, 336))));
        assert!(g.signal_picture().is_none());
        assert_eq!(g.signal_rgb().unwrap(), displayed);
        prefs.radio = 0.0;
        for _ in 0..10 {
            g.camera_tick(&prefs, false, None);
            assert!(g.signal_picture().is_none() && g.signal_rgb().is_none());
            std::thread::sleep(Duration::from_millis(3));
        }
    }

}
