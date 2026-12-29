//! The Martian sky: dust-scattered daylight with its blue sunset aureole, twilight, the Sun, Phobos and Deimos,
//! planets, stars, the Milky Way and clouds. Radiance is scene-referred (cd/m^2), so night pictures need a long
//! exposure and show stars exactly as faint as that exposure allows.

use crate::astro::{surface_radius, Enu, Snapshot};
use crate::bodies::{Band, Body, Library};
use crate::env::{CloudKind, Clouds, Env, Site, SkyState, SOLAR_CONST};
use crate::globe::{self, Globe, Look};
use crate::stars::{MilkyWay, Named, StarCatalog};
use crate::util::*;
use std::f64::consts::{FRAC_PI_2, PI};

pub type Rgb = [f32; 3];

pub(crate) const LM_PER_W: f64 = 93.0;
/// Illuminance of a magnitude 0 star, lux.
const LUX_MAG0: f64 = 2.54e-6;
const SUN_RADIUS_KM: f64 = 695_700.0;
/// Peak surface brightness of the Milky Way (cd/m^2) for a map value of 1.
const MW_PEAK: f32 = 9e-4;
/// Pixel spread of a star image (sigma, pixels).
const STAR_SIGMA: f64 = 0.75;

/// Colour with luminance 1.
pub fn tint(r: f32, g: f32, b: f32) -> Rgb {
    let y = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    [r / y, g / y, b / y]
}

pub fn mix3(a: Rgb, b: Rgb, t: f32) -> Rgb {
    [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t]
}

/// A camera is rectilinear, like a pinhole (straight lines stay straight), up to this half field of view: a picture 110
/// degrees wide. A wider lens keeps the middle as it is and bends the rest, so that the edge is stretched no more than
/// the edge of that picture is.
const RECTILINEAR_HALF_FOV: f64 = 55.0 * PI / 180.0;

/// Camera looking along `fwd` (east, north, up). Up to 110 degrees wide it is a pinhole; wider it is a lens
/// `r = f/s * tan(s * theta)` (`theta` the angle from the axis, `r` the distance from the middle of the picture), which is
/// the pinhole's own `f * tan(theta)` where `s` is 1. A lens shows even a picture 180 degrees wide.
#[derive(Clone, Copy, Debug)]
pub struct Projector {
    pub fwd: V3,
    pub(crate) detail: crate::detail::Detail,
    pub right: V3,
    pub up: V3,
    /// Focal length in pixels at the middle of the picture.
    pub f: f64,
    /// 1 for a pinhole; below 1 the outer part of the picture is compressed.
    pub s: f64,
    pub cx: f64,
    pub cy: f64,
    pub w: usize,
    pub h: usize,
}

impl Projector {
    /// `yaw` clockwise from north, `pitch` upwards, `fov_h` the horizontal field of view (radians).
    pub fn new(yaw: f64, pitch: f64, fov_h: f64, w: usize, h: usize) -> Projector {
        let (sy, cyaw) = yaw.sin_cos();
        let (sp, cp) = pitch.sin_cos();
        let fwd = V3::new(sy * cp, cyaw * cp, sp);
        let right = V3::new(cyaw, -sy, 0.0);
        let up = right.cross(fwd);
        let half = fov_h * 0.5;
        let (s, f) = if half <= RECTILINEAR_HALF_FOV * (1.0 + 1e-9) {
            (1.0, (w as f64 * 0.5) / half.tan())
        } else {
            let s = RECTILINEAR_HALF_FOV / half;
            (s, s * (w as f64 * 0.5) / RECTILINEAR_HALF_FOV.tan())
        };
        Projector { detail: Default::default(), fwd, right, up, f, s, cx: w as f64 * 0.5, cy: h as f64 * 0.5, w, h }
    }

    /// The same camera turned about its line of sight by `roll` (radians): the picture turns clockwise by as much.
    pub fn rolled(mut self, roll: f64) -> Projector {
        if roll != 0.0 {
            let (s, c) = roll.sin_cos();
            let (r, u) = (self.right, self.up);
            self.right = r * c + u * s;
            self.up = u * c - r * s;
        }
        self
    }

    /// Unit direction through the pixel position (px, py), pixel centres at +0.5.
    pub fn dir(&self, px: f64, py: f64) -> V3 {
        let (x, y) = (px - self.cx, py - self.cy);
        if self.s == 1.0 {
            return (self.fwd + self.right * (x / self.f) - self.up * (y / self.f)).unit();
        }
        let r = x.hypot(y);
        if r < 1e-12 {
            return self.fwd;
        }
        let (st, ct) = ((r * self.s / self.f).atan() / self.s).sin_cos();
        (self.fwd * ct + (self.right * (x / r) - self.up * (y / r)) * st).unit()
    }

    /// Where a direction falls in the picture (which may be outside it); None for a direction the camera cannot show at all:
    /// behind a pinhole, or beyond what the lens reaches.
    pub fn project(&self, d: V3) -> Option<(f64, f64)> {
        let z = d.dot(self.fwd);
        if self.s == 1.0 {
            if z <= 1e-6 {
                return None;
            }
            return Some((self.cx + self.f * d.dot(self.right) / z, self.cy - self.f * d.dot(self.up) / z));
        }
        let (a, b) = (d.dot(self.right), d.dot(self.up));
        let sin_t = a.hypot(b);
        let st = sin_t.atan2(z) * self.s;
        if st >= FRAC_PI_2 - 1e-6 {
            return None;
        }
        if sin_t < 1e-12 {
            return Some((self.cx, self.cy));
        }
        let k = self.f / self.s * st.tan() / sin_t;
        Some((self.cx + k * a, self.cy - k * b))
    }

    /// The smallest angle (radians) that a pixel at the position (px, py) spans, across or along the line from the middle
    /// of the picture: `1 / f` in the middle, less towards the edges, where the lens (and the pinhole) squeezes more sky
    /// into a pixel.
    pub fn footprint(&self, px: f64, py: f64) -> f64 {
        let (x, y) = (px - self.cx, py - self.cy);
        if self.s >= 0.5 {
            // Along / across = sinc(2*s*theta) / sinc(theta) <= 1 over the supported lenses.
            let (dx, dy) = (self.s * x, self.s * y);
            return self.f / (self.f * self.f + dx * dx + dy * dy);
        }
        let r = (x * x + y * y).sqrt();
        let st = (r * self.s / self.f).atan();
        let theta = st / self.s;
        let along = st.cos().powi(2) / self.f;
        let across = if r < 1e-9 { 1.0 / self.f } else { theta.sin() / r };
        along.min(across)
    }

    fn sky_transition(&self, axis: V3, pixel: f64) -> Option<(V3, f32, f32)> {
        let limit = pixel * self.f / self.detail.sky.scale;
        if limit * 0.875 >= 1.0 { return None; }
        // A pixel spans cos²(s * theta) / f. Extend the fade past the axis as the centre zooms in.
        let cosine = |x: f64| {
            let c = x.sqrt();
            if c > 1.0 { (c.acosh() / self.s).cosh() } else { (c.acos() / self.s).cos() }
        };
        Some((axis, cosine(limit) as f32, cosine(limit * 0.875) as f32))
    }

    /// The angle from the axis to the corners of the picture, the widest the picture reaches.
    pub fn corner_angle(&self) -> f64 {
        let r = (self.w as f64 * 0.5).hypot(self.h as f64 * 0.5);
        (r * self.s / self.f).atan() / self.s
    }
}

/// A body that shows a visible disc (Phobos, Deimos).
#[derive(Clone, Copy, Debug)]
pub struct Disc {
    pub name: &'static str,
    pub dir: V3,
    pub radius: f64,
    pub albedo: f32,
    /// Apparent magnitude, phase included.
    pub mag: f32,
    /// False while the body is inside the shadow of Mars.
    pub lit: bool,
}

/// A star-like body (planets, the Earth and its Moon).
#[derive(Clone, Debug)]
pub struct Point {
    pub name: &'static str,
    pub dir: V3,
    pub mag: f32,
    pub rgb: Rgb,
}

/// Something to look for in the sky: its name, where it is (east, north, up) and its apparent magnitude; and how far it is
/// (km) when it is one of the vehicles of the game.
#[derive(Clone, Debug)]
pub struct SkyBody {
    pub name: &'static str,
    pub dir: V3,
    pub mag: f32,
    pub range_km: Option<f64>,
}

/// One of the vehicles of the game (the rover, the two relay orbiters) as another one sees it: a black sphere of
/// `CRAFT_RADIUS_M` (no light of its own, none of the Sun's sent back) where it is (east, north, up) and how far (km).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Craft {
    pub name: &'static str,
    pub dir: V3,
    pub range_km: f64,
}

/// The radius of the spheres the vehicles are drawn as (m): 2 m across.
pub const CRAFT_RADIUS_M: f64 = 1.0;

impl Craft {
    /// The half-angle it is seen under (radians).
    pub fn angular_radius(&self) -> f64 {
        (CRAFT_RADIUS_M / (self.range_km * 1000.0)).min(1.0).asin()
    }

    fn body(&self) -> SkyBody {
        SkyBody { name: self.name, dir: self.dir, mag: f32::INFINITY, range_km: Some(self.range_km) }
    }
}

/// Whether a vehicle whose sphere is met `near_m` away is in front of what a picture shows there `far_m` away (metres,
/// infinite for the sky). The depths of a picture are kept to some 7 figures, a few metres from a high orbit: the rover that
/// stands on the ground is not lost under it.
pub fn craft_in_front(near_m: f64, far_m: f64) -> bool {
    near_m < far_m + far_m * 4e-7
}

pub use crate::comms::{RELAY2_NAME, RELAY_NAME, ROVER_NAME};
/// Display level (linear, before the tone curve) that the sky opposite the Sun is exposed to at most.
const SKY_DISPLAY_LEVEL: f32 = 0.45;

#[derive(Clone)]
pub struct SkyModel {
    /// Unit vector towards the Sun (east, north, up).
    pub sun: V3,
    pub sun_el: f32,
    pub sun_radius: f32,
    pub tau: f32,
    /// Illuminance on level ground: total, direct (horizontal), direct at normal incidence, diffuse.
    pub lux_total: f32,
    pub e_dir_h: f32,
    pub e_dir_n: f32,
    pub e_dif: f32,
    /// Solar illuminance outside the atmosphere at this distance from the Sun.
    pub e_top: f32,
    pub dir_col: Rgb,
    pub dif_col: Rgb,
    pub aur_col: Rgb,
    pub discs: Vec<Disc>,
    pub points: Vec<Point>,
    /// The Sun, Phobos and Deimos, the planets and the large moons as bodies with a face: where they are, how they are turned
    /// and lit, for the pictures that magnify them into discs.
    pub globes: Vec<Globe>,
    /// East/north/up -> inertial (ICRF) and back.
    pub to_icrf: M3,
    pub to_local: M3,
    pub clouds: Clouds,
    pub cloud_seed: u32,
    g: f32,
    shape_norm: f32,
    aur_amp: f32,
    ambient_lux: f32,
    /// Sun elevation at cloud height (radians), to light high clouds after sunset.
    cloud_sun_el: f32,
    /// The views see no air (`without_air`): no haze, glow or clouds in the pictures of the rover and the orbiters.
    pub clear: bool,
}

fn shape(e: f32) -> f32 {
    0.75 + (-e / 0.314).exp()
}

/// Where the bodies of the sky are, as seen from a place, and how the sky is turned: the part of the model that the passing
/// of a few seconds changes.
struct Geometry {
    sun: V3,
    sun_radius: f32,
    discs: Vec<Disc>,
    points: Vec<Point>,
    globes: Vec<Globe>,
    /// East/north/up from the inertial frame (ICRF).
    to_local: M3,
}

fn geometry(site: &Site, snap: &Snapshot, enu: &Enu, sun_up: bool) -> Geometry {
    let rover_km = (surface_radius(site.lat) + site.alt_m) / 1000.0;
    let rover_icrf = snap.frame.m.transpose().mulv(enu.u * rover_km);
    let topo = |v: V3| -> (V3, f64) {
        let t = v - rover_icrf;
        (snap.local_dir(t, enu), t.norm())
    };
    let sun_vec = snap.sun - rover_icrf;
    let sun = snap.local_dir(sun_vec, enu);
    let sun_radius = (SUN_RADIUS_KM / sun_vec.norm()).atan() as f32;

    let mut discs = Vec::new();
    for b in [&snap.phobos, &snap.deimos] {
        let (dir, dist) = topo(b.vec);
        let albedo: f64 = if b.id == crate::astro::BODY_PHOBOS { 0.071 } else { 0.068 };
        // as the rover sees the moon: its range and phase angle, not those at the centre of Mars (Phobos overhead is 3 400 km closer)
        let phase = (snap.sun - b.vec).unit().dot((rover_icrf - b.vec).unit()).clamp(-1.0, 1.0).acos() / DEG;
        discs.push(Disc {
            name: b.name,
            dir,
            radius: (b.radius_km / dist).atan(),
            albedo: albedo as f32,
            mag: crate::astro::diffuse_mag(snap.sun.norm() / AU_KM, albedo, b.radius_km, dist, phase) as f32,
            lit: !snap.in_mars_shadow(b),
        });
    }
    let mut points = Vec::new();
    for b in &snap.planets {
        let (dir, _) = topo(b.vec);
        let rgb = match b.id {
            399 => tint(0.80, 0.90, 1.0),
            301 => tint(1.0, 0.98, 0.92),
            199 => tint(0.9, 0.85, 0.8),
            299 => tint(1.0, 0.96, 0.85),
            5 => tint(1.0, 0.93, 0.80),
            7 => tint(0.75, 0.92, 0.95),
            8 => tint(0.65, 0.78, 1.0),
            crate::astro::BODY_IO => tint(1.0, 0.90, 0.62),
            crate::astro::BODY_TITAN => tint(1.0, 0.80, 0.55),
            crate::astro::BODY_EUROPA | crate::astro::BODY_GANYMEDE | crate::astro::BODY_CALLISTO => tint(1.0, 0.97, 0.92),
            id => match crate::astro::SMALL_BODIES.iter().find(|s| s.0 == id) {
                Some(s) => tint(s.4[0], s.4[1], s.4[2]),
                None => tint(1.0, 0.90, 0.70),
            },
        };
        points.push(Point { name: b.name, dir, mag: b.mag, rgb });
    }

    let to_local = M3([[enu.e.x, enu.e.y, enu.e.z], [enu.n.x, enu.n.y, enu.n.z], [enu.u.x, enu.u.y, enu.u.z]]).mul(&snap.frame.m);
    let from_local = to_local.transpose();
    let mut globes = Vec::new();
    let mut add = |body: Body, dir: V3, dist_km: f64, sun_from_body: V3, lux: f64, lit: bool| {
        // a body is seen turned as it was when its light left it: Earth some 3 to 22 minutes earlier, 1 to 5 degrees of its turn
        let seen = snap.et - dist_km / C_KM_S;
        globes.push(Globe {
            body,
            name: body.name(),
            dir,
            dist_km,
            to_body: body.rotation(seen).mul(&from_local),
            sun: sun_from_body,
            pole: to_local.mulv(body.pole(seen)),
            lux,
            lit,
        });
    };
    add(Body::Sun, sun, sun_vec.norm(), sun, 0.0, sun_up);
    for (b, lit) in [(&snap.phobos, !snap.in_mars_shadow(&snap.phobos)), (&snap.deimos, !snap.in_mars_shadow(&snap.deimos))].into_iter().chain(snap.planets.iter().map(|b| (b, true))) {
        let Some(body) = Body::from_name(b.name) else { continue };
        let (dir, dist) = topo(b.vec);
        let from_sun = snap.sun - b.vec;
        let r_au = from_sun.norm() / AU_KM;
        add(body, dir, dist, snap.local_dir(from_sun, enu), SOLAR_CONST * LM_PER_W / (r_au * r_au), lit);
    }
    Geometry { sun, sun_radius, discs, points, globes, to_local }
}

// Only local rays depend solely on the projection and its ground mask. Survey coverage,
// sky rotation and the requested pixel size still follow each exposure.
#[derive(Default)]
pub(crate) struct SkyGrid(std::sync::OnceLock<Box<[(V3, f64)]>>);

impl SkyGrid {
    const STEP: usize = 24;

    pub(crate) fn max_bytes((w, h): (usize, usize)) -> usize {
        (w.div_ceil(Self::STEP) + 1) * (h.div_ceil(Self::STEP) + 1) * std::mem::size_of::<(V3, f64)>()
    }

    fn rays(&self, proj: &Projector, visible: impl Fn(usize, usize) -> bool + Sync) -> &[(V3, f64)] {
        self.0.get_or_init(|| {
            use rayon::prelude::*;
            let cells = crate::skymaps::grid(proj.w, proj.h, Self::STEP, |x, y| (x, y));
            let half = Self::STEP / 2;
            let nearby = |x: f64, y: f64| {
                let (i, j) = (x as usize, y as usize);
                if visible(i, j) { return Some((x, y)); }
                for b in j.saturating_sub(half)..(j + half + 1).min(proj.h) {
                    for a in i.saturating_sub(half)..(i + half + 1).min(proj.w) {
                        if visible(a, b) { return Some((a as f64 + 0.5, b as f64 + 0.5)); }
                    }
                }
                None
            };
            cells.par_iter().with_min_len(32).filter_map(|&(x, y)| {
                let (x, y) = nearby(x, y)?;
                Some((proj.dir(x, y), proj.footprint(x, y).max(1e-12)))
            }).collect()
        })
    }
}

impl SkyModel {
    pub fn new(site: &Site, sky: &SkyState, env: &Env, snap: &Snapshot, enu: &Enu, seed: u32) -> SkyModel {
        let mu = sky.sun_el.sin().max(0.0);
        let tau = env.tau as f64;
        let ceff = env.clouds.effective_tau() as f64;
        let s_au = SOLAR_CONST / (sky.sun_au * sky.sun_au);
        let e_top = s_au * LM_PER_W;
        let mu_c = mu.max(0.04);
        let clear_h = if mu > 0.0 { e_top * mu * (-tau * 0.40 / mu_c).exp() } else { 0.0 };
        let lux_total = env.lux as f64;
        // dust scatters a good part of the light: the diffuse share is at least a fifth at tau 0.5, and clouds add to it;
        // the gas itself adds a little that thins out with the pressure (the sky of a summit is dark, that of a basin is not)
        let thin = (env.pressure_pa as f64 / crate::env::P_DATUM).clamp(0.05, 2.5).powf(0.7);
        let dif_min = if mu > 0.0 { 0.10 * thin + 0.32 * (1.0 - (-tau / 1.1).exp()) } else { 1.0 };
        let dif_min = 1.0 - (1.0 - dif_min) * (-0.8 * ceff).exp();
        let e_dir_h = (clear_h * (-ceff).exp()).min(lux_total * (1.0 - dif_min));
        let e_dif = (lux_total - e_dir_h).max(0.0);
        let e_dir_n = if mu > 0.0 { e_dir_h / mu.max(0.02) } else { 0.0 };

        let el = sky.sun_el as f32;
        let eld = el.to_degrees();
        let t_day = smoothstep(-2.0, 15.0, eld);
        let col_day = tint(1.0, 0.74, 0.50);
        let col_low = tint(1.0, 0.60, 0.38);
        let col_tw = tint(0.50, 0.60, 1.0);
        // the gases of the extreme mode turn the sky redder or bluer (`Env::sky_tint`)
        let k = env.sky_tint.clamp(-1.0, 1.0);
        let gas = |c: Rgb| [c[0] * (1.0 + 0.3 * k), c[1] * (1.0 - 0.06 * k.abs()), c[2] * (1.0 - 0.3 * k)];
        let dif_col = gas(mix3(col_tw, mix3(col_low, col_day, t_day), smoothstep(-6.0, 0.0, eld)));
        let dir_col = mix3(tint(1.0, 0.55, 0.26), tint(1.0, 0.93, 0.84), smoothstep(0.0, 30.0, eld));
        let aur_col = gas(mix3(tint(0.40, 0.58, 1.0), tint(1.0, 0.90, 0.76), smoothstep(6.0, 45.0, eld)));

        // cos-weighted mean of the hemisphere shape, so that the diffuse illuminance is honoured
        let mut acc = 0.0f32;
        let n = 64;
        for i in 0..n {
            let e = (i as f32 + 0.5) / n as f32 * std::f32::consts::FRAC_PI_2;
            acc += shape(e) * e.sin() * e.cos();
        }
        let shape_norm = 2.0 * acc * std::f32::consts::FRAC_PI_2 / n as f32;

        let Geometry { sun, sun_radius, discs, points, globes, to_local: m } = geometry(site, snap, enu, e_dir_n > 0.0);

        let cloud_h = env.clouds.base_m.max(1.0) as f64;
        let dip = (crate::astro::MARS_A / (crate::astro::MARS_A + cloud_h)).acos();
        let g = 0.80 - 0.04 * (tau.min(3.0) as f32);
        // moonlight is a point source: it hardly brightens the sky, unlike the diffuse glow of twilight and daylight
        let moon = (sky.moon_lux * (-ceff * 0.6).exp()).min(e_dif);
        let sun_dif = (e_dif - moon) as f32;
        let ambient_lux = sun_dif * (0.3 + 0.7 * smoothstep(0.01, 1.0, sun_dif)) + 0.02 * moon as f32;
        let aur_amp = 0.5 * ambient_lux / (sky.sun_el.sin().max(0.15) as f32) * (-ceff as f32).exp();
        SkyModel {
            sun,
            sun_el: el,
            sun_radius,
            tau: env.tau,
            lux_total: lux_total as f32,
            e_dir_h: e_dir_h as f32,
            e_dir_n: e_dir_n as f32,
            e_dif: e_dif as f32,
            e_top: e_top as f32,
            dir_col,
            dif_col,
            aur_col,
            discs,
            points,
            globes,
            to_icrf: m.transpose(),
            to_local: m,
            clouds: env.clouds,
            cloud_seed: seed,
            g,
            shape_norm,
            aur_amp,
            ambient_lux,
            cloud_sun_el: (sky.sun_el + dip) as f32,
            clear: false,
        }
    }

    /// The sky of open space at `site`, a place high above the air (`site.alt_m` its height, as an orbiter's): black, without
    /// dust or clouds, the Sun at its full strength unless the place is in the shadow of Mars (`sunlit`), and the bodies where
    /// they are seen from there.
    pub fn space(site: &Site, snap: &Snapshot, enu: &Enu, sunlit: bool, seed: u32) -> SkyModel {
        let s_au = snap.sun.norm() / AU_KM;
        let e_top = SOLAR_CONST / (s_au * s_au) * LM_PER_W;
        let e_dir_n = if sunlit { e_top } else { 0.0 };
        let Geometry { sun, sun_radius, discs, points, globes, to_local: m } = geometry(site, snap, enu, sunlit);
        let el = sun.z.clamp(-1.0, 1.0).asin() as f32;
        let white = tint(1.0, 0.97, 0.93);
        SkyModel {
            sun,
            sun_el: el,
            sun_radius,
            tau: 0.0,
            lux_total: e_dir_n as f32,
            e_dir_h: (e_dir_n * sun.z.max(0.0)) as f32,
            e_dir_n: e_dir_n as f32,
            e_dif: 0.0,
            e_top: e_top as f32,
            dir_col: white,
            dif_col: [0.0; 3],
            aur_col: [0.0; 3],
            discs,
            points,
            globes,
            to_icrf: m.transpose(),
            to_local: m,
            clouds: Clouds::default(),
            cloud_seed: seed,
            g: 0.8,
            shape_norm: 1.0,
            aur_amp: 0.0,
            ambient_lux: 0.0,
            cloud_sun_el: el,
            clear: false,
        }
    }

    /// The same sky for views that see no air (the setting of `--allow-params-edit`, `Prefs::no_air`): the sky glow that
    /// hides the stars by day, the dimming of the bodies of the sky by the dust and the clouds are gone, and the pictures
    /// leave out the haze over distant ground and the glow over the limb (`clear`). The light that reaches the ground is the
    /// one the weather lets through, as it is with the air: the ground is lit as before.
    pub fn without_air(&self) -> SkyModel {
        SkyModel { tau: 0.0, ambient_lux: 0.0, aur_amp: 0.0, clouds: Clouds::default(), clear: true, ..self.clone() }
    }

    /// Mean level of a surface-referred scene: what an auto-exposure meter would see (cd/m^2).
    pub fn meter(&self) -> f32 {
        (self.lux_total.max(1e-5) * 0.22 / std::f32::consts::PI).max(2e-6)
    }

    /// The exposure gain at which the sky half way up, opposite the Sun, shows at a bright-sky display level (0.25 is
    /// mid-grey). A meter that looks at the ground asks for far more when the sky is several times brighter than the
    /// ground (a low Sun, a dust storm), which would blow the whole sky out.
    pub fn sky_exposure(&self) -> f32 {
        let (az, el) = (self.sun.x.atan2(self.sun.y) + PI, 45f64.to_radians());
        let r = self.radiance(V3::new(az.sin() * el.cos(), az.cos() * el.cos(), el.sin()));
        SKY_DISPLAY_LEVEL / (0.2126 * r[0] + 0.7152 * r[1] + 0.0722 * r[2]).max(1e-9)
    }

    /// Brightest clear-sky radiance (cd/m^2) overhead and towards and away from the Sun: what a low-light camera must not blow out.
    pub fn peak_radiance(&self) -> f32 {
        let az = self.sun.x.atan2(self.sun.y);
        let mut peak = 0.0f32;
        for turn in [0.0, PI] {
            for el in [10.0f64, 45.0, 90.0] {
                let (a, e) = (az + turn, el.to_radians());
                let r = self.radiance(V3::new(a.sin() * e.cos(), a.cos() * e.cos(), e.sin()));
                peak = peak.max(0.2126 * r[0] + 0.7152 * r[1] + 0.0722 * r[2]);
            }
        }
        peak
    }

    /// Clear-sky radiance (cd/m^2, linear RGB) towards a unit direction (east, north, up).
    pub fn radiance(&self, d: V3) -> Rgb {
        if self.ambient_lux == 0.0 && self.aur_amp == 0.0 { return [0.0; 3]; }
        let e = (d.z.clamp(-1.0, 1.0).asin() as f32).max(0.0);
        let amb = self.ambient_lux / std::f32::consts::PI * shape(e) / self.shape_norm;
        let cs = d.dot(self.sun) as f32;
        let denom = (1.0 + self.g * self.g - 2.0 * self.g * cs).max(1e-4);
        let p = (1.0 - self.g * self.g) / (4.0 * std::f32::consts::PI * denom.powf(1.5));
        let aur = self.aur_amp * p;
        [
            self.dif_col[0] * amb + self.aur_col[0] * aur,
            self.dif_col[1] * amb + self.aur_col[1] * aur,
            self.dif_col[2] * amb + self.aur_col[2] * aur,
        ]
    }

    pub(crate) fn ground_light(&self) -> (V3, [f32; 9], [Rgb; 3]) {
        (self.sun, [self.sun_el, self.e_dir_n, self.e_dif, self.lux_total, self.g, self.shape_norm, self.aur_amp, self.ambient_lux, self.tau],
            [self.dir_col, self.dif_col, self.aur_col])
    }

    /// Direct sunlight per channel (lux, normal incidence) and diffuse light on a level surface per channel.
    pub fn sun_light(&self) -> Rgb {
        [self.e_dir_n * self.dir_col[0], self.e_dir_n * self.dir_col[1], self.e_dir_n * self.dir_col[2]]
    }

    pub fn sky_light(&self) -> Rgb {
        [self.e_dif * self.dif_col[0], self.e_dif * self.dif_col[1], self.e_dif * self.dif_col[2]]
    }

    /// Greatest magnitude that still lights a pixel visibly for a given exposure gain and focal length (pixels).
    pub fn star_limit(&self, gain: f32, f: f64) -> f32 {
        let need = 0.12 / (gain.max(1e-9) as f64 * f * f * 0.283);
        ((-2.5 * (need / LUX_MAG0).log10()) as f32).clamp(-3.0, 10.0)
    }

    /// Fraction of the light of something beyond the atmosphere that dust lets through towards a direction whose
    /// vertical component is `z` (the sine of its elevation).
    pub fn extinction(&self, z: f64) -> f64 {
        if self.tau == 0.0 { return 1.0; }
        (-(self.tau as f64) / z.max(0.05)).exp()
    }

    /// Milky Way radiance towards a local direction.
    pub fn milky_way(&self, mw: &MilkyWay, d: V3) -> Rgb {
        self.milky_way_in(mw, None, d)
    }

    /// The radiance of the sky behind the stars towards a local direction, from the most detailed map of `view` that is
    /// there (`skymaps`), else from the game's Milky Way picture.
    pub fn milky_way_in(&self, mw: &MilkyWay, view: Option<&crate::skymaps::View>, d: V3) -> Rgb {
        let icrf = self.to_icrf.mulv(d);
        let k = MW_PEAK * self.extinction(d.z) as f32;
        let base = || {
            let c = mw.sample(icrf);
            [c[0] * k, c[1] * k * 0.95, c[2] * k * 0.9]
        };
        let Some(view) = view else { return base() };
        let weight = view.wide.map_or(1.0, |(axis, start, end)| smoothstep(start, end, axis.dot(icrf) as f32));
        let coarse = || view.coarser(icrf).map_or_else(base, |c| c.map(|v| v * k));
        if weight == 0.0 { return coarse(); }
        let Some((c, _)) = view.sample(icrf) else { return base() };
        let fine = c.map(|v| v * k);
        if weight < 1.0 { mix3(coarse(), fine, weight) } else { fine }
    }

    pub(crate) fn add_survey(&self, buf: &mut [Rgb], mw: &MilkyWay, view: Option<&crate::skymaps::View>, ray: impl Fn(usize) -> Option<V3> + Sync) {
        use rayon::prelude::*;
        buf.par_iter_mut().enumerate().for_each(|(i, pixel)| {
            let Some(d) = ray(i) else { return };
            let m = self.milky_way_in(mw, view, d);
            for c in 0..3 {
                pixel[c] += m[c];
            }
        });
    }

    /// The brightness temperature (K) of the sky at 12 micrometres towards a local direction, from the WISE W3 maps of
    /// `view` (`skymaps`); None where they are not here.
    pub fn infrared_kelvin(&self, view: Option<&crate::skymaps::View>, d: V3) -> Option<f32> {
        view?.sample(self.to_icrf.mulv(d)).map(|(c, _)| crate::skymaps::wise_kelvin(c[0]))
    }

    /// The temperature (K) of the radio sky towards a local direction: the 408 MHz sky of Haslam with the radio sources
    /// of NVSS and SUMSS on it (`skymaps`); None where the maps of `view` are not here.
    pub fn radio_kelvin(&self, view: Option<&crate::skymaps::View>, d: V3) -> Option<f32> {
        view?.sample(self.to_icrf.mulv(d)).map(|(c, _)| c[0].max(0.0))
    }

    /// The views of the detailed maps of the sky (`skymaps`) that a picture of the projection `proj` needs in the bands
    /// `bands`: none when the Milky Way picture has no maps. The stars of `stars` are drawn by the game, not taken from the maps.
    pub fn sky_views<'m>(&self, mw: Option<&'m MilkyWay>, stars: Option<&crate::stars::StarCatalog>, proj: &Projector, bands: &[crate::skymaps::SkyBand]) -> Vec<(crate::skymaps::SkyBand, crate::skymaps::View<'m>)> {
        self.sky_views_where(mw, stars, proj, bands, &SkyGrid::default(), |_, _| true)
    }

    pub(crate) fn sky_views_where<'m>(&self, mw: Option<&'m MilkyWay>, stars: Option<&crate::stars::StarCatalog>, proj: &Projector,
        bands: &[crate::skymaps::SkyBand], grid: &SkyGrid, visible: impl Fn(usize, usize) -> bool + Sync) -> Vec<(crate::skymaps::SkyBand, crate::skymaps::View<'m>)> {
        let Some(maps) = mw.and_then(|m| m.maps.as_deref()) else { return Vec::new() };
        maps.keep_frame_bands(bands, proj.detail.sky_epoch);
        if bands.is_empty() { return Vec::new(); }
        let (dirs, footprints): (Vec<V3>, Vec<f64>) = grid.rays(proj, visible).iter().map(|&(dir, px)| {
            (self.to_icrf.mulv(dir), px * proj.detail.sky.scale)
        }).unzip();
        if dirs.is_empty() {
            maps.keep_frame_bands(&[], proj.detail.sky_epoch);
            return Vec::new();
        }
        let mut out: Vec<(crate::skymaps::SkyBand, crate::skymaps::View<'m>)> = Vec::new();
        for &b in bands {
            if out.iter().all(|(o, _)| *o != b) {
                let mut view = maps.view_moving(b, &footprints, &dirs, stars.map_or(&[][..], |c| &c.stars), proj.detail.sky.fetch, proj.detail.sky_epoch);
                if b == crate::skymaps::SkyBand::Visible {
                    view.wide = view.transition_pixel().and_then(|pixel| proj.sky_transition(self.to_icrf.mulv(proj.fwd), pixel));
                }
                out.push((b, view));
            }
        }
        out
    }

    /// Adds stars, planets, Phobos, Deimos and the Sun to a linear radiance buffer.
    pub fn draw_bodies(&self, buf: &mut [Rgb], proj: &Projector, cat: Option<&StarCatalog>, gain: f32, mag_cap: f32) {
        self.draw_bodies_with(buf, proj, cat, gain, mag_cap, &[]);
    }

    /// As `draw_bodies`, but the bodies in `resolved` (see `resolved`) are left out: they are painted as the discs they are
    /// by `paint_globes`.
    pub fn draw_bodies_with(&self, buf: &mut [Rgb], proj: &Projector, cat: Option<&StarCatalog>, gain: f32, mag_cap: f32, resolved: &[&Globe]) {
        self.draw_sources(buf, proj, cat, gain, mag_cap, resolved);
        self.draw_discs(buf, proj, resolved);
    }

    pub(crate) fn draw_sources(&self, buf: &mut [Rgb], proj: &Projector, cat: Option<&StarCatalog>, gain: f32, mag_cap: f32, resolved: &[&Globe]) {
        let lim = self.star_limit(gain, proj.f).min(mag_cap);
        if let Some(cat) = cat {
            // dust dims every star by at least 1.086 tau magnitudes (at the zenith)
            let n = cat.count_to(lim - 1.086 * self.tau);
            for s in &cat.stars[..n] {
                let d = self.to_local.mulv(cat.direction(s));
                if let Some((x, y)) = proj.project(d) {
                    if x > -3.0 && y > -3.0 && x < proj.w as f64 + 3.0 && y < proj.h as f64 + 3.0 {
                        let y_lum = 0.2126 * s.rgb[0] + 0.7152 * s.rgb[1] + 0.0722 * s.rgb[2];
                        let rgb = [s.rgb[0] / y_lum, s.rgb[1] / y_lum, s.rgb[2] / y_lum];
                        splat(buf, proj, x, y, LUX_MAG0 * 10f64.powf(-0.4 * s.mag as f64) * self.extinction(d.z), rgb);
                    }
                }
            }
        }
        if let Some(cat) = cat {
            for n in cat.named.iter().filter(|n| n.deep.is_some()) {
                self.draw_deep(buf, proj, n, lim);
            }
        }
        for p in &self.points {
            if (p.mag > lim + 1.0 && p.mag > 2.0) || resolved.iter().any(|g| g.name == p.name) {
                continue;
            }
            if let Some((x, y)) = proj.project(p.dir) {
                splat(buf, proj, x, y, LUX_MAG0 * 10f64.powf(-0.4 * p.mag as f64) * self.extinction(p.dir.z), p.rgb);
            }
        }
    }

    pub(crate) fn draw_discs(&self, buf: &mut [Rgb], proj: &Projector, resolved: &[&Globe]) {
        for dsc in self.discs.iter().filter(|d| !resolved.iter().any(|g| g.name == d.name)) {
            self.draw_disc(buf, proj, dsc);
        }
        if !resolved.iter().any(|g| g.body == Body::Sun) {
            self.draw_sun(buf, proj);
        }
    }

    /// A galaxy, nebula or cluster: its light spread over an elliptical Gaussian of its size on the sky (the catalogue's axes
    /// are some three of its standard deviations), turned to its position angle; a point when it is smaller than a pixel or
    /// two. Too faint for the exposure (the limit of the stars, with room for its light being spread), it is left out.
    fn draw_deep(&self, buf: &mut [Rgb], proj: &Projector, n: &Named, lim: f32) {
        if n.mag > lim + 3.0 {
            return;
        }
        let d = self.to_local.mulv(V3::new(n.dir[0], n.dir[1], n.dir[2]));
        let Some((x, y)) = proj.project(d) else { return };
        let y_lum = 0.2126 * n.rgb[0] + 0.7152 * n.rgb[1] + 0.0722 * n.rgb[2];
        let rgb = [n.rgb[0] / y_lum, n.rgb[1] / y_lum, n.rgb[2] / y_lum];
        let lux = LUX_MAG0 * 10f64.powf(-0.4 * n.mag as f64) * self.extinction(d.z);
        let (sa, sb) = ((n.major_deg as f64) * DEG * proj.f / 3.0, (n.minor_deg as f64) * DEG * proj.f / 3.0);
        if sa < 0.7 {
            splat(buf, proj, x, y, lux, rgb);
            return;
        }
        let sb = sb.max(0.5);
        // the long axis in the picture: north through east by the position angle, from the object
        let pole = self.to_local.mulv(V3::new(0.0, 0.0, 1.0));
        let north = (pole - d * pole.dot(d)).unit();
        let east = north.cross(d);
        let pa = n.pa_deg as f64 * DEG;
        let along = d + (north * pa.cos() + east * pa.sin()) * (1e-3 * n.major_deg as f64 * DEG).max(1e-9);
        let Some((ax, ay)) = proj.project(along.unit()) else { return };
        let len = (ax - x).hypot(ay - y);
        let (ux, uy) = if len > 0.0 { ((ax - x) / len, (ay - y) / len) } else { (1.0, 0.0) };
        let k = lux * proj.f * proj.f / (2.0 * PI * sa * sb);
        let ext = (3.0 * sa).ceil().min(4.0 * (proj.w + proj.h) as f64) as i64 + 1;
        for_square(proj, x, y, ext, |i, j| {
            let (dx, dy) = (i as f64 + 0.5 - x, j as f64 + 0.5 - y);
            let (u, v) = (dx * ux + dy * uy, -dx * uy + dy * ux);
            let q = u * u / (sa * sa) + v * v / (sb * sb);
            if q > 18.0 {
                return;
            }
            let l = (k * (-0.5 * q).exp()) as f32;
            let px = &mut buf[j * proj.w + i];
            px[0] += l * rgb[0];
            px[1] += l * rgb[1];
            px[2] += l * rgb[2];
        });
    }

    /// The named stars, galaxies, nebulae and clusters above the horizon, for K: after the bodies of the solar system.
    pub fn named_bodies(&self, cat: &StarCatalog) -> Vec<SkyBody> {
        let mut v = self.named_all(cat);
        v.retain(|b| b.dir.z > 0.0);
        v
    }

    /// The named stars and the deep sky in every direction (for a place in space, where Mars hides a part of the sky that is
    /// not below a horizon).
    pub fn named_all(&self, cat: &StarCatalog) -> Vec<SkyBody> {
        cat.named.iter().map(|n| SkyBody { name: n.name, dir: self.to_local.mulv(V3::new(n.dir[0], n.dir[1], n.dir[2])), mag: n.mag, range_km: None }).collect()
    }

    /// The bodies that a picture shows as discs with a face: those with maps whose disc is at least `globe::MIN_PX` pixels in
    /// radius (the others stay the points and plain discs of the model), in the picture, farthest first, so that a
    /// nearer one covers one behind it.
    pub fn resolved(&self, proj: &Projector, lib: &Library) -> Vec<&Globe> {
        let mut v: Vec<&Globe> = self.globes.iter().filter(|g| lib.has(g.body) && g.px_radius(proj) >= globe::MIN_PX && g.in_picture(proj)).collect();
        v.sort_by(|a, b| b.dist_km.total_cmp(&a.dist_km));
        v
    }

    /// Paints the bodies of `resolved` as discs in the maps of a band (the Sun with its picture, Saturn with its rings).
    pub fn paint_globes(&self, buf: &mut [Rgb], proj: &Projector, resolved: &[&Globe], lib: &Library, band: Band) {
        for g in resolved {
            let look = Look { lib, band, extinction: self.extinction(g.dir.z) };
            if g.body == Body::Sun {
                self.paint_sun(buf, proj, g, &look);
            } else {
                globe::paint(g, buf, proj, &look);
            }
        }
    }

    fn paint_sun(&self, buf: &mut [Rgb], proj: &Projector, g: &Globe, look: &Look) {
        let omega = PI * (self.sun_radius as f64).powi(2);
        globe::paint_sun(g, buf, proj, look, self.e_dir_n as f64 / omega, self.dir_col);
    }

    /// The temperatures of the bodies of `resolved` for the thermal camera (see `globe::paint_thermal`).
    pub fn paint_thermal_globes(&self, buf: &mut [[f32; 3]], proj: &Projector, resolved: &[&Globe], lib: &Library) {
        for g in resolved {
            globe::paint_thermal(g, buf, proj, lib);
        }
    }

    /// The exposure for the body that the camera is pointed at (`globe::subject`: the body and how much it counts): the gain
    /// that shows its disc, with the sky that the air lays in front of it by day, at mid-grey, and that weight.
    pub fn spot(&self, (g, w): (&Globe, f32), lib: &Library, band: Band) -> Option<(f32, f32)> {
        let look = Look { lib, band, extinction: self.extinction(g.dir.z) };
        let l = globe::mean_radiance(g, &look, self.e_dir_n as f64 / (PI * (self.sun_radius as f64).powi(2)));
        let air = self.radiance(g.dir);
        let air = 0.2126 * air[0] + 0.7152 * air[1] + 0.0722 * air[2];
        (l > 0.0).then(|| (0.25 / (l + air.max(0.0)), w))
    }

    /// The places of the bodies and the turn of the sky at another moment (`snap` and `enu` made for it, for the site the
    /// model was made for). The air does not change with it. A model is made every few seconds, and a camera that magnifies the
    /// sky a thousand times sees a planet leave the picture in a second or two.
    pub fn retime(&mut self, site: &Site, snap: &Snapshot, enu: &Enu) {
        let Geometry { sun, sun_radius, discs, points, globes, to_local } = geometry(site, snap, enu, self.e_dir_n > 0.0);
        self.sun = sun;
        self.sun_radius = sun_radius;
        self.discs = discs;
        self.points = points;
        self.globes = globes;
        self.to_icrf = to_local.transpose();
        self.to_local = to_local;
    }

    /// What there is to look for in the sky, above the horizon: the other vehicles first (the quickest to find with K), then
    /// the Sun, Phobos and Deimos (when they are lit), the planets, the Earth and its Moon.
    pub fn bodies(&self, crafts: &[Craft]) -> Vec<SkyBody> {
        let mut v = self.all_bodies(crafts);
        v.retain(|b| b.dir.z > 0.0);
        v
    }

    /// `bodies` in every direction, those below the horizon too.
    pub fn all_bodies(&self, crafts: &[Craft]) -> Vec<SkyBody> {
        let mut v: Vec<SkyBody> = crafts.iter().map(Craft::body).collect();
        v.push(SkyBody { name: "Sun", dir: self.sun, mag: (-2.5 * (self.e_top as f64 / LUX_MAG0).log10()) as f32, range_km: None });
        v.extend(self.discs.iter().filter(|d| d.lit).map(|d| SkyBody { name: d.name, dir: d.dir, mag: d.mag, range_km: None }));
        v.extend(self.points.iter().map(|p| SkyBody { name: p.name, dir: p.dir, mag: p.mag, range_km: None }));
        v
    }

    /// Where a moon of Mars is that is above the horizon but dark in the shadow of Mars (`bodies` leaves it out).
    pub fn moon_in_shadow(&self, name: &str) -> Option<V3> {
        self.discs.iter().find(|d| !d.lit && d.name == name && d.dir.z > 0.0).map(|d| d.dir)
    }

    fn draw_disc(&self, buf: &mut [Rgb], proj: &Projector, dsc: &Disc) {
        let Some((cx, cy)) = proj.project(dsc.dir) else { return };
        let r_px = dsc.radius * proj.f;
        let s = self.sun;
        let l_full = if dsc.lit { dsc.albedo as f64 / PI * self.e_top as f64 * self.extinction(dsc.dir.z) } else { 0.0 };
        if r_px < 0.9 {
            // a speck: the flux of a Lambertian sphere at this phase
            let alpha = (-s.dot(dsc.dir)).clamp(-1.0, 1.0).acos();
            let phi = (alpha.sin() + (PI - alpha) * alpha.cos()) / PI;
            let flux = l_full * PI * dsc.radius * dsc.radius * phi.max(0.0) * 2.0 / 3.0;
            splat(buf, proj, cx, cy, flux, tint(1.0, 0.95, 0.88));
            return;
        }
        for_disc(proj, dsc.dir, dsc.radius, |i, j| {
            let p = proj.dir(i as f64 + 0.5, j as f64 + 0.5);
            let q = p - dsc.dir * p.dot(dsc.dir);
            let rho = q.norm() / dsc.radius;
            let cov = ((1.0 - rho) * r_px + 0.5).clamp(0.0, 1.0);
            if cov <= 0.0 {
                return;
            }
            let w = (1.0 - rho.min(1.0) * rho.min(1.0)).sqrt();
            let n = q * (1.0 / dsc.radius) + (-dsc.dir) * w;
            let lam = n.dot(s).max(0.0);
            let l = (l_full * lam * cov) as f32;
            let px = &mut buf[j * proj.w + i];
            px[0] = px[0] * (1.0 - cov as f32) + l * 1.0;
            px[1] = px[1] * (1.0 - cov as f32) + l * 0.95;
            px[2] = px[2] * (1.0 - cov as f32) + l * 0.88;
        });
    }

    fn draw_sun(&self, buf: &mut [Rgb], proj: &Projector) {
        if self.e_dir_n <= 0.0 {
            return;
        }
        let Some((cx, cy)) = proj.project(self.sun) else { return };
        let r_px = self.sun_radius as f64 * proj.f;
        if r_px < 0.4 {
            // far below one pixel: draw its flux
            let flux = self.e_dir_n as f64;
            splat(buf, proj, cx, cy, flux, self.dir_col);
            return;
        }
        let omega = PI * (self.sun_radius as f64).powi(2);
        let l0 = self.e_dir_n as f64 / omega * 1.25;
        for_disc(proj, self.sun, self.sun_radius as f64, |i, j| {
            let p = proj.dir(i as f64 + 0.5, j as f64 + 0.5);
            let th = p.dot(self.sun).clamp(-1.0, 1.0).acos();
            let rho = th / self.sun_radius as f64;
            let cov = ((1.0 - rho) * r_px + 0.5).clamp(0.0, 1.0);
            if cov <= 0.0 {
                return;
            }
            let mu = (1.0 - rho.min(1.0).powi(2)).sqrt();
            let limb = 1.0 - 0.6 * (1.0 - mu);
            let l = (l0 * limb * cov) as f32;
            let px = &mut buf[j * proj.w + i];
            px[0] += l * self.dir_col[0];
            px[1] += l * self.dir_col[1];
            px[2] += l * self.dir_col[2];
        });
    }

    /// Position on the cloud plane for a view direction, after the wind has carried the clouds by `shift` (metres east,
    /// north); None above the cloud-free horizon band.
    fn cloud_plane(&self, d: V3, shift: (f64, f64)) -> Option<(f64, f64)> {
        let h = self.clouds.base_m as f64;
        let e = d.z;
        if e < 0.012 {
            return None;
        }
        let k = h / e;
        Some((d.x * k - shift.0, d.y * k - shift.1))
    }

    /// How far the wind now carries the clouds in `dt` seconds (metres east, north). The game adds these up, so that the
    /// pattern moves smoothly even while the wind changes.
    pub fn cloud_drift(&self, dt: f64) -> (f64, f64) {
        let a = self.clouds.wind_dir_deg as f64 * DEG;
        (-a.sin() * self.clouds.wind_ms as f64 * dt, -a.cos() * self.clouds.wind_ms as f64 * dt)
    }

    /// Optical depth of the cloud layer along a view direction (0 for clear sky and for ground fog); `shift` is how far
    /// the wind has carried the clouds so far.
    pub fn cloud_depth(&self, d: V3, shift: (f64, f64)) -> f32 {
        let c = &self.clouds;
        if c.cover < 0.01 || c.kind == CloudKind::Clear || c.kind == CloudKind::Fog {
            return 0.0;
        }
        let Some((x, y)) = self.cloud_plane(d, shift) else { return 0.0 };
        let seed = self.cloud_seed;
        let a = (c.wind_dir_deg as f64 + 90.0) * DEG;
        let (u, v) = (x * a.sin() + y * a.cos(), -x * a.cos() + y * a.sin());
        let cover = c.cover as f64;
        let n = match c.kind {
            CloudKind::Cirrus => 0.5 + 0.5 * fbm(u / 14_000.0, v / 2_600.0, 5, 0.55, seed ^ 0xC1) as f64,
            CloudKind::Orographic => 0.5 + 0.5 * fbm(x / 2_400.0, y / 2_400.0, 5, 0.6, seed ^ 0xC2) as f64,
            CloudKind::PolarHood => 0.55 + 0.45 * fbm(x / 8_000.0, y / 8_000.0, 4, 0.5, seed ^ 0xC3) as f64 + 0.05 * (y / 1_300.0).sin(),
            CloudKind::Noctilucent => {
                let w = fbm(x / 20_000.0, y / 20_000.0, 3, 0.5, seed ^ 0xC4) as f64;
                0.5 + 0.5 * (u / 2_500.0 + 5.0 * w).sin()
            }
            _ => 0.0,
        };
        let thr = 1.0 - cover * 1.05;
        let dens = smoothstep(thr as f32, (thr + 0.3) as f32, n as f32);
        // fade towards the horizon where the plane is far away
        let fade = smoothstep(0.012, 0.09, d.z as f32);
        // thin ice clouds are made a little denser on the picture than in the sunlight budget so that they can be seen
        let look = if c.kind == CloudKind::Cirrus { 1.6 } else { 1.0 };
        (c.tau * look * dens * fade).min(3.0)
    }

    /// Light scattered by clouds: radiance a thick cloud would have towards `d`.
    pub fn cloud_radiance(&self, d: V3) -> Rgb {
        let lit = smoothstep(-0.02, 0.10, self.cloud_sun_el);
        let l_dir = self.e_top * 0.55 * self.cloud_sun_el.sin().max(0.03) / std::f32::consts::PI * lit;
        let atten = (-self.tau * 0.25 / self.sun_el.sin().max(0.06)).exp().max(0.1);
        let eld = self.cloud_sun_el.to_degrees();
        let warm = mix3(tint(1.0, 0.42, 0.20), tint(0.95, 0.97, 1.0), smoothstep(-1.0, 8.0, eld));
        let amb = self.radiance(d);
        let k = if self.clouds.kind == CloudKind::Noctilucent { 1.0 } else { atten };
        [warm[0] * l_dir * k + amb[0] * 0.9, warm[1] * l_dir * k + amb[1] * 0.9, warm[2] * l_dir * k * 1.0 + amb[2] * 0.9]
    }
}

/// The pixels of one axis that a square of half-width `ext` around `c` shares with the picture, 0..size: none when it misses
/// the picture, however far away it is and however much the magnification has made of it.
fn clipped(c: f64, ext: i64, size: usize) -> std::ops::Range<i64> {
    if !c.is_finite() {
        return 0..0;
    }
    let mid = c.floor() as i64;
    mid.saturating_sub(ext).max(0)..mid.saturating_add(ext).saturating_add(1).min(size as i64)
}

#[cfg(test)]
thread_local! {
    /// How many pixels `for_square` has been asked to visit on this thread.
    static VISITED: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

/// Calls `f` for the pixels of the picture that lie in the square of half-width `ext` around (cx, cy), row by row. Under a
/// strong magnification the square of the Sun has millions of pixels more than the picture: the work never does.
fn for_square(proj: &Projector, cx: f64, cy: f64, ext: i64, f: impl FnMut(usize, usize)) {
    for_pixels(clipped(cx, ext, proj.w), clipped(cy, ext, proj.h), f);
}

fn for_disc(proj: &Projector, dir: V3, sin_a: f64, f: impl FnMut(usize, usize)) {
    if let Some((x0, x1, y0, y1)) = crate::render::disc_box(proj, dir, sin_a) {
        for_pixels(x0 as i64..x1 as i64, y0 as i64..y1 as i64, f);
    }
}

fn for_pixels(cols: std::ops::Range<i64>, rows: std::ops::Range<i64>, mut f: impl FnMut(usize, usize)) {
    #[cfg(test)]
    VISITED.with(|v| v.set(v.get() + (rows.end - rows.start).max(0) as u64 * (cols.end - cols.start).max(0) as u64));
    for j in rows {
        for i in cols.clone() {
            f(i as usize, j as usize);
        }
    }
}

/// Adds a star image of illuminance `lux` (spread as a Gaussian of a pixel or so) to the buffer.
pub fn splat(buf: &mut [Rgb], proj: &Projector, x: f64, y: f64, lux: f64, rgb: Rgb) {
    let k = lux * proj.f * proj.f / (2.0 * PI * STAR_SIGMA * STAR_SIGMA);
    let (ix, iy) = (x.floor() as i64, y.floor() as i64);
    for j in iy - 2..=iy + 2 {
        for i in ix - 2..=ix + 2 {
            if i < 0 || j < 0 || i >= proj.w as i64 || j >= proj.h as i64 {
                continue;
            }
            let (dx, dy) = (i as f64 + 0.5 - x, j as f64 + 0.5 - y);
            let w = (-(dx * dx + dy * dy) / (2.0 * STAR_SIGMA * STAR_SIGMA)).exp();
            let l = (k * w) as f32;
            let px = &mut buf[j as usize * proj.w + i as usize];
            px[0] += l * rgb[0];
            px[1] += l * rgb[1];
            px[2] += l * rgb[2];
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::astro::{BodyState, MarsFrame, Snapshot};
    use crate::clock::{et_from_unix, unix_from_ymdhms};
    use crate::chaos::Chaos;
    use crate::env::{orbit_r_au, sample_env, Surface};

    /// The rover seen from MPO some 23 500 km away: where its sphere meets the ground, the depth of the picture, kept in f32
    /// (2 m steps that far), can round to a little before the sphere; the sphere still shows there, while ground clearly in
    /// front of it (a ridge 20 m nearer) hides it.
    #[test]
    fn a_vehicle_on_the_ground_is_not_lost_under_the_rounded_depth_of_a_far_picture() {
        let near = 23_523_000.9;
        let ground = (near + 0.05) as f32 as f64;
        assert!(ground < near, "the depth of the ground behind the sphere rounds to {} in front of it", ground);
        assert!(craft_in_front(near, ground));
        assert!(craft_in_front(near, f64::INFINITY), "the sky is behind everything");
        assert!(!craft_in_front(near, near - 20.0) && !craft_in_front(400_000.0, 399_999.0));
    }

    /// Earth and the Moon turn as their IAU rotation elements say, and the Moon goes round Earth, as the real ephemeris has
    /// them: from above Gale the side of Earth in sight moves 15 degrees west in an hour, turned as it was when its light left
    /// it (minutes before); half a sidereal month later the Moon is on the far side of Earth and shows its own far side; and a
    /// picture of Earth a few seconds of arc wide is not the same an hour later.
    #[test]
    fn earth_and_the_moon_turn_and_the_moon_goes_round_earth_in_the_sky_of_mars() {
        let data = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("data");
        let Ok(a) = crate::astro::Astro::open(&data.join("spice")) else {
            eprintln!("SKIP: the SPICE kernels are not on this computer");
            return;
        };
        let site = Site { lon: 137.4, lat: -4.6, alt_m: 400_000.0 };
        let e = crate::astro::enu(site.lon, site.lat);
        let at = |unix: f64| {
            let snap = a.snapshot(et_from_unix(unix)).unwrap();
            let m = SkyModel::space(&site, &snap, &e, true, 1);
            (m, snap)
        };
        let globe = |m: &SkyModel, b: Body| m.globes.iter().find(|g| g.body == b).cloned().unwrap();
        // the longitude on the body of the point that faces the camera (degrees)
        let facing = |g: &Globe| {
            let p = g.to_body.mulv(-g.dir);
            p.y.atan2(p.x) / DEG
        };
        let t0 = unix_from_ymdhms(2026, 11, 5, 19, 50, 0.0);
        let (m0, s0) = at(t0);
        let (m1, _) = at(t0 + 3600.0);
        let (earth0, earth1) = (globe(&m0, Body::Earth), globe(&m1, Body::Earth));
        let turned = wrap180(facing(&earth1) - facing(&earth0));
        assert!((turned + 360.9856235 / 24.0).abs() < 0.1, "the side of Earth in sight moves west 15 degrees an hour: {}", turned);
        // as it was when its light left it, not as it is at the moment of the picture: from the direction of Earth in the
        // ephemeris (from the middle of Mars: 4000 km of parallax are nothing at this distance)
        let lt = earth0.dist_km / C_KM_S;
        let to_mars = -s0.planets.iter().find(|b| b.name == "Earth").unwrap().vec.unit();
        let lon_at = |et: f64| {
            let p = Body::Earth.rotation(et).mulv(to_mars);
            p.y.atan2(p.x) / DEG
        };
        let (then, now) = (wrap180(facing(&earth0) - lon_at(s0.et - lt)), wrap180(facing(&earth0) - lon_at(s0.et)));
        assert!(lt > 180.0 && then.abs() < 0.01, "{} s of light time: {} degrees from the side in sight when the light left", lt, then);
        assert!((now - 360.9856235 * lt / 86_400.0).abs() < 0.01, "and {} degrees east of the one in sight now", now);

        // the Moon on the other side of Earth half a sidereal month later, and its far side turned to Mars
        let (m2, s2) = at(t0 + 27.321661 / 2.0 * 86_400.0);
        let moon_from_earth = |s: &Snapshot| {
            let p = |n: &str| s.planets.iter().find(|b| b.name == n).unwrap().vec;
            p("Moon") - p("Earth")
        };
        let (a0, a2) = (moon_from_earth(&s0), moon_from_earth(&s2));
        assert!(a0.unit().dot(a2.unit()) < -0.9, "the Moon went half way round Earth: {}", a0.unit().dot(a2.unit()));
        let moon_turned = wrap180(facing(&globe(&m2, Body::Moon)) - facing(&globe(&m0, Body::Moon)));
        assert!(moon_turned.abs() > 140.0, "the Moon shows Mars its other side: {} degrees", moon_turned);

        // pictures of Earth filling a field of view of a few seconds of arc, an hour apart
        let lib = Library::open(&data);
        if lib.map_now(Body::Earth, Band::Vis).is_err() {
            eprintln!("SKIP: the map of Earth is not on this computer");
            return;
        }
        let picture = |g: &Globe| {
            let proj = Projector::new(g.dir.x.atan2(g.dir.y), g.dir.z.asin(), g.angular_radius() * 2.4, 120, 120);
            assert!(g.angular_radius() * 2.4 / DEG * 3600.0 < 60.0, "a few seconds of arc");
            let mut buf = vec![[0.0f32; 3]; 120 * 120];
            crate::globe::paint(g, &mut buf, &proj, &Look { lib: &lib, band: Band::Vis, extinction: 1.0 });
            buf
        };
        let (p0, p1) = (picture(&earth0), picture(&earth1));
        let lit: Vec<usize> = (0..p0.len()).filter(|&i| p0[i][1] > 0.0 && p1[i][1] > 0.0).collect();
        assert!(lit.len() > 1000, "Earth fills the picture: {} lit pixels", lit.len());
        let mean = |p: &[Rgb]| lit.iter().map(|&i| p[i][1] as f64).sum::<f64>() / lit.len() as f64;
        let changed = lit.iter().filter(|&&i| ((p0[i][1] - p1[i][1]) as f64).abs() > 0.1 * mean(&p0)).count();
        assert!(changed * 4 > lit.len(), "an hour later other lands and seas are in sight: {} of {} pixels", changed, lit.len());
    }

    fn frame() -> MarsFrame {
        MarsFrame { et: 0.0, m: M3::IDENT, eq: M3::IDENT, ra: 0.0, dec: 0.0, w: 0.0 }
    }

    fn body(id: i32, name: &'static str, vec: V3, radius: f64) -> BodyState {
        BodyState { id, name, vec, dist_km: vec.norm(), mag: -2.0, phase_deg: 10.0, radius_km: radius }
    }

    /// Mars at the origin, observer on the equator at longitude 0 (up = +x in the fixed frame).
    fn snap(sun_dir: V3) -> Snapshot {
        Snapshot {
            et: 0.0,
            frame: frame(),
            sun: sun_dir.unit() * 2.28e8,
            earth: V3::new(0.0, 1.0e8, 0.0),
            planets: vec![body(399, "Earth", V3::new(0.0, 1.0e8, 5.0e7), 6371.0)],
            phobos: body(401, "Phobos", V3::new(9300.0, 1500.0, 0.0), 11.1),
            deimos: body(402, "Deimos", V3::new(0.0, 23_000.0, 1000.0), 6.2),
        }
    }

    pub(crate) fn model(el_deg: f64, tau: f32) -> SkyModel {
        // the sun at elevation `el` towards the east in the local frame: up = +x, east = +y
        let el = el_deg * DEG;
        model_for(el_deg, tau, &snap(V3::new(el.sin(), el.cos(), 0.0)))
    }

    /// The model of `model` for another `Snapshot` of the same place.
    fn model_for(el_deg: f64, tau: f32, sn: &Snapshot) -> SkyModel {
        let site = Site { lon: 0.0, lat: 0.0, alt_m: 0.0 };
        let enu = crate::astro::enu(0.0, 0.0);
        let el = el_deg * DEG;
        let ls = 150.0;
        let sk = SkyState { unix: 1.6e9, sun_el: el, sun_az: PI / 2.0, ltst_h: 12.0 - el_deg / 15.0, ls_deg: ls, sun_au: orbit_r_au(ls), mars_year: 35, moon_lux: 0.0 };
        let mut env = sample_env(&site, &sk, &Surface::default(), &Chaos::deterministic());
        env.tau = tau;
        SkyModel::new(&site, &sk, &env, sn, &enu, 7)
    }

    /// The sky that a pixel spans, the least of across and along the line from the middle of the picture, as the
    /// directions to its neighbours give it: the most in the middle, less towards the corners, of a pinhole up to 110
    /// degrees wide and of the lens up to 180.
    #[test]
    fn a_pixel_of_a_wide_picture_spans_less_sky_towards_its_corners() {
        let (w, h) = (2048, 1075);
        for fov in [60.0, 110.0, 120.0, 121.0, 150.0, 180.0] {
            let p = Projector::new(0.2, 0.1, f64::to_radians(fov), w, h);
            let (cx, cy) = (w as f64 * 0.5, h as f64 * 0.5);
            let angle = |a: V3, b: V3| a.dot(b).clamp(-1.0, 1.0).acos();
            let mut last = f64::INFINITY;
            for (x, y) in [(cx + 0.5, cy + 0.5), (cx + 300.5, cy + 0.5), (cx + 0.5, 0.5), (w as f64 - 0.5, cy + 0.5), (w as f64 - 0.5, h as f64 - 0.5), (0.5, 0.5)] {
                let (dx, dy) = (x - cx, y - cy);
                let r = dx.hypot(dy);
                let (ux, uy) = (dx / r, dy / r);
                let e = 1e-3;
                let along = angle(p.dir(x - ux * e, y - uy * e), p.dir(x + ux * e, y + uy * e)) / (2.0 * e);
                let across = angle(p.dir(x + uy * e, y - ux * e), p.dir(x - uy * e, y + ux * e)) / (2.0 * e);
                let got = p.footprint(x, y);
                assert!((got / along.min(across) - 1.0).abs() < 1e-3, "{} degrees at ({}, {}): {} for {} along and {} across", fov, x, y, got, along, across);
                if r > 1.0 && x < w as f64 - 1.0 && y < h as f64 - 1.0 {
                    assert!(got <= last, "{} degrees: less sky the farther out", fov);
                    last = got;
                }
            }
            assert!((p.footprint(cx, cy) * p.f - 1.0).abs() < 1e-9);
        }
    }

    fn lum(c: Rgb) -> f32 {
        0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
    }

    /// The gases of the extreme mode (`Env::sky_tint`) turn the daylight sky and its glow round the Sun redder or bluer, and
    /// leave the sunlight as it is.
    #[test]
    fn a_tinted_sky_is_redder_or_bluer_and_the_sunlight_is_not() {
        let site = Site { lon: 0.0, lat: 0.0, alt_m: 0.0 };
        let sk = SkyState { unix: 1.6e9, sun_el: 40.0 * DEG, sun_az: PI / 2.0, ltst_h: 9.3, ls_deg: 150.0, sun_au: orbit_r_au(150.0), mars_year: 35, moon_lux: 0.0 };
        let env = sample_env(&site, &sk, &Surface::default(), &Chaos::deterministic());
        let tinted = |k: f32| SkyModel::new(&site, &sk, &Env { sky_tint: k, ..env }, &snap(V3::new(0.64, 0.77, 0.0)), &crate::astro::enu(0.0, 0.0), 7);
        let (plain, red, blue) = (tinted(0.0), tinted(1.0), tinted(-1.0));
        let warmth = |c: Rgb| c[0] / c[2];
        for (p, r, b) in [(plain.dif_col, red.dif_col, blue.dif_col), (plain.aur_col, red.aur_col, blue.aur_col)] {
            assert!(warmth(r) > 1.5 * warmth(p) && warmth(b) < warmth(p) / 1.5, "{:?} {:?} {:?}", r, p, b);
        }
        assert_eq!((red.dir_col, blue.dir_col), (plain.dir_col, plain.dir_col));
    }

    #[test]
    fn projector_round_trips_directions() {
        let p = Projector::new(0.7, 0.3, 1.2, 512, 384);
        for (x, y) in [(10.5, 20.5), (256.0, 192.0), (500.5, 380.5)] {
            let d = p.dir(x, y);
            let (px, py) = p.project(d).unwrap();
            assert!((px - x).abs() < 1e-9 && (py - y).abs() < 1e-9);
        }
        let centre = p.dir(256.0, 192.0);
        assert!((centre.dot(p.fwd) - 1.0).abs() < 1e-12);
        assert!(p.project(-p.fwd).is_none());
        // yaw 0 looks north; yaw 90 degrees looks east
        let n = Projector::new(0.0, 0.0, 1.0, 100, 100);
        assert!(n.fwd.y > 0.999);
        assert!(Projector::new(PI / 2.0, 0.0, 1.0, 100, 100).fwd.x > 0.999);
    }

    #[test]
    fn a_single_visible_pixel_between_sky_probes_keeps_its_ray_for_the_same_horizon() {
        let proj = Projector::new(0.7, -0.01, 180.0 * DEG, 101, 63);
        let grid = SkyGrid::default();
        let rays = grid.rays(&proj, |x, y| (x, y) == (11, 13));
        assert_eq!(rays, &[(proj.dir(11.5, 13.5), proj.footprint(11.5, 13.5))]);
        assert_eq!(grid.rays(&proj, |_, _| unreachable!()), rays);
        assert!(SkyGrid::default().rays(&proj, |_, _| false).is_empty());
    }

    #[test]
    fn up_to_110_degrees_the_camera_is_the_old_pinhole_and_wider_it_is_a_lens() {
        for fov in [1.0, 6.0, 40.0, 70.0, 110.0] {
            let p = Projector::new(0.7, 0.3, fov * DEG, 800, 440);
            assert_eq!(p.s, 1.0, "{} degrees", fov);
            assert!((p.f - 400.0 / (fov * DEG / 2.0).tan()).abs() < 1e-9 * p.f);
            for (x, y) in [(0.5, 0.5), (400.0, 220.0), (799.5, 439.5), (123.4, 400.0)] {
                let straight = (p.fwd + p.right * ((x - p.cx) / p.f) - p.up * ((y - p.cy) / p.f)).unit();
                assert!((p.dir(x, y) - straight).norm() < 1e-12, "{} degrees at ({}, {})", fov, x, y);
            }
        }
        for fov in [110.5, 150.0, 180.0] {
            let p = Projector::new(0.7, 0.3, fov * DEG, 800, 440);
            assert!(p.s < 1.0 && p.s > 0.6, "{} degrees: {}", fov, p.s);
            // the middle keeps the scale the pinhole has there, and the edge is stretched no more than at 110 degrees
            assert!(p.f < 400.0 / (55.0 * DEG).tan() + 1e-9);
            let edge_scale = 1.0 / (p.s * 55.0 * DEG).cos().powi(2);
            assert!(edge_scale < 1.0 / (55.0 * DEG).cos().powi(2) + 1e-9, "{}", edge_scale);
        }
    }

    #[test]
    fn every_field_of_view_maps_pixels_and_directions_both_ways() {
        for fov in [1.0, 6.0, 70.0, 110.0, 110.5, 140.0, 150.0, 180.0] {
            let p = Projector::new(2.0, 0.4, fov * DEG, 1024, 576);
            for j in 0..=8 {
                for i in 0..=8 {
                    let (x, y) = (i as f64 * 128.0, j as f64 * 72.0);
                    let (px, py) = p.project(p.dir(x, y)).expect("a pixel of the picture looks somewhere");
                    assert!((px - x).abs() < 1e-6 && (py - y).abs() < 1e-6, "{} degrees: ({}, {}) came back as ({}, {})", fov, x, y, px, py);
                }
            }
            // the left and the right edge of the picture are `fov` apart, and the middle is the axis
            let edge = p.dir(0.0, 288.0).dot(p.dir(1024.0, 288.0)).clamp(-1.0, 1.0).acos();
            assert!((edge - fov * DEG).abs() < 1e-9, "{} degrees: the edges are {} apart", fov, edge / DEG);
            assert!((p.dir(512.0, 288.0).dot(p.fwd) - 1.0).abs() < 1e-12);
            // the corner angle is what the corner pixel really is
            let corner = p.dir(0.0, 0.0).dot(p.fwd).clamp(-1.0, 1.0).acos();
            assert!((corner - p.corner_angle()).abs() < 1e-9, "{} degrees: {} against {}", fov, corner / DEG, p.corner_angle() / DEG);
        }
    }

    #[test]
    fn the_lens_takes_over_from_the_pinhole_without_a_jump() {
        let a = Projector::new(0.0, 0.0, 110.0 * DEG, 800, 600);
        let b = Projector::new(0.0, 0.0, 110.001 * DEG, 800, 600);
        assert_eq!(a.s, 1.0);
        assert!(b.s < 1.0);
        for d in [V3::new(0.1, 1.0, 0.05), V3::new(1.2, 1.0, -0.4), V3::new(-0.9, 1.0, 0.6)] {
            let (pa, pb) = (a.project(d.unit()).unwrap(), b.project(d.unit()).unwrap());
            assert!((pa.0 - pb.0).hypot(pa.1 - pb.1) < 0.05, "{:?} against {:?}", pa, pb);
        }
    }

    #[test]
    fn a_fish_eye_sees_what_is_beside_the_camera_and_nothing_behind_it() {
        let p = Projector::new(0.0, 0.0, 180.0 * DEG, 800, 600);
        // 90 degrees off the axis is the left or right edge of the picture, and above it (the picture is 154 degrees tall)
        let (x, y) = p.project(V3::new(1.0, 0.0, 0.0)).expect("the side is in view");
        assert!((x - 800.0).abs() < 1e-6 && (y - 300.0).abs() < 1e-6, "({}, {})", x, y);
        let (x, y) = p.project(V3::new(0.0, 0.0, 1.0)).expect("so is straight up");
        assert!((x - 400.0).abs() < 1e-6 && (y + 100.0).abs() < 1e-6, "({}, {})", x, y);
        // a little behind the side is just outside the picture and still has a place; far behind has none
        let t = 100.0 * DEG;
        assert!(p.project(V3::new(t.sin(), t.cos(), 0.0)).is_some_and(|(x, _)| x > 800.0));
        assert!(p.project(V3::new(0.0, -1.0, 0.0)).is_none());
        // a pinhole cannot show the side at all
        assert!(Projector::new(0.0, 0.0, 110.0 * DEG, 800, 600).project(V3::new(1.0, 0.0, 0.0)).is_none());
    }

    #[test]
    fn daylight_is_orders_of_magnitude_brighter_than_twilight_and_night() {
        let noon = model(60.0, 0.5);
        let dusk = model(-8.0, 0.5);
        let night = model(-50.0, 0.5);
        let z = V3::new(0.0, 0.0, 1.0);
        let (ln, ld, lnight) = (lum(noon.radiance(z)), lum(dusk.radiance(z)), lum(night.radiance(z)));
        assert!(ln > 100.0 * ld, "noon {} dusk {}", ln, ld);
        assert!(ld > 100.0 * lnight, "dusk {} night {}", ld, lnight);
        assert!(lnight > 0.0);
        // the diffuse sky carries the diffuse illuminance: noon zenith luminance ~ E/pi within a factor of two
        let want = noon.e_dif / PI as f32;
        assert!(ln > 0.4 * want && ln < 2.5 * want, "{} vs {}", ln, want);
    }

    #[test]
    fn sunset_sky_is_blue_around_the_sun_and_tan_far_from_it() {
        let m = model(3.0, 0.8);
        let near = {
            let d = (m.sun + V3::new(0.0, 0.0, 0.05)).unit();
            m.radiance(d)
        };
        let far = m.radiance(V3::new(-m.sun.x, -m.sun.y, 0.3).unit());
        let blue_ratio = |c: Rgb| c[2] / c[0];
        assert!(blue_ratio(near) > 1.0, "aureole should be blue: {:?}", near);
        assert!(blue_ratio(far) < 0.9, "far sky should be tan: {:?}", far);
        assert!(lum(near) > 3.0 * lum(far), "aureole {:?} far {:?}", near, far);
    }

    #[test]
    fn a_low_sun_or_a_dust_storm_makes_the_exposure_follow_the_sky_not_the_ground() {
        let ground = |m: &SkyModel| 0.25 / m.meter();
        let day = model(60.0, 0.5);
        assert!(day.sky_exposure() > ground(&day), "in a clear day the ground meter rules: {} vs {}", day.sky_exposure(), ground(&day));
        for (name, m) in [("sunset", model(2.0, 0.5)), ("dusk", model(-5.0, 0.5)), ("storm", model(40.0, 8.9))] {
            let ratio = m.sky_exposure() / ground(&m);
            assert!(ratio < 0.5, "{}: the sky is several times brighter than the ground, so it sets the exposure ({:.2})", name, ratio);
            // so that the sky opposite the Sun shows at the display level and is not blown out
            let r = m.radiance(V3::new(-m.sun.x, -m.sun.y, 1.0).unit());
            assert!(lum(r) * m.sky_exposure() < 0.6, "{}: {}", name, lum(r) * m.sky_exposure());
            // and the camera really uses it
            let gain = crate::render::auto_gain(&m, crate::render::CamMode::Visible);
            assert!(lum(r) * gain < 0.6, "{}: the camera gain {} blows the sky out", name, gain);
        }
    }

    #[test]
    fn a_moons_magnitude_is_what_the_rover_sees_not_what_the_centre_of_mars_sees() {
        let rover = V3::new(surface_radius(0.0) / 1000.0, 0.0, 0.0);
        // with the Sun high (the moons are thin crescents) and with the Sun down (a quarter moon)
        for sun_el in [60.0f64, -20.0] {
            let m = model(sun_el, 0.5);
            let s = snap(V3::new(sun_el.to_radians().sin(), sun_el.to_radians().cos(), 0.0));
            let sun_au = s.sun.norm() / AU_KM;
            let phase_at = |b: &BodyState, from: V3| (s.sun - b.vec).unit().dot((from - b.vec).unit()).acos() / DEG;
            for (d, b) in m.discs.iter().zip([&s.phobos, &s.deimos]) {
                let want = crate::astro::diffuse_mag(sun_au, d.albedo as f64, b.radius_km, (b.vec - rover).norm(), phase_at(b, rover));
                assert!((d.mag as f64 - want).abs() < 0.01, "Sun at {}: {}: {} against {}", sun_el, d.name, d.mag, want);
            }
            if sun_el < 0.0 {
                // Phobos is overhead and so 3 400 km nearer to the rover than to the centre of Mars: about a magnitude brighter
                let b = &s.phobos;
                let from_centre = crate::astro::diffuse_mag(sun_au, 0.071, b.radius_km, b.vec.norm(), phase_at(b, V3::new(0.0, 0.0, 0.0)));
                assert!((m.discs[0].mag as f64) < from_centre - 0.5, "{} against {} from the centre", m.discs[0].mag, from_centre);
            }
        }
    }

    /// Local direction of the test star: 60 degrees above the western horizon (the test Sun is in the east).
    const STAR_LOCAL: V3 = V3 { x: -0.5, y: 0.0, z: 0.866_025_4 };

    /// A catalogue holding one star of magnitude `mag` in the direction `STAR_LOCAL`.
    fn one_star(m: &SkyModel, mag: f32) -> StarCatalog {
        let d = m.to_icrf.mulv(STAR_LOCAL);
        StarCatalog { stars: vec![crate::stars::Star { dir: [d.x as f32, d.y as f32, d.z as f32], mag, rgb: [1.0, 1.0, 1.0] }], named: Vec::new() }
    }

    #[test]
    fn stars_only_show_with_a_long_exposure_at_night() {
        let night = model(-50.0, 0.4);
        let cat = one_star(&night, 2.0);
        // aim the camera at the star's local direction
        let dir_up = STAR_LOCAL;
        let p2 = Projector::new(dir_up.x.atan2(dir_up.y), dir_up.z.asin(), 1.0, 64, 64);
        let mut buf = vec![[0.0f32; 3]; 64 * 64];
        let gain = 0.18 / night.meter();
        night.draw_bodies(&mut buf, &p2, Some(&cat), gain, 10.0);
        let peak = buf.iter().map(|c| lum(*c)).fold(0.0f32, f32::max);
        assert!(peak * gain > 1.0, "a mag 2 star must saturate a night exposure: {}", peak * gain);
        let day = model(60.0, 0.5);
        let mut buf2 = vec![[0.0f32; 3]; 64 * 64];
        let gain_d = 0.18 / day.meter();
        let dir_up_d = STAR_LOCAL;
        let p3 = Projector::new(dir_up_d.x.atan2(dir_up_d.y), dir_up_d.z.asin(), 1.0, 64, 64);
        day.draw_bodies(&mut buf2, &p3, Some(&cat), gain_d, 10.0);
        // the daytime buffer may hold planets or moons, never this star
        let peak_d = buf2.iter().map(|c| lum(*c)).fold(0.0f32, f32::max) * gain_d;
        assert!(peak_d < 0.05, "stars must vanish in daylight: {}", peak_d);
        assert!(day.star_limit(gain_d, 256.0) < night.star_limit(gain, 256.0) - 4.0);
    }

    #[test]
    fn a_galaxy_is_a_soft_ellipse_of_its_size_and_angle_with_the_light_of_its_magnitude_and_k_finds_it() {
        let night = model(-50.0, 0.4);
        let d = night.to_icrf.mulv(STAR_LOCAL);
        let galaxy = |mag: f32, major_deg: f32, minor_deg: f32, pa_deg: f32| crate::stars::Named {
            name: "M31 Andromeda Galaxy",
            dir: [d.x, d.y, d.z],
            mag,
            rgb: crate::stars::DeepKind::Galaxy.rgb(),
            deep: Some(crate::stars::DeepKind::Galaxy),
            major_deg,
            minor_deg,
            pa_deg,
        };
        let p = Projector::new(STAR_LOCAL.x.atan2(STAR_LOCAL.y), STAR_LOCAL.z.asin(), 8.0 * DEG, 256, 256);
        let gain = 0.18 / night.meter();
        let draw = |n: crate::stars::Named| {
            let cat = StarCatalog { stars: Vec::new(), named: vec![n] };
            let mut buf = vec![[0.0f32; 3]; 256 * 256];
            night.draw_bodies(&mut buf, &p, Some(&cat), gain, 10.0);
            buf
        };
        // the whole light of a magnitude is there, spread or not: as a point (smaller than a pixel) and as a 3 degree ellipse
        let total = |b: &[Rgb]| b.iter().map(|c| lum(*c) as f64).sum::<f64>();
        let point = total(&draw(galaxy(4.0, 0.001, 0.001, 0.0)));
        let wide_buf = draw(galaxy(4.0, 3.0, 1.0, 35.0));
        let wide = total(&wide_buf);
        assert!(point > 0.0 && (wide / point - 1.0).abs() < 0.03, "{} {}", point, wide);
        // the long axis lies along the position angle: its second moments make an ellipse about three times longer than wide,
        // turned from the north of the picture by some 35 degrees (north is up, east to the left, as the sky is seen)
        let (mut m, mut sx, mut sy) = (0.0, 0.0, 0.0);
        for (k, c) in wide_buf.iter().enumerate() {
            let w = lum(*c) as f64;
            m += w;
            sx += w * ((k % 256) as f64 + 0.5);
            sy += w * ((k / 256) as f64 + 0.5);
        }
        let (cx, cy) = (sx / m, sy / m);
        let (mut xx, mut yy, mut xy) = (0.0, 0.0, 0.0);
        for (k, c) in wide_buf.iter().enumerate() {
            let w = lum(*c) as f64;
            let (dx, dy) = ((k % 256) as f64 + 0.5 - cx, (k / 256) as f64 + 0.5 - cy);
            xx += w * dx * dx;
            yy += w * dy * dy;
            xy += w * dx * dy;
        }
        let (xx, yy, xy) = (xx / m, yy / m, xy / m);
        let tr = xx + yy;
        let det = xx * yy - xy * xy;
        let l1 = tr / 2.0 + (tr * tr / 4.0 - det).sqrt();
        let l2 = tr / 2.0 - (tr * tr / 4.0 - det).sqrt();
        assert!(((l1 / l2).sqrt() - 3.0).abs() < 0.3, "axes {} {}", l1.sqrt(), l2.sqrt());
        let axis = (0.5 * (2.0 * xy).atan2(xx - yy)) / DEG;
        let (north_x, north_y) = {
            let pole = night.to_local.mulv(V3::new(0.0, 0.0, 1.0));
            let n = (pole - STAR_LOCAL * pole.dot(STAR_LOCAL)).unit();
            let (a, b) = p.project((STAR_LOCAL + n * 1e-3).unit()).unwrap();
            let (c, e) = p.project(STAR_LOCAL).unwrap();
            (a - c, b - e)
        };
        let north = north_y.atan2(north_x) / DEG;
        let turn = wrap180(axis - north);
        assert!((turn.abs() - 35.0).abs() < 4.0 || (turn.abs() - 145.0).abs() < 4.0, "axis {} north {} turn {}", axis, north, turn);
        // K finds it above the horizon, and not below
        let cat = StarCatalog { stars: Vec::new(), named: vec![galaxy(4.0, 3.0, 1.0, 35.0)] };
        assert_eq!(night.named_bodies(&cat).iter().map(|b| b.name).collect::<Vec<_>>(), ["M31 Andromeda Galaxy"]);
        let below = night.to_icrf.mulv(V3::new(0.5, 0.0, -0.866));
        let cat = StarCatalog { stars: Vec::new(), named: vec![crate::stars::Named { dir: [below.x, below.y, below.z], ..galaxy(4.0, 3.0, 1.0, 35.0) }] };
        assert!(night.named_bodies(&cat).is_empty());
    }

    #[test]
    fn dust_dims_stars_and_planets_more_low_down_and_in_a_storm() {
        let (clear, storm) = (model(-50.0, 0.4), model(-50.0, 8.9));
        assert!(clear.extinction(1.0) > 0.6 && clear.extinction(1.0) < 0.75);
        assert!(clear.extinction(0.3) < clear.extinction(1.0) * 0.5, "a star at 17 degrees is dimmer than one at the zenith");
        assert!(clear.extinction(0.0) < 1e-3, "next to nothing shines through on the horizon");
        assert!(storm.extinction(1.0) < 2e-4);
        // the same star, same exposure: the storm hides it
        let cat = one_star(&clear, 2.0);
        let peak = |m: &SkyModel| {
            let up = STAR_LOCAL;
            let p = Projector::new(up.x.atan2(up.y), up.z.asin(), 1.0, 64, 64);
            let mut buf = vec![[0.0f32; 3]; 64 * 64];
            m.draw_bodies(&mut buf, &p, Some(&cat), 0.18 / clear.meter(), 10.0);
            buf.iter().map(|c| lum(*c)).fold(0.0f32, f32::max)
        };
        assert!(peak(&clear) > 1000.0 * peak(&storm).max(1e-30), "clear {} storm {}", peak(&clear), peak(&storm));
    }

    #[test]
    fn cloud_layer_appears_only_with_cloud_cover_and_drifts_with_the_wind() {
        let mut m = model(40.0, 0.5);
        m.clouds = Clouds { cover: 0.0, tau: 0.5, base_m: 20_000.0, kind: CloudKind::Cirrus, wind_ms: 20.0, wind_dir_deg: 270.0 };
        let d = V3::new(0.3, 0.2, 0.9).unit();
        assert_eq!(m.cloud_depth(d, (0.0, 0.0)), 0.0);
        m.clouds.cover = 0.6;
        let mut any = 0;
        let mut moved = 0;
        let half_hour = m.cloud_drift(1800.0);
        assert!((half_hour.0.hypot(half_hour.1) - 36_000.0).abs() < 1.0, "20 m/s for 30 minutes");
        for i in 0..200 {
            let dd = V3::new(0.01 * i as f64, 0.3, 0.9).unit();
            let a = m.cloud_depth(dd, (0.0, 0.0));
            let b = m.cloud_depth(dd, half_hour);
            if a > 0.05 {
                any += 1;
            }
            if (a - b).abs() > 0.02 {
                moved += 1;
            }
        }
        assert!(any > 10 && any < 190, "patchy cover expected, {} of 200", any);
        assert!(moved > 10, "clouds drift in 30 minutes: {}", moved);
        // a change of the wind speed does not shuffle the pattern: only the distance carried so far counts
        let shift = (1234.0, -567.0);
        let before: Vec<f32> = (0..50).map(|i| m.cloud_depth(V3::new(0.01 * i as f64, 0.3, 0.9).unit(), shift)).collect();
        m.clouds.wind_ms = 21.0;
        let after: Vec<f32> = (0..50).map(|i| m.cloud_depth(V3::new(0.01 * i as f64, 0.3, 0.9).unit(), shift)).collect();
        assert_eq!(before, after);
        // ground fog is handled as haze, not as a layer
        m.clouds.kind = CloudKind::Fog;
        assert_eq!(m.cloud_depth(d, (0.0, 0.0)), 0.0);
    }

    #[test]
    fn phobos_is_a_disc_and_the_sun_saturates() {
        let m = model(30.0, 0.5);
        assert!(m.discs[0].radius > m.discs[1].radius);
        let p = Projector::new(PI / 2.0, 30.0 * DEG, 0.6, 200, 150);
        let mut buf = vec![[0.0f32; 3]; 200 * 150];
        m.draw_bodies(&mut buf, &p, None, 1.0, 10.0);
        let peak = buf.iter().map(|c| lum(*c)).fold(0.0f32, f32::max);
        assert!(peak > 1.0e6, "the sun disc is far brighter than the sky: {}", peak);
        let centre = buf[75 * 200 + 100];
        assert!(lum(centre) > 1.0e6);
    }

    /// Only the Sun (bright, 0.003 rad) or only a moon disc of the same size, at `at`; nothing else in the sky.
    fn lone_body(sun: bool, at: V3) -> SkyModel {
        let mut m = model(30.0, 0.5);
        m.points.clear();
        m.discs.clear();
        m.sun_radius = 0.003;
        if sun {
            m.sun = at;
            m.e_dir_n = 80_000.0;
        } else {
            // lit from the side of the observer
            m.sun = -at;
            m.e_dir_n = 0.0;
            m.discs.push(Disc { name: "Moon", dir: at, radius: 0.003, albedo: 0.2, mag: -9.0, lit: true });
        }
        m
    }

    fn paint(m: &SkyModel, proj: &Projector) -> Vec<Rgb> {
        let mut buf = vec![[0.0f32; 3]; proj.w * proj.h];
        m.draw_bodies(&mut buf, proj, None, 1.0, 6.0);
        buf
    }

    #[test]
    fn a_moon_in_shadow_hides_the_stars_even_without_a_surface_map() {
        let p = Projector::new(0.0, 0.5, DEG, 63, 31);
        let mut m = lone_body(false, p.fwd);
        m.discs[0].lit = false;
        let mut buf = vec![[1.0; 3]; p.w * p.h];
        m.draw_bodies(&mut buf, &p, None, 1.0, 6.0);
        assert_eq!(buf[buf.len() / 2], [0.0; 3]);
        assert_eq!(buf[0], [1.0; 3]);
    }

    /// The pixels that the draw routines have been asked to visit since the last call.
    fn visited() -> u64 {
        VISITED.with(|v| v.replace(0))
    }

    #[test]
    fn a_square_around_a_body_is_cut_to_the_picture_before_its_pixels_are_visited() {
        // the pixels that the square and the picture share, found the slow way
        let slow = |c: f64, ext: i64, size: usize| (0..size as i64).filter(|i| (i - c.floor() as i64).abs() <= ext).collect::<Vec<_>>();
        for size in [1usize, 7, 336, 640] {
            for c in [-1e9, -11_000.0, -300.0, -5.5, -0.5, 0.0, 0.5, 3.3, 100.0, size as f64 - 0.5, size as f64, size as f64 + 2.5, 1e5, 2.1e6, 4e9] {
                for ext in [0i64, 1, 4, 100, 11_002, 484_000_000] {
                    let got: Vec<i64> = clipped(c, ext, size).collect();
                    assert_eq!(got, slow(c, ext, size), "centre {} half-width {} picture {}", c, ext, size);
                }
            }
        }
        // what is no number has no square, and no size of the square overflows
        for c in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert!(clipped(c, 5, 640).is_empty(), "{}", c);
        }
        assert_eq!(clipped(320.0, i64::MAX, 640), 0..640);
        let view = Projector::new(0.0, 0.0, 70.0 * DEG, 64, 48);
        let mut seen = Vec::new();
        for_square(&view, 1.5, 47.2, 2, |i, j| seen.push((i, j)));
        assert_eq!(seen, [(0, 45), (1, 45), (2, 45), (3, 45), (0, 46), (1, 46), (2, 46), (3, 46), (0, 47), (1, 47), (2, 47), (3, 47)]);
        assert_eq!(visited(), 12);
    }

    #[test]
    fn the_sun_and_the_moons_look_the_same_in_any_window_however_much_they_are_magnified() {
        let (w, h, ox, oy) = (640usize, 336usize, 100usize, 60usize);
        for sun in [true, false] {
            for fov in [70.0, 1.0, 0.1, 0.01] {
                let view = Projector::new(0.0, 40.0 * DEG, fov * DEG, w, h);
                // the same picture seen through a window that is larger on every side and has the first one in it
                let big = Projector { cx: view.cx + ox as f64, cy: view.cy + oy as f64, w: w + 2 * ox, h: h + 2 * oy, ..view };
                let r_px = 0.003 * view.f;
                let away = (view.fwd * 50f64.to_radians().cos() + view.right * 50f64.to_radians().sin()).unit();
                for (place, at) in [
                    ("in the middle", view.fwd),
                    ("on the right edge", view.dir(w as f64, 0.5 * h as f64)),
                    ("on a corner", view.dir(0.0, 0.0)),
                    ("with its own edge in the picture", view.dir(r_px + 0.45 * w as f64, 0.5 * h as f64)),
                    ("50 degrees away", away),
                ] {
                    let who = format!("{} at {} degrees, {}", if sun { "the Sun" } else { "a moon" }, fov, place);
                    let m = lone_body(sun, at);
                    visited();
                    let small = paint(&m, &view);
                    // the work is bounded by the picture, and nothing at all is done for what is not in it
                    let work = visited();
                    assert!(work <= (w * h) as u64, "{}: {} pixels visited in a picture of {}", who, work, w * h);
                    let large = paint(&m, &big);
                    visited();
                    for j in 0..h {
                        for i in 0..w {
                            assert_eq!(small[j * w + i], large[(j + oy) * big.w + i + ox], "{}: pixel ({}, {})", who, i, j);
                        }
                    }
                    let lit = |i: usize, j: usize| lum(small[j * w + i]) > 0.0;
                    match place {
                        "50 degrees away" => {
                            assert_eq!(work, 0, "{}", who);
                            assert!(small.iter().all(|p| *p == [0.0; 3]), "{}: something was drawn", who);
                        }
                        "in the middle" => {
                            assert!(lit(w / 2, h / 2), "{}", who);
                            if fov == 0.01 {
                                // the whole picture is inside the disc, which is as bright everywhere
                                let (lo, hi) = small.iter().fold((f32::MAX, 0.0f32), |(lo, hi), p| (lo.min(lum(*p)), hi.max(lum(*p))));
                                assert!(lo > 0.0 && hi < 1.003 * lo, "{}: {} to {}", who, lo, hi);
                            }
                        }
                        "with its own edge in the picture" => {
                            // dark to the left of the edge, lit just inside it
                            let inside = (0.45 * w as f64 + r_px.min(60.0)) as usize;
                            assert!(!lit(100, h / 2) && lit(inside, h / 2), "{}", who);
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    #[test]
    fn a_body_that_is_not_in_the_picture_costs_next_to_nothing_at_any_magnification() {
        let mut scenes = Vec::new();
        for sun in [true, false] {
            for fov in [70.0, 1.0, 0.1, 0.01] {
                let view = Projector::new(0.0, 40.0 * DEG, fov * DEG, 640, 336);
                let away = (view.fwd * 50f64.to_radians().cos() + view.right * 50f64.to_radians().sin()).unit();
                scenes.push((lone_body(sun, away), view));
            }
        }
        visited();
        let started = std::time::Instant::now();
        let pictures: Vec<Vec<Rgb>> = scenes.iter().map(|(m, view)| paint(m, view)).collect();
        let took = started.elapsed();
        assert_eq!(visited(), 0, "pixels were visited for bodies that are not in the picture");
        assert!(pictures.iter().all(|b| b.iter().all(|p| *p == [0.0; 3])));
        // the square of the Sun at 0.01 degrees has 484 million pixels: a quarter of a second for eight pictures is a wide margin
        assert!(took < std::time::Duration::from_millis(250), "{:?}", took);
    }

    #[test]
    fn the_sky_guide_lists_what_is_above_the_horizon() {
        let day = model(30.0, 0.5);
        let names: Vec<&str> = day.bodies(&[]).iter().map(|b| b.name).collect();
        assert_eq!(names.first(), Some(&"Sun"), "{:?}", names);
        assert!(names.contains(&"Phobos"), "Phobos is up and lit in this fixture: {:?}", names);
        assert!(!names.contains(&"Deimos"), "Deimos is below the horizon: {:?}", names);
        let sun = day.bodies(&[])[0].clone();
        assert!((-27.0..-25.0).contains(&sun.mag), "{}", sun.mag);
        let night = model(-50.0, 0.4);
        assert!(!night.bodies(&[]).iter().any(|b| b.name == "Sun"), "the Sun is below the horizon");
        // the other vehicles come first, under their own names and with their distances, lit or not, above the horizon
        let lmo = Craft { name: RELAY_NAME, dir: V3::new(0.0, 0.6, 0.8), range_km: 393.0 };
        let mpo = Craft { name: RELAY2_NAME, dir: V3::new(0.0, 0.8, -0.6), range_km: 8000.0 };
        let listed: Vec<(&str, Option<f64>)> = night.bodies(&[lmo, mpo]).iter().map(|b| (b.name, b.range_km)).collect();
        assert_eq!(listed[0], (RELAY_NAME, Some(393.0)), "{:?}", listed);
        assert!(!listed.iter().any(|b| b.0 == RELAY2_NAME), "below the horizon: {:?}", listed);
        assert!(listed.len() > 1 && listed[1..].iter().all(|b| b.1.is_none()), "only the vehicles have a distance: {:?}", listed);
        let all: Vec<&str> = night.all_bodies(&[lmo, mpo]).iter().map(|b| b.name).collect();
        assert_eq!(&all[..2], [RELAY_NAME, RELAY2_NAME], "{:?}", all);
        assert!(!night.bodies(&[]).iter().any(|b| b.name == RELAY_NAME));
        assert!((lmo.angular_radius() - 1.0 / 393_000.0).abs() < 1e-12, "a sphere 2 m across");
    }

    #[test]
    fn a_model_moved_to_another_moment_has_the_bodies_where_a_model_made_for_that_moment_has_them() {
        let site = Site { lon: 0.0, lat: 0.0, alt_m: 0.0 };
        let enu = crate::astro::enu(0.0, 0.0);
        let mut later = snap(V3::new(0.5, 0.78, 0.1));
        later.et = 600.0;
        later.phobos.vec = V3::new(8800.0, 3300.0, 400.0);
        later.planets[0].vec = V3::new(2.0e7, 1.0e8, 5.5e7);
        let mut moved = model_for(20.0, 0.5, &snap(V3::new(0.5, 0.8, 0.1)));
        let fresh = model_for(20.0, 0.5, &later);
        let air = (moved.tau, moved.e_top, moved.e_dir_n, moved.lux_total, moved.sun_el);
        assert!(moved.sun != fresh.sun && moved.discs[0].dir != fresh.discs[0].dir, "the two moments are not the same");

        moved.retime(&site, &later, &enu);
        assert_eq!((moved.sun, moved.sun_radius, moved.to_local, moved.to_icrf), (fresh.sun, fresh.sun_radius, fresh.to_local, fresh.to_icrf));
        let discs = |m: &SkyModel| m.discs.iter().map(|d| (d.name, d.dir, d.radius, d.mag, d.lit)).collect::<Vec<_>>();
        let points = |m: &SkyModel| m.points.iter().map(|p| (p.name, p.dir, p.mag)).collect::<Vec<_>>();
        assert_eq!(discs(&moved), discs(&fresh));
        assert_eq!(points(&moved), points(&fresh));
        assert_eq!(moved.globes.len(), fresh.globes.len());
        for (a, b) in moved.globes.iter().zip(&fresh.globes) {
            assert_eq!((a.body, a.dir, a.dist_km, a.to_body, a.sun, a.pole, a.lux, a.lit), (b.body, b.dir, b.dist_km, b.to_body, b.sun, b.pole, b.lux, b.lit), "{}", a.name);
        }
        // the air is the one of the moment the model was made for
        assert_eq!(air, (moved.tau, moved.e_top, moved.e_dir_n, moved.lux_total, moved.sun_el));
        assert_eq!(moved.bodies(&[]).iter().map(|b| (b.name, b.dir)).collect::<Vec<_>>(), fresh.bodies(&[]).iter().map(|b| (b.name, b.dir)).collect::<Vec<_>>());
    }

    #[test]
    fn the_earth_is_drawn_as_a_disc_only_when_it_is_lit_has_a_map_and_the_picture_magnifies_it_enough() {
        let mut m = model(30.0, 0.5);
        let earth = m.globes.iter().find(|g| g.body == Body::Earth).expect("the Earth is in the fixture").clone();
        let (az, el) = crate::astro::az_el(earth.dir);
        let view = |fov: f64, d_az: f64| Projector::new(az + d_az, el, fov * DEG, 640, 336);
        let map = crate::bodies::Map::new(2, 1, 1, vec![255, 255], true, 1.0, 0.0);
        let meta = crate::bodies::Meta { file: String::new(), rmax: 1.0, kmin: 0.0, kmax: 1.0, mean: [0.3; 3], k: None, real: true };
        let with_map = Library::from_maps(vec![(Body::Earth, Band::Vis, meta, map)]);
        let no_maps = Library::open(std::path::Path::new("/nonexistent/mars-data"));
        let names = |m: &SkyModel, p: &Projector, lib: &Library| m.resolved(p, lib).iter().map(|g| g.name).collect::<Vec<_>>();

        // at 0.01 degrees the Earth (0.0033 degrees in radius) is a disc of some 200 pixels
        assert!(earth.px_radius(&view(0.01, 0.0)) > 100.0);
        assert_eq!(names(&m, &view(0.01, 0.0), &with_map), ["Earth"]);
        assert!(names(&m, &view(0.01, 0.0), &no_maps).is_empty(), "no maps, no discs: the sky is the one of the points");
        assert!(names(&m, &view(0.01, 0.1), &with_map).is_empty(), "not in the picture");
        assert!(names(&m, &view(20.0, 0.0), &with_map).is_empty(), "far less than a pixel at the field of view of the usual picture");
        assert!(names(&m, &view(4.0, 0.0), &with_map).is_empty(), "half a pixel in radius is still a point");
        assert_eq!(names(&m, &view(1.0, 0.0), &with_map), ["Earth"], "a disc of four pixels already has a face");
        // the Sun, Phobos and Deimos have no map in this library: they stay what they were
        assert!(names(&m, &Projector::new(PI / 2.0, 30.0 * DEG, 0.6 * DEG, 640, 336), &with_map).is_empty());
        m.globes.iter_mut().for_each(|g| g.lit = false);
        assert!(names(&m, &view(0.01, 0.0), &with_map).is_empty(), "the unlit Earth in the fixture is not painted");
    }
}
