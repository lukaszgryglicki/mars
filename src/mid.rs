//! The whole planet between the global map of `overview` (1/8 degree, 7.4 km a cell) and the rasters themselves: a pyramid
//! of four levels in the same longitude/latitude grid (row 0 southernmost, -180 at the left) of 1/144, 1/72, 1/36 and 1/18
//! degree a cell (about 412 m, 823 m, 1.65 km and 3.3 km at the equator), so that a wide view does not have to magnify the
//! global map while finer data is on the computer. A cell holds what a cell of the global map holds, with the same
//! meaning: the elevation (i16 metres), the colour of the Viking mosaic (3 bytes, all 0 where it has no data) and the
//! infrared mosaics by day and by night (a byte each, 0 where they have no data), the last three when their rasters are
//! there. The finest level is the box average of the rasters (`GeoRaster::resample`, as `Overview::build` takes it), each
//! coarser one the mean of 2 x 2 cells of the one below, those without data left out.
//!
//! The pyramid is one file of `data/overview/` (`path`). It records the rasters it was made from as the global map does and
//! is made again when they are not the ones that are there now (`prepare`). All its numbers are little-endian:
//!
//! * bytes 0 to 112, the header: the magic, the record of the rasters (`overview::Sources`), the cells round the planet at
//!   the finest level and the cells along the side of a tile (u32 each), the number of levels and whether there is colour,
//!   infrared by day and by night (a byte each), the length of the file (u64);
//! * the index: for every tile of every level (the finest level first, the tiles of a level row by row from the south-west)
//!   and every layer of it (elevation, colour, day, night) the offset (u64) and the length (u32) of its bytes, both 0 for a
//!   layer that is not there; then the CRC-32 of all the bytes before it;
//! * the tiles, 256 x 256 cells each (fewer in the last column and the last row of a level): every layer of a tile is one
//!   zstd frame with a checksum of its own (what is compressed: `encode`), which a reader gets with one positioned read.

use crate::geo::{Geo, GeoRaster};
use crate::overview::{Origin, Sources};
use crate::util::M_PER_DEG;
use rayon::prelude::*;
use std::cell::RefCell;
use std::collections::HashMap;
use std::fs::File;
use std::io;
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

/// The levels of the pyramid, the finest first.
pub const LEVELS: usize = 4;
/// What the progress of `build` and `prepare` counts up to.
pub const PROGRESS_DONE: u32 = 1000;
const MAGIC: &[u8; 8] = b"MARSMID1";
const HEADER: usize = 8 + Sources::BYTES + 20;
/// The bytes of an entry of the index.
const ENTRY: usize = 12;
const LAYERS: usize = 4;
const ELEVATION: usize = 0;
const COLOUR: usize = 1;
const DAY: usize = 2;
const NIGHT: usize = 3;
/// The bytes of a cell of each layer.
const CELL_BYTES: [usize; LAYERS] = [2, 3, 1, 1];
/// The rows of the finest level that are taken from a raster at a time.
const STRIP: usize = 64;
const ZSTD_LEVEL: i32 = 3;
/// What a tile in the store counts for besides its cells (bytes).
const HELD: usize = 64;
/// The most threads that decode the tiles of a raster and compress those of the pyramid while it is made.
const BUILD_THREADS: usize = 8;

/// The grid of a pyramid: the cells round the planet at its finest level (half as many from pole to pole; each coarser
/// level has half of both) and the cells along the side of a tile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Layout {
    pub nx: usize,
    pub tile: usize,
}

impl Layout {
    /// The grid of the game: 144 cells a degree at the finest level, tiles of 256 x 256 cells.
    pub const STANDARD: Layout = Layout { nx: 360 * 144, tile: 256 };

    /// Every level has whole cells, in an even number of rows where a coarser level follows, and two rows of tiles of a
    /// level make one of the next.
    fn sound(&self) -> bool {
        self.tile >= 2 && self.tile.is_power_of_two() && self.tile <= 4096 && self.nx >= 1 << LEVELS && self.nx % (1 << LEVELS) == 0 && self.nx <= 1 << 24
    }

    /// The columns and the rows of cells of a level.
    fn size(&self, level: usize) -> (usize, usize) {
        (self.nx >> level, self.nx >> (level + 1))
    }

    /// The columns and the rows of tiles of a level.
    fn tiles(&self, level: usize) -> (usize, usize) {
        let (nx, ny) = self.size(level);
        (nx.div_ceil(self.tile), ny.div_ceil(self.tile))
    }

    /// The number of tiles of the levels before `level`.
    fn first_tile(&self, level: usize) -> usize {
        (0..level).map(|l| self.tiles(l).0 * self.tiles(l).1).sum()
    }
}

pub fn path(data: &Path) -> PathBuf {
    data.join("overview").join("mid_v1.bin")
}

fn damaged(what: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, format!("the pyramid file is damaged ({})", what))
}

/// What a sample of a plane of `w` columns is expected to be from the sample before it in its row, the one south of it and
/// the one before that: the median of the first, the second and first + second - third, which follows an edge along
/// either of them and a slope across both.
fn guess(v: &[i32], w: usize, x: usize, y: usize) -> i32 {
    match (x, y) {
        (0, 0) => 0,
        (_, 0) => v[x - 1],
        (0, _) => v[(y - 1) * w],
        _ => {
            let (a, b, c) = (v[y * w + x - 1], v[(y - 1) * w + x], v[(y - 1) * w + x - 1]);
            let (lo, hi) = (a.min(b), a.max(b));
            if c >= hi {
                lo
            } else if c <= lo {
                hi
            } else {
                a + b - c
            }
        }
    }
}

/// How far each sample of a plane of `w` columns is from its `guess`.
fn residuals(v: &[i32], w: usize) -> Vec<i32> {
    let mut out = Vec::with_capacity(v.len());
    for y in 0..v.len() / w {
        for x in 0..w {
            out.push(v[y * w + x] - guess(v, w, x, y));
        }
    }
    out
}

/// A plane of `w` by `h` samples from what `sample` makes of the place of each and its `guess`.
fn restore(w: usize, h: usize, mut sample: impl FnMut(usize, i32) -> i32) -> Vec<i32> {
    let mut v = vec![0i32; w * h];
    for y in 0..h {
        for x in 0..w {
            v[y * w + x] = sample(y * w + x, guess(&v, w, x, y));
        }
    }
    v
}

/// The cells of a layer of a tile of `w` columns as the bytes that are compressed: how far every sample is from its
/// `guess`, which is little on smooth ground and compresses to about half of what the cells themselves do. Elevations
/// have these distances as numbers from 0 up (0, -1, 1, -2 ...), the low bytes of all of them first, then the high ones;
/// colours are green, red less green and blue less green, one after the other, a byte a distance; the infrared layers a
/// byte a distance.
fn encode(layer: usize, cells: &[u8], w: usize) -> Vec<u8> {
    match layer {
        ELEVATION => {
            let v: Vec<i32> = cells.chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]]) as i32).collect();
            let far: Vec<u16> = residuals(&v, w).iter().map(|&d| (((d as i16) << 1) ^ ((d as i16) >> 15)) as u16).collect();
            far.iter().map(|z| *z as u8).chain(far.iter().map(|z| (*z >> 8) as u8)).collect()
        }
        COLOUR => {
            let mut out = Vec::with_capacity(cells.len());
            for band in [1, 0, 2] {
                let v: Vec<i32> = cells.chunks_exact(3).map(|c| if band == 1 { c[1] as i32 } else { c[band] as i32 - c[1] as i32 }).collect();
                out.extend(residuals(&v, w).iter().map(|&d| d as u8));
            }
            out
        }
        _ => {
            let v: Vec<i32> = cells.iter().map(|&c| c as i32).collect();
            residuals(&v, w).iter().map(|&d| d as u8).collect()
        }
    }
}

/// The cells of a layer of a tile of `w` by `h` cells from the bytes of `encode`; `None` when they are not that many.
fn decode(layer: usize, bytes: &[u8], w: usize, h: usize) -> Option<Vec<u8>> {
    let n = w * h;
    if bytes.len() != n * CELL_BYTES[layer] {
        return None;
    }
    Some(match layer {
        ELEVATION => {
            let v = restore(w, h, |i, g| {
                let far = (bytes[i] as u16) | ((bytes[n + i] as u16) << 8);
                (g as i16).wrapping_add(((far >> 1) as i16) ^ -((far & 1) as i16)) as i32
            });
            v.iter().flat_map(|&m| (m as i16).to_le_bytes()).collect()
        }
        COLOUR => {
            let green = restore(w, h, |i, g| (g + bytes[i] as i32) & 255);
            let mut out = vec![0u8; 3 * n];
            for (i, g) in green.iter().enumerate() {
                out[3 * i + 1] = *g as u8;
            }
            for (plane, band) in [(1, 0), (2, 2)] {
                restore(w, h, |i, g| {
                    let sample = (green[i] + g + bytes[plane * n + i] as i32) & 255;
                    out[3 * i + band] = sample as u8;
                    sample - green[i]
                });
            }
            out
        }
        _ => restore(w, h, |i, g| (g + bytes[i] as i32) & 255).iter().map(|&s| s as u8).collect(),
    })
}

fn compress(bytes: &[u8]) -> io::Result<Vec<u8>> {
    let mut z = zstd::bulk::Compressor::new(ZSTD_LEVEL)?;
    z.include_checksum(true)?;
    z.compress(bytes)
}

/// A value of an 8 bit layer as it is stored (as the global map stores it): 0 where there is no data, else 1 to 255.
fn stored_byte(v: f32) -> u8 {
    if v.is_nan() {
        0
    } else {
        v.round().clamp(1.0, 255.0) as u8
    }
}

/// The cells of a layer from `first` on as they are stored, from what `GeoRaster::resample` gives for them, as
/// `Overview::build` stores them: the elevation in whole metres (0 without data), the other layers with `stored_byte`.
fn store(layer: usize, planes: &[Vec<f32>], first: usize, out: &mut [u8]) {
    match layer {
        ELEVATION => {
            for (cell, v) in out.chunks_exact_mut(2).zip(&planes[0][first..]) {
                let metres = if v.is_nan() { 0 } else { v.round().clamp(-32000.0, 32000.0) as i16 };
                cell.copy_from_slice(&metres.to_le_bytes());
            }
        }
        COLOUR => {
            for (i, cell) in out.chunks_exact_mut(3).enumerate() {
                for (band, sample) in cell.iter_mut().enumerate() {
                    *sample = stored_byte(planes[band.min(planes.len() - 1)][first + i]);
                }
            }
        }
        _ => {
            for (cell, v) in out.iter_mut().zip(&planes[0][first..]) {
                *cell = stored_byte(*v);
            }
        }
    }
}

/// The mean of `n` values that add up to `sum`, to the nearest whole number; a half goes to the even one, so that the means
/// of means of the coarser levels do not drift up.
fn mean(sum: i32, n: i32) -> i32 {
    let (whole, rest) = (sum.div_euclid(n), sum.rem_euclid(n));
    whole + (2 * rest > n || (2 * rest == n && whole % 2 != 0)) as i32
}

/// The cells of the next level from rows of `nx` cells of a level (an even number of rows and of cells in a row): each is
/// the mean of 2 x 2 cells. A colour or an infrared value is the mean of those of the four that have data (a colour of
/// three zeros and an infrared value of zero have none) and has no data only when none of the four has.
fn halve(layer: usize, cells: &[u8], nx: usize) -> Vec<u8> {
    let b = CELL_BYTES[layer];
    let mut out = vec![0u8; cells.len() / 4];
    out.par_chunks_mut(nx / 2 * b).zip(cells.par_chunks(2 * nx * b)).for_each(|(row, pair)| {
        let (south, north) = pair.split_at(nx * b);
        for (x, cell) in row.chunks_exact_mut(b).enumerate() {
            let four = [&south[2 * x * b..][..b], &south[(2 * x + 1) * b..][..b], &north[2 * x * b..][..b], &north[(2 * x + 1) * b..][..b]];
            if layer == ELEVATION {
                let sum: i32 = four.iter().map(|c| i16::from_le_bytes([c[0], c[1]]) as i32).sum();
                cell.copy_from_slice(&(mean(sum, 4) as i16).to_le_bytes());
            } else {
                let with_data = four.iter().filter(|c| c.iter().any(|v| *v != 0)).count() as i32;
                for (band, sample) in cell.iter_mut().enumerate() {
                    let sum: i32 = four.iter().map(|c| c[band] as i32).sum();
                    *sample = if with_data == 0 { 0 } else { mean(sum, with_data) as u8 };
                }
            }
        }
    });
    out
}

/// The header and the index of a file.
fn head(layout: &Layout, sources: &Sources, has: [bool; LAYERS], length: u64, index: &[(u64, u32)]) -> Vec<u8> {
    let mut out = Vec::with_capacity(HEADER + index.len() * ENTRY + 4);
    out.extend_from_slice(MAGIC);
    sources.write(&mut out);
    out.extend_from_slice(&(layout.nx as u32).to_le_bytes());
    out.extend_from_slice(&(layout.tile as u32).to_le_bytes());
    out.push(LEVELS as u8);
    out.extend(has[1..].iter().map(|h| *h as u8));
    out.extend_from_slice(&length.to_le_bytes());
    for (at, len) in index {
        out.extend_from_slice(&at.to_le_bytes());
        out.extend_from_slice(&len.to_le_bytes());
    }
    let mut crc = flate2::Crc::new();
    crc.update(&out);
    out.extend_from_slice(&crc.sum().to_le_bytes());
    out
}

/// A level of an open pyramid: its columns and rows of cells, the tiles in a row of them and the number of its first tile.
#[derive(Clone, Copy, Default)]
struct Level {
    nx: usize,
    ny: usize,
    across: usize,
    first: usize,
}

/// The decoded cells that an open pyramid keeps, for all the threads.
#[derive(Default)]
struct Store {
    tiles: HashMap<u32, Held>,
    tick: u64,
    bytes: usize,
}

/// The cells of a layer of a tile in the store (`None` inside: they cannot be read); `bytes` is 0 until they are decoded.
struct Held {
    cells: Arc<OnceLock<Option<crate::memcap::Cached<[u8]>>>>,
    tick: u64,
    bytes: usize,
}

/// The tiles of each layer that a thread keeps for itself: those of its latest lookups, the four that meet at a corner of
/// tiles at the most.
const WAYS: usize = 4;

struct Recent {
    mid: u64,
    unit: u32,
    cells: Option<Arc<[u8]>>,
}

const NOTHING: Recent = Recent { mid: 0, unit: 0, cells: None };

thread_local! {
    static RECENT: RefCell<[Recent; LAYERS * WAYS]> = const { RefCell::new([NOTHING; LAYERS * WAYS]) };
}

/// A pyramid file that is open. A lookup reads the cells of its tile, which are decoded when they are first needed and
/// kept, for all the threads, within a budget of memory (those that were asked for longest ago go first). Every thread
/// also keeps the tiles of its own latest lookups (`RECENT`): a lookup in the tile of the one before costs a comparison,
/// and takes no lock.
pub struct Mid {
    file: File,
    /// Tells the tiles of this pyramid from those of another one in what a thread keeps.
    id: u64,
    layout: Layout,
    levels: [Level; LEVELS],
    sources: Sources,
    has: [bool; LAYERS],
    /// Where the bytes of every layer of every tile are in the file, and how many they are.
    index: Vec<(u64, u32)>,
    store: Mutex<Store>,
    budget: usize,
    /// How often the store was asked for a tile, and how many tiles were decoded.
    asked: AtomicUsize,
    decoded: AtomicUsize,
    warned: AtomicBool,
}

impl Mid {
    /// Opens the pyramid of the game. A file that is not whole (cut short, its header or its index changed) or that has
    /// another grid is refused; the tiles themselves are checked when they are read.
    pub fn open(file: &Path) -> io::Result<Mid> {
        Mid::open_as(file, &Layout::STANDARD, crate::memcap::bytes() as usize)
    }

    /// `open` for a pyramid of the grid `layout` that keeps `budget` bytes of decoded cells (the tests make small ones).
    pub(crate) fn open_as(path: &Path, layout: &Layout, budget: usize) -> io::Result<Mid> {
        if !layout.sound() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "a pyramid cannot have this grid"));
        }
        let file = File::open(path)?;
        let length = file.metadata()?.len();
        let cut = |e: io::Error| if e.kind() == io::ErrorKind::UnexpectedEof { damaged("it is cut short") } else { e };
        let mut head = vec![0u8; HEADER];
        file.read_exact_at(&mut head, 0).map_err(cut)?;
        let grid = 8 + Sources::BYTES;
        let number = |at: usize| u32::from_le_bytes([head[at], head[at + 1], head[at + 2], head[at + 3]]) as usize;
        if &head[..8] != MAGIC {
            return Err(damaged("it is not a pyramid of this version"));
        }
        if number(grid) != layout.nx || number(grid + 4) != layout.tile || head[grid + 8] as usize != LEVELS {
            return Err(damaged("it has another grid"));
        }
        let entries = layout.first_tile(LEVELS) * LAYERS;
        head.resize(HEADER + entries * ENTRY + 4, 0);
        file.read_exact_at(&mut head[HEADER..], HEADER as u64).map_err(cut)?;
        let (body, check) = head.split_at(head.len() - 4);
        let mut crc = flate2::Crc::new();
        crc.update(body);
        if crc.sum().to_le_bytes() != check {
            return Err(damaged("its header and its index do not add up"));
        }
        let sources = Sources::read(&body[8..grid]).ok_or_else(|| damaged("the record of its rasters"))?;
        if body[grid + 9..grid + 12].iter().any(|flag| *flag > 1) {
            return Err(damaged("its layers"));
        }
        let has = [true, body[grid + 9] == 1, body[grid + 10] == 1, body[grid + 11] == 1];
        if u64::from_le_bytes(body[grid + 12..HEADER].try_into().map_err(|_| damaged("its length"))?) != length {
            return Err(damaged("it is cut short"));
        }
        let index: Vec<(u64, u32)> = body[HEADER..].chunks_exact(ENTRY).map(|e| (u64::from_le_bytes([e[0], e[1], e[2], e[3], e[4], e[5], e[6], e[7]]), u32::from_le_bytes([e[8], e[9], e[10], e[11]]))).collect();
        // every layer that is there has all its tiles, after the index and inside the file
        let whole = index.iter().enumerate().all(|(k, &(at, len))| if has[k % LAYERS] { len > 0 && at >= head.len() as u64 && at.checked_add(len as u64).is_some_and(|end| end <= length) } else { len == 0 });
        if !whole {
            return Err(damaged("its index"));
        }
        let mut levels = [Level::default(); LEVELS];
        for (l, level) in levels.iter_mut().enumerate() {
            let (nx, ny) = layout.size(l);
            *level = Level { nx, ny, across: layout.tiles(l).0, first: layout.first_tile(l) };
        }
        static OPENED: AtomicU64 = AtomicU64::new(1);
        Ok(Mid { file, id: OPENED.fetch_add(1, Ordering::Relaxed), layout: *layout, levels, sources, has, index, store: Mutex::new(Store::default()), budget, asked: AtomicUsize::new(0), decoded: AtomicUsize::new(0), warned: AtomicBool::new(false) })
    }

    /// The rasters the pyramid was made from.
    pub fn sources(&self) -> &Sources {
        &self.sources
    }

    /// The size of a cell of a level of the game's pyramid at the equator, metres (412, 823, 1647 and 3293).
    pub fn pixel_m(level: usize) -> f64 {
        M_PER_DEG * 360.0 / Layout::STANDARD.nx as f64 * (1 << level.min(LEVELS - 1)) as f64
    }

    /// The level for a picture whose pixels are `fp_m` metres wide on the ground: the coarsest one whose cells are no
    /// larger than that, the finest one for anything smaller.
    pub fn level_for(fp_m: f64) -> usize {
        (0..LEVELS).rev().find(|&level| Mid::pixel_m(level) <= fp_m).unwrap_or(0)
    }

    /// The columns and the rows of cells of a tile of a level.
    fn tile_size(&self, level: usize, tx: usize, ty: usize) -> (usize, usize) {
        let (lv, t) = (&self.levels[level], self.layout.tile);
        ((lv.nx - tx * t).min(t), (lv.ny - ty * t).min(t))
    }

    pub(crate) fn verify(&self) -> bool {
        self.levels.iter().enumerate().all(|(level, lv)| {
            (0..lv.ny.div_ceil(self.layout.tile)).into_par_iter().all(|y| {
                (0..lv.across).all(|x| {
                    let (w, h) = self.tile_size(level, x, y);
                    let unit = (lv.first + y * lv.across + x) * LAYERS;
                    (0..LAYERS).all(|layer| !self.has[layer] || self.read((unit + layer) as u32, layer, w, h).is_some())
                })
            })
        })
    }

    /// The cells of a layer of a tile, decoded now when the store does not have them; `None` when they cannot be read.
    /// The tiles that were asked for longest ago leave the store when it holds more than its budget.
    fn fetch(&self, unit: u32, layer: usize, (w, h): (usize, usize)) -> Option<Arc<[u8]>> {
        self.asked.fetch_add(1, Ordering::Relaxed);
        loop {
            let held = {
                let mut store = self.store.lock().unwrap_or_else(|e| e.into_inner());
                store.tick += 1;
                let tick = store.tick;
                let held = store.tiles.entry(unit).or_insert_with(|| Held { cells: Arc::new(OnceLock::new()), tick, bytes: 0 });
                held.tick = tick;
                held.cells.clone()
            };
            let mut new = false;
            let mut mine = None;
            let cached = held.get_or_init(|| {
                new = true;
                mine = self.read(unit, layer, w, h);
                mine.as_ref().map(|cells| crate::memcap::Cached::new(cells, cells.len() + HELD))
            });
            let cells = mine.or_else(|| cached.as_ref()?.get());
            if cells.is_none() && cached.is_some() {
                let mut store = self.store.lock().unwrap_or_else(|e| e.into_inner());
                if store.tiles.get(&unit).is_some_and(|t| Arc::ptr_eq(&t.cells, &held)) {
                    if let Some(expired) = store.tiles.remove(&unit) { store.bytes -= expired.bytes; }
                }
                continue;
            }
            if new {
                let bytes = cached.as_ref().map_or(HELD, |c| c.bytes());
                let mut store = self.store.lock().unwrap_or_else(|e| e.into_inner());
                let store = &mut *store;
                if let Some(mine) = store.tiles.get_mut(&unit).filter(|mine| Arc::ptr_eq(&mine.cells, &held)) {
                    mine.bytes = bytes;
                    store.bytes += bytes;
                }
                while store.bytes > self.budget {
                    let Some(oldest) = store.tiles.iter().filter(|(k, t)| **k != unit && t.bytes > 0).min_by_key(|(_, t)| t.tick).map(|(k, _)| *k) else { break };
                    if let Some(gone) = store.tiles.remove(&oldest) {
                        store.bytes -= gone.bytes;
                    }
                }
            }
            return cells;
        }
    }

    /// Reads and decodes the cells of a layer of a tile of `w` by `h` cells.
    fn read(&self, unit: u32, layer: usize, w: usize, h: usize) -> Option<Arc<[u8]>> {
        self.decoded.fetch_add(1, Ordering::Relaxed);
        let (at, len) = self.index[unit as usize];
        let _hold = crate::memcap::reserve(crate::memcap::Work::Data, len as usize + 2 * w * h * CELL_BYTES[layer]);
        let mut bytes = vec![0u8; len as usize];
        let cells = self.file.read_exact_at(&mut bytes, at).ok().and_then(|_| zstd::bulk::decompress(&bytes, w * h * CELL_BYTES[layer]).ok()).and_then(|bytes| decode(layer, &bytes, w, h));
        if cells.is_none() && !self.warned.swap(true, Ordering::Relaxed) {
            eprintln!("note: a tile of the global map pyramid cannot be read (the file is damaged); `marsrover prepare-overview --rebuild` makes it again");
        }
        cells.map(Arc::from)
    }

    /// Calls `f` with the cells of a layer of a tile of a level (`f` must not look up another tile); `None` when they
    /// cannot be read.
    fn with_tile<R>(&self, layer: usize, level: usize, tx: usize, ty: usize, f: impl FnOnce(&[u8]) -> R) -> Option<R> {
        let lv = &self.levels[level];
        let unit = ((lv.first + ty * lv.across + tx) * LAYERS + layer) as u32;
        RECENT.with(|recent| {
            let mut recent = recent.borrow_mut();
            let ways = &mut recent[layer * WAYS..(layer + 1) * WAYS];
            match ways.iter().position(|r| r.mid == self.id && r.unit == unit) {
                Some(0) => {}
                Some(k) => ways.swap(0, k),
                None => {
                    let cells = self.fetch(unit, layer, self.tile_size(level, tx, ty));
                    ways.rotate_right(1);
                    ways[0] = Recent { mid: self.id, unit, cells };
                }
            }
            ways[0].cells.as_deref().map(f)
        })
    }

    /// What `get` makes of the cell (x, y) of a layer of a level.
    fn cell<const N: usize>(&self, layer: usize, level: usize, x: usize, y: usize, get: impl Fn(&[u8], usize) -> [f32; N]) -> Option<[f32; N]> {
        let (t, shift) = (self.layout.tile, self.layout.tile.trailing_zeros());
        let (tx, ty) = (x >> shift, y >> shift);
        let w = (self.levels[level].nx - tx * t).min(t);
        self.with_tile(layer, level, tx, ty, |cells| get(cells, (y - ty * t) * w + (x - tx * t)))
    }

    /// The grid position (cell centres at whole numbers) of a longitude and a latitude in a level, as the global map has it.
    fn grid(&self, level: usize, lon: f64, lat: f64) -> (f64, f64) {
        let lv = &self.levels[level];
        let d = 360.0 / lv.nx as f64;
        let x = crate::util::wrap360(lon + 180.0) / d - 0.5;
        let y = (lat.clamp(-90.0, 90.0) + 90.0) / d - 0.5;
        (x, y.clamp(0.0, lv.ny as f64 - 1.0))
    }

    /// What the four cells round a place hold of a layer of a level (`get` reads a cell out of the cells of its tile),
    /// weighted as `Overview::bilinear` weights them: the columns wrap round the planet, the rows end at the poles.
    fn bilinear<const N: usize>(&self, layer: usize, level: usize, lon: f64, lat: f64, get: impl Fn(&[u8], usize) -> [f32; N] + Copy) -> Option<[f32; N]> {
        let lv = &self.levels[level];
        let (gx, gy) = self.grid(level, lon, lat);
        let (x0, y0) = (gx.floor(), gy.floor());
        let (fx, fy) = ((gx - x0) as f32, (gy - y0) as f32);
        let xa = if x0 < 0.0 { lv.nx - 1 } else { x0 as usize };
        let xb = if xa + 1 == lv.nx { 0 } else { xa + 1 };
        let ya = (y0 as usize).min(lv.ny - 1);
        let yb = (ya + 1).min(lv.ny - 1);
        let mix = |a: [f32; N], b: [f32; N], c: [f32; N], d: [f32; N]| -> [f32; N] {
            std::array::from_fn(|k| {
                let top = a[k] * (1.0 - fx) + b[k] * fx;
                let bot = c[k] * (1.0 - fx) + d[k] * fx;
                top * (1.0 - fy) + bot * fy
            })
        };
        let (t, shift) = (self.layout.tile, self.layout.tile.trailing_zeros());
        if xa >> shift == xb >> shift && ya >> shift == yb >> shift {
            let (tx, ty) = (xa >> shift, ya >> shift);
            let w = (lv.nx - tx * t).min(t);
            let at = |x: usize, y: usize| (y - ty * t) * w + (x - tx * t);
            return self.with_tile(layer, level, tx, ty, |cells| mix(get(cells, at(xa, ya)), get(cells, at(xb, ya)), get(cells, at(xa, yb)), get(cells, at(xb, yb))));
        }
        let at = |x: usize, y: usize| self.cell(layer, level, x, y, get);
        Some(mix(at(xa, ya)?, at(xb, ya)?, at(xa, yb)?, at(xb, yb)?))
    }

    /// The elevation (m) of a place in a level (0 the finest; one past the coarsest is the coarsest), interpolated between
    /// its cells like `Overview::elevation`. Not a number where a tile of the file cannot be read (it is damaged): the
    /// caller then has the global map.
    pub fn elevation(&self, level: usize, lon: f64, lat: f64) -> f32 {
        let metres = |cells: &[u8], i: usize| [i16::from_le_bytes([cells[2 * i], cells[2 * i + 1]]) as f32];
        self.bilinear(ELEVATION, level.min(LEVELS - 1), lon, lat, metres).map_or(f32::NAN, |v| v[0])
    }

    /// The colour of the Viking mosaic at a place in a level, like `Overview::colour`; `None` when the pyramid has no
    /// colour or a tile of the file cannot be read.
    pub fn colour(&self, level: usize, lon: f64, lat: f64) -> Option<[f32; 3]> {
        if !self.has[COLOUR] {
            return None;
        }
        self.bilinear(COLOUR, level.min(LEVELS - 1), lon, lat, |cells, i| [cells[3 * i] as f32, cells[3 * i + 1] as f32, cells[3 * i + 2] as f32])
    }

    /// The thermal infrared value of a place in a level, like `Overview::infrared`; `None` where the mosaic has no data,
    /// when the pyramid does not have the mosaic or a tile of the file cannot be read.
    pub fn infrared(&self, level: usize, night: bool, lon: f64, lat: f64) -> Option<f32> {
        let (layer, level) = (if night { NIGHT } else { DAY }, level.min(LEVELS - 1));
        if !self.has[layer] {
            return None;
        }
        let lv = &self.levels[level];
        let (gx, gy) = self.grid(level, lon, lat);
        let (x, y) = ((gx.round() as i64).rem_euclid(lv.nx as i64) as usize, (gy.round() as usize).min(lv.ny - 1));
        let value = |cells: &[u8], i: usize| [cells[i] as f32];
        if self.cell(layer, level, x, y, value)?[0] == 0.0 {
            return None;
        }
        self.bilinear(layer, level, lon, lat, value).map(|v| v[0])
    }

    /// The slope in degrees over two cells of a level, like `Overview::slope_deg`; not a number where `elevation` is none.
    pub fn slope_deg(&self, level: usize, lon: f64, lat: f64) -> f32 {
        let level = level.min(LEVELS - 1);
        let step = 360.0 / self.levels[level].nx as f64;
        let cosl = lat.to_radians().cos().max(0.05);
        let dx = (self.elevation(level, lon + step, lat) - self.elevation(level, lon - step, lat)) as f64 / (2.0 * step * M_PER_DEG * cosl);
        let dy = (self.elevation(level, lon, lat + step) - self.elevation(level, lon, lat - step)) as f64 / (2.0 * step * M_PER_DEG);
        dx.hypot(dy).atan().to_degrees() as f32
    }
}

/// Makes the pyramid of the grid `layout` of the rasters that `geo` has open and puts it at `file`: it is written to a file
/// of its own beside it and renamed, so that `file` is the pyramid of before or the new one whatever stops the program.
/// `progress` counts up to `PROGRESS_DONE` meanwhile.
///
/// The rasters are read one after the other, each once from its first row to its last as one `resample` of the whole
/// planet reads it, in strips of `STRIP` rows of the finest level. What that needs does not depend on the computer: two
/// rows of decoded tiles of the raster that is read (`Mosaic` keeps them: 0.5 GB for the night mosaic, 0.7 GB for the
/// elevation model and the day mosaic, 0.8 GB for the colour one), up to `BUILD_THREADS` decoders of those tiles (`djxl`,
/// 20 to 40 MB each), a strip as `resample` makes it (26 bytes a cell: 86 MB of colour) and a row of tiles of each level
/// as cells and as compressed tiles (0.1 GB of colour). Four rasters read at once, as the global map reads them, would
/// keep 2.0 to 2.7 GB of decoded tiles.
pub(crate) fn build(layout: &Layout, geo: &Geo, file: &Path, progress: &AtomicU32) -> io::Result<()> {
    let rasters = [geo.dem.as_ref(), geo.mdim.as_ref(), geo.themis_day.as_ref(), geo.themis_night.as_ref()];
    if rasters[ELEVATION].is_none() {
        return Err(io::Error::new(io::ErrorKind::NotFound, "no elevation model"));
    }
    if !layout.sound() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "a pyramid cannot have this grid"));
    }
    // taken before the reading: a raster that changes meanwhile then differs from the record and the pyramid is made again
    let sources = Sources::of(geo);
    if let Some(dir) = file.parent() {
        std::fs::create_dir_all(dir)?;
    }
    static BUILDS: AtomicU32 = AtomicU32::new(0);
    let tmp = file.with_extension(format!("{}-{}.tmp", std::process::id(), BUILDS.fetch_add(1, Ordering::Relaxed)));
    let made = write(layout, rasters, &sources, &tmp, file, progress);
    if made.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    made
}

/// The lock of a pyramid file: an advisory lock (`flock`) on a file beside it, which is never deleted. It is held while the
/// pyramid is looked at and made, so that it is made once whoever else asks for it meanwhile, in this program or in
/// another; the system lets go of it when its owner ends, however it ends. `None` where there is no lock to be had (a
/// folder that cannot be written).
fn hold(file: &Path) -> Option<File> {
    std::fs::create_dir_all(file.parent()?).ok()?;
    let lock = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(file.with_extension("lock")).ok()?;
    lock.lock().ok()?;
    Some(lock)
}

/// Removes the unfinished files that builds of `file` left behind when their program ended before they were done (for the
/// holder of the lock of `file`: nobody else is writing one).
fn sweep(file: &Path) {
    let (Some(dir), Some(stem)) = (file.parent(), file.file_stem().and_then(|s| s.to_str())) else { return };
    for entry in std::fs::read_dir(dir).into_iter().flatten().flatten() {
        if entry.file_name().to_string_lossy().strip_prefix(stem).is_some_and(|rest| rest.starts_with('.') && rest.ends_with(".tmp")) {
            let _ = std::fs::remove_file(entry.path());
        }
    }
}

/// Writes the pyramid to `tmp` and renames it to `file`.
fn write(layout: &Layout, rasters: [Option<&GeoRaster>; LAYERS], sources: &Sources, tmp: &Path, file: &Path, progress: &AtomicU32) -> io::Result<()> {
    let out = std::fs::OpenOptions::new().write(true).create_new(true).open(tmp)?;
    let pool = rayon::ThreadPoolBuilder::new().num_threads(rayon::current_num_threads().clamp(1, BUILD_THREADS)).build().map_err(io::Error::other)?;
    let entries = layout.first_tile(LEVELS) * LAYERS;
    let mut writer = Writer { layout, out, pool, at: (HEADER + entries * ENTRY + 4) as u64, index: vec![(0, 0); entries] };
    let rows = layout.tiles(0).1 * rasters.iter().flatten().count();
    let mut done = 0;
    let mut step = || {
        done += 1;
        progress.store((done * PROGRESS_DONE as usize / rows) as u32, Ordering::Relaxed);
    };
    for (layer, raster) in rasters.iter().enumerate() {
        let Some(raster) = raster else { continue };
        let read = writer.layer(layer, raster, &mut step);
        // a read of the whole planet leaves a row of decoded tiles of a converted raster behind
        raster.release();
        read?;
    }
    let has = [true, rasters[COLOUR].is_some(), rasters[DAY].is_some(), rasters[NIGHT].is_some()];
    writer.out.write_all_at(&head(layout, sources, has, writer.at, &writer.index), 0)?;
    writer.out.sync_all()?;
    std::fs::rename(tmp, file)
}

/// A pyramid file that is being written: the tiles are appended as they are made, the index is filled in at the end.
struct Writer<'a> {
    layout: &'a Layout,
    out: File,
    pool: rayon::ThreadPool,
    at: u64,
    index: Vec<(u64, u32)>,
}

impl Writer<'_> {
    /// A whole layer: the finest level from its raster, a row of tiles at a time from the north, and the coarser levels
    /// from it. `done` is called after every row of tiles of the finest level.
    fn layer(&mut self, layer: usize, raster: &GeoRaster, done: &mut dyn FnMut()) -> io::Result<()> {
        let (nx, ny) = self.layout.size(0);
        let (d, b) = (360.0 / nx as f64, CELL_BYTES[layer]);
        let mut waiting: [Vec<u8>; LEVELS] = Default::default();
        for ty in (0..self.layout.tiles(0).1).rev() {
            let (south, north) = (ty * self.layout.tile, ((ty + 1) * self.layout.tile).min(ny));
            let mut cells = vec![0u8; (north - south) * nx * b];
            let mut top = north;
            while top > south {
                let bottom = top.saturating_sub(STRIP).max(south);
                let planes = self.pool.install(|| raster.resample(-180.0, d, -90.0 + bottom as f64 * d, d, nx, top - bottom))?;
                let strip = &mut cells[(bottom - south) * nx * b..(top - south) * nx * b];
                self.pool.install(|| strip.par_chunks_mut(nx * b).enumerate().for_each(|(row, out)| store(layer, &planes, row * nx, out)));
                top = bottom;
            }
            self.band(layer, 0, ty, cells, &mut waiting)?;
            done();
        }
        Ok(())
    }

    /// Writes a row of tiles of a level (`cells`: its rows of cells from the south) and hands its cells on to the next
    /// level, whose row of tiles is written when both rows of tiles of this level that make it up have come (they come
    /// from the north; `waiting` holds the northern one meanwhile).
    fn band(&mut self, layer: usize, level: usize, ty: usize, cells: Vec<u8>, waiting: &mut [Vec<u8>; LEVELS]) -> io::Result<()> {
        self.tiles(layer, level, ty, &cells)?;
        if level + 1 < LEVELS {
            let nx = self.layout.size(level).0;
            let mut up = self.pool.install(|| halve(layer, &cells, nx));
            drop(cells);
            up.append(&mut waiting[level + 1]);
            if ty % 2 == 0 {
                self.band(layer, level + 1, ty / 2, up, waiting)?;
            } else {
                waiting[level + 1] = up;
            }
        }
        Ok(())
    }

    /// Compresses the tiles of a row of tiles of a level and appends them to the file.
    fn tiles(&mut self, layer: usize, level: usize, ty: usize, cells: &[u8]) -> io::Result<()> {
        let (nx, t, b) = (self.layout.size(level).0, self.layout.tile, CELL_BYTES[layer]);
        let across = self.layout.tiles(level).0;
        let made: Vec<io::Result<Vec<u8>>> = self.pool.install(|| {
            (0..across)
                .into_par_iter()
                .map(|tx| {
                    let (west, east) = (tx * t, ((tx + 1) * t).min(nx));
                    let mut tile = Vec::with_capacity((east - west) * b * (cells.len() / (nx * b)));
                    for row in cells.chunks_exact(nx * b) {
                        tile.extend_from_slice(&row[west * b..east * b]);
                    }
                    compress(&encode(layer, &tile, east - west))
                })
                .collect()
        });
        let first = (self.layout.first_tile(level) + ty * across) * LAYERS + layer;
        let mut bytes = Vec::new();
        for (tx, tile) in made.into_iter().enumerate() {
            let tile = tile?;
            self.index[first + tx * LAYERS] = (self.at + bytes.len() as u64, tile.len() as u32);
            bytes.extend_from_slice(&tile);
        }
        self.out.write_all_at(&bytes, self.at)?;
        self.at += bytes.len() as u64;
        Ok(())
    }
}

/// The pyramid for the rasters that `geo` has open: the file when it was made from these very rasters, else a new one in
/// its place (`build`: some minutes). `rebuild` makes a new one whatever the file is. When a new one cannot be made, the
/// file of an earlier run is used if it is whole (not when a rebuild was asked for). Who asks while somebody else, in this
/// program or in another, is making the same file waits and gets the file that was made.
pub fn prepare(geo: &Geo, file: &Path, rebuild: bool, progress: &AtomicU32) -> io::Result<(Mid, Origin)> {
    prepare_as(&Layout::STANDARD, geo, file, rebuild, progress)
}

/// `prepare` for a pyramid of the grid `layout`.
pub(crate) fn prepare_as(layout: &Layout, geo: &Geo, file: &Path, rebuild: bool, progress: &AtomicU32) -> io::Result<(Mid, Origin)> {
    let open = || Mid::open_as(file, layout, crate::memcap::bytes() as usize);
    let lock = hold(file);
    let now = Sources::of(geo);
    let mut why = "a rebuild was asked for".to_string();
    let mut old = None;
    if !rebuild {
        match open() {
            Ok(m) if m.sources == now => return Ok((m, Origin::Cached)),
            Ok(m) => {
                why = format!("changed since it was made: {}", now.changed_from(&m.sources).join(", "));
                old = Some(m);
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => why = "no cache yet".to_string(),
            Err(e) => why = format!("the cache cannot be used: {}", e),
        }
    }
    eprintln!("note: building the global map pyramid ({})", why);
    if lock.is_some() {
        sweep(file);
    }
    match build(layout, geo, file, progress).and_then(|_| open()) {
        Ok(m) => Ok((m, Origin::Built(why))),
        Err(e) => match old {
            Some(m) => {
                eprintln!("note: the global map pyramid could not be built ({}), the out of date one is used", e);
                Ok((m, Origin::Kept(e.to_string())))
            }
            None => Err(e),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geo::tests::write_global_raster;
    use crate::geo::{DEM_FILE, MDIM_FILE, THEMIS_DAY_FILE, THEMIS_NIGHT_FILE};
    use crate::overview::Overview;
    use crate::region::Region;
    use crate::util::{hash2, Rng};
    use std::time::{Duration, UNIX_EPOCH};

    /// A pyramid of 480 x 240 cells at its finest level (0.75 degrees a cell) in tiles of 64 x 64: 8 x 4, 4 x 2 and 2 x 1
    /// tiles and one tile, the last of a row and of a column smaller than the others.
    const SMALL: Layout = Layout { nx: 480, tile: 64 };
    /// The same cells in tiles of 16 x 16 (450 at the finest level), for the tests of the store of decoded tiles.
    const FINE: Layout = Layout { nx: 480, tile: 16 };
    const FILES: [&str; LAYERS] = [DEM_FILE, MDIM_FILE, THEMIS_DAY_FILE, THEMIS_NIGHT_FILE];
    /// The columns of the test rasters (half as many rows): 2, 3, 2 and 4 pixels to a cell of the finest level of `SMALL`.
    const WIDTH: [usize; LAYERS] = [960, 1440, 960, 1920];
    const SAMPLES: [usize; LAYERS] = [1, 3, 1, 1];
    /// A budget that keeps every tile of a test pyramid.
    const ROOMY: usize = 1 << 30;

    fn is_shared<T: Send + Sync>() {}

    /// The samples of a test raster of `w` columns for a layer, pixel after pixel from the top: relief with steps, noise
    /// and spikes, or brightness with noise. With `holes` a part of an image and pixels strewn over it are 0 (no data once
    /// the raster says so), and the night mosaic ends at 60 degrees of latitude as the real one does.
    fn pixels(layer: usize, w: usize, seed: u32, holes: bool) -> Vec<i32> {
        let (h, s) = (w / 2, SAMPLES[layer]);
        let mut px = Vec::with_capacity(w * h * s);
        for r in 0..h {
            for c in 0..w {
                let n = hash2(c as i64, r as i64, seed.wrapping_add(layer as u32));
                let (lon, lat) = ((c as f64 + 0.5) / w as f64 * 360.0 - 180.0, 90.0 - (r as f64 + 0.5) / h as f64 * 180.0);
                let hole = holes && layer != ELEVATION && (((40.0..70.0).contains(&lon) && (-20.0..15.0).contains(&lat)) || n % 41 == 0 || (layer == NIGHT && lat.abs() > 60.0));
                for k in 0..s {
                    px.push(if hole {
                        0
                    } else if layer == ELEVATION {
                        let spike = match n % 97 {
                            1 => 9000,
                            2 => -9000,
                            _ => 0,
                        };
                        (4000.0 * (3.0 * lon.to_radians()).sin() * lat.to_radians().cos()) as i32 + (n % 61) as i32 - 30 + spike
                    } else if layer == COLOUR && k == 2 && n % 53 == 1 {
                        // a black band of a pixel that has data
                        0
                    } else {
                        1 + ((c / 7 + r / 5 + 40 * k) as u32 % 120 + (n >> (8 * k)) % 100) as i32
                    });
                }
            }
        }
        px
    }

    /// Marks the value 0 of a raster as "no data" (the GDAL tag that the real mosaics have).
    fn mark_no_data(path: &Path) {
        let mut t = std::fs::read(path).unwrap();
        let ifd = u32::from_le_bytes(t[4..8].try_into().unwrap()) as usize;
        let n = u16::from_le_bytes(t[ifd..ifd + 2].try_into().unwrap()) as usize;
        let entries = t[ifd + 2..ifd + 2 + n * 12].to_vec();
        if t.len() % 2 == 1 {
            t.push(0);
        }
        let new_ifd = t.len() as u32;
        t[4..8].copy_from_slice(&new_ifd.to_le_bytes());
        t.extend_from_slice(&((n + 1) as u16).to_le_bytes());
        t.extend_from_slice(&entries);
        t.extend_from_slice(&42113u16.to_le_bytes());
        t.extend_from_slice(&2u16.to_le_bytes());
        t.extend_from_slice(&2u32.to_le_bytes());
        t.extend_from_slice(b"0\0\0\0");
        t.extend_from_slice(&0u32.to_le_bytes());
        std::fs::write(path, t).unwrap();
    }

    /// A data folder that a test makes and fills with rasters by hand, as a download that is finished later does. Every
    /// raster gets a modification time of its own (seconds after 2017, one more at each one put), so that no test depends
    /// on the clock.
    struct Folder(PathBuf, std::cell::Cell<u64>);

    impl Folder {
        fn new(name: &str) -> Folder {
            let dir = std::env::temp_dir().join(format!("marsrover_mid_{}_{}", std::process::id(), name));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Folder(dir, std::cell::Cell::new(1_500_000_000))
        }

        /// Puts the raster of a layer there: `w` columns of the samples `px`, 0 marked as "no data" when `no_data`.
        fn put(&self, layer: usize, w: usize, px: &[i32], no_data: bool) -> &Folder {
            let bytes: Vec<u8> = if layer == ELEVATION { px.iter().flat_map(|v| (*v as i16).to_le_bytes()).collect() } else { px.iter().map(|v| *v as u8).collect() };
            let file = self.0.join(FILES[layer]);
            write_global_raster(&file, (w, w / 2), if layer == ELEVATION { 16 } else { 8 }, SAMPLES[layer] as u16, &bytes);
            if no_data {
                mark_no_data(&file);
            }
            self.1.set(self.1.get() + 1);
            self.stamp(layer, self.1.get());
            self
        }

        /// Puts the four test rasters of `pixels` for `seed` there and gives their samples.
        fn fill(&self, seed: u32, holes: bool) -> Vec<Vec<i32>> {
            (0..LAYERS)
                .map(|layer| {
                    let px = pixels(layer, WIDTH[layer], seed, holes);
                    self.put(layer, WIDTH[layer], &px, holes && layer != ELEVATION);
                    px
                })
                .collect()
        }

        /// What the modification time of a raster says (seconds after 1970).
        fn stamp(&self, layer: usize, secs: u64) {
            let file = std::fs::OpenOptions::new().write(true).open(self.0.join(FILES[layer])).unwrap();
            file.set_modified(UNIX_EPOCH + Duration::from_secs(secs)).unwrap();
        }

        fn file(&self) -> PathBuf {
            path(&self.0)
        }

        /// A start of the game: the rasters opened afresh, the pyramid file looked at.
        fn start(&self, layout: &Layout, rebuild: bool) -> (Mid, Origin) {
            prepare_as(layout, &Geo::open(&self.0), &self.file(), rebuild, &AtomicU32::new(0)).unwrap()
        }

        /// A pyramid of the rasters that are there, opened with room for all its tiles.
        fn made(&self, layout: &Layout) -> Mid {
            build(layout, &Geo::open(&self.0), &self.file(), &AtomicU32::new(0)).unwrap();
            Mid::open_as(&self.file(), layout, ROOMY).unwrap()
        }

        fn leftovers(&self) -> Vec<String> {
            let mut names: Vec<String> = std::fs::read_dir(self.file().parent().unwrap()).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().to_string()).collect();
            names.retain(|n| n != "mid_v1.bin" && n != "mid_v1.lock");
            names.sort();
            names
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            if !std::thread::panicking() {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
    }

    /// Why a pyramid was made again (the test fails when it came from the file).
    fn rebuilt(origin: Origin) -> String {
        match origin {
            Origin::Built(why) => why,
            other => panic!("the pyramid was not made again: {:?}", other),
        }
    }

    /// All the cells of a layer of a level of a pyramid, row by row from the south.
    fn cells(m: &Mid, layer: usize, level: usize) -> Vec<u8> {
        let (lv, t, b) = (m.levels[level], m.layout.tile, CELL_BYTES[layer]);
        let mut out = vec![0u8; lv.nx * lv.ny * b];
        for ty in 0..lv.ny.div_ceil(t) {
            for tx in 0..lv.across {
                let (w, h) = m.tile_size(level, tx, ty);
                let read = m.with_tile(layer, level, tx, ty, |tile| {
                    assert_eq!(tile.len(), w * h * b);
                    for y in 0..h {
                        let at = ((ty * t + y) * lv.nx + tx * t) * b;
                        out[at..at + w * b].copy_from_slice(&tile[y * w * b..(y + 1) * w * b]);
                    }
                });
                assert!(read.is_some(), "tile {} {} of level {} cannot be read", tx, ty, level);
            }
        }
        out
    }

    fn differing(a: &[u8], b: &[u8]) -> usize {
        a.iter().zip(b).filter(|(x, y)| x != y).count() + a.len().abs_diff(b.len())
    }

    /// What the finest level of `SMALL` must hold of a test raster of `w` columns: in every cell the mean of the pixels
    /// whose centres are in it, of those that have data when the raster marks 0 as none (a pixel lacks data when all its
    /// samples are 0), stored as the global map stores it. Worked out from the samples themselves.
    fn finest(layer: usize, px: &[i32], w: usize, no_data: bool) -> Vec<u8> {
        let (s, (nx, ny)) = (SAMPLES[layer], SMALL.size(0));
        let k = w / nx;
        let mut out = Vec::new();
        for j in 0..ny {
            for i in 0..nx {
                let (mut sum, mut n) = (vec![0.0f64; s], 0);
                for r in (ny - 1 - j) * k..(ny - j) * k {
                    for c in i * k..(i + 1) * k {
                        let pixel = &px[(r * w + c) * s..][..s];
                        if no_data && pixel.iter().all(|v| *v == 0) {
                            continue;
                        }
                        sum.iter_mut().zip(pixel).for_each(|(a, v)| *a += *v as f64);
                        n += 1;
                    }
                }
                for a in sum {
                    let mean = (n > 0).then(|| a / n as f64);
                    if layer == ELEVATION {
                        out.extend_from_slice(&mean.map_or(0, |m| m.round().clamp(-32000.0, 32000.0) as i16).to_le_bytes());
                    } else {
                        out.push(mean.map_or(0, |m| m.round().clamp(1.0, 255.0) as u8));
                    }
                }
            }
        }
        out
    }

    /// The next level from the cells of a level (`nx` in a row), as the rule says it: every cell the mean of 2 x 2 cells,
    /// of those of them that have data, to the nearest whole number (a half to the even one).
    fn coarser(layer: usize, cells: &[u8], nx: usize) -> Vec<u8> {
        let b = CELL_BYTES[layer];
        let ny = cells.len() / (nx * b);
        let mut out = Vec::new();
        for y in 0..ny / 2 {
            for x in 0..nx / 2 {
                let four: Vec<&[u8]> = [(0, 0), (1, 0), (0, 1), (1, 1)].iter().map(|(dx, dy)| &cells[((2 * y + dy) * nx + 2 * x + dx) * b..][..b]).collect();
                if layer == ELEVATION {
                    let sum: f64 = four.iter().map(|c| i16::from_le_bytes([c[0], c[1]]) as f64).sum();
                    out.extend_from_slice(&((sum / 4.0).round_ties_even() as i16).to_le_bytes());
                } else {
                    let data: Vec<&&[u8]> = four.iter().filter(|c| c.iter().any(|v| *v != 0)).collect();
                    for band in 0..b {
                        out.push(if data.is_empty() { 0 } else { (data.iter().map(|c| c[band] as f64).sum::<f64>() / data.len() as f64).round_ties_even() as u8 });
                    }
                }
            }
        }
        out
    }

    /// What `Overview::bilinear` works out, for a grid of `nx` by `ny` cells.
    fn bilinear(get: &dyn Fn(usize) -> f32, nx: usize, ny: usize, lon: f64, lat: f64) -> f32 {
        let d = 360.0 / nx as f64;
        let gx = (lon + 180.0).rem_euclid(360.0) / d - 0.5;
        let gy = ((lat.clamp(-90.0, 90.0) + 90.0) / d - 0.5).clamp(0.0, ny as f64 - 1.0);
        let (x0, y0) = (gx.floor(), gy.floor());
        let (fx, fy) = ((gx - x0) as f32, (gy - y0) as f32);
        let xa = (x0 as i64).rem_euclid(nx as i64) as usize;
        let xb = (xa + 1) % nx;
        let ya = (y0 as usize).min(ny - 1);
        let yb = (ya + 1).min(ny - 1);
        let top = get(ya * nx + xa) * (1.0 - fx) + get(ya * nx + xb) * fx;
        let bot = get(yb * nx + xa) * (1.0 - fx) + get(yb * nx + xb) * fx;
        top * (1.0 - fy) + bot * fy
    }

    #[test]
    fn the_cells_of_a_tile_come_back_from_their_compressed_form() {
        is_shared::<Mid>();
        let mut rng = Rng::new(3);
        for (w, h) in [(1usize, 1usize), (1, 9), (9, 1), (64, 64), (37, 5), (256, 64)] {
            for (layer, b) in CELL_BYTES.into_iter().enumerate() {
                let n = w * h * b;
                // any bytes at all (the extremes among them), smooth ones, and one value everywhere
                let any: Vec<u8> = (0..n).map(|_| rng.below(256) as u8).collect();
                let smooth: Vec<u8> = (0..n).map(|i| ((i / b) % w + (i / b) / w) as u8).collect();
                for cells in [any, smooth, vec![255u8; n], vec![0u8; n]] {
                    let bytes = encode(layer, &cells, w);
                    assert_eq!(bytes.len(), n);
                    let blob = compress(&bytes).unwrap();
                    let back = decode(layer, &zstd::bulk::decompress(&blob, n).unwrap(), w, h).unwrap();
                    assert!(back == cells, "layer {} of a tile of {} by {} cells came back changed", layer, w, h);
                }
            }
        }
        let heights: Vec<u8> = [i16::MIN, i16::MAX, -1, 0, i16::MAX, i16::MIN, 1, -32000, 32000].iter().flat_map(|v| v.to_le_bytes()).collect();
        assert_eq!(decode(ELEVATION, &encode(ELEVATION, &heights, 3), 3, 3).unwrap(), heights);
        // ground that rises evenly takes far less room than its cells do
        let ramp: Vec<u8> = (0..64 * 64).flat_map(|i| (((i % 64) * 37 + (i / 64) * 91) as i16 - 2000).to_le_bytes()).collect();
        assert!(compress(&encode(ELEVATION, &ramp, 64)).unwrap().len() * 10 < compress(&ramp).unwrap().len());
        // bytes that are not those of the tile are refused
        assert!(decode(DAY, &[0; 10], 3, 3).is_none() && decode(ELEVATION, &[0; 9], 3, 3).is_none() && decode(COLOUR, &[0; 26], 3, 3).is_none());
    }

    #[test]
    fn the_finest_level_is_the_box_average_of_the_rasters_as_the_global_map_takes_it() {
        let f = Folder::new("finest");
        let px = f.fill(7, true);
        let geo = Geo::open(&f.0);
        let progress = AtomicU32::new(0);
        build(&SMALL, &geo, &f.file(), &progress).unwrap();
        assert_eq!(progress.load(Ordering::Relaxed), PROGRESS_DONE, "the progress ends where it says it does");
        let m = Mid::open_as(&f.file(), &SMALL, ROOMY).unwrap();
        assert_eq!(*m.sources(), Sources::of(&geo));
        let (nx, ny) = SMALL.size(0);
        let rasters = [geo.dem.as_ref(), geo.mdim.as_ref(), geo.themis_day.as_ref(), geo.themis_night.as_ref()];
        for layer in 0..LAYERS {
            let got = cells(&m, layer, 0);
            // the mean of the pixels of every cell, worked out from the pixels
            let want = finest(layer, &px[layer], WIDTH[layer], layer != ELEVATION);
            assert!(got == want, "layer {}: {} of {} bytes are not the box average of the pixels", layer, differing(&got, &want), want.len());
            // and what one `resample` of the whole grid gives, which is how the global map is made
            let d = 360.0 / nx as f64;
            let planes = rasters[layer].unwrap().resample(-180.0, d, -90.0, d, nx, ny).unwrap();
            let mut whole = vec![0u8; got.len()];
            store(layer, &planes, 0, &mut whole);
            assert!(got == whole, "layer {}: {} bytes differ from one resample of the whole grid", layer, differing(&got, &whole));
        }
        // the layers are not all alike, and the images have cells without data, as the rasters have pixels without
        let (day, night, colour) = (cells(&m, DAY, 0), cells(&m, NIGHT, 0), cells(&m, COLOUR, 0));
        assert!(day.contains(&0) && day.iter().any(|v| *v > 100) && day != night);
        assert!(night[..nx * 30].iter().all(|v| *v == 0), "the night mosaic ends at 60 degrees");
        assert!(colour.chunks_exact(3).any(|c| c == [0, 0, 0]) && colour.chunks_exact(3).all(|c| c == [0, 0, 0] || c.iter().all(|v| *v > 0)), "a colour is all 0 without data and has no 0 with it");
    }

    #[test]
    fn each_coarser_level_is_the_mean_of_2_x_2_cells_of_those_that_have_data() {
        let heights = |v: [i16; 4]| -> Vec<u8> { v.iter().flat_map(|m| m.to_le_bytes()).collect() };
        // 101 / 4, -103 / 4, -102 / 4, 2 / 4 and 6 / 4 metres, to the nearest metre (a half to the even one)
        assert_eq!(halve(ELEVATION, &heights([10, 20, 30, 41]), 2), 25i16.to_le_bytes());
        assert_eq!(halve(ELEVATION, &heights([-10, -20, -30, -43]), 2), (-26i16).to_le_bytes());
        assert_eq!(halve(ELEVATION, &heights([-10, -20, -30, -42]), 2), (-26i16).to_le_bytes());
        assert_eq!(halve(ELEVATION, &heights([-10, -20, -30, -38]), 2), (-24i16).to_le_bytes());
        assert_eq!(halve(ELEVATION, &heights([0, 0, 0, 2]), 2), 0i16.to_le_bytes());
        assert_eq!(halve(ELEVATION, &heights([0, 0, 0, 6]), 2), 2i16.to_le_bytes());
        assert_eq!(halve(ELEVATION, &heights([i16::MAX, i16::MAX, i16::MAX, i16::MAX]), 2), i16::MAX.to_le_bytes());
        assert_eq!(halve(ELEVATION, &heights([i16::MIN, i16::MIN, i16::MIN, i16::MIN]), 2), i16::MIN.to_le_bytes());
        // an infrared value is the mean of the values that are there, and is missing only when all four are
        assert_eq!(halve(DAY, &[1, 2, 3, 4], 2), [2]);
        assert_eq!(halve(DAY, &[1, 2, 3, 5], 2), [3]);
        assert_eq!(halve(DAY, &[0, 10, 21, 0], 2), [16]);
        assert_eq!(halve(DAY, &[0, 10, 19, 0], 2), [14]);
        assert_eq!(halve(NIGHT, &[0, 0, 0, 7], 2), [7]);
        assert_eq!(halve(NIGHT, &[0, 0, 0, 0], 2), [0]);
        assert_eq!(halve(DAY, &[255, 255, 0, 254], 2), [255]);
        // a colour of three zeros has no data; a black band of a colour that has data is a value
        assert_eq!(halve(COLOUR, &[0, 0, 0, 10, 20, 30, 20, 40, 61, 0, 0, 0], 2), [15, 30, 46]);
        assert_eq!(halve(COLOUR, &[10, 20, 0, 10, 20, 0, 10, 20, 40, 0, 0, 0], 2), [10, 20, 13]);
        assert_eq!(halve(COLOUR, &[0; 12], 2), [0, 0, 0]);
        // two rows of four cells give two cells, the western pair first
        assert_eq!(halve(DAY, &[10, 20, 100, 0, 30, 40, 0, 0], 4), [25, 100]);

        // a whole pyramid: every level is that of the one below, in every layer
        let f = Folder::new("coarser");
        f.fill(5, true);
        let m = f.made(&SMALL);
        for (layer, b) in CELL_BYTES.into_iter().enumerate() {
            let mut partly = 0;
            for level in 1..LEVELS {
                let (below, got) = (cells(&m, layer, level - 1), cells(&m, layer, level));
                let nx = SMALL.size(level - 1).0;
                let want = coarser(layer, &below, nx);
                assert!(got == want, "layer {} level {}: {} of {} bytes are not the mean of the four cells below", layer, level, differing(&got, &want), want.len());
                // cells whose four have data only in part are among them, and cells without any
                partly += (0..got.len() / b).filter(|i| {
                    let (x, y) = (i % (nx / 2), i / (nx / 2));
                    let empty = [(0, 0), (1, 0), (0, 1), (1, 1)].iter().filter(|(dx, dy)| below[((2 * y + dy) * nx + 2 * x + dx) * b..][..b].iter().all(|v| *v == 0)).count();
                    (1..4).contains(&empty)
                }).count();
                if layer != ELEVATION {
                    assert!(got.chunks_exact(b).any(|c| c.iter().all(|v| *v == 0)), "layer {} level {} has no cell without data", layer, level);
                }
            }
            assert!(layer == ELEVATION || partly > 50, "layer {}: {} cells of four with data in part", layer, partly);
        }
    }

    #[test]
    fn sampling_gives_what_the_global_map_gives_for_the_same_cells() {
        // a pyramid whose finest level has the cells of the global map (1/8 degree), and the global map of those cells
        let as_overview = Layout { nx: crate::overview::NX, tile: 256 };
        let f = Folder::new("as_overview");
        for layer in [ELEVATION, COLOUR, DAY] {
            f.put(layer, 720, &pixels(layer, 720, 3, true), layer != ELEVATION);
        }
        let m = f.made(&as_overview);
        let dem: Vec<i16> = cells(&m, ELEVATION, 0).chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect();
        let o = Overview::from_parts(dem, Some(cells(&m, COLOUR, 0)), Some(cells(&m, DAY, 0)), None);
        assert!(o.day.as_ref().unwrap().contains(&0), "the infrared layer has cells without data");
        let mut rng = Rng::new(11);
        // anywhere, also beyond one turn and beyond the poles; where four tiles meet (cell 256 is at -148 degrees, row 256 at
        // -58); on the antimeridian and at the poles
        let mut places: Vec<(f64, f64)> = (0..20_000).map(|_| (rng.range(-400.0, 400.0), rng.range(-95.0, 95.0))).collect();
        places.extend((0..2000).map(|_| (-148.0 + rng.range(-0.3, 0.3), -58.0 + rng.range(-0.3, 0.3))));
        places.extend((0..2000).map(|_| (180.0 + rng.range(-0.3, 0.3), [-90.0, -58.0, 0.0, 90.0][rng.below(4) as usize] + rng.range(-0.3, 0.3))));
        places.extend([(180.0, 0.0), (-180.0, 0.0), (179.9999, 10.0), (-179.9999, 10.0), (540.0, -30.0), (-900.0, 30.0), (0.0, 90.0), (0.0, -90.0), (33.0, 91.0), (33.0, -91.0), (-0.0625, 0.0625), (0.0, 0.0)]);
        let mut without = 0;
        for (lon, lat) in places {
            assert_eq!(m.elevation(0, lon, lat).to_bits(), o.elevation(lon, lat).to_bits(), "elevation at {} {}", lon, lat);
            assert_eq!(m.slope_deg(0, lon, lat).to_bits(), o.slope_deg(lon, lat).to_bits(), "slope at {} {}", lon, lat);
            assert_eq!(m.colour(0, lon, lat), o.colour(lon, lat), "colour at {} {}", lon, lat);
            let day = m.infrared(0, false, lon, lat);
            assert_eq!(day, o.infrared(false, lon, lat), "infrared at {} {}", lon, lat);
            without += day.is_none() as usize;
            assert_eq!(m.infrared(0, true, lon, lat), None, "there is no night mosaic");
        }
        assert!(without > 300, "{} places without infrared data", without);
        // a place that is not a number gives no number, and no panic
        assert!(m.elevation(0, f64::NAN, 0.0).is_nan() && m.elevation(0, 0.0, f64::NAN).is_nan() && m.elevation(0, f64::INFINITY, 0.0).is_nan());
        assert!(m.slope_deg(0, f64::NAN, 0.0).is_nan());
        let _ = (m.colour(0, f64::NAN, f64::NAN), m.infrared(0, false, f64::NEG_INFINITY, f64::NAN));
    }

    #[test]
    fn every_level_interpolates_wraps_round_the_antimeridian_and_ends_at_the_poles() {
        let f = Folder::new("levels");
        f.fill(5, true);
        let m = f.made(&SMALL);
        let mut rng = Rng::new(8);
        let mut places: Vec<(f64, f64)> = (0..4000).map(|_| (rng.range(-200.0, 200.0), rng.range(-92.0, 92.0))).collect();
        places.extend([(180.0, 0.0), (-180.0, 3.0), (179.99, 10.0), (-179.99, 10.0), (0.0, 90.0), (0.0, -90.0), (12.0, 6.0), (-36.0, 6.0)]);
        for level in 0..LEVELS {
            let (nx, ny) = SMALL.size(level);
            let layers: Vec<Vec<u8>> = (0..LAYERS).map(|layer| cells(&m, layer, level)).collect();
            let metres = |i: usize| i16::from_le_bytes([layers[ELEVATION][2 * i], layers[ELEVATION][2 * i + 1]]) as f32;
            for &(lon, lat) in &places {
                assert_eq!(m.elevation(level, lon, lat).to_bits(), bilinear(&metres, nx, ny, lon, lat).to_bits(), "level {} at {} {}", level, lon, lat);
                let rgb = m.colour(level, lon, lat).unwrap();
                for (band, sample) in rgb.iter().enumerate() {
                    assert_eq!(sample.to_bits(), bilinear(&|i| layers[COLOUR][3 * i + band] as f32, nx, ny, lon, lat).to_bits(), "level {} band {} at {} {}", level, band, lon, lat);
                }
                for (night, layer) in [(false, DAY), (true, NIGHT)] {
                    // the cell the place is in says whether there is data
                    let d = 360.0 / nx as f64;
                    let x = (((lon + 180.0).rem_euclid(360.0) / d - 0.5).round() as i64).rem_euclid(nx as i64) as usize;
                    let y = ((((lat.clamp(-90.0, 90.0) + 90.0) / d - 0.5).clamp(0.0, ny as f64 - 1.0)).round() as usize).min(ny - 1);
                    let want = (layers[layer][y * nx + x] != 0).then(|| bilinear(&|i| layers[layer][i] as f32, nx, ny, lon, lat));
                    assert_eq!(m.infrared(level, night, lon, lat).map(f32::to_bits), want.map(f32::to_bits), "level {} night {} at {} {}", level, night, lon, lat);
                }
            }
        }
        // the coarsest level has 60 x 30 cells of 6 degrees: on the antimeridian a value is half the last cell of its row and
        // half the first one, whichever way the longitude is written; beyond the middle of the last row it is that row's
        let top = cells(&m, ELEVATION, 3);
        let metres = |x: usize, y: usize| i16::from_le_bytes([top[2 * (y * 60 + x)], top[2 * (y * 60 + x) + 1]]) as f32;
        for row in [0, 7, 29] {
            let lat = -90.0 + (row as f64 + 0.5) * 6.0;
            let seam = 0.5 * (metres(59, row) + metres(0, row));
            assert!(metres(59, row) != metres(0, row));
            for lon in [180.0, -180.0, 540.0] {
                assert_eq!(m.elevation(3, lon, lat), seam, "row {} at {}", row, lon);
            }
            assert_eq!(m.elevation(3, 177.0, lat), metres(59, row));
            assert_eq!(m.elevation(3, -177.0, lat), metres(0, row));
        }
        for lat in [87.0, 89.0, 90.0, 95.0] {
            assert_eq!(m.elevation(3, 3.0, lat), metres(30, 29), "latitude {}", lat);
            assert_eq!(m.elevation(3, 3.0, -lat), metres(30, 0), "latitude {}", -lat);
        }
        // a level past the coarsest is the coarsest
        assert_eq!(m.elevation(7, 33.0, 12.0), m.elevation(3, 33.0, 12.0));
        assert_eq!(m.colour(7, 33.0, 12.0), m.colour(3, 33.0, 12.0));
    }

    #[test]
    fn a_pyramid_is_used_while_its_rasters_are_the_ones_that_are_here_and_made_again_when_they_are_not() {
        let f = Folder::new("stale");
        f.put(ELEVATION, WIDTH[ELEVATION], &pixels(ELEVATION, WIDTH[ELEVATION], 1, false), false);
        let (first, origin) = f.start(&SMALL, false);
        assert_eq!(rebuilt(origin), "no cache yet");
        assert!(first.colour(0, 10.0, 10.0).is_none() && first.infrared(0, false, 10.0, 10.0).is_none() && first.infrared(0, true, 10.0, 10.0).is_none());
        let heights = cells(&first, ELEVATION, 0);
        let bytes = std::fs::read(f.file()).unwrap();
        let (again, origin) = f.start(&SMALL, false);
        assert_eq!(origin, Origin::Cached, "nothing changed: the file is used");
        assert_eq!(std::fs::read(f.file()).unwrap(), bytes, "and it is not written again");
        assert!(cells(&again, ELEVATION, 0) == heights);
        assert_eq!(*again.sources(), Sources::of(&Geo::open(&f.0)));

        // the colour and infrared mosaics are installed later and the game is started again, with nothing deleted by hand
        for layer in [COLOUR, DAY, NIGHT] {
            f.put(layer, WIDTH[layer], &pixels(layer, WIDTH[layer], 1, false), false);
        }
        let (second, origin) = f.start(&SMALL, false);
        let why = rebuilt(origin);
        assert!(why.contains("colour") && why.contains("infrared day") && why.contains("infrared night") && !why.contains("elevation"), "{}", why);
        assert!(second.colour(0, 10.0, 10.0).is_some() && second.infrared(0, false, 10.0, 10.0).is_some() && second.infrared(0, true, 10.0, 10.0).is_some());
        assert!(cells(&second, ELEVATION, 0) == heights);
        assert_eq!(f.start(&SMALL, false).1, Origin::Cached);

        // another elevation raster of the very same size, a second later: only the modification time and the pixels say so
        f.put(ELEVATION, WIDTH[ELEVATION], &pixels(ELEVATION, WIDTH[ELEVATION], 2, false), false);
        let (third, origin) = f.start(&SMALL, false);
        let why = rebuilt(origin);
        assert!(why.contains("elevation") && !why.contains("colour") && !why.contains("infrared"), "{}", why);
        assert!(cells(&third, ELEVATION, 0) != heights, "the new raster is in the pyramid");
        assert!(cells(&third, COLOUR, 0) == cells(&second, COLOUR, 0));
        assert_eq!(f.start(&SMALL, false).1, Origin::Cached);
        // the same pixels copied again (a new modification time) count as replaced too
        f.stamp(DAY, 1_600_000_500);
        assert!(rebuilt(f.start(&SMALL, false).1).contains("infrared day"));
        // a raster that is gone takes its layer with it
        std::fs::remove_file(f.0.join(MDIM_FILE)).unwrap();
        let (fourth, origin) = f.start(&SMALL, false);
        assert!(rebuilt(origin).contains("colour") && fourth.colour(0, 10.0, 10.0).is_none() && fourth.infrared(0, false, 10.0, 10.0).is_some());
        assert_eq!(f.start(&SMALL, false).1, Origin::Cached);
        // a rebuild that is asked for when the file is current
        assert!(rebuilt(f.start(&SMALL, true).1).contains("rebuild"));
        assert_eq!(f.start(&SMALL, false).1, Origin::Cached);
        assert!(f.leftovers().is_empty(), "{:?}", f.leftovers());
    }

    #[test]
    fn a_file_that_is_cut_short_or_changed_is_refused_and_a_tile_that_cannot_be_read_gives_no_value() {
        let f = Folder::new("damaged");
        f.fill(3, false);
        f.start(&SMALL, false);
        let good = std::fs::read(f.file()).unwrap();
        let open = |bytes: &[u8]| {
            std::fs::write(f.file(), bytes).unwrap();
            Mid::open_as(&f.file(), &SMALL, ROOMY)
        };
        assert!(open(&good).is_ok());
        // cut short: nothing at all, a part of the header, the header, the index without its end and with it, all but the last
        // byte; and a byte too many
        let index_end = HEADER + SMALL.first_tile(LEVELS) * LAYERS * ENTRY + 4;
        for len in [0, 50, HEADER, index_end - 1, index_end, good.len() - 1] {
            let e = open(&good[..len]).err().unwrap_or_else(|| panic!("{} bytes of {} were taken for a pyramid", len, good.len()));
            assert_eq!(e.kind(), io::ErrorKind::InvalidData, "{} bytes: {}", len, e);
        }
        assert!(open(&[&good[..], &[0u8][..]].concat()).is_err(), "a byte too many");
        // a byte of the magic, of the record of the rasters, of the grid, of the layers, of the length, of the index, of its check
        let grid = 8 + Sources::BYTES;
        for at in [0, 20, grid, grid + 5, grid + 8, grid + 10, HEADER - 3, HEADER + 5, HEADER + 1000, index_end - 2] {
            let mut bytes = good.clone();
            bytes[at] ^= 0x55;
            let e = open(&bytes).err().unwrap_or_else(|| panic!("byte {} was changed and the file was taken for a pyramid", at));
            assert_eq!(e.kind(), io::ErrorKind::InvalidData, "byte {}: {}", at, e);
        }
        assert!(open(b"not a pyramid").is_err());
        // a file of another grid is not the pyramid that is asked for
        assert!(open(&good).is_ok());
        assert!(Mid::open_as(&f.file(), &FINE, ROOMY).is_err_and(|e| e.to_string().contains("another grid")));
        assert!(Mid::open(&f.file()).is_err_and(|e| e.to_string().contains("another grid")));
        assert!(Mid::open_as(&f.0.join("nothing"), &SMALL, ROOMY).is_err_and(|e| e.kind() == io::ErrorKind::NotFound));

        // a start of the game makes a file that cannot be used again: the same rasters give the same file
        std::fs::write(f.file(), &good[..good.len() / 2]).unwrap();
        let (m, origin) = f.start(&SMALL, false);
        assert!(rebuilt(origin).contains("cannot be used"));
        assert!(std::fs::read(f.file()).unwrap() == good);
        assert!(f.leftovers().is_empty(), "{:?}", f.leftovers());

        assert!(m.verify());
        // a byte of a tile is changed (the elevation of the tile 2, 1 of the finest level: longitudes -84 to -36, latitudes
        // -42 to 6): the file opens, what that tile holds is not a number, and the rest is as it was
        let unit = (m.levels[0].first + m.levels[0].across + 2) * LAYERS;
        let inside = (-60.0, -20.0);
        let before = (m.elevation(0, inside.0, inside.1), m.elevation(0, -60.0, 30.0), m.elevation(1, inside.0, inside.1), m.colour(0, inside.0, inside.1));
        assert!(before.0.is_finite() && before.3.is_some());
        let mut bytes = good.clone();
        bytes[(m.index[unit].0 + m.index[unit].1 as u64 / 2) as usize] ^= 0x10;
        let m = open(&bytes).unwrap_or_else(|e| panic!("the header and the index are whole: {}", e));
        for _ in 0..3 {
            assert!(m.elevation(0, inside.0, inside.1).is_nan() && m.slope_deg(0, inside.0, inside.1).is_nan());
        }
        assert_eq!(m.decoded.load(Ordering::Relaxed), 1, "a tile that cannot be read is not read again at every lookup");
        assert_eq!((m.elevation(0, -60.0, 30.0), m.elevation(1, inside.0, inside.1), m.colour(0, inside.0, inside.1)), (before.1, before.2, before.3));
        assert!(!m.verify());
        // across the edge of the tile the four cells are not all there
        assert!(m.elevation(0, -36.0, -20.0).is_nan() && m.elevation(0, -35.0, -20.0).is_finite());
        // the same for a layer whose lookups say `None`
        let mut bytes = good.clone();
        bytes[(m.index[unit + COLOUR].0 + 9) as usize] ^= 0x10;
        let m = open(&bytes).unwrap();
        assert!(m.colour(0, inside.0, inside.1).is_none() && m.colour(0, -60.0, 30.0).is_some() && m.elevation(0, inside.0, inside.1) == before.0);
        // tiles that are gone altogether (zeros in their place)
        let mut bytes = good.clone();
        bytes[index_end..].fill(0);
        let m = open(&bytes).unwrap();
        assert!(m.elevation(2, 0.0, 0.0).is_nan() && m.colour(3, 0.0, 0.0).is_none() && m.infrared(0, false, 0.0, 0.0).is_none() && m.infrared(1, true, 0.0, 0.0).is_none());
    }

    #[test]
    fn a_pyramid_is_replaced_whole_and_the_file_that_was_there_is_never_touched() {
        let f = Folder::new("atomic");
        f.fill(1, false);
        let before: Vec<Vec<u8>> = {
            let (m, _) = f.start(&FINE, false);
            (0..LAYERS).map(|layer| cells(&m, layer, 0)).collect()
        };
        // somebody has the pyramid open and has read nothing of it yet when the next one is put in its place: what that
        // reader gets is the pyramid it opened, and the file at the name is the new one, whole
        let reader = Mid::open_as(&f.file(), &FINE, ROOMY).unwrap();
        f.put(ELEVATION, WIDTH[ELEVATION], &pixels(ELEVATION, WIDTH[ELEVATION], 2, false), false);
        let (new, origin) = f.start(&FINE, false);
        assert!(rebuilt(origin).contains("elevation"));
        for (layer, was) in before.iter().enumerate() {
            assert!(cells(&reader, layer, 0) == *was, "layer {}: the file that a reader had open was changed while it was replaced", layer);
        }
        assert!(cells(&new, ELEVATION, 0) != before[ELEVATION] && cells(&new, DAY, 0) == before[DAY]);
        assert!(f.leftovers().is_empty(), "{:?}", f.leftovers());
    }

    #[test]
    fn a_build_that_fails_leaves_the_pyramid_of_before_in_place_and_in_use() {
        let f = Folder::new("failing");
        f.fill(1, false);
        let day = {
            let (m, _) = f.start(&SMALL, false);
            cells(&m, DAY, 0)
        };
        let bytes = std::fs::read(f.file()).unwrap();
        // the infrared raster is cut short while the game has it open: it differs from what the pyramid was made from, and it
        // cannot be read through
        let geo = Geo::open(&f.0);
        let raster = f.0.join(THEMIS_DAY_FILE);
        let size = std::fs::metadata(&raster).unwrap().len();
        std::fs::OpenOptions::new().write(true).open(&raster).unwrap().set_len(size / 2).unwrap();
        let (kept, origin) = prepare_as(&SMALL, &geo, &f.file(), false, &AtomicU32::new(0)).unwrap();
        assert!(matches!(origin, Origin::Kept(_)), "{:?}", origin);
        assert!(cells(&kept, DAY, 0) == day, "the pyramid of the earlier run is what the game gets");
        assert!(std::fs::read(f.file()).unwrap() == bytes, "the file is as it was");
        assert!(f.leftovers().is_empty(), "{:?}", f.leftovers());
        // a rebuild that was asked for is an error, not the old pyramid in its place; the file is still as it was
        assert!(prepare_as(&SMALL, &geo, &f.file(), true, &AtomicU32::new(0)).is_err());
        assert!(std::fs::read(f.file()).unwrap() == bytes);
        assert!(f.leftovers().is_empty(), "{:?}", f.leftovers());
        // no file to fall back on: an error as well, and nothing is left where the file would be
        std::fs::remove_file(f.file()).unwrap();
        assert!(prepare_as(&SMALL, &geo, &f.file(), false, &AtomicU32::new(0)).is_err());
        assert!(!f.file().exists() && f.leftovers().is_empty(), "{:?}", f.leftovers());
        // without an elevation model there is no pyramid
        let bare = Folder::new("bare");
        assert!(build(&SMALL, &Geo::open(&bare.0), &bare.file(), &AtomicU32::new(0)).is_err_and(|e| e.kind() == io::ErrorKind::NotFound));
        assert!(!bare.file().parent().unwrap().exists());
    }

    #[test]
    fn a_pyramid_is_made_once_whoever_asks_for_it_meanwhile_and_what_a_stopped_build_left_is_removed() {
        let f = Folder::new("once");
        f.fill(4, false);
        let dir = f.file().parent().unwrap().to_path_buf();
        std::fs::create_dir_all(&dir).unwrap();
        // a build that was stopped left its file behind; the other files of the folder are not the pyramid's
        for name in ["mid_v1.999-0.tmp", "overview_v1.7-0.tmp", "mid_v1x.1-0.tmp"] {
            std::fs::write(dir.join(name), "left behind").unwrap();
        }
        // four starts at once: one makes the pyramid, the others wait for it and use what it made
        let (data, file) = (f.0.clone(), f.file());
        let start = || prepare_as(&SMALL, &Geo::open(&data), &file, false, &AtomicU32::new(0)).unwrap().1;
        let origins: Vec<Origin> = std::thread::scope(|s| {
            let starts: Vec<_> = (0..4).map(|_| s.spawn(start)).collect();
            starts.into_iter().map(|start| start.join().unwrap()).collect()
        });
        assert_eq!(origins.iter().filter(|o| matches!(o, Origin::Built(_))).count(), 1, "{:?}", origins);
        assert_eq!(origins.iter().filter(|o| **o == Origin::Cached).count(), 3, "{:?}", origins);
        assert_eq!(f.leftovers(), ["mid_v1x.1-0.tmp", "overview_v1.7-0.tmp"]);
        // somebody else has the lock (another program that is making the pyramid): a start waits for it
        let other = hold(&file).expect("the lock of the pyramid");
        let waited = AtomicBool::new(false);
        std::thread::scope(|s| {
            let waiting = s.spawn(|| (start(), waited.load(Ordering::Relaxed)));
            std::thread::sleep(Duration::from_millis(300));
            assert!(!waiting.is_finished(), "a start did not wait for the lock");
            waited.store(true, Ordering::Relaxed);
            drop(other);
            assert_eq!(waiting.join().unwrap(), (Origin::Cached, true));
        });
    }

    #[test]
    fn lookups_from_sixteen_threads_at_once_agree_with_those_of_one() {
        let f = Folder::new("threads");
        f.fill(9, true);
        let alone = f.made(&FINE);
        // room for a few of the tiles only: the threads decode and let go all the time
        let budget = 24_000;
        let m = Mid::open_as(&f.file(), &FINE, budget).unwrap();
        let mut rng = Rng::new(4);
        let mut places: Vec<(usize, f64, f64)> = (0..1200).map(|_| (rng.below(LEVELS as u32) as usize, rng.range(-180.0, 180.0), rng.range(-90.0, 90.0))).collect();
        // Include known holes in every level instead of relying on the random sample to hit this small rectangle.
        places.extend((0..40).map(|k| (k % LEVELS, 50.0 + (k % 10) as f64, 0.0)));
        let look = |m: &Mid, (level, lon, lat): (usize, f64, f64)| {
            (m.elevation(level, lon, lat).to_bits(), m.colour(level, lon, lat).map(|c| c.map(f32::to_bits)), m.infrared(level, false, lon, lat).map(f32::to_bits), m.infrared(level, true, lon, lat).map(f32::to_bits), m.slope_deg(level, lon, lat).to_bits())
        };
        let want: Vec<_> = places.iter().map(|p| look(&alone, *p)).collect();
        assert!(want.iter().filter(|w| w.2.is_none()).count() > 20 && want.iter().filter(|w| w.3.is_some()).count() > 20);
        std::thread::scope(|s| {
            for t in 0..16 {
                let (m, places, want, look) = (&m, &places, &want, &look);
                s.spawn(move || {
                    for k in 0..places.len() {
                        let i = (k * 7 + t * 191) % places.len();
                        assert!(look(m, places[i]) == want[i], "thread {} at place {}", t, i);
                    }
                });
            }
        });
        assert!(m.held().0 <= budget, "{} bytes are kept, the budget is {}", m.held().0, budget);
        assert!(m.decoded.load(Ordering::Relaxed) > 2000, "the tiles were decoded {} times", m.decoded.load(Ordering::Relaxed));
    }

    impl Mid {
        /// The bytes that the store counts and the tiles it has.
        fn held(&self) -> (usize, usize) {
            let store = self.store.lock().unwrap();
            assert_eq!(store.bytes, store.tiles.values().map(|t| t.bytes).sum::<usize>());
            (store.bytes, store.tiles.len())
        }

        fn holds(&self, unit: usize) -> bool {
            self.store.lock().unwrap().tiles.contains_key(&(unit as u32))
        }
    }

    #[test]
    fn the_decoded_tiles_stay_within_their_budget_and_those_asked_for_longest_ago_go_first() {
        let f = Folder::new("budget");
        f.fill(2, true);
        let all = f.made(&FINE);
        // room for three tiles of elevation (16 x 16 cells of 2 bytes each) and a half
        let one = 16 * 16 * 2 + HELD;
        let m = Mid::open_as(&f.file(), &FINE, 3 * one + one / 2).unwrap();
        let unit = |tx: usize| (m.levels[0].first + tx) * LAYERS;
        let ask = |tx: usize| m.fetch(unit(tx) as u32, ELEVATION, (16, 16)).is_some();
        assert!(ask(0) && ask(1) && ask(2));
        assert_eq!(m.held(), (3 * one, 3));
        // the first is asked for again, then a fourth: the second, which was asked for longest ago, goes
        assert!(ask(0) && ask(3));
        assert_eq!(m.held(), (3 * one, 3));
        assert!(m.holds(unit(0)) && !m.holds(unit(1)) && m.holds(unit(2)) && m.holds(unit(3)));
        assert_eq!(m.decoded.load(Ordering::Relaxed), 4);
        // it is decoded again when it is asked for, and the third goes
        assert!(ask(1));
        assert_eq!(m.decoded.load(Ordering::Relaxed), 5);
        assert!(m.holds(unit(0)) && m.holds(unit(1)) && !m.holds(unit(2)) && m.holds(unit(3)));
        // one that is in the store is not decoded again
        assert!(ask(3) && ask(0));
        assert_eq!((m.decoded.load(Ordering::Relaxed), m.asked.load(Ordering::Relaxed)), (5, 8));

        // a look at the whole planet in every level and layer never keeps more, and sees what a roomy store shows
        let budget = 6000;
        let m = Mid::open_as(&f.file(), &FINE, budget).unwrap();
        let mut most = 0;
        for level in 0..LEVELS {
            let (nx, ny) = FINE.size(level);
            for j in (0..ny).step_by(3) {
                for i in (0..nx).step_by(5) {
                    let (lon, lat) = (-180.0 + (i as f64 + 0.3) * 360.0 / nx as f64, -90.0 + (j as f64 + 0.3) * 360.0 / nx as f64);
                    assert_eq!(m.elevation(level, lon, lat).to_bits(), all.elevation(level, lon, lat).to_bits());
                    assert_eq!((m.colour(level, lon, lat), m.infrared(level, false, lon, lat), m.infrared(level, true, lon, lat)), (all.colour(level, lon, lat), all.infrared(level, false, lon, lat), all.infrared(level, true, lon, lat)));
                    most = most.max(m.held().0);
                }
            }
        }
        assert!(most <= budget && most > budget - 1000, "the store kept up to {} bytes, its budget is {}", most, budget);
        assert!(all.held().1 > 400, "a roomy store keeps what it decoded: {} tiles", all.held().1);
    }

    #[test]
    fn a_lookup_in_the_tile_of_the_one_before_asks_nobody() {
        let f = Folder::new("recent");
        f.fill(6, false);
        let m = f.made(&SMALL);
        let asked = || m.asked.load(Ordering::Relaxed);
        let mut rng = Rng::new(1);
        // inside the tile 2, 1 of the finest level (longitudes -84 to -36, latitudes -42 to 6)
        assert!(m.elevation(0, -60.0, -20.0).is_finite());
        assert_eq!(asked(), 1);
        for _ in 0..1000 {
            assert!(m.elevation(0, rng.range(-83.0, -37.0), rng.range(-41.0, 5.0)).is_finite());
        }
        assert_eq!(asked(), 1, "a lookup in the tile of the one before went to the store that the threads share");
        // round the corner where four tiles meet all four stay with the thread
        for _ in 0..500 {
            m.elevation(0, rng.range(-36.5, -35.5), rng.range(5.5, 6.5));
        }
        let four = asked();
        assert!((2..=4).contains(&four), "{}", four);
        for _ in 0..500 {
            m.elevation(0, rng.range(-36.5, -35.5), rng.range(5.5, 6.5));
        }
        assert_eq!(asked(), four);
        // the layers do not push each other out, nor does another level's tile at once
        for _ in 0..50 {
            let _ = (m.elevation(0, -60.0, -20.0), m.colour(0, -60.0, -20.0), m.infrared(0, false, -60.0, -20.0), m.infrared(0, true, -60.0, -20.0), m.elevation(1, -60.0, -20.0));
        }
        assert_eq!(asked(), four + 4);
        // another thread has nothing yet: it asks the store, which has the tile decoded
        let decoded = m.decoded.load(Ordering::Relaxed);
        std::thread::scope(|s| {
            s.spawn(|| {
                for _ in 0..10 {
                    assert!(m.elevation(0, -60.0, -20.0).is_finite());
                }
            });
        });
        assert_eq!((asked(), m.decoded.load(Ordering::Relaxed)), (four + 5, decoded));
        // a second pyramid's tiles are its own
        let other = Mid::open_as(&f.file(), &SMALL, ROOMY).unwrap();
        assert_eq!(other.elevation(0, -60.0, -20.0), m.elevation(0, -60.0, -20.0));
        assert_eq!((other.asked.load(Ordering::Relaxed), asked()), (1, four + 5));
    }

    #[test]
    fn a_footprint_gets_the_coarsest_level_whose_cells_are_no_larger() {
        let cell: Vec<f64> = (0..LEVELS).map(Mid::pixel_m).collect();
        assert!((cell[0] - 411.63).abs() < 0.01 && (cell[3] - 3293.04).abs() < 0.01, "{:?}", cell);
        assert!((1..LEVELS).all(|level| cell[level] == 2.0 * cell[level - 1]));
        assert_eq!(Mid::pixel_m(9), cell[3]);
        for (fp_m, level) in [(0.01, 0), (100.0, 0), (411.0, 0), (412.0, 0), (823.0, 0), (824.0, 1), (1646.0, 1), (1647.0, 2), (3293.0, 2), (3294.0, 3), (7400.0, 3), (1e9, 3), (f64::INFINITY, 3), (f64::NAN, 0), (-5.0, 0)] {
            assert_eq!(Mid::level_for(fp_m), level, "{} m", fp_m);
        }
        for (level, size) in cell.iter().enumerate() {
            assert_eq!(Mid::level_for(*size), level);
            assert_eq!(Mid::level_for(size * 0.999), level.saturating_sub(1));
        }
        // the grid of the game
        assert_eq!((0..LEVELS).map(|level| Layout::STANDARD.size(level)).collect::<Vec<_>>(), [(51840, 25920), (25920, 12960), (12960, 6480), (6480, 3240)]);
        assert_eq!((0..LEVELS).map(|level| Layout::STANDARD.tiles(level)).collect::<Vec<_>>(), [(203, 102), (102, 51), (51, 26), (26, 13)]);
        assert_eq!(Layout::STANDARD.first_tile(LEVELS), 27_572);
        assert!(Layout::STANDARD.sound() && SMALL.sound() && FINE.sound());
        assert!(!Layout { nx: 360, tile: 64 }.sound() && !Layout { nx: 480, tile: 48 }.sound() && !Layout { nx: 480, tile: 1 }.sound());
        assert_eq!(path(Path::new("data")), Path::new("data/overview/mid_v1.bin"));
    }

    /// The data folder of the tests on the real data: `$MARS_DATA`, else `data` in the project.
    fn real_data() -> PathBuf {
        std::env::var_os("MARS_DATA").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("data"))
    }

    /// The cells of a square of `n` by `n` cells of a layer of a level from the cell (x0, y0) on (round the planet).
    fn square(m: &Mid, layer: usize, level: usize, x0: usize, y0: usize, n: usize) -> Vec<u8> {
        let (lv, t, b) = (m.levels[level], m.layout.tile, CELL_BYTES[layer]);
        let mut out = Vec::with_capacity(n * n * b);
        for y in y0..y0 + n {
            for x in (x0..x0 + n).map(|x| x % lv.nx) {
                let (tx, ty) = (x / t, y / t);
                let w = m.tile_size(level, tx, ty).0;
                let at = ((y - ty * t) * w + (x - tx * t)) * b;
                let read = m.with_tile(layer, level, tx, ty, |tile| out.extend_from_slice(&tile[at..at + b]));
                assert!(read.is_some(), "tile {} {} of level {} cannot be read", tx, ty, level);
            }
        }
        out
    }

    /// The pyramid of the real data against the rasters themselves (every cell of whole degrees at a few places, in every
    /// level), against the global map (the means of whole degrees) and against the windows that the game cuts out of the
    /// rasters (`region`).
    #[test]
    fn the_real_pyramid_holds_what_the_rasters_the_global_map_and_the_windows_of_the_game_hold() {
        let data = real_data();
        let geo = Geo::open(&data);
        if geo.dem.is_none() {
            eprintln!("SKIP: the elevation model is not on this computer");
            return;
        }
        let m = match Mid::open(&path(&data)) {
            Ok(m) => m,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                eprintln!("SKIP: the global map pyramid is not made yet (`marsrover prepare-overview` makes it)");
                return;
            }
            Err(e) => panic!("the global map pyramid {} does not open: {}", path(&data).display(), e),
        };
        if *m.sources() != Sources::of(&geo) {
            eprintln!("SKIP: the global map pyramid is out of date (`marsrover prepare-overview` makes it again)");
            return;
        }
        let rasters = [geo.dem.as_ref(), geo.mdim.as_ref(), geo.themis_day.as_ref(), geo.themis_night.as_ref()];
        let d = 360.0 / Layout::STANDARD.nx as f64;

        // 1. the rasters: a degree of longitude by a degree of latitude at each place, 144 x 144 cells of the finest level
        // taken from the raster by a `resample` of that square alone, and the coarser levels from them. Among the places: the
        // seams of the rasters (180 degrees for the elevation and the colour, 0 for the infrared mosaics), the edge of the
        // night mosaic at 60 degrees, and beyond it
        let mut compared = [0usize; LAYERS];
        for (lon, lat) in [(137.0, -5.0), (-0.5, 10.0), (179.5, -20.0), (-70.0, -11.0), (20.0, 80.0), (-134.0, 18.0), (60.0, 59.5), (-100.0, -75.0)] {
            let (x0, y0) = (((lon + 180.0) / d).round() as usize, ((lat + 90.0) / d).round() as usize);
            for (layer, raster) in rasters.iter().enumerate() {
                let Some(raster) = raster else { continue };
                let planes = raster.resample(lon, d, lat, d, 144, 144).unwrap();
                let mut want = vec![0u8; 144 * 144 * CELL_BYTES[layer]];
                store(layer, &planes, 0, &mut want);
                for level in 0..LEVELS {
                    let n = 144 >> level;
                    let got = square(&m, layer, level, x0 >> level, y0 >> level, n);
                    assert!(got == want, "layer {} level {} at {} {}: {} of {} bytes are not what the raster gives", layer, level, lon, lat, differing(&got, &want), want.len());
                    compared[layer] += n * n;
                    want = coarser(layer, &want, n);
                }
            }
        }
        eprintln!("cells compared with the rasters: {:?} (elevation, colour, day, night)", compared);
        for raster in rasters.into_iter().flatten() {
            raster.release();
        }

        // 2. the global map: the mean of a whole degree of longitude and latitude is 8 x 8 of its cells and 18 x 18 cells of
        // the coarsest level of the pyramid
        match Overview::load(&crate::overview::path(&data)) {
            Ok(o) if o.sources == Some(*m.sources()) => {
                let mut rng = Rng::new(5);
                let (mut worst, mut sum, mut n) = ([0.0f64; LAYERS], [0.0f64; LAYERS], [0usize; LAYERS]);
                for _ in 0..400 {
                    let (lon, lat) = (rng.below(360) as usize, 3 + rng.below(174) as usize);
                    let means = |layer: usize| -> Option<(f64, f64)> {
                        let b = CELL_BYTES[layer];
                        let fine = square(&m, layer, 3, lon * 18, lat * 18, 18);
                        let value = |c: &[u8]| if layer == ELEVATION { i16::from_le_bytes([c[0], c[1]]) as f64 } else { c[0] as f64 };
                        let coarse: Vec<f64> = (0..64)
                            .map(|k| {
                                let i = (lat * 8 + k / 8) * crate::overview::NX + lon * 8 + k % 8;
                                match layer {
                                    ELEVATION => Some(o.dem[i] as f64),
                                    COLOUR => o.rgb.as_ref().map(|rgb| rgb[3 * i] as f64),
                                    DAY => o.day.as_ref().map(|v| v[i] as f64),
                                    _ => o.night.as_ref().map(|v| v[i] as f64),
                                }
                            })
                            .collect::<Option<Vec<f64>>>()?;
                        // only where every cell of both has data
                        if layer != ELEVATION && (fine.chunks_exact(b).any(|c| c.iter().all(|v| *v == 0)) || coarse.contains(&0.0)) {
                            return None;
                        }
                        Some((fine.chunks_exact(b).map(value).sum::<f64>() / 324.0, coarse.iter().sum::<f64>() / 64.0))
                    };
                    for layer in 0..LAYERS {
                        if !m.has[layer] {
                            continue;
                        }
                        if let Some((fine, coarse)) = means(layer) {
                            worst[layer] = worst[layer].max((fine - coarse).abs());
                            sum[layer] += (fine - coarse).abs();
                            n[layer] += 1;
                        }
                    }
                }
                for layer in 0..LAYERS {
                    if n[layer] > 0 {
                        eprintln!("layer {}: the means of {} whole degrees differ from the global map's by {:.3} on average, {:.3} at the most", layer, n[layer], sum[layer] / n[layer] as f64, worst[layer]);
                        let (average, most) = if layer == ELEVATION { (5.0, 80.0) } else { (1.5, 8.0) };
                        assert!(n[layer] > 100 && sum[layer] / (n[layer] as f64) < average && worst[layer] < most, "layer {}: {} squares, {} on average, {} at the most", layer, n[layer], sum[layer] / n[layer] as f64, worst[layer]);
                    }
                }
            }
            _ => eprintln!("the global map cache is not there or not of these rasters: not compared"),
        }

        // 3. the windows of the game: where the relief is strong, the pyramid at the middles of its own cells is nearer to
        // the window than the same cells a cell to the east, west, north or south are (it is in register with them)
        for (lon, lat) in [(137.4417, -4.5895), (-70.5, -10.5), (-133.8, 18.65)] {
            let r = Region::load(&geo, lon, lat).unwrap();
            let checks: [(&str, usize, usize, Option<&crate::region::Layer>, f64); 5] = [
                ("elevation, 412 m against the 200 m window", ELEVATION, 0, Some(&r.dem_near), 0.6),
                ("elevation, 823 m against the 800 m window", ELEVATION, 1, Some(&r.dem_far), 4.0),
                ("colour, 823 m against the 695 m window", COLOUR, 1, r.rgb_far.as_ref(), 4.0),
                ("infrared day, 823 m against the 800 m window", DAY, 1, r.day_far.as_ref(), 4.0),
                ("infrared night, 823 m against the 800 m window", NIGHT, 1, r.night_far.as_ref(), 4.0),
            ];
            for (name, layer, level, window, half) in checks {
                let Some(window) = window else { continue };
                if !m.has[layer] {
                    continue;
                }
                let cell = d * (1 << level) as f64;
                let value = |lon: f64, lat: f64| match layer {
                    ELEVATION => Some(m.elevation(level, lon, lat)),
                    COLOUR => m.colour(level, lon, lat).map(|c| c[0]),
                    _ => m.infrared(level, layer == NIGHT, lon, lat),
                };
                // the middles of the cells of the level within `half` degrees of the place
                let (x0, y0) = (((lon - half + 180.0) / cell).floor(), ((lat - half + 90.0) / cell).floor());
                let steps = (2.0 * half / cell) as usize;
                let (mut diff, mut n) = ([0.0f64; 5], 0usize);
                for j in (0..steps).step_by(steps / 60 + 1) {
                    for i in (0..steps).step_by(steps / 60 + 1) {
                        let (lo, la) = (-180.0 + (x0 + i as f64 + 0.5) * cell, -90.0 + (y0 + j as f64 + 0.5) * cell);
                        // what the window holds over the cell
                        let there = [(-0.25, -0.25), (0.25, -0.25), (-0.25, 0.25), (0.25, 0.25)].iter().map(|(dx, dy)| window.sample(0, lo + dx * cell, la + dy * cell)).sum::<f32>() / 4.0;
                        if !window.contains(lo, la) || !there.is_finite() {
                            continue;
                        }
                        let shifted = [(0.0, 0.0), (cell, 0.0), (-cell, 0.0), (0.0, cell), (0.0, -cell)].map(|(dx, dy)| value(lo + dx, la + dy));
                        if shifted.iter().any(|v| v.is_none()) {
                            continue;
                        }
                        for (k, v) in shifted.iter().enumerate() {
                            diff[k] += (v.unwrap() - there).abs() as f64;
                        }
                        n += 1;
                    }
                }
                if n < 200 {
                    eprintln!("{} at {} {}: only {} places with data, not compared", name, lon, lat, n);
                    continue;
                }
                let off = diff.map(|s| s / n as f64);
                eprintln!("{} at {} {}: {:.2} on average over {} places; a cell east {:.2}, west {:.2}, north {:.2}, south {:.2}", name, lon, lat, off[0], n, off[1], off[2], off[3], off[4]);
                let (nearer, most) = if layer == ELEVATION { (0.8, 60.0) } else { (1.0, 12.0) };
                assert!(off[1..].iter().all(|shifted| off[0] < nearer * shifted) && off[0] < most, "{} at {} {}: {:?}", name, lon, lat, off);
            }
        }
    }

}
