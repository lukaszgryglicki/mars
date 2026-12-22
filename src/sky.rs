//! The Martian sky: dust-scattered daylight with its blue sunset aureole, twilight, the Sun, Phobos and Deimos,
//! planets, stars, the Milky Way and clouds. Radiance is scene-referred (cd/m^2), so night pictures need a long
//! exposure and show stars exactly as faint as that exposure allows.

use crate::astro::{surface_radius, Enu, Snapshot};
use crate::env::{CloudKind, Clouds, Env, Site, SkyState, SOLAR_CONST};
use crate::stars::{MilkyWay, StarCatalog};
use crate::util::*;
use std::f64::consts::PI;

pub type Rgb = [f32; 3];

const LM_PER_W: f64 = 93.0;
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

/// Pinhole camera looking along `fwd` (east, north, up).
#[derive(Clone, Copy, Debug)]
pub struct Projector {
    pub fwd: V3,
    pub right: V3,
    pub up: V3,
    pub f: f64,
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
        let f = (w as f64 * 0.5) / (fov_h * 0.5).tan();
        Projector { fwd, right, up, f, cx: w as f64 * 0.5, cy: h as f64 * 0.5, w, h }
    }

    /// Unit direction through the pixel position (px, py), pixel centres at +0.5.
    pub fn dir(&self, px: f64, py: f64) -> V3 {
        (self.fwd + self.right * ((px - self.cx) / self.f) - self.up * ((py - self.cy) / self.f)).unit()
    }

    pub fn project(&self, d: V3) -> Option<(f64, f64)> {
        let z = d.dot(self.fwd);
        if z <= 1e-6 {
            return None;
        }
        Some((self.cx + self.f * d.dot(self.right) / z, self.cy - self.f * d.dot(self.up) / z))
    }
}

/// A body that shows a visible disc (Phobos, Deimos).
#[derive(Clone, Copy, Debug)]
pub struct Disc {
    pub name: &'static str,
    pub dir: V3,
    pub radius: f64,
    pub albedo: f32,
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
}

fn shape(e: f32) -> f32 {
    0.75 + (-e / 0.314).exp()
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
        // dust scatters a good part of the light: the diffuse share is at least a fifth at tau 0.5, and clouds add to it
        let dif_min = if mu > 0.0 { 0.10 + 0.32 * (1.0 - (-tau / 1.1).exp()) } else { 1.0 };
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
        let dif_col = mix3(col_tw, mix3(col_low, col_day, t_day), smoothstep(-6.0, 0.0, eld));
        let dir_col = mix3(tint(1.0, 0.55, 0.26), tint(1.0, 0.93, 0.84), smoothstep(0.0, 30.0, eld));
        let aur_col = mix3(tint(0.40, 0.58, 1.0), tint(1.0, 0.90, 0.76), smoothstep(6.0, 45.0, eld));

        // cos-weighted mean of the hemisphere shape, so that the diffuse illuminance is honoured
        let mut acc = 0.0f32;
        let n = 64;
        for i in 0..n {
            let e = (i as f32 + 0.5) / n as f32 * std::f32::consts::FRAC_PI_2;
            acc += shape(e) * e.sin() * e.cos();
        }
        let shape_norm = 2.0 * acc * std::f32::consts::FRAC_PI_2 / n as f32;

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
            discs.push(Disc {
                name: b.name,
                dir,
                radius: (b.radius_km / dist).atan(),
                albedo: if b.id == crate::astro::BODY_PHOBOS { 0.071 } else { 0.068 },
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
                _ => tint(1.0, 0.90, 0.70),
            };
            points.push(Point { name: b.name, dir, mag: b.mag, rgb });
        }

        let cloud_h = env.clouds.base_m.max(1.0) as f64;
        let dip = (crate::astro::MARS_A / (crate::astro::MARS_A + cloud_h)).acos();
        let g = 0.80 - 0.04 * (tau.min(3.0) as f32);
        // moonlight is a point source: it hardly brightens the sky, unlike the diffuse glow of twilight and daylight
        let moon = (sky.moon_lux * (-ceff * 0.6).exp()).min(e_dif);
        let sun_dif = (e_dif - moon) as f32;
        let ambient_lux = sun_dif * (0.3 + 0.7 * smoothstep(0.01, 1.0, sun_dif)) + 0.02 * moon as f32;
        let aur_amp = 0.5 * ambient_lux / (sky.sun_el.sin().max(0.15) as f32) * (-ceff as f32).exp();
        let m = crate::util::M3([[enu.e.x, enu.e.y, enu.e.z], [enu.n.x, enu.n.y, enu.n.z], [enu.u.x, enu.u.y, enu.u.z]]).mul(&snap.frame.m);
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
            to_icrf: m.transpose(),
            to_local: m,
            clouds: env.clouds,
            cloud_seed: seed,
            g,
            shape_norm,
            aur_amp,
            ambient_lux,
            cloud_sun_el: (sky.sun_el + dip) as f32,
        }
    }

    /// Mean level of a surface-referred scene: what an auto-exposure meter would see (cd/m^2).
    pub fn meter(&self) -> f32 {
        (self.lux_total.max(1e-5) * 0.22 / std::f32::consts::PI).max(2e-6)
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
        (-(self.tau as f64) / z.max(0.05)).exp()
    }

    /// Milky Way radiance towards a local direction.
    pub fn milky_way(&self, mw: &MilkyWay, d: V3) -> Rgb {
        let c = mw.sample(self.to_icrf.mulv(d));
        let k = MW_PEAK * self.extinction(d.z) as f32;
        [c[0] * k, c[1] * k * 0.95, c[2] * k * 0.9]
    }

    /// Adds stars, planets, Phobos, Deimos and the Sun to a linear radiance buffer.
    pub fn draw_bodies(&self, buf: &mut [Rgb], proj: &Projector, cat: Option<&StarCatalog>, gain: f32, mag_cap: f32) {
        let lim = self.star_limit(gain, proj.f).min(mag_cap);
        if let Some(cat) = cat {
            // dust dims every star by at least 1.086 tau magnitudes (at the zenith)
            let n = cat.count_to(lim - 1.086 * self.tau);
            for s in &cat.stars[..n] {
                let d = self.to_local.mulv(V3::new(s.dir[0] as f64, s.dir[1] as f64, s.dir[2] as f64));
                if let Some((x, y)) = proj.project(d) {
                    if x > -3.0 && y > -3.0 && x < proj.w as f64 + 3.0 && y < proj.h as f64 + 3.0 {
                        let y_lum = 0.2126 * s.rgb[0] + 0.7152 * s.rgb[1] + 0.0722 * s.rgb[2];
                        let rgb = [s.rgb[0] / y_lum, s.rgb[1] / y_lum, s.rgb[2] / y_lum];
                        splat(buf, proj, x, y, LUX_MAG0 * 10f64.powf(-0.4 * s.mag as f64) * self.extinction(d.z), rgb);
                    }
                }
            }
        }
        for p in &self.points {
            if p.mag > lim + 1.0 && p.mag > 2.0 {
                continue;
            }
            if let Some((x, y)) = proj.project(p.dir) {
                splat(buf, proj, x, y, LUX_MAG0 * 10f64.powf(-0.4 * p.mag as f64) * self.extinction(p.dir.z), p.rgb);
            }
        }
        for dsc in &self.discs {
            self.draw_disc(buf, proj, dsc);
        }
        self.draw_sun(buf, proj);
    }

    fn draw_disc(&self, buf: &mut [Rgb], proj: &Projector, dsc: &Disc) {
        let Some((cx, cy)) = proj.project(dsc.dir) else { return };
        if !dsc.lit {
            return;
        }
        let r_px = dsc.radius * proj.f;
        let s = self.sun;
        let l_full = dsc.albedo as f64 / PI * self.e_top as f64 * self.extinction(dsc.dir.z);
        if r_px < 0.9 {
            // a speck: the flux of a Lambertian sphere at this phase
            let alpha = (-s.dot(dsc.dir)).clamp(-1.0, 1.0).acos();
            let phi = (alpha.sin() + (PI - alpha) * alpha.cos()) / PI;
            let flux = l_full * PI * dsc.radius * dsc.radius * phi.max(0.0) * 2.0 / 3.0;
            splat(buf, proj, cx, cy, flux, tint(1.0, 0.95, 0.88));
            return;
        }
        let ext = (r_px + 2.0).ceil() as i64;
        for j in (cy.floor() as i64 - ext)..=(cy.floor() as i64 + ext) {
            for i in (cx.floor() as i64 - ext)..=(cx.floor() as i64 + ext) {
                if i < 0 || j < 0 || i >= proj.w as i64 || j >= proj.h as i64 {
                    continue;
                }
                let p = proj.dir(i as f64 + 0.5, j as f64 + 0.5);
                let q = p - dsc.dir * p.dot(dsc.dir);
                let rho = q.norm() / dsc.radius;
                let cov = ((1.0 - rho) * r_px + 0.5).clamp(0.0, 1.0);
                if cov <= 0.0 {
                    continue;
                }
                let w = (1.0 - rho.min(1.0) * rho.min(1.0)).sqrt();
                let n = q * (1.0 / dsc.radius) + (-dsc.dir) * w;
                let lam = n.dot(s).max(0.0);
                let l = (l_full * lam * cov) as f32;
                let px = &mut buf[j as usize * proj.w + i as usize];
                px[0] = px[0] * (1.0 - cov as f32) + l * 1.0;
                px[1] = px[1] * (1.0 - cov as f32) + l * 0.95;
                px[2] = px[2] * (1.0 - cov as f32) + l * 0.88;
            }
        }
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
        let ext = (r_px + 2.0).ceil() as i64;
        for j in (cy.floor() as i64 - ext)..=(cy.floor() as i64 + ext) {
            for i in (cx.floor() as i64 - ext)..=(cx.floor() as i64 + ext) {
                if i < 0 || j < 0 || i >= proj.w as i64 || j >= proj.h as i64 {
                    continue;
                }
                let p = proj.dir(i as f64 + 0.5, j as f64 + 0.5);
                let th = p.dot(self.sun).clamp(-1.0, 1.0).acos();
                let rho = th / self.sun_radius as f64;
                let cov = ((1.0 - rho) * r_px + 0.5).clamp(0.0, 1.0);
                if cov <= 0.0 {
                    continue;
                }
                let mu = (1.0 - rho.min(1.0).powi(2)).sqrt();
                let limb = 1.0 - 0.6 * (1.0 - mu);
                let l = (l0 * limb * cov) as f32;
                let px = &mut buf[j as usize * proj.w + i as usize];
                px[0] += l * self.dir_col[0];
                px[1] += l * self.dir_col[1];
                px[2] += l * self.dir_col[2];
            }
        }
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
mod tests {
    use super::*;
    use crate::astro::{BodyState, MarsFrame, Snapshot};
    use crate::chaos::Chaos;
    use crate::env::{orbit_r_au, sample_env, Surface};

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

    fn model(el_deg: f64, tau: f32) -> SkyModel {
        let site = Site { lon: 0.0, lat: 0.0, alt_m: 0.0 };
        let enu = crate::astro::enu(0.0, 0.0);
        // the sun at elevation `el` towards the east in the local frame: up = +x, east = +y
        let el = el_deg * DEG;
        let sun_dir = V3::new(el.sin(), el.cos(), 0.0);
        let sn = snap(sun_dir);
        let ls = 150.0;
        let sk = SkyState { unix: 1.6e9, sun_el: el, sun_az: PI / 2.0, ltst_h: 12.0 - el_deg / 15.0, ls_deg: ls, sun_au: orbit_r_au(ls), mars_year: 35, moon_lux: 0.0 };
        let mut env = sample_env(&site, &sk, &Surface::default(), &Chaos::deterministic());
        env.tau = tau;
        SkyModel::new(&site, &sk, &env, &sn, &enu, 7)
    }

    fn lum(c: Rgb) -> f32 {
        0.2126 * c[0] + 0.7152 * c[1] + 0.0722 * c[2]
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

    /// Local direction of the test star: 60 degrees above the western horizon (the test Sun is in the east).
    const STAR_LOCAL: V3 = V3 { x: -0.5, y: 0.0, z: 0.866_025_4 };

    /// A catalogue holding one star of magnitude `mag` in the direction `STAR_LOCAL`.
    fn one_star(m: &SkyModel, mag: f32) -> StarCatalog {
        let d = m.to_icrf.mulv(STAR_LOCAL);
        StarCatalog { stars: vec![crate::stars::Star { dir: [d.x as f32, d.y as f32, d.z as f32], mag, rgb: [1.0, 1.0, 1.0] }] }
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
}
