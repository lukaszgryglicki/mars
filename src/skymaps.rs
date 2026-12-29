//! The detailed maps of the sky behind the stars, in every band the cameras see, and always the most detailed one that
//! the view needs (the ABSOLUTE RULE of the requests applies to the sky as well).
//!
//! * **Visible light**: the game's own Milky Way picture (4096 x 2048, 5.3' a pixel, `stars::MilkyWay`) for wide views,
//!   then the NASA SVS Milky Way of 65536 x 32768 in galactic coordinates (20" a pixel) and its copy of a quarter of the
//!   size (79"), both JPEG XL sets that `convert-data` makes (`convert::convert_exr_tiled`), then the photographic sky
//!   surveys: DSS2 in colour (12.9" down to 0.8") and Pan-STARRS DR1 in colour (0.4" and 0.2", north of -30 degrees).
//! * **Near infrared**: 2MASS in colour (J, H, K). **Ultraviolet**: GALEX GR6/7 (far and near UV, 80 % of the sky).
//!   **Thermal infrared**: AllWISE W3 (12 micrometres). **Radio** (what the radar's receiver hears of the sky): the
//!   408 MHz all-sky map of Haslam et al., then NVSS (1.4 GHz, north of -40 degrees) and SUMSS (843 MHz, the south).
//!
//! The surveys are HiPS (the IVOA Hierarchical Progressive Surveys, served by CDS): the sky cut along the HEALPix grid
//! (`healpix`), one picture of 512 x 512 (or 256 x 256) pixels for each pixel of the grid of an order, every order twice
//! as detailed as the one before. The coarse orders come with the data (`tools/fetch_data.py`); the finer tiles are
//! downloaded when a view needs them, kept as JPEG XL (a JPEG tile is stored without a change, a PNG one losslessly) in
//! `sky/hips/<survey>/Norder<k>/Dir<d>/Npix<n>.jxl`, and a tile that the survey does not have is remembered as
//! `Npix<n>.none`. While a tile is on its way, the view shows the most detailed of the coarser ones that are there.
//!
//! A view (`SkyMaps::view`) takes the size of a pixel of the picture on the sky and the directions the picture spans:
//! it picks the coarsest map whose pixels are no bigger than the picture's, asks for its tiles (in the background) and
//! holds the tiles that are there, so that the renderer samples them without any lock.

use crate::healpix;
use crate::jxl;
use crate::mosaic::{self, Index};
use crate::util::V3;
use std::collections::{HashMap, HashSet};
use std::f64::consts::{PI, TAU};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, Weak};
use std::time::{Duration, Instant};

/// The 64k Milky Way of NASA SVS in galactic coordinates; the game reads the set `convert-data` makes of it.
pub const MILKYWAY_64K: &str = "sky/milkyway_2020_64k_gal.exr";
/// Where the tiles of the surveys are kept, below the data folder.
pub const HIPS_DIR: &str = "sky/hips";

/// The band of the sky a camera mode sees.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SkyBand {
    Visible,
    Nir,
    Uv,
    Thermal,
    Radio,
}

/// The pole and the zero of longitude of a map.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Frame {
    Equatorial,
    Galactic,
}

/// How the samples of a survey become a brightness: `scale * max(0, ((s / 255)^gamma - black) / (1 - black))`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cal {
    pub gamma: f32,
    pub black: f32,
    pub scale: f32,
}

impl Cal {
    pub fn lut(&self) -> [f32; 256] {
        std::array::from_fn(|s| self.scale * (((s as f32 / 255.0).powf(self.gamma) - self.black) / (1.0 - self.black)).max(0.0))
    }
}

/// A HiPS survey.
#[derive(Clone, Copy, Debug)]
pub struct Survey {
    /// The folder of its tiles below `HIPS_DIR`.
    pub key: &'static str,
    /// What the game calls it.
    pub label: &'static str,
    /// Its identifier in the IVOA registry.
    pub id: &'static str,
    pub url: &'static str,
    pub band: SkyBand,
    pub frame: Frame,
    /// The extension of its tiles on the server.
    pub ext: &'static str,
    /// A tile is 2^tile_bits pixels a side.
    pub tile_bits: u32,
    /// The orders of its tiles that the views take: from `first` to `last` (its most detailed one).
    pub first: u32,
    pub last: u32,
    /// The orders up to this one come with the data (`tools/fetch_data.py`); the finer ones are downloaded on demand.
    pub kept: u32,
    /// Its maps hold the sources (stars, galaxies, nebulae, radio sources) without the diffuse sky, which the survey
    /// took off: they add to the most detailed map of the diffuse sky of the band (the Milky Way, the 408 MHz sky).
    pub adds: bool,
    pub cal: Cal,
    /// How far the light of a bright star spoils its pictures (`Survey::halo`): the radius (arcseconds) round a star of
    /// magnitude `halo.1`, and the magnitudes over which it grows tenfold (as 1/`halo.2`); 0 where it shows no stars.
    pub halo: (f32, f32, f32),
}

impl Survey {
    /// The radius (radians) within which the burnt-out core, the halo, the rings and the spikes of a star of magnitude
    /// `mag` stand above the faint sky (2 % of the white of the Milky Way) on the survey's pictures. Measured on the
    /// median profiles round two lone stars of each of the magnitudes 1.8, 3.5, 5.5, 7.5 and 9.3 at high galactic
    /// latitude (2026-12-23): DSS2 70" to over 1500" (its plates are burnt out 200" round a star of 1.8, and its halos
    /// are the widest), Pan-STARRS 55" to 390" (its cores are black), 2MASS 95" to 320", GALEX 10" to 64". The
    /// magnitudes are visual: a red star is brighter in the infrared (Enif, 2.4, spoils 2MASS with bands and squares
    /// 500" away), so the reach in the infrared and the ultraviolet grows faster than measured.
    pub fn halo(&self, mag: f32) -> f64 {
        let (r, m, k) = self.halo;
        if r <= 0.0 {
            return 0.0;
        }
        (r as f64 * 10f64.powf(k as f64 * (m - mag) as f64)).min(HALO_MAX) * ARCSEC
    }
}

/// The widest halo that is taken off the pictures of the surveys (arcseconds).
const HALO_MAX: f64 = 2400.0;

/// The surveys of every band; the order is the order of their numbers in `TileKey`.
///
/// The pictures of the surveys are stretched for the eye, not measured: their brightness was matched to the game's
/// Milky Way picture (`stars::MilkyWay`, whose white is the 1.0 of these scales) on 80 random tiles of order 3 and 40 of
/// order 7 (the medians of the tiles; 2026-12-23). DSS2 has taken its plate background off (the faintest 5 % of a tile
/// are about 2 of 255): its stars and nebulae add to the Milky Way, a pixel of a bright star about 100 times its white
/// (15 magnitudes a square arcsecond). The stars of Pan-STARRS stand 7 times further above its background (about 24 of
/// 255) than those of DSS2. The near infrared sky of 2MASS follows the Milky Way closely (the logarithms of the medians
/// correlate at 0.97, at 1/113 of its scale); the ultraviolet one of GALEX does not (it is dark where the dust of the
/// Milky Way is, 0.40), and its median is matched. WISE W3 is linear in its counts (260 to 1000; `wise_kelvin`), Haslam's
/// map linear in kelvin (13.7 to 298.4 K at 408 MHz).
pub const SURVEYS: [Survey; 8] = [
    Survey { key: "dss2", label: "DSS2", id: "CDS/P/DSS2/color", url: "https://alasky.cds.unistra.fr/DSS/DSSColor", band: SkyBand::Visible, frame: Frame::Equatorial, ext: "jpg", tile_bits: 9, first: 5, last: 9, kept: 0, adds: true, cal: Cal { gamma: 2.2, black: 0.0004, scale: 100.0 }, halo: (70.0, 9.3, 0.25) },
    Survey { key: "panstarrs", label: "PAN-STARRS", id: "CDS/P/PanSTARRS/DR1/color-z-zg-g", url: "https://alasky.cds.unistra.fr/Pan-STARRS/DR1/color-z-zg-g", band: SkyBand::Visible, frame: Frame::Equatorial, ext: "jpg", tile_bits: 9, first: 10, last: 11, kept: 0, adds: true, cal: Cal { gamma: 2.2, black: 0.0056, scale: 15.0 }, halo: (55.0, 9.3, 0.115) },
    Survey { key: "2mass", label: "2MASS", id: "CDS/P/2MASS/color", url: "https://alasky.cds.unistra.fr/2MASS/Color", band: SkyBand::Nir, frame: Frame::Equatorial, ext: "jpg", tile_bits: 9, first: 0, last: 9, kept: 4, adds: false, cal: Cal { gamma: 2.2, black: 0.0, scale: 113.0 }, halo: (100.0, 9.3, 0.17) },
    Survey { key: "galex", label: "GALEX", id: "CDS/P/GALEXGR6_7/color", url: "https://alasky.cds.unistra.fr/GALEX/GALEXGR6_7_color", band: SkyBand::Uv, frame: Frame::Equatorial, ext: "png", tile_bits: 9, first: 0, last: 9, kept: 4, adds: false, cal: Cal { gamma: 2.2, black: 0.0, scale: 1.9 }, halo: (60.0, 7.5, 0.17) },
    Survey { key: "wise_w3", label: "WISE W3", id: "CDS/P/allWISE/W3", url: "https://alasky.cds.unistra.fr/AllWISE/W3", band: SkyBand::Thermal, frame: Frame::Equatorial, ext: "jpg", tile_bits: 9, first: 0, last: 8, kept: 4, adds: false, cal: Cal { gamma: 1.0, black: -260.0 / 740.0, scale: 1000.0 }, halo: (0.0, 0.0, 0.0) },
    Survey { key: "haslam408", label: "HASLAM 408", id: "CDS/P/Haslam408/v2", url: "https://alasky.cds.unistra.fr/Haslam408_2014", band: SkyBand::Radio, frame: Frame::Galactic, ext: "png", tile_bits: 8, first: 0, last: 2, kept: 3, adds: false, cal: Cal { gamma: 1.0, black: -13.66 / 284.74, scale: 298.4 }, halo: (0.0, 0.0, 0.0) },
    Survey { key: "nvss", label: "NVSS", id: "CDS/P/NVSS", url: "https://alasky.cds.unistra.fr/NVSS/intensity", band: SkyBand::Radio, frame: Frame::Equatorial, ext: "jpg", tile_bits: 9, first: 2, last: 5, kept: 4, adds: true, cal: Cal { gamma: 1.0, black: 6.0 / 255.0, scale: 300.0 }, halo: (0.0, 0.0, 0.0) },
    Survey { key: "sumss", label: "SUMSS", id: "CDS/P/SUMSS", url: "https://alasky.cds.unistra.fr/SUMSS", band: SkyBand::Radio, frame: Frame::Equatorial, ext: "png", tile_bits: 9, first: 2, last: 6, kept: 4, adds: true, cal: Cal { gamma: 1.0, black: 6.0 / 255.0, scale: 300.0 }, halo: (0.0, 0.0, 0.0) },
];

/// The counts of WISE W3 that a brightness of its survey (`SURVEYS`, its scale) is, and the brightness temperature at
/// 12 micrometres of that many counts (1 count is 1.8326e-6 Jy on a pixel of 1.375", 0.0412 MJy/sr; Wright et al. 2010).
pub fn wise_kelvin(counts: f32) -> f32 {
    const HNU_K: f64 = 1198.9; // h nu / k at 12 micrometres
    const TWO_H_NU3_C2: f64 = 2.298e10; // 2 h nu^3 / c^2 in MJy/sr
    let i = (counts as f64).max(1.0) * 0.0412;
    (HNU_K / (1.0 + TWO_H_NU3_C2 / i).ln()) as f32
}

/// The directions of a picture of `w` x `h` pixels that a view needs to know which tiles it spans (`SkyMaps::view`):
/// every `step` pixels and along the edges, the middle first. `dir` gives the direction of a pixel position (and what
/// else is wanted of it).
pub fn grid<T>(w: usize, h: usize, step: usize, dir: impl Fn(f64, f64) -> T) -> Vec<T> {
    let at = |n: usize| -> Vec<f64> {
        let mut v: Vec<f64> = (0..n).step_by(step.max(1)).map(|i| i as f64 + 0.5).collect();
        v.push(n as f64 - 0.5);
        v
    };
    let (xs, ys) = (at(w), at(h));
    let (cx, cy) = (w as f64 * 0.5, h as f64 * 0.5);
    let mut pts: Vec<(f64, f64)> = ys.iter().flat_map(|&y| xs.iter().map(move |&x| (x, y))).collect();
    pts.sort_by(|a, b| ((a.0 - cx).powi(2) + (a.1 - cy).powi(2)).partial_cmp(&((b.0 - cx).powi(2) + (b.1 - cy).powi(2))).unwrap_or(std::cmp::Ordering::Equal));
    pts.into_iter().map(|(x, y)| dir(x, y)).collect()
}

/// The band of the sky a camera mode sees, if it sees the sky behind the stars at all.
pub fn band_of_mode(mode: crate::render::CamMode) -> Option<SkyBand> {
    use crate::render::CamMode;
    match mode {
        CamMode::Visible | CamMode::LowLight | CamMode::Multispectrum => Some(SkyBand::Visible),
        CamMode::Nir => Some(SkyBand::Nir),
        CamMode::Uv => Some(SkyBand::Uv),
        CamMode::Thermal | CamMode::ThermalTriple => Some(SkyBand::Thermal),
        CamMode::Radar => Some(SkyBand::Radio),
        _ => None,
    }
}

/// The pixel of the game's own Milky Way picture (4096 pixels round the sky).
pub const MW4K_PIXEL: f64 = TAU / 4096.0;

/// The size of a pixel of a HEALPix grid of order `n` (the side of a pixel of the same area).
pub fn hips_pixel(n: u32) -> f64 {
    (PI / 3.0).sqrt() / (1u64 << n) as f64
}

/// A tile of a map: a survey's, or one of a set of the Milky Way.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TileKey {
    Hips { survey: u8, order: u8, npix: u64 },
    Set { set: u8, k: u32 },
}

/// The samples of a tile, row after row: grey, colour, or colour with alpha (where it is 0 the survey has no data).
pub struct Tile {
    pub w: usize,
    pub h: usize,
    pub channels: usize,
    pub px: Vec<u8>,
}

impl Tile {
    /// The colour at the continuous position (`col`, `row`) (pixel centres at +0.5), bilinear between the four pixels
    /// around it (those without data left out), each made a brightness by `lut`. None where there is no data.
    fn at(&self, col: f64, row: f64, lut: &[f32; 256]) -> Option<[f32; 3]> {
        let c = self.channels;
        let (x, y) = ((col - 0.5).clamp(0.0, (self.w - 1) as f64), (row - 0.5).clamp(0.0, (self.h - 1) as f64));
        let (x0, y0) = (x.floor() as usize, y.floor() as usize);
        let (x1, y1) = ((x0 + 1).min(self.w - 1), (y0 + 1).min(self.h - 1));
        let (fx, fy) = ((x - x0 as f64) as f32, (y - y0 as f64) as f32);
        let mut out = [0.0f32; 3];
        let mut weight = 0.0f32;
        for (xx, yy, wgt) in [(x0, y0, (1.0 - fx) * (1.0 - fy)), (x1, y0, fx * (1.0 - fy)), (x0, y1, (1.0 - fx) * fy), (x1, y1, fx * fy)] {
            let p = &self.px[(yy * self.w + xx) * c..][..c];
            if c == 4 && p[3] == 0 {
                continue;
            }
            let v = if c < 3 { [lut[p[0] as usize]; 3] } else { [lut[p[0] as usize], lut[p[1] as usize], lut[p[2] as usize]] };
            for k in 0..3 {
                out[k] += v[k] * wgt;
            }
            weight += wgt;
        }
        // a position whose nearest pixel has no data has none
        let near = &self.px[(((y + 0.5) as usize).min(self.h - 1) * self.w + ((x + 0.5) as usize).min(self.w - 1)) * c..][..c];
        if weight <= 1e-6 || (c == 4 && near[3] == 0) {
            return None;
        }
        Some(out.map(|v| v / weight))
    }

    fn bytes(&self) -> usize {
        self.px.len() + 64
    }
}

/// A set of the Milky Way (the 64k map or its quarter-size copy), equirectangular in galactic coordinates: longitude 0
/// in the middle, growing to the left, as the NASA SVS maps are made.
struct SetMap {
    dir: PathBuf,
    index: Index,
    bx: Vec<usize>,
    by: Vec<usize>,
    lut: [f32; 256],
}

impl SetMap {
    fn open(original: &Path) -> Option<SetMap> {
        let (dir, index) = mosaic::whole_set(original)?;
        if index.layout.channels != 3 || index.layout.bits != 8 {
            return None;
        }
        let tone = crate::convert::Tone::read(&dir).ok()?;
        let n = 1usize << index.depth;
        let (bx, by) = (mosaic::bounds(index.layout.width, n), mosaic::bounds(index.layout.height, n));
        Some(SetMap { dir, index, bx, by, lut: tone.linear() })
    }

    fn pixel(&self) -> f64 {
        TAU / self.index.layout.width as f64
    }

    /// The tile, and the position in it, of a direction of the galactic frame.
    fn locate(&self, g: V3) -> (u32, f64, f64) {
        let (w, h) = (self.index.layout.width as f64, self.index.layout.height as f64);
        let l = g.y.atan2(g.x);
        let b = g.z.clamp(-1.0, 1.0).asin();
        let u = ((0.5 - l / TAU).rem_euclid(1.0) * w).min(w - 1e-9);
        let v = ((0.5 - b / PI) * h).clamp(0.0, h - 1e-9);
        let i = self.bx.partition_point(|&x| x as f64 <= u) - 1;
        let j = self.by.partition_point(|&y| y as f64 <= v) - 1;
        let n = self.bx.len() - 1;
        ((j * n + i) as u32, u - self.bx[i] as f64, v - self.by[j] as f64)
    }

    fn decode(&self, k: u32) -> io::Result<Tile> {
        let n = self.bx.len() - 1;
        let (i, j) = (k as usize % n, k as usize / n);
        let (w, h) = (self.bx[i + 1] - self.bx[i], self.by[j + 1] - self.by[j]);
        let _hold = crate::memcap::reserve(crate::memcap::Work::Codec, w * h * 20);
        let img = jxl::decode_image(&self.dir.join(mosaic::tile_name(self.index.depth, i, j)))?;
        if (img.w, img.h, img.channels, img.bits) != (w, h, 3, 8) {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "a tile of the Milky Way set is not the picture its index describes"));
        }
        Ok(Tile { w, h, channels: 3, px: img.data })
    }
}

/// One step of the chain of a band: the maps that give its pixels (several surveys may share an order: the first that
/// has the place gives it).
#[derive(Clone, Debug)]
struct Level {
    pixel: f64,
    srcs: Vec<Src>,
    /// The visible maps of the Milky Way standing in for another band round the bright stars that spoil its surveys
    /// (`Spot`): the last resort, below its coarsest survey.
    stand_in: bool,
}

#[derive(Clone, Copy, Debug)]
enum Src {
    Set(u8),
    Hips(u8, u32),
}

#[derive(Clone, Copy, Debug)]
struct Want {
    key: TileKey,
    /// It may be downloaded (else it is only read when it is here).
    fetch: bool,
}

#[derive(Default)]
struct Cache {
    tiles: HashMap<TileKey, crate::memcap::Cached<Tile>>,
}

#[derive(Default)]
struct Queue {
    epoch: u64,
    loaded: u64,
    /// What the latest view of every band asked for, the most wanted first.
    wanted: HashMap<SkyBand, Vec<Want>>,
    ahead: Vec<Want>,
    busy: HashSet<TileKey>,
    /// Downloads that failed (not for a missing tile): tried again after a while.
    failed: HashMap<TileKey, Instant>,
    /// The download running now, for the badge.
    downloading: Vec<TileKey>,
    resume: Option<(TileKey, Resuming)>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Resuming {
    Waiting,
    Done,
    Failed,
}

impl TileKey {
    pub(crate) fn marker(self) -> Option<String> {
        let Self::Hips { survey, order, npix } = self else { return None };
        Some(format!("sky {} {order} {npix}", SURVEYS.get(survey as usize)?.key))
    }

    pub(crate) fn from_marker(line: &str) -> Option<Self> {
        let mut words = line.split_whitespace();
        if words.next()? != "sky" { return None; }
        let name = words.next()?;
        let survey = SURVEYS.iter().position(|s| s.key == name)?;
        let s = &SURVEYS[survey];
        let order: u32 = words.next()?.parse().ok()?;
        let npix: u64 = words.next()?.parse().ok()?;
        (words.next().is_none() && (s.first..=s.last).contains(&order) && npix < (12u64 << (2 * order)))
            .then_some(Self::Hips { survey: survey as u8, order: order as u8, npix })
    }
}

/// What the background downloads are doing, for the badge of the game.
#[derive(Clone, Debug, PartialEq)]
pub struct Activity {
    /// The survey of the first tile and its order.
    pub what: String,
    /// The tiles that are being downloaded or wait for it.
    pub tiles: usize,
}

const WORKERS: usize = 4;
/// A download that failed is not tried again before this.
const RETRY: Duration = Duration::from_secs(60);

pub struct SkyMaps {
    data: PathBuf,
    sets: Vec<Option<SetMap>>,
    cache: Mutex<Cache>,
    absent: Mutex<HashSet<TileKey>>,
    queue: Arc<Mutex<Queue>>,
    wake: Arc<Condvar>,
    transfers: Arc<crate::transfers::Transfers>,
    offline: AtomicBool,
    /// Off, the views give nothing and the game draws its 4k picture (for the tests).
    enabled: AtomicBool,
    luts: Vec<[f32; 256]>,
    /// Tiles downloaded so far (for the tests).
    downloaded: AtomicUsize,
    /// The address the surveys are fetched from instead of theirs (for the tests).
    server: Mutex<Option<String>>,
    /// The program is closing: `FINISHING`, no download starts any more (those running finish); `STOPPING`, those running
    /// are stopped too (`finish_transfers`, `shutdown`).
    closing: AtomicU8,
}

const FINISHING: u8 = 1;
const STOPPING: u8 = 2;

/// The numbers of the two Milky Way sets in `SkyMaps::sets`.
const SET_QUARTER: u8 = 0;
const SET_64K: u8 = 1;

impl SkyMaps {
    /// The maps of the data folder `data`, with background workers that read and download their tiles. None when the
    /// JPEG XL tools are not there (the tiles could not be read).
    pub fn open(data: &Path) -> Option<Arc<SkyMaps>> {
        Self::open_with(data, Arc::default())
    }

    pub(crate) fn open_with(data: &Path, transfers: Arc<crate::transfers::Transfers>) -> Option<Arc<SkyMaps>> {
        if !jxl::tools_available() {
            return None;
        }
        let full = data.join(MILKYWAY_64K);
        let whole = SetMap::open(&full);
        // the quarter-size copy only of the revision of the picture its set is (an update stopped half way leaves them apart)
        let name = full.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let quarter = SetMap::open(&crate::convert::quarter_of(&full)).filter(|q| crate::convert::quarter_fits(&q.dir, &name, whole.as_ref().map(|m| (m.dir.as_path(), &m.index))));
        let sets = vec![quarter, whole];
        let maps = Arc::new(SkyMaps {
            data: data.to_path_buf(),
            sets,
            cache: Mutex::new(Cache::default()),
            absent: Mutex::new(HashSet::new()),
            queue: Arc::default(),
            wake: Arc::default(),
            transfers,
            // the tests download only what they ask for, from their own servers (`set_offline`, `serve_from`)
            offline: AtomicBool::new(cfg!(test) || std::env::var_os("MARS_OFFLINE").is_some_and(|v| !v.is_empty() && v != "0")),
            enabled: AtomicBool::new(true),
            luts: SURVEYS.iter().map(|s| s.cal.lut()).collect(),
            downloaded: AtomicUsize::new(0),
            server: Mutex::new(None),
            closing: AtomicU8::new(0),
        });
        for _ in 0..WORKERS {
            let weak = Arc::downgrade(&maps);
            std::thread::Builder::new().name("skymaps".into()).spawn(move || worker(weak)).ok()?;
        }
        Some(maps)
    }

    /// Whether the 64k Milky Way set (and its quarter-size copy) is there.
    pub fn has_milky_way(&self) -> (bool, bool) {
        (self.sets[SET_QUARTER as usize].is_some(), self.sets[SET_64K as usize].is_some())
    }

    pub fn set_offline(&self, offline: bool) {
        self.offline.store(offline, Ordering::Relaxed);
    }

    pub fn set_enabled(&self, on: bool) {
        self.enabled.store(on, Ordering::Relaxed);
    }

    /// Whether every tile the views asked for has been read, downloaded or found missing (for the tests).
    pub fn settled(&self) -> bool {
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        q.busy.is_empty() && self.next(&mut q, false).is_none()
    }

    /// The downloads of tiles of the surveys running now.
    pub fn transfers(&self) -> usize {
        self.queue.lock().unwrap_or_else(|e| e.into_inner()).downloading.len()
    }

    /// The program is about to close: the downloads that wait for their turn never start, those running are finished.
    pub fn finish_transfers(&self) {
        self.transfers.freeze();
        self.closing.fetch_max(FINISHING, Ordering::Relaxed);
        self.retain_bands(&[]);
        self.wake.notify_all();
    }

    pub(crate) fn retain_bands(&self, bands: &[SkyBand]) {
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        q.wanted.retain(|b, _| bands.contains(b));
        if bands.is_empty() {
            q.epoch = q.epoch.wrapping_add(1);
            q.ahead.clear();
        }
    }

    pub(crate) fn epoch(&self) -> u64 {
        self.queue.lock().unwrap_or_else(|e| e.into_inner()).epoch
    }

    pub(crate) fn loaded_tiles(&self) -> u64 {
        self.queue.lock().unwrap_or_else(|e| e.into_inner()).loaded
    }

    pub(crate) fn turn_away(&self) {
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        q.epoch = q.epoch.wrapping_add(1);
        q.wanted.clear();
    }

    pub(crate) fn keep_frame_bands(&self, bands: &[SkyBand], epoch: Option<u64>) {
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        if epoch.is_none_or(|e| e == q.epoch) {
            q.wanted.retain(|b, _| bands.contains(b));
        }
    }

    pub(crate) fn clear_ahead(&self) {
        self.queue.lock().unwrap_or_else(|e| e.into_inner()).ahead.clear();
    }

    pub(crate) fn ahead(&self, band: SkyBand, footprint: f64, direction: V3) {
        if self.offline.load(Ordering::Relaxed) || !self.enabled.load(Ordering::Relaxed) { return; }
        let levels = self.chain(band);
        let mut ahead = Vec::new();
        if !levels.is_empty() && (band != SkyBand::Visible || footprint < MW4K_PIXEL) {
            let top = levels.iter().position(|l| !l.stand_in && l.pixel <= footprint).unwrap_or(levels.len() - 1);
            self.plan(&levels, &[direction], &[Some(top)], &mut ahead, &mut HashMap::new());
            ahead.retain(|w| w.fetch);
        }
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        if !self.transfers.frozen() && self.closing.load(Ordering::Relaxed) == 0 {
            q.ahead = ahead;
            self.wake.notify_all();
        }
    }

    pub(crate) fn resume(&self, key: TileKey) {
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        q.failed.remove(&key);
        q.resume = Some((key, Resuming::Waiting));
        self.wake.notify_all();
    }

    pub(crate) fn resuming(&self) -> Option<Resuming> {
        self.queue.lock().unwrap_or_else(|e| e.into_inner()).resume.map(|(_, state)| state)
    }

    pub(crate) fn forget_resume(&self) {
        self.queue.lock().unwrap_or_else(|e| e.into_inner()).resume = None;
    }

    /// The program is closing: no download starts, those running are stopped (curl is killed, and what it had written is
    /// removed: a tile is fetched again when a view needs it), and this waits for them for `wait` at most.
    pub fn shutdown(&self, wait: Duration) {
        self.closing.store(STOPPING, Ordering::Relaxed);
        self.wake.notify_all();
        let t0 = Instant::now();
        while t0.elapsed() < wait && self.transfers() > 0 {
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Fetches the surveys from `url` (`<url>/<survey key>/Norder...`) instead of their servers (for the tests).
    pub fn serve_from(&self, url: &str) {
        *self.server.lock().unwrap_or_else(|e| e.into_inner()) = Some(url.to_string());
    }

    pub fn downloaded(&self) -> usize {
        self.downloaded.load(Ordering::Relaxed)
    }

    /// The chain of the band, from its coarsest map to its most detailed one (the game's 4k picture, the coarsest of
    /// the visible light, is not in it: the renderer has it).
    fn chain(&self, band: SkyBand) -> Vec<Level> {
        let mut levels: Vec<Level> = Vec::new();
        let mut stand_ins: Vec<Level> = Vec::new();
        for set in [SET_QUARTER, SET_64K] {
            if let Some(m) = &self.sets[set as usize] {
                let level = Level { pixel: m.pixel(), srcs: vec![Src::Set(set)], stand_in: band != SkyBand::Visible };
                match band {
                    SkyBand::Visible => levels.push(level),
                    SkyBand::Nir | SkyBand::Uv => stand_ins.push(level),
                    _ => {}
                }
            }
        }
        for (k, s) in SURVEYS.iter().enumerate().filter(|(_, s)| s.band == band && s.first <= s.last) {
            for order in s.first..=s.last {
                let pixel = hips_pixel(order + s.tile_bits);
                match levels.iter_mut().find(|l| (l.pixel / pixel - 1.0).abs() < 1e-6) {
                    Some(l) => l.srcs.push(Src::Hips(k as u8, order)),
                    None => levels.push(Level { pixel, srcs: vec![Src::Hips(k as u8, order)], stand_in: false }),
                }
            }
        }
        levels.sort_by(|a, b| b.pixel.partial_cmp(&a.pixel).unwrap_or(std::cmp::Ordering::Equal));
        stand_ins.extend(levels);
        stand_ins
    }

    /// The tile of a map that a direction of the ICRF falls in, and the position in it (column, row).
    fn locate(&self, src: Src, d: V3) -> Option<(TileKey, f64, f64)> {
        match src {
            Src::Set(set) => {
                let m = self.sets[set as usize].as_ref()?;
                let (k, u, v) = m.locate(healpix::galactic(d));
                Some((TileKey::Set { set, k }, u, v))
            }
            Src::Hips(survey, order) => {
                let s = &SURVEYS[survey as usize];
                let d = if s.frame == Frame::Galactic { healpix::galactic(d) } else { d };
                let p = healpix::face_point(d, (1u64 << (order + s.tile_bits)) as f64);
                let (tx, ty) = ((p.x as u64) >> s.tile_bits, (p.y as u64) >> s.tile_bits);
                let side = (1u64 << s.tile_bits) as f64;
                let npix = healpix::nest(order, p.face, tx, ty);
                // in a HiPS tile the columns run along the odd bits of the nested number (y), the rows along the even
                // ones (x), the first row at the top
                Some((TileKey::Hips { survey, order: order as u8, npix }, p.y - ty as f64 * side, p.x - tx as f64 * side))
            }
        }
    }

    fn lut(&self, key: TileKey) -> &[f32; 256] {
        match key {
            TileKey::Hips { survey, .. } => &self.luts[survey as usize],
            TileKey::Set { set, .. } => &self.sets[set as usize].as_ref().expect("a tile of a set that is there").lut,
        }
    }

    /// The view of a picture in `band` whose pixels are `footprint` radians on the sky and which spans the ICRF
    /// directions `dirs` (its middle first): asks for the tiles it needs and holds those that are there. `stars` are the
    /// stars the game draws itself (brightest first): the maps' pictures of them are left out (`Spots`).
    pub fn view(&self, band: SkyBand, footprint: f64, dirs: &[V3], stars: &[crate::stars::Star]) -> View<'_> {
        self.view_of(band, footprint, None, dirs, stars, true, None)
    }

    /// `view` of a picture whose pixels span `footprints[i]` radians round the direction `dirs[i]` (a wide picture's
    /// pixels span less sky towards its edges): each direction asks for the map that its own pixels need.
    pub fn view_local(&self, band: SkyBand, footprints: &[f64], dirs: &[V3], stars: &[crate::stars::Star]) -> View<'_> {
        self.view_moving(band, footprints, dirs, stars, true, None)
    }

    pub(crate) fn view_moving(&self, band: SkyBand, footprints: &[f64], dirs: &[V3], stars: &[crate::stars::Star], fetch: bool, epoch: Option<u64>) -> View<'_> {
        self.view_of(band, footprints.iter().copied().fold(f64::INFINITY, f64::min), Some(footprints), dirs, stars, fetch, epoch)
    }

    /// `view` and `view_local`: `footprint` is the finest pixel of the picture, `local` those of its directions.
    fn view_of(&self, band: SkyBand, footprint: f64, local: Option<&[f64]>, dirs: &[V3], stars: &[crate::stars::Star], fetch: bool, epoch: Option<u64>) -> View<'_> {
        let levels = self.chain(band);
        // the 4k picture is detailed enough for pixels this wide
        let wide = |f: f64| band == SkyBand::Visible && f >= MW4K_PIXEL * (1.0 - 1e-9);
        let own = levels.iter().filter(|l| !l.stand_in).count();
        let top = if own == 0 || wide(footprint) { None } else { Some(levels.iter().position(|l| !l.stand_in && l.pixel <= footprint * (1.0 + 1e-9)).unwrap_or(levels.len() - 1)) };
        let Some(top) = top.filter(|_| self.enabled.load(Ordering::Relaxed)) else {
            let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
            if epoch.is_none_or(|e| e == q.epoch) { q.wanted.remove(&band); }
            return View { maps: self, levels: Vec::new(), tiles: HashMap::new(), spots: Spots::default(), wide: None };
        };
        let finest = levels[top].pixel;
        // a stand-in finer than the map the picture needs would be no stand-in but more detail than the band has
        // where some of the picture shows the game's 4k picture, no coarser map takes its place elsewhere
        let mixed = local.is_some_and(|l| l.iter().any(|&f| wide(f)));
        let levels: Vec<Level> = levels.into_iter().take(top + 1).filter(|l| (!l.stand_in || l.pixel >= finest) && !(mixed && wide(l.pixel))).collect();
        // the most detailed level each direction needs (none where the 4k picture is enough)
        let tops: Vec<Option<usize>> = dirs
            .iter()
            .enumerate()
            .map(|(i, _)| {
                let f = local.map_or(footprint, |l| l[i]);
                (!wide(f)).then(|| levels.iter().position(|l| !l.stand_in && l.pixel <= f * (1.0 + 1e-9)).unwrap_or(levels.len() - 1))
            })
            .collect();
        let mut wants: Vec<Want> = Vec::new();
        let mut seen: HashMap<TileKey, usize> = HashMap::new();
        self.plan(&levels, dirs, &tops, &mut wants, &mut seen);
        let tiles = self.snapshot(&seen);
        let mut view = View { maps: self, levels, tiles, spots: Spots::default(), wide: None };
        if matches!(band, SkyBand::Visible | SkyBand::Nir | SkyBand::Uv) {
            let (spots, rims) = view.spots_of(stars, footprint, dirs);
            if !spots.is_empty() {
                // the sky round the stars is wanted too
                self.plan(&view.levels, &rims, &vec![Some(view.levels.len() - 1); rims.len()], &mut wants, &mut seen);
                view.tiles = self.snapshot(&seen);
                view.spots = view.fill(spots);
            }
        }
        {
            let absent = self.absent.lock().unwrap_or_else(|e| e.into_inner());
            wants.retain(|w| !view.tiles.contains_key(&w.key) && !absent.contains(&w.key));
        }
        let mut q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        if epoch.is_none_or(|e| e == q.epoch) && !self.transfers.frozen() && self.closing.load(Ordering::Relaxed) == 0 {
            if !fetch {
                for w in &mut wants { w.fetch = false; }
            }
            wants.truncate(8192);
            q.wanted.insert(band, wants);
            self.wake.notify_all();
        }
        view
    }

    /// Adds the tiles of `levels` that the directions `dirs` need to `wants` (`seen` maps a tile to its place there): those
    /// of the levels up to `tops[i]` for `dirs[i]` (none for None).
    fn plan(&self, levels: &[Level], dirs: &[V3], tops: &[Option<usize>], wants: &mut Vec<Want>, seen: &mut HashMap<TileKey, usize>) {
        // where the finest level has no tile (a survey that does not cover that part of the sky), the finest one below it
        // that may have one is downloaded instead
        let mut absent = self.absent.lock().unwrap_or_else(|e| e.into_inner());
        // a tile known to be missing from an earlier game counts at once, without waiting for a worker to read its mark
        let mut checked: HashMap<TileKey, bool> = HashMap::new();
        let mut finest = vec![true; dirs.len()];
        // a game that may not go online only reads what is here (a tile wanted for download would keep the workers from
        // the tiles that are)
        let online = !self.offline.load(Ordering::Relaxed);
        for (n, level) in levels.iter().enumerate().rev() {
            for (i, &d) in dirs.iter().enumerate() {
                if tops[i].is_none_or(|t| n > t) {
                    continue;
                }
                let mut here = false;
                for &src in &level.srcs {
                    let Some((key, _, _)) = self.locate(src, d) else { continue };
                    let gone = *checked.entry(key).or_insert_with(|| absent.contains(&key) || self.marked_missing(key));
                    here |= !gone;
                    let kept = matches!(src, Src::Hips(s, o) if o <= SURVEYS[s as usize].kept);
                    let fetch = ((finest[i] && !gone) || kept) && online;
                    match seen.get(&key) {
                        Some(&k) => wants[k].fetch |= fetch,
                        None => {
                            seen.insert(key, wants.len());
                            wants.push(Want { key, fetch });
                        }
                    }
                }
                if here {
                    finest[i] = false;
                }
            }
        }
        absent.extend(checked.into_iter().filter(|e| e.1).map(|e| e.0));
    }

    /// The tiles of `keys` that are in the cache.
    fn snapshot(&self, keys: &HashMap<TileKey, usize>) -> HashMap<TileKey, Arc<Tile>> {
        let cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        keys.keys().filter_map(|k| cache.tiles.get(k)?.get().map(|t| (*k, t))).collect()
    }

    /// What the downloads are doing now, if any runs or waits.
    pub fn activity(&self) -> Option<Activity> {
        if self.offline.load(Ordering::Relaxed) {
            return None;
        }
        let q = self.queue.lock().unwrap_or_else(|e| e.into_inner());
        let cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        let mut waiting: Vec<TileKey> = q.downloading.clone();
        for w in q.wanted.values().flatten().chain(&q.ahead) {
            if w.fetch && !cache.tiles.get(&w.key).is_some_and(|t| t.present()) && !waiting.contains(&w.key) && !q.failed.contains_key(&w.key) && self.wants_download(w.key) {
                waiting.push(w.key);
            }
        }
        let first = *waiting.first()?;
        let what = match first {
            TileKey::Hips { survey, order, .. } => format!("{} O{}", SURVEYS[survey as usize].label, order),
            TileKey::Set { .. } => "MILKY WAY".to_string(),
        };
        Some(Activity { what, tiles: waiting.len() })
    }

    /// Whether a tile would have to be downloaded (it is a survey's, not here and not known to be missing).
    pub(crate) fn wants_download(&self, key: TileKey) -> bool {
        match key {
            TileKey::Hips { .. } => {
                let p = self.tile_path(key);
                !p.exists() && !p.with_extension("none").exists() && !self.absent.lock().unwrap_or_else(|e| e.into_inner()).contains(&key)
            }
            TileKey::Set { .. } => false,
        }
    }

    /// Whether a tile of a survey is marked as not there (the survey does not cover that part of the sky).
    fn marked_missing(&self, key: TileKey) -> bool {
        matches!(key, TileKey::Hips { .. }) && self.tile_path(key).with_extension("none").exists()
    }

    /// Where a tile of a survey is kept.
    pub fn tile_path(&self, key: TileKey) -> PathBuf {
        match key {
            TileKey::Hips { survey, order, npix } => self.data.join(HIPS_DIR).join(hips_rel(&SURVEYS[survey as usize], order as u32, npix)).with_extension("jxl"),
            TileKey::Set { .. } => PathBuf::new(),
        }
    }

    /// Reads a tile, downloading it first when that is allowed.
    fn load(&self, w: Want) -> Loaded {
        match w.key {
            TileKey::Set { set, k } => match self.sets[set as usize].as_ref().map(|m| m.decode(k)) {
                Some(Ok(t)) => Loaded::Tile(t),
                _ => Loaded::Absent,
            },
            TileKey::Hips { survey, order, npix } => {
                let path = self.tile_path(w.key);
                if path.exists() {
                    return match decode_hips(&path, &SURVEYS[survey as usize]) {
                        Ok(t) => Loaded::Tile(t),
                        Err(_) => {
                            // a damaged tile is fetched again
                            let _ = fs::remove_file(&path);
                            Loaded::Failed
                        }
                    };
                }
                if path.with_extension("none").exists() {
                    return Loaded::Absent;
                }
                if !w.fetch || self.offline.load(Ordering::Relaxed) || self.closing.load(Ordering::Relaxed) == STOPPING {
                    return Loaded::NotHere;
                }
                let base = self.server.lock().unwrap_or_else(|e| e.into_inner()).as_ref().map(|u| format!("{}/{}", u, SURVEYS[survey as usize].key));
                let stop = || self.closing.load(Ordering::Relaxed) == STOPPING;
                match download(&SURVEYS[survey as usize], base.as_deref(), order as u32, npix, &path, &stop) {
                    Ok(true) => {
                        self.downloaded.fetch_add(1, Ordering::Relaxed);
                        match decode_hips(&path, &SURVEYS[survey as usize]) {
                            Ok(t) => Loaded::Tile(t),
                            Err(_) => Loaded::Failed,
                        }
                    }
                    Ok(false) => Loaded::Absent,
                    Err(_) => Loaded::Failed,
                }
            }
        }
    }

    fn keep(&self, key: TileKey, tile: Tile) {
        let bytes = tile.bytes();
        let data = crate::memcap::Cached::new(&Arc::new(tile), bytes);
        let mut cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        if cache.tiles.len() % 256 == 255 { cache.tiles.retain(|_, t| t.present()); }
        cache.tiles.insert(key, data);
    }

    /// The next tile a view asked for that is not being read, not here and not known to be missing.
    fn next(&self, q: &mut Queue, local_only: bool) -> Option<Want> {
        if let Some((key, Resuming::Waiting)) = q.resume {
            return (!local_only && !q.busy.contains(&key)).then_some(Want { key, fetch: true });
        }
        let cache = self.cache.lock().unwrap_or_else(|e| e.into_inner());
        let absent = self.absent.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        q.failed.retain(|_, t| now.duration_since(*t) < RETRY);
        // the bands take turns, the most wanted tile of each first
        let mut bands: Vec<SkyBand> = q.wanted.keys().copied().collect();
        bands.sort_by_key(|b| *b as u8);
        let longest = q.wanted.values().map(Vec::len).max().unwrap_or(0);
        for i in 0..longest {
            for b in &bands {
                if let Some(w) = q.wanted[b].get(i) {
                    if !q.busy.contains(&w.key) && !cache.tiles.get(&w.key).is_some_and(|t| t.present()) && !absent.contains(&w.key) && !q.failed.contains_key(&w.key) {
                        if local_only && w.fetch && matches!(w.key, TileKey::Hips { .. }) && !self.tile_path(w.key).exists() {
                            continue;
                        }
                        return Some(*w);
                    }
                }
            }
        }
        q.ahead.iter().find(|w| {
            !local_only && !q.busy.contains(&w.key) && !cache.tiles.get(&w.key).is_some_and(|t| t.present()) && !absent.contains(&w.key) && !q.failed.contains_key(&w.key)
        }).copied()
    }
}

enum Loaded {
    Tile(Tile),
    /// The survey does not have it.
    Absent,
    /// Not here, and not to be downloaded now.
    NotHere,
    Failed,
}

fn worker(maps: Weak<SkyMaps>) {
    let Some(owner) = maps.upgrade() else { return };
    let (queue, wake) = (owner.queue.clone(), owner.wake.clone());
    drop(owner);
    let mut waiting = None;
    loop {
        let mut q = queue.lock().unwrap_or_else(|e| e.into_inner());
        let Some(m) = maps.upgrade() else { return };
        if m.closing.load(Ordering::Relaxed) != 0 { return; }
        let mut want = if m.transfers.frozen() { None } else { m.next(&mut q, false) };
        let mut permit = None;
        let mut blocked = false;
        if let Some(w) = want {
            if w.fetch && m.wants_download(w.key) && !m.offline.load(Ordering::Relaxed) {
                use crate::transfers::{Item, Priority};
                let priority = if q.resume == Some((w.key, Resuming::Waiting)) {
                    Priority::Focus
                } else if q.ahead.iter().any(|v| v.key == w.key) && !q.wanted.values().flatten().any(|v| v.key == w.key) {
                    Priority::Ahead
                } else {
                    Priority::View
                };
                permit = m.transfers.try_start(Item::Sky(w.key), priority, &mut waiting);
                if permit.is_some() {
                    q.downloading.push(w.key);
                } else {
                    blocked = true;
                    want = m.next(&mut q, true);
                }
            }
        }
        if !blocked || want.is_some() { waiting = None; }
        let Some(mut w) = want else {
            drop(m);
            let _ = wake.wait_timeout(q, Duration::from_millis(if blocked { 50 } else { 300 }));
            continue;
        };
        q.busy.insert(w.key);
        drop(q);
        let asked = w.fetch;
        w.fetch = permit.is_some();
        let got = m.load(w);
        #[cfg(test)]
        tests::gate(&m.data, w.key);
        let mut q = m.queue.lock().unwrap_or_else(|e| e.into_inner());
        if q.resume == Some((w.key, Resuming::Waiting)) {
            let done = matches!(got, Loaded::Tile(_) | Loaded::Absent);
            q.resume = Some((w.key, if done { Resuming::Done } else { Resuming::Failed }));
        }
        match got {
            Loaded::Tile(t) => {
                m.keep(w.key, t);
                q.loaded = q.loaded.wrapping_add(1);
            }
            Loaded::Absent => {
                m.absent.lock().unwrap_or_else(|e| e.into_inner()).insert(w.key);
            }
            Loaded::Failed => {
                q.failed.insert(w.key, Instant::now());
            }
            Loaded::NotHere => {
                // nothing to do until a view may download it: it leaves the list of what is wanted, unless a view that came
                // while it was looked for may download it (that request was not the one answered)
                q.ahead.retain(|x| x.key != w.key || !asked);
                for list in q.wanted.values_mut() {
                    list.retain(|x| x.key != w.key || (x.fetch && !asked));
                }
            }
        }
        q.busy.remove(&w.key);
        q.downloading.retain(|k| *k != w.key);
        drop(permit);
        wake.notify_all();
    }
}

/// The tiles of the surveys that come with the data (`Survey::kept`): every one of their coarse orders, all round the
/// sky, as (survey, order, number).
pub fn kept_tiles() -> Vec<(usize, u32, u64)> {
    let mut v = Vec::new();
    for (k, s) in SURVEYS.iter().enumerate() {
        for order in s.first..=s.kept.min(s.last) {
            v.extend((0..12u64 << (2 * order)).map(|npix| (k, order, npix)));
        }
    }
    v
}

/// Where a tile of a survey is kept in the data folder `data`.
fn kept_path(data: &Path, survey: usize, order: u32, npix: u64) -> PathBuf {
    data.join(HIPS_DIR).join(hips_rel(&SURVEYS[survey], order, npix)).with_extension("jxl")
}

/// Downloads the tiles of `tiles` that are not in `data` yet, `jobs` at once (from `base`/<survey key> instead of the
/// surveys' servers when given); `log` hears of the progress. Returns how many came, how many the surveys do not have
/// (marked as missing) and how many failed.
fn fetch_kept(data: &Path, base: Option<&str>, tiles: &[(usize, u32, u64)], jobs: usize, log: &(dyn Fn(&str) + Sync)) -> (usize, usize, usize) {
    let next = AtomicUsize::new(0);
    let (got, missing, failed) = (AtomicUsize::new(0), AtomicUsize::new(0), AtomicUsize::new(0));
    std::thread::scope(|sc| {
        for _ in 0..jobs.max(1) {
            sc.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                let Some(&(k, order, npix)) = tiles.get(i) else { return };
                let path = kept_path(data, k, order, npix);
                let base = base.map(|b| format!("{}/{}", b, SURVEYS[k].key));
                match download(&SURVEYS[k], base.as_deref(), order, npix, &path, &|| false) {
                    Ok(true) => got.fetch_add(1, Ordering::Relaxed),
                    Ok(false) => missing.fetch_add(1, Ordering::Relaxed),
                    Err(_) => failed.fetch_add(1, Ordering::Relaxed),
                };
                if (i + 1) % 500 == 0 {
                    log(&format!("sky-fetch: {} of {} tiles ({} the surveys do not have, {} failed)", i + 1, tiles.len(), missing.load(Ordering::Relaxed), failed.load(Ordering::Relaxed)));
                }
            });
        }
    });
    (got.into_inner(), missing.into_inner(), failed.into_inner())
}

/// Include the finer orders visited during play and interrupted requests. Only use canonical survey paths.
fn installed_sky(data: &Path) -> io::Result<Vec<(usize, u32, u64)>> {
    let mut found = HashSet::new();
    for (k, survey) in SURVEYS.iter().enumerate() {
        for order in survey.first..=survey.last {
            let root = data.join(HIPS_DIR).join(survey.key).join(format!("Norder{}", order));
            if !root.try_exists()? {
                continue;
            }
            for dir in fs::read_dir(root)? {
                let dir = dir?;
                if !dir.file_type()?.is_dir() || !dir.file_name().to_string_lossy().starts_with("Dir") {
                    continue;
                }
                for file in fs::read_dir(dir.path())? {
                    let file = file?;
                    let name = file.file_name();
                    let Some((id, suffix)) = name.to_str().and_then(|n| n.strip_prefix("Npix")).and_then(|n| n.split_once('.')) else { continue };
                    let Ok(npix) = id.parse::<u64>() else { continue };
                    if npix >= (12u64 << (2 * order)) || !(suffix == "jxl" || suffix.ends_with(".part")) {
                        continue;
                    }
                    if file.path() == kept_path(data, k, order, npix).with_extension(suffix) {
                        found.insert((k, order, npix));
                    }
                }
            }
        }
    }
    let mut tiles: Vec<_> = found.into_iter().collect();
    tiles.sort_unstable();
    Ok(tiles)
}

fn survey_ok(data: &Path, &(k, order, npix): &(usize, u32, u64)) -> bool {
    let path = kept_path(data, k, order, npix);
    if path.exists() {
        decode_hips(&path, &SURVEYS[k]).is_ok()
    } else {
        path.with_extension("none").is_file()
    }
}

/// `marsrover sky-fetch [--list] [--jobs N]`: downloads the coarse orders of the surveys of the infrared, ultraviolet,
/// thermal and radio sky that the game keeps (`kept_tiles`), so that wide views in those bands never wait for them; the
/// finer orders and the visible surveys come when a view needs them. Exit status 0 when every tile is here or known
/// to be missing.
pub fn command(args: &[String], data: &Path) -> i32 {
    let (mut list, mut jobs) = (false, 8usize);
    let (mut verify, mut repair) = (false, false);
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--list" => list = true,
            "--verify" => verify = true,
            "--repair" => repair = true,
            "--jobs" => match args.get(i + 1).and_then(|v| v.parse::<usize>().ok()).filter(|&n| (1..=64).contains(&n)) {
                Some(n) => {
                    jobs = n;
                    i += 1;
                }
                None => {
                    eprintln!("sky-fetch: --jobs needs a number from 1 to 64");
                    return 2;
                }
            },
            other => {
                eprintln!("sky-fetch: unknown option {}", other);
                return 2;
            }
        }
        i += 1;
    }
    let mut tiles = kept_tiles();
    if verify || repair {
        if jxl::find_tool("djxl").is_none() {
            eprintln!("sky-fetch needs djxl to verify the surveys");
            return 1;
        }
        let installed = match installed_sky(data) {
            Ok(v) => v,
            Err(e) => {
                eprintln!("sky-fetch: cannot list the installed surveys: {}", e);
                return 1;
            }
        };
        tiles.extend(installed);
        tiles.sort_unstable();
        tiles.dedup();
    }
    let here = |&(k, o, n): &(usize, u32, u64)| {
        let p = kept_path(data, k, o, n);
        p.exists() || p.with_extension("none").exists()
    };
    let todo: Vec<_> = if verify || repair {
        use rayon::prelude::*;
        let Ok(pool) = rayon::ThreadPoolBuilder::new().num_threads(jobs).build() else { return 1 };
        let bad: Vec<_> = pool.install(|| tiles.par_iter().copied().filter(|t| !survey_ok(data, t)).collect());
        for &(k, order, n) in &bad {
            println!("missing or damaged: {}", kept_path(data, k, order, n).display());
        }
        println!("sky-fetch: checked {} survey locations, {} missing or damaged", tiles.len(), bad.len());
        if !repair || list {
            return i32::from(!bad.is_empty());
        }
        bad
    } else {
        tiles.iter().copied().filter(|t| !here(t)).collect()
    };
    if list {
        for (k, s) in SURVEYS.iter().enumerate() {
            let all: Vec<&(usize, u32, u64)> = tiles.iter().filter(|t| t.0 == k).collect();
            if all.is_empty() {
                println!("{:<11} orders {}-{} come when a view needs them", s.label, s.first, s.last);
                continue;
            }
            let left = todo.iter().filter(|t| t.0 == k).count();
            let finer = if s.kept < s.last { format!("; orders {}-{} come when a view needs them", s.kept + 1, s.last) } else { String::new() };
            println!("{:<11} orders {}-{} kept: {} tiles, {} to download{}", s.label, s.first, s.kept.min(s.last), all.len(), left, finer);
        }
        return 0;
    }
    if !jxl::tools_available() || Command::new("curl").arg("--version").stdout(Stdio::null()).status().is_err() {
        eprintln!("sky-fetch needs curl and the libjxl tools cjxl and djxl");
        return 1;
    }
    println!("sky-fetch: {} of {} tiles to download into {}", todo.len(), tiles.len(), data.join(HIPS_DIR).display());
    let say = |m: &str| println!("{}", m);
    let (got, missing, mut failed) = fetch_kept(data, None, &todo, jobs, &say);
    if failed > 0 {
        let again: Vec<(usize, u32, u64)> = todo.iter().copied().filter(|t| !here(t)).collect();
        println!("sky-fetch: trying the {} failed tiles again", again.len());
        failed = fetch_kept(data, None, &again, jobs, &say).2;
    }
    println!("sky-fetch: {} tiles downloaded, {} the surveys do not have, {} failed", got, missing, failed);
    i32::from(failed > 0 || (repair && todo.iter().any(|t| !survey_ok(data, t))))
}

/// The path of a tile below the folder of its survey (`<key>/Norder<k>/Dir<d>/Npix<n>.<ext>`), as on the server.
pub fn hips_rel(s: &Survey, order: u32, npix: u64) -> PathBuf {
    PathBuf::from(s.key).join(format!("Norder{}", order)).join(format!("Dir{}", npix / 10_000 * 10_000)).join(format!("Npix{}.{}", npix, s.ext))
}

fn decode_hips(path: &Path, s: &Survey) -> io::Result<Tile> {
    let side = 1usize << s.tile_bits;
    let _hold = crate::memcap::reserve(crate::memcap::Work::Codec, side * side * 24);
    let img = jxl::decode_image(path)?;
    if img.w != side || img.h != side || img.bits != 8 || !matches!(img.channels, 1 | 3 | 4) {
        return Err(io::Error::new(io::ErrorKind::InvalidData, "a survey tile of another size or kind"));
    }
    Ok(Tile { w: img.w, h: img.h, channels: img.channels, px: img.data })
}

/// Downloads a tile and keeps it as JPEG XL at `path`. Ok(false) when the survey does not have it (it is remembered
/// as missing); an error when it could not be fetched now, or was stopped (`stop`: curl is killed and its file removed).
fn download(s: &Survey, base: Option<&str>, order: u32, npix: u64, path: &Path, stop: &dyn Fn() -> bool) -> io::Result<bool> {
    let rel = hips_rel(s, order, npix);
    let url = format!("{}/{}", base.unwrap_or(s.url), rel.iter().skip(1).map(|p| p.to_string_lossy()).collect::<Vec<_>>().join("/"));
    let dir = path.parent().ok_or_else(|| io::Error::other("a tile without a folder"))?;
    fs::create_dir_all(dir)?;
    let part = path.with_extension(format!("{}.part", s.ext));
    let mut child = Command::new("curl")
        .args(["-s", "-L", "--max-time", "60", "-o"])
        .arg(&part)
        .args(["-w", "%{http_code}"])
        .arg(&url)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    // curl writes its few bytes of status only when it ends
    let status = loop {
        if let Some(st) = child.try_wait()? {
            break st;
        }
        if stop() {
            let _ = child.kill();
            let _ = child.wait();
            let _ = fs::remove_file(&part);
            return Err(io::Error::new(io::ErrorKind::Interrupted, "stopped: the program is closing"));
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let mut stdout = Vec::new();
    if let Some(mut o) = child.stdout.take() {
        let _ = io::Read::read_to_end(&mut o, &mut stdout);
    }
    let code = String::from_utf8_lossy(&stdout).trim().to_string();
    if stop() {
        let _ = fs::remove_file(&part);
        return Err(io::Error::from(io::ErrorKind::Interrupted));
    }
    if status.success() && code == "404" {
        let _ = fs::remove_file(&part);
        fs::write(path.with_extension("none"), b"")?;
        return Ok(false);
    }
    if !status.success() || code != "200" {
        let _ = fs::remove_file(&part);
        return Err(io::Error::other(format!("{} gave {}", url, code)));
    }
    let jxl_part = path.with_extension("jxl.part");
    let _hold = crate::memcap::reserve(crate::memcap::Work::Conversion, (1 << (s.tile_bits * 2)) * 80);
    let made = if s.ext == "jpg" {
        jxl::spawn_transcode_jpeg(&part, &jxl_part, 7, 1)
    } else {
        jxl::spawn_encode_q(&part, &jxl_part, jxl::Quality::Lossless, 5, 1, Stdio::null())
    }.and_then(|mut child| loop {
        if let Some(status) = child.try_wait()? {
            return if status.success() { Ok(()) } else { Err(io::Error::other("cjxl failed")) };
        }
        if stop() {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::from(io::ErrorKind::Interrupted));
        }
        std::thread::sleep(Duration::from_millis(10));
    });
    let _ = fs::remove_file(&part);
    let result = made.and_then(|_| {
        decode_hips(&jxl_part, s)?;
        if stop() { return Err(io::Error::from(io::ErrorKind::Interrupted)); }
        fs::rename(&jxl_part, path)?;
        let _ = fs::remove_file(path.with_extension("none"));
        Ok(true)
    });
    if result.is_err() { let _ = fs::remove_file(&jxl_part); }
    result
}

/// The faintest star that stands out of the sky on a pixel of `pixel` radians: one as bright as a sky of 21 magnitudes
/// a square arcsecond on the pixel (the Milky Way is about 20, the darkest sky 22).
pub fn standout_mag(pixel: f64) -> f32 {
    (21.0 - 5.0 * (pixel / ARCSEC).log10()) as f32
}

const ARCSEC: f64 = PI / 648_000.0;
/// The points round a star that its core is filled in from.
const RIM: usize = 12;
/// The cells of a side of the grid that finds the spots of a view.
const SPOT_CELLS: usize = 32;
/// A view wider than this (radius, radians) leaves the stars on its maps, as the game's 4k picture does.
const SPOT_VIEW_MAX: f64 = 0.8;
/// The most stars, brightest first, that a view takes off its maps; a spot is at least this many pixels of the picture.
const SPOTS_MAX: usize = 400;
const SPOT_MIN_PIXELS: f64 = 3.0;

/// A star of the game's catalogue that the maps of a view show as well. The game draws it itself (`sky::splat`, its
/// brightness from the catalogue), so the maps' picture of it is left out: within the reach of its light on each survey
/// (`Survey::halo`) the survey gives way to the maps of the Milky Way, which are made from star catalogues and show no
/// halo (fading over the outer 30 % of the reach), and their own small picture of the star (its `core`, 3 of their
/// pixels) is filled in from the sky on its rim (fading into them over the outer half of the core).
struct Spot {
    dir: V3,
    cos_out: f64,
    /// How far it spoils each survey (radians; 0 for none).
    reach: [f64; SURVEYS.len()],
    core: f64,
    rim: Vec<(V3, [f32; 3])>,
}

impl Spot {
    /// How much of survey `k` is kept at `r` radians from the star.
    fn keeps(&self, k: usize, r: f64) -> f32 {
        let reach = self.reach[k];
        if reach <= 0.0 {
            return 1.0;
        }
        let t = ((r - 0.7 * reach) / (0.3 * reach)).clamp(0.0, 1.0) as f32;
        t * t * (3.0 - 2.0 * t)
    }
}

/// The spots of a view, found through a grid on the plane that touches the sky in the middle of the view.
#[derive(Default)]
struct Spots {
    spots: Vec<Spot>,
    centre: V3,
    e1: V3,
    e2: V3,
    /// Half the side of the grid on that plane.
    half: f64,
    cells: Vec<Vec<u32>>,
}

impl Spots {
    fn on_plane(&self, d: V3) -> Option<(f64, f64)> {
        let z = d.dot(self.centre);
        (z > 1e-3).then(|| (d.dot(self.e1) / z, d.dot(self.e2) / z))
    }

    fn cell(&self, x: f64, y: f64) -> Option<usize> {
        let n = SPOT_CELLS as f64;
        let (i, j) = (((x / self.half + 1.0) * 0.5 * n).floor(), ((y / self.half + 1.0) * 0.5 * n).floor());
        (i >= 0.0 && j >= 0.0 && i < n && j < n).then(|| j as usize * SPOT_CELLS + i as usize)
    }

    fn at(&self, d: V3) -> Option<&Spot> {
        if self.spots.is_empty() {
            return None;
        }
        let (x, y) = self.on_plane(d)?;
        let c = self.cell(x, y)?;
        self.cells[c].iter().map(|&k| &self.spots[k as usize]).find(|s| s.dir.dot(d) > s.cos_out)
    }
}

/// The point at the fraction `t` round the ring of radius `r` about `d` (`u`, `v` square to it).
fn on_ring(d: V3, u: V3, v: V3, r: f64, t: f64) -> V3 {
    let a = TAU * t;
    (d * r.cos() + (u * a.cos() + v * a.sin()) * r.sin()).unit()
}

/// Two unit vectors square to `d` and to each other.
fn basis(d: V3) -> (V3, V3) {
    let a = if d.z.abs() < 0.9 { V3::new(0.0, 0.0, 1.0) } else { V3::new(1.0, 0.0, 0.0) };
    let u = a.cross(d).unit();
    (u, d.cross(u))
}

/// The tiles of one picture, held while it is made.
pub struct View<'a> {
    maps: &'a SkyMaps,
    /// The chain of the band from its coarsest map to the one the picture needs.
    levels: Vec<Level>,
    tiles: HashMap<TileKey, Arc<Tile>>,
    spots: Spots,
    pub(crate) wide: Option<(V3, f32, f32)>,
}

impl View<'_> {
    /// Whether the view has anything finer than the game's 4k picture to give.
    pub fn is_empty(&self) -> bool {
        self.tiles.is_empty()
    }

    pub(crate) fn transition_pixel(&self) -> Option<f64> {
        match self.levels.as_slice() {
            [_] => Some(MW4K_PIXEL),
            [low, high] if matches!(high.srcs.as_slice(), [Src::Set(SET_64K)]) => Some(low.pixel),
            _ => None,
        }
    }

    pub(crate) fn coarser(&self, d: V3) -> Option<[f32; 3]> {
        if self.levels.len() < 2 { return None; }
        self.sample_below(d, self.levels.len() - 1).or_else(|| self.sample(d)).map(|(c, _)| c)
    }

    /// The map the view would like to show (its most detailed level), for the tests and the readouts.
    pub fn target_pixel(&self) -> Option<f64> {
        self.levels.last().map(|l| l.pixel)
    }

    /// The brightness (each channel; on the scale of the game's Milky Way picture for the visible light) of the most
    /// detailed map that is here towards the ICRF direction `d`, and the size of its pixel. A map of sources (`adds`)
    /// gives them on top of the most detailed map of the diffuse sky below it. None where no map is.
    pub fn sample(&self, d: V3) -> Option<([f32; 3], f64)> {
        self.sample_below(d, self.levels.len())
    }

    fn sample_below(&self, d: V3, below: usize) -> Option<([f32; 3], f64)> {
        if below == 0 || self.tiles.is_empty() {
            return None;
        }
        if let Some(sp) = self.spots.at(d) {
            let r = d.dot(sp.dir).clamp(-1.0, 1.0).acos();
            let maps = self.walk(d, below, false, Some((sp, r)), 0).map(|(c, n)| (c, self.levels[n].pixel));
            if r >= sp.core || sp.rim.is_empty() {
                return maps;
            }
            // the star on the maps of the Milky Way: the sky from the rim of its core (the nearer rim weighs more)
            let (mut sum, mut weight) = ([0.0f32; 3], 0.0f32);
            for (p, c) in &sp.rim {
                let e = d - *p;
                let w = 1.0 / (e.dot(e) as f32 + 1e-30);
                for k in 0..3 {
                    sum[k] += c[k] * w;
                }
                weight += w;
            }
            let fill = sum.map(|v| v / weight);
            let t = ((r / sp.core - 0.5) * 2.0).clamp(0.0, 1.0) as f32;
            let t = t * t * (3.0 - 2.0 * t);
            return Some(match maps {
                Some((c, pixel)) => (std::array::from_fn(|i| fill[i] * (1.0 - t) + c[i] * t), pixel),
                None => (fill, self.levels[0].pixel),
            });
        }
        self.walk(d, below, false, None, 0).map(|(c, n)| (c, self.levels[n].pixel))
    }

    #[cfg(test)]
    /// `sample` with the stars that the game draws itself left on the maps.
    fn raw(&self, d: V3) -> Option<([f32; 3], f64)> {
        self.walk(d, self.levels.len(), false, None, 0).map(|(c, n)| (c, self.levels[n].pixel))
    }

    /// The brightness of the most detailed map that is here below level `below` (only maps of the diffuse sky for
    /// `diffuse`; none of the surveys of the bits of `skip`), and its level. A map of sources (`adds`) gives them on top
    /// of the most detailed map of the diffuse sky below it; a survey that the star of `spot` (at the distance given)
    /// spoils gives way to the maps below it.
    fn walk(&self, d: V3, below: usize, diffuse: bool, spot: Option<(&Spot, f64)>, skip: u32) -> Option<([f32; 3], usize)> {
        for (n, level) in self.levels.iter().enumerate().take(below).rev() {
            for &src in &level.srcs {
                let (survey, adds) = match src {
                    Src::Hips(k, _) => (Some(k as usize), SURVEYS[k as usize].adds),
                    Src::Set(_) => (None, false),
                };
                if (diffuse && adds) || survey.is_some_and(|k| skip & (1 << k) != 0) {
                    continue;
                }
                let keep = match (spot, survey) {
                    (Some((sp, r)), Some(k)) => sp.keeps(k, r),
                    _ => 1.0,
                };
                if keep <= 0.0 {
                    continue;
                }
                let Some((key, col, row)) = self.maps.locate(src, d) else { continue };
                let Some(mut c) = self.tiles.get(&key).and_then(|t| t.at(col, row, self.maps.lut(key))) else { continue };
                if adds {
                    if let Some((b, _)) = self.walk(d, n, true, spot, skip) {
                        c = [c[0] + b[0], c[1] + b[1], c[2] + b[2]];
                    }
                }
                if keep < 1.0 {
                    if let Some((rest, _)) = survey.and_then(|k| self.walk(d, n, diffuse, spot, skip | 1 << k)) {
                        c = std::array::from_fn(|i| c[i] * keep + rest[i] * (1.0 - keep));
                    }
                }
                return Some((c, n));
            }
        }
        None
    }

    /// The stars of `stars` (brightest first) that the maps of the view show where its pixels are `footprint` radians,
    /// over the directions `dirs`, as spots (without the sky on their rims yet); and the directions whose tiles they need.
    fn spots_of(&self, stars: &[crate::stars::Star], footprint: f64, dirs: &[V3]) -> (Vec<Spot>, Vec<V3>) {
        let Some(top) = self.levels.last() else { return (Vec::new(), Vec::new()) };
        if dirs.is_empty() || self.tiles.is_empty() {
            return (Vec::new(), Vec::new());
        }
        let centre = dirs.iter().fold(V3::default(), |a, &d| a + d).unit();
        let reach = dirs.iter().map(|d| d.dot(centre).clamp(-1.0, 1.0).acos()).fold(0.0, f64::max);
        if reach > SPOT_VIEW_MAX {
            return (Vec::new(), Vec::new());
        }
        let surveys: Vec<usize> = self.levels.iter().flat_map(|l| l.srcs.iter()).filter_map(|s| if let Src::Hips(k, _) = s { Some(*k as usize) } else { None }).collect();
        let set_pixel = self.levels.iter().filter(|l| l.srcs.iter().any(|s| matches!(s, Src::Set(_)))).map(|l| l.pixel).fold(f64::INFINITY, f64::min);
        let core = if set_pixel.is_finite() { 3.0 * set_pixel } else { 0.0 };
        let faintest = standout_mag(top.pixel);
        let mut found: Vec<Spot> = Vec::new();
        let mut need: Vec<V3> = Vec::new();
        for st in stars.iter().take_while(|s| s.mag <= faintest) {
            let mut spoils = [0.0; SURVEYS.len()];
            for &k in &surveys {
                spoils[k] = SURVEYS[k].halo(st.mag);
            }
            let out = spoils.iter().copied().fold(core, f64::max);
            if out < SPOT_MIN_PIXELS * footprint {
                continue;
            }
            let d = V3::new(st.dir[0] as f64, st.dir[1] as f64, st.dir[2] as f64).unit();
            if d.dot(centre).clamp(-1.0, 1.0).acos() > reach + out {
                continue;
            }
            // only a star that stands out of the sky on the map that shows it is on it to be taken off
            if self.walk(d, self.levels.len(), false, None, 0).is_some_and(|(_, n)| st.mag > standout_mag(self.levels[n].pixel)) {
                continue;
            }
            need.push(d);
            if core > 0.0 {
                let (u, v) = basis(d);
                need.extend((0..RIM).map(|k| on_ring(d, u, v, core, k as f64 / RIM as f64)));
            }
            found.push(Spot { dir: d, cos_out: out.cos(), reach: spoils, core, rim: Vec::new() });
            if found.len() == SPOTS_MAX {
                break;
            }
        }
        (found, need)
    }

    /// The spots `found` (`spots_of`) with the sky on the rims of their cores, and the grid that finds them.
    fn fill(&self, found: Vec<Spot>) -> Spots {
        let centre = found.iter().fold(V3::default(), |a, f| a + f.dir).unit();
        let (e1, e2) = basis(centre);
        let mut spots = Spots { centre, e1, e2, ..Spots::default() };
        let mut placed: Vec<(f64, f64, f64)> = Vec::new();
        for mut spot in found {
            let d = spot.dir;
            let Some((x, y)) = spots.on_plane(d) else { continue };
            if spot.core > 0.0 {
                let (u, v) = basis(d);
                spot.rim = (0..RIM)
                    .filter_map(|k| {
                        let p = on_ring(d, u, v, spot.core, k as f64 / RIM as f64);
                        self.walk(p, self.levels.len(), false, Some((&spot, spot.core)), 0).map(|c| (p, c.0))
                    })
                    .collect();
            }
            // the spot on the plane lies within this of its middle
            let r = spot.cos_out.clamp(-1.0, 1.0).acos();
            let th = d.dot(centre).clamp(-1.0, 1.0).acos();
            let ext = (th + r).min(1.5).tan() - (th - r).max(0.0).tan() + r;
            placed.push((x, y, ext));
            spots.spots.push(spot);
        }
        spots.half = placed.iter().map(|p| p.0.abs().max(p.1.abs()) + p.2).fold(1e-9, f64::max);
        spots.cells = vec![Vec::new(); SPOT_CELLS * SPOT_CELLS];
        for (k, &(x, y, ext)) in placed.iter().enumerate() {
            let n = SPOT_CELLS as f64;
            let to = |t: f64| (((t / spots.half + 1.0) * 0.5 * n).floor().clamp(0.0, n - 1.0)) as usize;
            for j in to(y - ext)..=to(y + ext) {
                for i in to(x - ext)..=to(x + ext) {
                    spots.cells[j * SPOT_CELLS + i].push(k as u32);
                }
            }
        }
        spots
    }
}

#[cfg(test)]
pub(crate) mod tests;
