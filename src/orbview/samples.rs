use super::*;

#[derive(Clone, Copy)]
pub(super) struct Point<'a> {
    pub gen: &'a Generator,
    pub frame: crate::terrain::World,
    pub x: f64,
    pub y: f64,
    pub north: (f64, f64),
    pub cell: f64,
    pub height: f32,
    pub rocky: bool,
    pub alb: [f32; 3],
    pub ti: f32,
}

#[derive(Clone, Copy)]
pub(super) enum Sample<'a> {
    Ready(Ray),
    Near(Intersection<'a>, Point<'a>),
}

impl Intersection<'_> {
    pub(super) fn with_normal(self, n: V3) -> GroundHit {
        let Self { t_km, lon, lat, h_m, fp_m, .. } = self;
        let e = enu(lon, lat);
        let n_local = [n.x as f32, n.y as f32, n.z as f32];
        let n_bf = (e.e * n.x + e.n * n.y + e.u * n.z).unit();
        GroundHit { t_km, lon, lat, h_m, fp_m, up: e.u, n_local, n_bf }
    }
}

impl<'a> Point<'a> {
    // Use the physical spacing of the hits and never cross a seam or a steep edge.
    pub(super) fn gradient(&self, adj: [&Sample<'a>; 4]) -> Option<(f64, f64)> {
        if self.rocky { return None; }
        let delta = |sample: &Sample| -> Option<V3> {
            let Sample::Near(_, p) = sample else { return None };
            if p.rocky || !std::ptr::eq(p.gen, self.gen) || p.frame.lon0 != self.frame.lon0 || p.frame.lat0 != self.frame.lat0 || (p.cell - self.cell).abs() > 1e-4 * self.cell {
                return None;
            }
            let (x, y) = (p.x - self.x, p.y - self.y);
            let d = self.cell.max(0.1);
            if (p.height - self.height).abs() as f64 > 0.12 * d || x.abs().min(y.abs()) > 0.02 * d || (x.abs().max(y.abs()) - d).abs() > 0.02 * d {
                return None;
            }
            Some(V3::new(x, y, (p.height - self.height) as f64))
        };
        let a = delta(adj[1])? - delta(adj[0])?;
        let b = delta(adj[3])? - delta(adj[2])?;
        let det = a.x * b.y - a.y * b.x;
        if det.abs() < 3.8 * self.cell * self.cell {
            return None;
        }
        Some(((a.z * b.y - a.y * b.z) / det, (a.x * b.z - a.z * b.x) / det))
    }

    pub(super) fn normal(&self, sm: &mut Option<Sampler<'a>>, adj: Option<[&Sample<'a>; 4]>) -> V3 {
        let (hx, hy) = adj.and_then(|a| self.gradient(a)).unwrap_or_else(|| {
            let sm = sm.get_or_insert_with(|| self.gen.ctx.sampler());
            let mut height = |x, y| self.gen.height_in(&self.frame, x, y, self.cell, sm);
            let (x, y, d) = (self.x, self.y, self.cell.max(0.1));
            let hx = (height(x + d, y) - height(x - d, y)) as f64 / (2.0 * d);
            let hy = (height(x, y + d) - height(x, y - d)) as f64 / (2.0 * d);
            (hx, hy)
        });
        let (s, k) = self.north;
        V3::new(-hx * k - hy * s, hx * s - hy * k, 1.0).unit()
    }
}

impl<'a> Sample<'a> {
    pub(super) fn resolve(&self, sm: &mut Option<Sampler<'a>>, adj: Option<[&Sample<'a>; 4]>) -> Ray {
        match *self {
            Self::Ready(v) => v,
            Self::Near(hit, p) => Ray::Ground(hit.with_normal(p.normal(sm, adj)), p.alb, p.ti),
        }
    }
}

impl OrbitScene<'_> {
    pub(super) fn close_grid(&self, proj: &Projector) -> bool {
        if proj.detail.ground.scale != 1.0 || !proj.detail.orbit_moving || proj.w < 3 || proj.h < 3 || proj.fwd.z > -0.98 || self.ground.gens.is_empty() {
            return false;
        }
        let Some(hit) = cast(&self.ground, self.fix.pos, self.to_bf(proj.fwd), 1.0 / proj.f).hit else { return false };
        (0.098..=GEN_FP_M).contains(&hit.fp_m) && self.ground.gens.iter().any(|g| within_near(g, hit.lon, hit.lat))
            && !matches!(hit.src, Src::Terrain(_))
    }

    pub(super) fn close_pixels<T: Copy + Send>(&self, proj: &Projector, cancel: &crate::detail::Cancel, empty: T, shade: impl Fn(usize, Ray) -> T + Sync) -> Vec<T> {
        let (w, h) = (proj.w, proj.h);
        let rows = h.div_ceil(2 * rayon::current_num_threads()).max(4);
        let mut out = vec![empty; w * h];
        out.par_chunks_mut(w * rows).enumerate().for_each(|(band, dest)| {
            if cancel.stopped() { return; }
            let start = band * rows;
            let _memory = crate::memcap::reserve(crate::memcap::Work::Frame, 3 * w * std::mem::size_of::<Sample>());
            let mut sm = None;
            let mut src = vec![Sample::Ready(Ray::Sky(None)); 3 * w];
            for j in start.saturating_sub(1)..=start + dest.len() / w {
                if cancel.stopped() { return; }
                if j < h {
                    for (i, sample) in src[j % 3 * w..][..w].iter_mut().enumerate() {
                        let (x, y) = (i as f64 + 0.5, j as f64 + 0.5);
                        *sample = self.sample(self.to_bf(proj.dir(x, y)), proj.footprint(x, y), &mut sm);
                    }
                }
                if j <= start { continue; }
                let row = (j - 1) % 3 * w;
                let edge = j == 1 || j == h;
                for (i, d) in dest[(j - 1 - start) * w..][..w].iter_mut().enumerate() {
                    let k = row + i;
                    let around = (!edge && i > 0 && i + 1 < w).then(|| [&src[k - 1], &src[k + 1], &src[(j - 2) % 3 * w + i], &src[j % 3 * w + i]]);
                    let ray = src[k].resolve(&mut sm, around);
                    *d = shade((j - 1) * w + i, ray);
                }
            }
        });
        out
    }
}
