//! Minimal NAIF DAF/SPK reader (segment types 2 and 3, Chebyshev) with on-demand record reads.

use crate::util::V3;
use std::fs::File;
use std::io;
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::sync::Mutex;

pub struct Segment {
    pub target: i32,
    pub center: i32,
    pub frame: i32,
    pub dtype: i32,
    pub start: f64,
    pub end: f64,
    data_begin: u64,
    init: f64,
    intlen: f64,
    rsize: usize,
    n: usize,
    cache: Mutex<Option<(usize, Vec<f64>)>>,
}

pub struct Spk {
    file: File,
    pub segments: Vec<Segment>,
}

fn f64_at(b: &[u8], off: usize) -> f64 {
    f64::from_le_bytes(b[off..off + 8].try_into().unwrap())
}
fn i32_at(b: &[u8], off: usize) -> i32 {
    i32::from_le_bytes(b[off..off + 4].try_into().unwrap())
}

fn bad(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.to_string())
}

impl Spk {
    pub fn open(path: &Path) -> io::Result<Spk> {
        let file = File::open(path)?;
        let mut rec = [0u8; 1024];
        file.read_exact_at(&mut rec, 0)?;
        if &rec[0..7] != b"DAF/SPK" {
            return Err(bad("not a DAF/SPK file"));
        }
        if &rec[88..96] != b"LTL-IEEE" {
            return Err(bad("only little-endian DAF files are supported"));
        }
        let nd = i32_at(&rec, 8) as usize;
        let ni = i32_at(&rec, 12) as usize;
        let mut next = i32_at(&rec, 76) as u64;
        let ss = nd + ni.div_ceil(2);
        let mut segments = Vec::new();
        while next != 0 {
            file.read_exact_at(&mut rec, (next - 1) * 1024)?;
            let following = f64_at(&rec, 0) as u64;
            let nsum = f64_at(&rec, 16) as usize;
            for i in 0..nsum {
                let off = 24 + i * ss * 8;
                let start = f64_at(&rec, off);
                let end = f64_at(&rec, off + 8);
                let ints = off + nd * 8;
                let (target, center, frame, dtype) = (
                    i32_at(&rec, ints),
                    i32_at(&rec, ints + 4),
                    i32_at(&rec, ints + 8),
                    i32_at(&rec, ints + 12),
                );
                let (a0, a1) = (i32_at(&rec, ints + 16) as u64, i32_at(&rec, ints + 20) as u64);
                if dtype != 2 && dtype != 3 {
                    continue;
                }
                let mut tail = [0u8; 32];
                file.read_exact_at(&mut tail, (a1 - 4) * 8)?;
                let (init, intlen, rsize, n) = (
                    f64_at(&tail, 0),
                    f64_at(&tail, 8),
                    f64_at(&tail, 16) as usize,
                    f64_at(&tail, 24) as usize,
                );
                segments.push(Segment {
                    target,
                    center,
                    frame,
                    dtype,
                    start,
                    end,
                    data_begin: (a0 - 1) * 8,
                    init,
                    intlen,
                    rsize,
                    n,
                    cache: Mutex::new(None),
                });
            }
            next = following;
        }
        Ok(Spk { file, segments })
    }

    /// Position (km) and velocity (km/s) of the segment target relative to its center.
    pub fn eval(&self, seg: &Segment, et: f64) -> Option<(V3, V3)> {
        if et < seg.start - 1e-6 || et > seg.end + 1e-6 {
            return None;
        }
        let idx = (((et - seg.init) / seg.intlen).floor() as i64).clamp(0, seg.n as i64 - 1) as usize;
        let mut guard = seg.cache.lock().ok()?;
        let hit = matches!(&*guard, Some((i, _)) if *i == idx);
        if !hit {
            let mut raw = vec![0u8; seg.rsize * 8];
            self.file
                .read_exact_at(&mut raw, seg.data_begin + (idx * seg.rsize * 8) as u64)
                .ok()?;
            let rec: Vec<f64> = raw.chunks_exact(8).map(|c| f64::from_le_bytes(c.try_into().unwrap())).collect();
            *guard = Some((idx, rec));
        }
        let rec = &guard.as_ref()?.1;
        let ncomp = if seg.dtype == 2 { 3 } else { 6 };
        let ncoef = (seg.rsize - 2) / ncomp;
        let (mid, rad) = (rec[0], rec[1]);
        let s = (et - mid) / rad;
        let mut t = vec![0.0; ncoef];
        let mut dt = vec![0.0; ncoef];
        t[0] = 1.0;
        if ncoef > 1 {
            t[1] = s;
            dt[1] = 1.0;
        }
        for k in 2..ncoef {
            t[k] = 2.0 * s * t[k - 1] - t[k - 2];
            dt[k] = 2.0 * t[k - 1] + 2.0 * s * dt[k - 1] - dt[k - 2];
        }
        let mut p = [0.0; 3];
        let mut v = [0.0; 3];
        for c in 0..3 {
            let base = 2 + c * ncoef;
            for k in 0..ncoef {
                p[c] += rec[base + k] * t[k];
                v[c] += rec[base + k] * dt[k] / rad;
            }
            if seg.dtype == 3 {
                let vb = 2 + (c + 3) * ncoef;
                v[c] = (0..ncoef).map(|k| rec[vb + k] * t[k]).sum();
            }
        }
        Some((V3::new(p[0], p[1], p[2]), V3::new(v[0], v[1], v[2])))
    }
}

/// A set of SPK kernels (planets + Mars satellites).
pub struct Ephemeris {
    kernels: Vec<Spk>,
}

impl Ephemeris {
    pub fn open(files: &[&Path]) -> io::Result<Ephemeris> {
        let mut kernels = Vec::new();
        for f in files {
            kernels.push(Spk::open(f)?);
        }
        if kernels.is_empty() {
            return Err(bad("no SPK kernels"));
        }
        Ok(Ephemeris { kernels })
    }

    fn find(&self, target: i32, et: f64) -> Option<(&Spk, &Segment)> {
        for k in self.kernels.iter().rev() {
            for s in k.segments.iter().rev() {
                if s.target == target && et >= s.start - 1e-6 && et <= s.end + 1e-6 {
                    return Some((k, s));
                }
            }
        }
        None
    }

    /// Position of `body` relative to the solar system barycenter, km (ICRF).
    pub fn ssb_pos(&self, body: i32, et: f64) -> Option<V3> {
        let mut b = body;
        let mut sum = V3::default();
        let mut guard = 0;
        while b != 0 {
            let (k, s) = self.find(b, et)?;
            sum = sum + k.eval(s, et)?.0;
            b = s.center;
            guard += 1;
            if guard > 8 {
                return None;
            }
        }
        Some(sum)
    }

    /// Position of `target` as seen from `observer`, km (ICRF).
    pub fn rel_pos(&self, target: i32, observer: i32, et: f64) -> Option<V3> {
        Some(self.ssb_pos(target, et)? - self.ssb_pos(observer, et)?)
    }

    /// Time coverage [start, end] of a body.
    pub fn coverage(&self, body: i32) -> Option<(f64, f64)> {
        let mut lo = f64::MAX;
        let mut hi = f64::MIN;
        for k in &self.kernels {
            for s in &k.segments {
                if s.target == body {
                    lo = lo.min(s.start);
                    hi = hi.max(s.end);
                }
            }
        }
        if lo < hi {
            Some((lo, hi))
        } else {
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::clock::*;
    use crate::util::AU_KM;

    pub fn kernels() -> Option<Ephemeris> {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("data/spice");
        let (a, b) = (dir.join("de440s.bsp"), dir.join("mar099s.bsp"));
        if !a.exists() || !b.exists() {
            eprintln!("skipped: SPICE kernels not downloaded");
            return None;
        }
        Ephemeris::open(&[&a, &b]).ok()
    }

    #[test]
    fn earth_mars_distance_at_2020_opposition() {
        let Some(e) = kernels() else { return };
        // closest approach of 2020-10-06 was 62.07 million km
        let mut best = f64::MAX;
        for h in 0..(4 * 24) {
            let t = unix_from_ymdhms(2020, 10, 4, 0, 0, 0.0) + h as f64 * 3600.0;
            let d = e.rel_pos(499, 399, et_from_unix(t)).or_else(|| e.rel_pos(4, 399, et_from_unix(t))).unwrap().norm();
            best = best.min(d);
        }
        assert!((best - 62.07e6).abs() < 0.15e6, "{}", best);
    }

    #[test]
    fn mars_distance_from_sun_is_plausible() {
        let Some(e) = kernels() else { return };
        for y in 1970..2027 {
            let et = et_from_unix(unix_from_ymdhms(y, 6, 1, 0, 0, 0.0));
            let d = e.rel_pos(4, 10, et).unwrap().norm() / AU_KM;
            assert!((1.37..1.68).contains(&d), "{} {}", y, d);
        }
    }

    #[test]
    fn phobos_orbit_radius() {
        let Some(e) = kernels() else { return };
        let et = et_from_unix(unix_from_ymdhms(2021, 2, 18, 20, 55, 0.0));
        let r = e.rel_pos(401, 4, et).unwrap().norm();
        assert!((9300.0..9500.0).contains(&r), "{}", r);
        let r = e.rel_pos(402, 4, et).unwrap().norm();
        assert!((23300.0..23600.0).contains(&r), "{}", r);
    }
}
