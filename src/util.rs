//! Small shared helpers: constants, 3-vectors/matrices, random numbers, hashing, noise, angle formatting.

use std::f64::consts::PI;
use std::ops::{Add, Mul, Neg, Sub};

pub const DEG: f64 = PI / 180.0;
pub const TAU: f64 = 2.0 * PI;
/// Reference radius used by the map products (equirectangular x = R * lon).
pub const R_MARS: f64 = 3_396_190.0;
/// Metres per degree on the map products (59274.6...).
pub const M_PER_DEG: f64 = R_MARS * DEG;
pub const MARS_G: f64 = 3.71;
pub const C_KM_S: f64 = 299_792.458;
pub const AU_KM: f64 = 149_597_870.7;
/// Length of a Martian solar day in seconds.
pub const SOL_S: f64 = 88_775.244;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct V3 {
    pub x: f64,
    pub y: f64,
    pub z: f64,
}

impl V3 {
    pub const fn new(x: f64, y: f64, z: f64) -> V3 {
        V3 { x, y, z }
    }
    pub fn dot(self, o: V3) -> f64 {
        self.x * o.x + self.y * o.y + self.z * o.z
    }
    pub fn cross(self, o: V3) -> V3 {
        V3::new(
            self.y * o.z - self.z * o.y,
            self.z * o.x - self.x * o.z,
            self.x * o.y - self.y * o.x,
        )
    }
    pub fn norm(self) -> f64 {
        self.dot(self).sqrt()
    }
    pub fn unit(self) -> V3 {
        let n = self.norm();
        if n > 0.0 {
            self * (1.0 / n)
        } else {
            self
        }
    }
}

impl Add for V3 {
    type Output = V3;
    fn add(self, o: V3) -> V3 {
        V3::new(self.x + o.x, self.y + o.y, self.z + o.z)
    }
}
impl Sub for V3 {
    type Output = V3;
    fn sub(self, o: V3) -> V3 {
        V3::new(self.x - o.x, self.y - o.y, self.z - o.z)
    }
}
impl Mul<f64> for V3 {
    type Output = V3;
    fn mul(self, k: f64) -> V3 {
        V3::new(self.x * k, self.y * k, self.z * k)
    }
}
impl Neg for V3 {
    type Output = V3;
    fn neg(self) -> V3 {
        V3::new(-self.x, -self.y, -self.z)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct M3(pub [[f64; 3]; 3]);

impl M3 {
    pub const IDENT: M3 = M3([[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]);
    /// Coordinate-frame rotation about X (SPICE `rotate` convention).
    pub fn rx(a: f64) -> M3 {
        let (s, c) = a.sin_cos();
        M3([[1.0, 0.0, 0.0], [0.0, c, s], [0.0, -s, c]])
    }
    /// Coordinate-frame rotation about Z (SPICE `rotate` convention).
    pub fn rz(a: f64) -> M3 {
        let (s, c) = a.sin_cos();
        M3([[c, s, 0.0], [-s, c, 0.0], [0.0, 0.0, 1.0]])
    }
    pub fn mul(&self, o: &M3) -> M3 {
        let mut r = [[0.0; 3]; 3];
        for (i, row) in r.iter_mut().enumerate() {
            for (j, cell) in row.iter_mut().enumerate() {
                *cell = (0..3).map(|k| self.0[i][k] * o.0[k][j]).sum();
            }
        }
        M3(r)
    }
    pub fn mulv(&self, v: V3) -> V3 {
        V3::new(
            self.0[0][0] * v.x + self.0[0][1] * v.y + self.0[0][2] * v.z,
            self.0[1][0] * v.x + self.0[1][1] * v.y + self.0[1][2] * v.z,
            self.0[2][0] * v.x + self.0[2][1] * v.y + self.0[2][2] * v.z,
        )
    }
    pub fn transpose(&self) -> M3 {
        let m = &self.0;
        M3([
            [m[0][0], m[1][0], m[2][0]],
            [m[0][1], m[1][1], m[2][1]],
            [m[0][2], m[1][2], m[2][2]],
        ])
    }
}

pub fn clampf(x: f32, lo: f32, hi: f32) -> f32 {
    if x < lo {
        lo
    } else if x > hi {
        hi
    } else {
        x
    }
}
pub fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}
pub fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = clampf((x - e0) / (e1 - e0), 0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}
/// Wrap to [0, 360).
pub fn wrap360(d: f64) -> f64 {
    let r = if d > -360.0 && d < 360.0 { d } else { d % 360.0 };
    let r = if r < 0.0 { r + 360.0 } else { r };
    // a tiny negative input rounds to exactly 360 above
    if r >= 360.0 {
        0.0
    } else {
        r
    }
}
/// Wrap to [-180, 180).
pub fn wrap180(d: f64) -> f64 {
    wrap360(d + 180.0) - 180.0
}

/// A number with at most `decimals` decimals and none of the zeros that would end them (12.5, not 12.50; 12, not 12.00).
pub fn trim_num(v: f64, decimals: usize) -> String {
    let t = format!("{:.*}", decimals, v);
    let t = if t.contains('.') { t.trim_end_matches('0').trim_end_matches('.') } else { t.as_str() };
    if t.is_empty() || t == "-" || t == "-0" {
        "0".to_string()
    } else {
        t.to_string()
    }
}

/// xorshift64* generator, deterministic and good enough for game randomness.
#[derive(Clone, Debug)]
pub struct Rng {
    s: u64,
}

impl Rng {
    pub fn new(seed: u64) -> Rng {
        let mut r = Rng {
            s: seed ^ 0x9E37_79B9_7F4A_7C15,
        };
        if r.s == 0 {
            r.s = 0x1234_5678_9ABC_DEF1;
        }
        for _ in 0..4 {
            r.next_u64();
        }
        r
    }
    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.s;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.s = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }
    pub fn f64(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }
    pub fn f32(&mut self) -> f32 {
        (self.next_u64() >> 40) as f32 / (1u32 << 24) as f32
    }
    pub fn range(&mut self, lo: f64, hi: f64) -> f64 {
        lo + (hi - lo) * self.f64()
    }
    pub fn below(&mut self, n: u32) -> u32 {
        if n == 0 {
            0
        } else {
            ((self.next_u64() >> 32) % n as u64) as u32
        }
    }
    pub fn chance(&mut self, p: f64) -> bool {
        self.f64() < p
    }
    /// Standard normal deviate (Box-Muller).
    pub fn gauss(&mut self) -> f32 {
        let u1 = self.f32().max(1e-7);
        let u2 = self.f32();
        (-2.0 * u1.ln()).sqrt() * (std::f32::consts::TAU * u2).cos()
    }
}

pub fn hash_u32(mut x: u32) -> u32 {
    x ^= x >> 16;
    x = x.wrapping_mul(0x7feb_352d);
    x ^= x >> 15;
    x = x.wrapping_mul(0x846c_a68b);
    x ^= x >> 16;
    x
}
pub fn hash2(ix: i64, iy: i64, seed: u32) -> u32 {
    let a = hash_u32((ix as u32) ^ hash_u32(seed).wrapping_mul(0x9E37_79B1));
    let b = hash_u32((iy as u32).wrapping_add(a).wrapping_add((ix >> 32) as u32 ^ 0x85eb_ca6b));
    hash_u32(a ^ b.wrapping_mul(0xc2b2_ae35) ^ ((iy >> 32) as u32))
}
/// Uniform in [0,1).
pub fn hash2f(ix: i64, iy: i64, seed: u32) -> f32 {
    (hash2(ix, iy, seed) >> 8) as f32 / 16_777_216.0
}

pub(crate) fn noise_corners(xi: f64, yi: f64, seed: u32) -> [f32; 4] {
    use std::cell::Cell;
    type Entry = Cell<Option<(u64, u64, u32, [f32; 4])>>;
    thread_local! {
        static CORNERS: [Entry; 256] = const { [const { Cell::new(None) }; 256] };
    }
    CORNERS.with(|slots| {
        let slot = &slots[(seed ^ (seed >> 16)) as u8 as usize];
        let (ix, iy) = (xi.to_bits(), yi.to_bits());
        if let Some((x, y, key, values)) = slot.get() {
            if (x, y, key) == (ix, iy, seed) {
                return values;
            }
        }
        let (x, y) = (xi as i64, yi as i64);
        let values = [hash2f(x, y, seed), hash2f(x + 1, y, seed), hash2f(x, y + 1, seed), hash2f(x + 1, y + 1, seed)];
        slot.set(Some((ix, iy, seed, values)));
        values
    })
}

/// Smooth value noise in [0,1].
pub fn vnoise(x: f64, y: f64, seed: u32) -> f32 {
    let xi = x.floor();
    let yi = y.floor();
    let fx = (x - xi) as f32;
    let fy = (y - yi) as f32;
    let ux = fx * fx * fx * (fx * (fx * 6.0 - 15.0) + 10.0);
    let uy = fy * fy * fy * (fy * (fy * 6.0 - 15.0) + 10.0);
    let [a, b, c, d] = noise_corners(xi, yi, seed);
    lerp(lerp(a, b, ux), lerp(c, d, ux), uy)
}

/// Fractal noise, roughly in [-1, 1]. `x`,`y` in units of the base feature size.
pub fn fbm(x: f64, y: f64, octaves: u32, gain: f32, seed: u32) -> f32 {
    let mut amp = 1.0f32;
    let mut sum = 0.0f32;
    let mut norm = 0.0f32;
    let mut f = 1.0f64;
    for o in 0..octaves {
        // rotate each octave to hide the lattice
        let (s, c) = (0.8f64, 0.6f64);
        let (rx, ry) = ((x * c - y * s) * f, (x * s + y * c) * f);
        sum += amp * (vnoise(rx + 17.3 * o as f64, ry + 91.7 * o as f64, seed.wrapping_add(o * 977)) * 2.0 - 1.0);
        norm += amp;
        amp *= gain;
        f *= 2.0;
    }
    sum / norm
}

/// "18°26'47.30"N" style text for a signed coordinate.
pub fn fmt_dms(deg: f64, pos: char, neg: char) -> String {
    let hemi = if deg < 0.0 { neg } else { pos };
    let a = deg.abs();
    let mut d = a.floor();
    let mut m = ((a - d) * 60.0).floor();
    let mut s = ((a - d) * 60.0 - m) * 60.0;
    if s >= 59.995 {
        s = 0.0;
        m += 1.0;
    }
    if m >= 60.0 {
        m = 0.0;
        d += 1.0;
    }
    format!("{:.0}\u{b0}{:02.0}'{:05.2}\"{}", d, m, s, hemi)
}

/// Parses decimal degrees ("-18.44", "18.44 S") or DMS ("18 26 47.3 S", "18°26'47.3\"S", "18d26m47.3sS").
/// `pos`/`neg` are the hemisphere letters (e.g. 'N','S'); `d`, `m` and `s` may stand for the degree, minute and second
/// marks (a latitude's `s` is the seconds mark when three numbers came before it and a hemisphere letter follows).
pub fn parse_dms(text: &str, pos: char, neg: char) -> Option<f64> {
    let mut sign = 1.0;
    let mut nums: Vec<f64> = Vec::new();
    let mut cur = String::new();
    let flush = |cur: &mut String, nums: &mut Vec<f64>| -> bool {
        if cur.is_empty() {
            return true;
        }
        let v = cur.parse::<f64>();
        cur.clear();
        match v {
            Ok(v) => {
                nums.push(v);
                true
            }
            Err(_) => false,
        }
    };
    let chars: Vec<char> = text.trim().chars().collect();
    for (i, &ch) in chars.iter().enumerate() {
        match ch {
            '0'..='9' | '.' => cur.push(ch),
            '-' => {
                if !cur.is_empty() && !flush(&mut cur, &mut nums) {
                    return None;
                }
                sign = -1.0;
            }
            '+' => {}
            c if c.eq_ignore_ascii_case(&pos) => {
                if !flush(&mut cur, &mut nums) {
                    return None;
                }
            }
            c if c.eq_ignore_ascii_case(&neg) => {
                if !flush(&mut cur, &mut nums) {
                    return None;
                }
                let next = chars[i + 1..].iter().find(|n| !n.is_whitespace());
                let seconds_mark = c.eq_ignore_ascii_case(&'s') && nums.len() == 3 && next.is_some_and(|n| n.eq_ignore_ascii_case(&pos) || n.eq_ignore_ascii_case(&neg));
                if !seconds_mark {
                    sign = -1.0;
                }
            }
            ' ' | '\t' | '\u{b0}' | '\'' | '"' | ':' | ',' | '\u{2032}' | '\u{2033}' | 'd' | 'D' | 'm' | 'M' | 's' | 'S' => {
                if !flush(&mut cur, &mut nums) {
                    return None;
                }
            }
            _ => return None,
        }
    }
    if !flush(&mut cur, &mut nums) || nums.is_empty() || nums.len() > 3 {
        return None;
    }
    let mut v = nums[0];
    if nums.len() > 1 {
        if nums[1] >= 60.0 {
            return None;
        }
        v += nums[1] / 60.0;
    }
    if nums.len() > 2 {
        if nums[2] >= 60.0 {
            return None;
        }
        v += nums[2] / 3600.0;
    }
    Some(sign * v)
}

/// Writes an 8-bit RGB (`channels` = 3) or RGBA (4) picture as PNG.
pub fn write_png(path: &std::path::Path, w: usize, h: usize, channels: usize, data: &[u8]) -> std::io::Result<()> {
    write_png_file(std::fs::File::create(path)?, w, h, channels, data)
}

pub(crate) fn write_png_file(file: std::fs::File, w: usize, h: usize, channels: usize, data: &[u8]) -> std::io::Result<()> {
    let file = std::io::BufWriter::new(file);
    let mut enc = png::Encoder::new(file, w as u32, h as u32);
    enc.set_color(if channels == 4 { png::ColorType::Rgba } else if channels == 1 { png::ColorType::Grayscale } else { png::ColorType::Rgb });
    enc.set_depth(png::BitDepth::Eight);
    let mut writer = enc.write_header().map_err(std::io::Error::other)?;
    writer.write_image_data(data).map_err(std::io::Error::other)?;
    writer.finish().map_err(std::io::Error::other)
}

/// Great-circle distance (m) and initial bearing (degrees clockwise from north, 0..360) on the Mars sphere.
pub fn dist_bearing(lon1: f64, lat1: f64, lon2: f64, lat2: f64) -> (f64, f64) {
    let (p1, p2) = (lat1 * DEG, lat2 * DEG);
    let dl = wrap180(lon2 - lon1) * DEG;
    let a = ((p2 - p1) / 2.0).sin().powi(2) + p1.cos() * p2.cos() * (dl / 2.0).sin().powi(2);
    let dist = 2.0 * R_MARS * a.sqrt().min(1.0).asin();
    let y = dl.sin() * p2.cos();
    let x = p1.cos() * p2.sin() - p1.sin() * p2.cos() * dl.cos();
    (dist, wrap360(y.atan2(x) / DEG))
}

/// Point reached from (lon, lat) after `dist` metres along `bearing` degrees; longitude wrapped to [-180, 180).
/// Done with vectors, so that it also works from a pole itself (the bearing is taken as at `lon`: from the north pole 0
/// leads away along meridian `lon` + 180, from the south pole along meridian `lon`).
pub fn destination(lon: f64, lat: f64, bearing: f64, dist: f64) -> (f64, f64) {
    let ((sl, cl), (sp, cp), (sb, cb), (sd, cd)) = ((lon * DEG).sin_cos(), (lat * DEG).sin_cos(), (bearing * DEG).sin_cos(), (dist / R_MARS).sin_cos());
    // position, north and east at the start
    let (p, n, e) = ([cp * cl, cp * sl, sp], [-sp * cl, -sp * sl, cp], [-sl, cl, 0.0]);
    let q: Vec<f64> = (0..3).map(|i| p[i] * cd + (n[i] * cb + e[i] * sb) * sd).collect();
    (wrap180(q[1].atan2(q[0]) / DEG), q[2].atan2(q[0].hypot(q[1])) / DEG)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn great_circle_helpers_round_trip() {
        let (d, b) = dist_bearing(10.0, 0.0, 11.0, 0.0);
        assert!((d - M_PER_DEG).abs() < 1.0 && (b - 90.0).abs() < 1e-6);
        let (d, b) = dist_bearing(179.5, 10.0, -179.5, 10.0);
        assert!(d > 0.9 * M_PER_DEG * 0.98 && d < 1.01 * M_PER_DEG);
        assert!((b - 90.0).abs() < 1.0);
        for (lon, lat, brg, dist) in [(137.4, -4.6, 33.0, 12_345.0), (-179.9, 60.0, 271.0, 80_000.0), (0.0, 89.0, 180.0, 5_000.0)] {
            let (lo, la) = destination(lon, lat, brg, dist);
            let (d, b) = dist_bearing(lon, lat, lo, la);
            assert!((d - dist).abs() < 1e-3, "{} vs {}", d, dist);
            assert!((b - brg).abs() < 1e-6 || (b - brg).abs() > 359.999);
        }
    }

    #[test]
    fn a_walk_from_a_pole_goes_along_the_meridian_of_its_bearing() {
        for (lat, north) in [(90.0, true), (-90.0, false)] {
            for lon in [0.0, 137.4, -170.0] {
                for bearing in [0.0, 45.0, 90.0, 180.0, 271.0] {
                    let (lo, la) = destination(lon, lat, bearing, 1_000.0);
                    assert!((la.abs() - (90.0 - 1_000.0 / M_PER_DEG)).abs() < 1e-9, "1 km from the pole: {}", la);
                    let (d, _) = dist_bearing(lon, lat, lo, la);
                    assert!((d - 1_000.0).abs() < 1e-3, "{} m", d);
                    // from the north pole bearing 0 leads along the meridian lon + 180 and the bearings turn against the longitudes;
                    // from the south pole it is the meridian lon, and the bearing is counted along the longitudes
                    let want = if north { lon + 180.0 - bearing } else { lon + bearing };
                    assert!(wrap180(lo - want).abs() < 1e-6, "pole {} lon {} bearing {}: {} vs {}", lat, lon, bearing, lo, want);
                }
            }
        }
        // from near a pole the way to the pole itself leads there
        let (lo, la) = destination(40.0, 90.0, 123.0, 2_500.0);
        let (d, b) = dist_bearing(lo, la, 0.0, 90.0);
        assert!((d - 2_500.0).abs() < 1e-3 && (b < 1e-6 || b > 360.0 - 1e-6), "{} m at {}", d, b);
        let (_, la2) = destination(lo, la, b, d);
        assert!((la2 - 90.0).abs() < 1e-9, "{}", la2);
        // and across it: a walk north along meridian 100 goes on along the opposite meridian, -80, after the pole
        let (lo, la) = destination(100.0, 89.999, 0.0, 200.0);
        assert!(wrap180(lo + 80.0).abs() < 1e-6 && (la - (90.0 - (200.0 - 0.001 * M_PER_DEG) / M_PER_DEG)).abs() < 1e-9, "{} {}", lo, la);
    }

    #[test]
    fn dms_roundtrip() {
        let v = parse_dms("18 26 47.3 N", 'N', 'S').unwrap();
        assert!((v - 18.446472).abs() < 1e-5);
        assert_eq!(fmt_dms(v, 'N', 'S'), "18\u{b0}26'47.30\"N");
        let w = parse_dms("77\u{b0}27'0\"E", 'E', 'W').unwrap();
        assert!((w - 77.45).abs() < 1e-9);
        assert!((parse_dms("5.5 S", 'N', 'S').unwrap() + 5.5).abs() < 1e-9);
        assert!((parse_dms("-137.44", 'E', 'W').unwrap() + 137.44).abs() < 1e-9);
        assert!(parse_dms("abc", 'N', 'S').is_none());
        assert!(parse_dms("10 61 0", 'N', 'S').is_none());
    }

    #[test]
    fn dms_accepts_letters_for_the_marks() {
        assert!((parse_dms("137d26m30sE", 'E', 'W').unwrap() - 137.441_666_7).abs() < 1e-6);
        assert!((parse_dms("137D26M30SW", 'E', 'W').unwrap() + 137.441_666_7).abs() < 1e-6);
        assert!((parse_dms("4d35m22sS", 'N', 'S').unwrap() + 4.589_444_4).abs() < 1e-6);
        assert!((parse_dms("4d35m22sN", 'N', 'S').unwrap() - 4.589_444_4).abs() < 1e-6);
        assert!((parse_dms("4 35 22 S", 'N', 'S').unwrap() + 4.589_444_4).abs() < 1e-6);
        assert!((parse_dms("18.44S", 'N', 'S').unwrap() + 18.44).abs() < 1e-9);
        assert!((parse_dms("18d26m47.3s", 'E', 'W').unwrap() - 18.446_472).abs() < 1e-5);
        assert_eq!(wrap360(-1e-15), 0.0);
        assert_eq!(wrap360(360.0), 0.0);
        assert!((wrap360(-90.0) - 270.0).abs() < 1e-12);
    }

    #[test]
    fn neighbouring_noise_cells_and_colliding_seeds_always_get_their_own_corners() {
        for seed in [7, 7, 0x10007 ^ 1, 7, u32::MAX, 7] {
            for (x, y) in [(-2, 0), (-1, 0), (-1, 0), (-1, -1), (0, 0), (1 << 32, -1 << 32), (1 << 52, -1 << 52), ((1 << 52) + 1, -1 << 52), (0, 0)] {
                let plain = [hash2f(x, y, seed), hash2f(x + 1, y, seed), hash2f(x, y + 1, seed), hash2f(x + 1, y + 1, seed)];
                assert_eq!(noise_corners(x as f64, y as f64, seed), plain);
            }
        }
    }

    #[test]
    fn noise_is_bounded_and_deterministic() {
        for i in 0..1000 {
            let x = i as f64 * 0.37;
            let v = fbm(x, x * 0.5, 5, 0.5, 7);
            assert!((-1.0..=1.0).contains(&v));
            assert_eq!(v, fbm(x, x * 0.5, 5, 0.5, 7));
        }
    }

    #[test]
    fn rng_is_uniformish() {
        let mut r = Rng::new(42);
        let mean: f64 = (0..10000).map(|_| r.f64()).sum::<f64>() / 10000.0;
        assert!((mean - 0.5).abs() < 0.02);
    }

    #[test]
    fn matrix_rotation_identity() {
        let m = M3::rz(0.7).mul(&M3::rx(0.3));
        let v = V3::new(1.0, 2.0, 3.0);
        let w = m.transpose().mulv(m.mulv(v));
        assert!((w - v).norm() < 1e-12);
    }
}
