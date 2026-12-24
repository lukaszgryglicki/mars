//! Minimal NAIF DAF/SPK reader (segment types 2 and 3, Chebyshev) with on-demand record reads.

use crate::util::V3;
use std::collections::HashSet;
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

/// A DAF record is 1024 bytes and an address is a count of 8-byte words, from 1.
const RECORD: u64 = 1024;
/// An SPK summary is two doubles (the times) and six integers: five words.
const SUMMARY_WORDS: usize = 5;
/// What fits in one summary record behind its three control words.
const MAX_SUMMARIES: usize = (RECORD as usize - 24) / (SUMMARY_WORDS * 8);
/// The largest Chebyshev record taken (words): the kernels of the planets have a few dozen.
const MAX_RSIZE: usize = 8192;

fn cut_short() -> io::Error {
    io::Error::new(io::ErrorKind::UnexpectedEof, "a record is cut short")
}
fn f64_at(b: &[u8], off: usize) -> io::Result<f64> {
    let bytes = b.get(off..off + 8).ok_or_else(cut_short)?;
    Ok(f64::from_le_bytes(bytes.try_into().map_err(|_| cut_short())?))
}
fn i32_at(b: &[u8], off: usize) -> io::Result<i32> {
    let bytes = b.get(off..off + 4).ok_or_else(cut_short)?;
    Ok(i32::from_le_bytes(bytes.try_into().map_err(|_| cut_short())?))
}

fn bad(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.to_string())
}

/// The frames of the segments read: J2000 (1), the ecliptic of J2000 (17) and the ecliptic of J2000 of DE405 (1900017,
/// the frame of the kernel of the 300 asteroids, an ecliptic of 84381.412" defined in that kernel's comments).
const FRAME_J2000: i32 = 1;
const FRAME_ECLIPJ2000: i32 = 17;
const FRAME_ECLIPJ2000_DE405: i32 = 1_900_017;
/// The most states a type 13 window takes (SPICE allows a degree of up to 27).
const MAX_WINDOW: usize = 14;

/// The obliquity of the ecliptic of a frame, radians; None for J2000 itself.
fn ecliptic_of(frame: i32) -> Option<f64> {
    match frame {
        FRAME_ECLIPJ2000 => Some(84_381.448 / 3600.0 * crate::util::DEG),
        FRAME_ECLIPJ2000_DE405 => Some(84_381.412 / 3600.0 * crate::util::DEG),
        _ => None,
    }
}

/// From an ecliptic frame to J2000.
fn from_ecliptic(v: V3, eps: f64) -> V3 {
    let (s, c) = eps.sin_cos();
    V3::new(v.x, c * v.y - s * v.z, s * v.y + c * v.z)
}

/// A segment of type 13 (states at times not equally apart, a sliding window of Hermite interpolation): N states of six
/// words, their N times, a directory of every 100th time, the window size less one and N. None for a frame not read.
#[allow(clippy::too_many_arguments)]
fn hermite_segment(file: &File, size: u64, target: i32, center: i32, frame: i32, start: f64, end: f64, a0: i64, a1: i64) -> io::Result<Option<Segment>> {
    if frame != FRAME_J2000 && ecliptic_of(frame).is_none() {
        return Ok(None);
    }
    if !(start.is_finite() && end.is_finite() && start <= end) {
        return Err(bad(&format!("the segment of body {} covers {} to {}", target, start, end)));
    }
    if a0 < 1 || a1 < a0 + 8 {
        return Err(bad(&format!("the segment of body {} has the addresses {} to {}", target, a0, a1)));
    }
    if a1 as u64 * 8 > size {
        return Err(io::Error::new(io::ErrorKind::UnexpectedEof, format!("the segment of body {} ends at word {}, beyond the end of the file", target, a1)));
    }
    let mut tail = [0u8; 16];
    file.read_exact_at(&mut tail, (a1 as u64 - 2) * 8)?;
    let window = whole(f64_at(&tail, 0)?, "the window size")? + 1;
    let n = whole(f64_at(&tail, 8)?, "the number of states")?;
    let words = (a1 - a0 + 1) as u64;
    let need = n.checked_mul(7).and_then(|w| w.checked_add(n.saturating_sub(1) / 100 + 2));
    if window as usize > MAX_WINDOW || n < window || need != Some(words) {
        return Err(bad(&format!("the segment of body {} has {} states for a window of {} in {} words", target, n, window, words)));
    }
    Ok(Some(Segment {
        target,
        center,
        frame,
        dtype: 13,
        start,
        end,
        data_begin: (a0 as u64 - 1) * 8,
        init: 0.0,
        intlen: 0.0,
        rsize: window as usize,
        n: n as usize,
        cache: Mutex::new(None),
    }))
}

/// The Hermite polynomial through the values `f` and slopes `d` at the times `t` (all different), and its slope, at `x`.
fn hermite(t: &[f64], f: &[f64], d: &[f64], x: f64) -> (f64, f64) {
    let m = 2 * t.len();
    let mut z = [0.0; 2 * MAX_WINDOW];
    let mut c = [0.0; 2 * MAX_WINDOW];
    for i in 0..m {
        z[i] = t[i / 2];
        c[i] = f[i / 2];
    }
    // the divided differences in place, from the bottom up; a repeated time takes the slope there
    for j in 1..m {
        for i in (j..m).rev() {
            c[i] = if j == 1 && i % 2 == 1 { d[i / 2] } else { (c[i] - c[i - 1]) / (z[i] - z[i - j]) };
        }
    }
    let (mut p, mut dp) = (c[m - 1], 0.0);
    for k in (0..m - 1).rev() {
        dp = dp * (x - z[k]) + p;
        p = p * (x - z[k]) + c[k];
    }
    (p, dp)
}

/// Whether a read failed because the file is not a whole kernel (and not because there is none, or it may not be read).
pub fn damaged(e: &io::Error) -> bool {
    matches!(e.kind(), io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof)
}

/// A count that the file keeps in a double: a whole number that is not negative.
fn whole(x: f64, what: &str) -> io::Result<u64> {
    if x.is_finite() && x >= 0.0 && x.fract() == 0.0 && x <= 9e15 {
        Ok(x as u64)
    } else {
        Err(bad(&format!("{} is {}", what, x)))
    }
}

impl Spk {
    /// Reads the segment list of a kernel. A damaged kernel is an error that names the file and says what to do about it.
    pub fn open(path: &Path) -> io::Result<Spk> {
        Spk::read(path).map_err(|e| {
            let hint = if damaged(&e) { "; the file is damaged or cut short: delete it and download it again (`make data`)" } else { "" };
            io::Error::new(e.kind(), format!("{}: {}{}", path.display(), e, hint))
        })
    }

    fn read(path: &Path) -> io::Result<Spk> {
        let file = File::open(path)?;
        let size = file.metadata()?.len();
        let records = size / RECORD;
        let mut rec = [0u8; RECORD as usize];
        file.read_exact_at(&mut rec, 0)?;
        if &rec[0..7] != b"DAF/SPK" {
            return Err(bad("not a DAF/SPK file"));
        }
        if &rec[88..96] != b"LTL-IEEE" {
            return Err(bad("only little-endian DAF files are supported"));
        }
        let (nd, ni) = (i32_at(&rec, 8)?, i32_at(&rec, 12)?);
        if (nd, ni) != (2, 6) {
            return Err(bad(&format!("the summaries have {} doubles and {} integers, an SPK file has 2 and 6", nd, ni)));
        }
        let mut next = i32_at(&rec, 76)?;
        let mut segments = Vec::new();
        let mut visited = HashSet::new();
        while next != 0 {
            // record 1 is the file record; every summary record is visited once, so the walk ends within the file
            if next < 2 || next as u64 > records {
                let kind = if next < 2 { io::ErrorKind::InvalidData } else { io::ErrorKind::UnexpectedEof };
                return Err(io::Error::new(kind, format!("the summary record {} is not in the file ({} records)", next, records)));
            }
            if !visited.insert(next) {
                return Err(bad(&format!("the summary records lead around in a circle at record {}", next)));
            }
            file.read_exact_at(&mut rec, (next as u64 - 1) * RECORD)?;
            let following = whole(f64_at(&rec, 0)?, "the next summary record")?;
            let nsum = whole(f64_at(&rec, 16)?, "the number of summaries")?;
            if nsum > MAX_SUMMARIES as u64 {
                return Err(bad(&format!("summary record {} claims {} summaries, at most {} fit in it", next, nsum, MAX_SUMMARIES)));
            }
            for i in 0..nsum as usize {
                let off = 24 + i * SUMMARY_WORDS * 8;
                let start = f64_at(&rec, off)?;
                let end = f64_at(&rec, off + 8)?;
                let ints = off + 16;
                let (target, center, frame, dtype) = (i32_at(&rec, ints)?, i32_at(&rec, ints + 4)?, i32_at(&rec, ints + 8)?, i32_at(&rec, ints + 12)?);
                let (a0, a1) = (i32_at(&rec, ints + 16)? as i64, i32_at(&rec, ints + 20)? as i64);
                if dtype == 13 {
                    segments.extend(hermite_segment(&file, size, target, center, frame, start, end, a0, a1)?);
                    continue;
                }
                if dtype != 2 && dtype != 3 {
                    continue;
                }
                if !(start.is_finite() && end.is_finite() && start <= end) {
                    return Err(bad(&format!("the segment of body {} covers {} to {}", target, start, end)));
                }
                // the data are the words a0..=a1, the last four of them INIT, INTLEN, RSIZE and N
                if a0 < 1 || a1 < a0 + 3 {
                    return Err(bad(&format!("the segment of body {} has the addresses {} to {}", target, a0, a1)));
                }
                if a1 as u64 * 8 > size {
                    return Err(io::Error::new(io::ErrorKind::UnexpectedEof, format!("the segment of body {} ends at word {}, beyond the end of the file", target, a1)));
                }
                let mut tail = [0u8; 32];
                file.read_exact_at(&mut tail, (a1 as u64 - 4) * 8)?;
                let (init, intlen) = (f64_at(&tail, 0)?, f64_at(&tail, 8)?);
                let rsize = whole(f64_at(&tail, 16)?, "the record size")?;
                let n = whole(f64_at(&tail, 24)?, "the number of records")?;
                let ncomp = if dtype == 2 { 3 } else { 6 };
                let words = (a1 - a0 + 1) as u64;
                let fits = rsize.checked_mul(n).and_then(|w| w.checked_add(4)).is_some_and(|w| w <= words);
                if !(init.is_finite() && intlen.is_finite() && intlen > 0.0) || n == 0 || rsize > MAX_RSIZE as u64 || rsize < 2 + ncomp || (rsize - 2) % ncomp != 0 || !fits {
                    return Err(bad(&format!("the segment of body {} has {} records of {} words in {} words, spaced {} s", target, n, rsize, words, intlen)));
                }
                segments.push(Segment {
                    target,
                    center,
                    frame,
                    dtype,
                    start,
                    end,
                    data_begin: (a0 as u64 - 1) * 8,
                    init,
                    intlen,
                    rsize: rsize as usize,
                    n: n as usize,
                    cache: Mutex::new(None),
                });
            }
            next = i32::try_from(following).map_err(|_| bad(&format!("the next summary record {} is beyond any file", following)))?;
        }
        Ok(Spk { file, segments })
    }

    /// Position (km) and velocity (km/s) of the segment target relative to its center, in J2000.
    pub fn eval(&self, seg: &Segment, et: f64) -> Option<(V3, V3)> {
        if et < seg.start - 1e-6 || et > seg.end + 1e-6 {
            return None;
        }
        if seg.dtype == 13 {
            let (p, v) = self.eval_hermite(seg, et)?;
            return Some(match ecliptic_of(seg.frame) {
                Some(eps) => (from_ecliptic(p, eps), from_ecliptic(v, eps)),
                None => (p, v),
            });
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
        if !(mid.is_finite() && rad.is_finite() && rad > 0.0) {
            return None;
        }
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

    /// A type 13 segment at `et`: the window of states as centred on `et` as the segment allows, through which a Hermite
    /// polynomial goes for each axis (SPICE's SPKR13/SPKE13). The segment is read whole the first time (some 200 kB a body).
    fn eval_hermite(&self, seg: &Segment, et: f64) -> Option<(V3, V3)> {
        let mut guard = seg.cache.lock().ok()?;
        if guard.is_none() {
            let mut raw = vec![0u8; seg.n * 7 * 8];
            self.file.read_exact_at(&mut raw, seg.data_begin).ok()?;
            let words: Vec<f64> = raw.chunks_exact(8).map(|c| f64::from_le_bytes(c.try_into().unwrap())).collect();
            let times = &words[seg.n * 6..];
            if !times.iter().all(|t| t.is_finite()) || !times.windows(2).all(|w| w[0] < w[1]) {
                return None;
            }
            *guard = Some((usize::MAX, words));
        }
        let words = &guard.as_ref()?.1;
        let (states, times) = words.split_at(seg.n * 6);
        let w = seg.rsize;
        let after = times.partition_point(|&t| t <= et);
        let first = if w % 2 == 0 {
            after as i64 - (w / 2) as i64
        } else {
            let near = if after == 0 || (after < seg.n && times[after] - et < et - times[after - 1]) { after } else { after - 1 };
            near as i64 - (w / 2) as i64
        }
        .clamp(0, (seg.n - w) as i64) as usize;
        let t0 = times[first];
        let scale = (times[first + w - 1] - t0).max(1.0);
        let mut ts = [0.0; MAX_WINDOW];
        for (k, t) in ts.iter_mut().take(w).enumerate() {
            *t = (times[first + k] - t0) / scale;
        }
        let x = (et - t0) / scale;
        let (mut p, mut v) = ([0.0; 3], [0.0; 3]);
        for c in 0..3 {
            let mut f = [0.0; MAX_WINDOW];
            let mut d = [0.0; MAX_WINDOW];
            for k in 0..w {
                f[k] = states[(first + k) * 6 + c];
                d[k] = states[(first + k) * 6 + 3 + c] * scale;
            }
            let (pc, dc) = hermite(&ts[..w], &f[..w], &d[..w], x);
            p[c] = pc;
            v[c] = dc / scale;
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
        Some(Ephemeris::open(&[&a, &b]).unwrap_or_else(|e| panic!("the SPICE kernels in {} do not open: {}", dir.display(), e)))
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

    fn put_f64(b: &mut [u8], off: usize, x: f64) {
        b[off..off + 8].copy_from_slice(&x.to_le_bytes());
    }
    fn put_i32(b: &mut [u8], off: usize, x: i32) {
        b[off..off + 4].copy_from_slice(&x.to_le_bytes());
    }

    /// A kernel of three records: the file record, one summary record and the data of one Chebyshev segment (body 499 about 4,
    /// one record of two coefficients per axis, from -1e9 s to 1e9 s). The data end at byte 2144, the rest is padding.
    fn kernel() -> Vec<u8> {
        let mut b = vec![0u8; 3 * 1024];
        b[0..8].copy_from_slice(b"DAF/SPK ");
        put_i32(&mut b, 8, 2);
        put_i32(&mut b, 12, 6);
        put_i32(&mut b, 76, 2);
        put_i32(&mut b, 80, 2);
        b[88..96].copy_from_slice(b"LTL-IEEE");
        // summary record 2: next, previous, count; the summary: start, end, body, center, frame, type, first word, last word
        put_f64(&mut b, 1040, 1.0);
        put_f64(&mut b, 1048, -1e9);
        put_f64(&mut b, 1056, 1e9);
        for (k, x) in [499, 4, 1, 2, 257, 268].into_iter().enumerate() {
            put_i32(&mut b, 1064 + 4 * k, x);
        }
        // record 3: the middle and the radius of the interval, x, y and z coefficients; INIT, INTLEN, RSIZE and N
        for (k, x) in [0.0, 1e9, 1000.0, 10.0, 2000.0, 20.0, 3000.0, 30.0, -1e9, 2e9, 8.0, 1.0].into_iter().enumerate() {
            put_f64(&mut b, 2048 + 8 * k, x);
        }
        b
    }

    struct Scratch(std::path::PathBuf);

    impl Scratch {
        fn new(tag: &str) -> Scratch {
            let dir = std::env::temp_dir().join(format!("marsrover_spk_{}_{}", std::process::id(), tag));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Scratch(dir)
        }
        fn file(&self, bytes: &[u8]) -> std::path::PathBuf {
            let path = self.0.join("damaged.bsp");
            std::fs::write(&path, bytes).unwrap();
            path
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// Runs `f` on another thread and gives up on it after a while: a loop without an end fails the test instead of hanging it.
    fn within<T: Send + 'static>(secs: u64, f: impl FnOnce() -> T + Send + 'static) -> T {
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = tx.send(f());
        });
        rx.recv_timeout(std::time::Duration::from_secs(secs)).expect("it ends (and does not panic)")
    }

    fn refused(dir: &Scratch, bytes: &[u8], what: &str) -> io::Error {
        let path = dir.file(bytes);
        let result = within(30, move || Spk::open(&path).map(|s| s.segments.len()));
        let e = result.err().unwrap_or_else(|| panic!("{} is taken", what));
        assert!(matches!(e.kind(), io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof), "{}: {:?} {}", what, e.kind(), e);
        let text = e.to_string();
        assert!(text.contains("damaged.bsp") && text.contains("download it again"), "{}: {}", what, text);
        e
    }

    #[test]
    fn a_small_kernel_is_read_and_evaluated() {
        let dir = Scratch::new("valid");
        let spk = Spk::open(&dir.file(&kernel())).unwrap();
        assert_eq!(spk.segments.len(), 1);
        let seg = &spk.segments[0];
        assert_eq!((seg.target, seg.center, seg.dtype), (499, 4, 2));
        let (p, v) = spk.eval(seg, 5e8).unwrap();
        assert!((p.x - 1005.0).abs() < 1e-9 && (p.y - 2010.0).abs() < 1e-9 && (p.z - 3015.0).abs() < 1e-9, "{:?}", p);
        assert!((v.x - 10e-9).abs() < 1e-18 && (v.z - 30e-9).abs() < 1e-18, "{:?}", v);
        assert!(spk.eval(seg, 2e9).is_none());
        // a kernel without summaries is a kernel without segments, a segment of another type is left out
        let mut none = kernel();
        put_i32(&mut none, 76, 0);
        assert_eq!(Spk::open(&dir.file(&none)).unwrap().segments.len(), 0);
        let mut other = kernel();
        put_i32(&mut other, 1064 + 12, 5);
        assert_eq!(Spk::open(&dir.file(&other)).unwrap().segments.len(), 0);
    }

    #[test]
    fn a_summary_record_that_claims_more_summaries_than_fit_is_an_error_and_not_a_panic() {
        // the evidence of the audit: 2048 bytes, nd 2, ni 6, the first summary record is record 2 and it says 26 summaries
        let mut b = vec![0u8; 2048];
        b[0..8].copy_from_slice(b"DAF/SPK ");
        put_i32(&mut b, 8, 2);
        put_i32(&mut b, 12, 6);
        put_i32(&mut b, 76, 2);
        b[88..96].copy_from_slice(b"LTL-IEEE");
        put_f64(&mut b, 1040, 26.0);
        let dir = Scratch::new("claim");
        let e = refused(&dir, &b, "26 summaries");
        assert_eq!(e.kind(), io::ErrorKind::InvalidData);
        assert!(e.to_string().contains("26 summaries") && e.to_string().contains("at most 25"), "{}", e);
    }

    #[test]
    fn a_kernel_with_impossible_metadata_is_refused_with_the_file_and_what_to_do() {
        type Damage = fn(&mut Vec<u8>);
        let damages: [(&str, Damage); 40] = [
            ("one summary too many", |b| put_f64(b, 1040, 26.0)),
            ("a negative summary count", |b| put_f64(b, 1040, -1.0)),
            ("a summary count that is not a number", |b| put_f64(b, 1040, f64::NAN)),
            ("a fractional summary count", |b| put_f64(b, 1040, 1.5)),
            ("an infinite summary count", |b| put_f64(b, 1040, f64::INFINITY)),
            ("a huge summary count", |b| put_f64(b, 1040, 1e300)),
            ("no doubles in a summary", |b| put_i32(b, 8, 0)),
            ("a negative number of doubles", |b| put_i32(b, 8, -1)),
            ("three doubles in a summary", |b| put_i32(b, 8, 3)),
            ("no integers in a summary", |b| put_i32(b, 12, 0)),
            ("seven integers in a summary", |b| put_i32(b, 12, 7)),
            ("a negative first summary record", |b| put_i32(b, 76, -1)),
            ("the file record as the first summary record", |b| put_i32(b, 76, 1)),
            ("a first summary record beyond the end", |b| put_i32(b, 76, 4)),
            ("a summary record that follows itself", |b| put_f64(b, 1024, 2.0)),
            ("a following record beyond the end", |b| put_f64(b, 1024, 99.0)),
            ("a negative following record", |b| put_f64(b, 1024, -1.0)),
            ("a following record that is not a number", |b| put_f64(b, 1024, f64::NAN)),
            ("a following record beyond any file", |b| put_f64(b, 1024, 3e9)),
            ("the first word at zero", |b| put_i32(b, 1064 + 16, 0)),
            ("a negative first word", |b| put_i32(b, 1064 + 16, -5)),
            ("a last word before the trailer", |b| put_i32(b, 1064 + 20, 258)),
            ("a last word beyond the end", |b| put_i32(b, 1064 + 20, 100_000)),
            ("a negative last word", |b| put_i32(b, 1064 + 20, -268)),
            ("no records", |b| put_f64(b, 2048 + 88, 0.0)),
            ("a negative number of records", |b| put_f64(b, 2048 + 88, -1.0)),
            ("more records than words", |b| put_f64(b, 2048 + 88, 2.0)),
            ("a huge number of records", |b| put_f64(b, 2048 + 88, 1e18)),
            ("no words in a record", |b| put_f64(b, 2048 + 80, 0.0)),
            ("one word in a record", |b| put_f64(b, 2048 + 80, 1.0)),
            ("a record that is no whole number of coefficients", |b| put_f64(b, 2048 + 80, 7.0)),
            ("a fractional record size", |b| put_f64(b, 2048 + 80, 8.5)),
            ("a record size that is not a number", |b| put_f64(b, 2048 + 80, f64::NAN)),
            ("a record larger than any", |b| put_f64(b, 2048 + 80, 1e9)),
            ("a record larger than the segment", |b| put_f64(b, 2048 + 80, 14.0)),
            ("no time in a record", |b| put_f64(b, 2048 + 72, 0.0)),
            ("a negative time in a record", |b| put_f64(b, 2048 + 72, -2e9)),
            ("a time in a record that is not a number", |b| put_f64(b, 2048 + 72, f64::NAN)),
            ("a start of time that is not a number", |b| put_f64(b, 2048 + 64, f64::NAN)),
            ("a segment that ends before it starts", |b| put_f64(b, 1048, 2e9)),
        ];
        let dir = Scratch::new("damages");
        for (what, damage) in damages {
            let mut b = kernel();
            damage(&mut b);
            refused(&dir, &b, what);
        }
        // the file that is not a kernel at all says so too
        let mut text = kernel();
        text[0..3].copy_from_slice(b"NAI");
        assert!(refused(&dir, &text, "another kind of file").to_string().contains("not a DAF/SPK file"));
        refused(&dir, &[], "an empty file");
    }

    #[test]
    fn summary_records_that_lead_around_in_a_circle_end_in_an_error() {
        // record 2 says record 3 follows and record 3 says record 2 does, both without summaries
        let mut b = vec![0u8; 3 * 1024];
        b[0..8].copy_from_slice(b"DAF/SPK ");
        put_i32(&mut b, 8, 2);
        put_i32(&mut b, 12, 6);
        put_i32(&mut b, 76, 2);
        b[88..96].copy_from_slice(b"LTL-IEEE");
        put_f64(&mut b, 1024, 3.0);
        put_f64(&mut b, 2048, 2.0);
        let dir = Scratch::new("circle");
        let e = refused(&dir, &b, "a circle");
        assert!(e.to_string().contains("in a circle"), "{}", e);
    }

    #[test]
    fn a_cut_kernel_is_an_error_until_its_data_are_all_there() {
        let whole = kernel();
        let dir = Scratch::new("cut");
        for len in 0..whole.len() {
            let path = dir.file(&whole[..len]);
            let result = within(30, move || Spk::open(&path).map(|s| s.segments.len()));
            if len < 2144 {
                let e = result.err().unwrap_or_else(|| panic!("a kernel cut at {} bytes is taken", len));
                assert!(matches!(e.kind(), io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof), "{}: {:?}", len, e.kind());
            } else {
                assert_eq!(result.unwrap(), 1, "{} bytes hold all the data", len);
            }
        }
    }

    #[test]
    fn random_damage_to_a_kernel_never_panics_hangs_or_runs_away() {
        let dir = Scratch::new("fuzz");
        let whole = kernel();
        let path = dir.file(&whole);
        let (ok, refused) = within(120, move || {
            let mut seed = 0x9E37_79B9_7F4A_7C15u64;
            let mut next = move || {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                seed
            };
            let specials = [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, -0.0, 1e300, -1.0, 1e18, 26.0, 0.5];
            let (mut ok, mut refused) = (0, 0);
            for _ in 0..3000 {
                let mut b = whole.clone();
                for _ in 0..1 + next() % 5 {
                    let at = (next() % 2200) as usize;
                    if next() % 2 == 0 {
                        b[at] = next() as u8;
                    } else {
                        put_f64(&mut b, at & !7, specials[(next() % specials.len() as u64) as usize]);
                    }
                }
                std::fs::write(&path, &b).unwrap();
                match Spk::open(&path) {
                    Ok(spk) => {
                        ok += 1;
                        for seg in &spk.segments {
                            for et in [seg.start, 0.5 * (seg.start + seg.end), seg.end, 0.0, 5e8, f64::NAN] {
                                let _ = spk.eval(seg, et);
                            }
                        }
                    }
                    Err(e) => {
                        assert!(matches!(e.kind(), io::ErrorKind::InvalidData | io::ErrorKind::UnexpectedEof), "{:?} {}", e.kind(), e);
                        refused += 1;
                    }
                }
            }
            (ok, refused)
        });
        assert!(ok > 100 && refused > 100, "{} taken, {} refused", ok, refused);
    }

    #[test]
    fn the_official_kernels_are_read_as_before() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("data/spice");
        let mut read = 0;
        // the number of segments that an independent reading of the summaries gives; sat441 has two summary records
        for (name, count) in [("de440s.bsp", 14), ("mar099s.bsp", 7), ("jup365.bsp", 22), ("sat441.bsp", 34)] {
            let path = dir.join(name);
            if !path.exists() {
                eprintln!("skipped: {} not downloaded", name);
                continue;
            }
            let spk = Spk::open(&path).unwrap_or_else(|e| panic!("{}", e));
            assert_eq!(spk.segments.len(), count, "{}", name);
            for seg in &spk.segments {
                let (p, v) = spk.eval(seg, 0.5 * (seg.start + seg.end)).unwrap_or_else(|| panic!("{}: body {} has no data", name, seg.target));
                assert!(p.x.is_finite() && p.y.is_finite() && p.z.is_finite() && v.x.is_finite(), "{}: body {}", name, seg.target);
            }
            read += 1;
        }
        if read == 0 {
            eprintln!("skipped: SPICE kernels not downloaded");
        }
    }

    /// A kernel with one type 13 segment of body 2000001 about the Sun in the ecliptic frame of `frame`: `n` states at the times
    /// `t(i)` (not equally apart), on the path `path(t)` (position, velocity), the window `window`.
    fn hermite_kernel(frame: i32, n: usize, window: usize, t: impl Fn(usize) -> f64, path: impl Fn(f64) -> (V3, V3)) -> Vec<u8> {
        let words = n * 7 + (n - 1) / 100 + 2;
        let mut b = vec![0u8; 2048 + words * 8];
        b[0..8].copy_from_slice(b"DAF/SPK ");
        put_i32(&mut b, 8, 2);
        put_i32(&mut b, 12, 6);
        put_i32(&mut b, 76, 2);
        put_i32(&mut b, 80, 2);
        b[88..96].copy_from_slice(b"LTL-IEEE");
        put_f64(&mut b, 1040, 1.0);
        put_f64(&mut b, 1048, t(0));
        put_f64(&mut b, 1056, t(n - 1));
        for (k, x) in [2_000_001, 10, frame, 13, 257, 256 + words as i32].into_iter().enumerate() {
            put_i32(&mut b, 1064 + 4 * k, x);
        }
        for i in 0..n {
            let (p, v) = path(t(i));
            for (k, x) in [p.x, p.y, p.z, v.x, v.y, v.z].into_iter().enumerate() {
                put_f64(&mut b, 2048 + (i * 6 + k) * 8, x);
            }
            put_f64(&mut b, 2048 + (n * 6 + i) * 8, t(i));
        }
        for d in 0..(n - 1) / 100 {
            put_f64(&mut b, 2048 + (n * 7 + d) * 8, t(100 * (d + 1) - 1));
        }
        put_f64(&mut b, 2048 + (words - 2) * 8, (window - 1) as f64);
        put_f64(&mut b, 2048 + (words - 1) * 8, n as f64);
        b
    }

    #[test]
    fn states_at_unequal_times_are_joined_by_hermite_polynomials_in_the_frame_of_the_segment() {
        let dir = Scratch::new("hermite");
        // times growing ever further apart; a path of degree 7 is what a window of 4 states (degree 7) gives back exactly
        let t = |i: usize| -5e8 + 1e6 * (i as f64) + 3e3 * (i as f64).powi(2);
        let poly = |x: f64| {
            let s = x / 1e8;
            let p = V3::new(1e8 + 3e7 * s - 2e6 * s.powi(3) + 4e5 * s.powi(7), -2e8 + 1e6 * s * s, 5e7 * s.powi(5));
            let v = V3::new((3e7 - 6e6 * s * s + 2.8e6 * s.powi(6)) / 1e8, 2e6 * s / 1e8, 2.5e8 * s.powi(4) / 1e8);
            (p, v)
        };
        let n = 250;
        let spk = Spk::open(&dir.file(&hermite_kernel(FRAME_J2000, n, 4, t, poly))).unwrap();
        assert_eq!(spk.segments.len(), 1);
        let seg = &spk.segments[0];
        assert_eq!((seg.target, seg.center, seg.dtype), (2_000_001, 10, 13));
        // between the states, on them, at the two ends and where the window cannot be centred
        for et in [t(0), t(0) + 1.0, 0.5 * (t(10) + t(11)), t(117), t(200) + 1234.5, 0.5 * (t(n - 2) + t(n - 1)), t(n - 1)] {
            let (p, v) = spk.eval(seg, et).unwrap();
            let (p0, v0) = poly(et);
            assert!((p - p0).norm() < 1e-3, "at {}: {:?} != {:?}", et, p, p0);
            assert!((v - v0).norm() < 1e-8, "at {}: {:?} != {:?}", et, v, v0);
        }
        assert!(spk.eval(seg, t(n - 1) + 10.0).is_none(), "nothing after the end");
        // the same states in the ecliptic frame of DE405 come out turned to J2000 by its obliquity; an unknown frame is left out
        let eps = 84_381.412 / 3600.0 * crate::util::DEG;
        let ecl = Spk::open(&dir.file(&hermite_kernel(FRAME_ECLIPJ2000_DE405, n, 4, t, poly))).unwrap();
        let (p, _) = ecl.eval(&ecl.segments[0], t(150)).unwrap();
        let (q, _) = poly(t(150));
        let want = V3::new(q.x, eps.cos() * q.y - eps.sin() * q.z, eps.sin() * q.y + eps.cos() * q.z);
        assert!((p - want).norm() < 1e-3 && (p - q).norm() > 1e6, "{:?} {:?}", p, want);
        assert!(Spk::open(&dir.file(&hermite_kernel(13, n, 4, t, poly))).unwrap().segments.is_empty());
        // a window larger than the states, or a segment whose length does not fit its count, is a damaged kernel
        let mut short = hermite_kernel(FRAME_J2000, n, 4, t, poly);
        put_f64(&mut short, 2048 + (n * 7 + (n - 1) / 100 + 1) * 8, (n + 5) as f64);
        refused(&dir, &short, "a count of states beyond the segment");
        refused(&dir, &hermite_kernel(FRAME_J2000, 8, 12, t, poly), "a window of more states than there are");
    }

    #[test]
    fn ceres_and_vesta_are_where_an_independent_hermite_interpolation_puts_them() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("data/spice/codes_300ast_20100725.bsp");
        if !path.exists() {
            eprintln!("skipped: codes_300ast_20100725.bsp not downloaded");
            return;
        }
        let spk = Spk::open(&path).unwrap();
        assert_eq!(spk.segments.len(), 300);
        // scipy's KroghInterpolator on the same window of states, turned from the ecliptic of DE405 to J2000 (km)
        let reference = [
            (2_000_001, 0.0, [-355_942_372.849188, 81_631_208.865501, 110_885_697.302927]),
            (2_000_001, 851_472_000.0, [-92_174_881.566828, 335_960_863.191019, 177_230_822.512025]),
            (2_000_001, 1_234_567_890.0, [408_648_253.788559, -112_615_431.596793, -136_457_789.706809]),
            (2_000_004, 0.0, [-202_492_726.560312, -242_431_789.497127, -70_066_609.541078]),
            (2_000_004, 978_307_200.5, [128_910_966.996782, 342_265_352.092474, 119_626_383.364994]),
        ];
        for (body, et, want) in reference {
            let seg = spk.segments.iter().find(|s| s.target == body).unwrap();
            let (p, v) = spk.eval(seg, et).unwrap();
            let err = (p - V3::new(want[0], want[1], want[2])).norm();
            assert!(err < 0.01, "{} at {}: {:?}, {} km off", body, et, p, err);
            let r_au = p.norm() / crate::util::AU_KM;
            assert!((2.1..3.0).contains(&r_au) && (15.0..25.0).contains(&v.norm()), "{}: {} AU, {} km/s", body, r_au, v.norm());
        }
    }
}
