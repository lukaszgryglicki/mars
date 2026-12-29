//! Big rasters kept as a set of JPEG XL tiles (a "jxlset"): how a raster is cut up, how the set is described and told
//! to be complete, and how the game reads it back.
//!
//! A raster `dir/name.tif` (or `.png`, ...) that has been converted lives in the folder `dir/name.jxlset/`:
//!
//! * `index.json` describes the set (see `Index`). It is written last, with `"complete": true`, and the folder only gets
//!   its final name when everything in it has been checked, so a set that is there and complete can be trusted;
//! * `q.jxl` (the whole picture) or `q_NW.jxl`, `q_NW_SE.jxl`, ...: the tiles. A picture that is too big for the memory
//!   budget (or, for the rasters the game samples while it runs, for fast reading) is cut into 2 x 2 quarters, any
//!   quarter that is still too big into quarters again, and so on, to the same depth everywhere: a grid of 2^d x 2^d
//!   tiles that cover the picture exactly, without gaps or overlaps. The letters name the quarter (north or south, west
//!   or east) at each level.
//!
//! Lossless sets give back every sample of the original; lossy sets are pictures (see `convert`).

use crate::jxl::{self, Image};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};

pub const SUFFIX: &str = "jxlset";
pub const INDEX: &str = "index.json";
const FORMAT: u64 = 1;

/// The memory that converting a raster may use, tools and buffers of every worker together, at the default memory cap
/// (`memcap`; a conversion uses the cap that is set).
pub const DEFAULT_BUDGET: u64 = crate::memcap::DEFAULT_GB * crate::memcap::GB;
/// A raster that the game samples while it runs is cut until a tile holds no more pixels than this (a tile is decoded
/// as a whole, so smaller tiles make reading a small window cheaper).
pub const RUNTIME_TILE_PIXELS: u64 = 8_000_000;
/// The estimates below are measurements of one cjxl or djxl; this much more is allowed for.
const SAFETY: f64 = 1.25;

fn bad(msg: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.into())
}

/// What may become of the samples.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A picture: samples come back a little changed (the encoder's distance says how little).
    Lossy,
    /// Data: every sample comes back exactly as it went in.
    Lossless,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Lossy => "lossy",
            Kind::Lossless => "lossless",
        }
    }
}

/// The pixels of a raster and where they are on the planet.
#[derive(Clone, Debug, PartialEq)]
pub struct Layout {
    pub width: usize,
    pub height: usize,
    /// Samples per pixel as the original has them: 1 grey, 2 grey with alpha, 3 colour, 4 colour with alpha.
    pub channels: usize,
    pub bits: u16,
    /// 1 unsigned, 2 signed (the TIFF numbering).
    pub sample_format: u16,
    pub nodata: Option<f64>,
    pub pixel_scale: Option<[f64; 3]>,
    pub tiepoint: Option<[f64; 6]>,
}

impl Layout {
    pub fn bytes_per_pixel(&self) -> usize {
        self.channels * self.bits as usize / 8
    }
}

// What one `cjxl` (one thread) and one `djxl` hold, per pixel, measured on real crops of the Mars rasters (libjxl 0.13:
// 4.4 B/px for 8 bit grey, 7.7 for 16 bit grey, 10.5 for colour, at 67 to 268 megapixels, with a base of about 0.3 GB,
// more at small sizes) and rounded up. The layouts that were not measured get a generous guess.
const ENCODE_BASE: f64 = 400e6;
const DECODE_BASE: f64 = 150e6;

fn encode_per_pixel(channels: usize, bits: u16) -> f64 {
    match (channels, bits) {
        (1, 8) => 5.0,
        (1, 16) => 8.5,
        (2, 8) | (3, 8) => 12.0,
        (4, 8) => 16.0,
        (c, b) => 6.0 * c as f64 * (b / 8) as f64,
    }
}

fn decode_per_pixel(channels: usize, bits: u16) -> f64 {
    match (channels, bits) {
        (1, 8) | (1, 16) => 5.0,
        (2, 8) | (3, 8) => 8.0,
        (4, 8) => 12.0,
        (c, b) => 4.0 * c as f64 * (b / 8) as f64,
    }
}

/// The most memory a worker holds while it makes one tile of `px` pixels: the tile cut out of the original, and then
/// either the encoder, or the decoder that checks the result together with the picture it gives back. `stored` is the
/// number of channels that is encoded (one more than the original has when an alpha channel marks missing data).
pub fn tile_peak(px: u64, channels: usize, stored: usize, bits: u16) -> u64 {
    let bytes = (bits / 8) as f64;
    let crop = px as f64 * channels as f64 * bytes;
    let encode = ENCODE_BASE + px as f64 * encode_per_pixel(stored, bits);
    let decode = DECODE_BASE + px as f64 * (decode_per_pixel(stored, bits) + 2.0 * stored as f64 * bytes);
    (crop + encode.max(decode)) as u64
}

/// How a raster is cut up.
#[derive(Clone, Debug)]
pub struct Plan {
    /// The picture is cut into 2^depth x 2^depth tiles.
    pub depth: u32,
    /// Where the columns and the rows of tiles begin (the last entry is the size).
    pub bx: Vec<usize>,
    pub by: Vec<usize>,
    /// Tiles that are made at the same time without going over the memory budget.
    pub workers: usize,
    /// The estimate for one worker, with the margin, and the strip of rows that is held while its tiles are made.
    pub worker_bytes: u64,
    pub band_bytes: u64,
}

/// `n` runs of nearly the same length that make up `len`: where each begins, and `len` at the end.
pub fn bounds(len: usize, n: usize) -> Vec<usize> {
    (0..=n).map(|i| (i as u128 * len as u128 / n as u128) as usize).collect()
}

impl Plan {
    pub fn tiles(&self) -> usize {
        1usize << (2 * self.depth)
    }

    /// Column, row, width and height of the tile in column `i` and row `j` of the grid.
    pub fn rect(&self, i: usize, j: usize) -> (usize, usize, usize, usize) {
        (self.bx[i], self.by[j], self.bx[i + 1] - self.bx[i], self.by[j + 1] - self.by[j])
    }
}

/// Cuts a raster in quarters, and the quarters in quarters, until a tile is small enough: for the memory (one worker
/// holds its tile with the encoder or the decoder, and the strip of rows that the tiles of a row are cut from, and all
/// of it together stays inside `budget`), and for fast reading, which wants no more than `tile_limit` pixels in a tile
/// (the game decodes a tile as a whole). `stored` is the number of channels that are encoded.
pub fn plan(layout: &Layout, stored: usize, tile_limit: u64, budget: u64, cpus: usize) -> io::Result<Plan> {
    let (w, h) = (layout.width, layout.height);
    if w == 0 || h == 0 {
        return Err(bad("an empty raster"));
    }
    let mut depth = 0u32;
    loop {
        let n = 1usize << depth;
        let (tw, th) = (w.div_ceil(n), h.div_ceil(n));
        let px = tw as u64 * th as u64;
        let worker = (tile_peak(px, layout.channels, stored, layout.bits) as f64 * SAFETY) as u64;
        let band = th as u64 * w as u64 * layout.bytes_per_pixel() as u64;
        let fits = worker + band <= budget;
        let small = px <= tile_limit;
        if fits && small {
            let workers = (((budget - band) / worker.max(1)) as usize).clamp(1, cpus.max(1));
            return Ok(Plan { depth, bx: bounds(w, n), by: bounds(h, n), workers, worker_bytes: worker, band_bytes: band });
        }
        if n * 2 > w.min(h) {
            return Err(bad(format!(
                "a {}x{} raster does not fit in {:.1} GB however it is cut ({:.1} GB for a worker at the finest cut)",
                w,
                h,
                budget as f64 / 1e9,
                (worker + band) as f64 / 1e9
            )));
        }
        depth += 1;
    }
}

/// The file name of the tile in column `i` and row `j` of a grid of depth `depth`.
pub fn tile_name(depth: u32, i: usize, j: usize) -> String {
    let mut name = String::from("q");
    for k in (0..depth).rev() {
        name.push('_');
        name.push(if (j >> k) & 1 == 0 { 'N' } else { 'S' });
        name.push(if (i >> k) & 1 == 0 { 'W' } else { 'E' });
    }
    name.push_str(".jxl");
    name
}

/// What is known of one tile once it is made.
#[derive(Clone, Debug, PartialEq)]
pub struct Tile {
    pub bytes: u64,
    /// An alpha channel marks the pixels without data (lossy tiles of a raster that has them).
    pub alpha: bool,
    pub mean_error: f64,
    pub max_error: u32,
}

/// What the check of a finished set found.
#[derive(Clone, Debug, PartialEq)]
pub struct Verified {
    pub exact: bool,
    pub mean_error: f64,
    pub max_error: u32,
    pub samples: u64,
}

/// `index.json`: what a set is, and the proof that it is whole.
#[derive(Clone, Debug)]
pub struct Index {
    pub source: String,
    pub source_bytes: u64,
    /// When the original was last changed (nanoseconds since 1970), as it was when the set was made from it; sets made
    /// before this was recorded have none.
    pub source_mtime_ns: Option<u64>,
    pub kind: Kind,
    pub distance: f64,
    pub effort: u8,
    pub layout: Layout,
    /// Added to every sample to store it as an unsigned number (32768 for 16 bit signed ones, 0 otherwise).
    pub offset: i32,
    pub depth: u32,
    pub tiles: Vec<Tile>,
    pub verified: Option<Verified>,
    pub complete: bool,
    pub workers: usize,
    pub budget: u64,
}

fn field<'a>(v: &'a Value, key: &str) -> io::Result<&'a Value> {
    v.get(key).ok_or_else(|| bad(format!("index.json has no \"{}\"", key)))
}

fn num(v: &Value, key: &str) -> io::Result<u64> {
    field(v, key)?.as_u64().ok_or_else(|| bad(format!("\"{}\" is not a whole number", key)))
}

fn real(v: &Value, key: &str) -> io::Result<f64> {
    field(v, key)?.as_f64().ok_or_else(|| bad(format!("\"{}\" is not a number", key)))
}

fn floats<const N: usize>(v: &Value, key: &str) -> io::Result<Option<[f64; N]>> {
    match v.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(a) => {
            let items: Vec<f64> = a.as_array().ok_or_else(|| bad(format!("\"{}\" is not a list", key)))?.iter().filter_map(Value::as_f64).collect();
            <[f64; N]>::try_from(items).map(Some).map_err(|_| bad(format!("\"{}\" has the wrong length", key)))
        }
    }
}

impl Index {
    pub fn to_json(&self) -> Value {
        let l = &self.layout;
        let mut source = json!({ "name": self.source, "bytes": self.source_bytes });
        if let Some(t) = self.source_mtime_ns {
            source["mtime_ns"] = json!(t);
        }
        json!({
            "format": FORMAT,
            "complete": self.complete,
            "source": source,
            "kind": self.kind.name(),
            "distance": self.distance,
            "effort": self.effort,
            "width": l.width,
            "height": l.height,
            "channels": l.channels,
            "bits": l.bits,
            "sample_format": l.sample_format,
            "nodata": l.nodata,
            "offset": self.offset,
            "pixel_scale": l.pixel_scale,
            "tiepoint": l.tiepoint,
            "depth": self.depth,
            "tiles": self.tiles.iter().map(|t| json!([t.bytes, t.alpha as u8, t.mean_error, t.max_error])).collect::<Vec<_>>(),
            "verified": self.verified.as_ref().map(|v| json!({ "exact": v.exact, "mean_error": v.mean_error, "max_error": v.max_error, "samples": v.samples })),
            "memory": { "budget": self.budget, "workers": self.workers },
        })
    }

    pub fn from_json(v: &Value) -> io::Result<Index> {
        if num(v, "format")? != FORMAT {
            return Err(bad("index.json is of another version"));
        }
        let source = field(v, "source")?;
        let kind = match field(v, "kind")?.as_str() {
            Some("lossy") => Kind::Lossy,
            Some("lossless") => Kind::Lossless,
            _ => return Err(bad("index.json: unknown kind")),
        };
        let tiles = field(v, "tiles")?
            .as_array()
            .ok_or_else(|| bad("\"tiles\" is not a list"))?
            .iter()
            .map(|t| match t.as_array().map(|a| a.as_slice()) {
                Some([b, a, m, x]) => Ok(Tile {
                    bytes: b.as_u64().ok_or_else(|| bad("a tile size"))?,
                    alpha: a.as_u64() == Some(1),
                    mean_error: m.as_f64().ok_or_else(|| bad("a tile error"))?,
                    max_error: x.as_u64().ok_or_else(|| bad("a tile error"))? as u32,
                }),
                _ => Err(bad("a tile entry of index.json")),
            })
            .collect::<io::Result<Vec<_>>>()?;
        let verified = match v.get("verified") {
            None | Some(Value::Null) => None,
            Some(x) => Some(Verified {
                exact: field(x, "exact")?.as_bool().unwrap_or(false),
                mean_error: real(x, "mean_error")?,
                max_error: num(x, "max_error")? as u32,
                samples: num(x, "samples")?,
            }),
        };
        let memory = field(v, "memory")?;
        Ok(Index {
            source: field(source, "name")?.as_str().unwrap_or_default().to_string(),
            source_bytes: num(source, "bytes")?,
            source_mtime_ns: source.get("mtime_ns").and_then(Value::as_u64),
            kind,
            distance: real(v, "distance")?,
            effort: num(v, "effort")? as u8,
            layout: Layout {
                width: num(v, "width")? as usize,
                height: num(v, "height")? as usize,
                channels: num(v, "channels")? as usize,
                bits: num(v, "bits")? as u16,
                sample_format: num(v, "sample_format")? as u16,
                nodata: v.get("nodata").and_then(Value::as_f64),
                pixel_scale: floats(v, "pixel_scale")?,
                tiepoint: floats(v, "tiepoint")?,
            },
            offset: field(v, "offset")?.as_i64().ok_or_else(|| bad("\"offset\" is not a number"))? as i32,
            depth: num(v, "depth")? as u32,
            tiles,
            verified,
            complete: field(v, "complete")?.as_bool().unwrap_or(false),
            workers: num(memory, "workers")? as usize,
            budget: num(memory, "budget")?,
        })
    }

    pub fn read(dir: &Path) -> io::Result<Index> {
        let text = fs::read_to_string(dir.join(INDEX))?;
        Index::from_json(&serde_json::from_str(&text).map_err(|e| bad(format!("index.json: {}", e)))?)
    }

    /// Writes the index so that a reader never sees half of it.
    pub fn write(&self, dir: &Path) -> io::Result<()> {
        let tmp = dir.join("index.json.tmp");
        fs::write(&tmp, serde_json::to_vec(&self.to_json()).map_err(io::Error::other)?)?;
        fs::rename(tmp, dir.join(INDEX))
    }

    /// The tiles of a set that is whole: the index says so, and every tile is there with the size it was made with.
    pub fn check_whole(&self, dir: &Path) -> io::Result<()> {
        if !self.complete {
            return Err(bad("the conversion of this set did not finish"));
        }
        let n = 1usize << self.depth;
        let l = &self.layout;
        if self.tiles.len() != n * n || l.width == 0 || l.height == 0 || n > l.width.min(l.height) {
            return Err(bad("the tile list does not fit the picture"));
        }
        for j in 0..n {
            for i in 0..n {
                let t = &self.tiles[j * n + i];
                let size = fs::metadata(dir.join(tile_name(self.depth, i, j))).map(|m| m.len()).map_err(|e| bad(format!("tile {} is missing ({})", tile_name(self.depth, i, j), e)))?;
                if size != t.bytes {
                    return Err(bad(format!("tile {} is {} bytes long, not the {} it was made with", tile_name(self.depth, i, j), size, t.bytes)));
                }
            }
        }
        Ok(())
    }
}

/// The folder a converted raster lives in: the name of the original with `.jxlset` for its extension.
pub fn set_path(original: &Path) -> PathBuf {
    original.with_extension(SUFFIX)
}

/// The set that stands for `original`, if there is one and it is whole. It must have been made from a file of that name,
/// and an original that is still there must be the file the set was made from: another size or another time of its last
/// change is a newer file, and the set is out of date (the game reads the file, and `convert-data` makes the set again).
pub fn whole_set(original: &Path) -> Option<(PathBuf, Index)> {
    let dir = set_path(original);
    let index = Index::read(&dir).ok()?;
    index.check_whole(&dir).ok()?;
    let name = original.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    if name != index.source {
        return None;
    }
    if let Ok(m) = fs::metadata(original) {
        if !index.made_from(&m, &dir) {
            return None;
        }
    }
    Some((dir, index))
}

/// When the file was last changed, in nanoseconds since 1970.
pub fn mtime_ns(m: &fs::Metadata) -> Option<u64> {
    m.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok().map(|d| d.as_nanos() as u64)
}

impl Index {
    /// Whether a file of these metadata is the original this set (in `dir`) was made from: of the same size and the same
    /// time of its last change. A set that did not record the time must be younger than the file.
    pub fn made_from(&self, m: &fs::Metadata, dir: &Path) -> bool {
        if m.len() != self.source_bytes {
            return false;
        }
        match self.source_mtime_ns {
            Some(t) => mtime_ns(m) == Some(t),
            None => match (m.modified(), fs::metadata(dir.join(INDEX)).and_then(|i| i.modified())) {
                (Ok(file), Ok(set)) => file <= set,
                _ => true,
            },
        }
    }
}

/// Whether the raster is there: as the original file, or as a whole set that was made from it.
pub fn present(original: &Path) -> bool {
    original.is_file() || whole_set(original).is_some()
}

/// What stands for the raster in a comparison of "has it changed": the size and the time of the file the game reads.
pub fn stamp_file(original: &Path) -> PathBuf {
    match whole_set(original) {
        Some((dir, _)) => dir.join(INDEX),
        None => original.to_path_buf(),
    }
}

#[derive(Default)]
struct Cache {
    tiles: HashMap<usize, (crate::memcap::Cached<Vec<u8>>, u64)>,
    tick: u64,
    bytes: usize,
    /// The tiles that some thread is decoding at this moment.
    pending: HashSet<usize>,
}

/// A converted raster, read as the original would be: rows of samples, little-endian (16 bit signed samples as
/// they were), cut out of the tiles that are decoded when they are needed and kept while they are used.
pub struct Mosaic {
    dir: PathBuf,
    index: Index,
    bx: Vec<usize>,
    by: Vec<usize>,
    /// The decoded bytes of the biggest row of tiles.
    band: usize,
    min_cache: usize,
    /// How many tiles were decoded so far.
    decoded: AtomicUsize,
    cache: Mutex<Cache>,
    arrived: Condvar,
    broken: AtomicBool,
}

struct Decoded {
    data: Arc<Vec<u8>>,
    saved: crate::memcap::Cached<Vec<u8>>,
}

impl Mosaic {
    /// Opens a set that is whole (see `Index::check_whole`).
    pub fn open(dir: &Path) -> io::Result<Mosaic> {
        let index = Index::read(dir)?;
        index.check_whole(dir)?;
        let l = &index.layout;
        let n = 1usize << index.depth;
        if !(l.bits == 8 || (l.bits == 16 && l.channels == 1)) || !(1..=4).contains(&l.channels) {
            return Err(bad("a set of this sample layout cannot be read"));
        }
        let (bx, by) = (bounds(l.width, n), bounds(l.height, n));
        let band = (0..n).map(|j| l.width * (by[j + 1] - by[j]) * l.bytes_per_pixel()).max().unwrap_or(0);
        Ok(Mosaic { dir: dir.to_path_buf(), bx, by, band, min_cache: crate::memcap::bytes() as usize, decoded: AtomicUsize::new(0), index, cache: Mutex::new(Cache::default()), arrived: Condvar::new(), broken: AtomicBool::new(false) })
    }

    /// A reader whose cache keeps no more than a row of tiles (and the tiles of one read), for the tests of the cache.
    #[cfg(test)]
    pub(crate) fn with_small_cache(mut self) -> Mosaic {
        self.min_cache = 0;
        self
    }

    /// How many tiles this reader has decoded so far.
    #[cfg(test)]
    pub(crate) fn decodes(&self) -> usize {
        self.decoded.load(Ordering::Relaxed)
    }

    pub fn index(&self) -> &Index {
        &self.index
    }

    pub fn layout(&self) -> &Layout {
        &self.index.layout
    }

    fn side(&self) -> usize {
        1usize << self.index.depth
    }

    fn bytes_per_pixel(&self) -> usize {
        self.index.layout.bytes_per_pixel()
    }

    /// The samples of tile `k` as `read_row` gives them.
    fn decode(&self, k: usize) -> io::Result<Vec<u8>> {
        self.decoded.fetch_add(1, Ordering::Relaxed);
        let n = self.side();
        let (i, j) = (k % n, k / n);
        let (w, h) = (self.bx[i + 1] - self.bx[i], self.by[j + 1] - self.by[j]);
        let name = tile_name(self.index.depth, i, j);
        let _hold = crate::memcap::reserve(crate::memcap::Work::Codec, w * h * (12 + 3 * self.bytes_per_pixel()));
        let img = jxl::decode_image(&self.dir.join(&name))?;
        let l = &self.index.layout;
        let alpha = self.index.tiles[k].alpha;
        if (img.w, img.h) != (w, h) || img.bits as u16 != l.bits || img.channels != l.channels + alpha as usize {
            return Err(bad(format!("tile {} is not the {}x{} picture the index describes", name, w, h)));
        }
        Ok(as_rows(img, l.channels, l.nodata, self.index.offset, self.index.kind == Kind::Lossy))
    }

    fn decode_batch(&self, ks: &[usize], mine: &[usize]) -> Vec<io::Result<Decoded>> {
        // A Rayon window worker must finish its pending tiles before it can steal another window that waits on them.
        static BUSY: AtomicUsize = AtomicUsize::new(0);
        let limit = crate::memcap::background().min(rayon::current_num_threads());
        let share = |busy| limit.saturating_sub(busy).max(1).min(mine.len());
        let before = BUSY.fetch_update(Ordering::Relaxed, Ordering::Relaxed, |n| Some(n + share(n))).unwrap();
        let workers = share(before);
        let read = |batch: &[usize]| batch.iter().map(|&t| {
            let data = Arc::new(self.decode(ks[t])?);
            let saved = crate::memcap::Cached::new(&data, data.len());
            Ok(Decoded { data, saved })
        }).collect::<Vec<_>>();
        let results = if workers == 1 {
            read(mine)
        } else {
            std::thread::scope(|s| {
                let mut batches = mine.chunks(mine.len().div_ceil(workers));
                let first = batches.next().unwrap();
                let jobs: Vec<_> = batches.map(|b| (b, std::thread::Builder::new().spawn_scoped(s, move || read(b)))).collect();
                let mut decoded = read(first);
                for (b, job) in jobs {
                    decoded.extend(match job {
                        Ok(worker) => worker.join().unwrap(),
                        Err(_) => read(b),
                    });
                }
                decoded
            })
        };
        BUSY.fetch_sub(workers, Ordering::Relaxed);
        results
    }

    /// The decoded tiles `ks` (some are decoded now, several at a time, and the others are found in the cache).
    fn tiles(&self, ks: &[usize]) -> io::Result<Vec<Arc<Vec<u8>>>> {
        let bpp = self.bytes_per_pixel();
        let n = self.side();
        let size = |k: usize| (self.bx[k % n + 1] - self.bx[k % n]) * (self.by[k / n + 1] - self.by[k / n]) * bpp;
        let mut have: Vec<Option<Arc<Vec<u8>>>> = vec![None; ks.len()];
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        let span: usize = ks.iter().map(|&k| size(k)).sum();
        loop {
            let mut mine = Vec::new();
            for (t, &k) in ks.iter().enumerate() {
                if have[t].is_some() {
                    continue;
                }
                cache.tick += 1;
                let tick = cache.tick;
                if let Some(entry) = cache.tiles.get_mut(&k) {
                    if let Some(data) = entry.0.get() {
                        entry.1 = tick;
                        have[t] = Some(data);
                        continue;
                    }
                    if let Some((gone, _)) = cache.tiles.remove(&k) { cache.bytes -= gone.bytes(); }
                }
                if cache.pending.insert(k) {
                    mine.push(t);
                }
            }
            if !mine.is_empty() {
                drop(cache);
                let decoded = self.decode_batch(ks, &mine);
                cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
                let mut failure = None;
                for (&t, result) in mine.iter().zip(decoded) {
                    cache.pending.remove(&ks[t]);
                    match result {
                        Ok(Decoded { data, saved }) => {
                            cache.bytes += data.len();
                            cache.tick += 1;
                            let tick = cache.tick;
                            cache.tiles.insert(ks[t], (saved, tick));
                            have[t] = Some(data);
                        }
                        Err(e) => failure = failure.or(Some(e)),
                    }
                }
                self.arrived.notify_all();
                let room = self.min_cache.max(span + span / 2).max(self.band + self.band / 4);
                while cache.bytes > room && cache.tiles.len() > 1 {
                    let Some(oldest) = cache.tiles.iter().filter(|(k, _)| !ks.contains(k)).min_by_key(|(_, e)| e.1).map(|(k, _)| *k) else { break };
                    if let Some((gone, _)) = cache.tiles.remove(&oldest) {
                        cache.bytes -= gone.bytes();
                    }
                }
                if let Some(e) = failure {
                    self.broken.store(true, Ordering::Relaxed);
                    return Err(e);
                }
            }
            if have.iter().all(Option::is_some) {
                return Ok(have.into_iter().flatten().collect());
            }
            if mine.is_empty() {
                cache = self.arrived.wait(cache).unwrap_or_else(|e| e.into_inner());
            }
        }
    }

    /// Reads `count` pixels of row `y` from column `x0` into `out`, in the byte order and the sample type of the
    /// original (16 bit samples little-endian).
    pub fn read_row(&self, y: usize, x0: usize, count: usize, out: &mut [u8]) -> io::Result<()> {
        let l = &self.index.layout;
        let bpp = self.bytes_per_pixel();
        if y >= l.height || x0.saturating_add(count) > l.width || out.len() < count.saturating_mul(bpp) {
            return Err(bad("read out of range"));
        }
        if count == 0 {
            return Ok(());
        }
        let n = self.side();
        let j = self.by.partition_point(|&b| b <= y) - 1;
        let first = self.bx.partition_point(|&b| b <= x0) - 1;
        let last = self.bx.partition_point(|&b| b < x0 + count) - 1;
        let ks: Vec<usize> = (first..=last).map(|i| j * n + i).collect();
        let tiles = self.tiles(&ks)?;
        let mut done = 0;
        for (t, tile) in tiles.iter().enumerate() {
            let i = first + t;
            let (tx, ty) = (self.bx[i], self.by[j]);
            let tw = self.bx[i + 1] - tx;
            let (from, to) = (x0.max(tx) - tx, (x0 + count).min(tx + tw) - tx);
            let src = &tile[((y - ty) * tw + from) * bpp..((y - ty) * tw + to) * bpp];
            out[done * bpp..done * bpp + src.len()].copy_from_slice(src);
            done += to - from;
        }
        Ok(())
    }

    /// Where the tiles start along the columns and along the rows (each list ends with the size of the picture): tile `k` is
    /// column `k % n` and row `k / n` of them, `n` tiles a side.
    pub fn grid(&self) -> (&[usize], &[usize]) {
        (&self.bx, &self.by)
    }

    /// The samples of tile `k` alone, as `read_row` gives them, decoded now and not kept (for a reader that keeps its own).
    pub fn read_tile(&self, k: usize) -> io::Result<Vec<u8>> {
        if k >= self.side() * self.side() {
            return Err(bad("no such tile"));
        }
        self.decode(k)
    }

    /// The whole picture (for the small ones).
    pub fn read_all(&self) -> io::Result<Vec<u8>> {
        let l = &self.index.layout;
        let bpp = self.bytes_per_pixel();
        let mut out = vec![0u8; l.width * l.height * bpp];
        for (y, row) in out.chunks_exact_mut(l.width * bpp).enumerate() {
            self.read_row(y, 0, l.width, row)?;
        }
        Ok(out)
    }

    /// Lets go of the decoded tiles (a global scan of the raster has left a row of them behind).
    pub fn release(&self) {
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        cache.tiles.clear();
        cache.bytes = 0;
    }
}

/// The samples of a decoded tile in the form `Mosaic::read_row` gives them: the alpha channel that marks missing data
/// is turned back into the no-data value, 16 bit samples are little-endian and have their offset taken off again, and
/// (`lossy`) a pixel that has data never comes back as one that has none. `channels` is what the original has.
pub(crate) fn as_rows(img: Image, channels: usize, nodata: Option<f64>, offset: i32, lossy: bool) -> Vec<u8> {
    let c = channels;
    let n = img.w * img.h;
    if img.bits == 16 {
        let mut out = img.data;
        for s in out.chunks_exact_mut(2) {
            let v = (u16::from_be_bytes([s[0], s[1]]) as i32 - offset) as u16;
            s.copy_from_slice(&v.to_le_bytes());
        }
        return out;
    }
    // a lossy picture may return a dark pixel that has data as one that has none: the pixel is made a step brighter
    let missing = if lossy { nodata.filter(|v| (0.0..=255.0).contains(v) && v.fract() == 0.0).map(|v| v as u8) } else { None };
    let keep_data = |px: &mut [u8]| {
        if let Some(nd) = missing {
            if px.iter().all(|&v| v == nd) {
                px[0] = if nd == 255 { 254 } else { nd + 1 };
            }
        }
    };
    if img.channels == c {
        let mut data = img.data;
        if missing.is_some() {
            data.chunks_exact_mut(c).for_each(keep_data);
        }
        return data;
    }
    // a lossy tile with an alpha channel: where it is 0 the original had no data
    let nodata = nodata.map_or(0, |v| v as u8);
    let mut out = Vec::with_capacity(n * c);
    for px in img.data.chunks_exact(c + 1) {
        if px[c] == 0 {
            out.extend(std::iter::repeat_n(nodata, c));
        } else {
            let at = out.len();
            out.extend_from_slice(&px[..c]);
            keep_data(&mut out[at..]);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout(w: usize, h: usize, channels: usize, bits: u16) -> Layout {
        Layout { width: w, height: h, channels, bits, sample_format: 1, nodata: None, pixel_scale: None, tiepoint: None }
    }

    #[test]
    fn the_grid_covers_the_picture_exactly_for_every_size_and_depth() {
        for len in [1usize, 2, 3, 7, 8, 100, 1001, 106_694, 213_390] {
            for n in [1usize, 2, 4, 8, 64] {
                if n > len {
                    continue;
                }
                let b = bounds(len, n);
                assert_eq!((b[0], b[n]), (0, len));
                assert!(b.windows(2).all(|p| p[1] > p[0]), "len {} n {}: empty or backwards run", len, n);
                let (lo, hi) = (b.windows(2).map(|p| p[1] - p[0]).min().unwrap(), b.windows(2).map(|p| p[1] - p[0]).max().unwrap());
                assert!(hi - lo <= 1, "runs of {} to {}", lo, hi);
            }
        }
    }

    #[test]
    fn tile_names_say_which_quarter_at_every_level() {
        assert_eq!(tile_name(0, 0, 0), "q.jxl");
        assert_eq!(tile_name(1, 0, 0), "q_NW.jxl");
        assert_eq!(tile_name(1, 1, 0), "q_NE.jxl");
        assert_eq!(tile_name(1, 0, 1), "q_SW.jxl");
        assert_eq!(tile_name(1, 1, 1), "q_SE.jxl");
        // the first letter pair is the quarter of the whole picture, the next one the quarter of that quarter
        assert_eq!(tile_name(2, 3, 0), "q_NE_NE.jxl");
        assert_eq!(tile_name(2, 1, 2), "q_SW_NE.jxl");
        let names: HashSet<String> = (0..8).flat_map(|j| (0..8).map(move |i| tile_name(3, i, j))).collect();
        assert_eq!(names.len(), 64, "every tile has a name of its own");
    }

    #[test]
    fn the_real_rasters_are_cut_as_the_design_says() {
        let gib = 1u64 << 30;
        // THEMIS day: a 22.8 gigapixel grey picture the game samples while it runs
        let day = plan(&layout(213_390, 106_696, 1, 8), 1, RUNTIME_TILE_PIXELS, DEFAULT_BUDGET, 16).unwrap();
        assert_eq!(day.depth, 6);
        let (_, _, tw, th) = day.rect(0, 0);
        assert!(tw as u64 * th as u64 <= RUNTIME_TILE_PIXELS);
        assert!(day.worker_bytes + day.band_bytes <= 32 * gib);
        assert_eq!(day.workers, 16, "the memory allows every processor to work");
        // the elevation model, 16 bit grey
        assert_eq!(plan(&layout(106_694, 53_347, 1, 16), 1, RUNTIME_TILE_PIXELS, DEFAULT_BUDGET, 16).unwrap().depth, 5);
        // a body map the game does not sample: one tile while the memory allows it
        assert_eq!(plan(&layout(23_040, 11_520, 3, 8), 3, u64::MAX, DEFAULT_BUDGET, 16).unwrap().depth, 0);
        // the same picture with a small budget is cut until a worker fits
        let p = plan(&layout(23_040, 11_520, 3, 8), 3, u64::MAX, 2 * gib, 16).unwrap();
        assert!(p.depth >= 1 && p.worker_bytes + p.band_bytes <= 2 * gib, "depth {}", p.depth);
        assert!(plan(&layout(23_040, 11_520, 3, 8), 3, u64::MAX, 1 << 20, 16).is_err(), "no cut is small enough for a megabyte");
    }

    #[test]
    fn a_smaller_budget_never_gives_a_shallower_cut_and_workers_never_overspend() {
        let l = layout(60_000, 30_000, 1, 16);
        let mut last = 0;
        for gb in [64u64, 32, 16, 8, 4, 2] {
            let budget = gb << 30;
            let p = plan(&l, 1, u64::MAX, budget, 16).unwrap();
            assert!(p.depth >= last, "{} GB", gb);
            last = p.depth;
            assert!(p.workers as u64 * p.worker_bytes + p.band_bytes <= budget || p.workers == 1, "{} GB: {} workers", gb, p.workers);
        }
    }

    #[test]
    fn an_index_survives_its_json_form() {
        let index = Index {
            source: "a.tif".into(),
            source_bytes: 123,
            source_mtime_ns: None,
            kind: Kind::Lossless,
            distance: 0.0,
            effort: 7,
            layout: Layout { width: 10, height: 6, channels: 1, bits: 16, sample_format: 2, nodata: Some(-32768.0), pixel_scale: Some([1.5, 2.5, 0.0]), tiepoint: Some([0.0, 0.0, 0.0, -180.0, 90.0, 0.0]) },
            offset: 32768,
            depth: 1,
            tiles: (0..4).map(|k| Tile { bytes: 10 + k, alpha: k == 2, mean_error: 0.25 * k as f64, max_error: k as u32 }).collect(),
            verified: Some(Verified { exact: true, mean_error: 0.0, max_error: 0, samples: 60 }),
            complete: true,
            workers: 3,
            budget: 1 << 30,
        };
        let back = Index::from_json(&index.to_json()).unwrap();
        assert_eq!(back.to_json(), index.to_json());
        assert_eq!((back.layout.clone(), back.tiles.clone(), back.verified.clone(), back.offset), (index.layout.clone(), index.tiles.clone(), index.verified.clone(), 32768));
        assert_eq!(back.source_mtime_ns, None, "a set of before the time was recorded");
        let timed = Index { source_mtime_ns: Some(1_600_000_000_123_456_789), ..index.clone() };
        assert_eq!(Index::from_json(&timed.to_json()).unwrap().source_mtime_ns, Some(1_600_000_000_123_456_789));
        let mut v = index.to_json();
        v["format"] = json!(99);
        assert!(Index::from_json(&v).is_err(), "another version is not guessed at");
        let mut v = index.to_json();
        v["tiles"] = json!([[1, 0, 0.0]]);
        assert!(Index::from_json(&v).is_err());
        let mut v = index.to_json();
        v["pixel_scale"] = json!([1.0, 2.0]);
        assert!(Index::from_json(&v).is_err());
        // through the text of index.json: the geo-reference of the USGS mosaic of Rhea (a corner 5e-11 m off zero)
        let rhea = Layout { width: 11520, height: 5760, channels: 1, bits: 8, sample_format: 1, nodata: None, pixel_scale: Some([416.75190045277, 416.75190045277, 0.0]), tiepoint: Some([0.0, 0.0, 0.0, -5.29314563422167e-11, 1200245.473304, 0.0]) };
        let index = Index { layout: rhea.clone(), ..index };
        let text = serde_json::to_string(&index.to_json()).unwrap();
        assert_eq!(Index::from_json(&serde_json::from_str(&text).unwrap()).unwrap().layout, rhea);
    }
}
