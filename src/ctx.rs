//! Murray Lab global CTX mosaic (5 m/pixel), fetched per 4x4 degree tile on demand:
//! zip download -> TIFF -> lossy JPEG XL chunks. Only the JXL files are kept.

use crate::jxl;
use crate::mosaic;
use crate::tiff::Tiff;
use crate::util::*;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

mod checksums;
mod queue;

pub const CHUNK: usize = 2048;
pub const OV_FACTOR: usize = 16;
/// The extra copy of a tile at a quarter of its width and height (`m4_<row>_<col>.jxl`, some 20 m a pixel, cut into chunks
/// like the tile): the views whose pixels are 20 to 80 m read it, so that no copy coarser than their pixels stands in for the
/// tile there (the overview takes over at its own 80 m). Every pixel of the tile stays in its own chunks; `M4_DONE` says
/// that the copy is whole.
pub const M4_FACTOR: usize = 4;
pub const M4_DONE: &str = "m4.json";
pub const BASE_URL: &str = "https://murray-lab.caltech.edu/CTX/V01/tiles";
/// Metres per CTX pixel.
pub const PIXEL_M: f64 = 4.999_974_485;

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug, PartialOrd, Ord)]
pub struct TileId {
    pub lon0: i32,
    pub lat0: i32,
}

impl TileId {
    /// Parses `E-004_N-04`, `E008_N84` or a Murray Lab zip name such as `MurrayLab_GlobalCTXMosaic_V01_E136_N-08.zip`.
    pub fn parse(name: &str) -> Option<TileId> {
        let base = name.rsplit('/').next().unwrap_or(name);
        let base = base.strip_suffix(".zip").unwrap_or(base);
        let base = base.strip_prefix("MurrayLab_GlobalCTXMosaic_V01_").unwrap_or(base);
        let (lon, lat) = base.split_once("_N")?;
        let lon0: i32 = lon.strip_prefix('E')?.parse().ok()?;
        let lat0: i32 = lat.parse().ok()?;
        if lon0 % 4 != 0 || lat0 % 4 != 0 || !(-180..=176).contains(&lon0) || !(-88..=84).contains(&lat0) {
            return None;
        }
        Some(TileId { lon0, lat0 })
    }
    pub fn containing(lon: f64, lat: f64) -> Option<TileId> {
        let lon = wrap180(lon);
        let lon0 = ((lon / 4.0).floor() as i32 * 4).clamp(-180, 176);
        let lat0 = (lat / 4.0).floor() as i32 * 4;
        if !(-88..=84).contains(&lat0) {
            return None;
        }
        Some(TileId { lon0, lat0 })
    }

    pub fn name(&self) -> String {
        let lon = if self.lon0 < 0 {
            format!("E-{:03}", -self.lon0)
        } else {
            format!("E{:03}", self.lon0)
        };
        let lat = if self.lat0 < 0 {
            format!("N-{:02}", -self.lat0)
        } else {
            format!("N{:02}", self.lat0)
        };
        format!("{}_{}", lon, lat)
    }

    pub fn url(&self) -> String {
        format!("{}/MurrayLab_GlobalCTXMosaic_V01_{}.zip", BASE_URL, self.name())
    }

    pub fn center(&self) -> (f64, f64) {
        (self.lon0 as f64 + 2.0, self.lat0 as f64 + 2.0)
    }

    /// The distance (m) from a position to the nearest point of the tile (0 on it); longitude wraps.
    pub fn distance_m(&self, lon: f64, lat: f64) -> f64 {
        let (clon, _) = self.center();
        let off = wrap180(lon - clon);
        let nearest_lon = if off.abs() <= 2.0 { lon } else { clon + 2.0 * off.signum() };
        dist_bearing(lon, lat, nearest_lon, lat.clamp(self.lat0 as f64, self.lat0 as f64 + 4.0)).0
    }

    /// The eight surrounding tiles (longitude wraps, poles do not).
    pub fn neighbors(&self) -> Vec<TileId> {
        let mut v = Vec::new();
        for dy in [-1i32, 0, 1] {
            for dx in [-1i32, 0, 1] {
                if dx == 0 && dy == 0 {
                    continue;
                }
                let lat0 = self.lat0 + dy * 4;
                if !(-88..=84).contains(&lat0) {
                    continue;
                }
                let lon0 = (wrap180((self.lon0 + dx * 4) as f64 + 0.5).floor() as i32).clamp(-180, 176);
                v.push(TileId { lon0, lat0 });
            }
        }
        v
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Stage {
    Idle = 0,
    Download = 1,
    Extract = 2,
    Convert = 3,
    Done = 4,
    Failed = 5,
}

impl Stage {
    fn from_u8(v: u8) -> Stage {
        match v {
            1 => Stage::Download,
            2 => Stage::Extract,
            3 => Stage::Convert,
            4 => Stage::Done,
            5 => Stage::Failed,
            _ => Stage::Idle,
        }
    }
}

/// Shared progress of one tile job (read by the UI, written by the worker thread).
pub struct Progress {
    stage: AtomicU8,
    pub done: AtomicU64,
    pub total: AtomicU64,
    msg: Mutex<String>,
    /// Set when the job is to stop as soon as it can (the program is closing, or nobody needs the tile any more).
    cancel: AtomicBool,
    /// Set when the worker thread of the job has let go of its processes, locks and scratch files.
    ended: AtomicBool,
    /// How many requesters need the job only while they wait for it (see `CtxStore::claim`).
    claims: AtomicUsize,
    /// Set when the tile is wanted whatever becomes of those requesters (the running game fetching its surroundings).
    kept: AtomicBool,
    /// Set when the rover is on the tile: it goes first among the jobs that wait for their turn.
    urgent: AtomicBool,
    view_priority: AtomicU8,
    /// Set while the job waits for its turn to download.
    queued: AtomicBool,
}

impl Progress {
    pub fn new() -> Progress {
        Progress {
            stage: AtomicU8::new(Stage::Idle as u8),
            done: AtomicU64::new(0),
            total: AtomicU64::new(0),
            msg: Mutex::new(String::new()),
            cancel: AtomicBool::new(false),
            ended: AtomicBool::new(false),
            claims: AtomicUsize::new(0),
            kept: AtomicBool::new(false),
            urgent: AtomicBool::new(false),
            view_priority: AtomicU8::new(0),
            queued: AtomicBool::new(false),
        }
    }
    /// Fails with `Interrupted` once the job has been cancelled.
    fn check(&self) -> io::Result<()> {
        if self.cancel.load(Ordering::Relaxed) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        Ok(())
    }
    pub fn stage(&self) -> Stage {
        Stage::from_u8(self.stage.load(Ordering::Relaxed))
    }
    fn set_stage(&self, s: Stage, total: u64) {
        self.done.store(0, Ordering::Relaxed);
        self.total.store(total, Ordering::Relaxed);
        self.stage.store(s as u8, Ordering::Relaxed);
    }
    pub fn message(&self) -> String {
        self.msg.lock().map(|m| m.clone()).unwrap_or_default()
    }
    fn set_message(&self, m: &str) {
        if let Ok(mut g) = self.msg.lock() {
            if g.as_str() != m { m.clone_into(&mut g); }
        }
    }
    /// Overall fraction 0..1 (download 60 %, extraction 5 %, conversion 35 %).
    pub fn fraction(&self) -> f32 {
        let part = |d: u64, t: u64| if t == 0 { 0.0 } else { (d as f32 / t as f32).clamp(0.0, 1.0) };
        let (d, t) = (self.done.load(Ordering::Relaxed), self.total.load(Ordering::Relaxed));
        match self.stage() {
            Stage::Idle => 0.0,
            Stage::Download => 0.6 * part(d, t),
            Stage::Extract => 0.6 + 0.05 * part(d, t),
            Stage::Convert => 0.65 + 0.35 * part(d, t),
            Stage::Done => 1.0,
            Stage::Failed => 0.0,
        }
    }
    pub fn is_finished(&self) -> bool {
        matches!(self.stage(), Stage::Done | Stage::Failed)
    }
    pub fn label(&self) -> String {
        match self.stage() {
            Stage::Idle => match self.message() {
                m if m.is_empty() => "waiting".into(),
                m => m,
            },
            Stage::Download => format!(
                "downloading {:.0} / {:.0} MB",
                self.done.load(Ordering::Relaxed) as f64 / 1e6,
                self.total.load(Ordering::Relaxed) as f64 / 1e6
            ),
            Stage::Extract => "unpacking the mosaic".into(),
            Stage::Convert => format!(
                "converting to JPEG XL {} / {}",
                self.done.load(Ordering::Relaxed),
                self.total.load(Ordering::Relaxed)
            ),
            Stage::Done => "ready".into(),
            Stage::Failed => format!("failed: {}", self.message()),
        }
    }
}

impl Default for Progress {
    fn default() -> Self {
        Self::new()
    }
}

pub struct ConvertParams {
    pub distance: f32,
    pub effort: u8,
    pub procs: usize,
    /// The lock file of the tile (see `TileLock`): every encoder keeps it open, so the tile stays locked for as long as
    /// one of them runs, even if the program that started it is killed.
    pub lock: Option<fs::File>,
}

impl ConvertParams {
    fn encoder_stdin(&self) -> io::Result<Stdio> {
        match &self.lock {
            Some(f) => Ok(Stdio::from(f.try_clone()?)),
            None => Ok(Stdio::null()),
        }
    }
}

impl Default for ConvertParams {
    fn default() -> Self {
        let distance = std::env::var("MARS_JXL_DISTANCE")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(jxl::DEFAULT_DISTANCE);
        ConvertParams {
            distance,
            effort: jxl::DEFAULT_EFFORT,
            procs: ((6.0 * crate::memcap::scale()) as usize).clamp(1, std::thread::available_parallelism().map_or(6, |n| n.get())).min(crate::memcap::background()),
            lock: None,
        }
    }
}

/// What decoding a chunk again showed against the picture it was made from. Only pixels with data count: the game takes
/// a brightness of 2 or less for no data.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Check {
    pub valid: u64,
    pub err_sum: u64,
    pub err_max: u8,
    /// Bright pixels (over 24) that came back as no data: what a damaged or cut-off file does.
    pub lost: u64,
}

/// A chunk comes back as a lossy copy of its source: the mean error is small and few bright pixels are gone. Smaller
/// pieces of data than this (the edge of a tile) are not judged, their ringing at the border of the data is no damage.
const MAX_MEAN_ERR: f64 = 12.0;
const MIN_JUDGED_PX: u64 = 4096;

impl Check {
    pub fn of(src: &[u8], dec: &[u8]) -> Check {
        let mut c = Check::default();
        for (&s, &d) in src.iter().zip(dec) {
            if s > 2 {
                c.valid += 1;
                let e = s.abs_diff(d);
                c.err_sum += e as u64;
                c.err_max = c.err_max.max(e);
                if s > 24 && d <= 2 {
                    c.lost += 1;
                }
            }
        }
        c
    }

    fn merge(&mut self, o: Check) {
        self.valid += o.valid;
        self.err_sum += o.err_sum;
        self.err_max = self.err_max.max(o.err_max);
        self.lost += o.lost;
    }

    pub fn mean_err(&self) -> f64 {
        if self.valid == 0 {
            0.0
        } else {
            self.err_sum as f64 / self.valid as f64
        }
    }

    fn verdict(&self, what: &str) -> io::Result<()> {
        if self.valid >= MIN_JUDGED_PX && (self.mean_err() > MAX_MEAN_ERR || self.lost * 20 > self.valid) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{} does not come back as it was made: mean error {:.1}, {} of {} bright pixels lost", what, self.mean_err(), self.lost, self.valid),
            ));
        }
        Ok(())
    }
}

/// The pixels of a PGM file.
fn read_pgm_pixels(path: &Path) -> io::Result<(usize, usize, Vec<u8>)> {
    let mut b = fs::read(path)?;
    let (w, h, off) = jxl::parse_pgm_header(&b)?;
    if b.len() < off + w * h {
        return Err(io::Error::new(io::ErrorKind::InvalidData, format!("{} is cut short", path.display())));
    }
    b.drain(..off);
    b.truncate(w * h);
    Ok((w, h, b))
}

/// One chunk on its way: encoded by `cjxl`, then decoded again by `djxl` and compared with its source before it is kept.
struct Encoding {
    child: Child,
    pgm: PathBuf,
    tmp: PathBuf,
    dst: PathBuf,
    /// The decoded copy being made (set once the encoder is done).
    check: Option<PathBuf>,
}

struct Pool {
    running: Vec<Encoding>,
    max: usize,
    checks: Check,
}

impl Drop for Pool {
    /// An aborted conversion must not leave encoders running or scratch files behind.
    fn drop(&mut self) {
        for mut e in self.running.drain(..) {
            let _ = e.child.kill();
            let _ = e.child.wait();
            let _ = fs::remove_file(&e.pgm);
            let _ = fs::remove_file(&e.tmp);
            if let Some(c) = &e.check {
                let _ = fs::remove_file(c);
            }
        }
    }
}

impl Pool {
    fn reap(&mut self, block: bool, progress: &Progress, p: &ConvertParams) -> io::Result<()> {
        loop {
            let mut i = 0;
            let mut finished = false;
            while i < self.running.len() {
                let Some(st) = self.running[i].child.try_wait()? else {
                    i += 1;
                    continue;
                };
                if !st.success() {
                    return Err(io::Error::other(if self.running[i].check.is_some() { "djxl failed on a chunk it was to check" } else { "cjxl failed" }));
                }
                if self.running[i].check.is_none() {
                    // encoded: decode it again, to compare it with the picture it was made from before it is kept
                    let check = self.running[i].tmp.with_extension("check.pgm");
                    let child = jxl::spawn_decode(&self.running[i].tmp, &check, p.encoder_stdin()?)?;
                    self.running[i].child = child;
                    self.running[i].check = Some(check);
                    i += 1;
                    continue;
                }
                let e = self.running.swap_remove(i);
                let check = e.check.clone().unwrap_or_default();
                let compared = read_pgm_pixels(&e.pgm).and_then(|src| read_pgm_pixels(&check).map(|dec| (src, dec)));
                let _ = fs::remove_file(&e.pgm);
                let _ = fs::remove_file(&check);
                let ((sw, sh, src), (dw, dh, dec)) = match compared {
                    Ok(v) => v,
                    Err(err) => {
                        let _ = fs::remove_file(&e.tmp);
                        return Err(err);
                    }
                };
                let c = Check::of(&src, &dec);
                let wrong = if (sw, sh) != (dw, dh) {
                    Some(format!("{} comes back as {} x {}, not {} x {}", e.dst.display(), dw, dh, sw, sh))
                } else {
                    c.verdict(&e.dst.display().to_string()).err().map(|x| x.to_string())
                };
                if let Some(why) = wrong {
                    let _ = fs::remove_file(&e.tmp);
                    return Err(io::Error::new(io::ErrorKind::InvalidData, why));
                }
                self.checks.merge(c);
                fs::rename(&e.tmp, &e.dst)?;
                progress.done.fetch_add(1, Ordering::Relaxed);
                finished = true;
            }
            if !block || finished || self.running.is_empty() {
                return Ok(());
            }
            progress.check()?;
            std::thread::sleep(Duration::from_millis(15));
        }
    }

    fn submit(&mut self, pgm: PathBuf, tmp: PathBuf, dst: PathBuf, p: &ConvertParams, progress: &Progress) -> io::Result<()> {
        while self.running.len() >= self.max {
            if let Err(e) = self.reap(true, progress, p) {
                let _ = fs::remove_file(&pgm);
                return Err(e);
            }
        }
        let child = match p.encoder_stdin().and_then(|stdin| jxl::spawn_encode(&pgm, &tmp, p.distance, p.effort, 1, stdin)) {
            Ok(c) => c,
            Err(e) => {
                let _ = fs::remove_file(&pgm);
                return Err(e);
            }
        };
        self.running.push(Encoding { child, pgm, tmp, dst, check: None });
        self.reap(false, progress, p)
    }

    fn drain(&mut self, progress: &Progress, p: &ConvertParams) -> io::Result<()> {
        while !self.running.is_empty() {
            self.reap(true, progress, p)?;
        }
        Ok(())
    }
}

/// Checks a ready tile in `dir` to the last pixel (`check-data --verify`): every chunk of its grid is there and decodes,
/// the chunks fit together (all `CHUNK` square but the last column and row, which share their width and height), the
/// overview decodes to the size of the whole over `OV_FACTOR` and shows some ground, the quarter-size copy (when the tile
/// has it: `M4_DONE`) is whole in the same way at the size of the whole over `M4_FACTOR`, and the size is that of the
/// manifest when there is one (the tiles of earlier versions have none). Gives the width and height of the tile, or
/// what is wrong with it. `threads` decoders run at once.
pub fn verify_tile(dir: &Path, threads: usize) -> Result<(usize, usize), String> {
    let pool = rayon::ThreadPoolBuilder::new().num_threads(threads.max(1)).build().map_err(|e| e.to_string())?;
    let (width, height) = verify_native(dir, &pool)?;
    verify_derived(dir, &pool, width, height)?;
    if let Some(t) = dir.file_name().and_then(|n| n.to_str()).and_then(TileId::parse) {
        let audit = checksums::audit(dir, t).map_err(|e| e.to_string())?;
        if audit.native_changed { return Err("native CTX checksum changed".into()); }
        if audit.overview_changed { return Err("overview checksum changed".into()); }
        if audit.quarter_changed { return Err("quarter-size CTX checksum changed".into()); }
        if !audit.same && dir.join(checksums::FILE).exists() { return Err("changed CTX metadata or invalid checksums".into()); }
    }
    Ok((width, height))
}

fn verify_native(dir: &Path, pool: &rayon::ThreadPool) -> Result<(usize, usize), String> {
    let mut cells = HashSet::new();
    for e in fs::read_dir(dir).map_err(|e| format!("cannot read {}: {}", dir.display(), e))? {
        let name = e.map_err(|e| e.to_string())?.file_name().to_string_lossy().to_string();
        let cell = name.strip_prefix("c_").and_then(|n| n.strip_suffix(".jxl")).and_then(|n| n.split_once('_')).and_then(|(r, c)| Some((r.parse::<usize>().ok()?, c.parse::<usize>().ok()?)));
        if let Some((r, c)) = cell {
            if r >= u16::MAX as usize || c >= u16::MAX as usize || !cells.insert((r, c)) {
                return Err(format!("invalid chunk name {name}"));
            }
        }
    }
    let rows = cells.iter().map(|c| c.0 + 1).max().ok_or("no chunks")?;
    let cols = cells.iter().map(|c| c.1 + 1).max().unwrap_or(0);
    if cells.len() != rows * cols {
        return Err(format!("{} of the {} chunks of its {} x {} grid are there", cells.len(), rows * cols, rows, cols));
    }
    let cells: Vec<(usize, usize)> = cells.into_iter().collect();
    let sizes: Vec<Result<((usize, usize), (usize, usize)), String>> = pool.install(|| {
        use rayon::prelude::*;
        cells
            .par_iter()
            .map(|&(r, c)| {
                let path = dir.join(format!("c_{}_{}.jxl", r, c));
                jxl::decode_gray(&path).map(|(w, h, _)| ((r, c), (w, h))).map_err(|e| format!("chunk c_{}_{} does not decode: {}", r, c, e))
            })
            .collect()
    });
    let mut size = HashMap::new();
    for s in sizes {
        let (cell, wh) = s?;
        size.insert(cell, wh);
    }
    let (last_w, last_h) = (size[&(0, cols - 1)].0, size[&(rows - 1, 0)].1);
    for (&(r, c), &(w, h)) in &size {
        let want = (if c + 1 == cols { last_w } else { CHUNK }, if r + 1 == rows { last_h } else { CHUNK });
        if (w, h) != want || w == 0 || h == 0 || w > CHUNK || h > CHUNK {
            return Err(format!("chunk c_{}_{} is {} x {}, not {} x {}", r, c, w, h, want.0, want.1));
        }
    }
    let (width, height) = ((cols - 1) * CHUNK + last_w, (rows - 1) * CHUNK + last_h);
    let manifest = match fs::read(dir.join(MANIFEST)) {
        Ok(bytes) => Some(serde_json::from_slice::<serde_json::Value>(&bytes).map_err(|e| format!("{}: {}", MANIFEST, e))?),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(format!("cannot read {}: {}", MANIFEST, e)),
    };
    if let Some(m) = manifest {
        if let Some(t) = dir.file_name().and_then(|n| n.to_str()).and_then(TileId::parse) {
            if m.get("tile").is_some_and(|v| v.as_str() != Some(t.name().as_str())) {
                return Err(format!("{} names {} in the folder of {}", MANIFEST, m["tile"], t.name()));
            }
        }
        if m.get("verified").is_some_and(|v| v.as_bool() != Some(true))
            || m.get("chunk").is_some_and(|v| v.as_u64() != Some(CHUNK as u64))
            || m.get("chunks").is_some_and(|v| v.as_u64() != Some((rows * cols) as u64)) {
            return Err(format!("{}: incorrect verification flag, chunk size or count", MANIFEST));
        }
        let (mw, mh) = (m["width"].as_u64().unwrap_or(0) as usize, m["height"].as_u64().unwrap_or(0) as usize);
        if (mw, mh) != (width, height) {
            return Err(format!("the chunks make {} x {}, the manifest says {} x {}", width, height, mw, mh));
        }
    } else if last_w == CHUNK || last_h == CHUNK {
        let truncated = |w: usize, h: usize, factor: usize| {
            (last_w == CHUNK && w > width.div_ceil(factor)) || (last_h == CHUNK && h > height.div_ceil(factor))
        };
        let m4 = fs::read(dir.join(M4_DONE)).ok().and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok());
        if m4.is_some_and(|m| m["factor"].as_u64() == Some(M4_FACTOR as u64) &&
            truncated(m["width"].as_u64().unwrap_or(0) as usize, m["height"].as_u64().unwrap_or(0) as usize, M4_FACTOR))
            || jxl::decode_gray(&dir.join("ov.jxl")).is_ok_and(|(w,h,_)| truncated(w,h,OV_FACTOR)) {
            return Err("the native grid is missing its last row or column".into());
        }
    }
    Ok((width, height))
}

fn verify_derived(dir: &Path, pool: &rayon::ThreadPool, width: usize, height: usize) -> Result<(), String> {
    let (ow, oh, ov) = jxl::decode_gray(&dir.join("ov.jxl")).map_err(|e| format!("the overview does not decode: {}", e))?;
    if (ow, oh) != (width.div_ceil(OV_FACTOR), height.div_ceil(OV_FACTOR)) {
        return Err(format!("the overview is {} x {}, not 1/{} of {} x {}", ow, oh, OV_FACTOR, width, height));
    }
    if !ov.iter().any(|&v| v > 2) {
        return Err("the overview has no ground, only no-data".to_string());
    }
    if dir.join(M4_DONE).exists() {
        let text = fs::read_to_string(dir.join(M4_DONE)).map_err(|e| format!("{}: {}", M4_DONE, e))?;
        let m: serde_json::Value = serde_json::from_str(&text).map_err(|e| format!("{}: {}", M4_DONE, e))?;
        let (w4, h4) = (width.div_ceil(M4_FACTOR), height.div_ceil(M4_FACTOR));
        if (m["width"].as_u64(), m["height"].as_u64()) != (Some(w4 as u64), Some(h4 as u64)) {
            return Err(format!("{} says {} x {}, the quarter of {} x {} is {} x {}", M4_DONE, m["width"], m["height"], width, height, w4, h4));
        }
        let (rows4, cols4) = (h4.div_ceil(CHUNK), w4.div_ceil(CHUNK));
        if (m["factor"].as_u64(), m["chunk"].as_u64(), m["chunks"].as_u64()) != (Some(M4_FACTOR as u64), Some(CHUNK as u64), Some((rows4 * cols4) as u64)) {
            return Err(format!("{}: incorrect factor, chunk size or count", M4_DONE));
        }
        let cells: Vec<(usize, usize)> = (0..rows4).flat_map(|r| (0..cols4).map(move |c| (r, c))).collect();
        let wrong: Vec<String> = pool.install(|| {
            use rayon::prelude::*;
            cells
                .par_iter()
                .filter_map(|&(r, c)| {
                    let want = (CHUNK.min(w4 - c * CHUNK), CHUNK.min(h4 - r * CHUNK));
                    match jxl::decode_gray(&dir.join(format!("m4_{}_{}.jxl", r, c))) {
                        Ok((w, h, _)) if (w, h) == want => None,
                        Ok((w, h, _)) => Some(format!("chunk m4_{}_{} of the quarter-size copy is {} x {}, not {} x {}", r, c, w, h, want.0, want.1)),
                        Err(e) => Some(format!("chunk m4_{}_{} of the quarter-size copy does not decode: {}", r, c, e)),
                    }
                })
                .collect()
        });
        if let Some(first) = wrong.into_iter().min() {
            return Err(first);
        }
    }
    Ok(())
}

/// The manifest of a tile that this program made: where it came from, how it was converted, and that every chunk was
/// read back and compared with its source. A tile counts as ready by its overview alone (the tiles of earlier versions
/// have no manifest).
pub const MANIFEST: &str = "tile.json";

fn write_manifest(dir: &Path, t: TileId, zip: &Path, conv: &Converted, p: &ConvertParams) -> io::Result<()> {
    let name = |p: &Path| p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let manifest = serde_json::json!({
        "format": 1,
        "tile": t.name(),
        "source": { "name": name(zip), "bytes": fs::metadata(zip).map(|m| m.len()).unwrap_or(0) },
        "kind": "lossy",
        "why": "the picture is a brightness that the game only uses relatively; it is read back and compared before it is kept",
        "width": conv.width,
        "height": conv.height,
        "chunk": CHUNK,
        "chunks": conv.chunks,
        "overview_factor": OV_FACTOR,
        "quarter_factor": M4_FACTOR,
        "quarter_chunks": conv.quarter_chunks,
        "distance": p.distance,
        "effort": p.effort,
        "no_data": "brightness 2 or less",
        "verified": true,
        "checked_pixels": conv.check.valid,
        "mean_error": conv.check.mean_err(),
        "max_error": conv.check.err_max,
        "bright_pixels_lost": conv.check.lost,
        "peak_memory_bytes": conversion_peak(conv.width, p.procs),
        "converted_unix": std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0),
    });
    fs::write(dir.join(MANIFEST), serde_json::to_vec_pretty(&manifest).map_err(io::Error::other)?)
}

/// What `convert_tiff` made.
#[derive(Clone, Copy, Debug)]
pub struct Converted {
    pub width: usize,
    pub height: usize,
    pub chunks: usize,
    /// The chunks of the quarter-size copy (`M4_FACTOR`).
    pub quarter_chunks: usize,
    /// All the chunks, those of the quarter-size copy and the overview, decoded again and compared with their sources.
    pub check: Check,
}

/// The most memory a conversion of a mosaic `width` pixels wide holds at once: the rows of one band of chunks and of one
/// band of the quarter-size copy, and per
/// encoder (or the decoder that checks its chunk) the crop and the codec, with the same margin as the sets of
/// `marsrover convert-data` (see `mosaic::tile_peak`). It does not grow with the height, and it is far below the 32 GB
/// that conversions may use.
pub fn conversion_peak(width: usize, procs: usize) -> u64 {
    let worker = mosaic::tile_peak((CHUNK * CHUNK) as u64, 1, 1, 8) as f64 * 1.25;
    (width as u64 + width.div_ceil(M4_FACTOR) as u64) * CHUNK as u64 + (procs.max(1) as f64 * worker) as u64
}

/// Converts an 8-bit grayscale mosaic TIFF into `out_dir/c_<row>_<col>.jxl` chunks, the chunks of its quarter-size copy
/// (`m4_<row>_<col>.jxl`, `M4_FACTOR`) and `ov.jxl` (1/16 overview). Every chunk is decoded again and compared with the picture it was made from before it is kept (see `Check`), so a
/// conversion that ends well is a conversion that can be read; the memory it needs is `conversion_peak`.
pub fn convert_tiff(tif: &Path, out_dir: &Path, work: &Path, p: &ConvertParams, progress: &Progress) -> io::Result<Converted> {
    let t = Tiff::open(tif)?;
    if t.bits != 8 || t.samples != 1 {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "CTX mosaic must be 8-bit gray"));
    }
    let (w, h) = (t.width, t.height);
    let _hold = crate::memcap::reserve(crate::memcap::Work::Conversion, conversion_peak(w, p.procs) as usize);
    let (nr, nc) = (h.div_ceil(CHUNK), w.div_ceil(CHUNK));
    fs::create_dir_all(out_dir)?;
    fs::create_dir_all(work)?;
    for e in fs::read_dir(out_dir)? {
        let e = e?;
        if e.file_name().to_string_lossy().starts_with("tmp_") {
            let _ = fs::remove_file(e.path());
        }
    }
    let mut quarter = Quarter::new(w, h);
    progress.set_stage(Stage::Convert, (nr * nc + quarter.grid() + 1) as u64);
    let (ovw, ovh) = (w.div_ceil(OV_FACTOR), h.div_ceil(OV_FACTOR));
    let mut ov = vec![0u8; ovw * ovh];
    let mut pool = Pool {
        running: Vec::new(),
        max: p.procs.max(1),
        checks: Check::default(),
    };
    let mut band = vec![0u8; w * CHUNK];
    let stem = tif.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    for r in 0..nr {
        let y0 = r * CHUNK;
        let hh = CHUNK.min(h - y0);
        for row in 0..hh {
            t.read_row(y0 + row, 0, w, &mut band[row * w..(row + 1) * w])?;
        }
        overview_band(&mut ov, &band, w, y0, hh);
        quarter.add(&band[..w * hh], y0, hh, &Emit { out: out_dir, work, stem: &stem }, &mut pool, p, progress)?;
        for c in 0..nc {
            progress.check()?;
            let x0 = c * CHUNK;
            let cw = CHUNK.min(w - x0);
            let name = format!("c_{}_{}.jxl", r, c);
            let dst = out_dir.join(&name);
            if dst.exists() {
                progress.done.fetch_add(1, Ordering::Relaxed);
                continue;
            }
            let pgm = work.join(format!("{}_{}_{}.pgm", stem, r, c));
            let written = fs::File::create(&pgm).map(|f| io::BufWriter::with_capacity(1 << 20, f)).and_then(|mut f| {
                write!(f, "P5\n{} {}\n255\n", cw, hh)?;
                for row in 0..hh {
                    f.write_all(&band[row * w + x0..row * w + x0 + cw])?;
                }
                f.flush()
            });
            if let Err(e) = written {
                let _ = fs::remove_file(&pgm);
                return Err(e);
            }
            pool.submit(pgm, out_dir.join(format!("tmp_{}", name)), dst, p, progress)?;
        }
    }
    pool.drain(progress, p)?;
    encode_overview(&Emit { out: out_dir, work, stem: &stem }, p, progress, ovw, &ov, &mut pool.checks)?;
    quarter.finish(out_dir)?;
    progress.done.fetch_add(1, Ordering::Relaxed);
    Ok(Converted { width: w, height: h, chunks: nr * nc, quarter_chunks: quarter.grid(), check: pool.checks })
}

fn overview_band(ov: &mut [u8], band: &[u8], w: usize, y0: usize, hh: usize) {
    let ovw = w.div_ceil(OV_FACTOR);
    for oy in (y0 / OV_FACTOR)..(y0 + hh).div_ceil(OV_FACTOR) {
        for ox in 0..ovw {
            let (mut sum, mut cnt) = (0u32, 0u32);
            for yy in (oy * OV_FACTOR).max(y0)..((oy + 1) * OV_FACTOR).min(y0 + hh) {
                let row = &band[(yy - y0) * w..(yy - y0 + 1) * w];
                for &v in &row[ox * OV_FACTOR..((ox + 1) * OV_FACTOR).min(w)] {
                    if v != 0 {
                        sum += v as u32;
                        cnt += 1;
                    }
                }
            }
            ov[oy * ovw + ox] = sum.checked_div(cnt).map_or(0, |v| v as u8);
        }
    }
}

fn encode_overview(to: &Emit, p: &ConvertParams, progress: &Progress, ovw: usize, ov: &[u8], checks: &mut Check) -> io::Result<()> {
    let (out_dir, work, stem, ovh) = (to.out, to.work, to.stem, ov.len() / ovw);
    let ov_pgm = work.join(format!("{}_ov.pgm", stem));
    let tmp = out_dir.join("tmp_ov.jxl");
    let encoded = start_overview_encoder(p, &ov_pgm, &tmp, ovw, ovh, ov).and_then(|c| wait_unless_cancelled(c, progress));
    let _ = fs::remove_file(&ov_pgm);
    if !matches!(&encoded, Ok(st) if st.success()) {
        let _ = fs::remove_file(&tmp);
        return Err(encoded.err().unwrap_or_else(|| io::Error::other("cjxl failed on the overview")));
    }
    let seen = jxl::decode_gray(&tmp).and_then(|(dw, dh, dec)| {
        if (dw, dh) != (ovw, ovh) {
            return Err(io::Error::new(io::ErrorKind::InvalidData, format!("the overview comes back as {} x {}, not {} x {}", dw, dh, ovw, ovh)));
        }
        Ok(Check::of(ov, &dec))
    });
    let seen = match seen {
        Ok(c) => c,
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            return Err(e);
        }
    };
    checks.merge(seen);
    if let Err(e) = seen.verdict("the overview").and_then(|_| checks.verdict("the tile")) {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }
    fs::rename(&tmp, out_dir.join("ov.jxl"))
}

/// Where the chunks of a quarter-size copy go: the folder of the tile, the scratch folder and the name the scratch files
/// begin with.
struct Emit<'a> {
    out: &'a Path,
    work: &'a Path,
    stem: &'a str,
}

/// The quarter-size copy of a tile (`M4_FACTOR`) as it is made, a band of rows of the tile at a time: each of its pixels is
/// the mean of the pixels with data of its 4 x 4 pixels of the tile (no data where none has), as each pixel of the overview
/// is of its 16 x 16.
struct Quarter {
    w: usize,
    w4: usize,
    h4: usize,
    /// `CHUNK` rows of the copy: the band of its chunks that is being made.
    band: Vec<u8>,
}

impl Quarter {
    fn new(w: usize, h: usize) -> Quarter {
        let w4 = w.div_ceil(M4_FACTOR);
        Quarter { w, w4, h4: h.div_ceil(M4_FACTOR), band: vec![0u8; w4 * CHUNK] }
    }

    /// The number of chunks of the copy.
    fn grid(&self) -> usize {
        self.h4.div_ceil(CHUNK) * self.w4.div_ceil(CHUNK)
    }

    /// Takes the rows `y0..y0 + hh` of the tile (`rows`, the whole width; `y0` a multiple of `CHUNK`, each row of the tile
    /// once and in order) and, once they finish a band of chunks of the copy, sends its chunks to `pool` (which encodes,
    /// checks and keeps them). A chunk that is there already (a conversion that goes on) is kept as it is.
    fn add(&mut self, rows: &[u8], y0: usize, hh: usize, to: &Emit, pool: &mut Pool, p: &ConvertParams, progress: &Progress) -> io::Result<()> {
        let (w, w4) = (self.w, self.w4);
        let first = y0 / M4_FACTOR / CHUNK * CHUNK;
        let end = (y0 + hh).div_ceil(M4_FACTOR);
        for y4 in y0 / M4_FACTOR..end {
            let line = &mut self.band[(y4 - first) * w4..(y4 - first + 1) * w4];
            for (x4, o) in line.iter_mut().enumerate() {
                let (mut sum, mut cnt) = (0u32, 0u32);
                for yy in (y4 * M4_FACTOR).max(y0)..((y4 + 1) * M4_FACTOR).min(y0 + hh) {
                    let row = &rows[(yy - y0) * w..(yy - y0 + 1) * w];
                    for &v in &row[x4 * M4_FACTOR..((x4 + 1) * M4_FACTOR).min(w)] {
                        if v != 0 {
                            sum += v as u32;
                            cnt += 1;
                        }
                    }
                }
                *o = sum.checked_div(cnt).map_or(0, |v| v as u8);
            }
        }
        if end != (first + CHUNK).min(self.h4) {
            return Ok(());
        }
        let (r4, hh4) = (first / CHUNK, end - first);
        for c4 in 0..w4.div_ceil(CHUNK) {
            progress.check()?;
            let (x0, cw) = (c4 * CHUNK, CHUNK.min(w4 - c4 * CHUNK));
            let name = format!("m4_{}_{}.jxl", r4, c4);
            let dst = to.out.join(&name);
            if dst.exists() {
                progress.done.fetch_add(1, Ordering::Relaxed);
                continue;
            }
            let pgm = to.work.join(format!("{}_m4_{}_{}.pgm", to.stem, r4, c4));
            let crop: Vec<u8> = (0..hh4).flat_map(|r| self.band[r * w4 + x0..r * w4 + x0 + cw].iter().copied()).collect();
            if let Err(e) = jxl::write_pgm(&pgm, cw, hh4, &crop) {
                let _ = fs::remove_file(&pgm);
                return Err(e);
            }
            pool.submit(pgm, to.out.join(format!("tmp_{}", name)), dst, p, progress)?;
        }
        Ok(())
    }

    /// Says that the copy is whole, once its chunks are all in place.
    fn finish(&self, out: &Path) -> io::Result<()> {
        let mark = serde_json::json!({ "factor": M4_FACTOR, "width": self.w4, "height": self.h4, "chunk": CHUNK, "chunks": self.grid() });
        fs::write(out.join(M4_DONE), serde_json::to_vec_pretty(&mark).map_err(io::Error::other)?)
    }
}

/// Makes the quarter-size copy (`M4_FACTOR`) of a ready tile in `dir` that has none (one made before the copies were): its
/// chunks are decoded a band at a time (`p.procs` at once) and the copy is made of them as a conversion makes it of the
/// mosaic, each of its chunks decoded again and compared before it is kept. The tile itself is only read. Gives whether a
/// copy was made (`false`: the tile has its copy already).
pub fn add_quarter_level(dir: &Path, work: &Path, p: &ConvertParams, progress: &Progress) -> io::Result<bool> {
    if dir.join(M4_DONE).is_file() {
        return Ok(false);
    }
    let bad = |m: String| io::Error::new(io::ErrorKind::InvalidData, format!("{}: {}", dir.display(), m));
    let mut cells = HashSet::new();
    for e in fs::read_dir(dir)? {
        let e = e?;
        let name = e.file_name().to_string_lossy().to_string();
        if name.starts_with("tmp_") {
            let _ = fs::remove_file(e.path());
            continue;
        }
        if let Some(cell) = name.strip_prefix("c_").and_then(|n| n.strip_suffix(".jxl")).and_then(|n| n.split_once('_')).and_then(|(r, c)| Some((r.parse::<usize>().ok()?, c.parse::<usize>().ok()?))) {
            cells.insert(cell);
        }
    }
    let rows = cells.iter().map(|c| c.0 + 1).max().ok_or_else(|| bad("no chunks".to_string()))?;
    let cols = cells.iter().map(|c| c.1 + 1).max().unwrap_or(0);
    if cells.len() != rows * cols {
        return Err(bad(format!("{} of the {} chunks of its {} x {} grid are there", cells.len(), rows * cols, rows, cols)));
    }
    fs::create_dir_all(work)?;
    let decode = |r: usize, c: usize| jxl::decode_gray(&dir.join(format!("c_{}_{}.jxl", r, c))).map_err(|e| bad(format!("chunk c_{}_{} does not decode: {}", r, c, e)));
    let (last_w, last_h) = (decode(0, cols - 1)?.0, decode(rows - 1, 0)?.1);
    let (w, h) = ((cols - 1) * CHUNK + last_w, (rows - 1) * CHUNK + last_h);
    let _hold = crate::memcap::reserve(crate::memcap::Work::Conversion, conversion_peak(w, p.procs) as usize);
    let mut overview = (!dir.join("ov.jxl").is_file()).then(|| vec![0u8; w.div_ceil(OV_FACTOR) * h.div_ceil(OV_FACTOR)]);
    let mut quarter = Quarter::new(w, h);
    progress.set_stage(Stage::Convert, quarter.grid() as u64);
    let threads = rayon::ThreadPoolBuilder::new().num_threads(p.procs.max(1)).build().map_err(io::Error::other)?;
    let mut pool = Pool { running: Vec::new(), max: p.procs.max(1), checks: Check::default() };
    let stem = dir.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let mut band = vec![0u8; w * CHUNK];
    for r in 0..rows {
        progress.check()?;
        let hh = if r + 1 == rows { last_h } else { CHUNK };
        let decoded: Vec<io::Result<(usize, usize, Vec<u8>)>> = threads.install(|| {
            use rayon::prelude::*;
            (0..cols).into_par_iter().map(|c| decode(r, c)).collect()
        });
        for (c, chunk) in decoded.into_iter().enumerate() {
            let (cw, ch, data) = chunk?;
            let want = (if c + 1 == cols { last_w } else { CHUNK }, hh);
            if (cw, ch) != want {
                return Err(bad(format!("chunk c_{}_{} is {} x {}, not {} x {}", r, c, cw, ch, want.0, want.1)));
            }
            for row in 0..hh {
                band[row * w + c * CHUNK..row * w + c * CHUNK + cw].copy_from_slice(&data[row * cw..(row + 1) * cw]);
            }
        }
        if let Some(ov) = &mut overview {
            overview_band(ov, &band, w, r * CHUNK, hh);
        }
        quarter.add(&band[..w * hh], r * CHUNK, hh, &Emit { out: dir, work, stem: &stem }, &mut pool, p, progress)?;
    }
    pool.drain(progress, p)?;
    pool.checks.verdict("the quarter-size copy")?;
    if let Some(ov) = overview {
        encode_overview(&Emit { out: dir, work, stem: &stem }, p, progress, w.div_ceil(OV_FACTOR), &ov, &mut pool.checks)?;
    }
    quarter.finish(dir)?;
    Ok(true)
}

/// Writes the overview picture and starts its encoder, which holds the tile's lock like the chunk encoders do.
fn start_overview_encoder(p: &ConvertParams, pgm: &Path, jxl: &Path, w: usize, h: usize, data: &[u8]) -> io::Result<Child> {
    jxl::write_pgm(pgm, w, h, data).and_then(|_| p.encoder_stdin()).and_then(|stdin| jxl::spawn_encode(pgm, jxl, 1.0, p.effort, 2, stdin))
}

/// Waits for an encoder; once the job is cancelled the encoder is killed and reaped at once.
fn wait_unless_cancelled(mut child: Child, progress: &Progress) -> io::Result<std::process::ExitStatus> {
    loop {
        let stop = match child.try_wait() {
            Ok(Some(status)) => return Ok(status),
            Ok(None) => progress.check(),
            Err(e) => Err(e),
        };
        if let Err(e) = stop {
            let _ = child.kill();
            let _ = child.wait();
            return Err(e);
        }
        std::thread::sleep(Duration::from_millis(15));
    }
}

/// The size of the file at `url` from a HEAD request. The request ends as soon as the job is cancelled, and a failed or
/// silent server is no size (0).
fn curl_size(url: &str, progress: &Progress) -> io::Result<Option<u64>> {
    // -f: when the last request fails, a redirect before it must not be taken for the file
    let Ok(child) = Command::new("curl").args(["-sfIL", "--max-time", "60", url]).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn() else {
        return Ok(None);
    };
    let mut child = KillOnDrop(child);
    let mut stdout = child.0.stdout.take();
    let reader = std::thread::spawn(move || {
        let mut text = String::new();
        if let Some(s) = stdout.as_mut() {
            let _ = s.read_to_string(&mut text);
        }
        text
    });
    let ok = loop {
        if let Some(st) = child.0.try_wait()? {
            break st.success();
        }
        progress.check()?;
        std::thread::sleep(Duration::from_millis(50));
    };
    let headers = reader.join().unwrap_or_default();
    Ok(if ok { last_content_length(&headers) } else { None })
}

/// The Content-Length of the last response in a header dump (curl -L prints a block of headers per redirect).
fn last_content_length(headers: &str) -> Option<u64> {
    let headers = headers.replace('\r', "");
    let last = headers.rsplit("\n\n").find(|b| !b.trim().is_empty())?;
    last.lines().find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").and_then(|v| v.trim().parse().ok()))
}

/// A child process that is killed if it is still running when this goes away (a failed or abandoned transfer must not
/// keep writing into the file the next attempt resumes).
struct KillOnDrop(Child);

impl Drop for KillOnDrop {
    fn drop(&mut self) {
        if matches!(self.0.try_wait(), Ok(None)) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
}

/// Starts curl on `url`, resuming into `part`. `hold` is curl's standard input, which it never reads: a lock file stays
/// locked for as long as curl lives.
fn start_curl(url: &str, part: &Path, hold: Stdio) -> io::Result<KillOnDrop> {
    Command::new("curl")
        // -y/-Y: a transfer below 1 kB/s for a minute counts as stalled, and is retried (resuming) like any timeout
        .args(["-fL", "-sS", "-C", "-", "--retry", "6", "--retry-delay", "5", "--connect-timeout", "30", "-y", "60", "-Y", "1024", "-o"])
        .arg(part)
        .arg(url)
        .stdin(hold)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map(KillOnDrop)
        .map_err(|e| io::Error::new(e.kind(), format!("cannot run curl: {}", e)))
}

/// Resumable download of `url` to `dest` with progress. The caller holds the tile's lock, which curl inherits as its
/// standard input: a curl that outlives a program that was killed keeps the tile locked until it has finished writing.
fn download(url: &str, dest: &Path, progress: &Progress, lock: &TileLock) -> io::Result<()> {
    let total = curl_size(url, progress)?.unwrap_or(0);
    progress.set_stage(Stage::Download, total);
    if dest.exists() && fs::metadata(dest)?.len() == total && total > 0 {
        progress.done.store(total, Ordering::Relaxed);
        return Ok(());
    }
    let part = dest.with_extension("zip.part");
    let mut child = start_curl(url, &part, lock.share()?)?;
    loop {
        if let Some(st) = child.0.try_wait()? {
            if !st.success() {
                let mut err = String::new();
                if let Some(mut s) = child.0.stderr.take() {
                    let _ = s.read_to_string(&mut err);
                }
                return Err(io::Error::other(format!("download failed: {}", err.trim())));
            }
            break;
        }
        progress.check()?;
        if let Ok(m) = fs::metadata(&part) {
            progress.done.store(m.len(), Ordering::Relaxed);
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    fs::rename(&part, dest)?;
    progress.done.store(total, Ordering::Relaxed);
    Ok(())
}

/// A tile zip that cannot be read (bad archive, wrong checksum): the same size again would not help, downloading it anew does.
#[derive(Debug)]
struct DamagedZip(String);

impl std::fmt::Display for DamagedZip {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "the downloaded zip is damaged ({})", self.0)
    }
}

impl std::error::Error for DamagedZip {}

fn damaged(why: impl ToString) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, DamagedZip(why.to_string()))
}

/// A failed read of a zip member: a bad checksum, a broken stream or a short file mean the zip is damaged; a failing
/// disk or network share is no reason to throw a good download away.
fn zip_read_error(e: io::Error) -> io::Error {
    if matches!(e.kind(), io::ErrorKind::InvalidData | io::ErrorKind::InvalidInput | io::ErrorKind::UnexpectedEof) {
        damaged(e)
    } else {
        e
    }
}

fn is_damaged(e: &io::Error) -> bool {
    e.get_ref().is_some_and(|inner| inner.is::<DamagedZip>())
}

/// Cross-process lock of one tile: an advisory lock (`flock`) on a file in the work directory. The game, `ctx-fetch`
/// and `ctx-import` never share a tile's intermediate files. The system releases the lock when its owner ends, however
/// it ends, so there is nothing to go stale; the file itself is never deleted (a program that had just opened it would
/// then hold a lock on a file nobody else sees).
struct TileLock {
    file: fs::File,
}

impl TileLock {
    fn open(path: &Path) -> io::Result<fs::File> {
        fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path)
    }

    /// Takes the lock, waiting while another program holds it. `waiting` is called about twice a second meanwhile and
    /// ends the wait by failing.
    fn acquire(path: &Path, waiting: &dyn Fn() -> io::Result<()>) -> io::Result<TileLock> {
        let file = TileLock::open(path)?;
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(TileLock { file }),
                Err(fs::TryLockError::WouldBlock) => {
                    waiting()?;
                    std::thread::sleep(Duration::from_millis(500));
                }
                Err(fs::TryLockError::Error(e)) => return Err(e),
            }
        }
    }

    /// Takes the lock only if nobody holds it.
    fn try_acquire(path: &Path) -> io::Result<Option<TileLock>> {
        let file = TileLock::open(path)?;
        match file.try_lock() {
            Ok(()) => Ok(Some(TileLock { file })),
            Err(fs::TryLockError::WouldBlock) => Ok(None),
            Err(fs::TryLockError::Error(e)) => Err(e),
        }
    }

    /// The lock's file for a child process to inherit: the lock stays taken for as long as the child lives.
    fn share(&self) -> io::Result<Stdio> {
        Ok(Stdio::from(self.handle()?))
    }

    fn handle(&self) -> io::Result<fs::File> {
        self.file.try_clone()
    }
}

/// Extracts the `*_Mosaic.tif` member of a tile zip.
fn extract_mosaic(zip_path: &Path, dest: &Path, progress: &Progress) -> io::Result<()> {
    extract_from(fs::File::open(zip_path)?, dest, progress)
}

/// A reader that remembers the first error of the file under it. The zip crate passes over a central directory that it
/// cannot read and then reports that it found no archive: that must not make a failing disk look like a damaged zip.
/// Calls that were interrupted by a signal are repeated here (nobody does that for a seek).
struct Watch<R> {
    inner: R,
    failed: Rc<RefCell<Option<io::Error>>>,
}

impl<R> Watch<R> {
    fn note<T>(&self, r: io::Result<T>) -> io::Result<T> {
        if let Err(e) = &r {
            self.failed.borrow_mut().get_or_insert_with(|| io::Error::new(e.kind(), e.to_string()));
        }
        r
    }
}

impl<R: Read> Read for Watch<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            match self.inner.read(buf) {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                r => return self.note(r),
            }
        }
    }
}

impl<R: io::Seek> io::Seek for Watch<R> {
    fn seek(&mut self, pos: io::SeekFrom) -> io::Result<u64> {
        loop {
            match self.inner.seek(pos) {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                r => return self.note(r),
            }
        }
    }
}

/// How often a zip is opened when the disk fails while it is.
const OPEN_TRIES: usize = 3;

fn extract_from<R: Read + io::Seek>(zip: R, dest: &Path, progress: &Progress) -> io::Result<()> {
    let failed = Rc::new(RefCell::new(None));
    // a zip that cannot be understood is damaged; a failing disk or share under it is not
    let zip_error = |e: zip::result::ZipError| match e {
        zip::result::ZipError::Io(e) => zip_read_error(e),
        other => failed.borrow_mut().take().map_or_else(|| damaged(other), zip_read_error),
    };
    let mut z = zip::ZipArchive::new(Watch { inner: zip, failed: failed.clone() }).map_err(&zip_error)?;
    // The zip crate goes on to an earlier end record when it cannot read the directory of the last one, so an archive
    // that was opened while the disk failed may be another archive than the one in the file (one inside a member).
    // It is opened again, and a failure that keeps coming back is reported as what it is.
    let mut tries = 1;
    loop {
        let recorded = failed.borrow_mut().take();
        let Some(e) = recorded else { break };
        if tries == OPEN_TRIES {
            return Err(zip_read_error(e));
        }
        tries += 1;
        z = zip::ZipArchive::new(z.into_inner()).map_err(&zip_error)?;
    }
    let mut idx = None;
    for i in 0..z.len() {
        if z.by_index_raw(i).map_err(&zip_error)?.name().ends_with("_Mosaic.tif") {
            idx = Some(i);
            break;
        }
    }
    let idx = idx.ok_or_else(|| damaged("no mosaic in it"))?;
    let mut entry = z.by_index(idx).map_err(&zip_error)?;
    let wanted = dest.file_stem().and_then(|s| s.to_str()).and_then(TileId::parse);
    let found = entry.name().strip_suffix("_Mosaic.tif").and_then(TileId::parse);
    if let Some((a, b)) = wanted.zip(found).filter(|(a, b)| a != b) {
        return Err(damaged(format!("expected {}, found mosaic for {}", a.name(), b.name())));
    }
    progress.set_stage(Stage::Extract, entry.size());
    let mut out = io::BufWriter::with_capacity(1 << 22, fs::File::create(dest)?);
    let mut buf = vec![0u8; 1 << 20];
    loop {
        progress.check()?;
        let n = entry.read(&mut buf).map_err(zip_read_error)?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n])?;
        progress.done.fetch_add(n as u64, Ordering::Relaxed);
    }
    out.flush()
}

#[derive(Default)]
struct Cache {
    map: HashMap<(TileId, u16, u16), crate::memcap::Cached<Chunk>>,
}

pub struct Chunk {
    pub w: usize,
    pub h: usize,
    pub data: Vec<u8>,
}

#[derive(Clone, Copy, Debug)]
struct TileMeta {
    w: usize,
    h: usize,
    /// Whether the tile has its quarter-size copy (`M4_DONE`).
    m4: bool,
    /// When the mark of that copy was written: another program that makes the copy (or makes it again) changes it.
    m4_at: Option<std::time::SystemTime>,
}

const OV_KEY: u16 = u16::MAX;
/// The rows of the chunks of the quarter-size copy in the keys of the cache begin here.
const M4_BASE: u16 = 0x4000;

/// Within this distance (m) of the place where the rover was when a tile reached the game, the ground stays as it was;
/// from `FRESH_FULL_M` on the new imagery counts fully, and in between it fades in (see `TileSet::weight`).
pub const FRESH_KEEP_M: f64 = 50.0;
pub const FRESH_FULL_M: f64 = 150.0;
/// Farther from the rover than this the arrival of a tile is forgotten: the ground there has long taken it in.
const FRESH_FORGET_M: f64 = 2_000.0;
/// A tile that is ready is taken in by the running game when the rover is within this distance of it; one that is
/// farther away waits until the rover is near or its camera shows ground of it with pixels that need it
/// (`GameTiles::take_in_also`): a tile that something else finished, such as a download of presets running beside the
/// game, is no reason to build the ground again.
pub const TAKE_IN_RANGE_M: f64 = 30_000.0;

/// A tile that the running game took in after it began, and where the rover was then.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fresh {
    pub tile: TileId,
    pub lon: f64,
    pub lat: f64,
}

/// The tiles one ground is made from. A generator keeps the set it was built with, so imagery that arrives while the
/// game runs never changes the ground that is already there (the brightness of the 5 m imagery decides the surface
/// class, the thermal inertia, the sand and the boulders of a place, not only its colour): the game takes a tile in
/// (`CtxStore::take_in`) and builds the ground again, and in that ground the new tile counts nowhere within
/// `FRESH_KEEP_M` of where the rover was when it arrived, so that what the rover stands on and drives over does not
/// change under it, and fades in over the next `FRESH_FULL_M - FRESH_KEEP_M` metres.
#[derive(Clone, Debug, Default)]
pub struct TileSet {
    tiles: HashSet<TileId>,
    fresh: Vec<Fresh>,
}

impl TileSet {
    /// A set of these tiles, with these arrivals (a saved game's, see `GameTiles::resume`).
    pub fn from_parts(tiles: impl IntoIterator<Item = TileId>, fresh: Vec<Fresh>) -> TileSet {
        TileSet { tiles: tiles.into_iter().collect(), fresh }
    }

    /// The tiles, in order.
    pub fn sorted(&self) -> Vec<TileId> {
        let mut v: Vec<TileId> = self.tiles.iter().copied().collect();
        v.sort();
        v
    }

    pub fn contains(&self, t: TileId) -> bool {
        self.tiles.contains(&t)
    }

    pub fn fresh(&self) -> &[Fresh] {
        &self.fresh
    }

    pub fn len(&self) -> usize {
        self.tiles.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tiles.is_empty()
    }

    /// How much of the imagery of tile `t` counts at a place: 1, except for a tile that arrived while the game ran.
    pub fn weight(&self, t: TileId, lon: f64, lat: f64) -> f32 {
        match self.fresh.iter().find(|f| f.tile == t) {
            None => 1.0,
            Some(f) => smoothstep(FRESH_KEEP_M as f32, FRESH_FULL_M as f32, dist_bearing(f.lon, f.lat, lon, lat).0 as f32),
        }
    }

    /// The tiles both this set and `have` are made from that count otherwise at (`lon`, `lat`) in the two (an arrival
    /// one of them has forgotten, see `GameTiles::take_in`), in order.
    pub fn blended_otherwise(&self, have: &TileSet, lon: f64, lat: f64) -> Vec<TileId> {
        self.sorted().into_iter().filter(|t| have.contains(*t) && (self.weight(*t, lon, lat) - have.weight(*t, lon, lat)).abs() > 1e-3).collect()
    }
}

/// The tiles one game's ground is made from, and the arrivals it keeps the old ground for (see `TileSet`). It belongs to
/// that game alone: preparing another game (a new one, or a saved one that is being loaded and may be cancelled) never
/// changes it, and it goes into the saved game with the ground (`save::SimState::tiles`).
pub struct GameTiles {
    store: Arc<CtxStore>,
    view: Mutex<Arc<TileSet>>,
}

impl GameTiles {
    /// A new game: it is made from every tile that is here, and none of them is an arrival.
    pub fn begin(store: &Arc<CtxStore>) -> GameTiles {
        GameTiles { store: store.clone(), view: Mutex::new(store.view()) }
    }

    /// A saved game, with the rover at (`lon`, `lat`): the tiles its ground was made from and the arrivals it kept the old
    /// ground for, as when it was saved. A tile that came into the store since and is near the rover is an arrival at the
    /// rover (the ground under it stays as it was saved); one that is far waits for the rover as in a game that goes on
    /// (`take_in`). Also returns the tiles of the saved ground that are no longer here: the ground has the 232 m map
    /// where they were.
    pub fn resume(store: &Arc<CtxStore>, saved: &TileSet, lon: f64, lat: f64) -> (GameTiles, Vec<TileId>) {
        let ready: HashSet<TileId> = store.ready_tiles().into_iter().collect();
        let gone: Vec<TileId> = saved.sorted().into_iter().filter(|t| !ready.contains(t)).collect();
        let mut set = TileSet { tiles: saved.tiles.intersection(&ready).copied().collect(), fresh: saved.fresh.iter().filter(|f| ready.contains(&f.tile)).copied().collect() };
        let mut came: Vec<TileId> = ready.iter().copied().filter(|t| !saved.tiles.contains(t) && t.distance_m(lon, lat) <= TAKE_IN_RANGE_M).collect();
        came.sort();
        for t in came {
            set.tiles.insert(t);
            set.fresh.push(Fresh { tile: t, lon, lat });
        }
        (GameTiles { store: store.clone(), view: Mutex::new(Arc::new(set)) }, gone)
    }

    /// The tiles a ground built now for this game is made from.
    pub fn view(&self) -> Arc<TileSet> {
        self.view.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// The game takes in the tiles that are ready and that it does not have yet, with the rover at (`lon`, `lat`): what a
    /// ground built from now on is made from. Returns those tiles (the ones within `TAKE_IN_RANGE_M` of the rover; the
    /// others wait); the arrival of a tile far behind the rover is forgotten (see `FRESH_FORGET_M`).
    pub fn take_in(&self, lon: f64, lat: f64) -> Vec<TileId> {
        self.take_in_also(lon, lat, &[])
    }

    /// `take_in`, which also takes in the tiles of `shown` that are ready, however far from the rover they are: the ones
    /// whose ground the rover's camera shows with pixels finer than the global maps (a distant mountain, zoomed in on).
    pub fn take_in_also(&self, lon: f64, lat: f64, shown: &[TileId]) -> Vec<TileId> {
        let ready = self.store.ready_tiles();
        let mut v = self.view.lock().unwrap_or_else(|e| e.into_inner());
        let new: Vec<TileId> = ready.into_iter().filter(|t| !v.tiles.contains(t) && (t.distance_m(lon, lat) <= TAKE_IN_RANGE_M || shown.contains(t))).collect();
        let near = |f: &Fresh| dist_bearing(f.lon, f.lat, lon, lat).0 < FRESH_FORGET_M;
        if new.is_empty() && v.fresh.iter().all(near) {
            return new;
        }
        let mut set = (**v).clone();
        set.fresh.retain(near);
        for t in &new {
            set.tiles.insert(*t);
            set.fresh.push(Fresh { tile: *t, lon, lat });
        }
        *v = Arc::new(set);
        new
    }

    /// Moves the place where tiles that were taken in count last to (`lon`, `lat`): the rover has driven on since, and the
    /// ground made from them has not been put in use yet. A tile of the set whose arrival was forgotten arrives there again.
    pub fn reanchor(&self, tiles: &[TileId], lon: f64, lat: f64) {
        let mut v = self.view.lock().unwrap_or_else(|e| e.into_inner());
        let mut set = (**v).clone();
        for f in set.fresh.iter_mut().filter(|f| tiles.contains(&f.tile)) {
            f.lon = lon;
            f.lat = lat;
        }
        for t in tiles {
            if set.tiles.contains(t) && !set.fresh.iter().any(|f| f.tile == *t) {
                set.fresh.push(Fresh { tile: *t, lon, lat });
            }
        }
        *v = Arc::new(set);
    }

    /// The ground the rover drives on (`have`) counts the tiles `tiles` otherwise than a ground built now would (an arrival
    /// the game forgot since, see `take_in`): they count as in `have` again, so that what is under the rover stays as it is.
    pub fn keep_as(&self, have: &TileSet, tiles: &[TileId]) {
        let mut v = self.view.lock().unwrap_or_else(|e| e.into_inner());
        let mut set = (**v).clone();
        set.fresh.retain(|f| !tiles.contains(&f.tile));
        set.fresh.extend(have.fresh.iter().filter(|f| tiles.contains(&f.tile) && set.tiles.contains(&f.tile)).copied());
        *v = Arc::new(set);
    }

    /// The tiles a ground built now with the rover at (`lon`, `lat`) is made from, when the ground it drives on is made
    /// from `have`: every tile `have` lacks counts from where the rover is (an arrival there), and one that `have` counts
    /// otherwise there counts as in `have` (`keep_as`), so the ground under it stays as it is. For the ground the
    /// simulation moves by itself (through a blackout it skips), where the rover is not guessed: it is there. The set of
    /// the game keeps those places.
    pub fn view_at(&self, have: Option<&TileSet>, lon: f64, lat: f64) -> Arc<TileSet> {
        let Some(have) = have else { return self.view() };
        let kept = self.view().blended_otherwise(have, lon, lat);
        if !kept.is_empty() {
            self.keep_as(have, &kept);
        }
        let new: Vec<TileId> = {
            let v = self.view.lock().unwrap_or_else(|e| e.into_inner());
            v.tiles.iter().copied().filter(|t| !have.contains(*t) && !v.fresh.iter().any(|f| f.tile == *t && dist_bearing(f.lon, f.lat, lon, lat).0 < 1e-3)).collect()
        };
        if !new.is_empty() {
            self.reanchor(&new, lon, lat);
        }
        self.view()
    }
}

pub struct CtxStore {
    pub(crate) transfers: Arc<crate::transfers::Transfers>,
    root: PathBuf,
    work: PathBuf,
    cache: Mutex<Cache>,
    meta: Mutex<HashMap<TileId, Option<TileMeta>>>,
    jobs: Mutex<HashMap<TileId, Arc<Progress>>>,
    pending: Mutex<Option<Vec<queue::Pending>>>,
    /// Jobs that were cancelled and replaced by a new one for the same tile while their workers were still stopping.
    retired: Mutex<Vec<Arc<Progress>>>,
    /// Held while a chunk is being decoded, so threads that need the same chunk wait for it instead of decoding it again.
    decoding: Mutex<HashMap<(TileId, u16, u16), std::sync::Weak<Mutex<()>>>>,
    /// Chunks that could not be decoded, and when: they stay so for every reader, until the tile is replaced (`forget`)
    /// or `retry_failed` finds them readable (every try starts a process).
    failed: Mutex<HashMap<(TileId, u16, u16), Instant>>,
    /// Counts the chunks that failed and were decoded after all (`retry_failed`), so that samplers look at them again.
    recovered: AtomicU64,
    /// A `retry_failed` is running.
    retrying: AtomicBool,
    /// Counts the tiles that became available while the program runs, so that long-lived samplers notice them.
    epoch: AtomicU64,
    /// Tiles that were found missing and have not been seen to arrive since (see `notice_arrivals`).
    missing: Mutex<HashSet<TileId>>,
    /// No tile is downloaded (`MARS_OFFLINE=1`): missing tiles are treated as unavailable.
    offline: AtomicBool,
    /// The program is closing: jobs are cancelled as they start.
    closing: AtomicBool,
    /// Where the tiles are fetched from instead of the Murray Lab (tests).
    base: Mutex<Option<String>>,
}

/// How often the game tries the chunks that failed to decode again (`CtxStore::retry_failed`).
pub const RETRY_DECODE: Duration = Duration::from_secs(60);

/// How long a closing program waits for its downloads and encoders to stop.
pub const SHUTDOWN_WAIT: Duration = Duration::from_secs(5);

/// Shuts the store down when it is dropped, so that a tool stops its downloads whichever way it ends, a failure included.
pub struct ShutdownOnDrop(pub Arc<CtxStore>);

impl Drop for ShutdownOnDrop {
    fn drop(&mut self) {
        self.0.shutdown(SHUTDOWN_WAIT);
    }
}

/// A requester's hold on the job of a tile (see `CtxStore::claim`): letting go of the last one stops a job that nobody
/// else needs.
pub struct Claim {
    view: Option<TileId>,
    store: Arc<CtxStore>,
    progress: Arc<Progress>,
}

impl Claim {
    pub(crate) fn visible(&self, centre: Option<bool>) {
        use crate::transfers::Priority;
        let rank = match centre {
            Some(true) => Priority::Focus,
            Some(false) => Priority::View,
            None => Priority::Ahead,
        };
        self.progress.view_priority.store(rank as u8, Ordering::Relaxed);
    }

    pub(crate) fn keep(&self) {
        self.progress.kept.store(true, Ordering::Release);
    }

    pub fn progress(&self) -> &Arc<Progress> {
        &self.progress
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        // under the lock that joins requesters to jobs, so that one that joins at this moment is not cut off
        let _joining = self.store.jobs.lock().unwrap_or_else(|e| e.into_inner());
        let p = &self.progress;
        if self.view.is_some() { self.visible(None); }
        if self.view.is_some_and(|t| self.store.transfers.current() == Some(crate::transfers::Item::Ctx(t))) {
            p.kept.store(true, Ordering::Release);
        }
        if p.claims.fetch_sub(1, Ordering::AcqRel) == 1 && !p.kept.load(Ordering::Acquire) && !matches!(p.stage(), Stage::Done | Stage::Failed) {
            p.cancel.store(true, Ordering::Relaxed);
        }
    }
}

impl CtxStore {
    /// `data` is the game data directory; tiles live in `data/ctx`, scratch in `data/_work`.
    pub fn new(data: &Path) -> CtxStore {
        CtxStore {
            transfers: Arc::default(),
            root: data.join("ctx"),
            work: data.join("_work"),
            cache: Mutex::new(Cache::default()),
            meta: Mutex::new(HashMap::new()),
            jobs: Mutex::new(HashMap::new()),
            pending: Mutex::default(),
            retired: Mutex::new(Vec::new()),
            decoding: Mutex::default(),
            failed: Mutex::new(HashMap::new()),
            recovered: AtomicU64::new(0),
            retrying: AtomicBool::new(false),
            epoch: AtomicU64::new(0),
            missing: Mutex::new(HashSet::new()),
            closing: AtomicBool::new(false),
            base: Mutex::new(None),
            offline: AtomicBool::new(std::env::var_os("MARS_OFFLINE").is_some_and(|v| !v.is_empty() && v != "0")),
        }
    }

    pub fn set_offline(&self, offline: bool) {
        self.offline.store(offline, Ordering::Relaxed);
    }

    pub fn is_offline(&self) -> bool {
        self.offline.load(Ordering::Relaxed)
    }

    /// Fetches the tiles from another server (the tests').
    #[cfg(test)]
    pub(crate) fn set_base_url(&self, base: &str) {
        if let Ok(mut b) = self.base.lock() {
            *b = Some(base.to_string());
        }
    }

    fn url_of(&self, t: TileId) -> String {
        match self.base.lock().ok().and_then(|b| b.clone()) {
            Some(base) => format!("{}/MurrayLab_GlobalCTXMosaic_V01_{}.zip", base, t.name()),
            None => t.url(),
        }
    }

    /// The tiles that are ready in `data/ctx`.
    fn ready_tiles(&self) -> Vec<TileId> {
        let found: Vec<TileId> = fs::read_dir(&self.root).into_iter().flatten().flatten().filter_map(|e| TileId::parse(&e.file_name().to_string_lossy())).collect();
        found.into_iter().filter(|t| self.is_ready(*t)).collect()
    }

    /// The tiles a ground that belongs to no game is made from (a picture of the terrain, a tool): every tile that is
    /// here. A game keeps its own (`GameTiles`).
    pub fn view(&self) -> Arc<TileSet> {
        Arc::new(TileSet { tiles: self.ready_tiles().into_iter().collect(), fresh: Vec::new() })
    }

    pub fn tile_dir(&self, t: TileId) -> PathBuf {
        self.root.join(t.name())
    }

    pub fn is_ready(&self, t: TileId) -> bool {
        let ready = self.tile_dir(t).join("ov.jxl").is_file();
        if !ready {
            if let Ok(mut m) = self.missing.lock() {
                m.insert(t);
            }
        }
        ready
    }

    /// Makes the samplers look again at the tiles that were found missing and have appeared since without this
    /// program making them (another program imported them), and at the tiles whose quarter-size copy another program has
    /// made (or made again) since they were looked at (`ctx-fetch` gives one to an old tile): the store notices its own
    /// imports and copies by itself.
    pub fn notice_arrivals(&self) {
        let seen: Vec<TileId> = self.missing.lock().map(|m| m.iter().copied().collect()).unwrap_or_default();
        for t in seen {
            if self.tile_dir(t).join("ov.jxl").is_file() {
                self.forget(t);
            }
        }
        let known: Vec<(TileId, Option<std::time::SystemTime>)> = self.meta.lock().map(|m| m.iter().filter_map(|(t, v)| v.map(|v| (*t, v.m4_at))).collect()).unwrap_or_default();
        for (t, at) in known {
            if m4_stamp(&self.tile_dir(t)) != at {
                self.forget(t);
            }
        }
    }

    /// Changes whenever a tile has been added to the store by this program.
    pub fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::Relaxed)
    }

    /// How many chunks that had failed to decode were decoded after all (`retry_failed`).
    pub fn recoveries(&self) -> u64 {
        self.recovered.load(Ordering::Acquire)
    }

    /// Whether a `retry_failed` is still running.
    pub fn retrying(&self) -> bool {
        self.retrying.load(Ordering::Acquire)
    }

    /// The chunks that failed to decode are decoded again in the background, except those within `keep_m` of (`lon`,
    /// `lat`) (the rover): the ground there stays as it is (see `TileSet`). One that is readable now counts as recovered
    /// (`recoveries`) and every sampler, also one kept by a ground, looks at it again; one that is still damaged stays
    /// failed until the next call (the game calls this every `RETRY_DECODE`), so it is never decoded for each pixel.
    pub fn retry_failed(self: &Arc<Self>, lon: f64, lat: f64, keep_m: f64) {
        let keys: Vec<(TileId, u16, u16)> = match self.failed.lock() {
            Ok(f) => f.keys().copied().filter(|k| !self.chunk_near(*k, lon, lat, keep_m)).collect(),
            Err(_) => return,
        };
        if keys.is_empty() || self.retrying.swap(true, Ordering::AcqRel) {
            return;
        }
        let me = self.clone();
        let run = move || {
            for k in keys {
                if me.closing.load(Ordering::Relaxed) {
                    break;
                }
                if let Ok(mut f) = me.failed.lock() {
                    f.remove(&k);
                }
                if me.load(k.0, k.1, k.2).is_some() {
                    me.recovered.fetch_add(1, Ordering::AcqRel);
                }
            }
            me.retrying.store(false, Ordering::Release);
        };
        if std::thread::Builder::new().name("ctx-retry".into()).spawn(run).is_err() {
            self.retrying.store(false, Ordering::Release);
        }
    }

    /// Whether the part of its tile that chunk `key` covers (the whole tile for the overview, or while the size of the tile
    /// is not known) lies within `m` metres of (`lon`, `lat`).
    fn chunk_near(&self, (t, r, c): (TileId, u16, u16), lon: f64, lat: f64, m: f64) -> bool {
        let meta = self.meta.lock().ok().and_then(|mm| mm.get(&t).copied().flatten());
        let (fx0, fx1, fy0, fy1) = match meta {
            Some(mt) if r != OV_KEY => {
                let (r, f) = if r >= M4_BASE { (r - M4_BASE, M4_FACTOR) } else { (r, 1) };
                let (x, y, span) = (c as usize * CHUNK * f, r as usize * CHUNK * f, CHUNK * f);
                (x as f64 / mt.w as f64, ((x + span) as f64 / mt.w as f64).min(1.0), y as f64 / mt.h as f64, ((y + span) as f64 / mt.h as f64).min(1.0))
            }
            _ => (0.0, 1.0, 0.0, 1.0),
        };
        let (west, east) = (t.lon0 as f64 + 4.0 * fx0, t.lon0 as f64 + 4.0 * fx1);
        let (north, south) = (t.lat0 as f64 + 4.0 - 4.0 * fy0, t.lat0 as f64 + 4.0 - 4.0 * fy1);
        let clon = if (0.0..=east - west).contains(&wrap180(lon - west)) {
            lon
        } else if wrap180(lon - west).abs() <= wrap180(lon - east).abs() {
            west
        } else {
            east
        };
        dist_bearing(lon, lat, clon, lat.clamp(south, north)).0 <= m
    }

    /// Drops what is remembered about a tile (a tile that was missing or damaged has just been replaced).
    fn forget(&self, t: TileId) {
        if let Ok(mut m) = self.missing.lock() {
            m.remove(&t);
        }
        if let Ok(mut m) = self.meta.lock() {
            m.remove(&t);
        }
        if let Ok(mut f) = self.failed.lock() {
            f.retain(|k, _| k.0 != t);
        }
        if let Ok(mut c) = self.cache.lock() {
            c.map.retain(|k, _| k.0 != t);
        }
        self.epoch.fetch_add(1, Ordering::Relaxed);
    }

    /// Progress of a running or finished job for the tile, if any.
    pub fn job(&self, t: TileId) -> Option<Arc<Progress>> {
        self.jobs.lock().ok()?.get(&t).cloned()
    }

    /// The jobs that download, unpack or convert a tile right now or wait for their turn, whoever asked for them: the
    /// tile under the rover first, then the furthest along. A job that was cancelled and only lets go is not one of them.
    pub fn running(&self) -> Vec<(TileId, Arc<Progress>)> {
        let mut v: Vec<(TileId, Arc<Progress>)> = self
            .jobs
            .lock()
            .map(|j| j.iter().filter(|(_, p)| !p.is_finished() && !p.cancel.load(Ordering::Relaxed)).map(|(t, p)| (*t, p.clone())).collect())
            .unwrap_or_default();
        v.sort_by(|a, b| {
            let urgent = |p: &Progress| p.priority();
            urgent(&b.1).cmp(&urgent(&a.1)).then(b.1.fraction().total_cmp(&a.1.fraction())).then_with(|| a.0.name().cmp(&b.0.name()))
        });
        v
    }

    /// The job that has its turn now: it downloads, unpacks or converts its tile while the others wait for theirs.
    pub fn current(&self) -> Option<(TileId, Arc<Progress>)> {
        let crate::transfers::Item::Ctx(t) = self.transfers.current()? else { return None };
        Some((t, self.job(t)?))
    }

    /// The program is to close once the tile that has its turn is made (`current`): the jobs that wait for their turn stop
    /// before they start and no new job starts. Returns that tile, if a job has its turn.
    pub fn finish_current(&self) -> Option<TileId> {
        // a job that starts from now on is cancelled as it starts (`start_job`), one that started before is in the list
        self.transfers.freeze();
        self.closing.store(true, Ordering::Relaxed);
        let current = self.current().map(|c| c.0);
        if let Ok(jobs) = self.jobs.lock() {
            for (_, p) in jobs.iter().filter(|(t, _)| Some(**t) != current) {
                p.cancel.store(true, Ordering::Relaxed);
            }
        }
        current
    }

    /// Deletes what the jobs of a tile left half made, the download that would be resumed included (its zip, finished
    /// or not, the mosaic taken out of it, the crops for the encoder, the half-made tile). Refused while a job of this
    /// program or of another one works on the tile.
    pub fn discard(&self, t: TileId) -> io::Result<()> {
        if self.job(t).is_some_and(|p| !p.ended.load(Ordering::Relaxed)) {
            return Err(io::Error::other("the tile is being prepared"));
        }
        let Some(_lock) = self.try_lock_tile(t)? else {
            return Err(io::Error::other("another program is preparing the tile"));
        };
        let name = t.name();
        let zip = self.zip_path(t);
        for f in [zip.with_extension("zip.part"), zip, self.work.join(format!("{}.tif", name))] {
            match fs::remove_file(&f) {
                Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
                _ => {}
            }
        }
        let prefix = format!("{}_", name);
        for e in fs::read_dir(&self.work).into_iter().flatten().flatten() {
            let n = e.file_name().to_string_lossy().to_string();
            if n.starts_with(&prefix) && n.ends_with(".pgm") {
                fs::remove_file(e.path())?;
            }
        }
        match fs::remove_dir_all(self.root.join(format!("{}.partial", name))) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        }
    }

    /// Starts (once) the background job that makes the tile available and returns its progress. The job runs to its end,
    /// whoever waits for it.
    pub fn ensure(self: &Arc<Self>, t: TileId) -> Arc<Progress> {
        self.ensure_from(t, &self.url_of(t))
    }

    /// Starts (once) the job that makes the tile available for a requester that needs it only for as long as it waits,
    /// such as a game that is being loaded: when the last of such requesters lets go of its claim (the loading was
    /// cancelled) the download stops and its locks are released, unless the tile is wanted otherwise too (`ensure`).
    pub fn claim(self: &Arc<Self>, t: TileId) -> Claim {
        let claim = self.claim_from(t, &self.url_of(t));
        claim.progress.urgent.store(true, Ordering::Relaxed);
        claim
    }

    pub(crate) fn claim_view(self: &Arc<Self>, t: TileId) -> Claim {
        let mut claim = self.claim_from(t, &self.url_of(t));
        claim.view = Some(t);
        claim
    }

    /// `ensure` for the tile the rover is on: it is the next to be fetched, ahead of the tiles that only wait for their
    /// turn (a download that is running is not stopped).
    pub fn ensure_first(self: &Arc<Self>, t: TileId) -> Arc<Progress> {
        let p = self.ensure(t);
        p.urgent.store(true, Ordering::Relaxed);
        p
    }

    /// The rover has come to a tile that was asked for earlier: if its job waits for its turn it goes first now. Nothing is
    /// started, and a job that failed stays failed.
    pub fn prioritize(&self, t: TileId) {
        if let Some(p) = self.job(t).filter(|p| p.stage() != Stage::Failed) {
            p.urgent.store(true, Ordering::Relaxed);
        }
    }

    /// A tile that is wanted first waits for its turn.
    fn claim_from(self: &Arc<Self>, t: TileId, url: &str) -> Claim {
        Claim { store: self.clone(), progress: self.job_from(t, url, true), view: None }
    }

    fn ensure_from(self: &Arc<Self>, t: TileId, url: &str) -> Arc<Progress> {
        self.job_from(t, url, false)
    }

    /// The job of the tile, started if there is none that can be joined: a job that failed, and one that has been
    /// cancelled and is only letting go of its processes and locks, are not joined (the new job waits for those locks).
    /// `claim` tells that the requester needs the tile only while it holds a `Claim`.
    fn job_from(self: &Arc<Self>, t: TileId, url: &str, claim: bool) -> Arc<Progress> {
        let mut jobs = self.jobs.lock().unwrap();
        let closing = self.closing.load(Ordering::Relaxed);
        let joinable = jobs.get(&t).filter(|p| p.stage() != Stage::Failed && (closing || !p.cancel.load(Ordering::Relaxed))).cloned();
        let p = match joinable {
            Some(p) => p,
            None => {
                if let Some(old) = jobs.get(&t) {
                    self.retire(old);
                }
                self.start_job(&mut jobs, t, url)
            }
        };
        if claim {
            p.claims.fetch_add(1, Ordering::AcqRel);
        } else {
            p.kept.store(true, Ordering::Release);
        }
        p
    }

    /// A job that is replaced while its worker is still letting go of its processes and locks is remembered, so that
    /// closing the program waits for it too.
    fn retire(&self, old: &Arc<Progress>) {
        if let Ok(mut r) = self.retired.lock() {
            r.retain(|p| !p.ended.load(Ordering::Relaxed));
            if !old.ended.load(Ordering::Relaxed) {
                r.push(old.clone());
            }
        }
    }

    fn start_job(self: &Arc<Self>, jobs: &mut HashMap<TileId, Arc<Progress>>, t: TileId, url: &str) -> Arc<Progress> {
        let p = Arc::new(Progress::new());
        if self.is_ready(t) {
            p.set_stage(Stage::Done, 1);
            p.ended.store(true, Ordering::Relaxed);
            jobs.insert(t, p.clone());
            return p;
        }
        if self.closing.load(Ordering::Relaxed) {
            p.cancel.store(true, Ordering::Relaxed);
        }
        jobs.insert(t, p.clone());
        self.enqueue(t, url, p.clone());
        p
    }

    /// The program is closing: stops the jobs that are running and waits (for `wait` at most) until they have killed
    /// their downloads and encoders and removed their scratch files, which a quitting program would leave running.
    pub fn shutdown(&self, wait: Duration) {
        self.closing.store(true, Ordering::Relaxed);
        let mut jobs: Vec<Arc<Progress>> = self.jobs.lock().map(|j| j.values().cloned().collect()).unwrap_or_default();
        jobs.extend(self.retired.lock().map(|r| r.clone()).unwrap_or_default());
        for p in &jobs {
            p.cancel.store(true, Ordering::Relaxed);
        }
        let t0 = Instant::now();
        while t0.elapsed() < wait && jobs.iter().any(|p| !p.ended.load(Ordering::Relaxed)) {
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Removes what a program that was stopped half way through a tile left behind (the mosaic TIFF of 2 GB, crops
    /// for the encoder, a half-made tile directory) for the tiles nobody is working on. Downloads, finished or not,
    /// are kept: they are resumed.
    pub fn clean_work(&self) {
        let Ok(rd) = fs::read_dir(&self.work) else { return };
        let tiles: Vec<TileId> = rd.flatten().filter_map(|e| TileId::parse(e.file_name().to_string_lossy().strip_suffix(".lock")?)).collect();
        for t in tiles {
            let name = t.name();
            let Ok(Some(_lock)) = TileLock::try_acquire(&self.work.join(format!("{}.lock", name))) else { continue };
            let _ = fs::remove_file(self.work.join(format!("{}.tif", name)));
            let prefix = format!("{}_", name);
            for e in fs::read_dir(&self.work).into_iter().flatten().flatten() {
                let n = e.file_name().to_string_lossy().to_string();
                if n.starts_with(&prefix) && n.ends_with(".pgm") {
                    let _ = fs::remove_file(e.path());
                }
            }
            let _ = fs::remove_dir_all(self.root.join(format!("{}.partial", name)));
        }
    }

    fn lock_tile(&self, t: TileId, progress: &Progress) -> io::Result<TileLock> {
        fs::create_dir_all(&self.work)?;
        TileLock::acquire(&self.work.join(format!("{}.lock", t.name())), &|| {
            progress.set_message("another program is preparing this tile");
            progress.check()
        })
    }

    /// Whether a ready tile has its quarter-size copy (`M4_FACTOR`).
    pub fn has_quarter(&self, t: TileId) -> bool {
        self.tile_dir(t).join(M4_DONE).is_file()
    }

    /// Makes the quarter-size copy of a ready tile that has none (`add_quarter_level`), holding the tile's lock (another
    /// program that works on the tile is waited for); the samplers of this program read it at once. Gives whether a copy
    /// was made.
    pub fn add_quarter(&self, t: TileId, progress: &Progress) -> io::Result<bool> {
        if !self.is_ready(t) || self.has_quarter(t) {
            return Ok(false);
        }
        let lock = self.lock_tile(t, progress)?;
        let params = ConvertParams { lock: Some(lock.handle()?), ..ConvertParams::default() };
        let made = add_quarter_level(&self.tile_dir(t), &self.work, &params, progress);
        self.forget(t);
        made
    }

    pub(crate) fn verify_or_repair(&self, t: TileId, url: &str, threads: usize) -> io::Result<bool> {
        let progress = Progress::new();
        let lock = self.lock_tile(t, &progress)?;
        let dir = self.tile_dir(t);
        let audit = checksums::audit(&dir, t).unwrap_or_default();
        if audit.same && self.has_quarter(t) && self.is_ready(t) { return Ok(false); }
        let pool = rayon::ThreadPoolBuilder::new().num_threads(threads.max(1)).build().map_err(io::Error::other)?;
        let native = if audit.native_changed {
            Err("native CTX checksum changed".to_owned())
        } else {
            verify_native(&dir, &pool)
        };
        if let Ok((w, h)) = native {
            if !audit.overview_changed && !audit.quarter_changed && self.has_quarter(t) && verify_derived(&dir, &pool, w, h).is_ok() {
                checksums::record(&dir, t, &progress)?;
                return Ok(false);
            }
        }
        let stage = CtxStore::new(&self.work.join("ctx-repair"));
        let next = stage.tile_dir(t);
        if next.exists() {
            fs::remove_dir_all(&next)?;
        }
        let rebuilt = native.is_ok();
        match native {
            Ok((w, h)) => {
                println!("{}: rebuilding derived images from native chunks", t.name());
                fs::create_dir_all(&next)?;
                for e in fs::read_dir(&dir)? {
                    let e = e?;
                    let name = e.file_name();
                    let n = name.to_string_lossy();
                    if n == MANIFEST || (n.starts_with("c_") && n.ends_with(".jxl")) {
                        fs::hard_link(e.path(), next.join(&name))?;
                    }
                }
                let ov = dir.join("ov.jxl");
                if let Ok((ow, oh, pixels)) = jxl::decode_gray(&ov) {
                    if !audit.overview_changed && (ow, oh) == (w.div_ceil(OV_FACTOR), h.div_ceil(OV_FACTOR)) && pixels.iter().any(|&v| v > 2) {
                        fs::hard_link(ov, next.join("ov.jxl"))?;
                    }
                }
                let params = ConvertParams { lock: Some(lock.handle()?), ..ConvertParams::default() };
                add_quarter_level(&next, &stage.work, &params, &progress)?;
            }
            Err(reason) => {
                println!("{}: {}, fetching a replacement", t.name(), reason);
                self.fetch_into(&stage, t, url, &progress, &lock)?;
            }
        }
        verify_tile(&next, threads).map_err(io::Error::other)?;
        if rebuilt { checksums::record(&next, t, &progress)?; }
        let stamp = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
        let backup = self.work.join(format!("replaced-{}-{}", t.name(), stamp));
        fs::rename(&dir, &backup)?;
        if let Err(e) = fs::rename(&next, &dir) {
            fs::rename(&backup, &dir)?;
            return Err(e);
        }
        if !rebuilt { let _ = fs::remove_file(self.zip_path(t)); }
        println!("{}: repaired, previous files in {}", t.name(), backup.display());
        self.forget(t);
        Ok(true)
    }

    /// The tile's lock if nobody holds it.
    fn try_lock_tile(&self, t: TileId) -> io::Result<Option<TileLock>> {
        fs::create_dir_all(&self.work)?;
        TileLock::try_acquire(&self.work.join(format!("{}.lock", t.name())))
    }

    fn zip_path(&self, t: TileId) -> PathBuf {
        self.work.join(format!("MurrayLab_GlobalCTXMosaic_V01_{}.zip", t.name()))
    }

    #[cfg(test)]
    fn fetch_tile_from(&self, t: TileId, url: &str, progress: &Progress) -> io::Result<()> {
        let lock = self.lock_tile(t, progress)?;
        self.fetch_locked(t, url, progress, lock)
    }

    fn can_fetch(&self, saved: bool) -> io::Result<()> {
        if !saved && self.is_offline() {
            return Err(io::Error::other("offline mode: nothing is downloaded"));
        }
        if !jxl::tools_available() {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "cjxl/djxl not found (install libjxl tools: libjxl-tools, jpeg-xl or libjxl)",
            ));
        }
        Ok(())
    }

    fn fetch_locked(&self, t: TileId, url: &str, progress: &Progress, lock: TileLock) -> io::Result<()> {
        progress.check()?;
        if self.is_ready(t) {
            // another program made it while this one waited
            self.forget(t);
            progress.set_stage(Stage::Done, 1);
            return Ok(());
        }
        self.fetch_into(self, t, url, progress, &lock)?;
        let _ = fs::remove_file(self.zip_path(t));
        progress.set_stage(Stage::Done, 1);
        Ok(())
    }

    // Repairs stage their output elsewhere but use the same locked download as gameplay.
    fn fetch_into(&self, dest: &CtxStore, t: TileId, url: &str, progress: &Progress, lock: &TileLock) -> io::Result<()> {
        let zip = self.zip_path(t);
        let mut saved = zip.is_file();
        loop {
            self.can_fetch(saved)?;
            if !saved {
                progress.check()?;
                progress.set_message("contacting murray-lab.caltech.edu");
                download(url, &zip, progress, lock)?;
            }
            match dest.import_locked(t, &zip, lock, progress) {
                Ok(()) => return Ok(()),
                Err(e) if is_damaged(&e) && !self.is_offline() => {
                    fs::remove_file(&zip)?;
                    if !saved { return Err(e); }
                    saved = false;
                }
                Err(e) => return Err(e),
            }
        }
    }

    /// Turns a downloaded tile zip into the local compressed tile: extract, convert to lossy JXL chunks,
    /// then delete the intermediate TIFF. The zip itself is left to the caller.
    pub fn import_zip(&self, t: TileId, zip: &Path, progress: &Progress) -> io::Result<()> {
        let lock = self.lock_tile(t, progress)?;
        self.import_locked(t, zip, &lock, progress)
    }

    /// `import_zip` for a caller that holds the tile's lock.
    fn import_locked(&self, t: TileId, zip: &Path, lock: &TileLock, progress: &Progress) -> io::Result<()> {
        if self.is_ready(t) {
            return Ok(());
        }
        fs::create_dir_all(&self.work)?;
        fs::create_dir_all(&self.root)?;
        let name = t.name();
        let tif = self.work.join(format!("{}.tif", name));
        let partial = self.root.join(format!("{}.partial", name));
        // chunks of an earlier attempt may stem from another download: they must go, or the import must not go on
        match fs::remove_dir_all(&partial) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
        let params = ConvertParams { lock: Some(lock.handle()?), ..ConvertParams::default() };
        let done = extract_mosaic(zip, &tif, progress)
            .and_then(|_| convert_tiff(&tif, &partial, &self.work, &params, progress))
            .and_then(|conv| write_manifest(&partial, t, zip, &conv, &params))
            .and_then(|_| checksums::record(&partial, t, progress))
            .and_then(|_| {
                // a tile directory without its overview is what an earlier, interrupted run left
                let _ = fs::remove_dir_all(self.tile_dir(t));
                fs::rename(&partial, self.tile_dir(t))
            });
        let _ = fs::remove_file(&tif);
        if done.is_err() {
            let _ = fs::remove_dir_all(&partial);
        }
        done?;
        self.forget(t);
        Ok(())
    }

    fn cached(&self, key: (TileId, u16, u16)) -> Option<Arc<Chunk>> {
        self.cache.lock().ok()?.map.get(&key)?.get()
    }

    fn load(&self, t: TileId, r: u16, c: u16) -> Option<Arc<Chunk>> {
        let key = (t, r, c);
        if let Some(ch) = self.cached(key) {
            return Some(ch);
        }
        let gate = {
            let mut active = self.decoding.lock().unwrap_or_else(|e| e.into_inner());
            active.retain(|_, entry| entry.strong_count() > 0);
            let slot = active.entry(key).or_default();
            slot.upgrade().unwrap_or_else(|| {
                let gate = Arc::new(Mutex::new(()));
                *slot = Arc::downgrade(&gate);
                gate
            })
        };
        let _chunk = gate.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ch) = self.cached(key) {
            return Some(ch);
        }
        if self.failed.lock().ok()?.contains_key(&key) {
            return None;
        }
        let file = if r == OV_KEY {
            self.tile_dir(t).join("ov.jxl")
        } else if r >= M4_BASE {
            self.tile_dir(t).join(format!("m4_{}_{}.jxl", r - M4_BASE, c))
        } else {
            self.tile_dir(t).join(format!("c_{}_{}.jxl", r, c))
        };
        let t0 = std::time::Instant::now();
        let side = if r == OV_KEY { 4096 } else { CHUNK };
        let _hold = crate::memcap::reserve(crate::memcap::Work::Codec, side * side * 12);
        let Ok((w, h, data)) = jxl::decode_gray(&file) else {
            if let Ok(mut f) = self.failed.lock() {
                f.insert(key, Instant::now());
            }
            return None;
        };
        if std::env::var_os("MARS_TRACE").is_some() {
            eprintln!("[ctx] decoded {} in {:.0} ms", file.display(), t0.elapsed().as_secs_f64() * 1e3);
        }
        let ch = Arc::new(Chunk { w, h, data });
        self.cache.lock().ok()?.map.insert(key, crate::memcap::Cached::new(&ch, ch.data.len()));
        Some(ch)
    }

    fn tile_meta(&self, t: TileId) -> Option<TileMeta> {
        if let Some(m) = self.meta.lock().ok()?.get(&t) {
            return *m;
        }
        let (mut nr, mut nc) = (0u16, 0u16);
        for e in fs::read_dir(self.tile_dir(t)).ok()? {
            let name = e.ok()?.file_name().to_string_lossy().to_string();
            if let Some(rest) = name.strip_prefix("c_").and_then(|n| n.strip_suffix(".jxl")) {
                let mut it = rest.split('_');
                if let (Some(r), Some(c)) = (it.next().and_then(|v| v.parse::<u16>().ok()), it.next().and_then(|v| v.parse::<u16>().ok())) {
                    nr = nr.max(r.saturating_add(1));
                    nc = nc.max(c.saturating_add(1));
                }
            }
        }
        let meta = if nr > 0 && nc > 0 {
            self.load(t, nr - 1, nc - 1).map(|last| TileMeta {
                w: (nc as usize - 1) * CHUNK + last.w,
                h: (nr as usize - 1) * CHUNK + last.h,
                m4: self.tile_dir(t).join(M4_DONE).is_file(),
                m4_at: m4_stamp(&self.tile_dir(t)),
            })
        } else {
            None
        };
        // a failure is not remembered: the chunk may be readable later (and `load` already holds off retrying)
        if meta.is_some() {
            self.meta.lock().ok()?.insert(t, meta);
        }
        meta
    }

    /// Brightness (1..255, mean over the footprint, nodata excluded) at a position; None without data.
    pub fn sample(&self, lon: f64, lat: f64, footprint_m: f64) -> Option<f32> {
        let t = TileId::containing(lon, lat)?;
        if !self.is_ready(t) {
            return None;
        }
        let (fx, fy) = tile_fractions(t, lon, lat)?;
        // the quarter-size copy (20 m) for footprints finer than the overview's pixels (80 m), where the tile has it
        let m4 = (20.0..OV_FACTOR as f64 * PIXEL_M).contains(&footprint_m) && self.tile_meta(t).is_some_and(|m| m.m4);
        if !m4 && footprint_m >= 3.0 * PIXEL_M * 4.0 {
            let ov = self.load(t, OV_KEY, 0)?;
            return overview_value(&ov, fx, fy, self.tile_meta(t));
        }
        let meta = self.tile_meta(t)?;
        let (f, base) = if m4 { (M4_FACTOR, M4_BASE) } else { (1, 0) };
        let (w, h) = (meta.w.div_ceil(f), meta.h.div_ceil(f));
        let (px, py) = ((fx * meta.w as f64 / f as f64) as usize, (fy * meta.h as f64 / f as f64) as usize);
        let m = ((footprint_m / (PIXEL_M * f as f64)).round() as usize).clamp(1, 8);
        let (bx, by) = (px.saturating_sub(m / 2).min(w - 1), py.saturating_sub(m / 2).min(h - 1));
        let ch = self.load(t, base + (by / CHUNK) as u16, (bx / CHUNK) as u16)?;
        let (lx, ly) = (bx % CHUNK, by % CHUNK);
        let (mut sum, mut cnt) = (0u32, 0u32);
        for yy in ly..(ly + m).min(ch.h) {
            for xx in lx..(lx + m).min(ch.w) {
                let v = ch.data[yy * ch.w + xx];
                if v > 2 {
                    sum += v as u32;
                    cnt += 1;
                }
            }
        }
        if cnt == 0 {
            None
        } else {
            Some(sum as f32 / cnt as f32)
        }
    }
}

/// When the mark of the quarter-size copy of the tile in `dir` was written; None without one.
fn m4_stamp(dir: &Path) -> Option<std::time::SystemTime> {
    fs::metadata(dir.join(M4_DONE)).ok().filter(|m| m.is_file()).and_then(|m| m.modified().ok())
}

/// Where a position lies in its tile: the fractions of the tile from its west edge and from its north edge. A tile owns its
/// south edge as well (a latitude that is a multiple of 4 degrees belongs to the tile that begins at it, as its last row),
/// so the fraction from the north reaches 1; the east edge belongs to the next tile.
fn tile_fractions(t: TileId, lon: f64, lat: f64) -> Option<(f64, f64)> {
    let fx = (wrap180(lon) - t.lon0 as f64) / 4.0;
    let fy = (t.lat0 as f64 + 4.0 - lat) / 4.0;
    ((0.0..1.0).contains(&fx) && (0.0..=1.0).contains(&fy)).then_some((fx, fy))
}

/// Bilinear brightness on the tile's overview at the tile fractions (fx, fy); None over nodata. An overview pixel covers
/// 16 x 16 tile pixels, and the last one fewer: the scale comes from the tile's size when that is known.
fn overview_value(ov: &Chunk, fx: f64, fy: f64, tile: Option<TileMeta>) -> Option<f32> {
    let (sx, sy) = match tile {
        Some(m) => (m.w as f64 / OV_FACTOR as f64, m.h as f64 / OV_FACTOR as f64),
        None => (ov.w as f64, ov.h as f64),
    };
    let (x, y) = (fx * sx - 0.5, fy * sy - 0.5);
    let (x0, y0) = (x.floor().clamp(0.0, (ov.w - 1) as f64) as usize, y.floor().clamp(0.0, (ov.h - 1) as f64) as usize);
    let (x1, y1) = ((x0 + 1).min(ov.w - 1), (y0 + 1).min(ov.h - 1));
    let (tx, ty) = ((x - x0 as f64).clamp(0.0, 1.0) as f32, (y - y0 as f64).clamp(0.0, 1.0) as f32);
    let p = |xx: usize, yy: usize| ov.data[yy * ov.w + xx] as f32;
    let v = lerp(lerp(p(x0, y0), p(x1, y0), tx), lerp(p(x0, y1), p(x1, y1), tx), ty);
    if v < 2.0 {
        None
    } else {
        Some(v)
    }
}

/// A mast pixel can use native, quarter and overview data at once. Keep these across a chunk boundary.
type LocalChunk = ((TileId, u16, u16), Option<Arc<Chunk>>);

pub struct Sampler<'a> {
    store: StoreRef<'a>,
    /// The tiles it may read (a generator's, see `TileSet`); `None`: every tile that is ready.
    set: Option<Arc<TileSet>>,
    tile: Option<(TileId, bool, Option<TileMeta>, (u64, u64))>,
    recent: [Option<LocalChunk>; 6],
    epoch: (u64, u64),
}

/// Which pixels a sampler reads: the tile's own, its quarter-size copy, or that copy made of the tile's own pixels.
#[derive(Clone, Copy, PartialEq)]
enum Level {
    Tile,
    Quarter,
    QuarterOfTile,
}

/// The store a sampler reads from: borrowed for short-lived (per-thread) use, shared for samplers kept in long-lived objects.
enum StoreRef<'a> {
    Borrowed(&'a CtxStore),
    Shared(Arc<CtxStore>),
}

impl std::ops::Deref for StoreRef<'_> {
    type Target = CtxStore;
    fn deref(&self) -> &CtxStore {
        match self {
            StoreRef::Borrowed(s) => s,
            StoreRef::Shared(s) => s,
        }
    }
}

impl CtxStore {
    pub fn sampler(&self) -> Sampler<'_> {
        Sampler { store: StoreRef::Borrowed(self), set: None, tile: None, recent: Default::default(), epoch: (0, 0) }
    }

    /// A sampler that keeps the store alive itself.
    pub fn sampler_shared(self: &Arc<Self>) -> Sampler<'static> {
        Sampler { store: StoreRef::Shared(self.clone()), set: None, tile: None, recent: Default::default(), epoch: (0, 0) }
    }

    /// A sampler that reads the tiles of `set` only: a tile that has arrived since is not there for it.
    pub fn sampler_in(&self, set: &Arc<TileSet>) -> Sampler<'_> {
        Sampler { store: StoreRef::Borrowed(self), set: Some(set.clone()), tile: None, recent: Default::default(), epoch: (0, 0) }
    }

    /// `sampler_in` that keeps the store alive itself.
    pub fn sampler_shared_in(self: &Arc<Self>, set: &Arc<TileSet>) -> Sampler<'static> {
        Sampler { store: StoreRef::Shared(self.clone()), set: Some(set.clone()), tile: None, recent: Default::default(), epoch: (0, 0) }
    }
}

impl Sampler<'_> {
    /// What the store has gained (tiles, and chunks that were readable after all) up to now.
    fn gained(&self) -> (u64, u64) {
        (self.store.epoch(), self.store.recoveries())
    }

    fn tile_state(&mut self, t: TileId) -> (bool, Option<TileMeta>) {
        let epoch = self.gained();
        if let Some((id, ready, meta, at)) = self.tile {
            // a tile that was not there (or not readable, or has been replaced) is looked at again once the store has
            // gained one, or a chunk it could not read before
            if id == t && at == epoch {
                return (ready, meta);
            }
        }
        let ready = self.set.as_ref().is_none_or(|s| s.contains(t)) && self.store.is_ready(t);
        let meta = if ready { self.store.tile_meta(t) } else { None };
        self.tile = Some((t, ready, meta, epoch));
        (ready, meta)
    }

    /// A chunk of a tile, loaded again once the store has gained a tile or a chunk that failed (it may have been repaired).
    fn chunk_of(&mut self, t: TileId, r: u16, c: u16) -> Option<&Arc<Chunk>> {
        let epoch = self.gained();
        if self.epoch != epoch {
            self.recent = Default::default();
            self.epoch = epoch;
        }
        let key = (t, r, c);
        let hit = |slot: &Option<LocalChunk>| matches!(slot, Some((k, _)) if *k == key);
        if !hit(&self.recent[0]) {
            if let Some(i) = self.recent.iter().position(hit) {
                self.recent.swap(0, i);
            } else {
                self.recent.rotate_right(1);
                self.recent[0] = Some((key, self.store.load(t, r, c)));
            }
        }
        self.recent[0].as_ref()?.1.as_ref()
    }

    fn pixel(&mut self, t: TileId, key: (u16, u16), x: usize, y: usize) -> Option<u8> {
        let ch = self.chunk_of(t, key.0, key.1)?;
        ch.data.get((y % CHUNK) * ch.w + (x % CHUNK)).copied().filter(|&v| v > 2)
    }

    /// Brightness (3..255) at a position; bilinear at full resolution for footprints under 20 m (averaged over
    /// the footprint), bilinear on the 20 m quarter-size copy up to 80 m, on the 80 m overview above that. None without
    /// data.
    pub fn sample(&mut self, lon: f64, lat: f64, footprint_m: f64) -> Option<f32> {
        let t = TileId::containing(lon, lat)?;
        let (ready, meta) = self.tile_state(t);
        if !ready {
            return None;
        }
        let (fx, fy) = tile_fractions(t, lon, lat)?;
        if footprint_m >= 20.0 {
            // the quarter-size copy (20 m) for pixels finer than the overview's (80 m); a tile made before the copies, or
            // whose copy cannot be read, gives the same means of 4 x 4 of its own pixels until it has one
            if let Some(m) = meta.filter(|_| footprint_m < OV_FACTOR as f64 * PIXEL_M) {
                let (x4, y4) = (((fx * m.w as f64) as usize / M4_FACTOR).min(m.w.div_ceil(M4_FACTOR) - 1), ((fy * m.h as f64) as usize / M4_FACTOR).min(m.h.div_ceil(M4_FACTOR) - 1));
                let level = if m.m4 && self.chunk_of(t, M4_BASE + (y4 / CHUNK) as u16, (x4 / CHUNK) as u16).is_some() { Level::Quarter } else { Level::QuarterOfTile };
                if let Some(v) = self.bilinear(t, m, level, fx, fy, footprint_m) {
                    return Some(v);
                }
            }
            return overview_value(self.chunk_of(t, OV_KEY, 0)?, fx, fy, meta);
        }
        self.bilinear(t, meta?, Level::Tile, fx, fy, footprint_m)
    }

    /// The size (m) of the pixels of the imagery at a position, at its finest (that of its tile); None without data.
    pub fn pixel_m(&mut self, lon: f64, lat: f64) -> Option<f64> {
        self.tile_pixel_m(TileId::containing(lon, lat)?)
    }

    pub(crate) fn tile_pixel_m(&mut self, t: TileId) -> Option<f64> {
        let (ready, meta) = self.tile_state(t);
        let m = meta.filter(|_| ready)?;
        Some(4.0 * M_PER_DEG / m.w.max(m.h).max(1) as f64)
    }

    /// A pixel of the quarter-size copy made from the tile's own chunks as `Quarter` makes it: the mean of the pixels with
    /// data of its 4 x 4 pixels of the tile (they lie in one chunk).
    fn quarter_pixel(&mut self, t: TileId, meta: TileMeta, x4: usize, y4: usize) -> Option<u8> {
        let (x0, y0) = (x4 * M4_FACTOR, y4 * M4_FACTOR);
        let ch = self.chunk_of(t, (y0 / CHUNK) as u16, (x0 / CHUNK) as u16)?;
        let (mut sum, mut cnt) = (0u32, 0u32);
        for y in y0..(y0 + M4_FACTOR).min(meta.h) {
            for x in x0..(x0 + M4_FACTOR).min(meta.w) {
                let v = *ch.data.get((y % CHUNK) * ch.w + (x % CHUNK))?;
                if v != 0 {
                    sum += v as u32;
                    cnt += 1;
                }
            }
        }
        sum.checked_div(cnt).map(|v| v as u8).filter(|&v| v > 2)
    }

    /// Bilinear brightness at the tile fractions (`fx`, `fy`) of the tile or of its quarter-size copy (`level`),
    /// averaged over the footprint (up to 4 x 4 of its pixels); None without data.
    fn bilinear(&mut self, t: TileId, meta: TileMeta, level: Level, fx: f64, fy: f64, footprint_m: f64) -> Option<f32> {
        let factor = if level == Level::Tile { 1 } else { M4_FACTOR };
        let (w, h) = (meta.w.div_ceil(factor), meta.h.div_ceil(factor));
        let (sx, sy) = (meta.w as f64 / factor as f64, meta.h as f64 / factor as f64);
        let base = if factor == 1 { 0 } else { M4_BASE };
        let taps = (footprint_m / (PIXEL_M * factor as f64)).round().clamp(1.0, 4.0);
        let offsets: &[f64] = if taps <= 1.0 { &[0.0] } else { &[-0.25, 0.25] };
        let (mut acc, mut n) = (0.0f32, 0.0f32);
        for &oy in offsets {
            for &ox in offsets {
                let px = (fx * sx + ox * taps - 0.5).clamp(0.0, (w - 1) as f64);
                let py = (fy * sy + oy * taps - 0.5).clamp(0.0, (h - 1) as f64);
                let (x0, y0) = (px.floor(), py.floor());
                let (tx, ty) = (((px - x0).clamp(0.0, 1.0)) as f32, ((py - y0).clamp(0.0, 1.0)) as f32);
                let (x0, y0) = (x0 as usize, y0 as usize);
                let (x1, y1) = ((x0 + 1).min(w - 1), (y0 + 1).min(h - 1));
                let mut vals = [(0.0f32, 0.0f32); 4];
                for (i, (xx, yy, w)) in [(x0, y0, (1.0 - tx) * (1.0 - ty)), (x1, y0, tx * (1.0 - ty)), (x0, y1, (1.0 - tx) * ty), (x1, y1, tx * ty)].into_iter().enumerate() {
                    let v = if level == Level::QuarterOfTile { self.quarter_pixel(t, meta, xx, yy) } else { self.pixel(t, (base + (yy / CHUNK) as u16, (xx / CHUNK) as u16), xx, yy) };
                    if let Some(v) = v {
                        vals[i] = (v as f32, w);
                    }
                }
                let wsum: f32 = vals.iter().map(|v| v.1).sum();
                if wsum > 1e-4 {
                    acc += vals.iter().map(|v| v.0 * v.1).sum::<f32>() / wsum;
                    n += 1.0;
                }
            }
        }
        if n > 0.0 {
            Some(acc / n)
        } else {
            None
        }
    }
}

#[cfg(test)]
pub(crate) mod fixtures;

#[cfg(test)]
mod arrival_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_last_response_tells_the_size() {
        assert_eq!(last_content_length("HTTP/1.1 302 Found\r\nLocation: x\r\nContent-Length: 123\r\n\r\nHTTP/2 200\r\ncontent-length: 5000\r\n\r\n"), Some(5000));
        assert_eq!(last_content_length("HTTP/1.1 302 Found\r\nContent-Length: 123\r\n\r\nHTTP/1.1 200 OK\r\nServer: x\r\n\r\n"), None);
        assert_eq!(last_content_length(""), None);
    }

    #[test]
    fn tile_names_and_urls() {
        assert_eq!(TileId { lon0: -4, lat0: -4 }.name(), "E-004_N-04");
        assert_eq!(TileId { lon0: 8, lat0: 84 }.name(), "E008_N84");
        assert_eq!(TileId { lon0: 40, lat0: 16 }.name(), "E040_N16");
        assert_eq!(TileId { lon0: -180, lat0: -88 }.name(), "E-180_N-88");
        assert_eq!(
            TileId { lon0: 136, lat0: -8 }.url(),
            "https://murray-lab.caltech.edu/CTX/V01/tiles/MurrayLab_GlobalCTXMosaic_V01_E136_N-08.zip"
        );
    }

    #[test]
    fn tile_names_round_trip_through_parse() {
        for t in [
            TileId { lon0: -4, lat0: -4 },
            TileId { lon0: 8, lat0: 84 },
            TileId { lon0: 136, lat0: -8 },
            TileId { lon0: -180, lat0: -88 },
        ] {
            assert_eq!(TileId::parse(&t.name()), Some(t));
            assert_eq!(TileId::parse(&format!("data/_work/MurrayLab_GlobalCTXMosaic_V01_{}.zip", t.name())), Some(t));
        }
        assert_eq!(TileId::parse("E005_N-04"), None);
        assert_eq!(TileId::parse("garbage"), None);
    }

    #[test]
    fn containing_tile() {
        // Jezero 77.45E 18.4N -> E076_N16; Gale 137.44E -4.59 -> E136_N-08
        assert_eq!(TileId::containing(77.45, 18.4).unwrap().name(), "E076_N16");
        assert_eq!(TileId::containing(137.44, -4.59).unwrap().name(), "E136_N-08");
        assert_eq!(TileId::containing(-0.5, -0.5).unwrap().name(), "E-004_N-04");
        assert_eq!(TileId::containing(190.0, 0.0).unwrap().lon0, -172);
        assert!(TileId::containing(10.0, 89.0).is_none());
        assert_eq!(TileId::containing(10.0, 87.9).unwrap().lat0, 84);
    }

    /// A tile of w x h pixels of one brightness, converted and put into the store under `data_dir`.
    fn flat_tile(data_dir: &Path, t: TileId, w: usize, h: usize, value: u8) {
        let name = t.name();
        let tif = data_dir.join("_work").join(format!("{}.tif", name));
        fs::write(&tif, crate::tiff::tests::make_tiff(w, h, 8, 1, &vec![value; w * h])).unwrap();
        let part = data_dir.join("ctx").join(format!("{}.partial", name));
        convert_tiff(&tif, &part, &data_dir.join("_work"), &ConvertParams::default(), &Progress::new()).unwrap();
        fs::rename(&part, data_dir.join("ctx").join(&name)).unwrap();
        let _ = fs::remove_file(&tif);
    }

    #[test]
    fn checksums_detect_valid_but_substituted_pixels_and_repair_the_right_level() {
        if !jxl::tools_available() {
            eprintln!("skipped: cjxl/djxl missing");
            return;
        }
        let dir = fixtures::scratch("swapped_images");
        let store = CtxStore::new(&dir);
        store.set_offline(true);
        let a = TileId { lon0: 8, lat0: 4 };
        let b = TileId { lon0: 12, lat0: 4 };
        for (t, value) in [(a, 90), (b, 210)] {
            fixtures::install(&store, &dir, t, 80, 64, &fixtures::flat(value));
        }
        let tile = store.tile_dir(a);
        let native = tile.join("c_0_0.jxl");
        let saved = fs::read(&native).unwrap();
        assert!(checksums::audit(&tile, a).unwrap().same);
        let reference = dir.join("from_native");
        fs::create_dir(&reference).unwrap();
        fs::copy(&native, reference.join("c_0_0.jxl")).unwrap();
        add_quarter_level(&reference, &dir.join("_work"), &ConvertParams::default(), &Progress::new()).unwrap();
        for name in ["m4_0_0.jxl", "ov.jxl"] {
            let path = tile.join(name);
            let expected = jxl::decode_gray(&reference.join(name)).unwrap();
            fs::copy(store.tile_dir(b).join(name), &path).unwrap();
            assert!(verify_tile(&tile, 1).unwrap_err().contains("checksum"));
            assert!(store.verify_or_repair(a, "", 1).unwrap());
            assert_eq!(verify_tile(&tile, 1), Ok((80, 64)));
            assert_eq!(jxl::decode_gray(&path).unwrap(), expected);
            assert_eq!(fs::read(&native).unwrap(), saved);
        }
        fs::remove_file(tile.join(M4_DONE)).unwrap();
        assert!(verify_tile(&tile, 1).unwrap_err().contains("metadata"));
        assert!(store.verify_or_repair(a, "", 1).unwrap());
        assert_eq!(verify_tile(&tile, 1), Ok((80, 64)));
        fs::copy(store.tile_dir(b).join("c_0_0.jxl"), &native).unwrap();
        assert!(verify_tile(&tile, 1).unwrap_err().contains("native CTX checksum"));
        assert!(store.verify_or_repair(a, "", 1).is_err());
        fs::write(&native, saved).unwrap();
        fs::write(tile.join(checksums::FILE), b"{").unwrap();
        assert!(verify_tile(&tile, 1).unwrap_err().contains("invalid checksums"));
        assert!(!store.verify_or_repair(a, "", 1).unwrap());
        assert!(checksums::audit(&tile, a).unwrap().same);
        fs::remove_dir_all(dir).unwrap();
    }

    /// `check-data --verify`: a whole tile of 2 x 2 chunks passes with its size, and each kind of damage is found: a chunk
    /// missing, one that does not decode, one of another size, an overview of another size, a manifest of another size,
    /// a tile of nothing but no-data.
    #[test]
    fn a_tile_is_verified_to_the_last_chunk() {
        if !jxl::tools_available() {
            eprintln!("skipped: cjxl/djxl missing");
            return;
        }
        let dir = scratch("verify_tile");
        let (w, h) = (CHUNK + 52, CHUNK + 12);
        flat_tile(&dir, TileId { lon0: 8, lat0: 0 }, w, h, 100);
        flat_tile(&dir, TileId { lon0: 8, lat0: 4 }, 40, 30, 1);
        let whole = dir.join("ctx").join("E008_N00");
        assert_eq!(verify_tile(&whole, 4), Ok((w, h)));
        let damaged = |what: &dyn Fn(&Path)| {
            let copy = dir.join("ctx").join("copy");
            let _ = fs::remove_dir_all(&copy);
            fs::create_dir_all(&copy).unwrap();
            for e in fs::read_dir(&whole).unwrap() {
                let e = e.unwrap();
                fs::copy(e.path(), copy.join(e.file_name())).unwrap();
            }
            what(&copy);
            verify_tile(&copy, 4).unwrap_err()
        };
        let e = damaged(&|d| fs::remove_file(d.join("c_1_1.jxl")).unwrap());
        assert!(e.contains("3 of the 4 chunks"), "{}", e);
        let e = damaged(&|d| fs::write(d.join("c_0_1.jxl"), b"not a picture").unwrap());
        assert!(e.contains("c_0_1 does not decode"), "{}", e);
        let e = damaged(&|d| {
            fs::copy(d.join("c_1_1.jxl"), d.join("c_0_0.jxl")).unwrap();
        });
        assert!(e.contains("c_0_0 is 52 x 12, not 2048 x 2048"), "{}", e);
        let e = damaged(&|d| {
            fs::copy(d.join("c_1_1.jxl"), d.join("ov.jxl")).unwrap();
        });
        assert!(e.contains("the overview is 52 x 12"), "{}", e);
        let e = damaged(&|d| fs::write(d.join(MANIFEST), format!("{{\"width\": {}, \"height\": {}}}", w + 1, h)).unwrap());
        assert!(e.contains("the manifest says"), "{}", e);
        fs::write(whole.join(MANIFEST), format!("{{\"width\": {}, \"height\": {}}}", w, h)).unwrap();
        assert_eq!(verify_tile(&whole, 4), Ok((w, h)), "with a manifest that agrees");
        fs::write(whole.join(MANIFEST), [0xff]).unwrap();
        assert!(verify_tile(&whole, 2).unwrap_err().contains(MANIFEST));
        let mut m = serde_json::json!({"width": w, "height": h, "tile": "E008_N04", "verified": true, "chunks": 4, "chunk": CHUNK});
        fs::write(whole.join(MANIFEST), m.to_string()).unwrap();
        assert!(verify_tile(&whole, 2).unwrap_err().contains("E008_N04"));
        m["tile"] = "E008_N00".into();
        fs::write(whole.join(MANIFEST), m.to_string()).unwrap();
        assert_eq!(verify_tile(&whole, 2), Ok((w, h)));
        for (field, wrong) in [("verified", false.into()), ("chunks", 5.into()), ("chunk", 123.into())] {
            let mut bad = m.clone();
            bad[field] = wrong;
            fs::write(whole.join(MANIFEST), bad.to_string()).unwrap();
            assert!(verify_tile(&whole, 2).unwrap_err().contains("verification flag"));
        }
        let e = verify_tile(&dir.join("ctx").join("E008_N04"), 1).unwrap_err();
        assert!(e.contains("no ground"), "{}", e);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_position_on_the_edge_between_two_tiles_is_sampled_not_skipped() {
        if !jxl::tools_available() {
            eprintln!("skipped: cjxl/djxl missing");
            return;
        }
        let dir = scratch("tile_edges");
        // tiles one above the other from -12 to 12 degrees of latitude, so that the edges at -8, -4, 0, 4 and 8 lie between
        // two tiles, each tile of its own brightness and of a size that is no multiple of a chunk
        let lats = [-12, -8, -4, 0, 4, 8];
        let value = |lat0: i32| (60 + 30 * lats.iter().position(|l| *l == lat0).unwrap()) as u8;
        for (i, lat0) in lats.iter().enumerate() {
            flat_tile(&dir, TileId { lon0: 8, lat0: *lat0 }, 70 + 3 * i, 50 + 2 * i, value(*lat0));
        }
        let store = CtxStore::new(&dir);
        let mut dense = store.sampler();
        for edge in [-8, -4, 0, 4, 8] {
            // a hair south of the edge is the tile below it; the edge itself and what is north of it belong to the tile that begins there
            for (lat, tile) in [(edge as f64 - 1e-6, edge - 4), (edge as f64, edge), (edge as f64 + 1e-6, edge)] {
                for lon in [8.0, 10.0, 11.999_999] {
                    for footprint in [0.5, 5.0, 10.0, 30.0, 100.0] {
                        let want = value(tile) as f32;
                        let direct = store.sample(lon, lat, footprint);
                        let near = dense.sample(lon, lat, footprint);
                        assert!(direct.is_some_and(|v| (v - want).abs() < 3.0), "direct sampling at {} {} (footprint {} m): {:?}, wanted {}", lon, lat, footprint, direct, want);
                        assert!(near.is_some_and(|v| (v - want).abs() < 3.0), "dense sampling at {} {} (footprint {} m): {:?}, wanted {}", lon, lat, footprint, near, want);
                    }
                }
            }
        }
        // the south edge of the southernmost tile is its last row, and a position that is outside every tile has nothing
        assert!(store.sample(10.0, -12.0, 5.0).is_some() && dense.sample(10.0, -12.0, 5.0).is_some());
        assert!(store.sample(10.0, 11.999_999, 5.0).is_some() && dense.sample(10.0, 11.999_999, 5.0).is_some());
        assert!(store.sample(10.0, 12.0, 5.0).is_none() && dense.sample(10.0, 12.0, 5.0).is_none());
        assert!(store.sample(10.0, -12.000_001, 5.0).is_none() && dense.sample(10.0, -12.000_001, 5.0).is_none());
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_position_on_a_meridian_between_two_tiles_belongs_to_the_one_to_the_east_also_across_the_antimeridian() {
        if !jxl::tools_available() {
            eprintln!("skipped: cjxl/djxl missing");
            return;
        }
        let dir = scratch("tile_meridians");
        // tiles side by side from 172 degrees east to -172 (the antimeridian is the edge between the second and the third),
        // each of its own brightness and of a size that is no multiple of a chunk
        let lons = [172, 176, -180, -176];
        let value = |lon0: i32| (60 + 40 * lons.iter().position(|l| *l == lon0).unwrap()) as u8;
        for (i, lon0) in lons.iter().enumerate() {
            flat_tile(&dir, TileId { lon0: *lon0, lat0: 0 }, 70 + 3 * i, 50 + 2 * i, value(*lon0));
        }
        let store = CtxStore::new(&dir);
        let mut dense = store.sampler();
        // a hair west of a meridian is the tile to its west; the meridian itself and what is east of it belong to the tile
        // that begins there; longitudes beyond -180..180 name the places they wrap to
        let places = [
            (175.999_999, 172),
            (176.0, 176),
            (176.000_001, 176),
            (179.999_999, 176),
            (180.0, -180),
            (180.000_001, -180),
            (-180.0, -180),
            (-179.999_999, -180),
            (-180.000_001, 176),
            (-176.000_001, -180),
            (-176.0, -176),
            (-175.999_999, -176),
            (540.0, -180),
            (-540.0, -180),
            (539.999_999, 176),
            (-540.000_001, 176),
        ];
        for (lon, tile) in places {
            let want = value(tile) as f32;
            for lat in [0.0, 1.5, 3.999_999] {
                for footprint in [0.5, 5.0, 10.0, 30.0, 100.0] {
                    let direct = store.sample(lon, lat, footprint);
                    let near = dense.sample(lon, lat, footprint);
                    assert!(direct.is_some_and(|v| (v - want).abs() < 3.0), "direct sampling at {} {} (footprint {} m): {:?}, wanted {}", lon, lat, footprint, direct, want);
                    assert!(near.is_some_and(|v| (v - want).abs() < 3.0), "dense sampling at {} {} (footprint {} m): {:?}, wanted {}", lon, lat, footprint, near, want);
                }
            }
        }
        // beyond the last tiles there is nothing
        assert!(store.sample(-172.0, 1.0, 5.0).is_none() && dense.sample(-172.0, 1.0, 5.0).is_none());
        assert!(store.sample(171.999_999, 1.0, 5.0).is_none() && dense.sample(171.999_999, 1.0, 5.0).is_none());
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn neighbors_wrap_longitude() {
        let n = TileId { lon0: 176, lat0: 0 }.neighbors();
        assert_eq!(n.len(), 8);
        assert!(n.iter().any(|t| t.lon0 == -180));
        assert_eq!(TileId { lon0: 0, lat0: 84 }.neighbors().len(), 5);
    }

    #[test]
    fn convert_and_sample_synthetic_tile() {
        if !jxl::tools_available() {
            eprintln!("skipped: cjxl/djxl missing");
            return;
        }
        let dir = std::env::temp_dir().join(format!("marsrover_ctx_{}", std::process::id()));
        let data_dir = dir.join("data");
        fs::create_dir_all(data_dir.join("ctx")).unwrap();
        fs::create_dir_all(data_dir.join("_work")).unwrap();
        // 3000 x 2300 px gradient "tile" (2 x 2 chunks, a nodata hole in the corner)
        let (w, h) = (3000usize, 2300usize);
        let px: Vec<u8> = (0..w * h)
            .map(|i| {
                let (x, y) = (i % w, i / w);
                if x < 200 && y < 200 {
                    0
                } else {
                    (40 + (x * 150 / w) + (y * 60 / h)) as u8
                }
            })
            .collect();
        let tif = data_dir.join("_work").join("E008_N16.tif");
        fs::write(&tif, crate::tiff::tests::make_tiff(w, h, 8, 1, &px)).unwrap();
        let store = CtxStore::new(&data_dir);
        let prog = Progress::new();
        let part = data_dir.join("ctx").join("E008_N16.partial");
        convert_tiff(&tif, &part, &data_dir.join("_work"), &ConvertParams::default(), &prog).unwrap();
        fs::rename(&part, store.tile_dir(TileId { lon0: 8, lat0: 16 })).unwrap();
        assert!(store.is_ready(TileId { lon0: 8, lat0: 16 }));
        assert!(fs::read_dir(data_dir.join("_work")).unwrap().all(|e| !e.unwrap().file_name().to_string_lossy().ends_with(".pgm")));
        // centre of the tile: lon 10, lat 18 -> pixel (1500, 1150)
        let v = store.sample(10.0, 18.0, 5.0).unwrap();
        let want = (40 + 1500 * 150 / w + 1150 * 60 / h) as f32;
        assert!((v - want).abs() < 6.0, "{} vs {}", v, want);
        // the nodata hole in the upper-left corner
        assert!(store.sample(8.01, 19.99, 5.0).is_none());
        // outside any converted tile
        assert!(store.sample(20.0, 18.0, 5.0).is_none());
        // coarse footprint uses the overview
        let ov = store.sample(10.0, 18.0, 100.0).unwrap();
        assert!((ov - want).abs() < 8.0, "{} vs {}", ov, want);
        // dense sampler: bilinear, continuous across the 2048 px chunk border, honours the nodata hole
        let mut sm = store.sampler();
        let v = sm.sample(10.0, 18.0, 0.125).unwrap();
        assert!((v - want).abs() < 6.0, "{} vs {}", v, want);
        let border = 8.0 + 4.0 * 2048.0 / w as f64;
        let eps = 0.4 / w as f64 * 4.0;
        let (a, b) = (sm.sample(border - eps, 18.0, 1.0).unwrap(), sm.sample(border + eps, 18.0, 1.0).unwrap());
        assert!((a - b).abs() < 1.0, "chunk seam {} vs {}", a, b);
        let sub = (sm.sample(10.0 + 0.2 / w as f64 * 4.0, 18.0, 1.0).unwrap() - v).abs();
        assert!(sub < 0.2, "bilinear is smooth between pixels: {}", sub);
        assert!(sm.sample(8.01, 19.99, 1.0).is_none());
        assert!(sm.sample(20.0, 18.0, 1.0).is_none());
        let coarse = sm.sample(10.0, 18.0, 60.0).unwrap();
        assert!((coarse - want).abs() < 8.0);
        // threads that need the same chunks share one decode and the cache accounting stays exact
        let fresh = CtxStore::new(&data_dir);
        std::thread::scope(|s| {
            for _ in 0..16 {
                s.spawn(|| {
                    let mut sm = fresh.sampler();
                    for (lon, fp) in [(10.0, 1.0), (10.0, 100.0), (8.5, 1.0)] {
                        sm.sample(lon, 18.0, fp);
                    }
                });
            }
        });
        let cache = fresh.cache.lock().unwrap();
        assert!(cache.map.values().all(|c| c.get().is_some_and(|v| v.data.len() == c.bytes())));
        assert!(cache.map.len() >= 3);
        drop(cache);
        fs::remove_dir_all(&dir).ok();
    }

    /// The quarter-size copy of a tile: made with the tile, each pixel the mean of 4 x 4 of its pixels (across two bands of
    /// chunks of the copy in a tall tile and two columns in a wide one); read for the pixels of 20 to 80 m, which see the
    /// detail of the tile that the overview's 80 m pixels blur (a tile without the copy gives the overview there, as before);
    /// checked by `verify_tile`; and made again from the chunks of a tile that has none.
    #[test]
    fn a_tile_has_a_quarter_size_copy_for_the_pixels_of_20_to_80_m_and_an_old_tile_gets_one() {
        if !jxl::tools_available() {
            eprintln!("skipped: cjxl/djxl missing");
            return;
        }
        let dir = scratch("quarter");
        // stripes 12 pixels (60 m) wide, dark and bright, and a corner of no data
        let stripes = |w: usize, h: usize| -> Vec<u8> { (0..w * h).map(|i| if i % w < 8 && i / w < 8 { 0 } else if (i % w / 12) % 2 == 0 { 70 } else { 170 }).collect() };
        let quarter_of = |px: &[u8], w: usize, h: usize| -> Vec<u8> {
            let (w4, h4) = (w.div_ceil(4), h.div_ceil(4));
            (0..w4 * h4)
                .map(|i| {
                    let (x4, y4) = (i % w4, i / w4);
                    let v: Vec<u32> = (y4 * 4..(y4 * 4 + 4).min(h)).flat_map(|y| (x4 * 4..(x4 * 4 + 4).min(w)).map(move |x| (x, y))).map(|(x, y)| px[y * w + x] as u32).filter(|&v| v != 0).collect();
                    if v.is_empty() {
                        0
                    } else {
                        (v.iter().sum::<u32>() / v.len() as u32) as u8
                    }
                })
                .collect()
        };
        // the copy as its chunks hold it, against the mean of the tile's pixels
        let copy_error = |tile: &Path, want: &[u8], w4: usize, h4: usize| -> f64 {
            let (mut sum, mut n) = (0u64, 0u64);
            for r in 0..h4.div_ceil(CHUNK) {
                for c in 0..w4.div_ceil(CHUNK) {
                    let (cw, ch, data) = jxl::decode_gray(&tile.join(format!("m4_{}_{}.jxl", r, c))).unwrap();
                    assert_eq!((cw, ch), (CHUNK.min(w4 - c * CHUNK), CHUNK.min(h4 - r * CHUNK)), "chunk m4_{}_{}", r, c);
                    for y in 0..ch {
                        for x in 0..cw {
                            sum += (data[y * cw + x] as i32 - want[(r * CHUNK + y) * w4 + c * CHUNK + x] as i32).unsigned_abs() as u64;
                            n += 1;
                        }
                    }
                }
            }
            assert_eq!(n as usize, w4 * h4, "the copy covers the whole tile");
            sum as f64 / n as f64
        };
        let (tall, wide) = (TileId { lon0: 8, lat0: 16 }, TileId { lon0: 12, lat0: 16 });
        let store = CtxStore::new(&dir);
        for (t, w, h) in [(tall, 300, 4 * CHUNK + 8), (wide, 4 * CHUNK + 160, 64)] {
            let px = stripes(w, h);
            let tif = dir.join("_work").join(format!("{}.tif", t.name()));
            fs::write(&tif, crate::tiff::tests::make_tiff(w, h, 8, 1, &px)).unwrap();
            let part = dir.join("ctx").join(format!("{}.partial", t.name()));
            let conv = convert_tiff(&tif, &part, &dir.join("_work"), &ConvertParams::default(), &Progress::new()).unwrap();
            fs::rename(&part, store.tile_dir(t)).unwrap();
            let (w4, h4) = (w.div_ceil(4), h.div_ceil(4));
            assert_eq!(conv.quarter_chunks, 2, "{}: two chunks of the copy", t.name());
            assert!(store.has_quarter(t));
            let mark: serde_json::Value = serde_json::from_slice(&fs::read(store.tile_dir(t).join(M4_DONE)).unwrap()).unwrap();
            assert_eq!((mark["width"].as_u64(), mark["height"].as_u64()), (Some(w4 as u64), Some(h4 as u64)));
            let err = copy_error(&store.tile_dir(t), &quarter_of(&px, w, h), w4, h4);
            assert!(err < 3.0, "{}: the copy is the mean of 4 x 4 pixels of the tile (mean error {:.2})", t.name(), err);
            assert_eq!(verify_tile(&store.tile_dir(t), 2), Ok((w, h)));
        }
        // across the stripes of the wide tile: the middles of a dark and of a bright stripe, and of a dark one in the second
        // column of chunks of the copy; the dense sampler and the direct one (which takes the mean over the footprint, wider
        // than a stripe at 60 m and more)
        let at = |x: f64| (12.0 + 4.0 * x / (4 * CHUNK + 160) as f64, 18.0);
        let read = |store: &CtxStore, fp: f64| {
            let mut sm = store.sampler();
            [6.0, 18.0, 8214.0].map(|x| {
                let (lon, lat) = at(x);
                (sm.sample(lon, lat, fp).unwrap(), store.sample(lon, lat, fp).unwrap())
            })
        };
        let stripe = [70.0, 170.0, 70.0];
        let sharp = |store: &CtxStore, fp: f64, direct: bool| read(store, fp).iter().zip(stripe).all(|(&(a, b), want)| (a - want).abs() < 10.0 && (!direct || (b - want).abs() < 10.0));
        for fp in [20.0, 30.0, 50.0, 79.0] {
            assert!(sharp(&store, fp, fp <= 50.0), "{} m: {:?}, the stripes are {:?}", fp, read(&store, fp), stripe);
        }
        // the overview's pixels are as wide as a dark and a bright stripe together, and it takes over at its 80 m
        let blurred = |v: f32| (v - 70.0).abs() > 15.0 && (v - 170.0).abs() > 15.0;
        assert!(read(&store, 80.0).iter().all(|&(a, b)| blurred(a) && blurred(b)), "{:?}", read(&store, 80.0));
        let mut sm = store.sampler();
        let (lon, lat) = wide.center();
        let mast = |sampler: &mut Sampler| [0.5, 32.0, 90.0].map(|fp| sampler.sample(lon, lat, fp).unwrap());
        let reference = mast(&mut sm);
        store.cache.lock().unwrap().map.clear();
        for _ in 0..500 { assert_eq!(mast(&mut sm), reference); }
        assert!(store.cache.lock().unwrap().map.is_empty(), "the mast uses three levels without repeatedly re-entering the store");
        // a tile of an earlier version, without the copy: the same means of 4 x 4 of its own pixels for 20 to 80 m (the
        // direct sampler averages over the footprint)
        for e in fs::read_dir(store.tile_dir(wide)).unwrap() {
            let p = e.unwrap().path();
            let name = p.file_name().unwrap().to_string_lossy().to_string();
            if name.starts_with("m4_") || name == M4_DONE {
                fs::remove_file(p).unwrap();
            }
        }
        let old = CtxStore::new(&dir);
        assert!(!old.has_quarter(wide));
        assert!(sharp(&old, 40.0, true), "{:?}", read(&old, 40.0));
        assert_eq!(verify_tile(&old.tile_dir(wide), 2), Ok((4 * CHUNK + 160, 64)), "a tile without the copy is whole");
        // which `add_quarter` gives it, from its own chunks; the samplers of the store read it at once
        let mut sm = old.sampler();
        let (lon, lat) = at(6.0);
        assert!((sm.sample(lon, lat, 40.0).unwrap() - 70.0).abs() < 10.0);
        assert!(old.add_quarter(wide, &Progress::new()).unwrap());
        assert!(old.has_quarter(wide) && !old.add_quarter(wide, &Progress::new()).unwrap(), "made once");
        assert!((sm.sample(lon, lat, 40.0).unwrap() - 70.0).abs() < 10.0);
        let (w, h) = (4 * CHUNK + 160, 64);
        let err = copy_error(&old.tile_dir(wide), &quarter_of(&stripes(w, h), w, h), w.div_ceil(4), h.div_ceil(4));
        assert!(err < 4.0, "the copy made from the chunks (mean error {:.2})", err);
        assert!(sharp(&old, 40.0, true), "{:?}", read(&old, 40.0));
        assert_eq!(verify_tile(&old.tile_dir(wide), 2), Ok((w, h)));
        assert!(fs::read_dir(dir.join("_work")).unwrap().all(|e| !e.unwrap().file_name().to_string_lossy().ends_with(".pgm")), "no scratch files are left");
        // a chunk of the copy that is gone is found
        fs::remove_file(old.tile_dir(wide).join("m4_0_1.jxl")).unwrap();
        let e = verify_tile(&old.tile_dir(wide), 2).unwrap_err();
        assert!(e.contains("m4_0_1 of the quarter-size copy does not decode"), "{}", e);
        let tile = old.tile_dir(wide);
        let original = fs::read(tile.join("c_0_0.jxl")).unwrap();
        let overview = fs::read(tile.join("ov.jxl")).unwrap();
        old.set_offline(true);
        assert!(old.verify_or_repair(wide, "", 2).unwrap());
        assert_eq!(fs::read(tile.join("ov.jxl")).unwrap(), overview);
        assert_eq!(verify_tile(&tile, 2), Ok((w, h)));
        fs::write(tile.join("ov.jxl"), b"broken").unwrap();
        assert!(old.verify_or_repair(wide, "", 2).unwrap());
        assert_eq!(verify_tile(&tile, 2), Ok((w, h)));
        assert_eq!(fs::read(tile.join("c_0_0.jxl")).unwrap(), original);
        assert!(!old.verify_or_repair(wide, "", 2).unwrap());
        let last = tile.join("c_0_4.jxl");
        let saved = fs::read(&last).unwrap();
        let _ = fs::remove_file(tile.join(MANIFEST));
        fs::remove_file(&last).unwrap();
        assert!(old.verify_or_repair(wide, "", 2).is_err());
        assert!(verify_tile(&tile, 2).unwrap_err().contains("last row or column"));
        fs::write(&last, saved).unwrap();
        fs::remove_file(tile.join("c_0_1.jxl")).unwrap();
        assert!(old.verify_or_repair(wide, "", 2).is_err());
        assert_eq!(fs::read(tile.join("c_0_0.jxl")).unwrap(), original);
        fs::remove_dir_all(&dir).ok();
    }

    /// A tile made before the quarter-size copies, or whose copy cannot be read, gives the pixels of 20 to 80 m as the
    /// copy would, from its own 5 m chunks, not the 80 m overview; a copy that another program makes while the store is
    /// open (`ctx-fetch` beside the game), or makes again, is read once the store notices it.
    #[test]
    fn a_tile_without_a_readable_quarter_size_copy_gives_its_means_from_its_own_chunks_and_a_copy_made_meanwhile_is_noticed() {
        if !jxl::tools_available() {
            eprintln!("skipped: cjxl/djxl missing");
            return;
        }
        let dir = scratch("quarter_later");
        let t = TileId { lon0: 12, lat0: 16 };
        // stripes 12 pixels (60 m) wide, dark and bright
        let (w, h) = (600usize, 64usize);
        let px: Vec<u8> = (0..w * h).map(|i| if (i % w / 12) % 2 == 0 { 70 } else { 170 }).collect();
        let tif = dir.join("_work").join("stripes.tif");
        fs::write(&tif, crate::tiff::tests::make_tiff(w, h, 8, 1, &px)).unwrap();
        let part = dir.join("ctx").join(format!("{}.partial", t.name()));
        convert_tiff(&tif, &part, &dir.join("_work"), &ConvertParams::default(), &Progress::new()).unwrap();
        let tile = dir.join("ctx").join(t.name());
        fs::rename(&part, &tile).unwrap();
        // the tile as an earlier version made it: without the copy
        for e in fs::read_dir(&tile).unwrap() {
            let p = e.unwrap().path();
            let name = p.file_name().unwrap().to_string_lossy().to_string();
            if name.starts_with("m4_") || name == M4_DONE {
                fs::remove_file(p).unwrap();
            }
        }
        // the middles of a dark, a bright and a dark stripe
        let read = |sm: &mut Sampler, fp: f64| [6.0, 18.0, 30.0].map(|x| sm.sample(12.0 + 4.0 * x / w as f64, 18.0, fp).unwrap());
        let sharp = |v: [f32; 3]| v.iter().zip([70.0, 170.0, 70.0]).all(|(a, b)| (a - b).abs() < 10.0);
        let blurred = |v: [f32; 3]| v.iter().all(|a| (a - 70.0).abs() > 15.0 && (a - 170.0).abs() > 15.0);
        let quarter_read = |store: &CtxStore| store.cache.lock().unwrap().map.keys().any(|k| k.0 == t && k.1 >= M4_BASE && k.1 != OV_KEY);
        let live = CtxStore::new(&dir);
        let mut sm = live.sampler();
        let mut before = Vec::new();
        for fp in [19.99, 20.0, 40.0, 79.0] {
            let v = read(&mut sm, fp);
            assert!(sharp(v), "{} m without the copy: {:?}", fp, v);
            before.push(v);
        }
        assert!(blurred(read(&mut sm, 80.0)), "the overview from its 80 m on: {:?}", read(&mut sm, 80.0));
        assert!(!quarter_read(&live));
        // another program makes the copy while this one runs: noticed, read, and the pixels stay as they were
        assert!(CtxStore::new(&dir).add_quarter(t, &Progress::new()).unwrap());
        let epoch = live.epoch();
        live.notice_arrivals();
        assert!(live.epoch() > epoch, "the copy is noticed");
        for (fp, was) in [19.99, 20.0, 40.0, 79.0].into_iter().zip(&before) {
            let v = read(&mut sm, fp);
            assert!(v.iter().zip(was).all(|(a, b)| (a - b).abs() < 3.0), "{} m: {:?} from the copy, {:?} from the chunks", fp, v, was);
        }
        assert!(quarter_read(&live), "from the copy now");
        let epoch = live.epoch();
        live.notice_arrivals();
        assert_eq!(live.epoch(), epoch, "nothing new");
        // the copy made again (here a flat grey, to tell it apart), with a new mark: noticed as well
        std::thread::sleep(Duration::from_millis(50));
        let (pgm, jx) = (dir.join("_work").join("grey.pgm"), dir.join("_work").join("grey.jxl"));
        jxl::write_pgm(&pgm, w.div_ceil(4), h.div_ceil(4), &vec![120u8; w.div_ceil(4) * h.div_ceil(4)]).unwrap();
        assert!(jxl::spawn_encode(&pgm, &jx, 0.0, 1, 1, std::process::Stdio::null()).unwrap().wait().unwrap().success());
        fs::rename(&jx, tile.join("m4_0_0.jxl")).unwrap();
        let mark = fs::read(tile.join(M4_DONE)).unwrap();
        fs::write(tile.join(M4_DONE), mark).unwrap();
        live.notice_arrivals();
        assert!(read(&mut sm, 40.0).iter().all(|v| (v - 120.0).abs() < 2.0), "{:?}", read(&mut sm, 40.0));
        // a copy that cannot be read: the means of the tile's own chunks again
        fs::write(tile.join("m4_0_0.jxl"), b"not a picture").unwrap();
        let other = CtxStore::new(&dir);
        let mut sm = other.sampler();
        for (fp, was) in [20.0, 40.0, 79.0].into_iter().zip(&before[1..]) {
            let v = read(&mut sm, fp);
            assert!(v.iter().zip(was).all(|(a, b)| (a - b).abs() < 1e-3), "{} m with an unreadable copy: {:?}", fp, v);
        }
        fs::remove_dir_all(&dir).ok();
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("marsrover_ctx_{}_{}", std::process::id(), name));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(dir.join("ctx")).unwrap();
        fs::create_dir_all(dir.join("_work")).unwrap();
        dir
    }

    /// Whether nobody holds the lock (any more). A program that another thread of the test run starts at that very
    /// moment holds a copy of the lock's file until it has begun to run, a few hundred microseconds on a quiet machine
    /// and more on a busy one: so the lock gets some seconds to become free.
    fn lock_is_free(path: &Path) -> bool {
        (0..100).any(|k| {
            if k > 0 {
                std::thread::sleep(Duration::from_millis(50));
            }
            TileLock::try_acquire(path).unwrap().is_some()
        })
    }

    /// A gradient "tile" of w x h pixels written as a TIFF into the work directory.
    fn gradient_tiff(data_dir: &Path, name: &str, w: usize, h: usize) -> PathBuf {
        let px: Vec<u8> = (0..w * h).map(|i| (40 + (i % w) * 150 / w + (i / w) * 60 / h) as u8).collect();
        let tif = data_dir.join("_work").join(format!("{}.tif", name));
        fs::write(&tif, crate::tiff::tests::make_tiff(w, h, 8, 1, &px)).unwrap();
        tif
    }

    /// A zip like the ones the Murray Lab serves, holding a gradient mosaic of w x h pixels.
    fn tile_zip(data_dir: &Path, name: &str, w: usize, h: usize) -> PathBuf {
        let tif = gradient_tiff(data_dir, name, w, h);
        let zip_path = data_dir.join(format!("served_{}.zip", name));
        let mut z = zip::ZipWriter::new(fs::File::create(&zip_path).unwrap());
        z.start_file(format!("MurrayLab_GlobalCTXMosaic_V01_{}_Mosaic.tif", name), zip::write::SimpleFileOptions::default()).unwrap();
        z.write_all(&fs::read(&tif).unwrap()).unwrap();
        z.finish().unwrap();
        fs::remove_file(&tif).unwrap();
        zip_path
    }

    #[test]
    fn a_tile_lock_is_held_by_its_owner_and_by_a_child_that_outlives_it() {
        let dir = scratch("lock");
        let path = dir.join("_work").join("E008_N16.lock");
        let first = TileLock::acquire(&path, &|| Ok(())).unwrap();
        assert!(TileLock::try_acquire(&path).unwrap().is_none());
        // a wait that is given up
        let e = TileLock::acquire(&path, &|| Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"))).err().unwrap();
        assert_eq!(e.kind(), io::ErrorKind::Interrupted);
        // a child that inherited the lock (a curl left behind by a program that was killed) keeps it when its owner is gone
        let mut child = Command::new("sleep").arg("1").stdin(first.share().unwrap()).spawn().unwrap();
        drop(first);
        assert!(TileLock::try_acquire(&path).unwrap().is_none(), "the child still holds the lock");
        let waited = std::sync::atomic::AtomicU32::new(0);
        let started = Instant::now();
        let second = TileLock::acquire(&path, &|| {
            waited.fetch_add(1, Ordering::Relaxed);
            Ok(())
        })
        .unwrap();
        child.wait().unwrap();
        assert!(started.elapsed() >= Duration::from_millis(800), "{:?}", started.elapsed());
        assert!(waited.load(Ordering::Relaxed) >= 1);
        drop(second);
        // the file stays (deleting it would let two programs hold "the" lock), and the lock is free again
        assert!(path.exists());
        assert!(lock_is_free(&path));
        // what a program that died left behind, however old, is simply taken
        fs::OpenOptions::new().write(true).open(&path).unwrap().set_modified(std::time::SystemTime::now() - Duration::from_secs(3600)).unwrap();
        let t0 = Instant::now();
        let taken = TileLock::acquire(&path, &|| panic!("waited for a lock nobody holds")).unwrap();
        assert!(t0.elapsed() < Duration::from_secs(2));
        drop(taken);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_tile_lock_never_has_two_owners() {
        let dir = scratch("owners");
        let path = dir.join("_work").join("E008_N16.lock");
        let inside = std::sync::atomic::AtomicU32::new(0);
        let worst = std::sync::atomic::AtomicU32::new(0);
        std::thread::scope(|s| {
            for _ in 0..8 {
                s.spawn(|| {
                    for _ in 0..25 {
                        let lock = loop {
                            if let Some(l) = TileLock::try_acquire(&path).unwrap() {
                                break l;
                            }
                            std::thread::sleep(Duration::from_micros(300));
                        };
                        let n = inside.fetch_add(1, Ordering::SeqCst) + 1;
                        worst.fetch_max(n, Ordering::SeqCst);
                        std::thread::sleep(Duration::from_micros(500));
                        inside.fetch_sub(1, Ordering::SeqCst);
                        drop(lock);
                    }
                });
            }
        });
        assert_eq!(worst.load(Ordering::SeqCst), 1);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_damaged_zip_is_told_apart_from_a_missing_one() {
        let dir = scratch("zip");
        let tif = dir.join("out.tif");
        let prog = Progress::new();
        let make = |name: &str, member: &str| -> PathBuf {
            let p = dir.join(name);
            let mut z = zip::ZipWriter::new(fs::File::create(&p).unwrap());
            z.start_file(member, zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored)).unwrap();
            z.write_all(&[0x5a; 5000]).unwrap();
            z.finish().unwrap();
            p
        };
        let good = make("good.zip", "x_Mosaic.tif");
        extract_mosaic(&good, &tif, &prog).unwrap();
        assert_eq!(fs::metadata(&tif).unwrap().len(), 5000);
        // a flipped bit in the data: same size, wrong checksum
        let mut bytes = fs::read(&good).unwrap();
        let at = bytes.windows(4).position(|w| w == [0x5a; 4]).unwrap() + 100;
        bytes[at] ^= 0x01;
        let bad = dir.join("bad.zip");
        fs::write(&bad, &bytes).unwrap();
        let e = extract_mosaic(&bad, &tif, &prog).unwrap_err();
        assert!(is_damaged(&e), "{}", e);
        // not a zip at all, and a zip without the mosaic
        fs::write(dir.join("junk.zip"), b"junk").unwrap();
        assert!(is_damaged(&extract_mosaic(&dir.join("junk.zip"), &tif, &prog).unwrap_err()));
        let other = make("other.zip", "readme.txt");
        assert!(is_damaged(&extract_mosaic(&other, &tif, &prog).unwrap_err()));
        // a zip that is not there is another matter: there is nothing to throw away
        let e = extract_mosaic(&dir.join("nothing.zip"), &tif, &prog).unwrap_err();
        assert!(!is_damaged(&e) && e.kind() == io::ErrorKind::NotFound, "{}", e);
        // trouble with the disk or the network share while reading does not condemn a good zip
        for kind in [io::ErrorKind::InvalidData, io::ErrorKind::UnexpectedEof] {
            assert!(is_damaged(&zip_read_error(io::Error::new(kind, "x"))), "{:?}", kind);
        }
        for kind in [io::ErrorKind::TimedOut, io::ErrorKind::Interrupted, io::ErrorKind::PermissionDenied, io::ErrorKind::Other, io::ErrorKind::BrokenPipe] {
            assert!(!is_damaged(&zip_read_error(io::Error::new(kind, "x"))), "{:?}", kind);
        }
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_failed_conversion_leaves_no_encoders_and_no_scratch_files() {
        if !jxl::tools_available() {
            eprintln!("skipped: cjxl/djxl missing");
            return;
        }
        let dir = scratch("failed");
        let tif = gradient_tiff(&dir, "E008_N16", 2300, 2100);
        let part = dir.join("ctx").join("E008_N16.partial");
        // cjxl refuses a negative distance
        let p = ConvertParams { distance: -1.0, effort: 3, procs: 3, lock: None };
        let r = convert_tiff(&tif, &part, &dir.join("_work"), &p, &Progress::new());
        assert!(r.is_err());
        let left = |d: &Path| fs::read_dir(d).map(|rd| rd.map(|e| e.unwrap().file_name().to_string_lossy().to_string()).collect::<Vec<_>>()).unwrap_or_default();
        let scratch_files: Vec<_> = left(&dir.join("_work")).into_iter().filter(|n| n.ends_with(".pgm")).collect();
        assert!(scratch_files.is_empty(), "{:?}", scratch_files);
        let half_written: Vec<_> = left(&part).into_iter().filter(|n| n.starts_with("tmp_")).collect();
        assert!(half_written.is_empty(), "{:?}", half_written);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_new_tile_is_noticed_and_a_broken_chunk_is_not_retried_at_once() {
        if !jxl::tools_available() {
            eprintln!("skipped: cjxl/djxl missing");
            return;
        }
        let dir = scratch("arrival");
        let store = CtxStore::new(&dir);
        let t = TileId { lon0: 8, lat0: 16 };
        let mut sm = store.sampler();
        assert!(sm.sample(10.0, 18.0, 1.0).is_none(), "no tile yet");
        // the tile arrives the way a finished import puts it there
        let tif = gradient_tiff(&dir, "E008_N16", 1800, 1600);
        let part = dir.join("ctx").join("E008_N16.partial");
        convert_tiff(&tif, &part, &dir.join("_work"), &ConvertParams::default(), &Progress::new()).unwrap();
        fs::rename(&part, store.tile_dir(t)).unwrap();
        store.forget(t);
        assert!(sm.sample(10.0, 18.0, 1.0).is_some(), "a sampler that found the tile missing looks again when the store has gained one");
        // a chunk that cannot be decoded is left alone for a while, even if the file is repaired meanwhile
        let chunk = store.tile_dir(t).join("c_0_0.jxl");
        let good = fs::read(&chunk).unwrap();
        fs::write(&chunk, b"damaged").unwrap();
        store.forget(t);
        assert!(store.load(t, 0, 0).is_none());
        fs::write(&chunk, &good).unwrap();
        assert!(store.load(t, 0, 0).is_none(), "a failure is remembered for a while");
        store.forget(t);
        assert!(store.load(t, 0, 0).is_some());
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn the_overview_is_scaled_by_the_real_size_of_the_tile() {
        // four overview pixels for a tile 61 pixels wide: the last one covers only 13 of them
        let ov = Chunk { w: 4, h: 1, data: vec![10, 20, 30, 40] };
        let tile = Some(TileMeta { w: 61, h: 16, m4: false, m4_at: None });
        // tile pixel 40 is the centre of overview pixel 2 (pixels 32..48)
        let v = overview_value(&ov, 40.0 / 61.0, 0.5, tile).unwrap();
        assert!((v - 30.0).abs() < 1e-3, "{}", v);
        let v = overview_value(&ov, 56.0 / 61.0, 0.5, tile).unwrap();
        assert!((v - 40.0).abs() < 1e-3, "{}", v);
        // without the size the overview itself is all there is to go by
        let v = overview_value(&ov, 0.5, 0.5, None).unwrap();
        assert!((v - 25.0).abs() < 1e-3, "{}", v);
    }

    /// Serves `body` at `http://127.0.0.1:<port>/tile.zip` (HEAD, GET and open-ended Range requests) until `stop` is set;
    /// the counter tells how many GET requests came in.
    fn serve(body: Arc<Vec<u8>>, stop: Arc<AtomicBool>) -> (String, Arc<AtomicU64>) {
        use std::io::BufRead;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let gets = Arc::new(AtomicU64::new(0));
        let counter = gets.clone();
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                let Ok((mut s, _)) = listener.accept() else {
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                };
                s.set_nonblocking(false).unwrap();
                let mut r = io::BufReader::new(s.try_clone().unwrap());
                let (mut head, mut line) = (String::new(), String::new());
                while r.read_line(&mut line).unwrap_or(0) > 0 && line != "\r\n" {
                    head.push_str(&line.to_ascii_lowercase());
                    line.clear();
                }
                if head.starts_with("get") {
                    counter.fetch_add(1, Ordering::Relaxed);
                }
                let n = body.len();
                let from = head.split("range: bytes=").nth(1).and_then(|v| v.split('-').next()).and_then(|v| v.trim().parse::<usize>().ok());
                let (status, extra, from, send) = match from {
                    _ if head.starts_with("head") => ("200 OK", String::new(), 0, false),
                    Some(f) if f >= n => ("416 Range Not Satisfiable", format!("Content-Range: bytes */{}\r\n", n), n, false),
                    Some(f) => ("206 Partial Content", format!("Content-Range: bytes {}-{}/{}\r\n", f, n - 1, n), f, true),
                    None => ("200 OK", String::new(), 0, true),
                };
                let len = if head.starts_with("head") { n } else { n - from };
                let _ = write!(s, "HTTP/1.1 {}\r\n{}Content-Length: {}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n", status, extra, len);
                if send {
                    let _ = s.write_all(&body[from..]);
                }
            }
        });
        (format!("http://127.0.0.1:{}/tile.zip", port), gets)
    }

    #[test]
    fn an_interrupted_download_resumes_and_a_finished_one_is_kept() {
        if Command::new("curl").arg("--version").output().is_err() {
            eprintln!("skipped: curl missing");
            return;
        }
        let dir = scratch("download");
        let body: Arc<Vec<u8>> = Arc::new((0..3_000_000u32).map(|i| (i.wrapping_mul(2_654_435_761) >> 24) as u8).collect());
        let stop = Arc::new(AtomicBool::new(false));
        let (url, gets) = serve(body.clone(), stop.clone());
        let dest = dir.join("_work").join("tile.zip");
        let part = dest.with_extension("zip.part");
        let lock = TileLock::acquire(&dir.join("_work").join("E008_N16.lock"), &|| Ok(())).unwrap();
        let t0 = Instant::now();
        // an earlier transfer that was interrupted got the first megabyte (just now: whoever wrote it is gone, the lock is ours)
        fs::write(&part, &body[..1_000_000]).unwrap();
        let prog = Progress::new();
        download(&url, &dest, &prog, &lock).unwrap();
        assert!(*body == fs::read(&dest).unwrap(), "resumed transfer differs");
        assert!(!part.exists());
        assert_eq!(prog.done.load(Ordering::Relaxed), body.len() as u64);
        // everything was there when the last program closed, only the rename was missing: nothing left to send is no failure
        fs::rename(&dest, &part).unwrap();
        download(&url, &dest, &Progress::new(), &lock).unwrap();
        assert!(*body == fs::read(&dest).unwrap());
        // a finished download is not fetched again
        let before = gets.load(Ordering::Relaxed);
        download(&url, &dest, &Progress::new(), &lock).unwrap();
        assert_eq!(gets.load(Ordering::Relaxed), before);
        // nobody waits for a recently written part file any more: the lock tells whether somebody is writing it
        assert!(t0.elapsed() < Duration::from_secs(7), "{:?}", t0.elapsed());
        stop.store(true, Ordering::Relaxed);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_finished_archive_resumes_conversion_without_a_connection() {
        if !jxl::tools_available() {
            eprintln!("skipped: cjxl/djxl missing");
            return;
        }
        let dir = scratch("archive_resume");
        let store = Arc::new(CtxStore::new(&dir));
        store.set_offline(true);
        let t = TileId { lon0: 8, lat0: 16 };
        let zip = dir.join("_work/MurrayLab_GlobalCTXMosaic_V01_E008_N16.zip");
        let part = zip.with_extension("zip.part");
        fs::rename(tile_zip(&dir, "E008_N16", 320, 256), &part).unwrap();
        assert!(store.fetch_tile_from(t, "", &Progress::new()).is_err());
        assert!(part.is_file() && !store.is_ready(t));
        fs::rename(tile_zip(&dir, "E012_N16", 320, 256), &zip).unwrap();
        assert!(store.fetch_tile_from(t, "", &Progress::new()).is_err());
        assert!(zip.is_file() && !store.is_ready(t));
        fs::rename(&part, &zip).unwrap();
        let p = store.ensure(t);
        wait_until("local conversion", 60, || p.is_finished());
        assert_eq!(p.stage(), Stage::Done);
        assert!(store.is_ready(t) && store.has_quarter(t) && !zip.exists());
        assert_eq!(verify_tile(&store.tile_dir(t), 1).unwrap(), (320, 256));
        fs::write(store.tile_dir(t).join("c_0_0.jxl"), b"broken").unwrap();
        fs::rename(tile_zip(&dir, "E008_N16", 320, 256), &zip).unwrap();
        assert!(store.verify_or_repair(t, "", 1).unwrap());
        assert!(!zip.exists());
        assert_eq!(verify_tile(&store.tile_dir(t), 1).unwrap(), (320, 256));
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_tile_is_downloaded_converted_and_cleaned_up() {
        if !jxl::tools_available() || Command::new("curl").arg("--version").output().is_err() {
            eprintln!("skipped: cjxl/djxl or curl missing");
            return;
        }
        let dir = scratch("fetch");
        let zip_path = tile_zip(&dir, "E008_N16", 1800, 1600);
        let stop = Arc::new(AtomicBool::new(false));
        let (url, gets) = serve(Arc::new(fs::read(&zip_path).unwrap()), stop.clone());
        let store = CtxStore::new(&dir);
        // (MARS_OFFLINE may be set in the environment of whoever runs the tests)
        store.set_offline(false);
        let t = TileId { lon0: 8, lat0: 16 };
        fs::write(dir.join("_work/MurrayLab_GlobalCTXMosaic_V01_E008_N16.zip"), b"broken local archive").unwrap();
        let (before, prog) = (store.epoch(), Progress::new());
        store.fetch_tile_from(t, &url, &prog).unwrap();
        assert!(store.is_ready(t) && prog.stage() == Stage::Done);
        assert!(store.epoch() > before);
        assert!(store.sample(10.0, 18.0, 1.0).is_some_and(|v| v > 40.0));
        // nothing but the finished tile is left: no zip, TIFF or partial directory (the lock file stays, it is never deleted)
        let work = |d: &Path| -> Vec<String> { fs::read_dir(d.join("_work")).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().to_string()).filter(|n| !n.ends_with(".lock")).collect() };
        assert!(work(&dir).is_empty(), "{:?}", work(&dir));
        let root: Vec<_> = fs::read_dir(dir.join("ctx")).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().to_string()).collect();
        assert_eq!(root, vec!["E008_N16".to_string()]);
        // asking again does not fetch anything
        let gets_now = gets.load(Ordering::Relaxed);
        store.fetch_tile_from(t, &url, &Progress::new()).unwrap();
        assert_eq!(gets.load(Ordering::Relaxed), gets_now);
        // a damaged download is removed so that the next try downloads it anew
        fs::remove_dir_all(store.tile_dir(t)).unwrap();
        let mut bad = fs::read(&zip_path).unwrap();
        let mid = bad.len() / 2;
        bad[mid] ^= 0xff;
        stop.store(true, Ordering::Relaxed);
        let stop2 = Arc::new(AtomicBool::new(false));
        let (url2, _) = serve(Arc::new(bad), stop2.clone());
        let e = store.fetch_tile_from(t, &url2, &Progress::new()).unwrap_err();
        assert!(is_damaged(&e), "{}", e);
        assert!(!store.is_ready(t));
        assert!(work(&dir).is_empty(), "a damaged zip or a TIFF was left: {:?}", work(&dir));
        stop2.store(true, Ordering::Relaxed);
        fs::remove_dir_all(&dir).ok();
    }

    /// A server that promises a huge file and hands out a few kilobytes at a time until `stop` is set.
    fn serve_slowly(stop: Arc<AtomicBool>) -> String {
        use std::io::BufRead;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                let Ok((mut s, _)) = listener.accept() else {
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                };
                let stop = stop.clone();
                std::thread::spawn(move || {
                    s.set_nonblocking(false).unwrap();
                    let mut r = io::BufReader::new(s.try_clone().unwrap());
                    let (mut head, mut line) = (String::new(), String::new());
                    while r.read_line(&mut line).unwrap_or(0) > 0 && line != "\r\n" {
                        head.push_str(&line.to_ascii_lowercase());
                        line.clear();
                    }
                    let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Length: 900000000\r\nConnection: close\r\n\r\n");
                    while !head.starts_with("head") && !stop.load(Ordering::Relaxed) {
                        if s.write_all(&[7u8; 4096]).is_err() {
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(10));
                    }
                });
            }
        });
        format!("http://127.0.0.1:{}/tile.zip", port)
    }

    #[test]
    fn closing_the_store_stops_a_download_and_frees_the_tile() {
        if !jxl::tools_available() || Command::new("curl").arg("--version").output().is_err() {
            eprintln!("skipped: cjxl/djxl or curl missing");
            return;
        }
        let dir = scratch("closing");
        let stop = Arc::new(AtomicBool::new(false));
        let url = serve_slowly(stop.clone());
        let store = Arc::new(CtxStore::new(&dir));
        store.set_offline(false);
        let t = TileId { lon0: 8, lat0: 16 };
        let prog = store.ensure_from(t, &url);
        let t0 = Instant::now();
        while prog.done.load(Ordering::Relaxed) == 0 && !prog.ended.load(Ordering::Relaxed) && t0.elapsed() < Duration::from_secs(90) {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(prog.done.load(Ordering::Relaxed) > 0, "the download did not start: {} {}", prog.label(), prog.message());
        let closing = Instant::now();
        store.shutdown(Duration::from_secs(10));
        assert!(closing.elapsed() < Duration::from_secs(6), "{:?}", closing.elapsed());
        assert!(prog.ended.load(Ordering::Relaxed));
        assert_eq!(prog.stage(), Stage::Failed);
        assert!(prog.message().contains("cancelled"), "{}", prog.message());
        // curl is gone, so the tile is not locked any more, and what it had fetched stays for the next time
        assert!(lock_is_free(&dir.join("_work").join("E008_N16.lock")));
        assert!(dir.join("_work").join("MurrayLab_GlobalCTXMosaic_V01_E008_N16.zip.part").exists());
        // nothing is started once the program is closing
        let other = store.ensure_from(TileId { lon0: 12, lat0: 16 }, &url);
        let t0 = Instant::now();
        while !other.ended.load(Ordering::Relaxed) && t0.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(other.ended.load(Ordering::Relaxed) && other.stage() == Stage::Failed);
        assert!(!dir.join("_work").join("MurrayLab_GlobalCTXMosaic_V01_E012_N16.zip.part").exists());
        stop.store(true, Ordering::Relaxed);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_tool_that_fails_stops_its_downloads_on_the_way_out() {
        if !jxl::tools_available() || Command::new("curl").arg("--version").output().is_err() {
            eprintln!("skipped: cjxl/djxl or curl missing");
            return;
        }
        let dir = scratch("tool_fails");
        let stop = Arc::new(AtomicBool::new(false));
        let url = serve_slowly(stop.clone());
        let store = Arc::new(CtxStore::new(&dir));
        store.set_offline(false);
        let prog = store.ensure_from(TileId { lon0: 8, lat0: 16 }, &url);
        let t0 = Instant::now();
        while prog.done.load(Ordering::Relaxed) == 0 && !prog.ended.load(Ordering::Relaxed) && t0.elapsed() < Duration::from_secs(90) {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(prog.done.load(Ordering::Relaxed) > 0, "the download did not start: {} {}", prog.label(), prog.message());
        // a tool that gives up half way through, as one does on `?`
        let tool = |store: &Arc<CtxStore>| -> Result<(), String> {
            let _stop = ShutdownOnDrop(store.clone());
            Err("the picture cannot be written".to_string())
        };
        assert!(tool(&store).is_err());
        assert!(prog.ended.load(Ordering::Relaxed), "the download is still running");
        assert_eq!(prog.stage(), Stage::Failed);
        assert!(prog.message().contains("cancelled"), "{}", prog.message());
        assert!(lock_is_free(&dir.join("_work").join("E008_N16.lock")), "curl still holds the tile");
        stop.store(true, Ordering::Relaxed);
        fs::remove_dir_all(&dir).ok();
    }

    /// A server that accepts connections and never answers.
    fn serve_silently(stop: Arc<AtomicBool>) -> String {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            let mut held = Vec::new();
            while !stop.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((s, _)) => held.push(s),
                    Err(_) => std::thread::sleep(Duration::from_millis(5)),
                }
            }
        });
        format!("http://127.0.0.1:{}/tile.zip", port)
    }

    fn wait_until(what: &str, secs: u64, mut ready: impl FnMut() -> bool) {
        let t0 = Instant::now();
        while !ready() {
            assert!(t0.elapsed() < Duration::from_secs(secs), "gave up waiting for {}", what);
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn can_download() -> bool {
        jxl::tools_available() && Command::new("curl").arg("--version").output().is_ok()
    }

    #[test]
    fn a_loading_that_is_given_up_stops_its_download_and_does_not_hold_up_the_next_one() {
        if !can_download() {
            eprintln!("skipped: cjxl/djxl or curl missing");
            return;
        }
        let dir = scratch("claim_given_up");
        let stop = Arc::new(AtomicBool::new(false));
        let url = serve_slowly(stop.clone());
        let store = Arc::new(CtxStore::new(&dir));
        store.set_offline(false);
        let (first, second) = (TileId { lon0: 8, lat0: 16 }, TileId { lon0: 12, lat0: 16 });
        let claim = store.claim_from(first, &url);
        let prog = claim.progress().clone();
        wait_until("the first download to start", 90, || prog.done.load(Ordering::Relaxed) > 0);
        // Escape on the loading screen
        let given_up = Instant::now();
        drop(claim);
        wait_until("the abandoned download to stop", 6, || prog.ended.load(Ordering::Relaxed));
        assert_eq!(prog.stage(), Stage::Failed);
        assert!(prog.message().contains("cancelled"), "{}", prog.message());
        // curl is gone, so the tile is not locked any more, and what it had fetched stays to be resumed
        assert!(lock_is_free(&dir.join("_work").join("E008_N16.lock")), "curl still holds the tile");
        assert!(dir.join("_work").join("MurrayLab_GlobalCTXMosaic_V01_E008_N16.zip.part").exists());
        // another place goes on at once instead of waiting for the end of 900 MB nobody wants
        let next = store.claim_from(second, &url);
        let next_prog = next.progress().clone();
        wait_until("the next place to download", 20, || next_prog.done.load(Ordering::Relaxed) > 0);
        assert!(given_up.elapsed() < Duration::from_secs(20), "{:?}", given_up.elapsed());
        drop(next);
        wait_until("the second download to stop", 6, || next_prog.ended.load(Ordering::Relaxed));
        store.shutdown(Duration::from_secs(10));
        stop.store(true, Ordering::Relaxed);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_download_that_is_needed_elsewhere_goes_on_when_a_loading_gives_up() {
        if !can_download() {
            eprintln!("skipped: cjxl/djxl or curl missing");
            return;
        }
        let dir = scratch("claim_shared");
        let stop = Arc::new(AtomicBool::new(false));
        let url = serve_slowly(stop.clone());
        let store = Arc::new(CtxStore::new(&dir));
        store.set_offline(false);
        let t = TileId { lon0: 8, lat0: 16 };
        // two loadings share one job; the running game asked for the tile too
        let (one, two) = (store.claim_from(t, &url), store.claim_from(t, &url));
        assert!(Arc::ptr_eq(one.progress(), two.progress()));
        let background = store.ensure_from(t, &url);
        assert!(Arc::ptr_eq(&background, one.progress()));
        wait_until("the download to start", 90, || background.done.load(Ordering::Relaxed) > 0);
        drop(one);
        drop(two);
        let seen = background.done.load(Ordering::Relaxed);
        wait_until("the download to go on", 10, || background.done.load(Ordering::Relaxed) > seen);
        assert!(!background.ended.load(Ordering::Relaxed) && !background.cancel.load(Ordering::Relaxed));
        store.shutdown(Duration::from_secs(10));
        assert!(background.ended.load(Ordering::Relaxed));
        stop.store(true, Ordering::Relaxed);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn the_last_of_several_loadings_that_give_up_stops_the_download() {
        if !can_download() {
            eprintln!("skipped: cjxl/djxl or curl missing");
            return;
        }
        let dir = scratch("claim_last");
        let stop = Arc::new(AtomicBool::new(false));
        let url = serve_slowly(stop.clone());
        let store = Arc::new(CtxStore::new(&dir));
        store.set_offline(false);
        let t = TileId { lon0: 8, lat0: 16 };
        let (one, two) = (store.claim_from(t, &url), store.claim_from(t, &url));
        let prog = one.progress().clone();
        wait_until("the download to start", 90, || prog.done.load(Ordering::Relaxed) > 0);
        drop(one);
        std::thread::sleep(Duration::from_millis(600));
        assert!(!prog.cancel.load(Ordering::Relaxed) && !prog.ended.load(Ordering::Relaxed), "the other loading still needs it");
        drop(two);
        wait_until("the download to stop", 6, || prog.ended.load(Ordering::Relaxed));
        assert!(prog.message().contains("cancelled"), "{}", prog.message());
        // a new request does not join a job that is stopping: it starts its own (waiting for the locks of the old one)
        let again = store.claim_from(t, &url);
        assert!(!Arc::ptr_eq(&prog, again.progress()));
        assert!(!again.progress().cancel.load(Ordering::Relaxed));
        let fresh = again.progress().clone();
        wait_until("the new download to start", 20, || fresh.done.load(Ordering::Relaxed) > 0);
        drop(again);
        wait_until("the new download to stop", 6, || fresh.ended.load(Ordering::Relaxed));
        store.shutdown(Duration::from_secs(10));
        stop.store(true, Ordering::Relaxed);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_loading_that_is_given_up_does_not_wait_for_a_silent_server() {
        if !can_download() {
            eprintln!("skipped: cjxl/djxl or curl missing");
            return;
        }
        let dir = scratch("claim_silent");
        let stop = Arc::new(AtomicBool::new(false));
        let url = serve_silently(stop.clone());
        let store = Arc::new(CtxStore::new(&dir));
        store.set_offline(false);
        let claim = store.claim_from(TileId { lon0: 8, lat0: 16 }, &url);
        let prog = claim.progress().clone();
        // the size request (60 s at most) is under way once the job says it contacts the server
        wait_until("the size request", 90, || prog.message().contains("contacting"));
        std::thread::sleep(Duration::from_millis(300));
        let given_up = Instant::now();
        drop(claim);
        wait_until("the size request to stop", 8, || prog.ended.load(Ordering::Relaxed));
        assert!(given_up.elapsed() < Duration::from_secs(8), "{:?}", given_up.elapsed());
        assert_eq!(prog.stage(), Stage::Failed);
        assert!(prog.message().contains("cancelled"), "{}", prog.message());
        assert!(lock_is_free(&dir.join("_work").join("E008_N16.lock")));
        store.shutdown(Duration::from_secs(10));
        stop.store(true, Ordering::Relaxed);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_cancelled_conversion_stops_its_encoders_and_removes_its_scratch_files() {
        if !jxl::tools_available() {
            eprintln!("skipped: cjxl/djxl missing");
            return;
        }
        let dir = scratch("cancelled");
        let tif = gradient_tiff(&dir, "E008_N16", 6200, 4200);
        let part = dir.join("ctx").join("E008_N16.partial");
        let (work, prog) = (dir.join("_work"), Arc::new(Progress::new()));
        let p = ConvertParams { distance: 1.5, effort: 3, procs: 1, lock: None };
        let (tif2, part2, prog2) = (tif.clone(), part.clone(), prog.clone());
        let job = std::thread::spawn(move || convert_tiff(&tif2, &part2, &work, &p, &prog2));
        let t0 = Instant::now();
        while prog.done.load(Ordering::Relaxed) == 0 && t0.elapsed() < Duration::from_secs(120) {
            std::thread::sleep(Duration::from_millis(20));
        }
        prog.cancel.store(true, Ordering::Relaxed);
        let e = job.join().unwrap().unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::Interrupted, "{}", e);
        let left = |d: &Path| fs::read_dir(d).map(|rd| rd.map(|e| e.unwrap().file_name().to_string_lossy().to_string()).collect::<Vec<_>>()).unwrap_or_default();
        let scratch_files: Vec<_> = left(&dir.join("_work")).into_iter().filter(|n| n.ends_with(".pgm")).collect();
        assert!(scratch_files.is_empty(), "{:?}", scratch_files);
        let half_written: Vec<_> = left(&part).into_iter().filter(|n| n.starts_with("tmp_")).collect();
        assert!(half_written.is_empty(), "{:?}", half_written);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn waiting_for_an_encoder_ends_at_once_when_the_job_is_cancelled_and_the_encoder_with_it() {
        let alive = |pid: u32| Command::new("kill").arg("-0").arg(pid.to_string()).stderr(Stdio::null()).status().is_ok_and(|s| s.success());
        // an encoder that is left alone ends the wait with what it says
        let prog = Progress::new();
        assert!(wait_unless_cancelled(Command::new("true").spawn().unwrap(), &prog).unwrap().success());
        assert!(!wait_unless_cancelled(Command::new("false").spawn().unwrap(), &prog).unwrap().success());
        // one that would run for a minute is killed, and reaped (no process is left), when the job is cancelled
        let prog = Arc::new(Progress::new());
        let child = Command::new("sleep").arg("60").stdin(Stdio::null()).spawn().unwrap();
        let pid = child.id();
        assert!(alive(pid));
        let p2 = prog.clone();
        let canceller = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(100));
            p2.cancel.store(true, Ordering::Relaxed);
        });
        let t0 = Instant::now();
        let e = wait_unless_cancelled(child, &prog).unwrap_err();
        canceller.join().unwrap();
        assert_eq!(e.kind(), io::ErrorKind::Interrupted, "{}", e);
        assert!(t0.elapsed() < Duration::from_secs(5), "{:?}", t0.elapsed());
        assert!(!alive(pid), "the encoder was left running");
    }

    /// A zip that cancels the job once the reader is `after` bytes into the member that is being extracted.
    struct Trip {
        inner: io::Cursor<Vec<u8>>,
        prog: Arc<Progress>,
        after: u64,
    }

    impl Read for Trip {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = self.inner.read(buf)?;
            // (the directory of the archive is at its end: only the member's data counts)
            if self.inner.position() > self.after && self.inner.position() + 4096 < self.inner.get_ref().len() as u64 {
                self.prog.cancel.store(true, Ordering::Relaxed);
            }
            Ok(n)
        }
    }

    impl io::Seek for Trip {
        fn seek(&mut self, pos: io::SeekFrom) -> io::Result<u64> {
            self.inner.seek(pos)
        }
    }

    #[test]
    fn a_cancelled_extraction_stops_within_a_few_megabytes_and_leaves_nothing_behind() {
        let dir = scratch("cancel_extract");
        let mut z = zip::ZipWriter::new(io::Cursor::new(Vec::new()));
        z.start_file("x_Mosaic.tif", zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored)).unwrap();
        z.write_all(&vec![0x5a; 8 << 20]).unwrap();
        let bytes = z.finish().unwrap().into_inner();
        let prog = Arc::new(Progress::new());
        let e = extract_from(Trip { inner: io::Cursor::new(bytes), prog: prog.clone(), after: 2 << 20 }, &dir.join("_work").join("out.tif"), &prog).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::Interrupted, "{}", e);
        let done = prog.done.load(Ordering::Relaxed);
        assert!((2 << 20..=4 << 20).contains(&done), "it stopped after {} of {} bytes", done, 8 << 20);
        // the whole import, cancelled in its extraction: neither the mosaic nor a half-made tile stays, and the tile is free
        let store = CtxStore::new(&dir);
        let t = TileId { lon0: 8, lat0: 16 };
        let zip = tile_zip(&dir, "E008_N16", 300, 200);
        let prog = Progress::new();
        prog.cancel.store(true, Ordering::Relaxed);
        let e = store.import_zip(t, &zip, &prog).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::Interrupted, "{}", e);
        assert!(!dir.join("_work").join("E008_N16.tif").exists() && !dir.join("ctx").join("E008_N16.partial").exists() && !store.is_ready(t));
        assert!(lock_is_free(&dir.join("_work").join("E008_N16.lock")), "the tile is free again");
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn chunks_of_an_earlier_attempt_are_not_mixed_into_a_new_import() {
        if !jxl::tools_available() {
            eprintln!("skipped: cjxl/djxl missing");
            return;
        }
        let dir = scratch("stale_partial");
        let zip_path = tile_zip(&dir, "E008_N16", 1800, 1600);
        let store = CtxStore::new(&dir);
        let t = TileId { lon0: 8, lat0: 16 };
        // what an interrupted import of another download left behind
        let part = dir.join("ctx").join("E008_N16.partial");
        fs::create_dir_all(&part).unwrap();
        fs::write(part.join("c_0_0.jxl"), b"not a chunk of this tile").unwrap();
        fs::write(part.join("tmp_c_0_0.jxl"), b"half written").unwrap();
        store.import_zip(t, &zip_path, &Progress::new()).unwrap();
        let ch = store.load(t, 0, 0).expect("the chunk of the new import");
        assert_eq!((ch.w, ch.h), (1800, 1600));
        assert!(!part.exists());
        let names: Vec<_> = fs::read_dir(store.tile_dir(t)).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().to_string()).collect();
        assert!(!names.iter().any(|n| n.starts_with("tmp_")), "{:?}", names);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn scratch_files_of_a_stopped_run_are_cleaned_up_unless_somebody_is_working() {
        let dir = scratch("clean");
        let store = CtxStore::new(&dir);
        let (work, root) = (dir.join("_work"), dir.join("ctx"));
        for name in ["E008_N16", "E012_N16"] {
            fs::write(work.join(format!("{}.lock", name)), b"").unwrap();
            fs::write(work.join(format!("{}.tif", name)), b"2 GB").unwrap();
            fs::write(work.join(format!("{}_0_1.pgm", name)), b"crop").unwrap();
            fs::write(work.join(format!("{}_ov.pgm", name)), b"crop").unwrap();
            fs::write(work.join(format!("MurrayLab_GlobalCTXMosaic_V01_{}.zip", name)), b"zip").unwrap();
            fs::write(work.join(format!("MurrayLab_GlobalCTXMosaic_V01_{}.zip.part", name)), b"part").unwrap();
            fs::create_dir_all(root.join(format!("{}.partial", name))).unwrap();
            fs::write(root.join(format!("{}.partial", name)).join("c_0_0.jxl"), b"x").unwrap();
        }
        // a finished tile and an unrelated file are none of its business
        fs::create_dir_all(root.join("E016_N16")).unwrap();
        fs::write(work.join("E016_N16_0_0.pgm"), b"no lock file: not ours").unwrap();
        let busy = TileLock::acquire(&work.join("E012_N16.lock"), &|| Ok(())).unwrap();
        store.clean_work();
        let has = |p: PathBuf| p.exists();
        assert!(!has(work.join("E008_N16.tif")) && !has(work.join("E008_N16_0_1.pgm")) && !has(work.join("E008_N16_ov.pgm")));
        assert!(!has(root.join("E008_N16.partial")));
        // downloads are kept for the next run
        assert!(has(work.join("MurrayLab_GlobalCTXMosaic_V01_E008_N16.zip")) && has(work.join("MurrayLab_GlobalCTXMosaic_V01_E008_N16.zip.part")));
        // the tile that is being worked on is left alone
        assert!(has(work.join("E012_N16.tif")) && has(work.join("E012_N16_0_1.pgm")) && has(root.join("E012_N16.partial")));
        assert!(has(root.join("E016_N16")) && has(work.join("E016_N16_0_0.pgm")));
        drop(busy);
        store.clean_work();
        assert!(!has(work.join("E012_N16.tif")) && !has(root.join("E012_N16.partial")));
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_tile_that_another_program_imported_is_noticed() {
        if !jxl::tools_available() {
            eprintln!("skipped: cjxl/djxl missing");
            return;
        }
        let dir = scratch("external");
        let store = Arc::new(CtxStore::new(&dir));
        let t = TileId { lon0: 8, lat0: 16 };
        let mut sm = store.sampler_shared();
        assert!(sm.sample(10.0, 18.0, 1.0).is_none(), "no tile yet");
        let epoch = store.epoch();
        store.notice_arrivals();
        assert_eq!(store.epoch(), epoch, "nothing has arrived");
        // another program puts the tile there: this store's epoch does not change by itself
        let tif = gradient_tiff(&dir, "E008_N16", 1800, 1600);
        let part = dir.join("ctx").join("E008_N16.partial");
        convert_tiff(&tif, &part, &dir.join("_work"), &ConvertParams::default(), &Progress::new()).unwrap();
        fs::rename(&part, store.tile_dir(t)).unwrap();
        assert!(sm.sample(10.0, 18.0, 1.0).is_none(), "the sampler still goes by what it found");
        store.notice_arrivals();
        assert!(store.epoch() > epoch);
        assert!(sm.sample(10.0, 18.0, 1.0).is_some(), "the tile is used once the store has noticed it");
        // it is noticed once
        let epoch = store.epoch();
        store.notice_arrivals();
        assert_eq!(store.epoch(), epoch);
        fs::remove_dir_all(&dir).ok();
    }

    /// A tile of w x h pixels whose brightness depends on the pixel, not on the place in the tile.
    fn ramp_tiff(data_dir: &Path, name: &str, w: usize, h: usize) -> PathBuf {
        let px: Vec<u8> = (0..w * h).map(|i| (40 + ((i % w) / 4) % 100) as u8).collect();
        let tif = data_dir.join("_work").join(format!("{}.tif", name));
        fs::write(&tif, crate::tiff::tests::make_tiff(w, h, 8, 1, &px)).unwrap();
        tif
    }

    #[test]
    fn a_sampler_follows_a_tile_that_is_replaced_by_one_of_another_size() {
        if !jxl::tools_available() {
            eprintln!("skipped: cjxl/djxl missing");
            return;
        }
        let dir = scratch("replaced");
        let store = CtxStore::new(&dir);
        let t = TileId { lon0: 8, lat0: 16 };
        let import = |w: usize, h: usize| {
            let tif = ramp_tiff(&dir, "E008_N16", w, h);
            let part = dir.join("ctx").join("E008_N16.partial");
            convert_tiff(&tif, &part, &dir.join("_work"), &ConvertParams::default(), &Progress::new()).unwrap();
            let _ = fs::remove_dir_all(store.tile_dir(t));
            fs::rename(&part, store.tile_dir(t)).unwrap();
            store.forget(t);
        };
        import(1800, 1600);
        let mut sm = store.sampler();
        let first = sm.sample(10.0, 18.0, 1.0).unwrap();
        import(2400, 2100);
        let (kept, fresh) = (sm.sample(10.0, 18.0, 1.0).unwrap(), store.sampler().sample(10.0, 18.0, 1.0).unwrap());
        assert!((kept - fresh).abs() < 1e-3, "the sampler that knew the old tile gives {} where a new one gives {}", kept, fresh);
        assert!((first - fresh).abs() > 5.0, "the two tiles differ at that place ({} and {})", first, fresh);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn an_import_does_not_go_on_over_a_partial_directory_it_cannot_clear() {
        use std::os::unix::fs::PermissionsExt;
        if !jxl::tools_available() {
            eprintln!("skipped: cjxl/djxl missing");
            return;
        }
        let dir = scratch("stuck_partial");
        let zip_path = tile_zip(&dir, "E008_N16", 1800, 1600);
        let store = CtxStore::new(&dir);
        let t = TileId { lon0: 8, lat0: 16 };
        // chunks of an earlier attempt, one of them in a directory that nobody may change
        let part = dir.join("ctx").join("E008_N16.partial");
        let stuck = part.join("stuck");
        fs::create_dir_all(&stuck).unwrap();
        fs::write(part.join("c_0_0.jxl"), b"not a chunk of this tile").unwrap();
        fs::write(stuck.join("c_0_1.jxl"), b"x").unwrap();
        fs::set_permissions(&stuck, fs::Permissions::from_mode(0o500)).unwrap();
        let cleared = fs::remove_dir_all(&part).is_ok();
        let result = if cleared { None } else { Some(store.import_zip(t, &zip_path, &Progress::new())) };
        fs::set_permissions(&stuck, fs::Permissions::from_mode(0o700)).ok();
        if let Some(r) = result {
            assert!(r.is_err(), "stale chunks must not be built into a tile");
            assert!(!store.is_ready(t));
            // once it can be cleared the import works
            fs::remove_dir_all(&part).unwrap();
            store.import_zip(t, &zip_path, &Progress::new()).unwrap();
            assert!(store.is_ready(t));
        } else {
            eprintln!("skipped: the directory could be removed (running as root?)");
        }
        fs::remove_dir_all(&dir).ok();
    }

    /// A reader that fails like a bad disk at one chosen read (counting from 0) and counts the reads it is asked for.
    struct Failing {
        inner: io::Cursor<Vec<u8>>,
        fail_at: usize,
        reads: std::rc::Rc<std::cell::Cell<usize>>,
    }

    impl Read for Failing {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = self.reads.get();
            self.reads.set(n + 1);
            if n == self.fail_at {
                return Err(io::Error::other("input/output error"));
            }
            self.inner.read(buf)
        }
    }

    impl io::Seek for Failing {
        fn seek(&mut self, pos: io::SeekFrom) -> io::Result<u64> {
            self.inner.seek(pos)
        }
    }

    #[test]
    fn a_failing_disk_is_not_taken_for_a_damaged_zip() {
        let dir = scratch("zip_errors");
        let tif = vec![7u8; 5000];
        let mut z = zip::ZipWriter::new(io::Cursor::new(Vec::new()));
        z.start_file("MurrayLab_GlobalCTXMosaic_V01_E008_N16_Mosaic.tif", zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored)).unwrap();
        z.write_all(&tif).unwrap();
        let good = z.finish().unwrap().into_inner();
        let out = dir.join("out.tif");
        // the whole zip reads, and takes a few reads: of the end of the file, of the central directory, of the member
        let reads = std::rc::Rc::new(std::cell::Cell::new(0));
        let on_disk = |fail_at: usize| {
            reads.set(0);
            Failing { inner: io::Cursor::new(good.clone()), fail_at, reads: reads.clone() }
        };
        extract_from(on_disk(usize::MAX), &out, &Progress::new()).unwrap();
        assert_eq!(fs::read(&out).unwrap(), tif);
        let total = reads.get();
        assert!(total >= 5, "{} reads", total);
        // a disk that fails at any one of those reads is no reason to throw the download away, and the error says so
        for fail_at in 0..total {
            let e = extract_from(on_disk(fail_at), &out, &Progress::new()).unwrap_err();
            assert!(!is_damaged(&e) && e.to_string().contains("input/output error"), "a failing disk at read {} of {} must not condemn the download: {}", fail_at, total, e);
        }
        // what really is damaged
        for bad in [b"this is not a zip at all".to_vec(), good[..good.len() - 40].to_vec(), good[..good.len() / 2].to_vec()] {
            let e = extract_from(io::Cursor::new(bad), &out, &Progress::new()).unwrap_err();
            assert!(is_damaged(&e), "{}", e);
        }
        let mut z = zip::ZipWriter::new(io::Cursor::new(Vec::new()));
        z.start_file("readme.txt", zip::write::SimpleFileOptions::default()).unwrap();
        z.write_all(b"no mosaic here").unwrap();
        let e = extract_from(io::Cursor::new(z.finish().unwrap().into_inner()), &out, &Progress::new()).unwrap_err();
        assert!(is_damaged(&e), "{}", e);
        fs::remove_dir_all(&dir).ok();
    }

    /// A zip with one stored member that looks like a tile.
    fn stored_zip(content: &[u8]) -> Vec<u8> {
        let mut z = zip::ZipWriter::new(io::Cursor::new(Vec::new()));
        z.start_file("MurrayLab_GlobalCTXMosaic_V01_E008_N16_Mosaic.tif", zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored)).unwrap();
        z.write_all(content).unwrap();
        z.finish().unwrap().into_inner()
    }

    #[test]
    fn a_failed_read_that_the_zip_library_got_over_is_not_held_against_the_members() {
        let dir = scratch("zip_recovered");
        let tif = vec![7u8; 5000];
        let mut good = stored_zip(&tif);
        // a stray end-of-archive record behind the real one: the library tries it first, cannot read the directory it
        // points at, and goes on to the real one
        good.extend_from_slice(b"PK\x05\x06");
        good.extend_from_slice(&[0, 0, 0, 0, 1, 0, 1, 0, 0, 0, 0, 0, 0xf0, 0xff, 0xff, 0x7f, 0, 0]);
        let mut damaged = good.clone();
        damaged[0] = b'X'; // the signature of the member's local header
        let out = dir.join("out.tif");
        let reads = std::rc::Rc::new(std::cell::Cell::new(0));
        let on_disk = |bytes: &[u8], fail_at: usize| {
            reads.set(0);
            Failing { inner: io::Cursor::new(bytes.to_vec()), fail_at, reads: reads.clone() }
        };
        extract_from(on_disk(&good, usize::MAX), &out, &Progress::new()).unwrap();
        assert_eq!(fs::read(&out).unwrap(), tif);
        let total = reads.get();
        let mut got_over = 0;
        for fail_at in 0..total {
            // where the library gets over a failing read, a damaged member found later is damage, not a failing disk
            if extract_from(on_disk(&good, fail_at), &out, &Progress::new()).is_ok() {
                got_over += 1;
                let e = extract_from(on_disk(&damaged, fail_at), &out, &Progress::new()).unwrap_err();
                assert!(is_damaged(&e), "read {} of {} failed and was got over, the damaged member must be reported as damaged: {}", fail_at, total, e);
            }
        }
        assert!(got_over > 0, "the library no longer gets over a failing read of a stray end record: this test needs another way in");
        fs::remove_dir_all(&dir).ok();
    }

    /// A zip whose mosaic is itself a zip (stored): an archive that the zip crate can mistake for the real one when the
    /// directory of the real one cannot be read. Returns the outer zip and the bytes of the member.
    fn zip_with_a_zip_inside() -> (Vec<u8>, Vec<u8>) {
        let mut z = zip::ZipWriter::new(io::Cursor::new(Vec::new()));
        z.start_file("readme.txt", zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored)).unwrap();
        z.write_all(b"an inner archive without a mosaic").unwrap();
        let inner = z.finish().unwrap().into_inner();
        (stored_zip(&inner), inner)
    }

    #[test]
    fn an_archive_inside_the_tile_is_not_taken_for_it_when_the_disk_fails() {
        let dir = scratch("zip_inside");
        let (outer, inner) = zip_with_a_zip_inside();
        let out = dir.join("out.tif");
        let reads = std::rc::Rc::new(std::cell::Cell::new(0));
        let on_disk = |fail_at: usize| {
            reads.set(0);
            Failing { inner: io::Cursor::new(outer.clone()), fail_at, reads: reads.clone() }
        };
        extract_from(on_disk(usize::MAX), &out, &Progress::new()).unwrap();
        assert_eq!(fs::read(&out).unwrap(), inner);
        let total = reads.get();
        let mut opened_again = 0;
        for fail_at in 0..total {
            match extract_from(on_disk(fail_at), &out, &Progress::new()) {
                Ok(()) => {
                    // the zip crate settled for the archive inside the member and the zip was opened again
                    opened_again += 1;
                    assert_eq!(fs::read(&out).unwrap(), inner, "read {} of {}", fail_at, total);
                }
                Err(e) => assert!(!is_damaged(&e) && e.to_string().contains("input/output error"), "a failing disk at read {} of {} must not condemn the download: {}", fail_at, total, e),
            }
        }
        assert!(opened_again > 0, "the zip crate no longer settles for the archive inside the member: this test needs another way in");
        fs::remove_dir_all(&dir).ok();
    }

    /// A reader whose disk cannot be read at one place for good.
    struct BadSpot {
        inner: io::Cursor<Vec<u8>>,
        at: u64,
    }

    impl Read for BadSpot {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if self.inner.position() == self.at {
                return Err(io::Error::other("input/output error"));
            }
            self.inner.read(buf)
        }
    }

    impl io::Seek for BadSpot {
        fn seek(&mut self, pos: io::SeekFrom) -> io::Result<u64> {
            self.inner.seek(pos)
        }
    }

    #[test]
    fn a_disk_that_keeps_failing_is_reported_and_the_archive_inside_the_tile_is_not_trusted() {
        let dir = scratch("zip_bad_spot");
        let (outer, _) = zip_with_a_zip_inside();
        // the end record of the real archive (22 bytes, no comment) cannot be read: the zip crate settles for the one inside
        let eocd = (outer.len() - 22) as u64;
        let e = extract_from(BadSpot { inner: io::Cursor::new(outer), at: eocd }, &dir.join("out.tif"), &Progress::new()).unwrap_err();
        assert!(!is_damaged(&e) && e.to_string().contains("input/output error"), "{}", e);
        fs::remove_dir_all(&dir).ok();
    }

    /// A reader whose every call is interrupted once before it goes through, as a signal can do.
    struct Interrupted {
        inner: io::Cursor<Vec<u8>>,
        pending: bool,
    }

    impl Interrupted {
        fn interrupt(&mut self) -> io::Result<()> {
            self.pending = !self.pending;
            if self.pending {
                return Err(io::ErrorKind::Interrupted.into());
            }
            Ok(())
        }
    }

    impl Read for Interrupted {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            self.interrupt()?;
            self.inner.read(buf)
        }
    }

    impl io::Seek for Interrupted {
        fn seek(&mut self, pos: io::SeekFrom) -> io::Result<u64> {
            self.interrupt()?;
            self.inner.seek(pos)
        }
    }

    #[test]
    fn calls_that_a_signal_interrupted_are_repeated_not_reported() {
        let dir = scratch("zip_interrupted");
        let tif: Vec<u8> = (0..5000u32).map(|i| (i * 7) as u8).collect();
        let good = stored_zip(&tif);
        let out = dir.join("out.tif");
        extract_from(Interrupted { inner: io::Cursor::new(good.clone()), pending: false }, &out, &Progress::new()).unwrap();
        assert_eq!(fs::read(&out).unwrap(), tif);
        // and what is damaged stays damaged however often the calls are interrupted
        let e = extract_from(Interrupted { inner: io::Cursor::new(good[..good.len() / 2].to_vec()), pending: false }, &out, &Progress::new()).unwrap_err();
        assert!(is_damaged(&e), "{}", e);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_running_download_keeps_the_tile_locked_when_the_program_that_started_it_is_gone() {
        if Command::new("curl").arg("--version").output().is_err() {
            eprintln!("skipped: curl missing");
            return;
        }
        let dir = scratch("curl_lock");
        let stop = Arc::new(AtomicBool::new(false));
        let url = serve_slowly(stop.clone());
        let path = dir.join("_work").join("E008_N16.lock");
        let lock = TileLock::acquire(&path, &|| Ok(())).unwrap();
        let curl = start_curl(&url, &dir.join("_work").join("tile.zip.part"), lock.share().unwrap()).unwrap();
        // the program is gone (killed): curl is all that is left of it
        drop(lock);
        assert!(TileLock::try_acquire(&path).unwrap().is_none(), "curl keeps the lock");
        drop(curl);
        assert!(lock_is_free(&path), "the lock goes with curl");
        stop.store(true, Ordering::Relaxed);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn encoders_keep_the_tile_locked_when_the_program_that_started_them_is_gone() {
        if !jxl::tools_available() {
            eprintln!("skipped: cjxl/djxl missing");
            return;
        }
        let dir = scratch("encoder_lock");
        let path = dir.join("_work").join("E008_N16.lock");
        let lock = TileLock::acquire(&path, &|| Ok(())).unwrap();
        let params = ConvertParams { distance: 1.5, effort: 7, procs: 1, lock: Some(lock.handle().unwrap()) };
        // a picture that keeps the encoder busy for a while
        let (w, h) = (2400usize, 2400usize);
        let noise: Vec<u8> = (0..w * h).map(|i| ((i as u64).wrapping_mul(2_654_435_761) >> 13) as u8).collect();
        let pgm = dir.join("_work").join("noise.pgm");
        jxl::write_pgm(&pgm, w, h, &noise).unwrap();
        let (mut pool, prog) = (Pool { running: Vec::new(), max: 1, checks: Check::default() }, Progress::new());
        pool.submit(pgm, dir.join("ctx").join("tmp_noise.jxl"), dir.join("ctx").join("noise.jxl"), &params, &prog).unwrap();
        // the program is gone (killed): the encoder is all that is left of it
        drop(params);
        drop(lock);
        assert!(TileLock::try_acquire(&path).unwrap().is_none(), "the encoder keeps the lock");
        pool.drain(&prog, &ConvertParams { distance: 1.5, effort: 7, procs: 1, lock: None }).unwrap();
        assert!(lock_is_free(&path), "the lock goes with the encoder");
        assert!(dir.join("ctx").join("noise.jxl").is_file());
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn the_overview_encoder_keeps_the_tile_locked_when_the_program_that_started_it_is_gone() {
        if !jxl::tools_available() {
            eprintln!("skipped: cjxl/djxl missing");
            return;
        }
        let dir = scratch("overview_lock");
        let path = dir.join("_work").join("E008_N16.lock");
        let lock = TileLock::acquire(&path, &|| Ok(())).unwrap();
        let params = ConvertParams { distance: 1.5, effort: 7, procs: 1, lock: Some(lock.handle().unwrap()) };
        // a picture that keeps the encoder busy for a while
        let (w, h) = (2400usize, 2400usize);
        let noise: Vec<u8> = (0..w * h).map(|i| ((i as u64).wrapping_mul(2_654_435_761) >> 13) as u8).collect();
        let mut encoder = start_overview_encoder(&params, &dir.join("_work").join("ov.pgm"), &dir.join("ctx").join("tmp_ov.jxl"), w, h, &noise).unwrap();
        // the program is gone (killed): the encoder is all that is left of it
        drop(params);
        drop(lock);
        assert!(TileLock::try_acquire(&path).unwrap().is_none(), "the overview encoder keeps the lock");
        assert!(encoder.wait().unwrap().success());
        assert!(lock_is_free(&path), "the lock goes with the encoder");
        assert!(dir.join("ctx").join("tmp_ov.jxl").is_file());
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_tile_that_waits_for_its_turn_is_not_locked() {
        if !jxl::tools_available() || Command::new("curl").arg("--version").output().is_err() {
            eprintln!("skipped: cjxl/djxl or curl missing");
            return;
        }
        let dir = scratch("queued");
        let stop = Arc::new(AtomicBool::new(false));
        let url = serve_slowly(stop.clone());
        let store = Arc::new(CtxStore::new(&dir));
        store.set_offline(false);
        // the first tile is on its way (slowly), the second one waits for its turn
        let first = store.ensure_from(TileId { lon0: 8, lat0: 16 }, &url);
        let t0 = Instant::now();
        while first.done.load(Ordering::Relaxed) == 0 && !first.ended.load(Ordering::Relaxed) && t0.elapsed() < Duration::from_secs(90) {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(first.done.load(Ordering::Relaxed) > 0, "the download did not start: {} {}", first.label(), first.message());
        let second = store.ensure_from(TileId { lon0: 12, lat0: 16 }, &url);
        // the job has to be seen waiting: a job that has not even started would pass for one that holds no lock
        let t0 = Instant::now();
        while !second.message().contains("waiting for another download") && t0.elapsed() < Duration::from_secs(30) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(second.message().contains("waiting for another download"), "the second tile is not waiting: {} {}", second.label(), second.message());
        std::thread::sleep(Duration::from_millis(300));
        assert!(!second.ended.load(Ordering::Relaxed) && second.done.load(Ordering::Relaxed) == 0, "the second tile is waiting: {} {}", second.label(), second.message());
        // while it waits, another program (or this one, through the sampler or a map) can take the tile
        assert!(TileLock::try_acquire(&dir.join("_work").join("E012_N16.lock")).unwrap().is_some(), "a tile that waits for its turn is locked");
        store.shutdown(Duration::from_secs(10));
        stop.store(true, Ordering::Relaxed);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_queued_tile_that_another_program_made_meanwhile_does_not_wait_for_its_turn() {
        if !jxl::tools_available() || Command::new("curl").arg("--version").output().is_err() {
            eprintln!("skipped: cjxl/djxl or curl missing");
            return;
        }
        let dir = scratch("queued_made");
        let zip_path = tile_zip(&dir, "E012_N16", 1800, 1600);
        let stop = Arc::new(AtomicBool::new(false));
        let url = serve_slowly(stop.clone());
        let store = Arc::new(CtxStore::new(&dir));
        store.set_offline(false);
        // the first tile is on its way (slowly), the second one waits for its turn
        let first = store.ensure_from(TileId { lon0: 8, lat0: 16 }, &url);
        let t0 = Instant::now();
        while first.done.load(Ordering::Relaxed) == 0 && !first.ended.load(Ordering::Relaxed) && t0.elapsed() < Duration::from_secs(90) {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(first.done.load(Ordering::Relaxed) > 0, "the download did not start: {} {}", first.label(), first.message());
        let queued = TileId { lon0: 12, lat0: 16 };
        let second = store.ensure_from(queued, &url);
        let t0 = Instant::now();
        while !second.message().contains("waiting for another download") && t0.elapsed() < Duration::from_secs(30) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(second.message().contains("waiting for another download"), "{} {}", second.label(), second.message());
        // another program makes the second tile: its job is over at once, the first download is still on
        let importer = Arc::new(Progress::new());
        let import = {
            let (dir, zip_path, importer) = (dir.clone(), zip_path.clone(), importer.clone());
            std::thread::spawn(move || CtxStore::new(&dir).import_zip(queued, &zip_path, &importer))
        };
        let t0 = Instant::now();
        while !import.is_finished() && !importer.message().contains("another program") && t0.elapsed() < Duration::from_secs(90) {
            std::thread::sleep(Duration::from_millis(20));
        }
        // an import that is stuck behind the lock of the queued job is cancelled, not left to hang the test
        let blocked = importer.message().contains("another program");
        importer.cancel.store(blocked, Ordering::Relaxed);
        assert!(!blocked, "the queued job holds the lock of its tile while it waits for its turn");
        import.join().unwrap().unwrap();
        let t0 = Instant::now();
        while !second.ended.load(Ordering::Relaxed) && t0.elapsed() < Duration::from_secs(10) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(second.ended.load(Ordering::Relaxed) && store.is_ready(queued), "the queued job waits for a tile that is there: {} {}", second.label(), second.message());
        assert_eq!(second.label(), "ready");
        assert!(!first.ended.load(Ordering::Relaxed), "the first download is still going");
        store.shutdown(Duration::from_secs(10));
        stop.store(true, Ordering::Relaxed);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_tile_that_another_program_works_on_does_not_hold_up_the_other_tiles() {
        if !jxl::tools_available() || Command::new("curl").arg("--version").output().is_err() {
            eprintln!("skipped: cjxl/djxl or curl missing");
            return;
        }
        let dir = scratch("neighbour");
        let zip_path = tile_zip(&dir, "E012_N16", 1800, 1600);
        let stop = Arc::new(AtomicBool::new(false));
        let (url, _) = serve(Arc::new(fs::read(&zip_path).unwrap()), stop.clone());
        let store = Arc::new(CtxStore::new(&dir));
        store.set_offline(false);
        // another program is busy with the tile next door
        let busy = TileId { lon0: 8, lat0: 16 };
        let other_program = TileLock::acquire(&dir.join("_work").join("E008_N16.lock"), &|| Ok(())).unwrap();
        let waiting = store.ensure_from(busy, &url);
        let t0 = Instant::now();
        while !waiting.message().contains("another program") && t0.elapsed() < Duration::from_secs(30) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(waiting.message().contains("another program"), "{}", waiting.message());
        // the start tile is made all the same
        let wanted = TileId { lon0: 12, lat0: 16 };
        let prog = store.ensure_from(wanted, &url);
        let t0 = Instant::now();
        while !prog.ended.load(Ordering::Relaxed) && t0.elapsed() < Duration::from_secs(60) {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(prog.ended.load(Ordering::Relaxed) && store.is_ready(wanted), "the tile waited for the other one: {} {}", prog.label(), prog.message());
        assert!(!waiting.ended.load(Ordering::Relaxed));
        // the other program is done: the waiting job goes on (it is cancelled here)
        waiting.cancel.store(true, Ordering::Relaxed);
        drop(other_program);
        let t0 = Instant::now();
        while !waiting.ended.load(Ordering::Relaxed) && t0.elapsed() < Duration::from_secs(30) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(waiting.ended.load(Ordering::Relaxed));
        stop.store(true, Ordering::Relaxed);
        fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn a_failed_chunk_is_looked_at_again_when_the_store_has_gained_a_tile() {
        if !jxl::tools_available() {
            eprintln!("skipped: cjxl/djxl missing");
            return;
        }
        let dir = scratch("repaired");
        let store = CtxStore::new(&dir);
        let t = TileId { lon0: 8, lat0: 16 };
        // 3 x 2 chunks: the size of the tile is told by the last one, the middle chunk of the top row is damaged
        let tif = gradient_tiff(&dir, "E008_N16", 4300, 2100);
        let part = dir.join("ctx").join("E008_N16.partial");
        convert_tiff(&tif, &part, &dir.join("_work"), &ConvertParams::default(), &Progress::new()).unwrap();
        fs::rename(&part, store.tile_dir(t)).unwrap();
        let chunk = store.tile_dir(t).join("c_0_1.jxl");
        let good = fs::read(&chunk).unwrap();
        fs::write(&chunk, b"damaged").unwrap();
        let mut sm = store.sampler();
        assert!(sm.sample(10.8, 18.0, 1.0).is_none(), "the chunk cannot be decoded");
        // the tile is replaced (the way a repair imports it again): the sampler must not keep the failure it remembers
        fs::write(&chunk, &good).unwrap();
        store.forget(t);
        assert!(sm.sample(10.8, 18.0, 1.0).is_some_and(|v| v > 40.0));
        fs::remove_dir_all(&dir).ok();
    }

    /// The real tile of Meridiani Planum in the data folder, read the way the game reads it (the overview and the chunks that
    /// `ctx-fetch` made from the file of the server): its size, the brightness of the ground at 5 m and from afar. Nothing is
    /// written, and nothing is fetched (the store is offline); without the tile the test prints `skipped` and does not count.
    #[test]
    fn a_real_tile_of_the_data_folder_gives_the_ground_at_5_m_and_from_afar() {
        let store = CtxStore::new(&Path::new(env!("CARGO_MANIFEST_DIR")).join("data"));
        store.set_offline(true);
        let Some(t) = TileId::parse("E-004_N-04").filter(|t| store.is_ready(*t)) else {
            eprintln!("skipped: the CTX tile E-004_N-04 is not on this computer");
            return;
        };
        let m = store.tile_meta(t).expect("the size of the tile is told by its last chunk");
        assert_eq!((m.w, m.h), (47420, 47420), "four degrees of 5 m pixels");
        let at = |px: usize, py: usize| (t.lon0 as f64 + 4.0 * (px as f64 + 0.5) / m.w as f64, (t.lat0 + 4) as f64 - 4.0 * (py as f64 + 0.5) / m.h as f64);
        // 64 places 40 m apart round a pixel in the middle of the tile: the ground is there, and it is neither black nor white
        let (mut sum, mut n) = (0.0, 0);
        for j in 0..8 {
            for i in 0..8 {
                let (lon, lat) = at(20000 + 8 * i, 20000 + 8 * j);
                sum += store.sample(lon, lat, 5.0).unwrap_or_else(|| panic!("no ground at {:.5} {:.5}", lon, lat)) as f64;
                n += 1;
            }
        }
        let mean = sum / n as f64;
        assert!((100.0..200.0).contains(&mean), "mean brightness {:.1}", mean);
        // the overview (a pixel of it covers 16 x 16 of the tile) shows the same ground from afar
        let (lon, lat) = at(20028, 20028);
        let afar = store.sample(lon, lat, 400.0).expect("the overview has the place") as f64;
        assert!((afar - mean).abs() < 40.0, "5 m: {:.1}, from afar: {:.1}", mean, afar);
    }
}
