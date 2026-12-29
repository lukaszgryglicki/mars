//! Georeferenced global rasters (DEM, Viking colour, THEMIS day/night) read straight from the big TIFF files, or from
//! the JPEG XL sets they were converted into (see `mosaic`), with resampling onto arbitrary lon/lat grids.

use crate::ctx::CtxStore;
use crate::mosaic::{self, Mosaic};
use crate::tiff::Tiff;
use crate::util::*;
use std::io;
use std::path::Path;
use std::sync::Arc;

pub const DEM_FILE: &str = "dem/Mars_HRSC_MOLA_BlendDEM_Global_200mp_v2.tif";
pub const MDIM_FILE: &str = "imagery/Mars_Viking_MDIM21_ClrMosaic_global_232m.tif";
pub const THEMIS_DAY_FILE: &str = "imagery/Mars_MO_THEMIS-IR-Day_mosaic_global_100m_v12.tif";
pub const THEMIS_NIGHT_FILE: &str = "imagery/Mars_MO_THEMIS-IR-Night_mosaic_60N60S_100m_v14.tif";

/// Where the rows of the raster come from.
enum Source {
    Tiff(Box<Tiff>),
    Mosaic(Box<Mosaic>),
}

impl Source {
    fn read_row(&self, y: usize, x0: usize, count: usize, out: &mut [u8]) -> io::Result<()> {
        match self {
            Source::Tiff(t) => t.read_row(y, x0, count, out),
            Source::Mosaic(m) => m.read_row(y, x0, count, out),
        }
    }
}

pub struct GeoRaster {
    // Concurrent polar windows at different latitudes otherwise evict each other's entire tile row on every line.
    wide_read: std::sync::Mutex<()>,
    src: Source,
    width: usize,
    height: usize,
    bits: u16,
    /// 1 unsigned, 2 signed, 3 float
    sample_format: u16,
    /// The samples are little-endian (a set always gives them so).
    little: bool,
    pub planes: usize,
    nodata: Option<f32>,
    x0: f64,
    y0: f64,
    dx: f64,
    dy: f64,
    metres: bool,
    clon: f64,
    /// Longitude of the left edge of column 0 and the angle one column spans. A raster that goes all the way round the
    /// planet (to within a column or two, which the products do not agree on) is taken to span exactly 360 degrees, so
    /// that longitude and column map onto each other periodically: a window that crosses the seam then holds the same
    /// values as one that does not. The difference is shared out: the middle of the raster keeps its place, its two
    /// ends move by half of it (at most about half a column, 50 to 60 m).
    lon_left: f64,
    lon_step: f64,
    wraps: bool,
}

fn bad(msg: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.into())
}

/// Catmull-Rom weights for a fraction t in [0,1) between samples 1 and 2.
fn cr_weights(t: f32) -> [f32; 4] {
    let t2 = t * t;
    let t3 = t2 * t;
    [
        -0.5 * t3 + t2 - 0.5 * t,
        1.5 * t3 - 2.5 * t2 + 1.0,
        -1.5 * t3 + 2.0 * t2 + 0.5 * t,
        0.5 * t3 - 0.5 * t2,
    ]
}

impl GeoRaster {
    /// `clon` is the central meridian of metre-based (equirectangular) rasters, ignored for degree-based ones.
    /// The raster is read from the JPEG XL set that was made from the file when there is a whole one (see
    /// `mosaic::whole_set`), otherwise from the file itself.
    pub fn open(path: &Path, clon: f64) -> io::Result<GeoRaster> {
        if let Some((dir, _)) = mosaic::whole_set(path) {
            match GeoRaster::open_set(&dir, clon) {
                Ok(r) => return Ok(r),
                Err(e) if path.is_file() => eprintln!("note: {} is not read ({}), the original file is", dir.display(), e),
                Err(e) => return Err(e),
            }
        }
        GeoRaster::open_tiff(path, clon)
    }

    pub fn open_tiff(path: &Path, clon: f64) -> io::Result<GeoRaster> {
        let tiff = Tiff::open(path)?;
        let (width, height, bits, sample_format) = (tiff.width, tiff.height, tiff.bits, tiff.sample_format);
        let (samples, little) = (tiff.samples as usize, tiff.is_little_endian());
        let (nodata, scale, tie) = (tiff.nodata, tiff.pixel_scale, tiff.tiepoint);
        GeoRaster::new(Source::Tiff(Box::new(tiff)), (width, height, bits, sample_format, samples, little), nodata, scale, tie, clon)
    }

    /// A raster from a set (`dir` is the folder, which must be whole).
    pub fn open_set(dir: &Path, clon: f64) -> io::Result<GeoRaster> {
        let mosaic = Mosaic::open(dir)?;
        let l = mosaic.layout().clone();
        GeoRaster::new(Source::Mosaic(Box::new(mosaic)), (l.width, l.height, l.bits, l.sample_format, l.channels, true), l.nodata, l.pixel_scale, l.tiepoint, clon)
    }

    fn new(
        src: Source,
        (width, height, bits, sample_format, planes, little): (usize, usize, u16, u16, usize, bool),
        nodata: Option<f64>,
        scale: Option<[f64; 3]>,
        tie: Option<[f64; 6]>,
        clon: f64,
    ) -> io::Result<GeoRaster> {
        // what `value` decodes; any other layout would read as no data, or as numbers that look right and are not
        if !matches!((bits, sample_format), (8, 1) | (16, 1) | (16, 2) | (32, 3)) {
            return Err(bad(format!("unsupported raster samples ({} bits, sample format {}): 8 and 16 bit unsigned, 16 bit signed and 32 bit float are read", bits, sample_format)));
        }
        let scale = scale.ok_or_else(|| bad("raster is not georeferenced (no pixel scale)"))?;
        let tie = tie.ok_or_else(|| bad("raster is not georeferenced (no tiepoint)"))?;
        let metres = scale[0] > 20.0;
        let x0 = tie[3] - tie[0] * scale[0];
        let (lon_left, step) = if metres { (clon + x0 / M_PER_DEG, scale[0] / M_PER_DEG) } else { (x0, scale[0]) };
        let w = width as f64;
        let wraps = (w * step - 360.0).abs() <= 2.0 * step;
        let lon_step = if wraps { 360.0 / w } else { step };
        let lon_left = if wraps { lon_left + 0.5 * w * (step - lon_step) } else { lon_left };
        Ok(GeoRaster {
            wide_read: std::sync::Mutex::new(()),
            nodata: nodata.map(|v| v as f32),
            planes,
            x0,
            y0: tie[4] + tie[1] * scale[1],
            dx: scale[0],
            dy: scale[1],
            metres,
            clon,
            lon_left,
            lon_step,
            wraps,
            src,
            width,
            height,
            bits,
            sample_format,
            little,
        })
    }

    /// Whether the raster goes all the way round the planet.
    pub fn wraps(&self) -> bool {
        self.wraps
    }

    /// Lets go of the tiles that a read of a wide window has left in memory (nothing for a file).
    pub fn release(&self) {
        if let Source::Mosaic(m) = &self.src {
            m.release();
        }
    }

    pub fn width(&self) -> usize {
        self.width
    }
    pub fn height(&self) -> usize {
        self.height
    }

    fn bytes_per_pixel(&self) -> usize {
        self.planes * (self.bits as usize / 8)
    }

    /// Native pixel size in degrees of longitude and latitude.
    pub fn pixel_deg(&self) -> (f64, f64) {
        (self.lon_step, if self.metres { self.dy / M_PER_DEG } else { self.dy })
    }

    /// Continuous pixel x coordinate (pixel i spans [i, i+1)) of a longitude, wrapped into the raster.
    pub fn lon_to_px(&self, lon: f64) -> f64 {
        let w = self.width() as f64;
        let px = if self.wraps {
            wrap360(lon - self.lon_left) / self.lon_step
        } else if self.metres {
            (wrap180(lon - self.clon) * M_PER_DEG - self.x0) / self.dx
        } else {
            wrap360(lon - self.x0) / self.dx
        };
        px.rem_euclid(w)
    }

    /// Continuous pixel y coordinate of a latitude (may be outside the raster).
    pub fn lat_to_py(&self, lat: f64) -> f64 {
        if self.metres {
            (self.y0 - lat * M_PER_DEG) / self.dy
        } else {
            (self.y0 - lat) / self.dy
        }
    }

    /// Latitude range [south, north] covered.
    pub fn lat_range(&self) -> (f64, f64) {
        let (_, plat) = self.pixel_deg();
        let top = if self.metres { self.y0 / M_PER_DEG } else { self.y0 };
        (top - plat * self.height() as f64, top)
    }

    fn value(&self, bytes: &[u8], idx: usize, plane: usize) -> f32 {
        let v = self.stored(bytes, idx, plane);
        match self.nodata {
            // a pixel of several bands (the colour mosaic) has no data only where all of them hold the no-data value: one
            // black band of a pixel is part of its colour (and lossy coding makes a few near-black ones exactly black)
            Some(nd) if v == nd && (0..self.planes).all(|p| p == plane || self.stored(bytes, idx, p) == nd) => f32::NAN,
            _ => v,
        }
    }

    /// The sample of a band of a pixel as it is stored.
    fn stored(&self, bytes: &[u8], idx: usize, plane: usize) -> f32 {
        let bps = self.bits as usize / 8;
        let o = (idx * self.planes + plane) * bps;
        // the samples are in the byte order of the file
        let le = self.little;
        match (self.bits, self.sample_format) {
            (8, _) => bytes[o] as f32,
            (16, 2) => {
                let b = [bytes[o], bytes[o + 1]];
                (if le { i16::from_le_bytes(b) } else { i16::from_be_bytes(b) }) as f32
            }
            (16, _) => {
                let b = [bytes[o], bytes[o + 1]];
                (if le { u16::from_le_bytes(b) } else { u16::from_be_bytes(b) }) as f32
            }
            (32, 3) => {
                let b = [bytes[o], bytes[o + 1], bytes[o + 2], bytes[o + 3]];
                if le { f32::from_le_bytes(b) } else { f32::from_be_bytes(b) }
            }
            _ => f32::NAN,
        }
    }

    /// Reads native row `y`, columns [x, x+n) (wrapping around the raster) into `out` as raw bytes.
    fn read_wrapped(&self, y: usize, x: i64, n: usize, out: &mut [u8]) -> io::Result<()> {
        let w = self.width() as i64;
        let bpp = self.bytes_per_pixel();
        let mut x = x.rem_euclid(w);
        let mut done = 0usize;
        while done < n {
            let take = ((w - x) as usize).min(n - done);
            self.src.read_row(y, x as usize, take, &mut out[done * bpp..(done + take) * bpp])?;
            done += take;
            x = 0;
        }
        Ok(())
    }

    /// Bilinear value of every plane at one point (slow path: two small reads per row).
    pub fn sample(&self, lon: f64, lat: f64) -> Option<Vec<f32>> {
        let py = self.lat_to_py(lat) - 0.5;
        if py < -0.5 || py > self.height() as f64 - 0.5 {
            return None;
        }
        let px = self.lon_to_px(lon) - 0.5;
        let (x0, y0) = (px.floor(), py.floor().max(0.0));
        let (fx, fy) = ((px - x0) as f32, (py - y0) as f32);
        let y1 = ((y0 as usize) + 1).min(self.height() - 1);
        let bpp = self.bytes_per_pixel();
        let mut rows = [vec![0u8; 2 * bpp], vec![0u8; 2 * bpp]];
        self.read_wrapped(y0 as usize, x0 as i64, 2, &mut rows[0]).ok()?;
        self.read_wrapped(y1, x0 as i64, 2, &mut rows[1]).ok()?;
        let mut out = Vec::with_capacity(self.planes);
        for p in 0..self.planes {
            let v = |r: usize, i: usize| self.value(&rows[r], i, p);
            let (a, b, c, d) = (v(0, 0), v(0, 1), v(1, 0), v(1, 1));
            let top = lerp(a, b, fx);
            let bot = lerp(c, d, fx);
            let r = lerp(top, bot, fy);
            if r.is_nan() {
                return None;
            }
            out.push(r);
        }
        Some(out)
    }

    /// Resamples the raster onto a regular grid: cell (i, j) is centred on
    /// lon = lon_left + (i + 0.5) dlon, lat = lat_bottom + (j + 0.5) dlat (j counts northwards).
    /// Returns one plane (row-major, nx*ny) per sample; NaN marks missing data.
    pub fn resample(&self, lon_left: f64, dlon: f64, lat_bottom: f64, dlat: f64, nx: usize, ny: usize) -> io::Result<Vec<Vec<f32>>> {
        let (plon, plat) = self.pixel_deg();
        self.resample_px(self.lon_to_px(lon_left), dlon / plon, self.lat_to_py(lat_bottom + ny as f64 * dlat), dlat / plat, nx, ny)
    }

    /// `resample` for a grid given in raster pixels: its left edge is at column `pxl`, its top edge at row `py_top`,
    /// and a cell is `rx` by `ry` pixels (a window that is cut on whole pixels thus reads exactly those pixels).
    pub fn resample_px(&self, pxl: f64, rx: f64, py_top: f64, ry: f64, nx: usize, ny: usize) -> io::Result<Vec<Vec<f32>>> {
        let _wide = (matches!(self.src, Source::Mosaic(_)) && nx as f64 * rx > self.width as f64 * 0.5)
            .then(|| self.wide_read.lock().unwrap_or_else(|e| e.into_inner()));
        let h = self.height() as i64;
        let np = self.planes;
        let cubic = rx < 1.5 && ry < 1.5;
        let mut planes = vec![vec![f32::NAN; nx * ny]; np];
        let bpp = self.bytes_per_pixel();
        if rx == 1.0 && ry == 1.0 && pxl.fract() == 0.0 && py_top.fract() == 0.0 {
            // At native pixel centres the cubic weights are [0, 1, 0, 0] on both axes.
            let mut row = vec![0u8; nx * bpp];
            for j in 0..ny {
                let y = py_top as i64 + (ny - 1 - j) as i64;
                if !(0..h).contains(&y) { continue; }
                self.read_wrapped(y as usize, pxl as i64, nx, &mut row)?;
                for (p, plane) in planes.iter_mut().enumerate() {
                    for (i, dst) in plane[j * nx..(j + 1) * nx].iter_mut().enumerate() {
                        *dst = self.value(&row, i, p);
                    }
                }
            }
            return Ok(planes);
        }
        if cubic {
            // smooth upsampling: Catmull-Rom over a native window
            let wx0 = (pxl - 0.5).floor() as i64 - 1;
            let wx1 = (pxl + nx as f64 * rx).ceil() as i64 + 2;
            let wy0 = ((py_top - 0.5).floor() as i64 - 1).max(0);
            let wy1 = ((py_top + ny as f64 * ry).ceil() as i64 + 2).min(h);
            if wy1 <= wy0 {
                return Ok(planes);
            }
            let ww = (wx1 - wx0) as usize;
            let wh = (wy1 - wy0) as usize;
            let _window = crate::memcap::reserve(crate::memcap::Work::Data, ww * wh * bpp);
            let mut win = vec![0u8; ww * wh * bpp];
            for r in 0..wh {
                self.read_wrapped((wy0 as usize) + r, wx0, ww, &mut win[r * ww * bpp..(r + 1) * ww * bpp])?;
            }
            let get = |p: usize, x: i64, y: i64| -> f32 {
                let xx = (x - wx0).clamp(0, ww as i64 - 1) as usize;
                let yy = (y - wy0).clamp(0, wh as i64 - 1) as usize;
                self.value(&win[yy * ww * bpp..(yy + 1) * ww * bpp], xx, p)
            };
            for j in 0..ny {
                let jj = ny - 1 - j;
                let v = py_top + (jj as f64 + 0.5) * ry - 0.5;
                if v < -0.5 || v > h as f64 - 0.5 {
                    continue;
                }
                let (vy, fv) = (v.floor() as i64, (v - v.floor()) as f32);
                let wv = cr_weights(fv);
                for i in 0..nx {
                    let u = pxl + (i as f64 + 0.5) * rx - 0.5;
                    let (ux, fu) = (u.floor() as i64, (u - u.floor()) as f32);
                    let wu = cr_weights(fu);
                    for (p, plane) in planes.iter_mut().enumerate() {
                        let mut acc = 0.0f32;
                        let mut ok = true;
                        'outer: for (dj, wvj) in wv.iter().enumerate() {
                            for (di, wui) in wu.iter().enumerate() {
                                let s = get(p, ux - 1 + di as i64, vy - 1 + dj as i64);
                                if s.is_nan() {
                                    ok = false;
                                    break 'outer;
                                }
                                acc += s * wui * wvj;
                            }
                        }
                        plane[j * nx + i] = if ok { acc } else { get(p, ux, vy) };
                    }
                }
            }
            return Ok(planes);
        }
        // box averaging: every native pixel goes to the output cell that contains its centre
        let x_first = pxl.floor() as i64;
        let x_last = (pxl + nx as f64 * rx).ceil() as i64;
        let n_cols = (x_last - x_first).max(1) as usize;
        let bounds = |start: f64, step: f64, cells: usize, first: i64, last: i64| {
            let mut spans = vec![0..0; cells];
            for v in first..last {
                let c = ((v as f64 + 0.5 - start) / step).floor();
                if c >= 0.0 && c < cells as f64 {
                    let span = &mut spans[c as usize];
                    let k = (v - first) as usize;
                    if span.start == span.end { span.start = k; }
                    span.end = k + 1;
                }
            }
            spans
        };
        let _scratch = crate::memcap::reserve(crate::memcap::Work::Data, n_cols * bpp + 16 * (nx + ny) + nx * (np + 1) * 8);
        let y_first = (py_top.floor() as i64).max(0);
        let y_last = ((py_top + ny as f64 * ry).ceil() as i64).min(h);
        let cols = bounds(pxl, rx, nx, x_first, x_last);
        let rows = bounds(py_top, ry, ny, y_first, y_last);
        let mut row = vec![0u8; n_cols * bpp];
        let mut sums = vec![vec![0.0f64; nx]; np];
        let mut count = vec![0u64; nx];
        for (j, ys) in rows.into_iter().rev().enumerate() {
            if ys.is_empty() { continue; }
            for y in ys {
                self.read_wrapped(y_first as usize + y, x_first, n_cols, &mut row)?;
                for (i, xs) in cols.iter().enumerate() {
                    let mut n = 0u64;
                    match (self.bits, np, self.sample_format, self.nodata) {
                        (8, 1, _, Some(0.0)) => {
                            let mut s = 0u64;
                            for &v in &row[xs.clone()] {
                                n += u64::from(v != 0);
                                s += v as u64;
                            }
                            sums[0][i] += s as f64;
                        }
                        (8, 3, _, Some(0.0)) => {
                            let mut s = [0u64; 3];
                            for px in row[3 * xs.start..3 * xs.end].chunks_exact(3) {
                                n += u64::from(px[0] | px[1] | px[2] != 0);
                                for k in 0..3 { s[k] += px[k] as u64; }
                            }
                            for k in 0..3 { sums[k][i] += s[k] as f64; }
                        }
                        (16, 1, 2, Some(-32768.0)) if self.little => {
                            let mut s = 0i64;
                            for px in row[2 * xs.start..2 * xs.end].chunks_exact(2) {
                                let v = i16::from_le_bytes([px[0], px[1]]);
                                if v != i16::MIN {
                                    n += 1;
                                    s += v as i64;
                                }
                            }
                            sums[0][i] += s as f64;
                        }
                        _ => {
                            for col in xs.clone() {
                                let first = self.value(&row, col, 0);
                                if first.is_nan() { continue; }
                                sums[0][i] += first as f64;
                                for (p, s) in sums.iter_mut().enumerate().skip(1) {
                                    s[i] += self.value(&row, col, p) as f64;
                                }
                                n += 1;
                            }
                        }
                    }
                    count[i] += n;
                }
            }
            for (p, plane) in planes.iter_mut().enumerate() {
                for (i, (&n, s)) in count.iter().zip(&mut sums[p]).enumerate() {
                    if n > 0 { plane[j * nx + i] = *s as f32 * (1.0 / n as f32); }
                    *s = 0.0;
                }
            }
            count.fill(0);
        }
        Ok(planes)
    }
}

/// All map data of the game; every part is optional so the game degrades gracefully.
pub struct Geo {
    pub dem: Option<GeoRaster>,
    pub mdim: Option<GeoRaster>,
    pub themis_day: Option<GeoRaster>,
    pub themis_night: Option<GeoRaster>,
    pub ctx: Arc<CtxStore>,
    pub data_dir: std::path::PathBuf,
}

impl Geo {
    pub fn open(data: &Path) -> Geo {
        let load = |rel: &str, clon: f64| match GeoRaster::open(&data.join(rel), clon) {
            Ok(r) => Some(r),
            Err(e) => {
                eprintln!("note: {} unavailable ({})", rel, e);
                None
            }
        };
        Geo {
            dem: load(DEM_FILE, 0.0),
            mdim: load(MDIM_FILE, 0.0),
            themis_day: load(THEMIS_DAY_FILE, 180.0),
            themis_night: load(THEMIS_NIGHT_FILE, 180.0),
            ctx: Arc::new(CtxStore::new(data)),
            data_dir: data.to_path_buf(),
        }
    }

    /// Elevation in metres above the datum, if the DEM is present.
    pub fn height(&self, lon: f64, lat: f64) -> Option<f32> {
        self.dem.as_ref()?.sample(lon, lat).map(|v| v[0])
    }

    pub fn has_core_data(&self) -> bool {
        self.dem.is_some() && self.mdim.is_some()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::tiff::tests::make_tiff;

    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

    fn synthetic_dem(w: usize, h: usize) -> (std::path::PathBuf, Vec<i16>) {
        synthetic_raster(w, h, 360.0 / w as f64, (-180.0, 90.0))
    }

    /// `dx` degrees (or metres, when over 20) per pixel, upper left corner at `corner`.
    pub(crate) fn synthetic_raster(w: usize, h: usize, dx: f64, corner: (f64, f64)) -> (std::path::PathBuf, Vec<i16>) {
        // value = 10 * column + row (so bilinear results are exact linear functions)
        synthetic_raster_with(w, h, dx, corner, |c, r| (10 * c + r) as i16)
    }

    pub(crate) fn synthetic_raster_with(w: usize, h: usize, dx: f64, corner: (f64, f64), value: impl Fn(usize, usize) -> i16) -> (std::path::PathBuf, Vec<i16>) {
        let vals: Vec<i16> = (0..w * h).map(|i| value(i % w, i / w)).collect();
        let bytes: Vec<u8> = vals.iter().flat_map(|v| v.to_le_bytes()).collect();
        let mut tif = make_tiff(w, h, 16, 1, &bytes);
        // append georeferencing: rebuild with extra tags is overkill; patch via a tiny writer instead
        let path = std::env::temp_dir().join(format!(
            "marsrover_geo_{}_{}_{}x{}.tif",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed),
            w,
            h
        ));
        tif = add_geo_tags(tif, dx, if dx > 20.0 { dx } else { 180.0 / h as f64 }, corner);
        std::fs::write(&path, tif).unwrap();
        (path, vals)
    }

    /// Rewrites the single IFD of a `make_tiff` file adding ModelPixelScale and ModelTiepoint.
    fn add_geo_tags(mut t: Vec<u8>, dx: f64, dy: f64, corner: (f64, f64)) -> Vec<u8> {
        let ifd = u32::from_le_bytes(t[4..8].try_into().unwrap()) as usize;
        let n = u16::from_le_bytes(t[ifd..ifd + 2].try_into().unwrap()) as usize;
        let entries: Vec<u8> = t[ifd + 2..ifd + 2 + n * 12].to_vec();
        let scale_off = t.len() as u32;
        for v in [dx, dy, 0.0] {
            t.extend_from_slice(&v.to_le_bytes());
        }
        let tie_off = t.len() as u32;
        for v in [0.0, 0.0, 0.0, corner.0, corner.1, 0.0] {
            t.extend_from_slice(&f64::to_le_bytes(v));
        }
        let new_ifd = t.len() as u32;
        t[4..8].copy_from_slice(&new_ifd.to_le_bytes());
        t.extend_from_slice(&((n + 2) as u16).to_le_bytes());
        t.extend_from_slice(&entries);
        for (tag, cnt, off) in [(33550u16, 3u32, scale_off), (33922u16, 6u32, tie_off)] {
            t.extend_from_slice(&tag.to_le_bytes());
            t.extend_from_slice(&12u16.to_le_bytes());
            t.extend_from_slice(&cnt.to_le_bytes());
            t.extend_from_slice(&off.to_le_bytes());
        }
        t.extend_from_slice(&0u32.to_le_bytes());
        t
    }

    /// A GeoTIFF of `w` by `h` pixels of `samples` samples of `bits` bits that covers the globe, written to `path` (the
    /// folders above it are made); `data` holds the pixels one after another, little-endian.
    pub(crate) fn write_global_raster(path: &Path, (w, h): (usize, usize), bits: u16, samples: u16, data: &[u8]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, add_geo_tags(make_tiff(w, h, bits, samples, data), 360.0 / w as f64, 180.0 / h as f64, (-180.0, 90.0))).unwrap();
    }

    /// A classic GeoTIFF of one strip that covers the globe (the pixel scale is 360/w by 180/h degrees), in the byte order
    /// asked for, of samples of `bits` bits in the sample format `format`; `data` already holds them in that byte order.
    fn geotiff(little: bool, (w, h): (usize, usize), (bits, format): (u16, u16), data: &[u8]) -> Vec<u8> {
        let s16 = |v: u16| if little { v.to_le_bytes() } else { v.to_be_bytes() };
        let s32 = |v: u32| if little { v.to_le_bytes() } else { v.to_be_bytes() };
        let s64 = |v: f64| if little { v.to_le_bytes() } else { v.to_be_bytes() };
        let mut t = vec![if little { b'I' } else { b'M' }; 2];
        t.extend_from_slice(&s16(42));
        t.extend_from_slice(&[0; 4]);
        t.extend_from_slice(data);
        let scale = t.len() as u32;
        for v in [360.0 / w as f64, 180.0 / h as f64, 0.0] {
            t.extend_from_slice(&s64(v));
        }
        let tie = t.len() as u32;
        for v in [0.0, 0.0, 0.0, -180.0, 90.0, 0.0] {
            t.extend_from_slice(&s64(v));
        }
        let ifd = t.len() as u32;
        t[4..8].copy_from_slice(&s32(ifd));
        // a SHORT lies at the start of the four bytes of a value, a LONG fills them
        let short = |v: u16| [s16(v)[0], s16(v)[1], 0, 0];
        let long = |v: u32| s32(v);
        let entries: [(u16, u16, u32, [u8; 4]); 12] = [
            (256, 4, 1, long(w as u32)),
            (257, 4, 1, long(h as u32)),
            (258, 3, 1, short(bits)),
            (259, 3, 1, short(1)),
            (273, 4, 1, long(8)),
            (277, 3, 1, short(1)),
            (278, 4, 1, long(h as u32)),
            (279, 4, 1, long(data.len() as u32)),
            (284, 3, 1, short(1)),
            (339, 3, 1, short(format)),
            (33550, 12, 3, long(scale)),
            (33922, 12, 6, long(tie)),
        ];
        t.extend_from_slice(&s16(entries.len() as u16));
        for (tag, typ, cnt, val) in entries {
            t.extend_from_slice(&s16(tag));
            t.extend_from_slice(&s16(typ));
            t.extend_from_slice(&s32(cnt));
            t.extend_from_slice(&val);
        }
        t.extend_from_slice(&[0; 4]);
        t
    }

    fn open_geotiff(tif: Vec<u8>) -> (io::Result<GeoRaster>, std::path::PathBuf) {
        let path = std::env::temp_dir().join(format!("marsrover_geo_{}_{}_order.tif", std::process::id(), NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
        std::fs::write(&path, tif).unwrap();
        (GeoRaster::open(&path, 0.0), path)
    }

    #[test]
    fn equal_rasters_in_either_byte_order_give_the_same_heights() {
        let (w, h) = (72usize, 36usize);
        // values with both bytes in use (a byte order read wrong gives 100 as 25600), negative ones among them
        let heights: [(&str, (u16, u16), Box<dyn Fn(usize, usize) -> f32>); 3] = [
            ("unsigned 16 bit", (16, 1), Box::new(|c, r| (25 + 100 * c + r) as f32)),
            ("signed 16 bit", (16, 2), Box::new(|c, r| (100 * c + r) as f32 - 3000.0)),
            ("32 bit float", (32, 3), Box::new(|c, r| 0.25 * (100 * c + r) as f32 + 1000.5)),
        ];
        for (name, layout, value) in &heights {
            let mut grids = Vec::new();
            for little in [true, false] {
                let mut data = Vec::new();
                for r in 0..h {
                    for c in 0..w {
                        let v = value(c, r);
                        let bytes: Vec<u8> = match *layout {
                            (16, 1) => if little { (v as u16).to_le_bytes() } else { (v as u16).to_be_bytes() }.to_vec(),
                            (16, _) => if little { (v as i16).to_le_bytes() } else { (v as i16).to_be_bytes() }.to_vec(),
                            _ => if little { v.to_le_bytes() } else { v.to_be_bytes() }.to_vec(),
                        };
                        data.extend_from_slice(&bytes);
                    }
                }
                let (raster, path) = open_geotiff(geotiff(little, (w, h), *layout, &data));
                let raster = raster.unwrap_or_else(|e| panic!("{} ({}): {}", name, if little { "II" } else { "MM" }, e));
                // the centre of the pixel (c, r) is the value of it, between two pixels it is their mean
                for (c, r) in [(0usize, 0usize), (10, 5), (35, 17), (71, 35), (40, 2)] {
                    let (lon, lat) = (-180.0 + (c as f64 + 0.5) * 5.0, 90.0 - (r as f64 + 0.5) * 5.0);
                    let got = raster.sample(lon, lat).unwrap()[0];
                    assert_eq!(got, value(c, r), "{} ({}): pixel ({}, {})", name, if little { "II" } else { "MM" }, c, r);
                }
                let half = raster.sample(-180.0 + 11.0 * 5.0, 90.0 - 5.5 * 5.0).unwrap()[0];
                assert!((half - 0.5 * (value(10, 5) + value(11, 5))).abs() < 1e-3, "{}: {}", name, half);
                grids.push(raster.resample(-180.0, 20.0, -90.0, 20.0, 18, 9).unwrap());
                std::fs::remove_file(path).ok();
            }
            assert_eq!(grids[0], grids[1], "{}: a downsampled grid differs between the byte orders", name);
        }
    }

    #[test]
    fn a_raster_layout_that_is_not_read_is_refused_rather_than_misread() {
        for little in [true, false] {
            for (bits, format) in [(32u16, 1u16), (32, 2), (64, 3), (8, 2), (8, 4), (16, 3)] {
                let data = vec![0u8; 72 * 36 * (bits as usize / 8)];
                let (raster, path) = open_geotiff(geotiff(little, (72, 36), (bits, format), &data));
                let e = raster.err().unwrap_or_else(|| panic!("{} bits, format {} ({}) was accepted", bits, format, if little { "II" } else { "MM" }));
                assert!(e.to_string().contains("unsupported raster samples"), "{}", e);
                std::fs::remove_file(path).ok();
            }
            // the 8 bit layout of the colour and infrared mosaics is read in both byte orders
            let (raster, path) = open_geotiff(geotiff(little, (72, 36), (8, 1), &vec![200u8; 72 * 36]));
            assert_eq!(raster.unwrap().sample(0.0, 0.0).unwrap()[0], 200.0);
            std::fs::remove_file(path).ok();
        }
    }

    #[test]
    fn a_colour_pixel_lacks_data_only_where_all_its_bands_are_the_no_data_value() {
        // the colour mosaic (no data = 0) as 64 by 32 pixels of one colour, with a few whose blue is black and one that is
        // black in every band
        let (w, h) = (64usize, 32usize);
        let mut data = [100u8, 60, 40].repeat(w * h);
        for k in [5 * w + 3, 20 * w + 40, 20 * w + 41] {
            data[3 * k + 2] = 0;
        }
        let hole = 10 * w + 50;
        data[3 * hole..3 * hole + 3].copy_from_slice(&[0, 0, 0]);
        let path = std::env::temp_dir().join(format!("marsrover_geo_{}_{}_bands.tif", std::process::id(), NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
        write_global_raster(&path, (w, h), 8, 3, &data);
        let mut r = GeoRaster::open(&path, 0.0).unwrap();
        r.nodata = Some(0.0);
        // the overview's cells of 16 by 16 pixels: each holds the mean of its pixels in every band, the black blues counted
        // and the pixel without data left out
        let g = r.resample(-180.0, 90.0, -90.0, 90.0, 4, 2).unwrap();
        let near = |a: f32, b: f32| (a - b).abs() < 1e-3;
        assert!(g[0].iter().all(|&v| near(v, 100.0)) && g[1].iter().all(|&v| near(v, 60.0)), "{:?}", g);
        // cell 4 is the north-west one (rows from the south), cell 2 the third from the west in the south
        let blue: Vec<f32> = (0..8).map(|k| if k == 4 { 40.0 * 255.0 / 256.0 } else if k == 2 { 40.0 * 254.0 / 256.0 } else { 40.0 }).collect();
        assert!((0..8).all(|k| near(g[2][k], blue[k])), "blue {:?}, not {:?}", g[2], blue);
        // a pixel's own sample: a black blue is a value, a pixel black in every band has none
        let one = r.resample_px(3.0, 1.0, 5.0, 1.0, 1, 1).unwrap();
        assert_eq!((one[0][0], one[1][0], one[2][0]), (100.0, 60.0, 0.0));
        let none = r.resample_px(50.0, 1.0, 10.0, 1.0, 1, 1).unwrap();
        assert!(none.iter().all(|p| p[0].is_nan()), "{:?}", none);
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn native_infrared_rows_wrap_and_wide_cells_count_every_valid_sample() {
        let (w, h) = (512, 256);
        let path = std::env::temp_dir().join(format!("marsrover_geo_{}_ir.tif", std::process::id()));
        let mut data = vec![40; w * h];
        data[..w * h / 4].fill(0);
        data[w * h / 4..w * h / 2].fill(100);
        data[w * h - 2] = 50;
        data[w * h - 1] = 30;
        write_global_raster(&path, (w, h), 8, 1, &data);
        let mut r = GeoRaster::open(&path, 0.0).unwrap();
        r.nodata = Some(0.0);
        let window = r.resample_px(-2.0, 1.0, 254.0, 1.0, 4, 3).unwrap();
        assert!(window[0][..4].iter().all(|v| v.is_nan()));
        assert_eq!(&window[0][4..], &[50.0, 30.0, 40.0, 40.0, 40.0, 40.0, 40.0, 40.0]);
        let all = r.resample_px(-2.0, w as f64, 0.0, h as f64, 1, 1).unwrap();
        assert_eq!(all[0][0], 60.0);
        let empty = r.resample_px(0.0, 4.0, 0.0, 4.0, 1, 1).unwrap();
        assert!(empty[0][0].is_nan());
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn large_elevation_cells_average_signed_heights_without_rounding_away_metres() {
        let (w, h) = (512, 256);
        for little in [true, false] {
            let bytes = |v: i16| if little { v.to_le_bytes() } else { v.to_be_bytes() };
            let mut data = bytes(-4739).repeat(w * h);
            data[..2].copy_from_slice(&bytes(i16::MIN));
            let (r, path) = open_geotiff(geotiff(little, (w, h), (16, 2), &data));
            let mut r = r.unwrap();
            r.nodata = Some(i16::MIN as f32);
            let area = r.resample_px(0.0, w as f64, 0.0, h as f64, 1, 1).unwrap();
            assert!((area[0][0] + 4739.0).abs() < 0.001, "{}", area[0][0]);
            std::fs::remove_file(path).ok();
        }
    }

    #[test]
    fn point_sampling_is_bilinear_and_wraps() {
        let (path, vals) = synthetic_dem(72, 36); // 5 degree pixels
        let r = GeoRaster::open(&path, 0.0).unwrap();
        assert_eq!(r.pixel_deg(), (5.0, 5.0));
        // centre of pixel (10, 5): lon -180 + 10.5*5 = -127.5, lat 90 - 5.5*5 = 62.5
        let v = r.sample(-127.5, 62.5).unwrap()[0];
        assert_eq!(v, vals[5 * 72 + 10] as f32);
        // halfway between pixels 10 and 11 along x
        let v = r.sample(-125.0, 62.5).unwrap()[0];
        assert!((v - (vals[5 * 72 + 10] as f32 + 5.0)).abs() < 1e-3, "{}", v);
        // wrapping across the antimeridian: lon 179.9 and -179.9 are neighbours
        let a = r.sample(179.9, 62.5).unwrap()[0];
        let b = r.sample(-179.9, 62.5).unwrap()[0];
        assert!((a - b).abs() < 400.0 + 1.0);
        assert!(r.sample(0.0, 95.0).is_none());
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn resample_upsamples_smoothly_and_downsamples_by_averaging() {
        let (path, vals) = synthetic_dem(72, 36);
        let r = GeoRaster::open(&path, 0.0).unwrap();
        // upsample: 1 degree cells inside one native pixel area, values stay a plane
        let g = r.resample(0.0, 1.0, 10.0, 1.0, 8, 8).unwrap();
        let want = |lon: f64, lat: f64| {
            let (px, py) = ((lon + 180.0) / 5.0 - 0.5, (90.0 - lat) / 5.0 - 0.5);
            10.0 * px + py
        };
        for j in 0..8 {
            for i in 0..8 {
                let (lon, lat) = (0.5 + i as f64, 10.5 + j as f64);
                let got = g[0][j * 8 + i];
                assert!((got as f64 - want(lon, lat)).abs() < 0.05, "{} {} {} {}", i, j, got, want(lon, lat));
            }
        }
        // downsample: 20 degree cells average 4x4 native pixels
        let d = r.resample(-180.0, 20.0, -90.0, 20.0, 18, 9).unwrap();
        let bottom_left = d[0][0];
        let mut s2 = 0.0;
        for y in 32..36 {
            for x in 0..4 {
                s2 += vals[y * 72 + x] as f64;
            }
        }
        assert!((bottom_left as f64 - s2 / 16.0).abs() < 1e-3, "{} {}", bottom_left, s2 / 16.0);
        std::fs::remove_file(path).ok();
    }

    /// A grid that runs through the seam of the raster (its last five columns, then the first five) holds what a grid
    /// that starts just beyond the seam holds.
    fn assert_seam_grids_agree(r: &GeoRaster, left_deg: f64) {
        let (plon, plat) = r.pixel_deg();
        let a = r.resample(left_deg + plon * (r.width() - 5) as f64, plon, 0.0, plat, 10, 4).unwrap();
        let b = r.resample(left_deg, plon, 0.0, plat, 5, 4).unwrap();
        for j in 0..4 {
            for i in 0..5 {
                let (x, y) = (a[0][j * 10 + 5 + i], b[0][j * 5 + i]);
                assert!((x - y).abs() < 1e-3, "cell {} {}: {} against {}", i, j, x, y);
            }
        }
    }

    #[test]
    fn a_raster_that_stops_short_of_the_planet_is_taken_to_go_all_the_way_round() {
        // 90 columns of 3.98 degrees: the products do not agree on where the last column ends, at the seam or beside it
        let (path, _) = synthetic_raster(90, 45, 3.98, (-180.0, 90.0));
        let r = GeoRaster::open(&path, 0.0).unwrap();
        assert!(r.wraps());
        assert_eq!(r.pixel_deg().0, 4.0);
        // the middle of the raster keeps its place (column 45 starts at -180 + 45 * 3.98), the ends move by 0.9 degrees
        let left = -180.0 + 0.5 * 90.0 * (3.98 - 4.0);
        assert!((r.lon_to_px(-180.0 + 45.0 * 3.98) - 45.0).abs() < 1e-9);
        for k in [0usize, 1, 44, 89] {
            let lon = left + 4.0 * k as f64;
            for turn in [-360.0, 0.0, 360.0] {
                assert!((r.lon_to_px(lon + turn) - k as f64).abs() < 1e-9, "column {} at {}", k, lon + turn);
            }
        }
        assert_seam_grids_agree(&r, left);
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn a_raster_in_metres_that_overlaps_itself_at_the_seam_is_periodic_too() {
        // 100 columns of 213.6 km are 21 360 km round: more than the planet; the central meridian is 180
        let (path, _) = synthetic_raster(100, 50, 213_600.0, (-10_680_000.0, 5_340_000.0));
        let r = GeoRaster::open(&path, 180.0).unwrap();
        assert!(r.wraps());
        assert_eq!(r.pixel_deg().0, 3.6);
        let step = 213_600.0 / M_PER_DEG;
        let left = 180.0 - 10_680_000.0 / M_PER_DEG;
        assert!((r.lon_to_px(left + 50.0 * step) - 50.0).abs() < 1e-6, "the middle keeps its place");
        let left = left + 50.0 * (step - 3.6);
        for k in [0usize, 1, 50, 99] {
            let lon = left + 3.6 * k as f64;
            for turn in [-360.0, 0.0, 360.0] {
                assert!((r.lon_to_px(lon + turn) - k as f64).abs() < 1e-6, "column {} at {}", k, lon + turn);
            }
        }
        assert_seam_grids_agree(&r, left);
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn a_raster_of_one_region_does_not_wrap() {
        // 20 columns of 3 degrees cover 60 degrees of longitude only
        let (path, _) = synthetic_raster(20, 10, 3.0, (10.0, 90.0));
        let r = GeoRaster::open(&path, 0.0).unwrap();
        assert!(!r.wraps());
        assert_eq!(r.pixel_deg().0, 3.0);
        assert!((r.lon_to_px(13.0) - 1.0).abs() < 1e-9);
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn real_dem_spot_checks_when_present() {
        let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("data").join(DEM_FILE);
        if !crate::mosaic::present(&p) {
            eprintln!("skipped: DEM not downloaded yet");
            return;
        }
        let r = GeoRaster::open(&p, 0.0).unwrap();
        assert_eq!((r.width(), r.height()), (106_694, 53_347));
        let olympus = r.sample(-133.8, 18.65).unwrap()[0];
        assert!((19_000.0..22_500.0).contains(&olympus), "olympus {}", olympus);
        let hellas = r.sample(70.0, -42.0).unwrap()[0];
        assert!((-9_500.0..-5_000.0).contains(&hellas), "hellas {}", hellas);
        let jezero = r.sample(77.45, 18.4).unwrap()[0];
        assert!((-3_500.0..-1_500.0).contains(&jezero), "jezero {}", jezero);
        let gale = r.sample(137.44, -4.59).unwrap()[0];
        assert!((-5_200.0..-3_800.0).contains(&gale), "gale {}", gale);
    }
}
