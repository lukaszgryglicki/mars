//! In-memory windows of the big global rasters around the rover (a fine "near" window and a coarse "far" one),
//! so terrain generation never touches the TIFF files per cell.

use crate::geo::{Geo, GeoRaster};
use crate::util::*;
use std::io;

/// Resampled raster window on a regular lon/lat grid.
pub struct Layer {
    lon_c: f64,
    half_lon: f64,
    lat0: f64,
    dlon: f64,
    dlat: f64,
    /// The columns go exactly once round the planet (a window around a pole): the first follows the last.
    full: bool,
    pub nx: usize,
    pub ny: usize,
    pub planes: Vec<Vec<f32>>,
}

impl Layer {
    /// Window of `half_m` metres around (lon, lat) at about `res_m` metres per cell (never finer than the raster itself).
    ///
    /// The cells are whole numbers of the raster's own pixels and sit on the raster's own pixel lattice (a coarse cell
    /// starts at a multiple of its size from the raster's corner; going round the planet there is a whole number of
    /// cells, so a little more or less than that number of pixels each, which keeps the lattice unbroken at the seam
    /// of the raster), so that what a window holds at a place does not depend on where the window is centred: a game
    /// that is loaded, or that has moved on, sees the same ground.
    pub fn load(raster: &GeoRaster, lon: f64, lat: f64, half_m: f64, res_m: f64) -> io::Result<Layer> {
        let lat_c = lat.clamp(-87.5, 87.5);
        let (plon, plat) = raster.pixel_deg();
        let (plon, plat) = (plon.abs(), plat.abs());
        let half_lat = half_m / M_PER_DEG;
        // a window that holds a pole goes all the way round it
        let polar = raster.wraps() && lat.abs() + half_lat >= 90.0;
        let ky = (res_m / (plat * M_PER_DEG)).round().max(1.0);
        // pixels per cell; towards the poles the cells grow in steps (bands of latitude) so that they do not get ever narrower
        let band = match lat_c.abs() {
            a if a < 60.0 => 1.0,
            a if a < 75.0 => 2.0,
            a if a < 82.0 => 4.0,
            _ => 8.0,
        };
        let mut kx = ((res_m / (plon * M_PER_DEG)).round().max(1.0) * if res_m > 0.0 { band } else { 1.0 }).max(1.0);
        if polar {
            // cells about as wide as high on the circle round the pole that is as far from it as the window is wide
            // or as the place is (further out they are wider)
            let colat = (90.0 - lat.abs()).max(half_lat).min(90.0);
            let cells = (std::f64::consts::TAU * R_MARS * (colat * DEG).sin() / (ky * plat * M_PER_DEG)).ceil().max(8.0);
            kx = (raster.width() as f64 / cells).max(1.0);
        }
        if raster.wraps() {
            let w = raster.width() as f64;
            let mut cells = (w / kx).round().max(1.0);
            // more factors of 2 in the number of cells than in the width put some pixel centres exactly on a cell edge,
            // and rounding errors of where the window starts would decide which cell takes such a pixel
            if (cells as u64).trailing_zeros() > (raster.width() as u64).trailing_zeros() {
                cells += 1.0;
            }
            kx = w / cells;
        }
        let (dlon, dlat) = (kx * plon, ky * plat);
        let half_lon = if polar {
            180.0
        } else if lat.abs() <= 87.5 {
            (half_m / (M_PER_DEG * (lat_c * DEG).cos())).min(180.0)
        } else {
            // the circle of the window leans against a meridian that is far from the one it is centred on
            ((half_lat * DEG).sin() / (lat.abs() * DEG).cos()).min(1.0).asin() / DEG
        };
        let lat_bottom = (lat - half_lat).max(-90.0);
        let lat_top = (lat + half_lat).min(90.0);
        // the lower left corner moves by less than a cell onto the lattice; the grid is then cut in raster pixels
        let px = raster.lon_to_px(lon - half_lon);
        let left_px = (px / kx).floor() * kx;
        let left = lon - half_lon - (px - left_px) * plon;
        let py = raster.lat_to_py(lat_bottom);
        let bottom_py = (py / ky).ceil() * ky;
        let bottom = lat_bottom - (bottom_py - py) * plat;
        let nx = if polar { (raster.width() as f64 / kx).round() as usize } else { (((lon + half_lon - left) / dlon).ceil() as usize).max(2) };
        let ny = (((lat_top - bottom) / dlat).ceil() as usize).max(2);
        let planes = raster.resample_px(left_px, kx, bottom_py - ny as f64 * ky, ky, nx, ny)?;
        let half_lon = nx as f64 * dlon / 2.0;
        let mut layer = Layer { lon_c: left + half_lon, half_lon, lat0: bottom, dlon, dlat, full: polar, nx, ny, planes };
        if polar {
            layer.average_round_the_pole();
        }
        Ok(layer)
    }

    /// Near a pole the columns of the grid are a few metres apart or less, and the raster has made up its values there:
    /// every row is averaged along its circle to about the height of a cell, which leaves no spike at the pole and no
    /// fan of streaks round it. Holes (NaN) are skipped.
    fn average_round_the_pole(&mut self) {
        let (nx, height_m) = (self.nx, self.dlat * M_PER_DEG);
        // running sums over a row written three times, so that a window can run over the seam
        let mut sums = vec![0.0f64; 3 * nx + 1];
        let mut counts = vec![0u32; 3 * nx + 1];
        for j in 0..self.ny {
            let lat = (self.lat0 + (j as f64 + 0.5) * self.dlat).clamp(-90.0, 90.0);
            let width_m = self.dlon * M_PER_DEG * (lat * DEG).cos().abs();
            let span = (height_m / width_m.max(1e-9)).round();
            if span < 3.0 {
                continue;
            }
            let whole = span >= nx as f64;
            let half = if whole { 0 } else { span as usize / 2 };
            for plane in &mut self.planes {
                let row = &mut plane[j * nx..(j + 1) * nx];
                for i in 0..3 * nx {
                    let v = row[i % nx];
                    sums[i + 1] = sums[i] + if v.is_nan() { 0.0 } else { v as f64 };
                    counts[i + 1] = counts[i] + !v.is_nan() as u32;
                }
                let mean = |a: usize, b: usize| match counts[b] - counts[a] {
                    0 => f32::NAN,
                    n => ((sums[b] - sums[a]) / n as f64) as f32,
                };
                if whole {
                    let all = mean(nx, 2 * nx);
                    row.iter_mut().for_each(|v| *v = all);
                } else {
                    let out: Vec<f32> = (0..nx).map(|x| mean(x + nx - half, x + nx + half + 1)).collect();
                    row.copy_from_slice(&out);
                }
            }
        }
    }

    /// The colour mosaic of the north pole has a dark blot about 6 km wide at the pole itself: inside `blot_m` the
    /// colours are those of the ring just outside it, with a smooth edge.
    pub fn mend_pole_blot(&mut self, blot_m: f64) {
        if !self.full {
            return;
        }
        let from_pole = |j: usize| (90.0 - (self.lat0 + (j as f64 + 0.5) * self.dlat).abs()).max(0.0) * M_PER_DEG;
        let ring: Vec<usize> = (0..self.ny).filter(|&j| (1.3 * blot_m..1.8 * blot_m).contains(&from_pole(j))).collect();
        let inner: Vec<(usize, f32)> = (0..self.ny)
            .filter(|&j| from_pole(j) < 1.3 * blot_m)
            .map(|j| {
                let keep = ((from_pole(j) / blot_m - 0.5) / 0.8).clamp(0.0, 1.0);
                (j, (keep * keep * (3.0 - 2.0 * keep)) as f32)
            })
            .collect();
        let nx = self.nx;
        for plane in &mut self.planes {
            let (mut s, mut n) = (0.0f64, 0usize);
            for &j in &ring {
                for v in plane[j * nx..(j + 1) * nx].iter().filter(|v| !v.is_nan()) {
                    s += *v as f64;
                    n += 1;
                }
            }
            if n == 0 {
                continue;
            }
            let reference = (s / n as f64) as f32;
            for &(j, keep) in &inner {
                for v in &mut plane[j * nx..(j + 1) * nx] {
                    *v = lerp(reference, *v, keep);
                }
            }
        }
    }

    /// The elevation model holds the same pattern round the pole, a function of longitude only, down to its last
    /// row, which makes a ridge or a pit of tens of metres at the pole itself. Inside `taper_m` the departure of each
    /// value from the average of its circle is scaled down in proportion to the distance from the pole, and the
    /// last `flat_m` have the average of the first circle outside them (the last rows of the model can be off).
    pub fn taper_pole_relief(&mut self, taper_m: f64, flat_m: f64) {
        if !self.full {
            return;
        }
        let nx = self.nx;
        let from_pole = |j: usize| (90.0 - (self.lat0 + (j as f64 + 0.5) * self.dlat).abs()).max(0.0) * M_PER_DEG;
        let rows: Vec<(usize, f64)> = (0..self.ny).map(|j| (j, from_pole(j))).filter(|(_, d)| *d < taper_m).collect();
        let reference = rows.iter().filter(|(_, d)| *d >= flat_m).min_by(|a, b| a.1.total_cmp(&b.1)).map(|(j, _)| *j);
        let mean = |row: &[f32]| {
            let (s, n) = row.iter().filter(|v| !v.is_nan()).fold((0.0f64, 0usize), |(s, n), v| (s + *v as f64, n + 1));
            (n > 0).then(|| (s / n as f64) as f32)
        };
        for plane in &mut self.planes {
            for &(j, d) in &rows {
                let row = &mut plane[j * nx..(j + 1) * nx];
                if let Some(m) = mean(row) {
                    let k = (d / taper_m) as f32;
                    row.iter_mut().filter(|v| !v.is_nan()).for_each(|v| *v = m + (*v - m) * k);
                }
            }
            let Some(target) = reference.and_then(|j| mean(&plane[j * nx..(j + 1) * nx])) else { continue };
            for &(j, _) in rows.iter().filter(|(_, d)| *d < flat_m) {
                let row = &mut plane[j * nx..(j + 1) * nx];
                if let Some(m) = mean(row) {
                    row.iter_mut().filter(|v| !v.is_nan()).for_each(|v| *v += target - m);
                }
            }
        }
    }

    pub fn contains(&self, lon: f64, lat: f64) -> bool {
        let rel = wrap180(lon - self.lon_c);
        // a window around a pole has every longitude, and goes up to the pole
        let round = self.full;
        let (up, down) = (self.lat0 + self.ny as f64 * self.dlat >= 90.0, self.lat0 <= -90.0);
        (round || rel.abs() < self.half_lon - self.dlon) && (down || lat > self.lat0 + self.dlat) && (up || lat < self.lat0 + (self.ny as f64 - 1.0) * self.dlat)
    }

    fn grid(&self, lon: f64, lat: f64) -> (f64, f64) {
        let rel = wrap180(lon - self.lon_c);
        ((rel + self.half_lon) / self.dlon - 0.5, (lat - self.lat0) / self.dlat - 0.5)
    }

    fn at(&self, plane: usize, x: i64, y: i64) -> f32 {
        let xx = if self.full { x.rem_euclid(self.nx as i64) } else { x.clamp(0, self.nx as i64 - 1) } as usize;
        let yy = y.clamp(0, self.ny as i64 - 1) as usize;
        self.planes[plane][yy * self.nx + xx]
    }

    /// Bilinear sample; NaN where the raster has no data.
    pub fn sample(&self, plane: usize, lon: f64, lat: f64) -> f32 {
        let (gx, gy) = self.grid(lon, lat);
        let (x0, y0) = (gx.floor(), gy.floor());
        let (fx, fy) = ((gx - x0) as f32, (gy - y0) as f32);
        let (x0, y0) = (x0 as i64, y0 as i64);
        let (a, b, c, d) = (self.at(plane, x0, y0), self.at(plane, x0 + 1, y0), self.at(plane, x0, y0 + 1), self.at(plane, x0 + 1, y0 + 1));
        lerp(lerp(a, b, fx), lerp(c, d, fx), fy)
    }

    /// Steepness |grad z| (rise over run) of a plane: central differences at the four surrounding grid nodes, blended
    /// bilinearly so the result is continuous across cell boundaries.
    pub fn slope(&self, plane: usize, lon: f64, lat: f64) -> f32 {
        let (gx, gy) = self.grid(lon, lat);
        let (fx, fy) = (gx.floor(), gy.floor());
        let (tx, ty) = ((gx - fx) as f32, (gy - fy) as f32);
        let (x0, y0) = (fx as i64, fy as i64);
        let cell_h = (self.dlat * M_PER_DEG) as f32;
        let node = |x: i64, y: i64| -> f32 {
            let lat_here = self.lat0 + (y as f64 + 0.5) * self.dlat;
            let cell_w = (self.dlon * M_PER_DEG * (lat_here * DEG).cos().abs().max(0.02)) as f32;
            let dzdx = (self.at(plane, x + 1, y) - self.at(plane, x - 1, y)) / (2.0 * cell_w);
            let dzdy = (self.at(plane, x, y + 1) - self.at(plane, x, y - 1)) / (2.0 * cell_h);
            dzdx.hypot(dzdy)
        };
        lerp(lerp(node(x0, y0), node(x0 + 1, y0), tx), lerp(node(x0, y0 + 1), node(x0 + 1, y0 + 1), tx), ty)
    }

    /// Catmull-Rom bicubic sample (smooth elevation from coarse posts).
    pub fn sample_cubic(&self, plane: usize, lon: f64, lat: f64) -> f32 {
        let (gx, gy) = self.grid(lon, lat);
        let (x0, y0) = (gx.floor(), gy.floor());
        let (tx, ty) = ((gx - x0) as f32, (gy - y0) as f32);
        let (x0, y0) = (x0 as i64, y0 as i64);
        let wx = cubic_weights(tx);
        let wy = cubic_weights(ty);
        let mut acc = 0.0;
        for (j, wyj) in wy.iter().enumerate() {
            let mut row = 0.0;
            for (i, wxi) in wx.iter().enumerate() {
                row += wxi * self.at(plane, x0 - 1 + i as i64, y0 - 1 + j as i64);
            }
            acc += row * wyj;
        }
        acc
    }

    /// Fills holes (NaN) from their neighbours so bilinear sampling never sees them.
    fn fill_holes(&mut self) {
        for p in 0..self.planes.len() {
            let (nx, ny) = (self.nx, self.ny);
            let mean = {
                let (mut s, mut n) = (0.0f64, 0usize);
                for v in self.planes[p].iter().filter(|v| !v.is_nan()) {
                    s += *v as f64;
                    n += 1;
                }
                if n == 0 {
                    0.0
                } else {
                    (s / n as f64) as f32
                }
            };
            let plane = &mut self.planes[p];
            for _ in 0..8 {
                if !plane.iter().any(|v| v.is_nan()) {
                    break;
                }
                let src = plane.clone();
                for y in 0..ny {
                    for x in 0..nx {
                        if !src[y * nx + x].is_nan() {
                            continue;
                        }
                        let (mut s, mut n) = (0.0f32, 0u32);
                        for (dx, dy) in [(-1i64, 0i64), (1, 0), (0, -1), (0, 1)] {
                            let (xx, yy) = (x as i64 + dx, y as i64 + dy);
                            if xx >= 0 && yy >= 0 && (xx as usize) < nx && (yy as usize) < ny {
                                let v = src[yy as usize * nx + xx as usize];
                                if !v.is_nan() {
                                    s += v;
                                    n += 1;
                                }
                            }
                        }
                        if n > 0 {
                            plane[y * nx + x] = s / n as f32;
                        }
                    }
                }
            }
            for v in plane.iter_mut().filter(|v| v.is_nan()) {
                *v = mean;
            }
        }
    }
}

fn cubic_weights(t: f32) -> [f32; 4] {
    let (t2, t3) = (t * t, t * t * t);
    [-0.5 * t3 + t2 - 0.5 * t, 1.5 * t3 - 2.5 * t2 + 1.0, -1.5 * t3 + 2.0 * t2 + 0.5 * t, 0.5 * t3 - 0.5 * t2]
}

/// Near (fine) and far (coarse) windows of every global raster that is present.
pub struct Region {
    pub lon: f64,
    pub lat: f64,
    pub dem_near: Layer,
    pub dem_far: Layer,
    pub rgb_near: Option<Layer>,
    pub rgb_far: Option<Layer>,
    pub night_near: Option<Layer>,
    pub night_far: Option<Layer>,
    pub day_near: Option<Layer>,
    pub day_far: Option<Layer>,
}

type LayerJob<'s> = std::thread::ScopedJoinHandle<'s, io::Result<Option<Layer>>>;

fn spawn_pair<'s, 'e>(s: &'s std::thread::Scope<'s, 'e>, r: Option<&'e GeoRaster>, lon: f64, lat: f64) -> (LayerJob<'s>, LayerJob<'s>) {
    let near = s.spawn(move || r.map(|r| Layer::load(r, lon, lat, NEAR_HALF_M, 0.0)).transpose());
    let far = s.spawn(move || r.map(|r| Layer::load(r, lon, lat, FAR_HALF_M, FAR_RES_M)).transpose());
    (near, far)
}

pub const NEAR_HALF_M: f64 = 60_000.0;
pub const FAR_HALF_M: f64 = 420_000.0;
pub const FAR_RES_M: f64 = 800.0;
/// The dark blot of the colour mosaic at the north pole.
const POLE_BLOT_M: f64 = 6_000.0;
/// Within this distance of a pole the relief of the elevation model fades out towards the pole (see `taper_pole_relief`).
const POLE_TAPER_M: f64 = 10_000.0;
/// The ground this close to a pole is as high as the ground just outside it.
const POLE_FLAT_M: f64 = 800.0;

impl Region {
    pub fn load(geo: &Geo, lon: f64, lat: f64) -> io::Result<Region> {
        let dem = geo.dem.as_ref().ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "elevation model (DEM) is missing"))?;
        type Pair = (Option<Layer>, Option<Layer>);
        // every raster and both window sizes load on their own thread
        let (dem_pair, rgb, night, day): (Pair, Pair, Pair, Pair) = std::thread::scope(|s| {
            let handles = [spawn_pair(s, Some(dem), lon, lat), spawn_pair(s, geo.mdim.as_ref(), lon, lat), spawn_pair(s, geo.themis_night.as_ref(), lon, lat), spawn_pair(s, geo.themis_day.as_ref(), lon, lat)];
            let mut out: Vec<Pair> = Vec::new();
            for (n, f) in handles {
                let n = n.join().map_err(|_| io::Error::other("terrain loader thread panicked")).and_then(|r| r);
                let f = f.join().map_err(|_| io::Error::other("terrain loader thread panicked")).and_then(|r| r);
                out.push((n.map_err(|e| eprintln!("note: raster window failed: {}", e)).unwrap_or(None), f.map_err(|e| eprintln!("note: raster window failed: {}", e)).unwrap_or(None)));
            }
            let mut it = out.into_iter();
            (it.next().unwrap(), it.next().unwrap(), it.next().unwrap(), it.next().unwrap())
        });
        let (Some(mut dem_near), Some(mut dem_far)) = dem_pair else {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "elevation window could not be read"));
        };
        dem_near.fill_holes();
        dem_far.fill_holes();
        dem_near.taper_pole_relief(POLE_TAPER_M, POLE_FLAT_M);
        dem_far.taper_pole_relief(POLE_TAPER_M, POLE_FLAT_M);
        let (mut rgb_near, mut rgb_far) = rgb;
        let (night_near, night_far) = night;
        let (day_near, day_far) = day;
        // the infrared mosaics keep their holes (the night one ends at 60 degrees of latitude): what is made up there
        // would depend on the window, and a map or a thermal model must be able to tell that there is no data
        for l in [&mut rgb_near, &mut rgb_far].into_iter().flatten() {
            l.fill_holes();
            l.mend_pole_blot(POLE_BLOT_M);
        }
        Ok(Region { lon, lat, dem_near, dem_far, rgb_near, rgb_far, night_near, night_far, day_near, day_far })
    }

    /// Elevation (m) from the finest window that covers the point.
    pub fn elevation(&self, lon: f64, lat: f64) -> f32 {
        if self.dem_near.contains(lon, lat) {
            self.dem_near.sample_cubic(0, lon, lat)
        } else {
            self.dem_far.sample_cubic(0, lon, lat)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn geo() -> Option<Geo> {
        let data = std::env::var("MARS_DATA").unwrap_or_else(|_| "data".into());
        let g = Geo::open(Path::new(&data));
        if g.dem.is_none() || g.mdim.is_none() {
            eprintln!("SKIP region test: no DEM/MDIM in {}", data);
            return None;
        }
        Some(g)
    }

    #[test]
    fn region_around_gale_matches_known_elevations() {
        let Some(g) = geo() else { return };
        let t0 = std::time::Instant::now();
        let r = Region::load(&g, 137.4417, -4.5895).unwrap();
        eprintln!("region load {:.2} s, near {}x{}, far {}x{}", t0.elapsed().as_secs_f64(), r.dem_near.nx, r.dem_near.ny, r.dem_far.nx, r.dem_far.ny);
        let landing = r.elevation(137.4417, -4.5895);
        assert!((-4800.0..-4200.0).contains(&landing), "Bradbury landing {} m", landing);
        let peak = r.elevation(137.85, -5.08);
        assert!(peak > landing + 500.0, "Mount Sharp rises above the landing site: {} vs {}", peak, landing);
        // the coarse window agrees with the fine one at its centre
        let far = r.dem_far.sample_cubic(0, 137.4417, -4.5895);
        assert!((far - landing).abs() < 300.0, "far {} near {}", far, landing);
        let rgb = r.rgb_near.as_ref().unwrap();
        let red = rgb.sample(0, 137.4417, -4.5895);
        assert!(red > 20.0 && red < 255.0, "{}", red);
    }

    const DEM: usize = 0;
    const COLOUR: usize = 1;
    const DAY: usize = 2;
    const NIGHT: usize = 3;

    /// The largest difference between what two regions hold at the places around (lon, lat) that both of them cover
    /// (a value that only one of them has counts as a difference; where neither has one nothing is compared), and the
    /// number of comparisons made: for each raster (elevation, colour, day, night) one count for the fine windows
    /// (index 2 * raster) and one for the coarse ones (2 * raster + 1).
    fn windows_differ(a: &Region, b: &Region, lon: f64, lat: f64) -> (f32, [usize; 8]) {
        let (mut worst, mut n) = (0.0f32, [0usize; 8]);
        let mut diff = |kind: usize, x: f32, y: f32| {
            if x.is_nan() && y.is_nan() {
                return;
            }
            worst = worst.max(if (x - y).is_nan() { f32::INFINITY } else { (x - y).abs() });
            n[kind] += 1;
        };
        for i in 0..30 {
            for j in 0..30 {
                let (lo, la) = (lon - 0.04 + i as f64 * 0.0028, lat - 0.04 + j as f64 * 0.0028);
                let both = |x: &Layer, y: &Layer| x.contains(lo, la) && y.contains(lo, la);
                if both(&a.dem_near, &b.dem_near) {
                    diff(2 * DEM, a.dem_near.sample_cubic(0, lo, la), b.dem_near.sample_cubic(0, lo, la));
                    diff(2 * DEM, a.dem_near.slope(0, lo, la) * 1000.0, b.dem_near.slope(0, lo, la) * 1000.0);
                }
                if both(&a.dem_far, &b.dem_far) {
                    diff(2 * DEM + 1, a.dem_far.sample_cubic(0, lo, la), b.dem_far.sample_cubic(0, lo, la));
                }
                for (kind, x, y) in [
                    (2 * COLOUR, &a.rgb_near, &b.rgb_near),
                    (2 * NIGHT, &a.night_near, &b.night_near),
                    (2 * DAY, &a.day_near, &b.day_near),
                    (2 * COLOUR + 1, &a.rgb_far, &b.rgb_far),
                    (2 * NIGHT + 1, &a.night_far, &b.night_far),
                    (2 * DAY + 1, &a.day_far, &b.day_far),
                ] {
                    if let (Some(x), Some(y)) = (x, y) {
                        if both(x, y) {
                            diff(kind, x.sample(0, lo, la), y.sample(0, lo, la));
                        }
                    }
                }
            }
        }
        (worst, n)
    }

    /// Every raster that is there and has data at the latitude (the night mosaic ends at 60 degrees) was compared, in
    /// its coarse windows and, when the windows lie close enough for that, in its fine ones.
    fn assert_every_raster_was_compared(g: &Geo, n: [usize; 8], lat: f64, fine_too: bool) {
        let mut rasters = vec![DEM, COLOUR];
        if g.themis_day.is_some() {
            rasters.push(DAY);
        }
        if g.themis_night.is_some() && lat.abs() < 59.0 {
            rasters.push(NIGHT);
        }
        for r in rasters {
            let enough = n[2 * r + 1] > 100 && (!fine_too || n[2 * r] > 100);
            assert!(enough, "compared {:?} (elevation, colour, day, night; fine and coarse windows each)", n);
        }
    }

    #[test]
    fn a_window_holds_the_same_values_wherever_it_is_centred() {
        let Some(g) = geo() else { return };
        let (lon, lat) = (137.4417, -4.5895);
        let a = Region::load(&g, lon, lat).unwrap();
        let cos = (lat * DEG).cos();
        // 20 km east and 9 km north, and (a different latitude band's worth of) 70 km away to the south west
        for (de, dn) in [(20_000.0, 9_000.0), (-7_000.0, 3_000.0), (-30_000.0, -26_000.0)] {
            let b = Region::load(&g, lon + de / (M_PER_DEG * cos), lat + dn / M_PER_DEG).unwrap();
            let (worst, n) = windows_differ(&a, &b, lon, lat);
            assert!(n.iter().sum::<usize>() > 5000, "{:?} comparisons", n);
            assert_every_raster_was_compared(&g, n, lat, true);
            assert!(worst < 0.02, "windows {} m east and {} m north apart differ by {}", de, dn, worst);
        }
    }

    #[test]
    fn windows_that_run_through_the_seams_of_the_rasters_hold_the_same_values() {
        let Some(g) = geo() else { return };
        // the elevation model and the colour mosaic end at 180 degrees, the THEMIS mosaics at 0
        for (lon, lat) in [(-179.32, 9.97), (179.99, -20.0), (0.0, -10.0), (0.01, 30.0)] {
            let a = Region::load(&g, lon, lat).unwrap();
            let cos = (lat * DEG).cos();
            for (de, dn) in [(25_000.0, 3_000.0), (-31_000.0, -8_000.0)] {
                let b = Region::load(&g, lon + de / (M_PER_DEG * cos), lat + dn / M_PER_DEG).unwrap();
                let (worst, n) = windows_differ(&a, &b, lon, lat);
                assert!(n.iter().sum::<usize>() > 5000, "{:?} comparisons", n);
                assert_every_raster_was_compared(&g, n, lat, true);
                assert!(worst < 0.02, "windows at {} {}, {} m east and {} m north apart, differ by {}", lon, lat, de, dn, worst);
            }
        }
    }

    #[test]
    fn a_coarse_window_that_runs_through_a_seam_agrees_with_one_that_does_not() {
        let Some(g) = geo() else { return };
        // (centre that runs through the seam, centre that does not, a place both windows cover east of the seam, latitude
        // of the centres); the last two are no seam but places where, at these cell sizes, the centre of a pixel falls
        // on the edge of a cell
        let cases = [
            ((-179.0, -169.0), (-174.5, 9.97), 9.97),
            ((0.0, 8.0), (4.0, -10.0), -10.0),
            ((179.5, -169.0), (-176.0, 30.0), 30.0),
            ((-93.0, -91.5), (-90.03, 78.0), 78.0),
            ((-115.0, -112.0), (-90.03, 81.27), 78.0),
        ];
        for ((lon_a, lon_b), (lon, lat), centre_lat) in cases {
            let a = Region::load(&g, lon_a, centre_lat).unwrap();
            let b = Region::load(&g, lon_b, centre_lat).unwrap();
            let (worst, n) = windows_differ(&a, &b, lon, lat);
            assert!(n.iter().sum::<usize>() > 1000, "{:?} comparisons", n);
            assert_every_raster_was_compared(&g, n, lat, false);
            assert!(worst < 0.02, "windows centred at {} and {} differ by {} around {} {}", lon_a, lon_b, worst, lon, lat);
        }
    }

    #[test]
    fn windows_agree_on_the_edge_of_the_night_mosaic_and_make_up_nothing_beyond_it() {
        let Some(g) = geo() else { return };
        if g.themis_night.is_none() {
            eprintln!("SKIP region test: no night-time infrared mosaic");
            return;
        }
        // the mosaic ends at 60 degrees of latitude: one window holds a part of it, the other none in its fine part (both
        // are centred in the same band of latitude, which has one size of coarse cells)
        let (a, b) = (Region::load(&g, -100.0, 61.0).unwrap(), Region::load(&g, -99.6, 66.0).unwrap());
        for (lat, has_data) in [(60.0, true), (61.5, false)] {
            let (worst, n) = windows_differ(&a, &b, -99.8, lat);
            assert!(worst < 0.02, "windows differ by {} around latitude {}", worst, lat);
            assert_eq!(n[2 * NIGHT + 1] > 100, has_data, "compared {:?} (elevation, colour, day, night; fine and coarse windows each) around latitude {}", n, lat);
        }
        for (layer, lon, lat) in [(&a.night_far, -99.8, 63.0), (&b.night_far, -99.8, 63.0), (&a.night_near, -100.0, 61.0), (&b.night_near, -99.6, 66.0)] {
            let v = layer.as_ref().unwrap().sample(0, lon, lat);
            assert!(v.is_nan(), "{} made up at {} beyond the mosaic", v, lat);
        }
        // and where it has data it is not touched
        assert!(a.night_far.as_ref().unwrap().sample(0, -99.8, 57.0).is_finite());
    }

    #[test]
    fn coarse_windows_keep_their_cells_in_step_across_the_seam_of_a_raster() {
        // 1001 columns: not a multiple of the 4 columns a cell spans, and they do not quite add up to 360 degrees
        let noise = |c: usize, r: usize| (((c as u64 * 2_654_435_761) ^ (r as u64 * 40_503)) % 997) as i16;
        let (path, _) = crate::geo::tests::synthetic_raster_with(1001, 501, 0.3594, (-180.0, 90.0), noise);
        let r = GeoRaster::open(&path, 0.0).unwrap();
        assert!(r.wraps());
        // two windows that run through the seam and one that does not; cells of 85 km, the pixels are 21 km
        let load = |lon: f64| Layer::load(&r, lon, 0.0, 1_000_000.0, 85_000.0).unwrap();
        let windows = [load(179.0), load(183.0), load(-150.0)];
        let mut compared = 0;
        for (i, a) in windows.iter().enumerate() {
            for b in &windows[i + 1..] {
                for k in 0..400 {
                    let (lon, lat) = (-180.0 + k as f64 * 0.9, -4.0 + (k % 7) as f64);
                    if a.contains(lon, lat) && b.contains(lon, lat) {
                        let (x, y) = (a.sample(0, lon, lat), b.sample(0, lon, lat));
                        assert!((x - y).abs() < 0.01, "at {}: {} against {}", lon, x, y);
                        compared += 1;
                    }
                }
            }
        }
        assert!(compared > 30, "{} places compared", compared);
        std::fs::remove_file(path).ok();
    }

    #[test]
    fn a_pixel_on_the_edge_of_a_cell_goes_to_the_same_cell_whatever_window_holds_it() {
        // 769 columns, 7 to a cell: 110 cells round the globe, an even number while the width is odd, so the centre of
        // the middle column (longitude 0) lies exactly on the edge between two cells; which cell takes it must not
        // depend on rounding errors of where the window starts
        let noise = |c: usize, r: usize| (((c as u64 * 2_654_435_761) ^ (r as u64 * 40_503)) % 997) as i16;
        let (path, _) = crate::geo::tests::synthetic_raster_with(769, 385, 0.4682, (-180.0, 90.0), noise);
        let r = GeoRaster::open(&path, 0.0).unwrap();
        assert!(r.wraps());
        let load = |lon: f64| Layer::load(&r, lon, 0.0, 1_500_000.0, 194_000.0).unwrap();
        let reference = load(0.0);
        let mut compared = 0;
        for k in -40..=40 {
            let w = load(k as f64 * 0.5);
            for j in -6..=6 {
                let lon = j as f64 * 0.5;
                if reference.contains(lon, 0.0) && w.contains(lon, 0.0) {
                    let (a, b) = (reference.sample(0, lon, 0.0), w.sample(0, lon, 0.0));
                    assert!((a - b).abs() < 0.01, "window at {} holds {} at {}, the one at 0 holds {}", k as f64 * 0.5, b, lon, a);
                    compared += 1;
                }
            }
        }
        assert!(compared > 800, "{} places compared", compared);
        std::fs::remove_file(path).ok();
    }

    #[test]
    #[ignore]
    fn print_raw_rings_at_the_pole() {
        let Some(g) = geo() else { return };
        for (lon, lat, pole) in [(0.0, 90.0, 90.0), (120.0, -90.0, -90.0)] {
            let r = Region::load(&g, lon, lat).unwrap();
            println!("pole {}: near {}x{} far {}x{}", pole, r.dem_near.nx, r.dem_near.ny, r.dem_far.nx, r.dem_far.ny);
            for d in [0.0, 60.0, 150.0, 400.0, 1000.0, 3000.0, 10_000.0, 30_000.0] {
                let ring: Vec<f32> = (0..24)
                    .map(|k| {
                        let (lo, la) = destination(0.0, pole, k as f64 * 15.0, d);
                        r.elevation(lo, la)
                    })
                    .collect();
                let mean = ring.iter().sum::<f32>() / 24.0;
                println!("{:>7} m mean {:8.1}: {}", d, mean, ring.iter().map(|v| format!("{:+.0}", v - mean)).collect::<Vec<_>>().join(" "));
            }
        }
    }

    #[test]
    fn polar_and_antimeridian_regions_load() {
        let Some(g) = geo() else { return };
        for (lon, lat) in [(179.9, 10.0), (-179.95, -30.0), (10.0, 84.0), (0.0, -86.0), (0.0, 90.0), (45.0, -90.0), (-170.0, 89.5), (30.0, -88.7)] {
            let r = Region::load(&g, lon, lat).unwrap();
            let e = r.elevation(lon, lat);
            assert!(e.is_finite() && e.abs() < 25_000.0, "{} {}: {}", lon, lat, e);
            assert!(r.dem_near.contains(lon, lat) && r.dem_far.contains(lon, lat));
            assert!(r.dem_far.nx < 6000 && r.dem_far.ny < 3000, "far window {}x{}", r.dem_far.nx, r.dem_far.ny);
        }
    }

    /// Around a pole the ground is a function of the distance and the direction from the pole, not of a longitude
    /// that all the directions share there: no walls where the window ends, no seam, no spike at the pole.
    #[test]
    fn the_poles_have_smooth_ground_in_every_direction() {
        let Some(g) = geo() else { return };
        for (lon, lat, pole) in [(0.0, 90.0, 90.0), (0.0, 89.2, 90.0), (120.0, -90.0, -90.0), (-60.0, -88.9, -90.0)] {
            let r = Region::load(&g, lon, lat).unwrap();
            let sign = if pole > 0.0 { 1.0 } else { -1.0 };
            let at = |d_m: f64, dir_deg: f64| {
                // on the circle of d_m metres round the pole, in the direction dir from the meridian 0
                let (lo, la) = destination(0.0, pole, dir_deg, d_m);
                let e = r.elevation(lo, la);
                assert!(r.dem_near.contains(lo, la) || d_m > 55_000.0, "{} m {} deg is outside the near window", d_m, dir_deg);
                e
            };
            let centre = at(0.0, 0.0);
            for d in [0.0, 80.0, 400.0, 3000.0, 20_000.0, 50_000.0] {
                let ring: Vec<f32> = (0..72).map(|k| at(d, k as f64 * 5.0)).collect();
                // neighbours 5 degrees apart (a few km at most on these rings) never differ by a wall of hundreds of metres
                let steps = (0..72).map(|k| (ring[k] - ring[(k + 1) % 72]).abs()).fold(0.0, f32::max);
                assert!(steps < 60.0 + d as f32 * 0.02, "pole {} ring {} m: neighbouring directions differ by {} m", sign, d, steps);
                if d < 1000.0 {
                    let spread = ring.iter().fold(0.0f32, |m, h| m.max((h - centre).abs()));
                    assert!(spread < 15.0 + d as f32 * 0.05, "pole {} ring {} m: {} m from the pole's {}", sign, d, spread, centre);
                }
            }
        }
    }

    /// The colours at the pole are those of the ice around, not a dark blot.
    #[test]
    fn the_pole_has_no_dark_blot() {
        let Some(g) = geo() else { return };
        let r = Region::load(&g, 0.0, 90.0).unwrap();
        let rgb = r.rgb_near.as_ref().unwrap();
        let lum = |d_m: f64, dir: f64| {
            let (lo, la) = destination(0.0, 90.0, dir, d_m);
            (rgb.sample(0, lo, la) + rgb.sample(1, lo, la) + rgb.sample(2, lo, la)) / 3.0
        };
        let (pole, outside) = ((0..8).map(|k| lum(500.0, k as f64 * 45.0)).sum::<f32>() / 8.0, (0..8).map(|k| lum(12_000.0, k as f64 * 45.0)).sum::<f32>() / 8.0);
        assert!(pole > outside * 0.85, "the pole is {} against {} around it", pole, outside);
    }
}
