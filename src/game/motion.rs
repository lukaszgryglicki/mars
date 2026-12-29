use super::*;
use crate::astro::enu;
use crate::detail::{Detail, Field, Level, Motion};
use crate::sky::{Projector, SkyModel};

#[derive(Default)]
pub(super) struct Views {
    ground: Motion,
    previous_eye: Option<V3>,
    previous_time: Option<f64>,
    pub(super) orbit_live: Option<bool>,
    manual: Motion,
    pub(super) controls: Level,
    sky: Motion,
    body: Motion,
    map: Motion,
    map_sample: Option<(f64, f64, i32, i32, f64)>,
    pub detail: Detail,
    pub map_level: Level,
    pub map_following: Option<bool>,
}

pub(super) struct View<'a> {
    pub now: f64,
    pub observed: f64,
    pub time: f64,
    pub camera: Projector,
    pub sky: &'a SkyModel,
    pub target: Option<Target>,
    pub aim: Option<(f64, f64, f64)>,
    pub speed: f64,
    pub rover: Option<(V3, f64)>,
}

fn projected(p: &Projector, delta: V3) -> (V3, f64) {
    let along = delta.dot(p.fwd);
    (delta - p.fwd * along, along.abs() * 0.5 * (p.w as f64 / p.f))
}

pub(super) fn rover_speed(p: &Projector, pose: &crate::telemetry::Pose) -> f64 {
    let dir = Projector::new(pose.heading as f64 * DEG, pose.pitch as f64 * DEG, 1.0, 2, 2).fwd;
    let (drift, radial) = projected(p, dir * pose.speed as f64);
    drift.norm().max(radial)
}

impl Views {
    pub fn controls(&mut self, now: f64, time: f64, p: Projector) -> Level {
        let field = Field { centre: p.fwd, right: p.right, width: p.w as f64 / p.f, pixels: (p.w, p.h) };
        self.controls = self.manual.look(now, field, time);
        self.controls
    }

    pub(super) fn reset_camera(&mut self) {
        self.ground = Motion::default();
        self.manual = Motion::default();
        self.controls = Level::default();
        self.sky = Motion::default();
        self.body = Motion::default();
        self.previous_eye = None;
        self.previous_time = None;
    }

    pub fn camera(&mut self, view: View<'_>) -> Detail {
        let View { now, observed, time, camera: p, sky, target, aim, speed, rover } = view;
        let width = p.w as f64 / p.f;
        let pixels = (p.w, p.h);
        let inertial = Field { centre: sky.to_icrf.mulv(p.fwd), right: sky.to_icrf.mulv(p.right), width, pixels };
        let stars = self.sky.look(now, inertial, time);
        let closest = sky.globes.iter().filter(|g| g.lit && g.in_picture(&p))
            .max_by(|a, b| a.dir.dot(p.fwd).total_cmp(&b.dir.dot(p.fwd)));
        let body = if let Some(g) = closest {
            let offset = V3::new(g.dir.dot(p.right), g.dir.dot(p.up), g.dir.dot(p.fwd));
            let field = Field { centre: offset, ..inertial };
            self.body.look(now, field, time)
        } else {
            self.body = Motion::default();
            stars
        };
        let elapsed = observed - self.previous_time.replace(observed).unwrap_or(observed);
        let fixed_eye = rover.is_some_and(|(eye, _)| self.previous_eye == Some(eye));
        let ground = if let Some((eye, depth)) = rover {
            // Moving across the line of sight pans the view. Moving along it changes scale. An improved
            // depth reading alone is neither, even when the previous image showed a distant ridge.
            let delta = (eye - self.previous_eye.replace(eye).unwrap_or(eye)) * (1.0 / depth);
            let field = Field { centre: p.fwd, right: p.right, width, pixels };
            let eye = projected(&p, delta);
            self.ground.measure(now, field, speed / depth, time, Some(eye), if fixed_eye { 0.0 } else { elapsed })
        } else if let Some((lon, lat, fp)) = aim {
            let (lon, lat, speed) = match target {
                Some(Target::Ground { lon, lat, .. }) => (lon, lat, 0.0),
                _ => (lon, lat, speed),
            };
            let field = Field { centre: enu(lon, lat).u * R_MARS, right: p.right, width: fp * p.w as f64, pixels };
            if speed == 0.0 {
                self.ground.look(now, field, time)
            } else {
                self.ground.measure(now, field, speed, time, None, elapsed)
            }
        } else {
            self.ground = Motion::default();
            stars
        };
        // The controls are sampled at display cadence, including during a long exposure.
        let control = if time == 0.0 { Level::default() } else { self.controls };
        self.detail = Detail {
            exact: time == 0.0,
            turning: fixed_eye && time > 0.0 && ground.seconds.is_finite(),
            ground: if matches!(target, Some(Target::Ground { .. })) { ground } else { ground.combine(control) },
            sky: if target.is_some() { stars } else { stars.combine(control) },
            body: if matches!(target, Some(Target::Body(_))) { body } else { body.combine(control) },
            ..Detail::default()
        };
        self.detail
    }
}

fn map_margin(view: &crate::mapview::Geom, speed: f64, time: f64) -> f64 {
    if speed <= 0.0 { return 0.0; }
    let border = crate::mapview::MARGIN as f64 * view.h as f64 / crate::mappage::MAP.h as f64;
    (speed * time / view.m_per_px()).max(border)
}

impl Game {
    pub(super) fn orbit_ground_speed(&self) -> f64 {
        let et = crate::clock::et_from_unix(self.view_time());
        let position = |t| crate::comms::orbiter_bf(&self.assets.astro.frame(t), self.vehicle);
        match (position(et - 0.5), position(et + 0.5)) {
            (Some(a), Some(b)) => (b.unit() - a.unit()).norm() * R_MARS,
            _ => 0.0,
        }
    }

    pub(crate) fn map_detail(&mut self, view: &mut crate::mapview::Geom, prefs: &Prefs) {
        let follows = self.map.centre.is_none() && !self.map.is_global() && (self.view().1 || self.history().is_empty());
        let speed = if !follows || self.paused {
            0.0
        } else if self.on_orbiter() {
            self.orbit_ground_speed()
        } else {
            self.sim.view_pose().speed.abs() as f64
        };
        if self.views.map_following != Some(follows) {
            self.views.map = Motion::default();
            self.views.map_sample = None;
            self.views.map_following = Some(follows);
        }
        let field = Field {
            centre: enu(view.lon_c, view.lat_c).u * R_MARS,
            right: enu(view.lon_up, 0.0).e,
            width: view.w as f64 * view.m_per_px(),
            pixels: (view.w as usize, view.h as usize),
        };
        let time = prefs.detail_use_time_s;
        let sample = (speed > 0.0).then(|| (self.view_time(), view.ppd, view.w, view.h, time));
        if sample.is_none() || sample != self.views.map_sample {
            if let (Some((_, a, w, h, _)), Some((_, b, ww, hh, _))) = (self.views.map_sample, sample) {
                if (a, w, h) != (b, ww, hh) { self.views.map = Motion::default(); }
            }
            let elapsed = sample.zip(self.views.map_sample).map_or(0.0, |(at, prev)| at.0 - prev.0);
            let eye = (!self.on_orbiter() || !follows).then_some((V3::default(), 0.0));
            let level = self.views.map.measure(self.real_t, field, speed, time, eye, elapsed);
            self.views.map_level = if follows && !self.on_orbiter() && level.fetch { self.views.map.keep_full_detail() } else { level };
            self.views.map_sample = sample;
        }
        self.map.travel_px = map_margin(view, speed, time);
        view.filter_width = self.views.map_level.scale;
        self.want_map_detail(view);
    }

    pub(super) fn rover_range(&self, p: &Projector) -> f64 {
        let eye = self.eye_m();
        self.picture.as_ref().zip(self.sky_shot.as_ref()).and_then(|(img, shot)| {
            let old = Projector::new(shot.az * DEG, shot.el * DEG, shot.fov * DEG, img.w, img.h).rolled(shot.roll * DEG);
            let (x, y) = if p.fwd == old.fwd { (old.cx, old.cy) } else { old.project(p.fwd)? };
            if x < 0.0 || y < 0.0 || x >= img.w as f64 || y >= img.h as f64 { return None; }
            img.depth.get(y as usize * img.w + x as usize)
        }).copied().filter(|d| d.is_finite() && *d > 0.0).map(f64::from)
            .unwrap_or_else(|| eye / (-p.fwd.z).max(0.01)).max(0.01)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn driving_map_margin_tracks_the_horizon_and_keeps_a_border_even_at_zero() {
        for scale in [1, 2] {
            let view = crate::mapview::Geom::local(0.0, 0.0, 0.03, 560 * scale, 440 * scale);
            let border = (crate::mapview::MARGIN * scale) as f64;
            assert_eq!(map_margin(&view, 0.0, 2.0), 0.0);
            assert_eq!(map_margin(&view, 1.1, 0.0), border);
            assert_eq!(map_margin(&view, 1.1, 0.05), border);
            for time in [2.0, 3.0, 5.0, 10.0] {
                assert!((map_margin(&view, 1.1, time) * view.m_per_px() - 1.1 * time).abs() < 1e-10);
            }
        }
    }

    #[test]
    fn driving_detail_uses_the_time_between_poses_even_when_exposures_are_uneven() {
        let sky = crate::sky::tests::model(30.0, 0.5);
        let mut views = Views::default();
        let mut frame = |now, observed, yaw| {
            let camera = Projector::new(yaw, 0.0, 2.0 * 0.5f64.atan(), 960, 480);
            let rover = Some((V3::new(observed, 0.0, 1.8), 20.0));
            views.camera(View { now, observed, time: 2.0, camera, sky: &sky, target: None, aim: None, speed: 1.0, rover })
        };
        let start = frame(0.0, 0.0, 0.0);
        assert_eq!(start.ground.scale, 2.0);
        for (now, observed) in [(0.08, 0.1), (0.25, 0.2), (0.29, 0.3), (0.45, 0.5), (0.59, 0.6)] {
            let moving = frame(now, observed, 0.0);
            assert!(!moving.turning);
            assert_eq!(moving.ground.scale, start.ground.scale);
            assert!((moving.ground.seconds - start.ground.seconds).abs() < 1e-10);
        }
        let turn = frame(0.61, 0.6, 0.08);
        assert!(turn.turning && turn.ground.scale > start.ground.scale);
    }

    #[test]
    fn only_a_turn_from_the_same_eye_can_reuse_a_picture() {
        let sky = crate::sky::tests::model(30.0, 0.5);
        let mut views = Views::default();
        let mut frame = |now, time, yaw, eye| {
            let camera = Projector::new(yaw, 0.0, 70.0 * DEG, 2048, 1075);
            views.controls(now, time, camera);
            views.camera(View { now, observed: now, time, camera, sky: &sky, target: None, aim: None, speed: 0.0, rover: Some((eye, 15.0)) })
        };
        let eye = V3::new(0.0, 0.0, 1.8);
        let moved = V3::new(0.12, 0.0, 1.8);
        assert!(!frame(0.0, 2.0, 0.0, eye).turning);
        let pan = frame(0.1, 2.0, 0.008, eye);
        assert!(pan.turning && pan.ground.scale == 1.0 && pan.ground.fetch);
        assert!(!frame(0.2, 2.0, 0.008, eye).turning);
        let drive = frame(0.3, 2.0, 0.008, moved);
        assert!(!drive.turning && drive.ground.scale > 1.0 && drive.ground.fetch);
        let stop = frame(0.4, 2.0, 0.008, moved);
        assert!(!stop.turning && stop.ground.scale == 1.0);
        let exact = frame(0.5, 0.0, 0.8, moved);
        assert!(exact.exact && !exact.turning && exact.ground.fetch && exact.ground.scale == 1.0);
        let drive = frame(0.6, 0.0, 0.8, eye);
        assert!(drive.exact && !drive.turning && drive.ground.fetch && drive.ground.scale == 1.0);
    }
}
