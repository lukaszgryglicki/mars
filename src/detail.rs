use crate::util::V3;

#[derive(Default)]
pub(crate) struct Cancel(std::sync::atomic::AtomicBool);

impl Cancel {
    pub fn stop(&self) {
        self.0.store(true, std::sync::atomic::Ordering::Relaxed);
    }

    pub fn stopped(&self) -> bool {
        self.0.load(std::sync::atomic::Ordering::Relaxed)
    }

    pub fn check(&self) -> Option<()> {
        (!self.stopped()).then_some(())
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Level {
    pub scale: f64,
    pub seconds: f64,
    pub fetch: bool,
}

impl Default for Level {
    fn default() -> Self {
        Self { scale: 1.0, seconds: f64::INFINITY, fetch: true }
    }
}

impl Level {
    pub fn combine(self, movement: Self) -> Self {
        Self {
            scale: self.scale.max(movement.scale),
            seconds: self.seconds.min(movement.seconds),
            fetch: self.fetch && movement.fetch,
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Detail {
    pub ground: Level,
    pub sky: Level,
    pub body: Level,
    pub sky_epoch: Option<u64>,
    pub orbit_moving: bool,
}

#[derive(Clone, Copy)]
pub(crate) struct Field {
    pub centre: V3,
    pub right: V3,
    pub width: f64,
    pub pixels: (usize, usize),
}

#[derive(Default)]
pub(crate) struct Motion {
    last: Option<(f64, Field)>,
    level: Level,
    since: Option<f64>,
    peak: f64,
}

impl Motion {
    pub fn sample(&mut self, now: f64, field: Field, initial_speed: f64, time: f64) -> Level {
        self.displaced(now, field, initial_speed, time, V3::default(), 0.0)
    }

    pub fn displaced(&mut self, now: f64, field: Field, initial_speed: f64, time: f64, drift: V3, radial: f64) -> Level {
        let dt = self.last.map_or(0.0, |(at, _)| now - at);
        let width = field.width.max(1e-12);
        let speed = match self.last {
            Some((_, prev)) if dt > 0.0 => {
                let shift = (field.centre - prev.centre + drift).norm();
                let twist = (field.right - prev.right).norm() * 0.5 * width;
                let zoom = (prev.width - field.width).abs() * 0.5;
                shift.max(twist).max(zoom).max(radial) / dt
            }
            _ => initial_speed,
        };
        self.last = Some((now, field));
        let (w, h) = field.pixels;
        let rate = speed * w.max(1) as f64 / width;
        let seconds = if rate > 0.0 { w.min(h).max(1) as f64 / rate } else { f64::INFINITY };
        // One footprint of motion over T/48, with a shorter release delay than the useful-view horizon.
        let blur = (rate * time / 48.0).clamp(1.0, 1_048_576.0);
        let mut scale = self.level.scale;
        if blur > scale * 1.2 {
            scale = 2.0f64.powf((blur.log2() * 2.0).round() * 0.5);
            self.since = None;
        } else if blur < scale * 0.8 {
            let since = *self.since.get_or_insert_with(|| {
                self.peak = scale;
                now - dt.min(time / 32.0)
            });
            let progress = ((now - since) * 8.0 / time).clamp(0.0, 1.0);
            let log = self.peak.log2() * (1.0 - progress) + blur.log2() * progress;
            scale = 2.0f64.powf((log * 2.0).round() * 0.5);
        } else {
            self.since = None;
        }
        let fetch = seconds >= time * if self.level.fetch { 1.0 } else { 1.125 }
            && (scale <= 1.0 || blur > 1.0);
        self.level = Level { scale, seconds, fetch };
        self.level
    }
}

pub(crate) struct Grid {
    width: usize,
    xs: Vec<usize>,
    ys: Vec<usize>,
    cols: Vec<(usize, f32)>,
    rows: Vec<(usize, f32)>,
}

impl Grid {
    pub fn spacing(w: usize, h: usize, scale: f64) -> usize {
        ((0.75 * scale).round() as usize).clamp(1, (w / 96).min(h / 50).clamp(1, 20))
    }

    pub fn moving(w: usize, h: usize, scale: f64) -> Option<Self> {
        let step = Self::spacing(w, h, scale);
        if step == 1 { return None; }
        let axis = |n: usize| {
            let mut knots: Vec<_> = (0..n - 1).step_by(step).collect();
            knots.push(n / 2);
            knots.push(n - 1);
            knots.sort_unstable();
            knots.dedup();
            let mut i = 0;
            let pixels = (0..n).map(|p| {
                if i + 2 < knots.len() && p >= knots[i + 1] { i += 1; }
                (i, (p - knots[i]) as f32 / (knots[i + 1] - knots[i]) as f32)
            }).collect();
            (knots, pixels)
        };
        let (xs, cols) = axis(w);
        let (ys, rows) = axis(h);
        Some(Self { width: w, xs, ys, cols, rows })
    }

    pub fn len(&self) -> usize { self.xs.len() * self.ys.len() }

    pub fn index(&self, n: usize) -> usize {
        self.ys[n / self.xs.len()] * self.width + self.xs[n % self.xs.len()]
    }

    #[inline]
    pub fn corners(&self, pixel: usize) -> ([usize; 4], Blend) {
        let (x, tx) = self.cols[pixel % self.width];
        let (y, ty) = self.rows[pixel / self.width];
        let w = self.xs.len();
        let k = y * w + x;
        ([k, k + 1, k + w, k + w + 1], Blend(tx, ty))
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Blend(f32, f32);

impl Blend {
    pub fn weights(self) -> [f32; 4] {
        let (x, y) = (self.0, self.1);
        [(1.0 - x) * (1.0 - y), x * (1.0 - y), (1.0 - x) * y, x * y]
    }

    #[inline]
    pub fn mix(self, [a, b, c, d]: [f32; 4]) -> f32 {
        use crate::util::lerp;
        lerp(lerp(a, b, self.0), lerp(c, d, self.0), self.1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn field(x: f64, width: f64, w: usize) -> Field {
        Field { centre: V3::new(x, 0.0, 0.0), right: V3::new(0.0, 1.0, 0.0), width, pixels: (w, w / 2) }
    }

    #[test]
    fn relative_motion_filters_fast_features_and_recovers_before_the_horizon() {
        for t in [1.5, 3.0, 6.0] {
            let mut motion = Motion::default();
            let fast = motion.sample(0.0, field(0.0, 10_000.0, 640), 3000.0, t);
            assert!(fast.scale > 1.0 && fast.fetch == (t < 5.0 / 3.0));
            let fast = motion.sample(t / 20.0, field(1000.0, 10_000.0, 640), 0.0, t);
            assert!(!fast.fetch && fast.scale > 1.0);
            let mut levels = Vec::new();
            for i in 1..=16 {
                let v = motion.sample(t * (0.05 + i as f64 / 80.0), field(1000.0, 10_000.0, 640), 0.0, t);
                levels.push(v.scale);
                if i == 16 {
                    assert!(v.fetch && v.scale == 1.0);
                }
            }
            assert!(levels.windows(2).all(|p| p[0] >= p[1]));
            eprintln!("T={t} moving {fast:?}, stopped {levels:?}");
        }
    }

    #[test]
    fn thresholds_do_not_chatter_and_t_applies_to_every_resolution() {
        let first = |w, width, time| Motion::default().sample(0.0, field(0.0, width, w), 1.0, time);
        assert!(first(2048, 20.0, 3.0).scale > first(640, 20.0, 3.0).scale);
        assert!(first(640, 20.0, 3.0).scale > first(640, 100.0, 3.0).scale);
        assert!(first(640, 20.0, 3.0).scale < first(640, 20.0, 6.0).scale);
        for time in [1.5, 3.0, 6.0] {
            let mut m = Motion::default();
            let dt = time / 60.0;
            let threshold = 3.0 / time;
            let mut x = 0.0;
            let initial = m.sample(0.0, field(x, 6.0, 640), threshold * 1.01, time);
            assert!(!initial.fetch && initial.scale > 1.0);
            for i in 1..=30 {
                let speed = threshold * if i % 2 == 0 { 1.01 } else { 0.99 };
                x += dt * speed;
                let v = m.sample(i as f64 * dt, field(x, 6.0, 640), 0.0, time);
                assert_eq!(v.seconds > time, i % 2 == 1);
                assert!(!v.fetch && v.scale == initial.scale);
            }
            x += dt * threshold * 0.8;
            let slow = m.sample(31.0 * dt, field(x, 6.0, 640), 0.0, time);
            assert!(slow.fetch && slow.seconds > time);
            eprintln!("T={time} crossing {initial:?}, slowed {slow:?}");
        }
    }

    #[test]
    fn motion_samples_include_the_edges_and_target_and_blend_without_steps() {
        for (w, h) in [(640, 336), (801, 421), (2048, 1075)] {
            assert!(Grid::moving(w, h, 1.0).is_none());
            let g = Grid::moving(w, h, 12.0).unwrap();
            assert!(g.len() < w * h / 20);
            let samples: Vec<_> = (0..g.len()).map(|n| g.index(n)).collect();
            for k in [0, w - 1, (h / 2) * w + w / 2, w * (h - 1), w * h - 1] {
                assert!(samples.contains(&k));
            }
            for k in (0..w * h).step_by(13) {
                let (idx, blend) = g.corners(k);
                let x = blend.mix(idx.map(|i| (samples[i] % w) as f32));
                let y = blend.mix(idx.map(|i| (samples[i] / w) as f32));
                assert!((x - (k % w) as f32).abs() < 0.001 && (y - (k / w) as f32).abs() < 0.001);
            }
        }
    }

}
