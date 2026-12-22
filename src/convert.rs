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
use std::io::{self, BufReader};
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
    if name.contains("lola_albedo") || name.starts_with("gibs_viirs_bt_") || name.ends_with("_tday.png") || name.ends_with("_tnight.png") {
        // measurements wherever they lie: the albedo of the Moon, the brightness temperatures of Earth, the maps of
        // the temperatures of the bodies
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
        Options { budget: mosaic::DEFAULT_BUDGET, jobs: std::thread::available_parallelism().map_or(4, |n| n.get()).min(16), keep_source: false, tile_pixels: u64::MAX }
    }
}

/// An original that is read in strips of rows.
trait Source: Sync {
    fn layout(&self) -> &Layout;
    /// Rows `y0..y0+n`, pixel by pixel, 16 bit samples little-endian (what `Mosaic::read_row` gives).
    fn rows(&self, y0: usize, n: usize, out: &mut Vec<u8>) -> io::Result<()>;
}

struct TiffSource {
    tiff: Tiff,
    layout: Layout,
}

impl TiffSource {
    fn open(path: &Path) -> io::Result<TiffSource> {
        let t = Tiff::open(path).map_err(|e| unsupported(format!("not read as a TIFF: {}", e)))?;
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
}

impl PngSource {
    fn open(path: &Path, budget: u64) -> io::Result<PngSource> {
        let mut decoder = png::Decoder::new(BufReader::new(fs::File::open(path)?));
        decoder.set_transformations(png::Transformations::EXPAND);
        let mut reader = decoder.read_info().map_err(|e| unsupported(format!("not read as a PNG: {}", e)))?;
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
        Ok(PngSource { layout, data })
    }
}

impl Source for PngSource {
    fn layout(&self) -> &Layout {
        &self.layout
    }

    fn rows(&self, y0: usize, n: usize, out: &mut Vec<u8>) -> io::Result<()> {
        let row = self.layout.width * self.layout.bytes_per_pixel();
        let part = self.data.get(y0 * row..(y0 + n) * row).ok_or_else(|| bad("read out of range"))?;
        out.clear();
        out.extend_from_slice(part);
        Ok(())
    }
}

fn open_source(path: &Path, budget: u64) -> io::Result<Box<dyn Source>> {
    match path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase).as_deref() {
        Some("tif") | Some("tiff") => Ok(Box::new(TiffSource::open(path)?)),
        Some("png") => Ok(Box::new(PngSource::open(path, budget)?)),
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
        let back = mosaic::as_rows(img, c, l.nodata, self.offset);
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

fn is_exr(path: &Path) -> bool {
    path.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("exr"))
}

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

/// The Milky Way map (OpenEXR, 16 bit floating point, 16384 x 8192) is a picture too: `cjxl` makes a lossy JPEG XL of it
/// straight from the EXR, kept as a set of one tile. Its samples are floating point, so `mosaic` does not read it; the
/// game reduces it with `stars::build_milkyway` when its own picture is missing. The proof is that reduction (`exr_proof`).
fn convert_exr(path: &Path, policy: Policy, opts: &Options, log: &dyn Fn(&str)) -> io::Result<Summary> {
    let meta = exr::meta::MetaData::read_from_file(path, false).map_err(|e| unsupported(format!("not read as an OpenEXR picture: {}", e)))?;
    let head = meta.headers.first().ok_or_else(|| unsupported("an OpenEXR file without a picture"))?;
    let (w, h) = (head.layer_size.width(), head.layer_size.height());
    if w as u64 * h as u64 * 40 > opts.budget {
        return Err(unsupported("a picture this big is not converted within the memory budget"));
    }
    let layout = Layout { width: w, height: h, channels: 3, bits: 16, sample_format: 3, nodata: None, pixel_scale: None, tiepoint: None };
    let set = mosaic::set_path(path);
    let out = partial_dir(&set);
    let _ = fs::remove_dir_all(&out);
    let work = out.join("_work");
    fs::create_dir_all(&work)?;
    let threads = opts.jobs.clamp(1, 8) as u8;
    let started = Instant::now();
    log(&format!("  {}x{} floating point picture, lossy, distance {}: one tile, {} threads", w, h, policy.distance, threads));
    let finish = (|| -> io::Result<Summary> {
        let tile = out.join(mosaic::tile_name(0, 0, 0));
        let part = out.join("q.part");
        let status = jxl::spawn_encode_q(path, &part, Quality::Distance(policy.distance), policy.effort, threads, Stdio::null())?.wait()?;
        if !status.success() {
            return Err(bad(format!("the encoder failed ({})", status)));
        }
        fs::rename(&part, &tile)?;
        log(&format!("  made in {:.0} s; decoding it and reducing both pictures the way the game does", started.elapsed().as_secs_f64()));
        let verified = exr_proof(path, &tile, &work, threads)?;
        let bytes = fs::metadata(&tile)?.len();
        let index = Index {
            source: path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(),
            source_bytes: fs::metadata(path)?.len(),
            kind: Kind::Lossy,
            distance: shown(policy.distance),
            effort: policy.effort,
            layout: layout.clone(),
            offset: 0,
            depth: 0,
            tiles: vec![Tile { bytes, alpha: false, mean_error: verified.mean_error, max_error: verified.max_error }],
            verified: Some(verified.clone()),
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
        Ok(Summary { source_bytes: index.source_bytes, set_bytes: bytes, kind: Kind::Lossy, depth: 0, tiles: 1, verified })
    })();
    if finish.is_err() {
        let _ = fs::remove_dir_all(&out);
    }
    finish
}

/// Reads a set that an earlier run made back against the original once more, as the last check before the original is
/// deleted.
fn reverify(path: &Path, set: &Path, index: &Index, opts: &Options) -> io::Result<Verified> {
    if !is_exr(path) {
        return verify(set, &*open_source(path, opts.budget)?, index.kind);
    }
    let work = partial_dir(set).join("_work");
    let _ = fs::remove_dir_all(&work);
    fs::create_dir_all(&work)?;
    let proof = exr_proof(path, &set.join(mosaic::tile_name(0, 0, 0)), &work, opts.jobs.clamp(1, 8) as u8);
    let _ = fs::remove_dir_all(partial_dir(set));
    proof
}

/// Converts one raster into the set next to it (`mosaic::set_path`) and proves the set good. The original is not
/// touched.
fn convert_one(path: &Path, policy: Policy, opts: &Options, log: &dyn Fn(&str)) -> io::Result<Summary> {
    if is_exr(path) {
        return convert_exr(path, policy, opts, log);
    }
    let source = open_source(path, opts.budget)?;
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
    let job = Job { source: &*source, plan: &plan, policy, effort, offset, nodata, work: &work, out: &out };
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
            source_bytes: fs::metadata(path)?.len(),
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
        index.write(&out)?;
        log(&format!("  made in {:.0} s; reading the whole set back and comparing it with the original", started.elapsed().as_secs_f64()));
        let verified = verify(&out, &*source, policy.kind)?;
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

const EXTENSIONS: [&str; 4] = ["tif", "tiff", "png", "exr"];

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
        let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let earlier = mosaic::whole_set(&path).filter(|(_, i)| i.verified.as_ref().is_some_and(|v| v.exact || i.kind == Kind::Lossy) && i.source == name && i.source_bytes == size);
        log(&format!("{} ({:.1} MB)", rel, size as f64 / 1e6));
        let status = if let Some((set, index)) = earlier {
            log("  already converted and proven");
            if opts.keep_source {
                Status::Already
            } else {
                // the original is about to go: the set is read back against it once more
                log("  reading the set back against the original before it is deleted");
                match reverify(&path, &set, &index, opts) {
                    Ok(_) => Status::Already,
                    Err(e) => {
                        log(&format!("  FAILED: the set of an earlier run does not read back as the original: {} (the original is kept)", e));
                        Status::Failed(format!("the set of an earlier run does not read back as the original: {}", e))
                    }
                }
            }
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
            match delete_original(&path) {
                Ok(()) => {
                    deleted = true;
                    log("  original deleted");
                }
                Err(e) => log(&format!("  the original could not be deleted: {}", e)),
            }
        }
        outcomes.push(Outcome { rel, status, deleted });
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
            "--budget-gb" | "--jobs" => {
                let Some(v) = it.next().and_then(|v| v.parse::<f64>().ok()).filter(|v| v.is_finite() && *v >= 1.0) else {
                    eprintln!("convert-data: {} needs a number, at least 1\n\n{}", a, crate::cli::USAGE);
                    return 2;
                };
                if a == "--jobs" {
                    opts.jobs = v as usize;
                } else {
                    opts.budget = (v * (1u64 << 30) as f64) as u64;
                }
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
        for rel in [DEM_FILE, THEMIS_DAY_FILE, THEMIS_NIGHT_FILE, "bodies/moon/lola_albedo_1064nm_10ppd.tif", "bodies/maps/moon_tday.png", "bodies/maps/earth_tnight.png", "bodies/maps/gibs_viirs_bt_i5_day_20210621.png", "elsewhere/unknown.tif"] {
            assert_eq!(policy(rel).kind, Kind::Lossless, "{}", rel);
        }
        for rel in [MDIM_FILE, "bodies/mercury/mercury_color.tif", "bodies/maps/mars_nir.png", "sky/milkyway_4k.png", "sky/milkyway_2020_16k.exr"] {
            assert_eq!(policy(rel).kind, Kind::Lossy, "{}", rel);
        }
        // what the game samples while it runs is cut small for fast reading, the pictures of the bodies are not
        assert!(policy(DEM_FILE).runtime && policy(THEMIS_DAY_FILE).runtime && policy(MDIM_FILE).runtime);
        assert!(!policy("bodies/maps/mars_nir.png").runtime && !policy("sky/milkyway_4k.png").runtime);
        // the colour mosaic is held finer than a texture of a body, the sky finer still
        assert!(policy(MDIM_FILE).distance < policy("bodies/x.tif").distance && policy("sky/a.png").distance < policy(MDIM_FILE).distance);
    }

    #[test]
    fn only_the_rasters_outside_the_stores_and_the_sets_are_found() {
        let dir = folder("discover");
        for rel in ["dem/a.tif", "imagery/B.TIF", "bodies/maps/x.png", "sky/m.exr", "bodies/z.TIFF", "ctx/E1_N1/ov.png", "ctx/c.tif", "dem/a.jxlset/q.png", "bodies/y.jxlset.partial/q.png", "bodies/_work/t.tif", "bodies/note.txt", "bodies/c.jpg", "bodies/atlas.fits"] {
            put(&dir, rel, b"x");
        }
        assert_eq!(discover(&dir), ["bodies/maps/x.png", "bodies/z.TIFF", "dem/a.tif", "imagery/B.TIF", "sky/m.exr"]);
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
}
