use super::*;

/// A pure turn or a change of focal length at one point has no parallax. Only an
/// unfiltered ground pass is a source. Objects, the sky and lighting stay live.
pub(super) struct Overlap {
    source: Arc<GroundPass>,
    old: Projector,
    remap: Remap,
    shadows: Option<Arc<Shadows>>,
}

pub(super) struct Shadows {
    sun: Option<(f64, f64, f64)>,
    values: Vec<f32>,
}

enum Remap {
    Pinhole([V3; 3]),
    Wide(Lens),
}

// The previous lens's radius divided by sin(angle) is smooth in 1 − cos(angle), even at the centre.
struct Lens {
    _memory: crate::memcap::Hold,
    step: f64,
    radii: Vec<f64>,
}

impl Lens {
    const N: usize = 2048;

    fn new(old: &Projector) -> Self {
        let bytes = (Self::N + 1) * std::mem::size_of::<f64>();
        let memory = crate::memcap::reserve(crate::memcap::Work::Frame, bytes);
        let step = Self::N as f64 / (1.0 - old.corner_angle().cos());
        let radii = (0..=Self::N).map(|i| {
            let theta = (1.0 - i as f64 / step).acos();
            if i == 0 { old.f } else { old.f / old.s * (theta * old.s).tan() / theta.sin() }
        }).collect();
        Self { step, radii, _memory: memory }
    }

    #[inline]
    fn project(&self, old: &Projector, dir: V3) -> Option<(f64, f64)> {
        let p = (1.0 - dir.dot(old.fwd)).max(0.0) * self.step;
        let j = p as usize;
        if j >= Self::N { return None; }
        let r = self.radii[j] + (self.radii[j + 1] - self.radii[j]) * (p - j as f64);
        Some((old.cx + r * dir.dot(old.right), old.cy - r * dir.dot(old.up)))
    }
}

// Bound both Catmull-Rom corrections by the four inner samples to avoid ringing.
#[inline]
fn cubic([a, b, c, d]: [f32; 4], [l0, r0, l1, r1, u0, u1, d0, d1]: [f32; 8], s: f32, t: f32) -> f32 {
    let correction = |l: f32, x: f32, y: f32, r: f32, p: f32| 0.5 * p * (1.0 - p) * lerp(2.0 * x - y - l, 2.0 * y - x - r, p);
    let (top, bottom) = (lerp(a, b, s), lerp(c, d, s));
    let dx = correction(lerp(l0, l1, t), lerp(a, c, t), lerp(b, d, t), lerp(r0, r1, t), s);
    let dy = correction(lerp(u0, u1, s), top, bottom, lerp(d0, d1, s), t);
    (lerp(top, bottom, t) + dx + dy).clamp(a.min(b).min(c.min(d)), a.max(b).max(c.max(d)))
}

impl GroundCache {
    pub(super) fn overlap(&self, ground: &Terrain, key: GroundKey, view: &Projector) -> Option<Overlap> {
        let detail = view.detail;
        if !detail.turning || detail.exact { return None; }
        let recent = self.recent.lock().unwrap_or_else(|e| e.into_inner());
        let (source, old) = recent.iter().filter_map(|v| v.get()).find_map(|source| {
            let from = source.key;
            let (a, b) = (from.camera, key.camera);
            if source.preview || from.scale != 1.0 || !source.ground_seen || from.analysis != key.analysis
                || from.range != key.range || from.size != key.size || (a.x, a.y, a.z) != (b.x, b.y, b.z)
                || !source.stamp.matches(ground) {
                return None;
            }
            let old = Projector::new(a.yaw, a.pitch, a.fov, from.size.0, from.size.1);
            let (x, y) = old.project(view.fwd)?;
            if !(0.7..=1.5).contains(&(view.f / old.f)) || (x - old.cx).abs() > old.cx || (y - old.cy).abs() > old.cy {
                return None;
            }
            Some((source, old))
        })?;
        drop(recent);
        let remap = if view.s == 1.0 && old.s == 1.0 {
            let axes = |v: V3| V3::new(v.dot(old.right) * old.f, -v.dot(old.up) * old.f, v.dot(old.fwd));
            Remap::Pinhole([axes(view.fwd), axes(view.right) * view.f.recip(), axes(view.up) * view.f.recip()])
        } else {
            Remap::Wide(Lens::new(&old))
        };
        Some(Overlap { source, old, shadows: None, remap })
    }
}

impl Overlap {
    pub(super) fn relight(&mut self, march: &March, cancel: &crate::detail::Cancel) -> Option<()> {
        let sun = march.sun();
        let pass = &self.source;
        if sun == pass.sun { return Some(()); }
        self.shadows = pass.shadows.lock().unwrap_or_else(|e| e.into_inner()).as_ref()
            .and_then(|s| s.get()).filter(|s| s.sun == sun);
        if self.shadows.is_some() { return Some(()); }
        let bytes = pass.material.len() * std::mem::size_of::<f32>();
        let buffer = crate::memcap::reserve(crate::memcap::Work::Frame, bytes);
        let light = sun.map(|_| march.sunlight(&self.old, pass));
        let w = self.old.w;
        let groups = w.div_ceil(SUN_GROUP);
        let values = (0..pass.material.len()).into_par_iter().map(|k| {
            if cancel.stopped() || pass.surfaces[k].depth < 0.0 { return 0.0; }
            let (i, j) = (k % w, k / w);
            let steps = light.as_ref().map_or(0, |s| s.steps[j * groups + i / SUN_GROUP]);
            march.light(pass.material[k], || march.rays.dir(&self.old, i, j), steps).shadow
        }).collect();
        cancel.check()?;
        let shadows = Arc::new(Shadows { sun, values });
        drop(buffer);
        *pass.shadows.lock().unwrap_or_else(|e| e.into_inner()) = Some(crate::memcap::Cached::new(&shadows, bytes));
        self.shadows = Some(shadows);
        Some(())
    }

    #[inline]
    pub(super) fn sample(&self, view: &Projector, rays: &PixelRays, k: usize) -> Option<(Surface, GPix)> {
        if k == view.h / 2 * view.w + view.w / 2 { return None; }
        let (i, j) = (k % view.w, k / view.w);
        let (x, y) = match &self.remap {
            Remap::Pinhole([o, dx, dy]) => {
                let at = *o + *dx * (i as f64 + 0.5 - view.cx) - *dy * (j as f64 + 0.5 - view.cy);
                if at.z <= 1e-6 { return None; }
                let inv = at.z.recip();
                (self.old.cx + at.x * inv, self.old.cy + at.y * inv)
            }
            Remap::Wide(lens) => lens.project(&self.old, rays.dir(view, i, j))?,
        };
        let (u, v) = (x - 0.5, y - 0.5);
        let w = self.old.w;
        if !(u >= 0.0 && v >= 0.0 && u < (w - 1) as f64 && v < (self.old.h - 1) as f64) { return None; }
        let (i, j) = (u as usize, v as usize);
        let (s, t) = ((u - i as f64) as f32, (v - j as f64) as f32);
        let z = j * w + i;
        let idx = [z, z + 1, z + w, z + w + 1];
        let surface = idx.map(|i| self.source.surfaces[i]);
        if surface.iter().all(|a| a.depth < 0.0) {
            return Some((Surface::SKY, GPix::default()));
        }
        if surface.iter().any(|a| a.cover < 0.999 || a.depth <= 0.0) { return None; }
        let lo = surface.iter().map(|a| a.depth).fold(f64::INFINITY, f64::min);
        if surface.iter().any(|a| a.depth > lo * 1.05) { return None; }
        let mix = |[a, b, c, d]: [f32; 4]| lerp(lerp(a, b, s), lerp(c, d, s), t);
        let depth = mix(surface.map(|a| (a.depth as f32).recip())).recip();
        let h = mix(surface.map(|a| a.h));
        let m = idx.map(|i| &self.source.material[i]);
        let outer = if matches!(self.remap, Remap::Wide(_)) && i > 0 && j > 0 && i + 2 < w && j + 2 < self.old.h {
            let ring = [z - 1, z + 2, z + w - 1, z + w + 2, z - w, z + 1 - w, z + 2 * w, z + 2 * w + 1];
            let continuous = ring.iter().all(|&k| {
                let v = self.source.surfaces[k];
                v.cover >= 0.999 && v.depth >= lo * 0.95 && v.depth <= lo * 1.05
            });
            continuous.then(|| ring.map(|k| &self.source.material[k]))
        } else {
            None
        };
        let filter = |get: fn(&GPix) -> f32| {
            let inner = m.map(get);
            let Some(ring) = outer else { return mix(inner) };
            cubic(inner, ring.map(get), s, t)
        };
        let mut n = [filter(|a| a.n[0]), filter(|a| a.n[1]), filter(|a| a.n[2])];
        let norm = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
        if norm < 0.5 { return None; }
        n.iter_mut().for_each(|c| *c /= norm);
        let hit = GPix {
            depth, h, n, surface_h: mix(m.map(|a| a.surface_h)), cell: mix(m.map(|a| a.cell)),
            alb: [filter(|a| a.alb[0]), filter(|a| a.alb[1]), filter(|a| a.alb[2])],
            shadow: match &self.shadows {
                Some(shadows) => mix(idx.map(|i| shadows.values[i])),
                None => mix(m.map(|a| a.shadow)),
            },
            ti: mix(m.map(|a| a.ti)), rough: mix(m.map(|a| a.rough)), rock: mix(m.map(|a| a.rock)),
        };
        Some((Surface { depth: depth as f64, h, cover: 1.0 }, hit))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wide_turn_reprojection_tracks_the_lens_to_a_thousandth_of_a_pixel() {
        for (w, h) in [(480, 252), (1024, 538), (2048, 1075), (2048, 1536)] {
            for (from, to) in [(180.0, 180.0), (180.0, 144.0), (130.0, 179.0), (110.01, 110.0), (96.0, 125.0)] {
                let old = Projector::new(0.31, -1.42, from * DEG, w, h);
                let view = Projector::new(0.37, -1.31, to * DEG, w, h).rolled(0.032);
                let lens = Lens::new(&old);
                let mut inside = 0;
                for y in 0..=32 {
                    for x in 0..=64 {
                        let (x, y) = (0.5 + (w - 1) as f64 * x as f64 / 64.0, 0.5 + (h - 1) as f64 * y as f64 / 32.0);
                        let expected = old.project(view.dir(x, y));
                        let actual = lens.project(&old, view.dir(x, y));
                        let visible = |(u, v): (f64, f64)| (0.5..w as f64 - 0.5).contains(&u) && (0.5..h as f64 - 0.5).contains(&v);
                        if !expected.is_some_and(visible) && !actual.is_some_and(visible) { continue; }
                        let (u, v) = expected.unwrap();
                        let (a, b) = actual.unwrap();
                        assert!((a - u).hypot(b - v) < 0.001, "{w} {from} -> {to} at {x},{y}");
                        inside += 1;
                    }
                }
                assert!(inside > 500);
            }
        }
    }

    #[test]
    fn cubic_recovers_curvature_without_ringing() {
        let f = |x: f32, y: f32| 0.2 * (x * x + y * y) + 0.1 * x * y;
        let outer = [f(-1.0, 0.0), f(2.0, 0.0), f(-1.0, 1.0), f(2.0, 1.0), f(0.0, -1.0), f(1.0, -1.0), f(0.0, 2.0), f(1.0, 2.0)];
        for i in 0..=16 {
            for j in 0..=16 {
                let (s, t) = (i as f32 / 16.0, j as f32 / 16.0);
                assert!((cubic([0.0, 0.2, 0.2, 0.5], outer, s, t) - f(s, t)).abs() < 1e-6);
                assert_eq!(cubic([0.4; 4], outer, s, t), 0.4);
            }
        }
    }
}
