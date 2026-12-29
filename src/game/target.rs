//! The target of the cameras. C locks what lies under the cross in the middle of the picture: a place on Mars (where the
//! line of sight meets the ground of the picture), a body of the sky (the Sun, a moon, a planet, another vehicle of the game -
//! the relay orbiters from the rover, the other orbiter and the rover from an orbiter -, a named star or galaxy) or a point
//! among the stars. The camera then follows it while the vehicle moves and the sky turns, F
//! stops the following and starts it again, and K locks the next body of the sky. Only the aim follows: the field of view
//! (+ and -) and the kind of picture stay in the operator's hand, and a hand that turns the camera ends the following. The
//! target is one for every vehicle: looked at through another one (O), its camera follows the target too.

use super::*;
use crate::astro::{enu, surface_radius, Enu};
use crate::orbview::hidden_from;
use crate::sky::{craft_in_front, Craft, Projector, SkyModel, CRAFT_RADIUS_M};

/// Pixels of the screen round the cross within which C takes a body of the sky that shows as a point.
pub const PICK_PX: f64 = 12.0;

/// What the cameras follow.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Target {
    /// A body of the sky, by its name.
    Body(&'static str),
    /// A point among the stars: a direction in the inertial frame (ICRF, a unit vector).
    Stars(V3),
    /// A place on Mars: longitude and latitude (degrees) and the height of the ground there (m).
    Ground { lon: f64, lat: f64, h_m: f64 },
}

impl Target {
    /// The target in a few words, for the picture and the messages.
    pub fn label(&self) -> String {
        match *self {
            Target::Body(name) => name.to_uppercase(),
            Target::Stars(d) => {
                let minutes = (wrap360(d.y.atan2(d.x) / DEG) * 4.0 * 10.0).round() / 10.0;
                let (h, m) = ((minutes / 60.0).floor(), minutes - 60.0 * (minutes / 60.0).floor());
                format!("THE STARS AT RA {:02.0}H {:04.1}M DEC {:+.2}\u{b0}", h % 24.0, m, d.z.clamp(-1.0, 1.0).asin() / DEG)
            }
            Target::Ground { lon, lat, .. } => {
                format!("THE GROUND AT {:.4}\u{b0}{} {:.4}\u{b0}{}", lat.abs(), if lat < 0.0 { 'S' } else { 'N' }, wrap180(lon).abs(), if wrap180(lon) < 0.0 { 'W' } else { 'E' })
            }
        }
    }
}

/// Where a picture was taken from, to find what lies under its cross.
#[derive(Clone, Copy, Debug)]
pub enum Eye {
    /// The rover's camera: its place and the height of the eye (m, as the terrain's).
    Rover { lon: f64, lat: f64, z: f64 },
    /// An orbiter: where it is (body-fixed, km) and the frame of the place under it.
    Orbit { pos: V3, enu: Enu },
}

impl Eye {
    pub(super) fn dark_moons(self, sky: &SkyModel) -> impl Iterator<Item = &crate::globe::Globe> {
        use crate::bodies::Body;
        sky.globes.iter().filter(move |g| !g.lit && matches!(g.body, Body::Phobos | Body::Deimos) && match self {
            Eye::Rover { .. } => g.dir.z > 0.0,
            Eye::Orbit { pos, enu: e } => {
                let d = g.dir;
                !hidden_from(pos, (e.e * d.x + e.n * d.y + e.u * d.z).unit(), g.dist_km)
            }
        })
    }
}

impl SkyShot {
    pub(crate) fn projector(&self, w: usize, h: usize) -> Projector {
        Projector::new(self.az * DEG, self.el * DEG, self.fov * DEG, w, h).rolled(self.roll * DEG)
    }

    pub(super) fn orbit_aim(&self, img: &Image, centre_depth: Option<f64>) -> Option<(f64, f64, f64)> {
        let Eye::Orbit { pos, enu } = self.eye else { return None };
        let proj = self.projector(img.w, img.h);
        let (dir, depth) = centre_ray(&proj, img, centre_depth);
        if !depth.is_finite() { return None; }
        let (lon, lat, _) = orbit_point(pos, enu, dir, depth);
        Some((lon, lat, depth / proj.f))
    }
}

fn orbit_point(pos: V3, e: Enu, dir: V3, depth: f64) -> (f64, f64, f64) {
    let q = pos + (e.e * dir.x + e.n * dir.y + e.u * dir.z).unit() * (depth / 1000.0);
    let (lon, lat, r) = crate::orbview::lonlat(q);
    (lon, lat, r * 1000.0 - surface_radius(lat))
}

/// The exposed centre ray and its range. At a skyline or limb use the nearest visible ground pixel and its ray.
pub(super) fn centre_ray(proj: &Projector, img: &Image, centre_depth: Option<f64>) -> (V3, f64) {
    if let Some(depth) = centre_depth {
        return (proj.fwd, depth);
    }
    let px = img.centre_pixels();
    let d = |k: usize| img.depth[k] as f64;
    if px.iter().all(|&k| d(k).is_finite()) {
        return (proj.fwd, px.into_iter().map(d).sum::<f64>() * 0.25);
    }
    match px.into_iter().filter(|&k| d(k).is_finite()).min_by(|&a, &b| d(a).total_cmp(&d(b))) {
        Some(k) => (proj.dir((k % img.w) as f64 + 0.5, (k / img.w) as f64 + 0.5), d(k)),
        None => (proj.fwd, f64::INFINITY),
    }
}

/// The angle between two unit vectors (radians), precise for tiny angles too.
fn angle(a: V3, b: V3) -> f64 {
    a.cross(b).norm().atan2(a.dot(b))
}

impl Game {
    /// The target that C, K or F set last (it stays when the following ends).
    pub fn target(&self) -> Option<Target> {
        self.target
    }

    pub(crate) fn target_label(&self, t: Target) -> String {
        if self.ground_behind_mars(t) { return format!("{} (BEHIND MARS)", t.label()); }
        if !self.on_orbiter() && Some(t) == self.target {
            if let Some((idx, _)) = self.object_point {
                return self.sim.catalog.items[idx].name.to_uppercase();
            }
        }
        t.label()
    }

    /// The target the camera follows now: none when the following is off, or a hand has turned the camera since the
    /// following put it where it was.
    pub fn following(&self) -> Option<Target> {
        self.target.filter(|_| self.follow && self.aimed.is_none_or(|a| a == (self.cam.az, self.cam.el, self.cam.roll)))
    }

    /// The body of the sky that the camera follows (after K, or C on a body).
    pub fn tracking(&self) -> Option<&'static str> {
        match self.following() {
            Some(Target::Body(name)) => Some(name),
            _ => None,
        }
    }

    /// The camera stays where it is; the target is kept for F.
    pub fn stop_tracking(&mut self) {
        self.follow = false;
        self.aimed = None;
    }

    /// Takes `t` as the target and follows it from now on.
    pub(super) fn take_target(&mut self, t: Target) {
        if self.following() != Some(t) { self.aim_entered(); }
        if self.target != Some(t) { self.object_point = None; }
        self.target = Some(t);
        self.follow = true;
        self.cam.forward = None;
        self.aimed = None;
        self.dark = false;
        if let Target::Body(name) = t {
            self.cam.body = name;
        }
    }

    /// C: locks what lies under the cross in the middle of the picture as the target, and turns the camera to follow it.
    pub fn lock_target(&mut self) -> Result<Target, String> {
        let t = self.under_cross()?;
        self.take_target(t);
        self.object_point = self.camera.centre.object;
        self.mark_selection(t);
        self.follow_target();
        Ok(t)
    }

    /// F: stops the following, or turns the camera to the target and follows it again. Says what it did.
    pub fn toggle_follow(&mut self) {
        let Some(t) = self.target else {
            self.say("no target yet: C locks what is under the cross in the middle of the picture, K the next body of the sky");
            return;
        };
        if self.following().is_some() {
            self.stop_tracking();
            self.aim_entered();
            self.say(&format!("the camera stays where it is (F follows {} again)", self.target_label(t)));
            return;
        }
        self.take_target(t);
        self.follow_target();
        if self.follow {
            self.say(&format!("the camera follows {} (F stops it; + and - zoom as usual)", self.target_label(t)));
        }
    }

    /// The sky of the vehicle on show, as last placed.
    pub(super) fn sky_model(&self) -> Option<&SkyModel> {
        if self.on_orbiter() {
            return self.orbit.sky.as_ref().filter(|s| s.node == self.vehicle).map(|s| &s.model);
        }
        self.cond.as_ref().map(|c| &c.cond.model)
    }

    /// What lies under the cross in the middle of the picture on show: a body of the sky (on its disc, or a few pixels from
    /// a point), else the ground that the picture shows there, else the point of the sky.
    pub fn under_cross(&self) -> Result<Target, String> {
        let (Some(img), Some(shot)) = (self.picture.as_ref(), self.sky_shot.as_ref()) else {
            return Err("no picture yet: C locks what is under the cross in the middle of the picture".to_string());
        };
        let (w, h) = (img.w, img.h);
        let proj = shot.projector(w, h);
        let (dir, depth) = centre_ray(&proj, img, self.camera.centre.depth);
        let ground = depth.is_finite();
        let model = self.camera.exposed_sky.as_ref();
        let globe = |name: &str| model.and_then(|m| m.globes.iter().find(|g| g.name == name));
        let pick = PICK_PX * shot.fov / crate::gfx::W as f64 * DEG;
        let orbit = matches!(shot.eye, Eye::Orbit { .. });
        let stars = model.zip(self.assets.sky.as_ref())
            .filter(|_| !orbit && !ground)
            .map(|(m, sky)| m.named_bodies(&sky.catalog))
            .unwrap_or_default();
        let dark = model.into_iter().flat_map(|m| shot.eye.dark_moons(m))
            .filter(|g| g.dist_km * 1000.0 < depth)
            .map(|g| (angle(dir, g.dir) - g.angular_radius(), g.name))
            .filter(|&(edge, _)| edge <= 0.0);
        let body = shot.bodies.iter().chain(&stars)
            .filter_map(|b| {
                let off = angle(dir, b.dir.unit());
                // a vehicle is a sphere 2 m across (`sky::Craft`)
                let craft = b.range_km.map(|range_km| Craft { name: b.name, dir: b.dir, range_km });
                let r = craft.map_or_else(|| globe(b.name).map_or(0.0, |g| g.angular_radius()), |c| c.angular_radius());
                let dist_m = craft.map(|c| c.range_km * 1000.0 - CRAFT_RADIUS_M).or_else(|| globe(b.name).map(|g| g.dist_km * 1000.0));
                // with ground under the cross, only a body in front of it on whose disc the cross is: a moon of Mars or a
                // vehicle seen from orbit (from the rover the ground hides whatever is behind it)
                let in_front = |d: f64| if craft.is_some() { craft_in_front(d, depth) } else { d < depth };
                let seen = if ground { orbit && off <= r && dist_m.is_some_and(in_front) } else { off <= r + pick };
                seen.then_some((off - r, b.name))
            })
            .chain(dark)
            .min_by(|a, b| a.0.total_cmp(&b.0));
        if let Some((_, name)) = body {
            return Ok(Target::Body(name));
        }
        if !ground {
            let m = model.ok_or("no sky yet")?;
            return Ok(Target::Stars(m.to_icrf.mulv(dir).unit()));
        }
        Ok(match shot.eye {
            Eye::Rover { lon, lat, z } => {
                // the picture is drawn on a round planet: the ground it shows sinks below the straight line of sight
                let world = self.terrain.gen.world;
                let (ex, ey) = world.to_xy(lon, lat);
                let (dx, dy) = (dir.x * depth, dir.y * depth);
                let (lon, lat) = world.to_lonlat(ex + dx, ey + dy);
                Target::Ground { lon, lat, h_m: z + dir.z * depth + sag(dx.hypot(dy)) }
            }
            Eye::Orbit { pos, enu: e } => {
                let (lon, lat, h_m) = orbit_point(pos, e, dir, depth);
                Target::Ground { lon, lat, h_m }
            }
        })
    }

    /// Where the target is from the vehicle on show at its moment: the direction (east, north, up) and whether it is a moon
    /// of Mars dark in the shadow of Mars; or why the camera cannot follow it (it has set, it is behind Mars).
    pub fn target_dir(&self, t: Target) -> Result<(V3, bool), String> {
        let behind = if self.on_orbiter() { "is behind Mars" } else { "has set" };
        match t {
            Target::Body(name) => {
                let lit = self.sky_bodies().into_iter().find(|b| b.name == name).map(|b| b.dir);
                let dark = lit.is_none();
                lit.or_else(|| self.dark_moon(name)).map(|d| (d, dark)).ok_or_else(|| format!("{} {}: the camera stays where it is", name, behind))
            }
            Target::Stars(icrf) => {
                let d = self.sky_model().ok_or("no sky yet")?.to_local.mulv(icrf);
                let hidden = match self.orbiter_fix().filter(|_| self.on_orbiter()) {
                    Some(f) => {
                        let e = enu(f.lon, f.lat);
                        hidden_from(f.pos, (e.e * d.x + e.n * d.y + e.u * d.z).unit(), f64::INFINITY)
                    }
                    None => d.z <= 0.0,
                };
                if hidden {
                    return Err(format!("{} {}: the camera stays where it is", t.label(), behind));
                }
                Ok((d, false))
            }
            // The place is its longitude and latitude: that is where the imagery shows what the cross was on. Its height is
            // that of the finest ground the vehicle on show draws there now (finer data may have come since it was locked, or
            // it was locked from another vehicle), so that the camera looks at the ground the picture shows.
            Target::Ground { lon, lat, h_m } => {
                if self.on_orbiter() {
                    let f = crate::orbiter::fix(&self.assets.astro, self.view_time(), self.vehicle).ok_or("no orbit yet")?;
                    let at = |h: f64| enu(lon, lat).u * ((surface_radius(lat) + h) / 1000.0);
                    let h = self.orbit_ground_height(lon, lat, (at(h_m) - f.pos).norm() * 1000.0);
                    return Ok((enu(f.lon, f.lat).local((at(h) - f.pos).unit()), false));
                }
                let p = self.sim.view_pose();
                if let Some((idx, point)) = self.object_point.filter(|_| Some(t) == self.target) {
                    if let Some(obj) = self.sim.catalog.placed(idx, self.sim.view_time(), p.lon, p.lat) {
                        let d = self.object_vector(&obj, crate::astro::to_grid(point, -obj.heading * DEG));
                        if d.norm() >= 0.5 { return Ok((d.unit(), false)); }
                    }
                }
                let world = self.terrain.gen.world;
                let (cx, cy) = world.to_xy(p.lon, p.lat);
                let (px, py) = world.to_xy(lon, lat);
                let distance = (px - cx).hypot(py - cy);
                let h = crate::render::camera_height(&self.terrain, px, py, distance).unwrap_or(h_m);
                let rel = V3::new(px - cx, py - cy, h - (self.terrain.height(cx, cy) as f64 + self.eye_m()));
                // the camera stands on the target: it keeps looking where it looks
                if rel.norm() < 0.5 {
                    return Ok((self.cam.frame().0, false));
                }
                Ok((V3::new(rel.x, rel.y, rel.z - sag(distance)).unit(), false))
            }
        }
    }

    pub(super) fn object_offset(&self, p: &crate::objects::Placed) -> V3 {
        // Aim well inside a solid part. A thin scorch mark or parachute can cover the most ground.
        let parts = &self.sim.catalog.items[p.idx].parts;
        let [front, left, up] = parts.iter().max_by(|a, b| a.shape.inner_radius().total_cmp(&b.shape.inner_radius()))
            .map_or([0.0; 3], |part| part.shape.centre()).map(f64::from);
        crate::astro::to_grid(V3::new(-left, front, up), -p.heading * DEG)
    }

    fn object_vector(&self, p: &crate::objects::Placed, offset: V3) -> V3 {
        let pose = self.sim.view_pose();
        let world = self.terrain.gen.world;
        let (x, y) = world.to_xy(pose.lon, pose.lat);
        let (ox, oy) = world.to_xy(p.lon, p.lat);
        let (dx, dy) = (ox - x, oy - y);
        let dz = self.terrain.height(ox, oy) as f64 - self.terrain.height(x, y) as f64 - self.eye_m() - sag(dx.hypot(dy));
        V3::new(dx, dy, dz) + offset
    }

    pub(crate) fn look_at_object(&mut self, p: &crate::objects::Placed) {
        let (lon, lat) = (p.lon, p.lat);
        if self.on_orbiter() {
            let Some(f) = crate::orbiter::fix(&self.assets.astro, self.view_time(), self.vehicle) else {
                self.say("no orbit yet");
                return;
            };
            let up = enu(lon, lat).u;
            let at = up * (surface_radius(lat) / 1000.0);
            let h_m = self.orbit_ground_height(lon, lat, (at - f.pos).norm() * 1000.0);
            if (f.pos - at).dot(up) * 1000.0 <= h_m {
                self.say("the selected place is behind Mars");
                return;
            }
            self.auto.set_on(false);
            self.take_target(Target::Ground { lon, lat, h_m });
            self.follow_target();
            return;
        }

        self.aim_entered();
        self.stop_tracking();
        self.cam.forward = None;
        self.auto.set_on(false);
        let pose = self.sim.view_pose();
        if p.dist_m > CAMERA_RANGE_M {
            self.cam.az = wrap360(p.bearing - self.grid_deg(pose.lon, pose.lat));
            self.cam.el = 0.0;
            self.say("looking along the bearing, beyond camera range");
        } else {
            let d = self.object_vector(p, self.object_offset(p));
            if d.norm() > 0.0 {
                self.aim_at(d);
            }
        }
        self.dirty = true;
    }

    /// Turns the camera to the direction `d` (east, north, up). The rover's camera turns and tilts; an orbiter's turns the
    /// shortest way, so that the top of its picture stays as near where it was as it can (no spin round the nadir).
    pub(super) fn aim_at(&mut self, d: V3) {
        let d = d.unit();
        let (f0, r0, u0) = self.cam.frame();
        if self.cam.free() {
            let up = u0 - d * u0.dot(d);
            let up = if up.norm() > 1e-9 { up } else { r0.cross(d) };
            self.cam.set_frame(d, up.unit());
        } else {
            let (az, el) = az_el(d);
            self.cam.az = wrap360(az / DEG);
            self.cam.el = (el / DEG).clamp(self.cam.el_min, CameraView::EL_MAX);
        }
        // the picture is drawn again when the aim has moved by a pixel or two of it (640 of them make the field of view)
        let (f1, _, u1) = self.cam.frame();
        if angle(f0, f1) / DEG > self.cam.fov / 320.0 || angle(u0, u1) / DEG > 0.2 {
            self.dirty = true;
        }
        self.aimed = Some((self.cam.az, self.cam.el, self.cam.roll));
    }

    /// Keeps the camera on the target as the vehicle moves and the sky turns, until a hand turns the camera, F stops it, or
    /// the target sets.
    pub(super) fn follow_target(&mut self) {
        let Some(t) = self.target.filter(|_| self.follow) else { return };
        if self.orbiter_unheard() { return; }
        if self.following().is_none() {
            self.stop_tracking();
            self.say(&format!("the camera is in your hand now (F follows {} again)", self.target_label(t)));
            return;
        }
        // the sky of this very moment, not of the one made a few seconds ago
        if !matches!(t, Target::Ground { .. }) {
            self.retime_view(0.0);
        }
        match self.target_dir(t) {
            Ok((d, dark)) => {
                if dark && !self.dark {
                    self.say(&format!("{} is in the shadow of Mars: the camera follows it through", t.label()));
                }
                self.dark = dark;
                self.aim_at(d);
            }
            Err(why) => {
                self.stop_tracking();
                self.say(&why);
            }
        }
    }
}
