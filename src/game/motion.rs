use super::*;
use crate::astro::enu;
use crate::detail::{Detail, Field, Level, Motion};
use crate::sky::{Projector, SkyModel};

#[derive(Default)]
pub(super) struct Views {
    ground: Motion,
    previous_eye: Option<V3>,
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
    pub time: f64,
    pub camera: Projector,
    pub sky: &'a SkyModel,
    pub target: Option<Target>,
    pub aim: Option<(f64, f64, f64)>,
    pub speed: f64,
    pub rover: Option<(V3, f64)>,
}

impl Views {
    pub fn controls(&mut self, now: f64, time: f64, p: Projector) -> Level {
        let field = Field { centre: p.fwd, right: p.right, width: p.w as f64 / p.f, pixels: (p.w, p.h) };
        self.controls = self.manual.look(now, field, time);
        self.controls
    }

    pub fn camera(&mut self, view: View<'_>) -> Detail {
        let View { now, time, camera: p, sky, target, aim, speed, rover } = view;
        let width = p.w as f64 / p.f;
        let pixels = (p.w, p.h);
        let inertial = Field { centre: sky.to_icrf.mulv(p.fwd), right: sky.to_icrf.mulv(p.right), width, pixels };
        let stars = self.sky.look(now, inertial, time);
        let closest = sky.globes.iter().filter(|g| g.lit && g.dir.dot(p.fwd) > p.corner_angle().cos())
            .max_by(|a, b| a.dir.dot(p.fwd).total_cmp(&b.dir.dot(p.fwd)));
        let body = if let Some(g) = closest {
            let offset = V3::new(g.dir.dot(p.right), g.dir.dot(p.up), g.dir.dot(p.fwd));
            let field = Field { centre: offset, ..inertial };
            self.body.look(now, field, time)
        } else {
            self.body = Motion::default();
            stars
        };
        let ground = if let Some((eye, depth)) = rover {
            // Moving across the line of sight pans the view. Moving along it changes scale. An improved
            // depth reading alone is neither, even when the previous image showed a distant ridge.
            let delta = (eye - self.previous_eye.replace(eye).unwrap_or(eye)) * (1.0 / depth);
            let along = delta.dot(p.fwd);
            let field = Field { centre: p.fwd, right: p.right, width, pixels };
            self.ground.displaced(now, field, speed / depth, time, delta - p.fwd * along, along.abs() * 0.5 * width)
        } else if let Some((lon, lat, fp)) = aim {
            let (lon, lat, speed) = match target {
                Some(Target::Ground { lon, lat, .. }) => (lon, lat, 0.0),
                _ => (lon, lat, speed),
            };
            let field = Field { centre: enu(lon, lat).u * R_MARS, right: p.right, width: fp * p.w as f64, pixels };
            if speed == 0.0 { self.ground.look(now, field, time) } else { self.ground.sample(now, field, speed, time) }
        } else {
            self.ground = Motion::default();
            stars
        };
        // The controls are sampled at display cadence, including during a long exposure.
        let control = if time == 0.0 { Level::default() } else { self.controls };
        self.detail = Detail {
            exact: time == 0.0,
            ground: if matches!(target, Some(Target::Ground { .. })) { ground } else { ground.combine(control) },
            sky: if target.is_some() { stars } else { stars.combine(control) },
            body: if matches!(target, Some(Target::Body(_))) { body } else { body.combine(control) },
            ..Detail::default()
        };
        self.detail
    }
}

impl Game {
    pub(crate) fn map_detail(&mut self, view: &mut crate::mapview::Geom, prefs: &Prefs) {
        let follows = self.map.centre.is_none() && !self.map.is_global();
        let speed = if !follows || self.paused {
            0.0
        } else if self.on_orbiter() {
            crate::orbiter::fix(&self.assets.astro, self.view_time(), self.vehicle).map_or(0.0, |f| f.speed_kms * 1000.0)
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
            let mut level = if self.on_orbiter() && follows {
                self.views.map.sample(self.real_t, field, speed, time)
            } else {
                self.views.map.displaced(self.real_t, field, speed, time, V3::default(), 0.0)
            };
            if follows && !self.on_orbiter() && level.fetch { level.scale = 1.0; }
            self.views.map_level = level;
            self.views.map_sample = sample;
        }
        self.map.travel_px = speed / view.m_per_px();
        view.filter_width = self.views.map_level.scale;
        self.want_map_detail(view);
    }

    pub(super) fn rover_range(&self, p: &Projector) -> f64 {
        let eye = self.eye_m();
        self.picture.as_ref().and_then(|i| i.depth.get(i.w * (i.h / 2) + i.w / 2))
            .copied().filter(|d| d.is_finite() && *d > 0.0).map(f64::from)
            .unwrap_or_else(|| eye / (-p.fwd.z).max(0.01)).max(0.01)
    }
}
