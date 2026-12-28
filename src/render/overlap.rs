use super::*;

/// A pure turn or a change of focal length at one point has no parallax. Only an
/// unfiltered ground pass is a source. Objects, the sky and lighting stay live.
pub(super) struct Overlap {
    source: Arc<GroundPass>,
    old: Projector,
    pinhole: Option<[V3; 3]>,
    shadows: Option<Arc<Shadows>>,
}

pub(super) struct Shadows {
    sun: Option<(f64, f64, f64)>,
    values: Vec<f32>,
}

impl GroundCache {
    pub(super) fn overlap(&self, ground: &Terrain, key: GroundKey, view: &Projector) -> Option<Overlap> {
        let detail = view.detail;
        if !detail.turning || detail.exact { return None; }
        let recent = self.recent.lock().unwrap_or_else(|e| e.into_inner());
        recent.iter().filter_map(|v| v.get()).find_map(|source| {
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
            let pinhole = (view.s == 1.0 && old.s == 1.0).then(|| {
                let axes = |v: V3| V3::new(v.dot(old.right) * old.f, -v.dot(old.up) * old.f, v.dot(old.fwd));
                [axes(view.fwd), axes(view.right) * view.f.recip(), axes(view.up) * view.f.recip()]
            });
            Some(Overlap { source, old, shadows: None, pinhole })
        })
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
            march.light(pass.material[k], || self.old.dir(i as f64 + 0.5, j as f64 + 0.5), steps).shadow
        }).collect();
        cancel.check()?;
        let shadows = Arc::new(Shadows { sun, values });
        drop(buffer);
        *pass.shadows.lock().unwrap_or_else(|e| e.into_inner()) = Some(crate::memcap::Cached::new(&shadows, bytes));
        self.shadows = Some(shadows);
        Some(())
    }

    #[inline]
    pub(super) fn sample(&self, view: &Projector, k: usize) -> Option<(Surface, GPix)> {
        if k == view.h / 2 * view.w + view.w / 2 { return None; }
        let (x, y) = ((k % view.w) as f64 + 0.5, (k / view.w) as f64 + 0.5);
        let (x, y) = if let Some([o, dx, dy]) = self.pinhole {
            let at = o + dx * (x - view.cx) - dy * (y - view.cy);
            if at.z <= 1e-6 { return None; }
            let inv = at.z.recip();
            (self.old.cx + at.x * inv, self.old.cy + at.y * inv)
        } else {
            self.old.project(view.dir(x, y))?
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
        let mut n: [f32; 3] = std::array::from_fn(|c| mix(m.map(|a| a.n[c])));
        let norm = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
        if norm < 0.5 { return None; }
        n.iter_mut().for_each(|c| *c /= norm);
        let hit = GPix {
            depth, h, n, surface_h: mix(m.map(|a| a.surface_h)), cell: mix(m.map(|a| a.cell)),
            alb: std::array::from_fn(|c| mix(m.map(|a| a.alb[c]))),
            shadow: match &self.shadows {
                Some(shadows) => mix(idx.map(|i| shadows.values[i])),
                None => mix(m.map(|a| a.shadow)),
            },
            ti: mix(m.map(|a| a.ti)), rough: mix(m.map(|a| a.rough)), rock: mix(m.map(|a| a.rock)),
        };
        Some((Surface { depth: depth as f64, h, cover: 1.0 }, hit))
    }
}
