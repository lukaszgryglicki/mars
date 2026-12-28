//! A coarse picture of the whole planet (1/8 degree, about 7 km per pixel) for the zoomed-out map. It is made from the
//! big global rasters and cached in `data/overview/`; the cache records which rasters it was made from and is made again
//! when they are not the ones that are there now (an imagery layer installed later, a raster replaced).

use crate::geo::{Geo, DEM_FILE, MDIM_FILE, THEMIS_DAY_FILE, THEMIS_NIGHT_FILE};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::UNIX_EPOCH;

pub const NX: usize = 2880;
pub const NY: usize = 1440;
const D: f64 = 360.0 / NX as f64;
const MAGIC: &[u8; 8] = b"MARSOVW3";
/// The second version: the same as the third, but its colour was read with every black band taken for no data, which
/// left the cells with one near-black pixel without their blue (black blotches); a map of it with colour is made again.
const MAGIC_V2: &[u8; 8] = b"MARSOVW2";
/// The first version of the file: the same without the record of the rasters.
const MAGIC_V1: &[u8; 8] = b"MARSOVW1";
const LAYERS: [&str; 4] = ["elevation", "colour", "infrared day", "infrared night"];

/// What a map was made from: of each raster (elevation, colour, infrared day, infrared night) its size and modification
/// time, `None` where the game had no such raster.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sources([Option<(u64, i64, u32)>; 4]);

impl Sources {
    pub(crate) const BYTES: usize = 4 * 21;

    /// The rasters that `geo` has open, as they are on disk now.
    pub fn of(geo: &Geo) -> Sources {
        let stat = |open: bool, rel: &str| {
            let m = std::fs::metadata(crate::mosaic::stamp_file(&geo.data_dir.join(rel))).ok().filter(|_| open)?;
            let t = m.modified().ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).unwrap_or_default();
            Some((m.len(), t.as_secs() as i64, t.subsec_nanos()))
        };
        Sources([stat(geo.dem.is_some(), DEM_FILE), stat(geo.mdim.is_some(), MDIM_FILE), stat(geo.themis_day.is_some(), THEMIS_DAY_FILE), stat(geo.themis_night.is_some(), THEMIS_NIGHT_FILE)])
    }

    /// The layers whose raster is not the one `was` records (one that came, went or was replaced).
    pub(crate) fn changed_from(&self, was: &Sources) -> Vec<&'static str> {
        (0..4).filter(|&k| self.0[k] != was.0[k]).map(|k| LAYERS[k]).collect()
    }

    pub(crate) fn write(&self, out: &mut Vec<u8>) {
        for s in &self.0 {
            let (len, secs, nanos) = s.unwrap_or_default();
            out.push(s.is_some() as u8);
            out.extend_from_slice(&len.to_le_bytes());
            out.extend_from_slice(&secs.to_le_bytes());
            out.extend_from_slice(&nanos.to_le_bytes());
        }
    }

    pub(crate) fn read(b: &[u8]) -> Option<Sources> {
        let mut s = [None; 4];
        for (k, c) in b.chunks_exact(21).take(4).enumerate() {
            s[k] = match c[0] {
                0 => None,
                1 => Some((u64::from_le_bytes(c[1..9].try_into().ok()?), i64::from_le_bytes(c[9..17].try_into().ok()?), u32::from_le_bytes(c[17..21].try_into().ok()?))),
                _ => return None,
            };
        }
        Some(Sources(s))
    }
}

/// Where a map of `prepare` came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Origin {
    /// The cache of an earlier run, which was made from the rasters that are there now.
    Cached,
    /// Made from the rasters just now and cached; why the cache was not used.
    Built(String),
    /// The cache of an earlier run although it is out of date, because a new map could not be made (why).
    Kept(String),
}

pub struct Overview {
    _memory: crate::memcap::Hold,
    /// Elevation in metres, row 0 = southernmost.
    pub dem: Vec<i16>,
    /// RGB, 3 bytes per cell.
    pub rgb: Option<Vec<u8>>,
    /// Thermal infrared digital numbers; 0 marks no data.
    pub day: Option<Vec<u8>>,
    pub night: Option<Vec<u8>>,
    /// The rasters it was made from; `None` for a cache of the first version, which did not record them.
    pub sources: Option<Sources>,
    /// Its colour layer was read by the first two versions, which lost the blue of cells (see `MAGIC_V2`).
    pub old_colour: bool,
}

pub fn path(data: &Path) -> PathBuf {
    data.join("overview").join("overview_v1.bin")
}

fn clamp_u8(v: f32) -> u8 {
    if v.is_nan() {
        0
    } else {
        v.round().clamp(1.0, 255.0) as u8
    }
}

fn join_thread<T>(h: std::thread::ScopedJoinHandle<'_, io::Result<T>>) -> io::Result<T> {
    h.join().map_err(|_| io::Error::other("overview thread panicked")).and_then(|r| r)
}

impl Overview {
    pub fn from_parts(dem: Vec<i16>, rgb: Option<Vec<u8>>, day: Option<Vec<u8>>, night: Option<Vec<u8>>) -> Overview {
        assert_eq!(dem.len(), NX * NY);
        Overview { _memory: crate::memcap::reserve(crate::memcap::Work::Data, NX * NY * 7), dem, rgb, day, night, sources: None, old_colour: false }
    }

    /// Reads the rasters (a few minutes the first time, they are read through once each, in parallel).
    pub fn build(geo: &Geo, layers_done: &AtomicU32) -> io::Result<Overview> {
        let dem_r = geo.dem.as_ref().ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no elevation model"))?;
        // taken before the reading: a raster that changes meanwhile then differs from the record and the map is made again
        let sources = Sources::of(geo);
        let resample = |r: &crate::geo::GeoRaster| r.resample(-180.0, D, -90.0, D, NX, NY);
        let (dem, rgb, day, night) = std::thread::scope(|s| {
            let a = s.spawn(|| {
                let r = resample(dem_r);
                layers_done.fetch_add(1, Ordering::Relaxed);
                r
            });
            let b = s.spawn(|| {
                let r = geo.mdim.as_ref().map(resample).transpose();
                layers_done.fetch_add(1, Ordering::Relaxed);
                r
            });
            let c = s.spawn(|| {
                let r = geo.themis_day.as_ref().map(resample).transpose();
                layers_done.fetch_add(1, Ordering::Relaxed);
                r
            });
            let d = s.spawn(|| {
                let r = geo.themis_night.as_ref().map(resample).transpose();
                layers_done.fetch_add(1, Ordering::Relaxed);
                r
            });
            (join_thread(a), join_thread(b), join_thread(c), join_thread(d))
        });
        // a read of the whole planet leaves a row of decoded tiles of every converted raster behind
        for r in [geo.dem.as_ref(), geo.mdim.as_ref(), geo.themis_day.as_ref(), geo.themis_night.as_ref()].into_iter().flatten() {
            r.release();
        }
        let dem = dem?;
        let dem: Vec<i16> = dem[0].iter().map(|v| if v.is_nan() { 0 } else { v.round().clamp(-32000.0, 32000.0) as i16 }).collect();
        let rgb = rgb?.map(|p| {
            let mut out = Vec::with_capacity(NX * NY * 3);
            for i in 0..NX * NY {
                for plane in p.iter().take(3) {
                    out.push(clamp_u8(plane[i]));
                }
            }
            out
        });
        let gray = |p: Option<Vec<Vec<f32>>>| p.map(|p| p[0].iter().map(|v| clamp_u8(*v)).collect::<Vec<u8>>());
        Ok(Overview { _memory: crate::memcap::reserve(crate::memcap::Work::Data, NX * NY * 7), dem, rgb, day: gray(day?), night: gray(night?), sources: Some(sources), old_colour: false })
    }

    /// Written whole to a file of its own and renamed over the cache, so the cache is either the old map or the new one
    /// whatever stops the program. A map without a record of its rasters is written like the first version did.
    pub fn save(&self, file: &Path) -> io::Result<()> {
        if let Some(dir) = file.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut out = Vec::with_capacity(NX * NY * 8 + 128);
        out.extend_from_slice(if self.sources.is_some() { MAGIC } else { MAGIC_V1 });
        out.extend_from_slice(&(NX as u32).to_le_bytes());
        out.extend_from_slice(&(NY as u32).to_le_bytes());
        out.push(self.rgb.is_some() as u8);
        out.push(self.day.is_some() as u8);
        out.push(self.night.is_some() as u8);
        if let Some(s) = &self.sources {
            s.write(&mut out);
        }
        for v in &self.dem {
            out.extend_from_slice(&v.to_le_bytes());
        }
        for part in [&self.rgb, &self.day, &self.night].into_iter().flatten() {
            out.extend_from_slice(part);
        }
        static SAVES: AtomicU32 = AtomicU32::new(0);
        let tmp = file.with_extension(format!("{}-{}.tmp", std::process::id(), SAVES.fetch_add(1, Ordering::Relaxed)));
        let written = std::fs::File::create(&tmp).and_then(|mut f| f.write_all(&out).and_then(|_| f.sync_all())).and_then(|_| std::fs::rename(&tmp, file));
        if written.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        written
    }

    pub fn load(file: &Path) -> io::Result<Overview> {
        let b = std::fs::read(file)?;
        let bad = || io::Error::new(io::ErrorKind::InvalidData, "overview file is damaged");
        let v3 = b.len() >= 8 && &b[..8] == MAGIC;
        let v2 = v3 || (b.len() >= 8 && &b[..8] == MAGIC_V2);
        if b.len() < 21 || !(v2 || &b[..8] == MAGIC_V1) || u32::from_le_bytes(b[8..12].try_into().unwrap()) as usize != NX || u32::from_le_bytes(b[12..16].try_into().unwrap()) as usize != NY {
            return Err(bad());
        }
        let (has_rgb, has_day, has_night) = (b[16] != 0, b[17] != 0, b[18] != 0);
        let mut i = 19;
        let sources = if v2 {
            let s = b.get(i..i + Sources::BYTES).and_then(Sources::read).ok_or_else(bad)?;
            i += Sources::BYTES;
            // the layers of the file and the rasters it names must be the same
            if s.0[0].is_none() || s.0[1].is_some() != has_rgb || s.0[2].is_some() != has_day || s.0[3].is_some() != has_night {
                return Err(bad());
            }
            Some(s)
        } else {
            None
        };
        let n = NX * NY;
        let need = 2 * n + if has_rgb { 3 * n } else { 0 } + if has_day { n } else { 0 } + if has_night { n } else { 0 };
        if b.len() != i + need {
            return Err(bad());
        }
        let dem: Vec<i16> = b[i..i + 2 * n].chunks_exact(2).map(|c| i16::from_le_bytes([c[0], c[1]])).collect();
        i += 2 * n;
        let mut take = |on: bool, len: usize| {
            on.then(|| {
                let v = b[i..i + len].to_vec();
                i += len;
                v
            })
        };
        let rgb = take(has_rgb, 3 * n);
        let day = take(has_day, n);
        let night = take(has_night, n);
        Ok(Overview { _memory: crate::memcap::reserve(crate::memcap::Work::Data, NX * NY * 7), dem, rgb, day, night, sources, old_colour: has_rgb && !v3 })
    }

    /// Why this map, read from `file`, is not made from the rasters `now` (`None` when it is).
    fn out_of_date(&self, now: &Sources, file: &Path) -> Option<String> {
        let mut changed = match &self.sources {
            Some(was) => now.changed_from(was),
            None => {
                // a first-version file did not record its rasters: it passes while it has the layers there are rasters for
                // and is newer than all of them
                let made = std::fs::metadata(file).and_then(|m| m.modified()).ok().and_then(|t| t.duration_since(UNIX_EPOCH).ok()).map(|t| (t.as_secs() as i64, t.subsec_nanos()));
                let has = [true, self.rgb.is_some(), self.day.is_some(), self.night.is_some()];
                (0..4).filter(|&k| has[k] != now.0[k].is_some() || matches!((now.0[k], made), (Some((_, s, n)), Some(m)) if (s, n) > m)).map(|k| LAYERS[k]).collect()
            }
        };
        if self.old_colour && !changed.contains(&LAYERS[1]) {
            changed.push(LAYERS[1]);
        }
        (!changed.is_empty()).then(|| format!("changed since it was made: {}", changed.join(", ")))
    }

    /// Grid position (cell centres at integers) of a longitude/latitude.
    fn grid(lon: f64, lat: f64) -> (f64, f64) {
        let x = crate::util::wrap360(lon + 180.0) / D - 0.5;
        let y = (lat.clamp(-90.0, 90.0) + 90.0) / D - 0.5;
        (x, y.clamp(0.0, NY as f64 - 1.0))
    }

    fn bilinear(get: &dyn Fn(usize) -> f32, lon: f64, lat: f64) -> f32 {
        let (gx, gy) = Self::grid(lon, lat);
        let (x0, y0) = (gx.floor(), gy.floor());
        let (fx, fy) = ((gx - x0) as f32, (gy - y0) as f32);
        let xa = (x0 as i64).rem_euclid(NX as i64) as usize;
        let xb = (xa + 1) % NX;
        let ya = (y0 as usize).min(NY - 1);
        let yb = (ya + 1).min(NY - 1);
        let at = |x: usize, y: usize| get(y * NX + x);
        let top = at(xa, ya) * (1.0 - fx) + at(xb, ya) * fx;
        let bot = at(xa, yb) * (1.0 - fx) + at(xb, yb) * fx;
        top * (1.0 - fy) + bot * fy
    }

    pub fn elevation(&self, lon: f64, lat: f64) -> f32 {
        Self::bilinear(&|i| self.dem[i] as f32, lon, lat)
    }

    pub fn colour(&self, lon: f64, lat: f64) -> Option<[f32; 3]> {
        let rgb = self.rgb.as_ref()?;
        Some([0, 1, 2].map(|k| Self::bilinear(&|i| rgb[i * 3 + k] as f32, lon, lat)))
    }

    /// Thermal infrared value, `None` where the mosaic has no data.
    pub fn infrared(&self, night: bool, lon: f64, lat: f64) -> Option<f32> {
        let layer = if night { self.night.as_ref()? } else { self.day.as_ref()? };
        let (gx, gy) = Self::grid(lon, lat);
        let (x, y) = ((gx.round() as i64).rem_euclid(NX as i64) as usize, (gy.round() as usize).min(NY - 1));
        if layer[y * NX + x] == 0 {
            return None;
        }
        Some(Self::bilinear(&|i| layer[i] as f32, lon, lat))
    }

    /// Slope in degrees over about 15 km (the picture's own resolution).
    pub fn slope_deg(&self, lon: f64, lat: f64) -> f32 {
        let step = D;
        let m = crate::util::M_PER_DEG;
        let cosl = lat.to_radians().cos().max(0.05);
        let dx = (self.elevation(lon + step, lat) - self.elevation(lon - step, lat)) as f64 / (2.0 * step * m * cosl);
        let dy = (self.elevation(lon, lat + step) - self.elevation(lon, lat - step)) as f64 / (2.0 * step * m);
        dx.hypot(dy).atan().to_degrees() as f32
    }
}

/// The global map for the rasters that `geo` has open: the cache `file` when it was made from these very rasters, else a
/// new map, cached at once (a cache that cannot be replaced is left as it was). `rebuild` leaves the cache out. When a new
/// map cannot be made, the cache of an earlier run is used if it is intact (not when a rebuild was asked for).
pub fn prepare(geo: &Geo, file: &Path, rebuild: bool, layers_done: &AtomicU32) -> io::Result<(Overview, Origin)> {
    let now = Sources::of(geo);
    let mut why = "a rebuild was asked for".to_string();
    let mut old = None;
    if !rebuild {
        match Overview::load(file) {
            Ok(o) => match o.out_of_date(&now, file) {
                None => return Ok((o, Origin::Cached)),
                Some(w) => {
                    why = w;
                    old = Some(o);
                }
            },
            Err(e) if e.kind() == io::ErrorKind::NotFound => why = "no cache yet".to_string(),
            Err(e) => why = format!("the cache cannot be used: {}", e),
        }
    }
    eprintln!("note: building the global map ({})", why);
    match Overview::build(geo, layers_done) {
        Ok(o) => {
            if let Err(e) = o.save(file) {
                eprintln!("note: cannot cache the global map: {}", e);
            }
            Ok((o, Origin::Built(why)))
        }
        Err(e) => match old {
            Some(o) => {
                eprintln!("note: the global map could not be built ({}), the out of date cache is used", e);
                Ok((o, Origin::Kept(e.to_string())))
            }
            None => Err(e),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic() -> Overview {
        // elevation = longitude * 10 (so it wraps at the antimeridian), brightness = latitude
        let mut dem = vec![0i16; NX * NY];
        let mut day = vec![0u8; NX * NY];
        for j in 0..NY {
            for i in 0..NX {
                let lon = -180.0 + (i as f64 + 0.5) * D;
                dem[j * NX + i] = (lon * 10.0) as i16;
                let lat = -90.0 + (j as f64 + 0.5) * D;
                day[j * NX + i] = if lat.abs() > 80.0 { 0 } else { (128.0 + lat) as u8 };
            }
        }
        Overview::from_parts(dem, None, Some(day), None)
    }

    #[test]
    fn sampling_interpolates_and_wraps_around_the_antimeridian() {
        let o = synthetic();
        assert!((o.elevation(10.0, 20.0) - 100.0).abs() < 1.0);
        assert!((o.elevation(-90.3, -5.0) + 903.0).abs() < 1.5);
        // just across +-180 the elevation jumps from +1800 to -1800 between neighbouring cells, but 179.99 stays smooth
        assert!((o.elevation(179.9, 0.0) - 1799.0).abs() < 2.0);
        assert!((o.elevation(-179.9, 0.0) + 1799.0).abs() < 2.0);
        assert!(o.elevation(180.0, 0.0).abs() > 1000.0 || o.elevation(180.0, 0.0).abs() < 1800.0);
        assert!((o.infrared(false, 33.0, 40.0).unwrap() - 168.0).abs() < 1.0);
        assert!(o.infrared(false, 33.0, 85.0).is_none(), "no data beyond 80 degrees in the synthetic mosaic");
        assert!(o.infrared(true, 33.0, 40.0).is_none());
        assert!(o.colour(0.0, 0.0).is_none());
        // a steady 10 m per degree of longitude is a very gentle slope
        let s = o.slope_deg(10.0, 0.0);
        assert!(s > 0.0 && s < 0.5, "{}", s);
    }

    #[test]
    fn the_cache_file_round_trips() {
        let o = synthetic();
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("data/_work/overview_test");
        let _ = std::fs::remove_dir_all(&dir);
        let file = dir.join("o.bin");
        o.save(&file).unwrap();
        let back = Overview::load(&file).unwrap();
        assert_eq!(back.dem, o.dem);
        assert_eq!(back.day, o.day);
        assert!(back.rgb.is_none() && back.night.is_none());
        assert_eq!(back.sources, None, "a map that knows no rasters is written like the first version, which recorded none");
        // truncated and foreign files are refused
        let bytes = std::fs::read(&file).unwrap();
        std::fs::write(&file, &bytes[..bytes.len() - 7]).unwrap();
        assert!(Overview::load(&file).is_err());
        std::fs::write(&file, b"not an overview").unwrap();
        assert!(Overview::load(&file).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_cache_names_its_rasters_and_a_record_that_disagrees_with_its_layers_is_refused() {
        let mut o = synthetic();
        let record = Sources([Some((10, 20, 30)), None, Some((1 << 40, -5, 999_999_999)), None]);
        o.sources = Some(record);
        let dir = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("data/_work/overview_record");
        let _ = std::fs::remove_dir_all(&dir);
        let file = dir.join("o.bin");
        o.save(&file).unwrap();
        let back = Overview::load(&file).unwrap();
        assert_eq!((back.sources, &back.dem, &back.day), (Some(record), &o.dem, &o.day));
        let good = std::fs::read(&file).unwrap();
        assert_eq!(&good[..8], b"MARSOVW3");
        // the record of the colour raster at byte 19 + 21: claiming a raster that the file has no layer of, or not a flag
        // at all, the elevation raster missing, the record cut short: none of that is a cache that can be used
        for (at, value) in [(19 + 21, 1u8), (19 + 21, 2), (19, 0), (19 + 2 * 21, 0)] {
            let mut bytes = good.clone();
            bytes[at] = value;
            std::fs::write(&file, &bytes).unwrap();
            assert!(Overview::load(&file).is_err(), "byte {} = {} was accepted", at, value);
        }
        std::fs::write(&file, &good[..19 + 40]).unwrap();
        assert!(Overview::load(&file).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    use crate::geo::tests::write_global_raster;

    #[test]
    fn a_cache_is_replaced_whole_and_the_file_that_was_there_is_never_touched() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("data/_work/overview_atomic");
        let _ = std::fs::remove_dir_all(&dir);
        let file = dir.join("o.bin");
        let mut a = synthetic();
        a.sources = Some(Sources([Some((1, 2, 3)), None, Some((4, 5, 6)), None]));
        let mut b = synthetic();
        b.dem[0] = 12345;
        b.sources = a.sources;
        a.save(&file).unwrap();
        let bytes_a = std::fs::read(&file).unwrap();
        // somebody reads the cache and is part of the way through it when the next map is saved over it: what that reader
        // has stays the map it started with, and the file at the name is the new map, whole, at once
        let mut reader = std::fs::File::open(&file).unwrap();
        b.save(&file).unwrap();
        let mut rest = Vec::new();
        std::io::Read::read_to_end(&mut reader, &mut rest).unwrap();
        assert!(rest == bytes_a, "the file that a reader had open was changed while it was replaced ({} bytes of {})", rest.len(), bytes_a.len());
        let bytes_b = std::fs::read(&file).unwrap();
        assert!(bytes_b != bytes_a && Overview::load(&file).is_ok_and(|o| o.dem == b.dem));
        let names: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().to_string()).collect();
        assert_eq!(names, ["o.bin"], "no temporary file is left");
        // a save that cannot finish leaves the cache as it was and no temporary file: the name is taken by a folder
        let taken = dir.join("taken.bin");
        std::fs::create_dir_all(taken.join("inside")).unwrap();
        assert!(a.save(&taken).is_err());
        let mut names: Vec<_> = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().to_string()).collect();
        names.sort();
        assert_eq!(names, ["o.bin", "taken.bin"], "no temporary file is left");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A data folder to which rasters are added by hand, as a download that is finished later does. Every raster has one
    /// value everywhere, so that what the map holds is known to the cell. A raster is given a modification time of its own
    /// (seconds after 2017, one more at each one put), so that no test depends on the clock.
    struct Folder(PathBuf, std::cell::Cell<u64>);

    const RASTER: (usize, usize) = (144, 72);

    impl Folder {
        fn new(name: &str) -> Folder {
            let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("data/_work").join(format!("overview_{}", name));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Folder(dir, std::cell::Cell::new(1_500_000_000))
        }

        fn put(&self, rel: &str, bits: u16, pixel: &[u8]) -> &Folder {
            write_global_raster(&self.0.join(rel), RASTER, bits, (pixel.len() * 8 / bits as usize) as u16, &pixel.repeat(RASTER.0 * RASTER.1));
            self.1.set(self.1.get() + 1);
            self.stamp(rel, self.1.get());
            self
        }

        fn elevation(&self, metres: i16) -> &Folder {
            self.put(DEM_FILE, 16, &metres.to_le_bytes())
        }

        fn colour(&self, rgb: [u8; 3]) -> &Folder {
            self.put(MDIM_FILE, 8, &rgb)
        }

        fn day(&self, value: u8) -> &Folder {
            self.put(THEMIS_DAY_FILE, 8, &[value])
        }

        fn night(&self, value: u8) -> &Folder {
            self.put(THEMIS_NIGHT_FILE, 8, &[value])
        }

        /// What the modification time of a raster says (seconds after 1970).
        fn stamp(&self, rel: &str, secs: u64) {
            let file = std::fs::OpenOptions::new().write(true).open(self.0.join(rel)).unwrap();
            file.set_modified(UNIX_EPOCH + std::time::Duration::from_secs(secs)).unwrap();
        }

        fn cache(&self) -> PathBuf {
            path(&self.0)
        }

        /// A start of the game: the rasters opened afresh, the cache looked at.
        fn start(&self, rebuild: bool) -> (Overview, Origin) {
            prepare(&Geo::open(&self.0), &self.cache(), rebuild, &AtomicU32::new(0)).unwrap()
        }

        fn leftovers(&self) -> Vec<String> {
            let mut names: Vec<String> = std::fs::read_dir(self.cache().parent().unwrap()).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().to_string()).collect();
            names.retain(|n| n != "overview_v1.bin");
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

    /// Why a map was made again (the test fails when it came from the cache).
    fn rebuilt(origin: Origin) -> String {
        match origin {
            Origin::Built(why) => why,
            other => panic!("the map was not made again: {:?}", other),
        }
    }

    #[test]
    fn an_overview_made_before_the_imagery_was_installed_gets_the_imagery_once_it_is_there() {
        let f = Folder::new("late_imagery");
        f.elevation(100);
        let (first, origin) = f.start(false);
        assert_eq!(rebuilt(origin), "no cache yet");
        assert!(first.dem.iter().all(|&m| m == 100));
        assert!(first.rgb.is_none() && first.day.is_none() && first.night.is_none());
        let cached = std::fs::read(f.cache()).unwrap();
        assert_eq!(f.start(false).1, Origin::Cached, "nothing changed: the cache is used");
        assert_eq!(std::fs::read(f.cache()).unwrap(), cached, "and it is not written again");

        // the colour and infrared mosaics are installed later and the game is started again, with nothing deleted by hand
        f.colour([10, 20, 30]).day(77).night(55);
        let (second, origin) = f.start(false);
        let why = rebuilt(origin);
        assert!(why.contains("colour") && why.contains("infrared day") && why.contains("infrared night") && !why.contains("elevation"), "{}", why);
        assert_eq!(second.rgb.as_deref(), Some(&[10u8, 20, 30].repeat(NX * NY)[..]));
        assert!(second.day.as_ref().unwrap().iter().all(|&v| v == 77) && second.night.as_ref().unwrap().iter().all(|&v| v == 55));
        assert!(second.dem.iter().all(|&m| m == 100));
        // the file now holds them, and the next start takes them from it
        let on_disk = Overview::load(&f.cache()).unwrap();
        assert_eq!((&on_disk.rgb, &on_disk.day, &on_disk.night), (&second.rgb, &second.day, &second.night));
        let (third, origin) = f.start(false);
        assert_eq!(origin, Origin::Cached);
        assert_eq!((third.rgb, third.day, third.night), (second.rgb, second.day, second.night));
        assert!(f.leftovers().is_empty(), "{:?}", f.leftovers());
    }

    #[test]
    fn a_replaced_raster_makes_the_map_again_and_one_that_is_as_it_was_does_not() {
        let f = Folder::new("replaced");
        f.elevation(100).colour([10, 20, 30]).day(77);
        let (a, _) = f.start(false);
        assert!(a.day.as_ref().unwrap().iter().all(|&v| v == 77));
        assert_eq!(f.start(false).1, Origin::Cached);

        // another raster of the very same size, a second later: only the modification time and the pixels say so
        f.day(91);
        let (b, origin) = f.start(false);
        let why = rebuilt(origin);
        assert!(why.contains("infrared day") && !why.contains("colour") && !why.contains("elevation") && !why.contains("night"), "{}", why);
        assert!(b.day.as_ref().unwrap().iter().all(|&v| v == 91), "the new raster is in the map");
        assert_eq!(b.rgb, a.rgb);
        assert_eq!(f.start(false).1, Origin::Cached);

        // the same pixels copied again (a new modification time) count as replaced too: the cache cannot tell them apart
        f.stamp(THEMIS_DAY_FILE, 1_600_000_500);
        assert!(rebuilt(f.start(false).1).contains("infrared day"));
        // the elevation replaced
        f.elevation(250);
        let (c, origin) = f.start(false);
        assert!(rebuilt(origin).contains("elevation") && c.dem.iter().all(|&m| m == 250));
        // a raster that is gone takes its layer with it
        std::fs::remove_file(f.0.join(MDIM_FILE)).unwrap();
        let (d, origin) = f.start(false);
        assert!(rebuilt(origin).contains("colour") && d.rgb.is_none() && d.day.is_some());
        assert_eq!(f.start(false).1, Origin::Cached);
        // a raster of another size
        write_global_raster(&f.0.join(THEMIS_DAY_FILE), (72, 36), 8, 1, &[91u8; 72 * 36]);
        f.stamp(THEMIS_DAY_FILE, 1_600_000_500);
        assert!(rebuilt(f.start(false).1).contains("infrared day"), "only the size differs from the record");
    }

    #[test]
    fn a_rebuild_that_fails_leaves_the_previous_cache_in_place_and_in_use() {
        let f = Folder::new("failing");
        f.elevation(100).colour([10, 20, 30]).day(77);
        let (before, _) = f.start(false);
        let bytes = std::fs::read(f.cache()).unwrap();

        // the infrared raster is cut short while the game has it open: it differs from what the cache was made from, and
        // it cannot be read through
        let geo = Geo::open(&f.0);
        let day = f.0.join(THEMIS_DAY_FILE);
        let size = std::fs::metadata(&day).unwrap().len();
        std::fs::OpenOptions::new().write(true).open(&day).unwrap().set_len(size / 2).unwrap();
        let (kept, origin) = prepare(&geo, &f.cache(), false, &AtomicU32::new(0)).unwrap();
        assert!(matches!(origin, Origin::Kept(_)), "{:?}", origin);
        assert_eq!((kept.dem, kept.rgb, kept.day), (before.dem, before.rgb, before.day), "the map of the earlier run is what the game gets");
        assert_eq!(std::fs::read(f.cache()).unwrap(), bytes, "the cache file is as it was");
        assert!(f.leftovers().is_empty(), "{:?}", f.leftovers());

        // a rebuild that was asked for is an error, not the old map in its place; the cache is still as it was
        assert!(prepare(&geo, &f.cache(), true, &AtomicU32::new(0)).is_err());
        assert_eq!(std::fs::read(f.cache()).unwrap(), bytes);
        assert!(f.leftovers().is_empty(), "{:?}", f.leftovers());
        // no cache to fall back on: an error as well
        std::fs::remove_file(f.cache()).unwrap();
        assert!(prepare(&geo, &f.cache(), false, &AtomicU32::new(0)).is_err());
        assert!(!f.cache().exists());
    }

    #[test]
    fn a_cache_whose_colour_an_older_version_read_is_made_again_and_one_without_colour_is_kept() {
        let as_v2 = |f: &Folder| {
            let mut bytes = std::fs::read(f.cache()).unwrap();
            assert_eq!(&bytes[..8], b"MARSOVW3");
            bytes[..8].copy_from_slice(b"MARSOVW2");
            std::fs::write(f.cache(), bytes).unwrap();
        };
        let f = Folder::new("v2_colour");
        f.elevation(100).colour([10, 20, 30]).day(77);
        f.start(false);
        as_v2(&f);
        let (o, origin) = f.start(false);
        let why = rebuilt(origin);
        assert!(why.contains("colour") && !why.contains("infrared") && !why.contains("elevation"), "{}", why);
        assert_eq!(o.rgb.as_deref(), Some(&[10u8, 20, 30].repeat(NX * NY)[..]));
        assert_eq!(f.start(false).1, Origin::Cached, "the map made again is the third version");

        let g = Folder::new("v2_plain");
        g.elevation(100).day(77);
        g.start(false);
        as_v2(&g);
        assert_eq!(g.start(false).1, Origin::Cached, "no colour, nothing read wrong");
    }

    #[test]
    fn a_rebuild_can_be_asked_for_when_the_cache_is_current() {
        let f = Folder::new("asked_for");
        f.elevation(100).day(77);
        f.start(false);
        assert_eq!(f.start(false).1, Origin::Cached);
        let (o, origin) = f.start(true);
        assert!(rebuilt(origin).contains("rebuild"));
        assert!(o.day.unwrap().iter().all(|&v| v == 77));
        assert!(Overview::load(&f.cache()).is_ok());
        assert_eq!(f.start(false).1, Origin::Cached);
        assert!(f.leftovers().is_empty(), "{:?}", f.leftovers());
    }

    #[test]
    fn a_cache_of_the_first_version_is_used_while_it_has_the_layers_and_is_newer_than_the_rasters() {
        let f = Folder::new("first_version");
        f.elevation(100).day(77);
        // what the first version wrote: no record of the rasters, here an elevation of its own and a day layer
        let first = Overview::from_parts(vec![5; NX * NY], None, Some(vec![9; NX * NY]), None);
        first.save(&f.cache()).unwrap();
        let bytes = std::fs::read(f.cache()).unwrap();
        assert_eq!(&bytes[..8], b"MARSOVW1");
        let (o, origin) = f.start(false);
        assert_eq!(origin, Origin::Cached);
        assert_eq!((o.dem, o.day), (first.dem.clone(), first.day.clone()), "the file is what is read, not a new map");
        assert_eq!(std::fs::read(f.cache()).unwrap(), bytes, "and it is left alone");

        // a raster that is newer than the cache has been replaced since
        f.stamp(THEMIS_DAY_FILE, std::time::SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs() + 3600);
        let (o, origin) = f.start(false);
        assert!(rebuilt(origin).contains("infrared day"));
        assert!(o.day.unwrap().iter().all(|&v| v == 77));
        assert_eq!(&std::fs::read(f.cache()).unwrap()[..8], b"MARSOVW3", "and the new cache records its rasters");

        // a first-version cache that lacks a layer there is a raster for (older than the cache, so only the layers differ):
        // the case of the audit, with a file of the first version
        first.save(&f.cache()).unwrap();
        f.stamp(THEMIS_DAY_FILE, 1_600_000_000);
        f.colour([1, 2, 3]);
        let (o, origin) = f.start(false);
        let why = rebuilt(origin);
        assert!(why.contains("colour") && !why.contains("infrared"), "{}", why);
        assert!(o.rgb.is_some());
    }
}
