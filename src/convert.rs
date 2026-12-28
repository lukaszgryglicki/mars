//! Turns the raster images of the data folder into JPEG XL sets (see `mosaic`) and removes the originals once the sets
//! have been proven good.
//!
//! * **Lossy or lossless** is decided by what the pixels mean (`policy`): pictures (the colour mosaic, the maps and
//!   textures of the bodies, the Milky Way) are stored lossy at a distance that is invisible at the zoom the game
//!   allows; rasters whose values are measurements or feed the simulation (elevation, the infrared brightness of THEMIS,
//!   the lunar albedo measurements, the colour-coded temperatures of Earth) and any raster that is not known are stored
//!   lossless, sample for sample, without any change of bit depth, scale or colour on the way: 16 bit signed samples are
//!   shifted by 32768 into the unsigned range of the encoder and shifted back, which loses nothing.
//! * **Memory**: a picture that is too big for the budget (32 GB by default, all workers together) is cut in quarters,
//!   and the quarters in quarters, until it fits (`mosaic::plan`). Tiles are made a strip of rows at a time.
//! * **Proof**: every tile is decoded again and compared with the part of the original it was made from, and then the
//!   whole set is read through the reader the game uses and compared, row by row, with the original. Lossless sets must
//!   match sample for sample. Only then does the set get its final name, and the original is deleted (unless told not
//!   to), so an interrupted conversion leaves the original and nothing that looks like a set.

use crate::jxl::{self, Quality};
use crate::mosaic::{self, Index, Kind, Layout, Mosaic, Plan, Tile, Verified};
use crate::stars;
use crate::tiff::Tiff;
use std::fs;
use std::io::{self, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::Mutex;
use std::time::Instant;

fn bad(msg: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.into())
}

/// A raster that cannot be converted exactly or at all: it is kept, and the reason is reported.
fn unsupported(msg: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::Unsupported, msg.into())
}

/// How a raster is stored.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Policy {
    pub kind: Kind,
    /// Butteraugli distance of lossy files.
    pub distance: f32,
    /// 0: the converter chooses (5 for 8 bit lossless, which gives the same size as 7 in a third of the time).
    pub effort: u8,
    /// The game samples the raster while it runs: tiles are cut small for fast reading.
    pub runtime: bool,
}

/// Measurements and anything unknown: every sample is kept.
pub const DATA: Policy = Policy { kind: Kind::Lossless, distance: 0.0, effort: 0, runtime: false };
pub const DATA_RUNTIME: Policy = Policy { runtime: true, ..DATA };
/// Pictures: MAE about 1.6 of 255 on textured ground, invisible at the largest zoom.
pub const PICTURE: Policy = Policy { kind: Kind::Lossy, distance: 0.8, effort: 7, runtime: false };
/// The colour mosaic gives the ground its colour and albedo: finer still (MAE about 1.3 of 255).
pub const PICTURE_RUNTIME: Policy = Policy { kind: Kind::Lossy, distance: 0.5, effort: 7, runtime: true };
/// The Milky Way: faint detail on a dark ground, which the encoder spoils sooner than a bright picture (the picture the
/// game makes of the 16k map keeps a mean error of 1.8 of 255 at this distance, and 2.5 at 0.5).
pub const SKY: Policy = Policy { kind: Kind::Lossy, distance: 0.3, effort: 7, runtime: false };

/// What is done with a raster, by where it is in the data folder (`rel` is the path below it, with `/`).
pub fn policy(rel: &str) -> Policy {
    let name = rel.rsplit('/').next().unwrap_or(rel).to_ascii_lowercase();
    if matches!(extension(Path::new(&name)).as_str(), "jpg" | "jpeg" | "fits" | "fit" | "fts") {
        // a JPEG file is not decoded and a FITS image is numbers: both are stored without any change
        DATA
    } else if rel.starts_with("bodies/maps/") && name.contains("_native_") {
        // the native maps of the bodies are read in tiles while the game runs (the relief is numbers, the rest pictures)
        if name.ends_with("_elev.png") {
            DATA_RUNTIME
        } else {
            Policy { runtime: true, ..PICTURE }
        }
    } else if name.contains("lola_albedo") || name.starts_with("gibs_viirs_bt_") || name.ends_with("_tday.png") || name.ends_with("_tnight.png") || name.starts_with("dem_") || name.ends_with("_elev.png") {
        // measurements wherever they lie: the albedo of the Moon, the brightness temperatures of Earth, the maps of
        // the temperatures of the bodies, the elevation models of the bodies and the maps of their relief
        DATA
    } else if rel.starts_with("dem/") {
        DATA_RUNTIME
    } else if rel.starts_with("imagery/") {
        // THEMIS brightness temperatures are read as numbers (the thermal anomaly of the ground, the readouts of the
        // thermal maps); the Viking colour mosaic is a photograph
        if name.contains("mdim") {
            PICTURE_RUNTIME
        } else {
            DATA_RUNTIME
        }
    } else if rel.starts_with("sky/") {
        SKY
    } else if rel.starts_with("bodies/") {
        PICTURE
    } else {
        DATA
    }
}

/// How a conversion is run.
#[derive(Clone, Debug)]
pub struct Options {
    /// Memory for all the workers and buffers together.
    pub budget: u64,
    /// The most tiles that are made at once.
    pub jobs: usize,
    /// Do not delete the original when its set is proven good.
    pub keep_source: bool,
    /// The most pixels of a tile, whatever the memory allows (rasters that the game samples are cut smaller still).
    pub tile_pixels: u64,
}

impl Default for Options {
    fn default() -> Options {
        Options { budget: crate::memcap::bytes(), jobs: std::thread::available_parallelism().map_or(4, |n| n.get()).min(16), keep_source: false, tile_pixels: u64::MAX }
    }
}

/// An original that is read in strips of rows.
trait Source: Sync {
    fn layout(&self) -> &Layout;
    /// Rows `y0..y0+n`, pixel by pixel, 16 bit samples little-endian (what `Mosaic::read_row` gives).
    fn rows(&self, y0: usize, n: usize, out: &mut Vec<u8>) -> io::Result<()>;
    /// The samples that `rows` gives are not those of the file: a palette was turned into colours, or samples of fewer than
    /// 8 bits into 8 bit ones.
    fn expanded(&self) -> bool {
        false
    }
}

struct TiffSource {
    tiff: Tiff,
    layout: Layout,
}

impl TiffSource {
    fn open(path: &Path) -> io::Result<TiffSource> {
        let t = Tiff::open(path).map_err(|e| unsupported(format!("not read as a TIFF: {}", e)))?;
        if t.model_transform {
            return Err(unsupported("a GeoTIFF placed by a model transformation (a set keeps a pixel scale and a tie point, nothing else)"));
        }
        // a set holds one picture of plain samples: what the file says beyond that would be lost
        if t.more_images {
            return Err(unsupported("a TIFF of more than one image (further pages or sub-images): a set holds the first one only"));
        }
        if t.palette || t.photometric == Some(3) {
            return Err(unsupported("a TIFF whose samples are indexes into a colour map (a set would hold the indexes as grey levels)"));
        }
        match t.photometric {
            None | Some(1) => {}
            Some(2) if t.samples >= 3 => {}
            Some(p) => return Err(unsupported(format!("a TIFF of photometric interpretation {} (a set holds grey levels with black at zero, or RGB)", p))),
        }
        if t.orientation != 1 {
            return Err(unsupported(format!("a TIFF of orientation {} (a set holds rows from the top, columns from the left)", t.orientation)));
        }
        let ok = matches!((t.bits, t.sample_format, t.samples), (8, 1, 1..=4) | (16, 1 | 2, 1));
        if !ok {
            return Err(unsupported(format!("{} bit samples of format {} with {} per pixel cannot be stored exactly", t.bits, t.sample_format, t.samples)));
        }
        let layout = Layout {
            width: t.width,
            height: t.height,
            channels: t.samples as usize,
            bits: t.bits,
            sample_format: t.sample_format,
            nodata: t.nodata,
            pixel_scale: t.pixel_scale,
            tiepoint: t.tiepoint,
        };
        Ok(TiffSource { tiff: t, layout })
    }
}

impl Source for TiffSource {
    fn layout(&self) -> &Layout {
        &self.layout
    }

    fn rows(&self, y0: usize, n: usize, out: &mut Vec<u8>) -> io::Result<()> {
        let (w, bpp) = (self.layout.width, self.layout.bytes_per_pixel());
        out.clear();
        out.resize(n * w * bpp, 0);
        for (r, row) in out.chunks_exact_mut(w * bpp).enumerate() {
            self.tiff.read_row(y0 + r, 0, w, row)?;
        }
        if self.layout.bits == 16 && !self.tiff.is_little_endian() {
            for s in out.chunks_exact_mut(2) {
                s.swap(0, 1);
            }
        }
        Ok(())
    }
}

struct PngSource {
    layout: Layout,
    data: Vec<u8>,
    expanded: bool,
}

impl PngSource {
    fn open(path: &Path, budget: u64) -> io::Result<PngSource> {
        let mut decoder = png::Decoder::new(BufReader::new(fs::File::open(path)?));
        decoder.set_transformations(png::Transformations::EXPAND);
        let mut reader = decoder.read_info().map_err(|e| unsupported(format!("not read as a PNG: {}", e)))?;
        if reader.info().animation_control.is_some() {
            return Err(unsupported("an animated PNG (APNG): a set holds one picture"));
        }
        // a palette, a transparent colour and samples of fewer than 8 bits are expanded by the decoder
        let expanded = reader.info().color_type == png::ColorType::Indexed || (reader.info().bit_depth as u8) < 8 || reader.info().trns.is_some();
        if reader.output_buffer_size() as u64 > budget / 2 {
            return Err(unsupported("a PNG this big is not decoded into memory"));
        }
        let mut data = vec![0u8; reader.output_buffer_size()];
        let frame = reader.next_frame(&mut data).map_err(|e| unsupported(format!("not read as a PNG: {}", e)))?;
        let channels = match frame.color_type {
            png::ColorType::Grayscale => 1,
            png::ColorType::GrayscaleAlpha => 2,
            png::ColorType::Rgb => 3,
            png::ColorType::Rgba => 4,
            png::ColorType::Indexed => return Err(unsupported("a palette that was not expanded")),
        };
        let bits = match frame.bit_depth {
            png::BitDepth::Eight => 8,
            png::BitDepth::Sixteen => 16,
            _ => return Err(unsupported("samples of fewer than 8 bits that were not expanded")),
        };
        if bits == 16 && channels != 1 {
            return Err(unsupported("16 bit colour pictures cannot be stored exactly"));
        }
        data.truncate(frame.buffer_size());
        if bits == 16 {
            for s in data.chunks_exact_mut(2) {
                s.swap(0, 1);
            }
        }
        let layout = Layout { width: frame.width as usize, height: frame.height as usize, channels, bits, sample_format: 1, nodata: None, pixel_scale: None, tiepoint: None };
        Ok(PngSource { layout, data, expanded })
    }
}

impl Source for PngSource {
    fn layout(&self) -> &Layout {
        &self.layout
    }

    fn expanded(&self) -> bool {
        self.expanded
    }

    fn rows(&self, y0: usize, n: usize, out: &mut Vec<u8>) -> io::Result<()> {
        let row = self.layout.width * self.layout.bytes_per_pixel();
        let part = self.data.get(y0 * row..(y0 + n) * row).ok_or_else(|| bad("read out of range"))?;
        out.clear();
        out.extend_from_slice(part);
        Ok(())
    }
}

fn extension(path: &Path) -> String {
    path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).unwrap_or_default()
}

fn open_source(path: &Path, budget: u64) -> io::Result<Box<dyn Source>> {
    match extension(path).as_str() {
        "tif" | "tiff" => Ok(Box::new(TiffSource::open(path)?)),
        "png" => Ok(Box::new(PngSource::open(path, budget)?)),
        _ => Err(unsupported("a kind of picture that is not converted")),
    }
}

/// What the lossy encoder may do at most before a tile is taken for broken: errors are in sample steps of 0 to 255.
const LOSSY_MAX_MEAN_ERROR: f64 = 6.0;
const LOSSY_MAX_ERROR: u32 = 160;

/// One tile of a strip of rows: cut out of `band`, encoded, decoded again, compared.
struct Job<'a> {
    source: &'a dyn Source,
    plan: &'a Plan,
    policy: Policy,
    effort: u8,
    offset: i32,
    nodata: Option<u8>,
    work: &'a Path,
    out: &'a Path,
}

impl Job<'_> {
    fn tile(&self, band: &[u8], i: usize, j: usize) -> io::Result<Tile> {
        let l = self.source.layout();
        let (c, bpp) = (l.channels, l.bytes_per_pixel());
        let (x0, _, tw, th) = self.plan.rect(i, j);
        let mut crop = Vec::with_capacity(tw * th * bpp);
        for r in 0..th {
            crop.extend_from_slice(&band[(r * l.width + x0) * bpp..(r * l.width + x0 + tw) * bpp]);
        }
        let name = mosaic::tile_name(self.plan.depth, i, j);
        let pnm = self.work.join(format!("{}.pnm", name));
        let part = self.out.join(format!("{}.part", name));
        let nodata = self.nodata.filter(|&nd| crop.chunks_exact(c).any(|px| px.iter().all(|&v| v == nd)));
        let alpha = nodata.is_some();
        if l.bits == 16 {
            let mut be = Vec::with_capacity(crop.len());
            for s in crop.chunks_exact(2) {
                let v = (u16::from_le_bytes([s[0], s[1]]) as i32 + self.offset) as u16;
                be.extend_from_slice(&v.to_be_bytes());
            }
            jxl::write_pnm(&pnm, tw, th, c, 16, &be)?;
        } else if let Some(nd) = nodata {
            let mut with = Vec::with_capacity(tw * th * (c + 1));
            for px in crop.chunks_exact(c) {
                with.extend_from_slice(px);
                with.push(if px.iter().all(|&v| v == nd) { 0 } else { 255 });
            }
            jxl::write_pnm(&pnm, tw, th, c + 1, 8, &with)?;
        } else {
            jxl::write_pnm(&pnm, tw, th, c, l.bits as u8, &crop)?;
        }
        let quality = if self.policy.kind == Kind::Lossless { Quality::Lossless } else { Quality::Distance(self.policy.distance) };
        let status = jxl::spawn_encode_q(&pnm, &part, quality, self.effort, 1, Stdio::null())?.wait()?;
        let _ = fs::remove_file(&pnm);
        if !status.success() {
            let _ = fs::remove_file(&part);
            return Err(bad(format!("the encoder failed on tile {} ({})", name, status)));
        }
        let finished = self.out.join(&name);
        fs::rename(&part, &finished)?;
        // decoded again, as the game will see it
        let img = jxl::decode_image(&finished)?;
        if (img.w, img.h, img.bits as u16, img.channels) != (tw, th, l.bits, c + alpha as usize) {
            return Err(bad(format!("tile {} does not decode to the picture it was made from", name)));
        }
        let back = mosaic::as_rows(img, c, l.nodata, self.offset, self.policy.kind == Kind::Lossy);
        let (mean_error, max_error) = compare(&crop, &back, l, self.policy.kind)?;
        Ok(Tile { bytes: fs::metadata(&finished)?.len(), alpha, mean_error, max_error })
    }
}

/// Compares what came back with what went in: lossless must match sample for sample, lossy within bounds and with the
/// same pixels without data. Returns the mean and the largest error over the samples that have data.
fn compare(want: &[u8], got: &[u8], l: &Layout, kind: Kind) -> io::Result<(f64, u32)> {
    if want.len() != got.len() {
        return Err(bad("the picture came back with another size"));
    }
    if kind == Kind::Lossless {
        return match want.iter().zip(got).position(|(a, b)| a != b) {
            None => Ok((0.0, 0)),
            Some(at) => Err(bad(format!("a lossless tile differs from the original at byte {} ({} became {})", at, want[at], got[at]))),
        };
    }
    let c = l.channels;
    let nodata = l.nodata.map(|v| v as u8);
    let (mut sum, mut max, mut n) = (0u64, 0u32, 0u64);
    for (a, b) in want.chunks_exact(c).zip(got.chunks_exact(c)) {
        if let Some(nd) = nodata {
            let (was, is) = (a.iter().all(|&v| v == nd), b.iter().all(|&v| v == nd));
            if was != is {
                return Err(bad("a pixel without data became one with data, or the other way round"));
            }
            if was {
                continue;
            }
        }
        for (&x, &y) in a.iter().zip(b) {
            let d = (x as i32 - y as i32).unsigned_abs();
            sum += d as u64;
            max = max.max(d);
            n += 1;
        }
    }
    let mean = if n > 0 { sum as f64 / n as f64 } else { 0.0 };
    if mean > LOSSY_MAX_MEAN_ERROR || max > LOSSY_MAX_ERROR {
        return Err(bad(format!("a lossy tile is too far from the original (mean error {:.2}, largest {})", mean, max)));
    }
    Ok((mean, max))
}

/// Reads the finished set through the reader of the game and compares it, row by row, with the original.
fn verify(set: &Path, source: &dyn Source, kind: Kind) -> io::Result<Verified> {
    let mosaic = Mosaic::open(set)?;
    let l = source.layout();
    if mosaic.layout() != l {
        return Err(bad("the set describes another raster than the original"));
    }
    let (w, bpp) = (l.width, l.bytes_per_pixel());
    let (mut want, mut got) = (Vec::new(), vec![0u8; w * bpp]);
    let (mut sum, mut max, mut samples, mut exact) = (0.0f64, 0u32, 0u64, true);
    let mut y = 0;
    while y < l.height {
        let n = 64.min(l.height - y);
        source.rows(y, n, &mut want)?;
        for r in 0..n {
            mosaic.read_row(y + r, 0, w, &mut got)?;
            let row = &want[r * w * bpp..(r + 1) * w * bpp];
            if row != &got[..] {
                exact = false;
                let (mean, worst) = compare(row, &got, l, kind).map_err(|e| bad(format!("row {}: {}", y + r, e)))?;
                sum += mean * (w * l.channels) as f64;
                max = max.max(worst);
            }
            samples += (w * l.channels) as u64;
        }
        y += n;
    }
    Ok(Verified { exact, mean_error: sum / samples.max(1) as f64, max_error: max, samples })
}

/// What a finished conversion tells.
#[derive(Clone, Debug)]
pub struct Summary {
    pub source_bytes: u64,
    pub set_bytes: u64,
    pub kind: Kind,
    pub depth: u32,
    pub tiles: usize,
    pub verified: Verified,
}

fn partial_dir(set: &Path) -> PathBuf {
    let mut s = set.as_os_str().to_os_string();
    s.push(".partial");
    PathBuf::from(s)
}

/// A distance as `index.json` shows it (the `f32` of a policy without its binary noise).
fn shown(distance: f32) -> f64 {
    (distance as f64 * 1000.0).round() / 1000.0
}

/// What the conversion of the star map may do at most to the picture the game makes of it (4096 x 2048, 8 bit, gamma
/// encoded): measured on the real map (mean 1.75, largest 43 at the distance of `SKY`), with room for another map.
const SKY_MAX_MEAN_ERROR: f64 = 2.5;
const SKY_MAX_ERROR: u32 = 64;

/// Decodes the tile of a star map set and compares the picture the game makes of it (`stars::build_milkyway`) with the
/// one it makes of the original: the mean and the largest difference of the 8 bit samples must stay within bounds.
/// `work` is a folder for the pictures that are made on the way.
fn exr_proof(original: &Path, tile: &Path, work: &Path, threads: u8) -> io::Result<Verified> {
    let back = work.join("back.exr");
    jxl::decode_to_file(tile, &back, threads)?;
    let (want, got) = (work.join("want.png"), work.join("got.png"));
    let (a, b) = std::thread::scope(|s| {
        let a = s.spawn(|| stars::build_milkyway(original, &want).and_then(|_| stars::MilkyWay::load(&want)));
        let b = s.spawn(|| stars::build_milkyway(&back, &got).and_then(|_| stars::MilkyWay::load(&got)));
        (a.join(), b.join())
    });
    let (a, b) = (a.map_err(|_| bad("a reduction panicked"))??, b.map_err(|_| bad("a reduction panicked"))??);
    if (a.w, a.h) != (b.w, b.h) || a.rgb.len() != b.rgb.len() {
        return Err(bad("the decoded star map is not the size of the original"));
    }
    let (mut sum, mut max) = (0u64, 0u32);
    for (x, y) in a.rgb.iter().zip(&b.rgb) {
        let d = (*x as i32 - *y as i32).unsigned_abs();
        sum += d as u64;
        max = max.max(d);
    }
    let samples = a.rgb.len() as u64;
    let mean = sum as f64 / samples as f64;
    if mean > SKY_MAX_MEAN_ERROR || max > SKY_MAX_ERROR {
        return Err(bad(format!("the decoded star map is too far from the original (mean error {:.2}, largest {})", mean, max)));
    }
    Ok(Verified { exact: false, mean_error: mean, max_error: max, samples })
}

/// What a set of one tile says of itself once its tile is made and proven (see `one_tile_set`).
struct Made {
    kind: Kind,
    distance: f32,
    effort: u8,
    layout: Layout,
    verified: Verified,
    /// Files that belong to the set besides its tile: their names and what is in them.
    companions: Vec<(&'static str, Vec<u8>)>,
}

/// A set of one tile, for the pictures that are not cut up (the star map, a JPEG picture, a floating point image).
/// `make` is given the path its tile is to be written to, a folder for scratch files and the number of threads, and
/// returns what it proved of the tile; the folder gets its name only after that, as for any set.
fn one_tile_set(path: &Path, opts: &Options, make: impl FnOnce(&Path, &Path, u8) -> io::Result<Made>) -> io::Result<Summary> {
    // the file as it is before it is read: a change while the set is made makes the set out of date
    let original = fs::metadata(path)?;
    let set = mosaic::set_path(path);
    let out = partial_dir(&set);
    let _ = fs::remove_dir_all(&out);
    let work = out.join("_work");
    fs::create_dir_all(&work)?;
    let threads = opts.jobs.clamp(1, 8) as u8;
    let finish = (|| -> io::Result<Summary> {
        let tile = out.join(mosaic::tile_name(0, 0, 0));
        let made = make(&tile, &work, threads)?;
        let bytes = fs::metadata(&tile)?.len();
        for (name, content) in &made.companions {
            fs::write(out.join(name), content)?;
        }
        let index = Index {
            source: path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(),
            source_bytes: original.len(),
            source_mtime_ns: mosaic::mtime_ns(&original),
            kind: made.kind,
            distance: shown(made.distance),
            effort: made.effort,
            layout: made.layout,
            offset: 0,
            depth: 0,
            tiles: vec![Tile { bytes, alpha: false, mean_error: made.verified.mean_error, max_error: made.verified.max_error }],
            verified: Some(made.verified.clone()),
            complete: true,
            workers: 1,
            budget: opts.budget,
        };
        let _ = fs::remove_dir_all(&work);
        index.write(&out)?;
        if set.exists() {
            fs::remove_dir_all(&set)?;
        }
        fs::rename(&out, &set)?;
        Ok(Summary { source_bytes: index.source_bytes, set_bytes: bytes, kind: made.kind, depth: 0, tiles: 1, verified: made.verified })
    })();
    if finish.is_err() {
        let _ = fs::remove_dir_all(&out);
    }
    finish
}

/// Whether two files are the same, byte for byte.
fn same_bytes(a: &Path, b: &Path) -> io::Result<bool> {
    if fs::metadata(a)?.len() != fs::metadata(b)?.len() {
        return Ok(false);
    }
    let (mut fa, mut fb) = (BufReader::with_capacity(1 << 20, fs::File::open(a)?), BufReader::with_capacity(1 << 20, fs::File::open(b)?));
    let (mut x, mut y) = (vec![0u8; 1 << 20], vec![0u8; 1 << 20]);
    loop {
        let n = fa.read(&mut x)?;
        if n == 0 {
            return Ok(true);
        }
        fb.read_exact(&mut y[..n])?;
        if x[..n] != y[..n] {
            return Ok(false);
        }
    }
}

/// The Milky Way map (OpenEXR, 16 bit floating point, 16384 x 8192) is a picture too: `cjxl` makes a lossy JPEG XL of it
/// straight from the EXR, kept as a set of one tile. Its samples are floating point, so `mosaic` does not read it; the
/// game reduces it with `stars::build_milkyway` when its own picture is missing. The proof is that reduction (`exr_proof`).
///
/// Only pictures are converted so: a floating point file where every sample must be kept (outside the folder of the sky,
/// `policy`) is numbers, which neither the lossy encoding nor the 8 bit colour of the tiles keeps, and it is kept as it is.
fn convert_exr(path: &Path, policy: Policy, opts: &Options, log: &dyn Fn(&str)) -> io::Result<Summary> {
    if policy.kind == Kind::Lossless {
        return Err(unsupported(EXR_NUMBERS));
    }
    let meta = exr::meta::MetaData::read_from_file(path, false).map_err(|e| unsupported(format!("not read as an OpenEXR picture: {}", e)))?;
    let head = meta.headers.first().ok_or_else(|| unsupported("an OpenEXR file without a picture"))?;
    let (w, h) = (head.layer_size.width(), head.layer_size.height());
    let px = w as u64 * h as u64;
    if px * 40 > opts.budget || px > EXR_ONE_TILE_PIXELS || px > opts.tile_pixels {
        return convert_exr_tiled(path, policy, opts, log);
    }
    let layout = Layout { width: w, height: h, channels: 3, bits: 16, sample_format: 3, nodata: None, pixel_scale: None, tiepoint: None };
    one_tile_set(path, opts, |tile, work, threads| {
        let started = Instant::now();
        log(&format!("  {}x{} floating point picture, lossy, distance {}: one tile, {} threads", w, h, policy.distance, threads));
        let part = tile.with_extension("part");
        let status = jxl::spawn_encode_q(path, &part, Quality::Distance(policy.distance), policy.effort, threads, Stdio::null())?.wait()?;
        if !status.success() {
            return Err(bad(format!("the encoder failed ({})", status)));
        }
        fs::rename(&part, tile)?;
        log(&format!("  made in {:.0} s; decoding it and reducing both pictures the way the game does", started.elapsed().as_secs_f64()));
        let verified = exr_proof(path, tile, work, threads)?;
        Ok(Made { kind: Kind::Lossy, distance: policy.distance, effort: policy.effort, layout, verified, companions: Vec::new() })
    })
}

/// Why a floating point file whose samples must all be kept is not converted (`convert_exr`).
const EXR_NUMBERS: &str = "an OpenEXR file of numbers (every sample is to be kept, and a set keeps a floating point picture only as a lossy picture or as 8 bit colour): the original is the data";

/// A floating point picture of more pixels than this is cut into tiles of 8 bit colour (`convert_exr_tiled`): the game
/// samples such a picture while it runs, a window at a time, and could not decode it as a whole.
pub const EXR_ONE_TILE_PIXELS: u64 = 1 << 28;

/// The file of a set made from a floating point picture that says how its colours were stored (`Tone`).
pub const TONE_FILE: &str = "tone.json";

/// The share of the samples of a floating point picture that may be brighter than the white of its 8 bit set.
const EXR_CLIPPED: f64 = 1e-4;

/// How the colours of a floating point picture were stored as 8 bit samples: on a logarithmic scale with a soft foot,
/// `s = 255 ln(1 + v / soft) / ln(1 + white / soft)`, which gives every sample the same share of the brightness from the
/// faint sky up to the brightest knots (the white of the 64k Milky Way is 13 times the white of the game's picture, and
/// its faint sky a thousandth of that: a gamma curve would leave the faint sky a handful of samples). `reference` is the
/// brightness that the game's own reduction of such a picture (`stars::build_milkyway`, a box of the picture's pixels
/// for each pixel of a 4096 wide map) takes for white, and `soft` the faint sky of that reduction (its 1st percentile).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tone {
    pub white: f32,
    pub reference: f32,
    pub soft: f32,
}

impl Tone {
    pub fn read(set: &Path) -> io::Result<Tone> {
        let v: serde_json::Value = serde_json::from_slice(&fs::read(set.join(TONE_FILE))?).map_err(|e| bad(format!("{}: {}", TONE_FILE, e)))?;
        let f = |k: &str| v.get(k).and_then(serde_json::Value::as_f64).filter(|x| x.is_finite() && *x > 0.0).ok_or_else(|| bad(format!("{}: no {}", TONE_FILE, k)));
        let tone = Tone { white: f("white")? as f32, reference: f("reference")? as f32, soft: f("soft")? as f32 };
        if tone.soft >= tone.white {
            return Err(bad(format!("{}: the foot of the scale is above its white", TONE_FILE)));
        }
        Ok(tone)
    }

    fn json(&self) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({ "curve": "log", "white": self.white, "reference": self.reference, "soft": self.soft })).unwrap_or_default()
    }

    /// The 8 bit sample of a brightness: what is not a positive number is black.
    pub fn sample(&self, v: f32) -> u8 {
        if v > 0.0 {
            (((v.min(self.white) / self.soft).ln_1p() / (self.white / self.soft).ln_1p()) * 255.0 + 0.5) as u8
        } else {
            0
        }
    }

    /// The 8 bit sample of every 16 bit floating point value (by its bits).
    fn lut(&self) -> Vec<u8> {
        (0..=u16::MAX).map(|b| self.sample(half::f16::from_bits(b).to_f32())).collect()
    }

    /// The linear brightness of every sample, on the scale of the game's reduction (1 for its white).
    pub fn linear(&self) -> [f32; 256] {
        let top = (self.white as f64 / self.soft as f64).ln_1p();
        std::array::from_fn(|s| (self.soft as f64 * (top * s as f64 / 255.0).exp_m1() / self.reference as f64) as f32)
    }
}

/// What a first reading of a floating point picture finds.
struct ExrStats {
    /// The brightness of a channel that only `EXR_CLIPPED` of the samples go above.
    white: f32,
    /// What the game's reduction takes for white (`Tone::reference`) and its faint sky (`Tone::soft`).
    reference: f32,
    soft: f32,
    /// The share of the samples above `white`.
    clipped: f64,
    /// The mean colour of every box of 4 x 4 pixels, when it was asked for.
    quarter: Option<Vec<f32>>,
}

/// A picture of 16 bit floating point colour (OpenEXR) read a strip of rows at a time, through the table of its blocks,
/// and given as 8 bit colour (`Tone`).
struct ExrSource {
    path: PathBuf,
    layout: Layout,
    /// Where the red, green and blue samples are among the channels of a line.
    rgb: [usize; 3],
    channels: usize,
    lut: Vec<u8>,
}

fn exr_error(e: exr::error::Error) -> io::Error {
    bad(format!("the OpenEXR picture cannot be read: {}", e))
}

impl ExrSource {
    fn open(path: &Path, tone: Tone) -> io::Result<ExrSource> {
        let meta = exr::meta::MetaData::read_from_file(path, false).map_err(|e| unsupported(format!("not read as an OpenEXR picture: {}", e)))?;
        let [head] = meta.headers.as_slice() else { return Err(unsupported("an OpenEXR file of more than one layer: a set holds one picture")) };
        if head.deep {
            return Err(unsupported("a deep OpenEXR picture"));
        }
        let names: Vec<String> = head.channels.list.iter().map(|c| c.name.to_string()).collect();
        let at = |n: &str| names.iter().position(|c| c == n).ok_or_else(|| unsupported(format!("an OpenEXR picture without a {} channel", n)));
        let rgb = [at("R")?, at("G")?, at("B")?];
        if head.channels.list.iter().any(|c| c.sample_type != exr::meta::attribute::SampleType::F16 || c.sampling != exr::math::Vec2(1, 1)) {
            return Err(unsupported("a tiled conversion takes 16 bit floating point channels of full resolution only"));
        }
        let (width, height) = (head.layer_size.width(), head.layer_size.height());
        let layout = Layout { width, height, channels: 3, bits: 8, sample_format: 1, nodata: None, pixel_scale: None, tiepoint: None };
        Ok(ExrSource { path: path.to_path_buf(), layout, rgb, channels: names.len(), lut: tone.lut() })
    }

    /// The blocks of the picture whose rows meet `rows` (all of them for `None`), decompressed by several threads and
    /// given to `each` one after the other: the first row of the block, its first column, its width, its height and
    /// its samples (line after line, channel after channel, 16 bit floating point numbers).
    fn blocks(&self, rows: Option<(usize, usize)>, mut each: impl FnMut(usize, usize, usize, usize, &[u8])) -> io::Result<()> {
        use exr::block::reader::ChunksReader;
        let file = BufReader::with_capacity(1 << 20, fs::File::open(&self.path)?);
        let reader = exr::block::read(file, false).map_err(exr_error)?;
        let chunks = reader
            .filter_chunks(false, |_, _, b| rows.is_none_or(|(y0, n)| b.pixel_position.y() < y0 + n && b.pixel_position.y() + b.pixel_size.height() > y0))
            .map_err(exr_error)?;
        chunks
            .decompress_parallel(false, |_, block| {
                let (p, s) = (block.index.pixel_position, block.index.pixel_size);
                each(p.y(), p.x(), s.width(), s.height(), &block.data);
                Ok(())
            })
            .map_err(exr_error)
    }

    /// The bits of sample `x` of channel `c` of line `r` of a block `bw` wide.
    fn bits(&self, data: &[u8], bw: usize, r: usize, c: usize, x: usize) -> u16 {
        let at = ((r * self.channels + c) * bw + x) * 2;
        u16::from_ne_bytes([data[at], data[at + 1]])
    }

    /// Reads the whole picture once: the white of its 8 bit set, the white of the game's reduction and (`quarter`) the
    /// mean colour of every box of 4 x 4 pixels.
    fn stats(&self, quarter: bool) -> io::Result<ExrStats> {
        let (w, h) = (self.layout.width, self.layout.height);
        let f32_of: Vec<f32> = (0..=u16::MAX).map(|b| half::f16::from_bits(b).to_f32()).map(|v| if v.is_finite() && v > 0.0 { v } else if v == f32::INFINITY { 65504.0 } else { 0.0 }).collect();
        // the brightest channel of every pixel, counted by its 16 bit value (the values of positive numbers grow with
        // their bits)
        let mut hist = vec![0u64; 1 << 16];
        let b = (w / 4096).max(1);
        let (gw, gh) = (w / b, h / b);
        let mut boxes = vec![0f32; gw * gh];
        let (qw, qh) = (w / 4, h / 4);
        let mut q = if quarter { vec![0f32; qw * qh * 3] } else { Vec::new() };
        self.blocks(None, |y0, x0, bw, bh, data| {
            for r in 0..bh {
                let y = y0 + r;
                for x in 0..bw {
                    let v = [0, 1, 2].map(|c| f32_of[self.bits(data, bw, r, self.rgb[c], x) as usize]);
                    let top = v[0].max(v[1]).max(v[2]);
                    hist[half::f16::from_f32(top).to_bits() as usize] += 1;
                    let (gx, gy) = ((x0 + x) / b, y / b);
                    if gx < gw && gy < gh {
                        boxes[gy * gw + gx] += (v[0] + v[1] + v[2]) / 3.0;
                    }
                    if quarter {
                        let o = ((y / 4) * qw + (x0 + x) / 4) * 3;
                        q[o] += v[0];
                        q[o + 1] += v[1];
                        q[o + 2] += v[2];
                    }
                }
            }
        })?;
        let total: u64 = hist.iter().sum();
        if total != w as u64 * h as u64 {
            return Err(bad(format!("the OpenEXR picture gave {} of its {} pixels", total, w as u64 * h as u64)));
        }
        let (mut seen, mut white) = (0u64, 0.0f32);
        let keep = ((1.0 - EXR_CLIPPED) * total as f64) as u64;
        for (bits, n) in hist.iter().enumerate() {
            seen += n;
            if seen >= keep.max(1) {
                white = half::f16::from_bits(bits as u16).to_f32();
                break;
            }
        }
        let white = white.max(1e-12);
        let above = hist.iter().enumerate().filter(|(bits, _)| half::f16::from_bits(*bits as u16).to_f32() > white).map(|(_, n)| n).sum::<u64>();
        // the reference white of `stars::build_milkyway`: the 99.9th percentile of the mean brightness of the boxes
        let norm = 1.0 / (b * b) as f32;
        let mut pick = |share: f64| {
            let at = ((boxes.len() as f64 * share) as usize).min(boxes.len() - 1);
            *boxes.select_nth_unstable_by(at, |a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal)).1 * norm
        };
        let (reference, soft) = (pick(0.999).max(1e-12), pick(0.01).max(1e-12));
        for v in q.iter_mut() {
            *v /= 16.0;
        }
        Ok(ExrStats { white: white.max(reference), reference, soft: soft.min(white.max(reference) * 0.5), clipped: above as f64 / total as f64, quarter: quarter.then_some(q) })
    }
}

impl Source for ExrSource {
    fn layout(&self) -> &Layout {
        &self.layout
    }

    fn rows(&self, y0: usize, n: usize, out: &mut Vec<u8>) -> io::Result<()> {
        let w = self.layout.width;
        out.clear();
        out.resize(n * w * 3, 0);
        let mut filled = 0usize;
        self.blocks(Some((y0, n)), |by, x0, bw, bh, data| {
            for r in 0..bh {
                let y = by + r;
                if y < y0 || y >= y0 + n {
                    continue;
                }
                let row = &mut out[((y - y0) * w + x0) * 3..((y - y0) * w + x0 + bw) * 3];
                for (c, &ch) in self.rgb.iter().enumerate() {
                    for x in 0..bw {
                        row[x * 3 + c] = self.lut[self.bits(data, bw, r, ch, x) as usize];
                    }
                }
                filled += bw;
            }
        })?;
        if filled != n * w {
            return Err(bad(format!("rows {} to {} of the OpenEXR picture are not all there", y0, y0 + n)));
        }
        Ok(())
    }
}

/// Rows that are in memory already (the quarter-size copy of a floating point picture).
struct MemSource {
    layout: Layout,
    data: Vec<u8>,
}

impl Source for MemSource {
    fn layout(&self) -> &Layout {
        &self.layout
    }

    fn rows(&self, y0: usize, n: usize, out: &mut Vec<u8>) -> io::Result<()> {
        let row = self.layout.width * self.layout.bytes_per_pixel();
        out.clear();
        out.extend_from_slice(self.data.get(y0 * row..(y0 + n) * row).ok_or_else(|| bad("read out of range"))?);
        Ok(())
    }
}

/// The name the quarter-size copy of a floating point picture is known by (the original it would have been converted
/// from, which is never written): `milkyway_2020_64k_gal.exr` gives `milkyway_2020_64k_gal_quarter.png`.
pub fn quarter_of(path: &Path) -> PathBuf {
    let stem = path.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    path.with_file_name(format!("{}_quarter.png", stem))
}

/// The file of the quarter-size copy of a floating point picture that names the picture and the revision of it the copy
/// was made from (`{"of": "<its file name>", "bytes": <its size>, "mtime_ns": <when it was last changed>}`, as the set of
/// the picture has them, `Index::source_bytes` and `source_mtime_ns`): a set of that name made from anything else is not
/// the copy, and is never replaced by it; a copy of another revision of the picture is not used with its set.
pub const QUARTER_FILE: &str = "quarter_of.json";

/// The revision of the picture the quarter-size copy `set` was made from, if its `QUARTER_FILE` says it (copies made
/// before it did say only the name).
fn quarter_revision(set: &Path) -> Option<(u64, Option<u64>)> {
    let v: serde_json::Value = serde_json::from_slice(&fs::read(set.join(QUARTER_FILE)).ok()?).ok()?;
    Some((v.get("bytes")?.as_u64()?, v.get("mtime_ns").and_then(|m| m.as_u64())))
}

/// Whether the set `qset` is the quarter-size copy of the picture `parent` (its file name) as its set `parent_set` (the
/// folder and its index; None when there is none) is now: made from the same revision of it. An update of the picture
/// stopped half way leaves the two of different revisions: the copy is not used then. Nor is a copy made before the
/// copies named the revision, beside the set: its size and tone may be those of another revision of the picture
/// (`convert-data` makes it again from the set, `rebuild_quarter`).
pub fn quarter_fits(qset: &Path, parent: &str, parent_set: Option<(&Path, &Index)>) -> bool {
    if quarter_parent(qset).as_deref() != Some(parent) {
        return false;
    }
    let Some((_, pindex)) = parent_set else { return true };
    quarter_revision(qset) == Some((pindex.source_bytes, pindex.source_mtime_ns))
}

/// The file whose quarter-size copy the set `set` is, if it is one: it says so (`QUARTER_FILE`), or it was made before the
/// copies said it (a set of a floating point picture, which has its `Tone`, that stands for a `_quarter.png` file of no
/// time, which is never written).
fn quarter_parent(set: &Path) -> Option<String> {
    if let Ok(bytes) = fs::read(set.join(QUARTER_FILE)) {
        let v: Option<serde_json::Value> = serde_json::from_slice(&bytes).ok();
        return Some(v.and_then(|v| v.get("of")?.as_str().map(str::to_string)).unwrap_or_default());
    }
    let index = Index::read(set).ok()?;
    let stem = index.source.strip_suffix("_quarter.png")?;
    (index.source_mtime_ns.is_none() && set.join(TONE_FILE).is_file()).then(|| format!("{}.exr", stem))
}

/// Why the quarter-size copy of `parent` may not be written as the set of `qpath`, if it may not: a file of the kinds that
/// are converted would have its set there, or a set is there that is not an earlier copy of `parent`. Either is another
/// raster's, perhaps the only thing left of it.
fn quarter_conflict(qpath: &Path, parent: &str) -> Option<String> {
    let qset = mosaic::set_path(qpath);
    if let Some(dir) = qpath.parent() {
        for e in fs::read_dir(dir).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_file() && EXTENSIONS.contains(&extension(&p).as_str()) && mosaic::set_path(&p) == qset {
                return Some(format!("{} is there, whose set would have its name", e.file_name().to_string_lossy()));
            }
        }
    }
    if qset.exists() && quarter_parent(&qset).as_deref() != Some(parent) {
        let owner = Index::read(&qset).map(|i| i.source).unwrap_or_else(|_| "another file".to_string());
        return Some(format!("{} is the set of {}", qset.display(), owner));
    }
    None
}

/// A floating point picture too big for a set of one tile (the 64k Milky Way: 2.1 gigapixels, 12.9 GB of samples) is
/// read a strip of rows at a time and stored the usual way, cut into tiles that the game reads while it runs, as 8 bit
/// colour on a logarithmic scale (`Tone`; a picture: lossy). A first reading finds the white (only `EXR_CLIPPED` of the
/// samples are brighter) and the scale and the faint sky of the game's picture, and makes a copy of a
/// quarter of the size (a box of 4 x 4 pixels for each of its pixels) for the views that do not need every pixel, kept
/// as a set of its own (`quarter_of`) when the memory allows it.
fn convert_exr_tiled(path: &Path, policy: Policy, opts: &Options, log: &dyn Fn(&str)) -> io::Result<Summary> {
    let original = fs::metadata(path)?;
    let started = Instant::now();
    let probe = ExrSource::open(path, Tone { white: 1.0, reference: 1.0, soft: 0.01 })?;
    let (w, h) = (probe.layout.width, probe.layout.height);
    let quarter_bytes = (w / 4) as u64 * (h / 4) as u64 * 3 * 5;
    let quarter = w % 4 == 0 && h % 4 == 0 && w >= 64 && h >= 64 && quarter_bytes + (1 << 30) <= opts.budget;
    log(&format!(
        "  {}x{} floating point picture: read once for its brightness{}; every pixel of it is kept, in tiles",
        w,
        h,
        if quarter { " and for an extra copy of a quarter of its size for the wide views" } else { "" }
    ));
    let stats = probe.stats(quarter)?;
    let tone = Tone { white: stats.white, reference: stats.reference, soft: stats.soft };
    log(&format!(
        "  white {:.5} ({:.4} % of the samples are brighter); the game's picture takes {:.5} for white and its faint sky is {:.6}; {:.0} s",
        tone.white,
        stats.clipped * 100.0,
        tone.reference,
        tone.soft,
        started.elapsed().as_secs_f64()
    ));
    let runtime = Policy { runtime: true, ..policy };
    let companions = [(TONE_FILE, tone.json())];
    let qpath = quarter_of(path);
    let parent = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let revision = (original.len(), mosaic::mtime_ns(&original));
    if let Some(q) = stats.quarter {
        let data: Vec<u8> = q.iter().map(|&v| tone.sample(v)).collect();
        drop(q);
        if let Some(why) = quarter_conflict(&qpath, &parent) {
            log(&format!("  no copy of a quarter of the size: {} (it is left as it is)", why));
        } else {
            let source = MemSource { layout: Layout { width: w / 4, height: h / 4, ..probe.layout.clone() }, data };
            log(&format!("  the extra copy of a quarter of the size (for the wide views), {}:", mosaic::set_path(&qpath).display()));
            let mark = serde_json::json!({ "of": parent, "bytes": revision.0, "mtime_ns": revision.1 });
            let marked = [companions[0].clone(), (QUARTER_FILE, serde_json::to_vec(&mark).unwrap_or_default())];
            make_set(&qpath, &source, (source.data.len() as u64, None), runtime, opts, log, &marked)?;
        }
    }
    let source = ExrSource { lut: tone.lut(), ..probe };
    log(&format!("  the whole picture, every pixel ({}x{}):", w, h));
    let summary = make_set(path, &source, revision, runtime, opts, log, &companions)?;
    // a copy of an earlier revision of the picture (none was made of this one: the memory did not allow it) goes; only
    // the picture's own copy, never the set of another file
    let qset = mosaic::set_path(&qpath);
    if qset.exists() && quarter_parent(&qset).as_deref() == Some(parent.as_str()) && quarter_revision(&qset) != Some((revision.0, revision.1)) {
        log(&format!("  {} was made from an earlier {}: removed (the views use the whole picture instead)", qset.display(), parent));
        fs::remove_dir_all(&qset)?;
    }
    Ok(summary)
}

/// Makes the quarter-size copy of the floating point picture `ppath` (whose original is gone, or is the file its set
/// `pdir` was made from) again from that set, for a copy made before the copies named the revision of their picture: it
/// may be of another revision. Each pixel is the mean brightness of a box of 4 x 4 pixels of the set (its samples made
/// brightnesses again by its `Tone`), as the conversion makes it from the original, and the copy names the revision of
/// the set.
fn rebuild_quarter(ppath: &Path, pdir: &Path, pindex: &Index, opts: &Options, log: &dyn Fn(&str)) -> io::Result<Summary> {
    let tone_bytes = fs::read(pdir.join(TONE_FILE))?;
    let tone = Tone::read(pdir)?;
    let l = &pindex.layout;
    let (qw, qh) = (l.width / 4, l.height / 4);
    if l.channels != 3 || l.bits != 8 || l.width % 4 != 0 || l.height % 4 != 0 || (qw * qh) as u64 * 3 * 5 + (1 << 30) > opts.budget {
        return Err(unsupported("the set is not a picture whose quarter-size copy is made, or the memory does not allow it"));
    }
    let mosaic = Mosaic::open(pdir)?;
    let lut = tone.linear();
    let mut data = vec![0u8; qw * qh * 3];
    let (mut row, mut sum) = (vec![0u8; l.width * 3], vec![0f32; qw * 3]);
    for (qy, out) in data.chunks_exact_mut(qw * 3).enumerate() {
        sum.fill(0.0);
        for y in qy * 4..qy * 4 + 4 {
            mosaic.read_row(y, 0, l.width, &mut row)?;
            for (x, px) in row.chunks_exact(3).enumerate() {
                for c in 0..3 {
                    sum[x / 4 * 3 + c] += lut[px[c] as usize];
                }
            }
        }
        for (o, s) in out.iter_mut().zip(&sum) {
            *o = tone.sample(s / 16.0 * tone.reference);
        }
    }
    drop(mosaic);
    let parent = ppath.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let mark = serde_json::json!({ "of": parent, "bytes": pindex.source_bytes, "mtime_ns": pindex.source_mtime_ns });
    let source = MemSource { layout: Layout { width: qw, height: qh, ..l.clone() }, data };
    let policy = Policy { runtime: true, kind: pindex.kind, distance: pindex.distance as f32, effort: pindex.effort };
    make_set(&quarter_of(ppath), &source, (source.data.len() as u64, None), policy, opts, log, &[(TONE_FILE, tone_bytes), (QUARTER_FILE, serde_json::to_vec(&mark).unwrap_or_default())])
}

/// Width, height and number of components of a JPEG picture of 8 bit samples, read from its frame header.
fn jpeg_size(path: &Path) -> io::Result<(usize, usize, usize)> {
    let not_read = || unsupported("not a JPEG picture of 8 bit samples, grey or colour");
    let mut f = BufReader::new(fs::File::open(path)?);
    let mut soi = [0u8; 2];
    if f.read_exact(&mut soi).is_err() || soi != [0xFF, 0xD8] {
        return Err(not_read());
    }
    // the next marker: 0xFF and then its code (more 0xFF bytes are padding)
    let marker = |f: &mut BufReader<fs::File>| -> Option<u8> {
        let mut b = [0u8; 1];
        loop {
            f.read_exact(&mut b).ok()?;
            if b[0] == 0xFF {
                while b[0] == 0xFF {
                    f.read_exact(&mut b).ok()?;
                }
                return Some(b[0]);
            }
        }
    };
    loop {
        match marker(&mut f).ok_or_else(not_read)? {
            0x00 | 0x01 | 0xD0..=0xD8 => continue,
            // the picture ends, or its data begins, before there was a frame header
            0xD9 | 0xDA => return Err(not_read()),
            code => {
                let mut len = [0u8; 2];
                f.read_exact(&mut len).map_err(|_| not_read())?;
                let len = u16::from_be_bytes(len) as usize;
                let mut seg = vec![0u8; len.checked_sub(2).ok_or_else(not_read)?];
                f.read_exact(&mut seg).map_err(|_| not_read())?;
                if matches!(code, 0xC0..=0xC2) {
                    if seg.len() < 6 || seg[0] != 8 {
                        return Err(not_read());
                    }
                    let (h, w, c) = (u16::from_be_bytes([seg[1], seg[2]]) as usize, u16::from_be_bytes([seg[3], seg[4]]) as usize, seg[5] as usize);
                    return if w > 0 && h > 0 && (c == 1 || c == 3) { Ok((w, h, c)) } else { Err(not_read()) };
                }
            }
        }
    }
}

/// The JPEG file that `djxl` makes from the tile must be the original, byte for byte.
fn jpeg_proof(original: &Path, tile: &Path, work: &Path, threads: u8) -> io::Result<()> {
    let back = work.join("back.jpg");
    jxl::decode_to_file(tile, &back, threads)?;
    if !same_bytes(original, &back)? {
        return Err(bad("the JPEG file made from the set is not the original"));
    }
    Ok(())
}

/// A JPEG picture is already compressed, with loss: the JPEG XL file keeps its data as it is (that is a smaller file, not
/// a different picture) and gives the very same JPEG file back, which is what the proof checks.
fn convert_jpeg(path: &Path, opts: &Options, log: &dyn Fn(&str)) -> io::Result<Summary> {
    let (w, h, channels) = jpeg_size(path)?;
    one_tile_set(path, opts, |tile, work, threads| {
        log(&format!("  {}x{} JPEG picture of {} channels: stored without a change, one tile", w, h, channels));
        let part = tile.with_extension("part");
        jxl::transcode_jpeg(path, &part, 7, threads)?;
        fs::rename(&part, tile)?;
        jpeg_proof(path, tile, work, threads)?;
        let img = jxl::decode_image(tile)?;
        if (img.w, img.h, img.bits) != (w, h, 8) || img.channels != channels {
            return Err(unsupported("the picture of the set is not the picture of the JPEG file"));
        }
        let layout = Layout { width: w, height: h, channels, bits: 8, sample_format: 1, nodata: None, pixel_scale: None, tiepoint: None };
        let verified = Verified { exact: true, mean_error: 0.0, max_error: 0, samples: (w * h * channels) as u64 };
        Ok(Made { kind: Kind::Lossless, distance: 0.0, effort: 7, layout, verified, companions: Vec::new() })
    })
}

const FITS_BLOCK: usize = 2880;
/// The header of a FITS image, as the set keeps it.
pub const FITS_HEADER: &str = "fits_header.txt";

/// The header of a FITS file that holds one image of 32 bit floating point samples and nothing else: the length of the
/// header (in whole blocks), the width and the height.
fn fits_image(bytes: &[u8]) -> io::Result<(usize, usize, usize)> {
    let (mut simple, mut bitpix, mut naxis, mut n1, mut n2, mut cards, mut ended) = (false, 0i64, -1i64, 0usize, 0usize, 0usize, false);
    for card in bytes.chunks_exact(80).take(36 * 64) {
        cards += 1;
        let key = String::from_utf8_lossy(&card[..8]).trim_end().to_string();
        if key == "END" {
            ended = true;
            break;
        }
        if &card[8..10] != b"= " {
            continue;
        }
        let text = String::from_utf8_lossy(&card[10..]).to_string();
        let value = text.split('/').next().unwrap_or("").trim();
        match key.as_str() {
            "SIMPLE" => simple = value == "T",
            "BITPIX" => bitpix = value.parse().unwrap_or(0),
            "NAXIS" => naxis = value.parse().unwrap_or(-1),
            "NAXIS1" => n1 = value.parse().unwrap_or(0),
            "NAXIS2" => n2 = value.parse().unwrap_or(0),
            _ => {}
        }
    }
    if !(ended && simple && bitpix == -32 && naxis == 2 && n1 > 0 && n2 > 0) {
        return Err(unsupported("not a FITS file with one image of 32 bit floating point samples"));
    }
    let head = cards.div_ceil(FITS_BLOCK / 80) * FITS_BLOCK;
    let data = n1.checked_mul(n2).and_then(|n| n.checked_mul(4)).ok_or_else(|| unsupported("a FITS image of this size"))?;
    if head.checked_add(data.div_ceil(FITS_BLOCK) * FITS_BLOCK) != Some(bytes.len()) {
        return Err(unsupported("a FITS file that holds more than its first image, or is cut short"));
    }
    Ok((head, n1, n2))
}

/// The file the set stands for, made from the tile and the header the set keeps (header, samples as FITS writes them,
/// padding), must be the original, byte for byte: so every sample, the NaNs and the signs of the zeros included, has come
/// back, and the header that the set holds is the one of the file.
fn fits_proof(original: &[u8], header: &[u8], tile: &Path, work: &Path, threads: u8) -> io::Result<()> {
    let back = work.join("back.pfm");
    jxl::decode_to_file(tile, &back, threads)?;
    let (_, _, rows) = jxl::read_pfm(&back)?;
    let mut file = header.to_vec();
    rows.chunks_exact(4).for_each(|s| file.extend_from_slice(&[s[3], s[2], s[1], s[0]]));
    file.resize(original.len(), 0);
    if file != original {
        return Err(bad("the FITS file made from the set is not the original"));
    }
    Ok(())
}

/// A FITS image is numbers (a map of reflectances): they are stored as 32 bit floating point, without any change, in a
/// set of one tile, with the header of the file kept beside it.
fn convert_fits(path: &Path, opts: &Options, log: &dyn Fn(&str)) -> io::Result<Summary> {
    if fs::metadata(path)?.len() > opts.budget / 16 {
        return Err(unsupported("a FITS image this big is not converted within the memory budget"));
    }
    let original = fs::read(path)?;
    let (head, w, h) = fits_image(&original)?;
    one_tile_set(path, opts, |tile, work, threads| {
        log(&format!("  {}x{} FITS image of 32 bit floating point samples: lossless, one tile", w, h));
        let mut rows = Vec::with_capacity(w * h * 4);
        original[head..head + w * h * 4].chunks_exact(4).for_each(|s| rows.extend_from_slice(&[s[3], s[2], s[1], s[0]]));
        let pfm = work.join("q.pfm");
        jxl::write_pfm(&pfm, w, h, &rows)?;
        let part = tile.with_extension("part");
        let status = jxl::spawn_encode_q(&pfm, &part, Quality::Lossless, 7, threads, Stdio::null())?.wait()?;
        if !status.success() {
            return Err(bad(format!("the encoder failed ({})", status)));
        }
        fs::rename(&part, tile)?;
        fits_proof(&original, &original[..head], tile, work, threads)?;
        let layout = Layout { width: w, height: h, channels: 1, bits: 32, sample_format: 3, nodata: None, pixel_scale: None, tiepoint: None };
        let verified = Verified { exact: true, mean_error: 0.0, max_error: 0, samples: (w * h) as u64 };
        Ok(Made { kind: Kind::Lossless, distance: 0.0, effort: 7, layout, verified, companions: vec![(FITS_HEADER, original[..head].to_vec())] })
    })
}

/// Reads a set that an earlier run made back against the original once more, as the last check before the original is
/// deleted.
fn reverify(path: &Path, set: &Path, index: &Index, opts: &Options) -> io::Result<Verified> {
    let ext = extension(path);
    if !matches!(ext.as_str(), "exr" | "jpg" | "jpeg" | "fits" | "fit" | "fts") {
        return verify(set, &*open_source(path, opts.budget)?, index.kind);
    }
    if ext == "exr" && index.layout.bits == 8 {
        // a set cut into tiles of 8 bit colour (`convert_exr_tiled`)
        return verify(set, &ExrSource::open(path, Tone::read(set)?)?, index.kind);
    }
    let work = partial_dir(set).join("_work");
    let _ = fs::remove_dir_all(&work);
    fs::create_dir_all(&work)?;
    let (tile, threads) = (set.join(mosaic::tile_name(0, 0, 0)), opts.jobs.clamp(1, 8) as u8);
    let proof = match ext.as_str() {
        "exr" => exr_proof(path, &tile, &work, threads),
        "jpg" | "jpeg" => jpeg_proof(path, &tile, &work, threads).map(|_| index.verified.clone().unwrap_or(Verified { exact: true, mean_error: 0.0, max_error: 0, samples: 0 })),
        _ => fs::read(path).and_then(|bytes| {
            // the header comes from the set, which is what restores the file once the original is gone
            let header = fs::read(set.join(FITS_HEADER))?;
            fits_proof(&bytes, &header, &tile, &work, threads)?;
            Ok(index.verified.clone().unwrap_or(Verified { exact: true, mean_error: 0.0, max_error: 0, samples: 0 }))
        }),
    };
    let _ = fs::remove_dir_all(partial_dir(set));
    proof
}

/// Converts one raster into the set next to it (`mosaic::set_path`) and proves the set good. The original is not
/// touched.
fn convert_one(path: &Path, policy: Policy, opts: &Options, log: &dyn Fn(&str)) -> io::Result<Summary> {
    match extension(path).as_str() {
        "exr" => return convert_exr(path, policy, opts, log),
        "jpg" | "jpeg" => return convert_jpeg(path, opts, log),
        "fits" | "fit" | "fts" => return convert_fits(path, opts, log),
        _ => {}
    }
    let original = fs::metadata(path)?;
    let source = open_source(path, opts.budget)?;
    if policy.kind == Kind::Lossless && source.expanded() {
        return Err(unsupported("the values of this PNG (a palette, a transparent colour or samples of fewer than 8 bits) would be replaced by the colours and the 8 bit samples that reading it gives"));
    }
    make_set(path, &*source, (original.len(), mosaic::mtime_ns(&original)), policy, opts, log, &[])
}

/// Makes the set of `path` (`mosaic::set_path`) from the rows of `source` and proves it, tile by tile and then as a whole
/// through the reader of the game. `original` is the size and the time of the last change of the file the set stands
/// for; `companions` are files that go into the set besides its tiles.
#[allow(clippy::too_many_arguments)]
fn make_set(path: &Path, source: &dyn Source, original: (u64, Option<u64>), policy: Policy, opts: &Options, log: &dyn Fn(&str), companions: &[(&str, Vec<u8>)]) -> io::Result<Summary> {
    let l = source.layout().clone();
    if policy.kind == Kind::Lossy && l.bits != 8 {
        return Err(unsupported("a lossy conversion of 16 bit samples is not offered"));
    }
    let offset = if l.bits == 16 && l.sample_format == 2 { 32768 } else { 0 };
    let nodata = match (policy.kind, l.nodata) {
        (Kind::Lossy, Some(v)) if (0.0..=255.0).contains(&v) && v.fract() == 0.0 => Some(v as u8),
        _ => None,
    };
    let effort = match (policy.effort, policy.kind, l.bits) {
        (0, Kind::Lossless, 8) => 5,
        (0, _, _) => 7,
        (e, _, _) => e,
    };
    let stored = l.channels + nodata.is_some() as usize;
    let tile_limit = if policy.runtime { mosaic::RUNTIME_TILE_PIXELS.min(opts.tile_pixels) } else { opts.tile_pixels };
    let plan = mosaic::plan(&l, stored, tile_limit, opts.budget, opts.jobs)?;
    let n = 1usize << plan.depth;
    let set = mosaic::set_path(path);
    let out = partial_dir(&set);
    let _ = fs::remove_dir_all(&out);
    let work = out.join("_work");
    fs::create_dir_all(&work)?;
    log(&format!(
        "  {}x{} {} channels of {} bits, {}: {}x{} tiles, {} at a time (a worker needs {:.0} MB, a strip of rows {:.0} MB, of {:.1} GB)",
        l.width,
        l.height,
        l.channels,
        l.bits,
        match policy.kind {
            Kind::Lossless => "lossless".to_string(),
            Kind::Lossy => format!("lossy, distance {}", policy.distance),
        },
        n,
        n,
        plan.workers,
        plan.worker_bytes as f64 / 1e6,
        plan.band_bytes as f64 / 1e6,
        opts.budget as f64 / 1e9
    ));
    let started = Instant::now();
    let tiles: Mutex<Vec<Option<Tile>>> = Mutex::new(vec![None; n * n]);
    let failure: Mutex<Option<io::Error>> = Mutex::new(None);
    let stop = AtomicBool::new(false);
    let job = Job { source, plan: &plan, policy, effort, offset, nodata, work: &work, out: &out };
    let mut band = Vec::new();
    let result = (|| -> io::Result<()> {
        for j in 0..n {
            source.rows(plan.by[j], plan.by[j + 1] - plan.by[j], &mut band)?;
            let next = AtomicUsize::new(0);
            std::thread::scope(|s| {
                for _ in 0..plan.workers.min(n) {
                    s.spawn(|| loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        if i >= n || stop.load(Ordering::Relaxed) {
                            break;
                        }
                        match job.tile(&band, i, j) {
                            Ok(t) => tiles.lock().unwrap_or_else(|e| e.into_inner())[j * n + i] = Some(t),
                            Err(e) => {
                                stop.store(true, Ordering::Relaxed);
                                failure.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert(e);
                            }
                        }
                    });
                }
            });
            if let Some(e) = failure.lock().unwrap_or_else(|e| e.into_inner()).take() {
                return Err(e);
            }
            if n > 1 && (j + 1) % (n / 8).max(1) == 0 {
                log(&format!("  {} of {} rows of tiles, {:.0} s", j + 1, n, started.elapsed().as_secs_f64()));
            }
        }
        Ok(())
    })();
    drop(band);
    let finish = result.and_then(|_| {
        let tiles: Vec<Tile> = tiles.into_inner().unwrap_or_else(|e| e.into_inner()).into_iter().collect::<Option<_>>().ok_or_else(|| bad("a tile is missing"))?;
        let mut index = Index {
            source: path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(),
            source_bytes: original.0,
            source_mtime_ns: original.1,
            kind: policy.kind,
            distance: shown(policy.distance),
            effort,
            layout: l.clone(),
            offset,
            depth: plan.depth,
            tiles,
            verified: None,
            complete: true,
            workers: plan.workers,
            budget: opts.budget,
        };
        let _ = fs::remove_dir_all(&work);
        for (name, content) in companions {
            fs::write(out.join(name), content)?;
        }
        index.write(&out)?;
        log(&format!("  made in {:.0} s; reading the whole set back and comparing it with the original", started.elapsed().as_secs_f64()));
        let verified = verify(&out, source, policy.kind)?;
        if policy.kind == Kind::Lossless && !verified.exact {
            return Err(bad("a lossless set does not read back as the original"));
        }
        index.verified = Some(verified.clone());
        index.write(&out)?;
        // the folder gets its name only now: a set that is there is a set that was proven
        if set.exists() {
            fs::remove_dir_all(&set)?;
        }
        fs::rename(&out, &set)?;
        let set_bytes = index.tiles.iter().map(|t| t.bytes).sum::<u64>();
        Ok(Summary { source_bytes: index.source_bytes, set_bytes, kind: policy.kind, depth: plan.depth, tiles: n * n, verified })
    });
    if finish.is_err() {
        let _ = fs::remove_dir_all(&out);
    }
    finish
}

/// What became of one raster.
#[derive(Clone, Debug)]
pub enum Status {
    /// Converted now.
    Converted(Summary),
    /// A whole set was there already.
    Already,
    /// Left as it is, with the reason.
    Kept(String),
    Failed(String),
}

/// One raster and what became of it.
#[derive(Clone, Debug)]
pub struct Outcome {
    pub rel: String,
    pub status: Status,
    /// The original was deleted.
    pub deleted: bool,
}

const EXTENSIONS: [&str; 9] = ["tif", "tiff", "png", "exr", "jpg", "jpeg", "fits", "fit", "fts"];

/// The rasters of the data folder that are converted: files of these kinds outside the folders of the tile stores, the
/// scratch folder and the sets themselves, as paths below the folder (with `/`), sorted.
pub fn discover(data: &Path) -> Vec<String> {
    fn walk(dir: &Path, rel: &str, out: &mut Vec<String>) {
        let Ok(entries) = fs::read_dir(dir) else { return };
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().to_string();
            let path = e.path();
            let rel = if rel.is_empty() { name.clone() } else { format!("{}/{}", rel, name) };
            if path.is_dir() {
                if matches!(name.as_str(), "_work" | "ctx") || name.ends_with(".jxlset") || name.ends_with(".partial") {
                    continue;
                }
                walk(&path, &rel, out);
            } else if path.extension().and_then(|x| x.to_str()).is_some_and(|x| EXTENSIONS.contains(&x.to_ascii_lowercase().as_str())) {
                out.push(rel);
            }
        }
    }
    let mut out = Vec::new();
    walk(data, "", &mut out);
    out.sort();
    out
}

/// Deletes an original and the statistics file that GDAL leaves beside it.
fn delete_original(path: &Path) -> io::Result<()> {
    fs::remove_file(path)?;
    let mut aux = path.as_os_str().to_os_string();
    aux.push(".aux.xml");
    let _ = fs::remove_file(PathBuf::from(aux));
    Ok(())
}

/// The size and the time of a file: what tells that a file was replaced while a set was made and proven.
fn stamp_of(path: &Path) -> Option<(u64, std::time::SystemTime)> {
    fs::metadata(path).and_then(|m| Ok((m.len(), m.modified()?))).ok()
}

/// The file whose whole set stands where the set of `path` would. A set belongs to the file it was made from, which may be
/// gone (it is deleted once its set is proven): the set of another file is not replaced.
fn other_owner(path: &Path) -> Option<String> {
    let name = path.file_name()?.to_string_lossy().to_string();
    if let Some(parent) = quarter_parent(&mosaic::set_path(path)) {
        // the quarter-size copy of a floating point picture, which a file of its name did not make
        return Some(format!("{} (its copy of a quarter of the size)", parent));
    }
    let index = Index::read(&mosaic::set_path(path)).ok()?;
    (index.complete && index.source != name).then_some(index.source)
}

/// Converts what in `data` is not converted yet (all the rasters that `discover` finds, or those whose path contains one
/// of `only`), and, unless `opts.keep_source`, deletes the originals whose sets are proven good: a set that was made
/// earlier and is whole is trusted if it was verified and was made from a file of this name and size.
pub fn run(data: &Path, only: &[String], opts: &Options, log: &dyn Fn(&str)) -> Vec<Outcome> {
    let mut outcomes = Vec::new();
    let mut taken: std::collections::HashMap<PathBuf, String> = std::collections::HashMap::new();
    for rel in discover(data).into_iter().filter(|r| only.is_empty() || only.iter().any(|o| r.contains(o.as_str()))) {
        let path = data.join(&rel);
        // two pictures that differ only in their extension would share a set
        if let Some(other) = taken.insert(mosaic::set_path(&path), rel.clone()) {
            log(&format!("{}: FAILED: its set would have the name of the set of {} (the original is kept)", rel, other));
            outcomes.push(Outcome { rel, status: Status::Failed(format!("its set would have the name of the set of {}", other)), deleted: false });
            continue;
        }
        let size = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        let stamp = stamp_of(&path);
        let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        // a floating point file of numbers is kept as it is (`convert_exr`): a set that an earlier version made of it is
        // not the file
        let numbers = extension(&path) == "exr" && policy(&rel).kind == Kind::Lossless;
        let earlier = mosaic::whole_set(&path).filter(|(set, i)| !numbers && quarter_parent(set).is_none() && i.verified.as_ref().is_some_and(|v| v.exact || i.kind == Kind::Lossy) && i.source == name && i.source_bytes == size);
        log(&format!("{} ({:.1} MB)", rel, size as f64 / 1e6));
        let known = match earlier {
            Some(_) if opts.keep_source => {
                log("  already converted and proven");
                Some(Status::Already)
            }
            Some((set, index)) => {
                log("  already converted and proven");
                // the original is about to go: the set is read back against it once more
                log("  reading the set back against the original before it is deleted");
                match reverify(&path, &set, &index, opts) {
                    Ok(_) => Some(Status::Already),
                    Err(e) => {
                        // the original is the raster: a set that does not give it back must not stand for it any longer
                        log(&format!("  the set of an earlier run does not read back as the original ({}): it is made again from the original", e));
                        match fs::remove_dir_all(&set) {
                            Ok(()) => None,
                            Err(r) => Some(Status::Failed(format!("the set of an earlier run does not read back as the original ({}), and it could not be removed: {}", e, r))),
                        }
                    }
                }
            }
            None => {
                // a set of this name that does not stand for the file now there was made from an earlier file: the file is
                // the raster, and the old set must not come back once the file is gone
                let set = mosaic::set_path(&path);
                if Index::read(&set).is_ok_and(|i| i.source == name) && quarter_parent(&set).is_none() {
                    log(if numbers { "  its set keeps less than the file: it is removed" } else { "  its set was made from an earlier file of this name: it is made again" });
                    let _ = fs::remove_dir_all(&set);
                }
                None
            }
        };
        let mut status = if let Some(known) = known {
            known
        } else if let Some(owner) = other_owner(&path) {
            log(&format!("  FAILED: its set is the set of {}, whose original may be gone (the original is kept)", owner));
            Status::Failed(format!("its set is the set of {}, which is not replaced", owner))
        } else {
            match convert_one(&path, policy(&rel), opts, log) {
                Ok(s) => {
                    log(&format!(
                        "  {} MB -> {} MB, {}, {} tiles; {}",
                        size / 1_000_000,
                        s.set_bytes / 1_000_000,
                        s.kind.name(),
                        s.tiles,
                        if s.verified.exact { "every sample read back exactly".to_string() } else { format!("mean error {:.2}, largest {}", s.verified.mean_error, s.verified.max_error) }
                    ));
                    Status::Converted(s)
                }
                Err(e) if e.kind() == io::ErrorKind::Unsupported => {
                    log(&format!("  kept as it is: {}", e));
                    Status::Kept(e.to_string())
                }
                Err(e) => {
                    log(&format!("  FAILED: {} (the original is kept)", e));
                    Status::Failed(e.to_string())
                }
            }
        };
        let mut deleted = false;
        if !opts.keep_source && matches!(status, Status::Converted(_) | Status::Already) {
            // the proof took a while, and the file may have been replaced (downloaded again) meanwhile
            if stamp_of(&path) != stamp {
                log("  the original changed while its set was proven (the original is kept)");
                status = Status::Failed("the original changed while its set was proven".to_string());
            } else {
                match delete_original(&path) {
                    Ok(()) => {
                        deleted = true;
                        log("  original deleted");
                    }
                    Err(e) => log(&format!("  the original could not be deleted: {}", e)),
                }
            }
        }
        outcomes.push(Outcome { rel, status, deleted });
    }
    // a quarter-size copy made before the copies named the revision of their picture is not used (`quarter_fits`): it is
    // made again from the set of its picture, whose original is usually gone
    let mut copies = sets(data);
    for rel in only {
        if rel.ends_with("_quarter.jxlset") && !copies.contains(rel) && !data.join(rel).exists()
            && Path::new(rel).components().all(|c| matches!(c, std::path::Component::Normal(_))) {
            copies.push(rel.clone());
        }
    }
    for rel in copies {
        let qset = data.join(&rel);
        let parent = if qset.exists() {
            quarter_parent(&qset)
        } else {
            qset.file_name().and_then(|n| n.to_str()).and_then(|n| n.strip_suffix("_quarter.jxlset")).map(|stem| format!("{}.exr", stem))
        };
        let Some(parent) = parent.filter(|p| !p.is_empty() && Path::new(p).file_name() == Some(p.as_ref())) else { continue };
        let ppath = qset.with_file_name(&parent);
        let prel = Path::new(&rel).with_file_name(&parent).to_string_lossy().to_string();
        if !(only.is_empty() || only.iter().any(|o| rel.contains(o.as_str()) || prel.contains(o.as_str()))) || mosaic::set_path(&quarter_of(&ppath)) != qset {
            continue;
        }
        let Some((pdir, pindex)) = mosaic::whole_set(&ppath).filter(|(d, _)| d.join(TONE_FILE).is_file()) else { continue };
        if quarter_fits(&qset, &parent, Some((&pdir, &pindex))) && mosaic::whole_set(&quarter_of(&ppath)).is_some() {
            continue;
        }
        log(&format!("{}: stale quarter, making it again from the set of {}", rel, prel));
        let status = match quarter_conflict(&quarter_of(&ppath), &parent).map_or_else(|| rebuild_quarter(&ppath, &pdir, &pindex, opts, log), |why| Err(bad(why))) {
            Ok(s) => Status::Converted(s),
            Err(e) => {
                log(&format!("  FAILED: {} (the copy is not used)", e));
                Status::Failed(e.to_string())
            }
        };
        outcomes.push(Outcome { rel, status, deleted: false });
    }
    outcomes
}

/// The sets of the data folder (their folders, `*.jxlset`) as paths below it, sorted.
pub fn sets(data: &Path) -> Vec<String> {
    fn walk(dir: &Path, rel: &str, out: &mut Vec<String>) {
        let Ok(entries) = fs::read_dir(dir) else { return };
        for e in entries.flatten() {
            let (name, path) = (e.file_name().to_string_lossy().to_string(), e.path());
            let rel = if rel.is_empty() { name.clone() } else { format!("{}/{}", rel, name) };
            if !path.is_dir() || matches!(name.as_str(), "_work" | "ctx") || name.ends_with(".partial") {
                continue;
            }
            if name.ends_with(&format!(".{}", mosaic::SUFFIX)) {
                out.push(rel);
            } else {
                walk(&path, &rel, out);
            }
        }
    }
    let mut out = Vec::new();
    walk(data, "", &mut out);
    out.sort();
    out
}

fn human(bytes: u64) -> String {
    if bytes >= 1_000_000_000 {
        format!("{:.2} GB", bytes as f64 / 1e9)
    } else {
        format!("{:.1} MB", bytes as f64 / 1e6)
    }
}

/// `marsrover convert-data [--list] [--keep-source] [--budget-gb N] [--jobs N] [PATTERN...]`; returns the exit status.
pub fn command(args: &[String], data: &Path) -> i32 {
    let mut opts = Options::default();
    let (mut list, mut only) = (false, Vec::new());
    let mut it = args.iter();
    while let Some(a) = it.next() {
        match a.as_str() {
            "--list" => list = true,
            "--keep-source" => opts.keep_source = true,
            "--budget-gb" => {
                // the memory cap of this command (`--memory-cap`), under its older name
                match it.next().map(|v| crate::memcap::parse_gb(v)) {
                    Some(Ok(b)) => opts.budget = b,
                    Some(Err(e)) => {
                        eprintln!("convert-data: {}: {}\n\n{}", a, e, crate::cli::USAGE);
                        return 2;
                    }
                    None => {
                        eprintln!("convert-data: {} needs a number of GB, at least {}\n\n{}", a, crate::memcap::MIN_GB, crate::cli::USAGE);
                        return 2;
                    }
                }
            }
            "--jobs" => {
                let Some(v) = it.next().and_then(|v| v.parse::<f64>().ok()).filter(|v| v.is_finite() && *v >= 1.0) else {
                    eprintln!("convert-data: {} needs a number, at least 1\n\n{}", a, crate::cli::USAGE);
                    return 2;
                };
                opts.jobs = v as usize;
            }
            o if o.starts_with("--") => {
                eprintln!("convert-data: unknown option {}\n\n{}", o, crate::cli::USAGE);
                return 2;
            }
            pattern => only.push(pattern.to_string()),
        }
    }
    let wanted = |rel: &String| only.is_empty() || only.iter().any(|o| rel.contains(o.as_str()));
    if list {
        println!("raster images to store as JPEG XL in {}:", data.display());
        for rel in discover(data).into_iter().filter(wanted) {
            let p = policy(&rel);
            let how = match p.kind {
                Kind::Lossless => "lossless".to_string(),
                Kind::Lossy => format!("lossy, distance {}", p.distance),
            };
            println!("  {:<64} {:>10}  {}", rel, human(fs::metadata(data.join(&rel)).map(|m| m.len()).unwrap_or(0)), how);
        }
        println!("sets (JPEG XL) that are there:");
        for rel in sets(data).into_iter().filter(wanted) {
            let line = match Index::read(&data.join(&rel)) {
                Ok(i) => {
                    let whole = i.check_whole(&data.join(&rel)).is_ok();
                    let proof = match &i.verified {
                        Some(v) if v.exact => "every sample read back exactly".to_string(),
                        Some(v) => format!("mean error {:.2}, largest {}", v.mean_error, v.max_error),
                        None => "not proven".to_string(),
                    };
                    format!("{:>10}  {}, {} tiles, made from {} ({}); {}{}", human(i.tiles.iter().map(|t| t.bytes).sum()), i.kind.name(), i.tiles.len(), i.source, human(i.source_bytes), proof, if whole { "" } else { "; INCOMPLETE" })
                }
                Err(e) => format!("not a set: {}", e),
            };
            println!("  {:<64} {}", rel, line);
        }
        return 0;
    }
    if !jxl::tools_available() {
        eprintln!("convert-data needs the JPEG XL tools cjxl and djxl (libjxl-tools, libjxl or jpeg-xl)");
        return 1;
    }
    let started = Instant::now();
    let outcomes = run(data, &only, &opts, &|m| println!("{}", m));
    let (mut converted, mut failed, mut deleted) = (0, 0, 0);
    let (mut from, mut to) = (0u64, 0u64);
    for o in &outcomes {
        deleted += o.deleted as usize;
        match &o.status {
            Status::Converted(s) => {
                converted += 1;
                from += s.source_bytes;
                to += s.set_bytes;
            }
            Status::Failed(_) => failed += 1,
            _ => {}
        }
    }
    println!("convert-data: {} rasters, {} converted now ({} -> {}), {} originals deleted, {} failed, {:.0} s", outcomes.len(), converted, human(from), human(to), deleted, failed, started.elapsed().as_secs_f64());
    for o in &outcomes {
        match &o.status {
            Status::Kept(why) => println!("  kept as it is: {}: {}", o.rel, why),
            Status::Failed(why) => println!("  FAILED: {}: {} (the original is kept)", o.rel, why),
            _ => {}
        }
    }
    (failed > 0) as i32
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geo::tests::write_global_raster;
    use crate::geo::{GeoRaster, DEM_FILE, MDIM_FILE, THEMIS_DAY_FILE, THEMIS_NIGHT_FILE};
    use crate::tiff::tests::{lzw_picture, make_tiff, unhex, LZW_GRAY16, LZW_RGB, LZW_RGB_PLANAR};

    fn tools() -> bool {
        let ok = jxl::tools_available();
        if !ok {
            eprintln!("skipped: cjxl/djxl missing");
        }
        ok
    }

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("marsrover_convert_{}_{}", std::process::id(), name));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn put(dir: &Path, rel: &str, bytes: &[u8]) -> PathBuf {
        let path = dir.join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, bytes).unwrap();
        path
    }

    /// Options that cut a small picture into tiles of at most `pixels` pixels.
    fn options(pixels: u64) -> Options {
        Options { budget: mosaic::DEFAULT_BUDGET, jobs: 4, keep_source: false, tile_pixels: pixels }
    }

    fn quiet(_: &str) {}

    fn noise(i: usize) -> u32 {
        ((i as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 33) as u32
    }

    fn summary(o: &Outcome) -> &Summary {
        match &o.status {
            Status::Converted(s) => s,
            other => panic!("{}: {:?}", o.rel, other),
        }
    }

    /// Adds the GDAL_NODATA tag (an ASCII number) to the single directory of a little-endian TIFF.
    fn with_nodata(mut t: Vec<u8>, text: &str) -> Vec<u8> {
        let ifd = u32::from_le_bytes(t[4..8].try_into().unwrap()) as usize;
        let n = u16::from_le_bytes(t[ifd..ifd + 2].try_into().unwrap()) as usize;
        let entries = t[ifd + 2..ifd + 2 + n * 12].to_vec();
        let mut ascii = text.as_bytes().to_vec();
        ascii.push(0);
        // up to four bytes are kept in the entry itself, more lie elsewhere in the file
        let value = if ascii.len() <= 4 {
            ascii.resize(4, 0);
            [ascii[0], ascii[1], ascii[2], ascii[3]]
        } else {
            let off = t.len() as u32;
            t.extend_from_slice(&ascii);
            while t.len() % 2 == 1 {
                t.push(0);
            }
            off.to_le_bytes()
        };
        let new_ifd = t.len() as u32;
        t[4..8].copy_from_slice(&new_ifd.to_le_bytes());
        t.extend_from_slice(&((n + 1) as u16).to_le_bytes());
        t.extend_from_slice(&entries);
        for v in [42113u16, 2] {
            t.extend_from_slice(&v.to_le_bytes());
        }
        t.extend_from_slice(&(text.len() as u32 + 1).to_le_bytes());
        t.extend_from_slice(&value);
        t.extend_from_slice(&0u32.to_le_bytes());
        t
    }

    /// Adds one tag (its type, count and bytes) to the single directory of a little-endian TIFF.
    fn with_tag(mut t: Vec<u8>, tag: u16, typ: u16, count: u32, mut value: Vec<u8>) -> Vec<u8> {
        let ifd = u32::from_le_bytes(t[4..8].try_into().unwrap()) as usize;
        let n = u16::from_le_bytes(t[ifd..ifd + 2].try_into().unwrap()) as usize;
        let entries = t[ifd + 2..ifd + 2 + n * 12].to_vec();
        // up to four bytes are kept in the entry itself, more lie elsewhere in the file
        let field = if value.len() <= 4 {
            value.resize(4, 0);
            [value[0], value[1], value[2], value[3]]
        } else {
            let off = t.len() as u32;
            t.extend_from_slice(&value);
            while t.len() % 2 == 1 {
                t.push(0);
            }
            off.to_le_bytes()
        };
        let new_ifd = t.len() as u32;
        t[4..8].copy_from_slice(&new_ifd.to_le_bytes());
        t.extend_from_slice(&((n + 1) as u16).to_le_bytes());
        t.extend_from_slice(&entries);
        for v in [tag, typ] {
            t.extend_from_slice(&v.to_le_bytes());
        }
        t.extend_from_slice(&count.to_le_bytes());
        t.extend_from_slice(&field);
        t.extend_from_slice(&0u32.to_le_bytes());
        t
    }

    fn write_png(path: &Path, (w, h): (usize, usize), color: png::ColorType, depth: png::BitDepth, data: &[u8]) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let mut enc = png::Encoder::new(io::BufWriter::new(fs::File::create(path).unwrap()), w as u32, h as u32);
        enc.set_color(color);
        enc.set_depth(depth);
        enc.write_header().unwrap().write_image_data(data).unwrap();
    }

    /// Every row of the set, whole and in windows that begin and end anywhere (across the cuts), against `want`.
    fn assert_reads(set: &Path, want: &[u8], (w, h): (usize, usize), bpp: usize) {
        let m = Mosaic::open(set).unwrap();
        let mut row = vec![0u8; w * bpp];
        for y in 0..h {
            m.read_row(y, 0, w, &mut row).unwrap();
            assert!(row == want[y * w * bpp..(y + 1) * w * bpp], "{}: row {}", set.display(), y);
        }
        for k in 0..200usize {
            let (y, x0) = (noise(k) as usize % h, noise(k + 1000) as usize % w);
            let n = 1 + noise(k + 2000) as usize % (w - x0);
            let mut part = vec![0u8; n * bpp];
            m.read_row(y, x0, n, &mut part).unwrap();
            assert!(part == want[(y * w + x0) * bpp..(y * w + x0 + n) * bpp], "{}: {} pixels at ({}, {})", set.display(), n, x0, y);
        }
    }

    #[test]
    fn what_the_pixels_mean_decides_between_lossy_and_lossless() {
        for rel in [DEM_FILE, THEMIS_DAY_FILE, THEMIS_NIGHT_FILE, "bodies/moon/lola_albedo_1064nm_10ppd.tif", "bodies/maps/moon_tday.png", "bodies/maps/earth_tnight.png", "bodies/maps/gibs_viirs_bt_i5_day_20210621.png", "bodies/venus/dem_magellan_gtdr_4641m.tif", "bodies/maps/venus_elev.png", "elsewhere/unknown.tif", "bodies/earth/truecolor.jpg", "bodies/jupiter/opal_2017a_f467m.fits"] {
            assert_eq!(policy(rel).kind, Kind::Lossless, "{}", rel);
        }
        for rel in [MDIM_FILE, "bodies/mercury/mercury_color.tif", "bodies/maps/mars_nir.png", "sky/milkyway_4k.png", "sky/milkyway_2020_16k.exr", "bodies/venus/magellan_c3mdir_radar_2025m.tif", "bodies/maps/venus_radar.png"] {
            assert_eq!(policy(rel).kind, Kind::Lossy, "{}", rel);
        }
        // what the game samples while it runs is cut small for fast reading, the pictures of the bodies are not
        assert!(policy(DEM_FILE).runtime && policy(THEMIS_DAY_FILE).runtime && policy(MDIM_FILE).runtime);
        assert!(!policy("bodies/maps/mars_nir.png").runtime && !policy("sky/milkyway_4k.png").runtime);
        // the native maps of the bodies are read in tiles while the game runs: the relief exactly, the pictures as pictures
        assert!(policy("bodies/maps/earth_native_vis.png").runtime && policy("bodies/maps/earth_native_vis.png").kind == Kind::Lossy);
        assert!(policy("bodies/maps/ceres_native_elev.png").runtime && policy("bodies/maps/ceres_native_elev.png").kind == Kind::Lossless);
        // the colour mosaic is held finer than a texture of a body, the sky finer still
        assert!(policy(MDIM_FILE).distance < policy("bodies/x.tif").distance && policy("sky/a.png").distance < policy(MDIM_FILE).distance);
    }

    #[test]
    fn only_the_rasters_outside_the_stores_and_the_sets_are_found() {
        let dir = folder("discover");
        for rel in ["dem/a.tif", "imagery/B.TIF", "bodies/maps/x.png", "sky/m.exr", "bodies/z.TIFF", "ctx/E1_N1/ov.png", "ctx/c.tif", "dem/a.jxlset/q.png", "bodies/y.jxlset.partial/q.png", "bodies/_work/t.tif", "bodies/note.txt", "bodies/c.jpg", "bodies/atlas.fits"] {
            put(&dir, rel, b"x");
        }
        assert_eq!(discover(&dir), ["bodies/atlas.fits", "bodies/c.jpg", "bodies/maps/x.png", "bodies/z.TIFF", "dem/a.tif", "imagery/B.TIF", "sky/m.exr"]);
        fs::create_dir_all(dir.join("bodies/maps/q.jxlset")).unwrap();
        assert_eq!(sets(&dir), ["bodies/maps/q.jxlset", "dem/a.jxlset"]);
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn an_elevation_model_is_stored_lossless_cut_in_levels_and_read_back_sample_for_sample() {
        if !tools() {
            return;
        }
        let dir = folder("dem");
        let (w, h) = (83usize, 61usize);
        // 16 bit signed heights: the no-data value, the extremes, zero, and noise on a slope
        let vals: Vec<i16> = (0..w * h)
            .map(|i| match i % 97 {
                0 => -32768,
                1 => 32767,
                2 => -32767,
                3 => 0,
                _ => ((noise(i) % 20000) as i32 - 10000 + (i % w) as i32 * 7) as i16,
            })
            .collect();
        let bytes: Vec<u8> = vals.iter().flat_map(|v| v.to_le_bytes()).collect();
        let path = dir.join("dem/m.tif");
        write_global_raster(&path, (w, h), 16, 1, &bytes);
        fs::write(&path, with_nodata(fs::read(&path).unwrap(), "-32768")).unwrap();
        let kept = folder("dem_original").join("m.tif");
        fs::copy(&path, &kept).unwrap();
        let original = GeoRaster::open_tiff(&kept, 0.0).unwrap();

        let out = run(&dir, &[], &options(600), &quiet);
        assert_eq!(out.len(), 1);
        let s = summary(&out[0]);
        assert!(s.kind == Kind::Lossless && s.verified.exact && s.verified.samples == (w * h) as u64);
        assert!(s.depth >= 2 && s.tiles == 1 << (2 * s.depth), "cut into {} tiles", s.tiles);
        assert!(out[0].deleted && !path.exists(), "the original goes once the set is proven");
        let (set, index) = mosaic::whole_set(&path).expect("a whole set stands for the deleted original");
        assert!(index.complete && index.offset == 32768 && index.layout.nodata == Some(-32768.0));
        assert!(index.layout.pixel_scale.is_some() && index.layout.tiepoint.is_some(), "the georeferencing is kept");
        assert_reads(&set, &bytes, (w, h), 2);

        // the game's reader gives the same numbers from the set as from the file, to the last bit, also across the
        // antimeridian
        let converted = GeoRaster::open(&path, 0.0).unwrap();
        assert_eq!((converted.width(), converted.height()), (w, h));
        let bits = |p: Option<Vec<f32>>| p.map(|v| v.into_iter().map(f32::to_bits).collect::<Vec<_>>());
        for k in 0..60usize {
            let (lon, lat) = (noise(k) as f64 % 36000.0 / 100.0 - 180.0, noise(k + 500) as f64 % 18000.0 / 100.0 - 90.0);
            assert_eq!(bits(converted.sample(lon, lat)), bits(original.sample(lon, lat)), "at {} {}", lon, lat);
        }
        for (lon0, lat0, nx, ny, d) in [(-180.0, -90.0, 36, 18, 10.0), (170.0, -10.0, 40, 20, 0.5), (-185.0, 30.0, 30, 10, 0.4), (100.0, 40.0, 50, 50, 2.0)] {
            let (a, b) = (original.resample(lon0, d, lat0, d, nx, ny).unwrap(), converted.resample(lon0, d, lat0, d, nx, ny).unwrap());
            let flat = |p: Vec<Vec<f32>>| p.into_iter().flatten().map(f32::to_bits).collect::<Vec<_>>();
            assert!(flat(a) == flat(b), "window at {} {}", lon0, lat0);
        }
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn every_kind_of_measurement_raster_comes_back_exactly() {
        if !tools() {
            return;
        }
        let dir = folder("exact");
        let (w, h) = (45usize, 37usize);
        let px = |i: usize, c: usize| (noise(i * 7 + c) % 256) as u8;
        // grey with zeros (no data in THEMIS), colour, colour with an alpha channel that is used (the temperatures of Earth)
        let gray: Vec<u8> = (0..w * h).map(|i| if i % 11 == 0 { 0 } else { px(i, 0) }).collect();
        let rgb: Vec<u8> = (0..w * h * 3).map(|i| px(i, 1)).collect();
        let rgba: Vec<u8> = (0..w * h * 4).map(|i| if i % 4 == 3 { if (i / 4) % 5 == 0 { 0 } else { 255 - (noise(i) % 40) as u8 } } else { px(i, 2) }).collect();
        // 16 bit grey as a PNG holds it (big-endian) and as the reader gives it (little-endian)
        let deep: Vec<u16> = (0..w * h).map(|i| if i % 13 == 0 { u16::MAX } else { noise(i * 3) as u16 }).collect();
        let (deep_png, deep_le): (Vec<u8>, Vec<u8>) = (deep.iter().flat_map(|v| v.to_be_bytes()).collect(), deep.iter().flat_map(|v| v.to_le_bytes()).collect());
        put(&dir, "imagery/themis_like.tif", &with_nodata(make_tiff(w, h, 8, 1, &gray), "0"));
        put(&dir, "unknown/rgb.tif", &make_tiff(w, h, 8, 3, &rgb));
        write_png(&dir.join("bodies/maps/gibs_viirs_bt_i5_day_x.png"), (w, h), png::ColorType::Rgba, png::BitDepth::Eight, &rgba);
        write_png(&dir.join("bodies/maps/moon_tday.png"), (w, h), png::ColorType::Grayscale, png::BitDepth::Eight, &gray);
        write_png(&dir.join("unknown/deep.png"), (w, h), png::ColorType::Grayscale, png::BitDepth::Sixteen, &deep_png);
        // what libtiff wrote with LZW and the predictor, as the lunar colour mosaic of the data is
        for (name, hex) in [("lzw_rgb", LZW_RGB), ("lzw_planar", LZW_RGB_PLANAR), ("lzw_gray16", LZW_GRAY16)] {
            put(&dir, &format!("unknown/{}.tif", name), &unhex(hex));
        }
        let lzw = |rgb: bool| -> Vec<u8> { (0..12).flat_map(|y| (0..40).flat_map(move |x| lzw_picture(x, y, rgb))).collect() };

        let out = run(&dir, &[], &options(300), &quiet);
        assert_eq!(out.len(), 8);
        for o in &out {
            let s = summary(o);
            assert!(s.kind == Kind::Lossless && s.verified.exact && o.deleted, "{}", o.rel);
        }
        let set = |rel: &str| mosaic::set_path(&dir.join(rel));
        assert_reads(&set("imagery/themis_like.tif"), &gray, (w, h), 1);
        assert_reads(&set("unknown/rgb.tif"), &rgb, (w, h), 3);
        assert_reads(&set("bodies/maps/gibs_viirs_bt_i5_day_x.png"), &rgba, (w, h), 4);
        assert_reads(&set("bodies/maps/moon_tday.png"), &gray, (w, h), 1);
        assert_reads(&set("unknown/deep.png"), &deep_le, (w, h), 2);
        assert_reads(&set("unknown/lzw_rgb.tif"), &lzw(true), (40, 12), 3);
        assert_reads(&set("unknown/lzw_planar.tif"), &lzw(true), (40, 12), 3);
        assert_reads(&set("unknown/lzw_gray16.tif"), &lzw(false), (40, 12), 2);
        assert_eq!(Mosaic::open(&set("imagery/themis_like.tif")).unwrap().layout().nodata, Some(0.0));
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_picture_is_stored_lossy_within_bounds_and_the_pixels_without_data_stay_without_data() {
        if !tools() {
            return;
        }
        let dir = folder("lossy");
        let (w, h) = (130usize, 97usize);
        // a map of a body: textured ground, a block with no data (0) and valid pixels of 1 and 2 right beside it
        let grey: Vec<u8> = (0..w * h)
            .map(|i| {
                let (x, y) = (i % w, i / w);
                match (x, y) {
                    (0..=29, 0..=39) => 0,
                    (30, _) => 1,
                    (31, _) => 2,
                    _ => (60.0 + 80.0 * ((x as f32 / 9.0).sin() * (y as f32 / 7.0).cos()) + (noise(i) % 9) as f32) as u8,
                }
            })
            .collect();
        let rgb: Vec<u8> = (0..w * h * 3).map(|i| (128.0 + 90.0 * ((i / 3 % w) as f32 / (6 + i % 3) as f32).sin() * ((i / 3 / w) as f32 / 11.0).cos() + (noise(i) % 7) as f32) as u8).collect();
        put(&dir, "bodies/titan/titan.tif", &with_nodata(make_tiff(w, h, 8, 1, &grey), "0"));
        put(&dir, "imagery/Mars_Viking_MDIM21_x.tif", &make_tiff(w, h, 8, 3, &rgb));
        let out = run(&dir, &[], &options(2000), &quiet);
        assert_eq!(out.len(), 2);
        for o in &out {
            let s = summary(o);
            assert!(s.kind == Kind::Lossy && !s.verified.exact && o.deleted, "{}", o.rel);
            assert!(s.verified.mean_error <= LOSSY_MAX_MEAN_ERROR && s.verified.max_error <= LOSSY_MAX_ERROR, "{}: {:?}", o.rel, s.verified);
            assert!(s.set_bytes < s.source_bytes, "{}: the set is not smaller", o.rel);
        }
        // the pixels without data are exactly those, and a valid pixel never comes back as one without data
        let titan = dir.join("bodies/titan/titan.tif");
        let (set, index) = mosaic::whole_set(&titan).unwrap();
        let back = Mosaic::open(&set).unwrap().read_all().unwrap();
        assert!(grey.iter().zip(&back).all(|(a, b)| (*a == 0) == (*b == 0)), "no data and data got mixed up");
        let err: f64 = grey.iter().zip(&back).filter(|(a, _)| **a != 0).map(|(a, b)| (*a as f64 - *b as f64).abs()).sum::<f64>() / grey.iter().filter(|a| **a != 0).count() as f64;
        assert!(err < 3.0, "mean error {}", err);
        // only the tiles that have such pixels carry the alpha channel that marks them
        assert!(index.tiles.iter().any(|t| t.alpha) && index.tiles.iter().any(|t| !t.alpha), "{:?}", index.tiles);
        assert_eq!(index.layout.nodata, Some(0.0));
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn what_cannot_be_stored_exactly_is_kept_and_a_failed_conversion_leaves_the_original_alone() {
        if !tools() {
            return;
        }
        let dir = folder("kept");
        // 32 bit samples, 16 bit colour and a file that is no picture at all: kept as they are, with the reason
        let wide = put(&dir, "unknown/wide.tif", &make_tiff(8, 6, 32, 1, &[7u8; 8 * 6 * 4]));
        write_png(&dir.join("unknown/deep.png"), (4, 4), png::ColorType::Rgb, png::BitDepth::Sixteen, &[0u8; 4 * 4 * 6]);
        let junk = put(&dir, "unknown/junk.tif", b"not a picture at all");
        let out = run(&dir, &[], &options(u64::MAX), &quiet);
        assert_eq!(out.len(), 3);
        for o in &out {
            assert!(matches!(&o.status, Status::Kept(why) if !why.is_empty()) && !o.deleted, "{}: {:?}", o.rel, o.status);
        }
        assert!(wide.exists() && junk.exists() && dir.join("unknown/deep.png").exists());
        assert!(sets(&dir).is_empty() && !dir.join("unknown/wide.jxlset.partial").exists());
        // too little memory for any cut: failed, the original is kept and nothing is left behind
        let small = put(&dir, "other/small.tif", &make_tiff(16, 16, 8, 1, &[3u8; 256]));
        let out = run(&dir, &["small".to_string()], &Options { budget: 1 << 20, ..options(u64::MAX) }, &quiet);
        assert!(matches!(&out[0].status, Status::Failed(why) if why.contains("does not fit")), "{:?}", out[0].status);
        assert!(small.exists() && sets(&dir).is_empty() && !dir.join("other/small.jxlset.partial").exists());
        // two pictures that would share a set are not mixed up
        put(&dir, "same/a.tif", &make_tiff(8, 8, 8, 1, &[1u8; 64]));
        write_png(&dir.join("same/a.png"), (8, 8), png::ColorType::Grayscale, png::BitDepth::Eight, &[2u8; 64]);
        let out = run(&dir, &["same/".to_string()], &options(u64::MAX), &quiet);
        assert!(out.iter().filter(|o| matches!(o.status, Status::Failed(_))).count() == 1 && out.iter().filter(|o| matches!(o.status, Status::Converted(_))).count() == 1, "{:?}", out);
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_set_counts_only_when_it_is_whole_and_an_interrupted_conversion_is_not_one() {
        if !tools() {
            return;
        }
        let dir = folder("whole");
        let (w, h) = (40usize, 30usize);
        let data: Vec<u8> = (0..w * h).map(|i| (noise(i) % 256) as u8).collect();
        let path = put(&dir, "unknown/a.tif", &make_tiff(w, h, 8, 1, &data));
        let set = mosaic::set_path(&path);
        // what an interrupted run leaves behind: a folder with half a tile and no index
        let partial = partial_dir(&set);
        fs::create_dir_all(partial.join("_work")).unwrap();
        fs::write(partial.join("q.jxl"), b"half a tile").unwrap();
        assert!(mosaic::whole_set(&path).is_none(), "an unfinished set is no set");
        assert!(mosaic::present(&path) && GeoRaster::open(&path, 0.0).is_err(), "the original is still the raster (this one has no georeferencing)");
        let keep = Options { keep_source: true, ..options(u64::MAX) };
        let out = run(&dir, &[], &keep, &quiet);
        assert!(matches!(out[0].status, Status::Converted(_)) && !partial.exists() && path.exists());
        assert!(mosaic::whole_set(&path).is_some());
        // a tile that is shorter than it was made, one that is missing, and an index that says it did not finish: none is whole
        let tile = set.join("q.jxl");
        let good = fs::read(&tile).unwrap();
        fs::write(&tile, &good[..good.len() - 1]).unwrap();
        assert!(mosaic::whole_set(&path).is_none());
        fs::remove_file(&tile).unwrap();
        assert!(mosaic::whole_set(&path).is_none());
        fs::write(&tile, &good).unwrap();
        assert!(mosaic::whole_set(&path).is_some());
        let mut index = Index::read(&set).unwrap();
        index.complete = false;
        index.write(&set).unwrap();
        assert!(mosaic::whole_set(&path).is_none());
        index.complete = true;
        index.write(&set).unwrap();
        assert!(mosaic::whole_set(&path).is_some());
        // a file of the name that is not the one the set was made from (a newer download) outdates the set
        fs::write(&path, make_tiff(w, h + 1, 8, 1, &vec![9u8; w * (h + 1)])).unwrap();
        assert!(mosaic::whole_set(&path).is_none());
        // ... and a damaged set with no original is no raster at all, so the downloader fetches it again
        fs::remove_file(&path).unwrap();
        assert!(mosaic::whole_set(&path).is_some(), "the set stands for a deleted original");
        fs::remove_file(&tile).unwrap();
        assert!(!mosaic::present(&path));
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_converted_raster_is_known_on_later_runs_and_the_original_goes_only_after_the_set_reads_back() {
        if !tools() {
            return;
        }
        let dir = folder("again");
        let (w, h) = (60usize, 41usize);
        let data: Vec<u8> = (0..w * h).map(|i| (noise(i) % 256) as u8).collect();
        let tif = make_tiff(w, h, 8, 1, &data);
        let path = put(&dir, "unknown/a.tif", &tif);
        let keep = Options { keep_source: true, ..options(500) };
        // made, the original kept
        let out = run(&dir, &[], &keep, &quiet);
        assert!(matches!(out[0].status, Status::Converted(_)) && !out[0].deleted && path.exists());
        let stamp = fs::metadata(mosaic::set_path(&path).join(mosaic::INDEX)).unwrap().modified().unwrap();
        // known: not made again
        let out = run(&dir, &[], &keep, &quiet);
        assert!(matches!(out[0].status, Status::Already) && !out[0].deleted);
        assert_eq!(fs::metadata(mosaic::set_path(&path).join(mosaic::INDEX)).unwrap().modified().unwrap(), stamp);
        // the original has changed by one sample, with its size and the time of its last change as they were (a copy that
        // kept its time): only reading the set back finds it, and the set is made again from the file, which goes only then
        let mut other = data.clone();
        other[w * 20 + 7] ^= 0x55;
        let made = fs::metadata(&path).unwrap().modified().unwrap();
        fs::write(&path, make_tiff(w, h, 8, 1, &other)).unwrap();
        fs::File::options().write(true).open(&path).unwrap().set_modified(made).unwrap();
        assert!(mosaic::whole_set(&path).is_some(), "the size and the time tell nothing");
        let lines = Mutex::new(Vec::new());
        let out = run(&dir, &[], &options(500), &|m| lines.lock().unwrap().push(m.to_string()));
        assert!(matches!(out[0].status, Status::Converted(_)) && out[0].deleted && !path.exists(), "{:?}", out[0]);
        assert!(lines.lock().unwrap().iter().any(|l| l.contains("does not read back as the original") && l.contains("made again")));
        let mut row = vec![0u8; w];
        Mosaic::open(&mosaic::set_path(&path)).unwrap().read_row(20, 0, w, &mut row).unwrap();
        assert_eq!(row, other[w * 20..w * 21], "the set gives the changed file");
        // the same file put back (a new time) is taken for a new download: made again, then deleted
        put(&dir, "unknown/a.tif", &make_tiff(w, h, 8, 1, &other));
        let out = run(&dir, &[], &options(500), &quiet);
        assert!(matches!(out[0].status, Status::Converted(_)) && out[0].deleted && !path.exists(), "a file put back is another file: {:?}", out[0]);
        // nothing is left to convert, and the set is the raster
        assert!(discover(&dir).is_empty() && run(&dir, &[], &options(500), &quiet).is_empty() && mosaic::present(&path));
        // a new download of the same name (another size) is converted again and replaces the set
        let newer = put(&dir, "unknown/a.tif", &make_tiff(w, h + 3, 8, 1, &vec![200u8; w * (h + 3)]));
        let out = run(&dir, &[], &options(500), &quiet);
        assert!(matches!(out[0].status, Status::Converted(_)) && !newer.exists());
        assert_eq!(Mosaic::open(&mosaic::set_path(&path)).unwrap().layout().height, h + 3);
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_set_is_read_by_many_threads_at_once_and_still_gives_every_sample() {
        if !tools() {
            return;
        }
        let dir = folder("threads");
        let (w, h) = (200usize, 150usize);
        let vals: Vec<i16> = (0..w * h).map(|i| ((noise(i) % 30000) as i32 - 15000) as i16).collect();
        let bytes: Vec<u8> = vals.iter().flat_map(|v| v.to_le_bytes()).collect();
        let path = dir.join("dem/t.tif");
        write_global_raster(&path, (w, h), 16, 1, &bytes);
        let out = run(&dir, &[], &Options { keep_source: true, ..options(1500) }, &quiet);
        assert!(summary(&out[0]).tiles >= 64, "{} tiles", summary(&out[0]).tiles);
        let m = Mosaic::open(&mosaic::set_path(&path)).unwrap();
        std::thread::scope(|s| {
            for t in 0..8usize {
                let (m, bytes) = (&m, &bytes);
                s.spawn(move || {
                    for k in 0..150usize {
                        let (y, x0) = (noise(t * 1000 + k) as usize % h, noise(t * 1000 + k + 77) as usize % w);
                        let n = 1 + noise(t * 1000 + k + 99) as usize % (w - x0);
                        let mut part = vec![0u8; n * 2];
                        m.read_row(y, x0, n, &mut part).unwrap();
                        assert!(part == bytes[(y * w + x0) * 2..(y * w + x0 + n) * 2], "thread {} read {}", t, k);
                    }
                });
            }
        });
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_window_as_wide_as_the_raster_decodes_each_tile_of_a_row_of_tiles_once_when_it_wraps_round() {
        if !tools() {
            return;
        }
        let dir = folder("band");
        let (w, h) = (256usize, 128usize);
        let vals: Vec<i16> = (0..w * h).map(|i| ((noise(i) % 30000) as i32 - 15000) as i16).collect();
        let bytes: Vec<u8> = vals.iter().flat_map(|v| v.to_le_bytes()).collect();
        let path = dir.join("dem/t.tif");
        write_global_raster(&path, (w, h), 16, 1, &bytes);
        let out = run(&dir, &[], &Options { keep_source: true, ..options(512) }, &quiet);
        assert_eq!(summary(&out[0]).tiles, 64, "eight rows of eight tiles");
        // the rows of the ground around a pole: all the way round the planet, in two pieces where the row wraps
        let m = Mosaic::open(&mosaic::set_path(&path)).unwrap().with_small_cache();
        for y in 0..h {
            let mut row = vec![0u8; w * 2];
            m.read_row(y, 100, w - 100, &mut row[200..]).unwrap();
            m.read_row(y, 0, 100, &mut row[..200]).unwrap();
            assert!(row[..200] == bytes[y * w * 2..y * w * 2 + 200] && row[200..] == bytes[y * w * 2 + 200..(y + 1) * w * 2], "row {}", y);
        }
        assert_eq!(m.decodes(), 64, "a tile is decoded once for all the rows it has, not again for every row");
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn the_comparison_of_a_tile_with_its_original_holds_lossless_to_every_sample_and_lossy_to_its_bounds() {
        let l = Layout { width: 4, height: 1, channels: 1, bits: 8, sample_format: 1, nodata: Some(0.0), pixel_scale: None, tiepoint: None };
        assert_eq!(compare(&[1, 2, 3, 4], &[1, 2, 3, 4], &l, Kind::Lossless).unwrap(), (0.0, 0));
        assert!(compare(&[1, 2, 3, 4], &[1, 2, 3, 5], &l, Kind::Lossless).is_err(), "one sample off is a failure");
        assert!(compare(&[1, 2, 3], &[1, 2, 3, 4], &l, Kind::Lossless).is_err());
        let (mean, max) = compare(&[10, 20, 30, 40], &[11, 20, 28, 40], &l, Kind::Lossy).unwrap();
        assert!((mean - 0.75).abs() < 1e-9 && max == 2);
        assert!(compare(&[10, 20, 30, 40], &[10, 20, 30, 40 + LOSSY_MAX_ERROR as u8 + 1], &l, Kind::Lossy).is_err(), "too far");
        assert!(compare(&[10, 0, 30, 40], &[10, 3, 30, 40], &l, Kind::Lossy).is_err(), "a pixel without data became one with data");
        assert!(compare(&[10, 20, 30, 40], &[10, 0, 30, 40], &l, Kind::Lossy).is_err(), "a pixel with data became one without");
        assert_eq!(compare(&[10, 0, 30, 40], &[11, 0, 30, 40], &l, Kind::Lossy).unwrap().1, 1);
    }

    #[test]
    fn the_star_map_is_stored_as_a_set_and_the_game_makes_its_sky_from_it() {
        if !tools() {
            return;
        }
        let dir = folder("sky");
        fs::create_dir_all(dir.join("sky")).unwrap();
        let mut gz = flate2::write::GzEncoder::new(fs::File::create(dir.join(stars::CATALOG_CSV)).unwrap(), flate2::Compression::fast());
        io::Write::write_all(&mut gz, b"id,ra,dec,mag,ci,proper\n2,6.752,-16.716,-1.46,0.0,\"Sirius\"\n").unwrap();
        gz.finish().unwrap();
        // a map of 4096 x 2048 (the least the reduction takes): a bright band, a dark sky and some stars
        let exr = dir.join(stars::MILKYWAY_EXR);
        exr::prelude::write_rgba_file(&exr, 4096, 2048, |x, y| {
            let band = (-((y as f32 - 1024.0) / 160.0).powi(2)).exp() * (1.0 + 0.4 * (x as f32 / 250.0).sin());
            let star = if noise(x * 2048 + y) % 4000 == 0 { 3.0 } else { 0.0 };
            (0.01 + band + star, 0.01 + 0.8 * band + star, 0.01 + 0.6 * band + star, 1.0)
        })
        .unwrap();
        let first = stars::Sky::open(&dir).unwrap().milkyway.expect("the game reduces the map");
        // both the map and the picture of the game are stored as sets
        let out = run(&dir, &[], &options(u64::MAX), &quiet);
        if out.iter().any(|o| matches!(&o.status, Status::Failed(why) if why.contains("encoder failed"))) {
            eprintln!("skipped: cjxl cannot read OpenEXR");
            fs::remove_dir_all(dir).ok();
            return;
        }
        assert_eq!(out.len(), 2);
        for o in &out {
            let s = summary(o);
            assert!(s.kind == Kind::Lossy && o.deleted, "{}", o.rel);
        }
        assert!(!exr.exists() && !dir.join(stars::MILKYWAY_FILE).exists() && mosaic::present(&exr) && mosaic::present(&dir.join(stars::MILKYWAY_FILE)));
        let mean = |a: &stars::MilkyWay, b: &stars::MilkyWay| a.rgb.iter().zip(&b.rgb).map(|(x, y)| (*x as f64 - *y as f64).abs()).sum::<f64>() / a.rgb.len() as f64;
        // the game reads the picture from its set
        let second = stars::Sky::open(&dir).unwrap().milkyway.expect("the set of the picture is read");
        assert_eq!((second.w, second.h), (first.w, first.h));
        assert!(mean(&first, &second) < 3.0, "mean error {}", mean(&first, &second));
        // the picture is made again from the set of the map when it is gone
        fs::remove_dir_all(dir.join("sky/milkyway_4k.jxlset")).unwrap();
        let third = stars::Sky::open(&dir).unwrap().milkyway.expect("the picture is made from the set of the map");
        assert!(dir.join(stars::MILKYWAY_FILE).exists() && mean(&first, &third) < SKY_MAX_MEAN_ERROR, "mean error {}", mean(&first, &third));
        assert!(!dir.join("sky/_milkyway_decoded.exr").exists(), "no scratch file is left");
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_star_map_cut_into_tiles_for_little_memory_still_gives_a_fresh_game_its_milky_way_and_its_surveys() {
        if !tools() {
            return;
        }
        let dir = folder("sky_tiled_start");
        fs::create_dir_all(dir.join("sky")).unwrap();
        let mut gz = flate2::write::GzEncoder::new(fs::File::create(dir.join(stars::CATALOG_CSV)).unwrap(), flate2::Compression::fast());
        io::Write::write_all(&mut gz, b"id,ra,dec,mag,ci,proper\n2,6.752,-16.716,-1.46,0.0,\"Sirius\"\n").unwrap();
        gz.finish().unwrap();
        // a map of 8192 x 4096: the reduction takes boxes of 2 x 2 pixels
        let exr = dir.join(stars::MILKYWAY_EXR);
        {
            use exr::prelude::*;
            // as the map is stored: 16 bit floating point
            let channels = SpecificChannels::rgb(|p: Vec2<usize>| {
                let (x, y) = (p.x(), p.y());
                let band = (-((y as f32 - 2048.0) / 320.0).powi(2)).exp() * (1.0 + 0.4 * (x as f32 / 500.0).sin());
                let star = if noise(x * 4096 + y) % 8000 == 0 { 3.0 } else { 0.0 };
                (f16::from_f32(0.01 + band + star), f16::from_f32(0.01 + 0.8 * band + star), f16::from_f32(0.01 + 0.6 * band + star))
            });
            Image::from_encoded_channels((8192, 4096), Encoding::SMALL_LOSSLESS, channels).write().to_file(&exr).unwrap();
        }
        // the control: the game's picture from the original, which is then removed again (a fresh start)
        let png = dir.join(stars::MILKYWAY_FILE);
        let control = stars::Sky::open(&dir).unwrap().milkyway.expect("the game reduces the map");
        fs::remove_file(&png).unwrap();
        // too big for the memory of the conversion: cut into tiles of 8 bit colour, the original deleted
        let out = run(&dir, &["milkyway_2020_16k".to_string()], &Options { budget: 1 << 30, ..options(u64::MAX) }, &quiet);
        let s = summary(&out[0]);
        assert!(out[0].deleted && !exr.exists() && s.depth >= 1, "{:?}", out[0]);
        let (set, index) = mosaic::whole_set(&exr).unwrap();
        assert!(index.layout.bits == 8 && !set.join(mosaic::tile_name(0, 0, 0)).exists(), "no tile of the whole map");
        let mean = |a: &stars::MilkyWay, b: &stars::MilkyWay| a.rgb.iter().zip(&b.rgb).map(|(x, y)| (*x as f64 - *y as f64).abs()).sum::<f64>() / a.rgb.len() as f64;
        // a fresh start: the picture of the game is made from the tiles, and the surveys are attached to it
        let sky = stars::Sky::open(&dir).unwrap();
        let first = sky.milkyway.expect("the game reduces the tiles");
        assert!(first.maps.is_some(), "the surveys are attached");
        assert_eq!((first.w, first.h), (control.w, control.h));
        assert!(mean(&control, &first) < 1.5, "mean error {}", mean(&control, &first));
        // only the picture of the game is removed: it is made again, the same
        fs::remove_file(&png).unwrap();
        let again = stars::Sky::open(&dir).unwrap().milkyway.expect("made again");
        assert!(again.rgb == first.rgb && again.maps.is_some());
        assert!(!dir.join("sky/_milkyway_decoded.exr").exists());
        fs::remove_dir_all(dir).ok();
    }

    /// The colour of pixel `x`, `y` of the floating point star maps of the tests below: a bright band with some structure,
    /// a dark sky, and a bright star now and then.
    fn sky_pixel(x: usize, y: usize) -> [f32; 3] {
        let band = (-((y as f32 - 256.0) / 60.0).powi(2)).exp() * (1.0 + 0.4 * (x as f32 / 37.0).sin());
        let star = if noise(x * 2048 + y) % 2000 == 0 { 4.0 } else { 0.0 };
        [0.01 + band + star, 0.012 + 0.8 * band + star, 0.015 + 0.6 * band + star]
    }

    fn write_sky_exr(path: &Path, w: usize, h: usize, encoding: exr::image::Encoding) {
        use exr::prelude::*;
        let channels = SpecificChannels::rgb(|p: Vec2<usize>| {
            let [r, g, b] = sky_pixel(p.x(), p.y());
            (f16::from_f32(r), f16::from_f32(g), f16::from_f32(b))
        });
        Image::from_encoded_channels((w, h), encoding, channels).write().to_file(path).unwrap();
    }

    #[test]
    fn the_log_scale_gives_the_faint_sky_and_the_brightest_knots_their_share_of_the_samples_and_reads_back() {
        // the scale of the real 64k map: white 13 times the white of the game's picture, its faint sky a thousandth of it
        let tone = Tone { white: 0.153, reference: 0.012, soft: 1.4e-5 };
        let lin = tone.linear();
        assert_eq!((tone.sample(0.0), tone.sample(-1.0), tone.sample(f32::NAN), tone.sample(tone.white), tone.sample(9.0)), (0, 0, 0, 255, 255));
        assert!(lin[0] == 0.0 && (lin[255] - tone.white / tone.reference).abs() < 1e-4);
        assert!(lin.windows(2).all(|p| p[1] > p[0]), "every sample is brighter than the one before");
        // the faint sky, the middle of the sky and the white of the game's picture each have samples to spare
        let (faint, middle, white) = (tone.sample(tone.soft), tone.sample(0.03 * tone.reference), tone.sample(tone.reference));
        assert!((15..40).contains(&faint) && (70..140).contains(&middle) && (160..220).contains(&white), "{} {} {}", faint, middle, white);
        // a sample stands for its brightness within half a step: some percent of the brightness above the foot
        for v in [2e-5f32, 1e-4, 1e-3, 0.012, 0.1] {
            let got = lin[tone.sample(v) as usize] * tone.reference;
            assert!((got - v).abs() <= 0.03 * (v + tone.soft), "{} came back as {}", v, got);
        }
    }

    #[test]
    fn a_star_map_too_big_for_one_tile_is_read_a_strip_at_a_time_into_tiles_of_8_bit_colour_with_a_quarter_size_copy() {
        if !tools() {
            return;
        }
        let dir = folder("sky_tiled");
        fs::create_dir_all(dir.join("sky")).unwrap();
        let (w, h) = (1024usize, 512usize);
        // as the 64k map is stored (zip, blocks of 16 lines) and in square blocks, which begin inside a line
        let exr = dir.join("sky/map_64k_gal.exr");
        write_sky_exr(&exr, w, h, exr::image::Encoding::SMALL_LOSSLESS);
        let tiles = dir.join("sky/tiles.exr");
        write_sky_exr(&tiles, w, h, exr::image::Encoding::FAST_LOSSLESS);
        let tone = Tone { white: 2.0, reference: 1.0, soft: 0.01 };
        let (a, b) = (ExrSource::open(&exr, tone).unwrap(), ExrSource::open(&tiles, tone).unwrap());
        let (mut ra, mut rb) = (Vec::new(), Vec::new());
        for (y0, n) in [(0, 16), (5, 37), (300, 212), (511, 1)] {
            a.rows(y0, n, &mut ra).unwrap();
            b.rows(y0, n, &mut rb).unwrap();
            assert_eq!(ra.len(), n * w * 3);
            assert!(ra == rb, "rows {} to {} read alike from both block layouts", y0, y0 + n);
            let (x, y) = (700, y0 + n / 2);
            let want = sky_pixel(x, y).map(|v| tone.sample(half::f16::from_f32(v).to_f32()));
            let got = &ra[((y - y0) * w + x) * 3..][..3];
            for c in 0..3 {
                assert!((got[c] as i32 - want[c] as i32).abs() <= 1, "pixel {} {} channel {}: {} for {}", x, y, c, got[c], want[c]);
            }
        }
        fs::remove_file(&tiles).unwrap();
        // the memory allows a tile of the whole picture, but it has more pixels than a tile may hold: it is cut up
        let keep = Options { keep_source: true, ..options(100_000) };
        let out = run(&dir, &[], &keep, &quiet);
        assert_eq!(out.len(), 1, "{:?}", out.iter().map(|o| &o.rel).collect::<Vec<_>>());
        let s = summary(&out[0]);
        assert!(s.kind == Kind::Lossy && s.depth >= 2 && !out[0].deleted && exr.exists(), "{:?}", s);
        let (set, index) = mosaic::whole_set(&exr).expect("a whole set");
        assert_eq!((index.layout.channels, index.layout.bits, index.layout.width), (3, 8, w));
        let tone = Tone::read(&set).unwrap();
        // the white: only a small share of the samples is brighter; the stars are more than that share, so it is one of
        // theirs, above everything else
        let tops: Vec<f32> = (0..h).flat_map(|y| (0..w).map(move |x| sky_pixel(x, y).into_iter().fold(0.0f32, f32::max))).collect();
        let brighter = tops.iter().filter(|&&t| half::f16::from_f32(t).to_f32() > tone.white).count();
        assert!(brighter as f64 <= EXR_CLIPPED * tops.len() as f64 + 1.0 && tone.white >= 4.0, "white {}, {} brighter", tone.white, brighter);
        let lin = tone.linear();
        let m = Mosaic::open(&set).unwrap();
        let mut row = vec![0u8; w * 3];
        for (x, y) in [(100usize, 256usize), (517, 250), (900, 30), (3, 500)] {
            m.read_row(y, 0, w, &mut row).unwrap();
            let want = sky_pixel(x, y);
            for c in 0..3 {
                // the game's scale: the original over the reference white
                let got = lin[row[x * 3 + c] as usize];
                let exp = want[c].min(tone.white) / tone.reference;
                assert!((got - exp).abs() <= 0.08 * exp + 0.004 / tone.reference, "pixel {} {} channel {}: {} for {}", x, y, c, got, exp);
            }
        }
        // the copy of a quarter of the size: the mean colour of every box of 4 x 4 pixels
        let quarter = quarter_of(&exr);
        assert!(!quarter.exists(), "only the set of the copy is written");
        let (qset, qindex) = mosaic::whole_set(&quarter).expect("a whole set of the quarter-size copy");
        assert_eq!((qindex.layout.width, qindex.layout.height, qindex.layout.channels), (w / 4, h / 4, 3));
        assert_eq!(Tone::read(&qset).unwrap(), tone, "both are stored alike");
        let q = Mosaic::open(&qset).unwrap();
        let mut qrow = vec![0u8; w / 4 * 3];
        for (qx, qy) in [(25usize, 64usize), (130, 60), (200, 10)] {
            q.read_row(qy, 0, w / 4, &mut qrow).unwrap();
            for c in 0..3 {
                let mean = (0..16).map(|k| sky_pixel(qx * 4 + k % 4, qy * 4 + k / 4)[c] as f64).sum::<f64>() / 16.0;
                let exp = (mean as f32).min(tone.white) / tone.reference;
                let got = lin[qrow[qx * 3 + c] as usize];
                assert!((got - exp).abs() <= 0.08 * exp + 0.004 / tone.reference, "box {} {} channel {}: {} for {}", qx, qy, c, got, exp);
            }
        }
        // the next run reads the set back against the original once more, tile row by tile row, before it deletes it
        let out = run(&dir, &[], &options(100_000), &quiet);
        assert!(matches!(out[0].status, Status::Already) && out[0].deleted && !exr.exists(), "{:?}", out[0]);
        assert!(mosaic::present(&exr) && mosaic::whole_set(&quarter).is_some());
        let target = qset.strip_prefix(&dir).unwrap().to_string_lossy().to_string();
        fs::remove_dir_all(&qset).unwrap();
        let opts = Options { budget: 2 << 30, ..options(100_000) };
        let repaired = run(&dir, std::slice::from_ref(&target), &opts, &quiet);
        assert!(repaired.len() == 1 && matches!(repaired[0].status, Status::Converted(_)), "{:?}", repaired);
        assert!(mosaic::whole_set(&quarter).is_some() && !exr.exists());
        assert!(run(&dir, &[target], &opts, &quiet).is_empty());
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_damaged_star_map_set_is_not_taken_for_the_original_and_is_made_again() {
        if !tools() {
            return;
        }
        let dir = folder("sky_tiled_damaged");
        fs::create_dir_all(dir.join("sky")).unwrap();
        let exr = dir.join("sky/map.exr");
        write_sky_exr(&exr, 512, 256, exr::image::Encoding::SMALL_LOSSLESS);
        let keep = Options { keep_source: true, ..options(20_000) };
        assert!(matches!(run(&dir, &[], &keep, &quiet)[0].status, Status::Converted(_)));
        // another tone: the set no longer gives the original back as it was stored
        let set = mosaic::set_path(&exr);
        fs::write(set.join(TONE_FILE), Tone { white: 0.05, reference: 1.0, soft: 0.01 }.json()).unwrap();
        let out = run(&dir, &[], &options(20_000), &quiet);
        assert!(matches!(out[0].status, Status::Converted(_)) && out[0].deleted, "made again from the original: {:?}", out[0]);
        assert!(Tone::read(&set).unwrap().white >= 4.0);
        fs::remove_dir_all(dir).ok();
    }

    /// A floating point file of numbers: negative numbers, both zeros, distinct positive numbers, the largest one, the
    /// infinities and NaN, which neither 8 bit colour nor a lossy picture keeps.
    fn write_numbers_exr(path: &Path, w: usize, h: usize) {
        use exr::prelude::*;
        let special = [-2.0f32, 0.0, -0.0, 1.5, 3.25, 1e-3, f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 65504.0, -7.75];
        let channels = SpecificChannels::rgb(move |p: Vec2<usize>| {
            let k = p.y() * w + p.x();
            let v = |c: usize| if k * 3 + c < special.len() { special[k * 3 + c] } else { (noise(k * 3 + c) % 4000) as f32 / 10.0 - 200.0 };
            (f16::from_f32(v(0)), f16::from_f32(v(1)), f16::from_f32(v(2)))
        });
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        Image::from_encoded_channels((w, h), Encoding::SMALL_LOSSLESS, channels).write().to_file(path).unwrap();
    }

    #[test]
    fn a_floating_point_file_of_numbers_is_kept_with_its_original_by_both_the_one_tile_and_the_tiled_conversion() {
        if !tools() {
            return;
        }
        let dir = folder("exr_numbers");
        // outside the folder of the sky every sample is to be kept: an unknown folder, and the elevation models
        let (unknown, dem) = (dir.join("unknown/values.exr"), dir.join("dem/heights.exr"));
        write_numbers_exr(&unknown, 512, 256);
        write_numbers_exr(&dem, 512, 256);
        let bytes = (fs::read(&unknown).unwrap(), fs::read(&dem).unwrap());
        // one tile, and cut into tiles by the most pixels of a tile and by the memory
        for opts in [options(u64::MAX), options(10_000), Options { budget: 1 << 20, ..options(u64::MAX) }] {
            let out = run(&dir, &[], &opts, &quiet);
            assert_eq!(out.len(), 2);
            for o in &out {
                assert!(matches!(&o.status, Status::Kept(why) if why.contains("numbers")) && !o.deleted, "{}: {:?}", o.rel, o);
            }
            assert!((fs::read(&unknown).unwrap(), fs::read(&dem).unwrap()) == bytes, "the originals are there as they were");
            assert!(!mosaic::set_path(&unknown).exists() && !mosaic::set_path(&dem).exists() && !mosaic::present(&dir.join("unknown/values.jxlset")));
        }
        // a set that an earlier version made of such a file (8 bit colour that it took for every sample) does not let the
        // original go, and no longer stands for it
        let made = convert_exr_tiled(&unknown, DATA, &options(10_000), &quiet).unwrap();
        assert!(made.verified.exact && made.depth >= 1, "what the earlier version did: {:?}", made);
        let out = run(&dir, &["unknown".to_string()], &options(10_000), &quiet);
        assert!(matches!(&out[0].status, Status::Kept(_)) && !out[0].deleted && fs::read(&unknown).unwrap() == bytes.0, "{:?}", out[0]);
        assert!(!mosaic::set_path(&unknown).exists());
        fs::remove_dir_all(dir).ok();
    }

    /// Every file below `dir` and its bytes.
    fn snapshot(dir: &Path) -> std::collections::BTreeMap<PathBuf, Vec<u8>> {
        let (mut out, mut todo) = (std::collections::BTreeMap::new(), vec![dir.to_path_buf()]);
        while let Some(d) = todo.pop() {
            for e in fs::read_dir(&d).unwrap().flatten() {
                let p = e.path();
                if p.is_dir() {
                    todo.push(p);
                } else {
                    out.insert(p.strip_prefix(dir).unwrap().to_path_buf(), fs::read(&p).unwrap());
                }
            }
        }
        assert!(!out.is_empty(), "{} has files", dir.display());
        out
    }

    #[test]
    fn the_quarter_size_copy_of_a_star_map_never_takes_the_place_of_the_set_of_another_file() {
        if !tools() {
            return;
        }
        let dir = folder("quarter_owner");
        let sky = dir.join("sky");
        let grey = vec![173u8; 32 * 32];
        // a TIFF and a PNG of their own, converted and their originals deleted: their sets are all that is left of them
        put(&dir, "sky/a_quarter.tif", &make_tiff(32, 32, 8, 1, &grey));
        write_png(&sky.join("b_quarter.png"), (32, 32), png::ColorType::Grayscale, png::BitDepth::Eight, &grey);
        let out = run(&dir, &[], &options(u64::MAX), &quiet);
        assert!(out.len() == 2 && out.iter().all(|o| matches!(o.status, Status::Converted(_)) && o.deleted), "{:?}", out);
        let (qa, qb) = (sky.join("a_quarter.jxlset"), sky.join("b_quarter.jxlset"));
        let before = (snapshot(&qa), snapshot(&qb));
        assert!(quarter_parent(&qa).is_none() && quarter_parent(&qb).is_none(), "neither is a copy");
        // the star maps whose quarter-size copies would have their names (cut into tiles, with the memory for a copy)
        for s in ["a", "b"] {
            write_sky_exr(&sky.join(format!("{}.exr", s)), 256, 128, exr::image::Encoding::SMALL_LOSSLESS);
        }
        let said = std::cell::RefCell::new(Vec::new());
        let out = run(&dir, &[], &options(4096), &|l: &str| said.borrow_mut().push(l.to_string()));
        assert!(out.len() == 2 && out.iter().all(|o| matches!(o.status, Status::Converted(_)) && o.deleted), "{:?}", out);
        assert!(mosaic::present(&sky.join("a.exr")) && mosaic::present(&sky.join("b.exr")), "the star maps are converted");
        assert!((snapshot(&qa), snapshot(&qb)) == before, "the sets of the TIFF and the PNG are as they were, byte for byte");
        assert!(mosaic::present(&sky.join("a_quarter.tif")) && mosaic::present(&sky.join("b_quarter.png")));
        assert_eq!(said.borrow().iter().filter(|l| l.contains("no copy of a quarter of the size")).count(), 2, "{:?}", said.borrow());
        // an original of a copy's name that is still there, converted in the same run after the star map: its own set
        write_sky_exr(&sky.join("c.exr"), 256, 128, exr::image::Encoding::SMALL_LOSSLESS);
        write_png(&sky.join("c_quarter.png"), (32, 32), png::ColorType::Grayscale, png::BitDepth::Eight, &grey);
        let keep = Options { keep_source: true, ..options(4096) };
        let out = run(&dir, &["sky/c".to_string()], &keep, &quiet);
        assert!(out.len() == 2 && out.iter().all(|o| matches!(o.status, Status::Converted(_))), "{:?}", out);
        let (_, index) = mosaic::whole_set(&sky.join("c_quarter.png")).expect("the set of the PNG");
        assert_eq!((index.source.as_str(), index.layout.width, index.layout.channels), ("c_quarter.png", 32, 1));
        assert!(quarter_parent(&sky.join("c_quarter.jxlset")).is_none());
        // the conversion of a star map fails after its copy is made (its set cannot take its place): the copy is its own,
        // the original stays, and the next run makes both
        let d = sky.join("d.exr");
        write_sky_exr(&d, 256, 128, exr::image::Encoding::SMALL_LOSSLESS);
        fs::write(sky.join("d.jxlset"), b"in the way").unwrap();
        let out = run(&dir, &["sky/d".to_string()], &options(4096), &quiet);
        assert!(matches!(out[0].status, Status::Failed(_)) && !out[0].deleted && d.exists(), "{:?}", out[0]);
        let qd = sky.join("d_quarter.jxlset");
        assert_eq!(quarter_parent(&qd).as_deref(), Some("d.exr"));
        fs::remove_file(sky.join("d.jxlset")).unwrap();
        let out = run(&dir, &["sky/d".to_string()], &options(4096), &quiet);
        assert!(matches!(out[0].status, Status::Converted(_)) && out[0].deleted && mosaic::present(&d), "{:?}", out[0]);
        assert_eq!(quarter_parent(&qd).as_deref(), Some("d.exr"), "made again over its own copy");
        // a file of the copy's name that comes later does not take the place of the copy either, and stays
        let copy = snapshot(&qd);
        write_png(&sky.join("d_quarter.png"), (32, 32), png::ColorType::Grayscale, png::BitDepth::Eight, &grey);
        let out = run(&dir, &["sky/d_quarter".to_string()], &options(4096), &quiet);
        assert!(matches!(&out[0].status, Status::Failed(why) if why.contains("d.exr")) && !out[0].deleted && sky.join("d_quarter.png").exists(), "{:?}", out[0]);
        assert!(snapshot(&qd) == copy);
        // a copy made before the copies named their picture is still known for one
        fs::remove_file(qd.join(QUARTER_FILE)).unwrap();
        assert_eq!(quarter_parent(&qd).as_deref(), Some("d.exr"));
        fs::remove_dir_all(dir).ok();
    }

    // two small baseline JPEG pictures (made with PIL): colour 20 x 12 and grey 13 x 9
    const JPEG_RGB: &str = "ffd8ffe000104a46494600010100000100010000ffdb0043000a07070807060a0808080b0a0a0b0e18100e0d0d0e1d15161118231f2524221f2221262b372f26293429212230413134393b3e3e3e252e4449433c48373d3e3bffdb0043010a0b0b0e0d0e1c10101c3b2822283b3b3b3b3b3b3b3b3b3b3b3b3b3b3b3b3b3b3b3b3b3b3b3b3b3b3b3b3b3b3b3b3b3b3b3b3b3b3b3b3b3b3b3b3b3b3b3b3b3bffc0001108000c001403012200021101031101ffc4001f0000010501010101010100000000000000000102030405060708090a0bffc400b5100002010303020403050504040000017d01020300041105122131410613516107227114328191a1082342b1c11552d1f02433627282090a161718191a25262728292a3435363738393a434445464748494a535455565758595a636465666768696a737475767778797a838485868788898a92939495969798999aa2a3a4a5a6a7a8a9aab2b3b4b5b6b7b8b9bac2c3c4c5c6c7c8c9cad2d3d4d5d6d7d8d9dae1e2e3e4e5e6e7e8e9eaf1f2f3f4f5f6f7f8f9faffc4001f0100030101010101010101010000000000000102030405060708090a0bffc400b51100020102040403040705040400010277000102031104052131061241510761711322328108144291a1b1c109233352f0156272d10a162434e125f11718191a262728292a35363738393a434445464748494a535455565758595a636465666768696a737475767778797a82838485868788898a92939495969798999aa2a3a4a5a6a7a8a9aab2b3b4b5b6b7b8b9bac2c3c4c5c6c7c8c9cad2d3d4d5d6d7d8d9dae2e3e4e5e6e7e8e9eaf2f3f4f5f6f7f8f9faffda000c03010002110311003f00e16d7c3f9c7c95b36be1dce3e4fd2ba8b3b2838f96b7ecec60e3e4af0e9d7757738b2dcdea2b1c747e1bf907c9fa515e95158dbec1f2515d8a8267d8c73aa9647fffd9";
    const JPEG_GREY: &str = "ffd8ffe000104a46494600010100000100010000ffdb004300080606070605080707070909080a0c140d0c0b0b0c1912130f141d1a1f1e1d1a1c1c20242e2720222c231c1c2837292c30313434341f27393d38323c2e333432ffc0000b080009000d01011100ffc4001f0000010501010101010100000000000000000102030405060708090a0bffc400b5100002010303020403050504040000017d01020300041105122131410613516107227114328191a1082342b1c11552d1f02433627282090a161718191a25262728292a3435363738393a434445464748494a535455565758595a636465666768696a737475767778797a838485868788898a92939495969798999aa2a3a4a5a6a7a8a9aab2b3b4b5b6b7b8b9bac2c3c4c5c6c7c8c9cad2d3d4d5d6d7d8d9dae1e2e3e4e5e6e7e8e9eaf1f2f3f4f5f6f7f8f9faffda0008010100003f00e6bc0ba57faaf97d2bd1bc53e3f87e1ddb69b6eba5c7a94f768eef18bb11344ab80a48dac70c4b0078fb87af6e63c0bff2cbf0ac9f8d9ff23969ff00f60a8bff0046cd5fffd9";

    /// A FITS file of one image of 32 bit floating point samples (given as bit patterns), with the cards of `extra`.
    fn make_fits(w: usize, h: usize, samples: &[u32], extra: &[&str]) -> Vec<u8> {
        let mut cards = vec![format!("{:<8}= {:>20}", "SIMPLE", "T"), format!("{:<8}= {:>20}", "BITPIX", "-32"), format!("{:<8}= {:>20}", "NAXIS", "2"), format!("{:<8}= {:>20}", "NAXIS1", w), format!("{:<8}= {:>20}", "NAXIS2", h)];
        cards.extend(extra.iter().map(|c| c.to_string()));
        cards.push("END".to_string());
        let mut out: Vec<u8> = cards.iter().flat_map(|c| format!("{:<80}", c).into_bytes()).collect();
        out.resize(out.len().div_ceil(2880) * 2880, b' ');
        samples.iter().for_each(|s| out.extend_from_slice(&s.to_be_bytes()));
        out.resize(out.len().div_ceil(2880) * 2880, 0);
        out
    }

    #[test]
    fn a_jpeg_picture_and_a_fits_image_are_stored_without_any_change_and_come_back_byte_for_byte() {
        if !tools() {
            return;
        }
        let dir = folder("jpegfits");
        let (rgb, grey) = (unhex(JPEG_RGB), unhex(JPEG_GREY));
        // every kind of float there is, as bit patterns: NaNs with a payload, infinities, both zeros, the smallest and the
        // largest numbers, and noise
        let mut samples: Vec<u32> = (0..61 * 47).map(|i| (noise(i) as f32 / 1e5 - 9000.0).to_bits()).collect();
        samples[..9].copy_from_slice(&[0x7FC1_2345, 0xFFC0_0001, 0x7F80_0001, 0x7F80_0000, 0xFF80_0000, 0x8000_0000, 0x0000_0001, 0x7F7F_FFFF, 0x0000_0000]);
        let fits = make_fits(61, 47, &samples, &["BSCALE  =                  1.0 / a scale", "COMMENT a note, with a / slash and = signs"]);
        put(&dir, "bodies/venus/uv.jpg", &rgb);
        put(&dir, "bodies/venus/grey.JPEG", &grey);
        put(&dir, "bodies/jupiter/opal_x.fits", &fits);
        let keep = Options { keep_source: true, ..options(u64::MAX) };
        let out = run(&dir, &[], &keep, &quiet);
        assert_eq!(out.len(), 3);
        for o in &out {
            let s = summary(o);
            assert!(s.kind == Kind::Lossless && s.verified.exact && s.tiles == 1 && !o.deleted, "{}: {:?}", o.rel, s);
        }
        // the JPEG files are made again from their sets as they were, and the sets are of the size of the pictures
        for (rel, original, channels, size) in [("bodies/venus/uv.jpg", &rgb, 3, (20, 12)), ("bodies/venus/grey.JPEG", &grey, 1, (13, 9))] {
            let (set, index) = mosaic::whole_set(&dir.join(rel)).unwrap();
            assert_eq!((index.layout.width, index.layout.height, index.layout.channels, index.layout.bits), (size.0, size.1, channels, 8), "{}", rel);
            let back = dir.join("_work/back.jpg");
            fs::create_dir_all(dir.join("_work")).unwrap();
            jxl::decode_to_file(&set.join("q.jxl"), &back, 1).unwrap();
            assert!(&fs::read(&back).unwrap() == original, "{} does not come back as it was", rel);
        }
        // the FITS image: every bit pattern comes back, and the header of the file is kept
        let (set, index) = mosaic::whole_set(&dir.join("bodies/jupiter/opal_x.fits")).unwrap();
        assert_eq!((index.layout.width, index.layout.height, index.layout.channels, index.layout.bits, index.layout.sample_format), (61, 47, 1, 32, 3));
        assert_eq!(fs::read(set.join(FITS_HEADER)).unwrap(), fits[..2880]);
        let pfm = dir.join("_work/back.pfm");
        jxl::decode_to_file(&set.join("q.jxl"), &pfm, 1).unwrap();
        let (w, h, rows) = jxl::read_pfm(&pfm).unwrap();
        assert_eq!((w, h), (61, 47));
        assert!(rows.chunks_exact(4).zip(&samples).all(|(s, want)| u32::from_le_bytes([s[0], s[1], s[2], s[3]]) == *want), "a sample came back changed");
        assert!(Mosaic::open(&set).is_err(), "the game's raster reader does not take floating point samples");
        // a set that no longer reads back as its original is not trusted: it is made again from that original, which goes
        // only once the new set is proven
        let tile = dir.join("bodies/venus/uv.jxlset/q.jxl");
        let mut bytes = fs::read(&tile).unwrap();
        let at = bytes.len() * 2 / 3;
        bytes[at..at + 16].iter_mut().for_each(|b| *b ^= 0x55);
        fs::write(&tile, &bytes).unwrap();
        let tile = dir.join("bodies/jupiter/opal_x.jxlset/q.jxl");
        let mut bytes = fs::read(&tile).unwrap();
        let at = bytes.len() / 2;
        bytes[at..at + 16].iter_mut().for_each(|b| *b ^= 0x55);
        fs::write(&tile, &bytes).unwrap();
        let out = run(&dir, &[], &options(u64::MAX), &quiet);
        let state: Vec<(String, bool, bool)> = out.iter().map(|o| (o.rel.clone(), matches!(o.status, Status::Converted(_)), o.deleted)).collect();
        assert_eq!(state, [("bodies/jupiter/opal_x.fits".to_string(), true, true), ("bodies/venus/grey.JPEG".to_string(), false, true), ("bodies/venus/uv.jpg".to_string(), true, true)], "{:?}", out);
        assert!(out.iter().all(|o| !matches!(&o.status, Status::Converted(s) if !s.verified.exact)), "{:?}", out);
        assert!(discover(&dir).is_empty() && sets(&dir).len() == 3);
        let (set, _) = mosaic::whole_set(&dir.join("bodies/venus/uv.jpg")).unwrap();
        let back = dir.join("_work/again.jpg");
        jxl::decode_to_file(&set.join("q.jxl"), &back, 1).unwrap();
        assert!(fs::read(&back).unwrap() == rgb, "the set made again gives the picture back");
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn what_is_not_a_jpeg_picture_or_a_plain_fits_image_is_kept_with_the_reason() {
        if !tools() {
            return;
        }
        let dir = folder("notjpegfits");
        let good = make_fits(4, 3, &[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12], &[]);
        let mut ints = good.clone();
        let at = ints.windows(3).position(|w| w == b"-32").unwrap();
        ints[at..at + 3].copy_from_slice(b" 16");
        let mut two = good.clone();
        two.extend_from_slice(&[b' '; 2880]);
        // 8 bit samples in four components (CMYK) are not a picture this reads either
        let mut cmyk = unhex(JPEG_RGB);
        let sof = cmyk.windows(2).position(|w| w == [0xFF, 0xC0]).unwrap();
        cmyk[sof + 9] = 4;
        for (rel, bytes) in [("o/text.jpg", b"not a picture at all".to_vec()), ("o/cmyk.jpg", cmyk), ("o/ints.fits", ints), ("o/two.fits", two), ("o/cut.fits", good[..good.len() - 100].to_vec()), ("o/plain.txt.fits", b"SIMPLE".to_vec())] {
            put(&dir, rel, &bytes);
        }
        let out = run(&dir, &[], &options(u64::MAX), &quiet);
        assert_eq!(out.len(), 6);
        for o in &out {
            assert!(matches!(&o.status, Status::Kept(why) if !why.is_empty()) && !o.deleted && dir.join(&o.rel).exists(), "{}: {:?}", o.rel, o.status);
        }
        assert!(sets(&dir).is_empty() && !dir.join("o/text.jxlset.partial").exists());
        // the same file with a good header is converted
        put(&dir, "o/good.fits", &good);
        let out = run(&dir, &["good".to_string()], &options(u64::MAX), &quiet);
        assert!(out.len() == 1 && summary(&out[0]).verified.exact && out[0].deleted);
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_set_stays_with_the_file_it_was_made_from_and_an_original_that_changed_meanwhile_is_not_deleted() {
        if !tools() {
            return;
        }
        let dir = folder("owner");
        // a.tif is converted and gone: a.png would have the same set, and must not replace it
        put(&dir, "same/a.tif", &make_tiff(8, 8, 8, 1, &[1u8; 64]));
        let out = run(&dir, &[], &options(u64::MAX), &quiet);
        assert!(out.len() == 1 && summary(&out[0]).verified.exact && out[0].deleted, "{:?}", out);
        write_png(&dir.join("same/a.png"), (8, 8), png::ColorType::Grayscale, png::BitDepth::Eight, &[2u8; 64]);
        let out = run(&dir, &[], &options(u64::MAX), &quiet);
        assert!(out.len() == 1 && matches!(&out[0].status, Status::Failed(why) if why.contains("a.tif")) && !out[0].deleted, "{:?}", out);
        assert!(dir.join("same/a.png").exists());
        assert_eq!(mosaic::whole_set(&dir.join("same/a.tif")).map(|(_, i)| i.source), Some("a.tif".to_string()), "the set of a.tif was replaced");
        // an original that is replaced while its set is proven (downloaded again) stays: the proof was of the file before
        let late = dir.join("late/b.tif");
        put(&dir, "late/b.tif", &make_tiff(8, 8, 8, 1, &[3u8; 64]));
        let newer = make_tiff(10, 10, 8, 1, &[4u8; 100]);
        let swap = |m: &str| {
            if m.contains(" MB -> ") {
                fs::write(&late, &newer).unwrap();
            }
        };
        let out = run(&dir, &["late/".to_string()], &options(u64::MAX), &swap);
        assert!(out.len() == 1 && matches!(&out[0].status, Status::Failed(why) if why.contains("changed")) && !out[0].deleted, "{:?}", out);
        assert_eq!(fs::read(&late).unwrap(), newer);
        // the new file is converted on the next run, and then it goes
        let out = run(&dir, &["late/".to_string()], &options(u64::MAX), &quiet);
        assert!(out.len() == 1 && summary(&out[0]).verified.exact && out[0].deleted && !late.exists(), "{:?}", out);
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_fits_original_is_deleted_only_when_the_header_that_the_set_keeps_restores_it() {
        if !tools() {
            return;
        }
        let dir = folder("fitsheader");
        let fits = make_fits(5, 4, &(1..=20).collect::<Vec<u32>>(), &["COMMENT kept in the set"]);
        let path = put(&dir, "bodies/x/f.fits", &fits);
        let out = run(&dir, &[], &Options { keep_source: true, ..options(u64::MAX) }, &quiet);
        assert!(out.len() == 1 && summary(&out[0]).verified.exact && !out[0].deleted, "{:?}", out);
        let header = dir.join("bodies/x/f.jxlset").join(FITS_HEADER);
        assert_eq!(fs::read(&header).unwrap(), fits[..2880]);
        // a set without its header, or with another one, does not give the file back: it is made again from the original,
        // with the header of the file, and the file goes only then
        for damage in 0..2 {
            if damage == 0 {
                fs::remove_file(&header).unwrap();
            } else {
                let mut other = fits[..2880].to_vec();
                other[5 * 80 + 12] = b'Z';
                fs::write(&header, &other).unwrap();
            }
            let lines = Mutex::new(Vec::new());
            let out = run(&dir, &[], &options(u64::MAX), &|m| lines.lock().unwrap().push(m.to_string()));
            assert!(out.len() == 1 && summary(&out[0]).verified.exact && out[0].deleted && !path.exists(), "{:?}", out);
            assert!(lines.lock().unwrap().iter().any(|l| l.contains("does not read back as the original")), "the damaged set was found");
            assert_eq!(fs::read(&header).unwrap(), fits[..2880]);
            if damage == 0 {
                // the original back, with the time of the one the set was made from: the set stands for it again
                let index = Index::read(&mosaic::set_path(&path)).unwrap();
                put(&dir, "bodies/x/f.fits", &fits);
                let t = std::time::UNIX_EPOCH + std::time::Duration::from_nanos(index.source_mtime_ns.unwrap());
                fs::File::options().write(true).open(&path).unwrap().set_modified(t).unwrap();
                assert!(mosaic::whole_set(&path).is_some());
            }
        }
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_png_of_values_that_reading_would_replace_is_kept_as_data_and_a_picture_is_converted_in_its_colours() {
        if !tools() {
            return;
        }
        let dir = folder("pngvalues");
        let palette_png = |rel: &str| {
            let path = dir.join(rel);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            let mut enc = png::Encoder::new(io::BufWriter::new(fs::File::create(path).unwrap()), 8, 8);
            enc.set_color(png::ColorType::Indexed);
            enc.set_depth(png::BitDepth::Eight);
            enc.set_palette(vec![60u8, 60, 60, 110, 100, 90, 160, 150, 140, 210, 200, 190]);
            let classes: Vec<u8> = (0..64).map(|i| (i / 16) as u8).collect();
            enc.write_header().unwrap().write_image_data(&classes).unwrap();
        };
        // class numbers as palette indices and a mask of two bit values are data: reading them would give colours and
        // 8 bit samples instead of the values of the file, so they stay as they are
        palette_png("unknown/classes.png");
        write_png(&dir.join("unknown/mask.png"), (8, 8), png::ColorType::Grayscale, png::BitDepth::Two, &[0b0110_0110u8; 16]);
        // the same palette picture is a picture: it is shown in its colours
        palette_png("bodies/maps/picture.png");
        let out = run(&dir, &[], &options(u64::MAX), &quiet);
        assert_eq!(out.len(), 3);
        for o in &out {
            match o.rel.as_str() {
                "bodies/maps/picture.png" => assert!(matches!(&o.status, Status::Converted(s) if s.kind == Kind::Lossy) && o.deleted, "{}: {:?}", o.rel, o.status),
                _ => assert!(matches!(&o.status, Status::Kept(why) if why.contains("PNG")) && !o.deleted && dir.join(&o.rel).exists(), "{}: {:?}", o.rel, o.status),
            }
        }
        assert_eq!(sets(&dir), ["bodies/maps/picture.jxlset"]);
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_tiff_placed_by_a_model_transformation_is_kept_because_a_set_would_not_know_where_it_lies() {
        if !tools() {
            return;
        }
        let dir = folder("transform");
        let plain = make_tiff(8, 8, 8, 1, &[5u8; 64]);
        let matrix: Vec<u8> = (0..16).flat_map(|i| (i as f64).to_le_bytes()).collect();
        put(&dir, "unknown/placed.tif", &with_tag(plain.clone(), 34264, 12, 16, matrix));
        put(&dir, "unknown/plain.tif", &plain);
        let out = run(&dir, &[], &options(u64::MAX), &quiet);
        assert_eq!(out.len(), 2);
        assert!(matches!(&out[0].status, Status::Kept(why) if why.contains("model transformation")) && !out[0].deleted && dir.join("unknown/placed.tif").exists(), "{:?}", out[0]);
        assert!(summary(&out[1]).verified.exact && out[1].deleted, "{:?}", out[1]);
        fs::remove_dir_all(dir).ok();
    }

    /// Adds a second page of 8 bit samples `fill` to a little-endian `make_tiff` file of `rows` rows of `row` bytes (a strip a
    /// row): a copy of its directory that reads its own strips, chained behind the first.
    fn with_second_page(mut t: Vec<u8>, rows: usize, row: usize, fill: u8) -> Vec<u8> {
        let ifd = u32::from_le_bytes(t[4..8].try_into().unwrap()) as usize;
        let n = u16::from_le_bytes(t[ifd..ifd + 2].try_into().unwrap()) as usize;
        let mut entries = t[ifd + 2..ifd + 2 + n * 12].to_vec();
        let data = t.len();
        t.extend(std::iter::repeat_n(fill, rows * row));
        let offsets = t.len() as u32;
        for y in 0..rows {
            t.extend_from_slice(&((data + y * row) as u32).to_le_bytes());
        }
        for e in entries.chunks_exact_mut(12) {
            if u16::from_le_bytes([e[0], e[1]]) == 273 {
                e[8..12].copy_from_slice(&offsets.to_le_bytes());
            }
        }
        let second = t.len() as u32;
        t.extend_from_slice(&(n as u16).to_le_bytes());
        t.extend_from_slice(&entries);
        t.extend_from_slice(&0u32.to_le_bytes());
        let next = ifd + 2 + n * 12;
        t[next..next + 4].copy_from_slice(&second.to_le_bytes());
        t
    }

    #[test]
    fn a_tiff_of_many_pages_and_an_animated_png_are_kept_whole_and_one_page_files_still_convert() {
        if !tools() {
            return;
        }
        let dir = folder("pages");
        let plain = make_tiff(8, 8, 8, 1, &[17u8; 64]);
        let pages = with_second_page(plain.clone(), 8, 8, 203);
        // the reader sees the first page and that more follow
        let t = Tiff::open(&put(&dir, "probe/pages.tif", &pages)).unwrap();
        assert!(t.more_images && t.width == 8 && t.height == 8);
        let mut row = [0u8; 8];
        t.read_row(7, 0, 8, &mut row).unwrap();
        assert_eq!(row, [17u8; 8], "the first page is what is read");
        assert!(!Tiff::open(&put(&dir, "probe/plain.tif", &plain)).unwrap().more_images);
        fs::remove_dir_all(dir.join("probe")).unwrap();
        // sub-images hang off the first directory: a set would drop them as well
        let first = u32::from_le_bytes(plain[4..8].try_into().unwrap());
        let sub = with_tag(plain.clone(), 330, 4, 1, first.to_le_bytes().to_vec());
        let animated = dir.join("bodies/maps/animated.png");
        fs::create_dir_all(animated.parent().unwrap()).unwrap();
        {
            let mut enc = png::Encoder::new(io::BufWriter::new(fs::File::create(&animated).unwrap()), 8, 8);
            enc.set_color(png::ColorType::Grayscale);
            enc.set_depth(png::BitDepth::Eight);
            enc.set_animated(2, 0).unwrap();
            let mut w = enc.write_header().unwrap();
            w.write_image_data(&[17u8; 64]).unwrap();
            w.write_image_data(&[203u8; 64]).unwrap();
        }
        let kept: Vec<(&str, Vec<u8>)> = vec![
            ("bodies/maps/pages.tif", pages.clone()),
            ("unknown/pages.tif", pages),
            ("unknown/subimages.tif", sub),
            ("bodies/maps/animated.png", fs::read(&animated).unwrap()),
        ];
        for (rel, bytes) in &kept {
            put(&dir, rel, bytes);
        }
        put(&dir, "bodies/maps/plain.tif", &plain);
        write_png(&dir.join("bodies/maps/still.png"), (8, 8), png::ColorType::Grayscale, png::BitDepth::Eight, &[17u8; 64]);
        let out = run(&dir, &[], &options(u64::MAX), &quiet);
        assert_eq!(out.len(), 6, "{:?}", out);
        for o in &out {
            match kept.iter().find(|(rel, _)| *rel == o.rel) {
                Some((_, bytes)) => {
                    let why = if o.rel.ends_with(".png") { "animated" } else { "more than one image" };
                    assert!(matches!(&o.status, Status::Kept(w) if w.contains(why)) && !o.deleted, "{}: {:?}", o.rel, o.status);
                    assert_eq!(&fs::read(dir.join(&o.rel)).unwrap(), bytes, "{}: the original is untouched", o.rel);
                    assert!(!mosaic::set_path(&dir.join(&o.rel)).exists(), "{}: no set", o.rel);
                }
                None => assert!(matches!(o.status, Status::Converted(_)) && o.deleted, "{}: {:?}", o.rel, o.status),
            }
        }
        assert_eq!(sets(&dir), ["bodies/maps/plain.jxlset", "bodies/maps/still.jxlset"]);
        // a later run keeps them the same way
        let again = run(&dir, &[], &options(u64::MAX), &quiet);
        assert!(again.iter().filter(|o| kept.iter().any(|(rel, _)| *rel == o.rel)).all(|o| matches!(o.status, Status::Kept(_)) && !o.deleted), "{:?}", again);
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_tiff_of_palette_indexes_or_of_another_colour_meaning_is_kept_and_grey_and_rgb_ones_convert() {
        if !tools() {
            return;
        }
        let dir = folder("photometric");
        let indexes: Vec<u8> = (0..64).map(|i| (i / 16) as u8).collect();
        let short = |v: u16| v.to_le_bytes().to_vec();
        // red, green, blue and yellow for the indexes 0 to 3, 16 bit levels in three planes of 256
        let mut map = vec![0u16; 768];
        for (i, (r, g, b)) in [(65535u16, 0u16, 0u16), (0, 65535, 0), (0, 0, 65535), (65535, 65535, 0)].into_iter().enumerate() {
            (map[i], map[256 + i], map[512 + i]) = (r, g, b);
        }
        let colours: Vec<u8> = map.iter().flat_map(|v| v.to_le_bytes()).collect();
        let palette = with_tag(with_tag(make_tiff(8, 8, 8, 1, &indexes), 262, 3, 1, short(3)), 320, 3, 768, colours);
        let white_is_zero = with_tag(make_tiff(8, 8, 8, 1, &indexes), 262, 3, 1, short(0));
        let flipped = with_tag(make_tiff(8, 8, 8, 1, &indexes), 274, 3, 1, short(4));
        let kept: Vec<(&str, Vec<u8>, &str)> = vec![
            ("bodies/maps/palette.tif", palette.clone(), "colour map"),
            ("unknown/classes.tif", palette, "colour map"),
            ("bodies/maps/negative.tif", white_is_zero, "photometric interpretation 0"),
            ("bodies/maps/flipped.tif", flipped, "orientation 4"),
        ];
        for (rel, bytes, _) in &kept {
            put(&dir, rel, bytes);
        }
        let rgb: Vec<u8> = (0..64).flat_map(|i| [(i % 8 * 24) as u8, (i / 8 * 24) as u8, 120]).collect();
        put(&dir, "bodies/maps/grey.tif", &with_tag(make_tiff(8, 8, 8, 1, &indexes), 262, 3, 1, short(1)));
        put(&dir, "bodies/maps/rgb.tif", &with_tag(make_tiff(8, 8, 8, 3, &rgb), 262, 3, 1, short(2)));
        let out = run(&dir, &[], &options(u64::MAX), &quiet);
        assert_eq!(out.len(), 6, "{:?}", out);
        for o in &out {
            match kept.iter().find(|(rel, _, _)| *rel == o.rel) {
                Some((_, bytes, why)) => {
                    assert!(matches!(&o.status, Status::Kept(w) if w.contains(why)) && !o.deleted, "{}: {:?}", o.rel, o.status);
                    assert_eq!(&fs::read(dir.join(&o.rel)).unwrap(), bytes, "{}: the original is untouched", o.rel);
                }
                None => assert!(matches!(o.status, Status::Converted(_)) && o.deleted, "{}: {:?}", o.rel, o.status),
            }
        }
        assert_eq!(sets(&dir), ["bodies/maps/grey.jxlset", "bodies/maps/rgb.jxlset"]);
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn an_original_replaced_by_one_of_the_same_length_is_the_raster_and_its_set_is_made_again() {
        if !tools() {
            return;
        }
        let dir = folder("samelength");
        let path = dir.join(DEM_FILE);
        let write = |v: i16, secs: u64| {
            let heights: Vec<u8> = (0..72 * 36).flat_map(|_| v.to_le_bytes()).collect();
            write_global_raster(&path, (72, 36), 16, 1, &heights);
            fs::File::options().write(true).open(&path).unwrap().set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs)).unwrap();
        };
        let height = || GeoRaster::open(&path, 0.0).unwrap().sample(0.0, 0.0).unwrap()[0];
        let stamp = || crate::overview::Sources::of(&crate::geo::Geo::open(&dir));
        let index_time = || fs::metadata(mosaic::set_path(&path).join(mosaic::INDEX)).unwrap().modified().unwrap();
        let keep = Options { keep_source: true, ..options(u64::MAX) };
        write(100, 1_600_000_000);
        let out = run(&dir, &[], &keep, &quiet);
        assert!(summary(&out[0]).verified.exact && !out[0].deleted, "{:?}", out);
        assert_eq!(height(), 100.0);
        let first = stamp();
        // replaced by a file of the same length, a second later: the file is the raster, and the map of the planet sees it
        let length = fs::metadata(&path).unwrap().len();
        write(200, 1_600_000_001);
        assert_eq!(fs::metadata(&path).unwrap().len(), length);
        assert!(mosaic::whole_set(&path).is_none(), "the set is of the file before");
        assert_eq!(height(), 200.0, "the game reads the new file");
        assert_ne!(stamp(), first);
        // a run that keeps the originals makes the set again, and a run with nothing changed uses it as it is
        let out = run(&dir, &[], &keep, &quiet);
        assert!(matches!(out[0].status, Status::Converted(_)) && !out[0].deleted, "{:?}", out[0]);
        assert!(mosaic::whole_set(&path).is_some());
        assert_eq!(height(), 200.0);
        let (made, stamped) = (index_time(), stamp());
        let out = run(&dir, &[], &keep, &quiet);
        assert!(matches!(out[0].status, Status::Already) && !out[0].deleted, "{:?}", out[0]);
        assert_eq!((index_time(), stamp()), (made, stamped));
        // the original goes; a file of the same length put back later is the raster again, until its own set is made
        let out = run(&dir, &[], &options(u64::MAX), &quiet);
        assert!(matches!(out[0].status, Status::Already) && out[0].deleted && !path.exists(), "{:?}", out[0]);
        assert_eq!(height(), 200.0, "the set stands for the deleted file");
        let gone = stamp();
        write(300, 1_600_000_002);
        assert_eq!(height(), 300.0);
        assert_ne!(stamp(), gone);
        let out = run(&dir, &[], &options(u64::MAX), &quiet);
        assert!(matches!(out[0].status, Status::Converted(_)) && out[0].deleted && !path.exists(), "{:?}", out[0]);
        assert_eq!(height(), 300.0);
        fs::remove_dir_all(dir).ok();
    }
}
