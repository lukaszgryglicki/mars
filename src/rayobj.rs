//! Ray casting of the part lists of human-made objects (boxes, cylinders and spheres in object space).

use crate::objects::{Part, Shape};

#[derive(Clone, Copy, Debug)]
pub struct Hit {
    pub t: f32,
    pub n: [f32; 3],
    pub part: usize,
}

/// Nearest intersection of a ray (object space) with the parts; the origin must lie outside every part.
pub fn cast(parts: &[Part], o: [f32; 3], d: [f32; 3]) -> Option<Hit> {
    let mut best: Option<Hit> = None;
    for (i, p) in parts.iter().enumerate() {
        if let Some((t, n)) = hit_shape(&p.shape, o, d) {
            if best.is_none_or(|b| t < b.t) {
                best = Some(Hit { t, n, part: i });
            }
        }
    }
    best
}

fn hit_shape(s: &Shape, o: [f32; 3], d: [f32; 3]) -> Option<(f32, [f32; 3])> {
    match *s {
        Shape::Box { c, h } => hit_box(c, h, o, d),
        Shape::CylX { c, r, h } => hit_cyl(0, c, r, h, o, d),
        Shape::CylY { c, r, h } => hit_cyl(1, c, r, h, o, d),
        Shape::CylZ { c, r, h } => hit_cyl(2, c, r, h, o, d),
        Shape::Sphere { c, r } => hit_sphere(c, r, o, d),
    }
}

fn hit_box(c: [f32; 3], h: [f32; 3], o: [f32; 3], d: [f32; 3]) -> Option<(f32, [f32; 3])> {
    let (mut t0, mut t1) = (f32::NEG_INFINITY, f32::INFINITY);
    let mut n = [0.0f32; 3];
    for a in 0..3 {
        let (lo, hi) = (c[a] - h[a], c[a] + h[a]);
        if d[a].abs() < 1e-9 {
            if o[a] < lo || o[a] > hi {
                return None;
            }
            continue;
        }
        let inv = 1.0 / d[a];
        let (mut ta, mut tb) = ((lo - o[a]) * inv, (hi - o[a]) * inv);
        let mut sign = -1.0;
        if ta > tb {
            std::mem::swap(&mut ta, &mut tb);
            sign = 1.0;
        }
        if ta > t0 {
            t0 = ta;
            n = [0.0; 3];
            n[a] = sign;
        }
        t1 = t1.min(tb);
        if t0 > t1 {
            return None;
        }
    }
    if t0 > 1e-4 {
        Some((t0, n))
    } else {
        None
    }
}

fn hit_cyl(ax: usize, c: [f32; 3], r: f32, h: f32, o: [f32; 3], d: [f32; 3]) -> Option<(f32, [f32; 3])> {
    let (b, e) = match ax {
        0 => (1, 2),
        1 => (0, 2),
        _ => (0, 1),
    };
    let (ox, oy) = (o[b] - c[b], o[e] - c[e]);
    let (dx, dy) = (d[b], d[e]);
    let mut best: Option<(f32, [f32; 3])> = None;
    let a = dx * dx + dy * dy;
    if a > 1e-12 {
        let bb = ox * dx + oy * dy;
        let cc = ox * ox + oy * oy - r * r;
        let disc = bb * bb - a * cc;
        if disc >= 0.0 {
            let t = (-bb - disc.sqrt()) / a;
            if t > 1e-4 {
                let z = o[ax] + t * d[ax] - c[ax];
                if z.abs() <= h {
                    let mut n = [0.0f32; 3];
                    n[b] = (ox + t * dx) / r;
                    n[e] = (oy + t * dy) / r;
                    best = Some((t, n));
                }
            }
        }
    }
    if d[ax].abs() > 1e-9 {
        for sgn in [-1.0f32, 1.0] {
            let t = (c[ax] + sgn * h - o[ax]) / d[ax];
            if t > 1e-4 && best.is_none_or(|(bt, _)| t < bt) {
                let (x, y) = (ox + t * dx, oy + t * dy);
                if x * x + y * y <= r * r {
                    let mut n = [0.0f32; 3];
                    n[ax] = sgn;
                    best = Some((t, n));
                }
            }
        }
    }
    best
}

fn hit_sphere(c: [f32; 3], r: f32, o: [f32; 3], d: [f32; 3]) -> Option<(f32, [f32; 3])> {
    let oc = [o[0] - c[0], o[1] - c[1], o[2] - c[2]];
    let b = oc[0] * d[0] + oc[1] * d[1] + oc[2] * d[2];
    let cc = oc[0] * oc[0] + oc[1] * oc[1] + oc[2] * oc[2] - r * r;
    let disc = b * b - cc;
    if disc < 0.0 {
        return None;
    }
    let t = -b - disc.sqrt();
    if t <= 1e-4 {
        return None;
    }
    let p = [oc[0] + t * d[0], oc[1] + t * d[1], oc[2] + t * d[2]];
    Some((t, [p[0] / r, p[1] / r, p[2] / r]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::objects::Material;

    fn part(shape: Shape) -> Part {
        Part { shape, color: [0.5; 3], mat: Material::Paint, heat: 0.0 }
    }

    #[test]
    fn rays_hit_boxes_cylinders_and_spheres_with_the_right_normals() {
        let b = part(Shape::Box { c: [0.0, 0.0, 1.0], h: [1.0, 0.5, 0.5] });
        let hit = cast(&[b], [-5.0, 0.0, 1.0], [1.0, 0.0, 0.0]).unwrap();
        assert!((hit.t - 4.0).abs() < 1e-5 && hit.n == [-1.0, 0.0, 0.0]);
        assert!(cast(&[b], [-5.0, 2.0, 1.0], [1.0, 0.0, 0.0]).is_none());
        // from above onto the top face
        let hit = cast(&[b], [0.2, 0.1, 5.0], [0.0, 0.0, -1.0]).unwrap();
        assert!((hit.t - 3.5).abs() < 1e-5 && hit.n == [0.0, 0.0, 1.0]);

        let wheel = part(Shape::CylY { c: [0.0, 0.0, 0.5], r: 0.5, h: 0.2 });
        // from the side along x: hits the curved face
        let hit = cast(&[wheel], [-4.0, 0.0, 0.5], [1.0, 0.0, 0.0]).unwrap();
        assert!((hit.t - 3.5).abs() < 1e-5 && (hit.n[0] + 1.0).abs() < 1e-5);
        // along the axis: hits the cap
        let hit = cast(&[wheel], [0.1, -3.0, 0.5], [0.0, 1.0, 0.0]).unwrap();
        assert!((hit.t - 2.8).abs() < 1e-5 && hit.n == [0.0, -1.0, 0.0]);
        // misses beside the rim
        assert!(cast(&[wheel], [0.7, -3.0, 0.5], [0.0, 1.0, 0.0]).is_none());

        let ball = part(Shape::Sphere { c: [0.0, 0.0, 2.0], r: 1.0 });
        let hit = cast(&[ball], [0.0, -6.0, 2.0], [0.0, 1.0, 0.0]).unwrap();
        assert!((hit.t - 5.0).abs() < 1e-5 && (hit.n[1] + 1.0).abs() < 1e-5);

        // the nearest part wins
        let near = cast(&[ball, b], [-9.0, 0.0, 1.5], [1.0, 0.0, 0.0]).unwrap();
        assert_eq!(near.part, 1, "the box face at x=-1 is closer than the sphere");
    }
}
