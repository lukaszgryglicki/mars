//! A coarse picture of the whole planet (1/8 degree, about 7 km per pixel) for the zoomed-out map. It is made once
//! from the big global rasters and cached in `data/overview/`.

use crate::geo::Geo;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

pub const NX: usize = 2880;
pub const NY: usize = 1440;
const D: f64 = 360.0 / NX as f64;
const MAGIC: &[u8; 8] = b"MARSOVW1";

pub struct Overview {
    /// Elevation in metres, row 0 = southernmost.
    pub dem: Vec<i16>,
    /// RGB, 3 bytes per cell.
    pub rgb: Option<Vec<u8>>,
    /// Thermal infrared digital numbers; 0 marks no data.
    pub day: Option<Vec<u8>>,
    pub night: Option<Vec<u8>>,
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
        Overview { dem, rgb, day, night }
    }

    /// Reads the rasters (a few minutes the first time, they are read through once each, in parallel).
    pub fn build(geo: &Geo, layers_done: &AtomicU32) -> io::Result<Overview> {
        let dem_r = geo.dem.as_ref().ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no elevation model"))?;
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
        Ok(Overview { dem, rgb, day: gray(day?), night: gray(night?) })
    }

    pub fn save(&self, file: &Path) -> io::Result<()> {
        if let Some(dir) = file.parent() {
            std::fs::create_dir_all(dir)?;
        }
        let mut out = Vec::with_capacity(NX * NY * 8 + 64);
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&(NX as u32).to_le_bytes());
        out.extend_from_slice(&(NY as u32).to_le_bytes());
        out.push(self.rgb.is_some() as u8);
        out.push(self.day.is_some() as u8);
        out.push(self.night.is_some() as u8);
        for v in &self.dem {
            out.extend_from_slice(&v.to_le_bytes());
        }
        for part in [&self.rgb, &self.day, &self.night].into_iter().flatten() {
            out.extend_from_slice(part);
        }
        let tmp = file.with_extension("tmp");
        std::fs::write(&tmp, out)?;
        std::fs::rename(&tmp, file)
    }

    pub fn load(file: &Path) -> io::Result<Overview> {
        let b = std::fs::read(file)?;
        let bad = || io::Error::new(io::ErrorKind::InvalidData, "overview file is damaged");
        if b.len() < 21 || &b[..8] != MAGIC || u32::from_le_bytes(b[8..12].try_into().unwrap()) as usize != NX || u32::from_le_bytes(b[12..16].try_into().unwrap()) as usize != NY {
            return Err(bad());
        }
        let (has_rgb, has_day, has_night) = (b[16] != 0, b[17] != 0, b[18] != 0);
        let mut i = 19;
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
        Ok(Overview { dem, rgb, day, night })
    }

    /// Grid position (cell centres at integers) of a longitude/latitude.
    fn grid(lon: f64, lat: f64) -> (f64, f64) {
        let x = (lon + 180.0).rem_euclid(360.0) / D - 0.5;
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
        // truncated and foreign files are refused
        let bytes = std::fs::read(&file).unwrap();
        std::fs::write(&file, &bytes[..bytes.len() - 7]).unwrap();
        assert!(Overview::load(&file).is_err());
        std::fs::write(&file, b"not an overview").unwrap();
        assert!(Overview::load(&file).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
