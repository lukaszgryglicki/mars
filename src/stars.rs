//! Star catalogue (AT-HYG) and Milky Way map, converted once into compact local caches, plus sky look-ups.
//!
//! * `data/sky/stars.bin`        - every star up to magnitude 10 (16 bytes each, sorted brightest first);
//! * `data/sky/milkyway_4k.png`  - the NASA SVS Deep Star Map (celestial coordinates, RA 0h in the centre,
//!   RA increasing to the left, north up) reduced to 4096 x 2048 and gamma encoded.

use crate::util::*;
use std::borrow::Cow;
use std::fs;
use std::io::{self, BufRead, BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};

pub const CATALOG_CSV: &str = "sky/athyg_40.csv.gz";
pub const MILKYWAY_EXR: &str = "sky/milkyway_2020_16k.exr";
pub const STARS_FILE: &str = "sky/stars.bin";
pub const MILKYWAY_FILE: &str = "sky/milkyway_4k.png";
pub const MAG_LIMIT: f32 = 10.0;
const MAGIC: &[u8; 4] = b"MSTR";

fn bad(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.to_string())
}

#[derive(Clone, Copy, Debug)]
pub struct Star {
    /// Unit vector in the ICRF.
    pub dir: [f32; 3],
    pub mag: f32,
    pub rgb: [f32; 3],
}

/// Approximate display colour of a star from its B-V colour index (desaturated, as the eye sees it).
pub fn bv_to_rgb(bv: f32) -> [f32; 3] {
    let bv = bv.clamp(-0.4, 2.0) as f64;
    let t = 4600.0 * (1.0 / (0.92 * bv + 1.7) + 1.0 / (0.92 * bv + 0.62));
    let k = (t / 100.0).clamp(10.0, 400.0);
    let r = if k <= 66.0 { 255.0 } else { 329.698_727_446 * (k - 60.0).powf(-0.133_204_759_2) };
    let g = if k <= 66.0 { 99.470_802_586_1 * k.ln() - 161.119_568_166_1 } else { 288.122_169_528_3 * (k - 60.0).powf(-0.075_514_849_2) };
    let b = if k >= 66.0 {
        255.0
    } else if k <= 19.0 {
        0.0
    } else {
        138.517_731_223_1 * (k - 10.0).ln() - 305.044_792_730_7
    };
    let c = [(r / 255.0).clamp(0.0, 1.0), (g / 255.0).clamp(0.0, 1.0), (b / 255.0).clamp(0.0, 1.0)];
    [0.35 + 0.65 * c[0] as f32, 0.35 + 0.65 * c[1] as f32, 0.35 + 0.65 * c[2] as f32]
}

fn csv_fields(line: &str) -> Vec<Cow<'_, str>> {
    if !line.contains('"') {
        return line.split(',').map(Cow::Borrowed).collect();
    }
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                cur.push('"');
                chars.next();
            }
            '"' => quoted = !quoted,
            ',' if !quoted => out.push(Cow::Owned(std::mem::take(&mut cur))),
            _ => cur.push(c),
        }
    }
    out.push(Cow::Owned(cur));
    out
}

/// Read the AT-HYG csv (optionally gzip compressed) and write the compact star cache.
pub fn build_star_cache(csv: &Path, out: &Path) -> io::Result<usize> {
    let file = fs::File::open(csv)?;
    let reader: Box<dyn BufRead> = if csv.extension().map(|e| e == "gz").unwrap_or(false) {
        Box::new(BufReader::with_capacity(1 << 20, flate2::read::GzDecoder::new(file)))
    } else {
        Box::new(BufReader::with_capacity(1 << 20, file))
    };
    let mut lines = reader.lines();
    let header = lines.next().ok_or_else(|| bad("empty catalogue"))??;
    let cols = csv_fields(&header);
    let find = |name: &str| cols.iter().position(|c| c.trim() == name).ok_or_else(|| bad("missing catalogue column"));
    let (i_ra, i_dec, i_mag, i_ci) = (find("ra")?, find("dec")?, find("mag")?, find("ci")?);
    let mut stars: Vec<[f32; 4]> = Vec::with_capacity(400_000);
    for line in lines {
        let line = line?;
        let f = csv_fields(&line);
        let get = |i: usize| f.get(i).and_then(|s| s.trim().parse::<f32>().ok());
        let (Some(ra_h), Some(dec), Some(mag)) = (get(i_ra), get(i_dec), get(i_mag)) else { continue };
        // the Sun is listed as a star at the origin
        if mag > MAG_LIMIT || mag < -5.0 {
            continue;
        }
        let bv = get(i_ci).unwrap_or(0.65);
        stars.push([ra_h * 15.0 * DEG as f32, dec * DEG as f32, mag, bv]);
    }
    stars.sort_by(|a, b| a[2].partial_cmp(&b[2]).unwrap_or(std::cmp::Ordering::Equal));
    let tmp = out.with_extension("tmp");
    {
        let mut w = BufWriter::new(fs::File::create(&tmp)?);
        w.write_all(MAGIC)?;
        w.write_all(&1u32.to_le_bytes())?;
        w.write_all(&(stars.len() as u32).to_le_bytes())?;
        for s in &stars {
            for v in s {
                w.write_all(&v.to_le_bytes())?;
            }
        }
        w.flush()?;
    }
    fs::rename(tmp, out)?;
    Ok(stars.len())
}

pub struct StarCatalog {
    /// Brightest first.
    pub stars: Vec<Star>,
    /// What K finds beyond the solar system: the brightest stars with a name, then the galaxies, nebulae and clusters
    /// (`Named::deep`), each brightest first.
    pub named: Vec<Named>,
}

pub const NGC_CSV: &str = "sky/openngc_NGC.csv";
/// The stars with a proper name of the catalogue (name, right ascension in hours, declination, magnitude, colour index), made
/// from it once as the star cache is.
pub const NAMES_FILE: &str = "sky/star_names.tsv";
/// The named stars that K turns to: as bright as this or brighter (some 150 of them).
pub const NAMED_MAG_LIMIT: f32 = 3.0;
/// The galaxies that K turns to, besides every Messier object and every one with a common name; and the nebulae and clusters.
const DEEP_GALAXY_MAG: f32 = 10.0;
const DEEP_OTHER_MAG: f32 = 6.0;

/// What a deep-sky object is: it decides its colour.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeepKind {
    Galaxy,
    OpenCluster,
    GlobularCluster,
    Nebula,
    ReflectionNebula,
    PlanetaryNebula,
}

impl DeepKind {
    fn of(code: &str) -> Option<DeepKind> {
        Some(match code {
            "G" | "GPair" | "GTrpl" | "GGroup" => DeepKind::Galaxy,
            "OCl" | "*Ass" => DeepKind::OpenCluster,
            "GCl" => DeepKind::GlobularCluster,
            "Neb" | "EmN" | "HII" | "Cl+N" | "SNR" => DeepKind::Nebula,
            "RfN" => DeepKind::ReflectionNebula,
            "PN" => DeepKind::PlanetaryNebula,
            _ => return None,
        })
    }

    /// The colour of its light (the mean of 1 in luminance is made by the drawing): the old stars of a galaxy or a globular
    /// cluster yellowish, young clusters and reflection nebulae blue, the hydrogen of a nebula red, the oxygen of a planetary
    /// nebula green-blue.
    pub fn rgb(self) -> [f32; 3] {
        match self {
            DeepKind::Galaxy => [1.0, 0.90, 0.76],
            DeepKind::GlobularCluster => [1.0, 0.94, 0.82],
            DeepKind::OpenCluster => [0.82, 0.90, 1.0],
            DeepKind::Nebula => [1.0, 0.52, 0.62],
            DeepKind::ReflectionNebula => [0.62, 0.74, 1.0],
            DeepKind::PlanetaryNebula => [0.55, 1.0, 0.88],
        }
    }
}

/// A star with a name, or a galaxy, nebula or cluster with its extent on the sky (the axes of its ellipse in degrees, the
/// position angle of the long one from north through east).
#[derive(Clone, Debug, PartialEq)]
pub struct Named {
    pub name: &'static str,
    /// Unit vector in the ICRF.
    pub dir: [f64; 3],
    pub mag: f32,
    pub rgb: [f32; 3],
    pub deep: Option<DeepKind>,
    pub major_deg: f32,
    pub minor_deg: f32,
    pub pa_deg: f32,
}

fn unit_radec(ra_deg: f64, dec_deg: f64) -> [f64; 3] {
    let (sd, cd) = (dec_deg * DEG).sin_cos();
    let (sr, cr) = (ra_deg * DEG).sin_cos();
    [cd * cr, cd * sr, sd]
}

/// The names of the sky are made once and kept for the life of the program (a few hundred short strings).
fn intern(s: &str) -> &'static str {
    static NAMES: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<&'static str>>> = std::sync::OnceLock::new();
    let mut set = NAMES.get_or_init(Default::default).lock().unwrap_or_else(|e| e.into_inner());
    if let Some(&n) = set.get(s) {
        return n;
    }
    let n: &'static str = Box::leak(s.to_string().into_boxed_str());
    set.insert(n);
    n
}

fn open_lines(path: &Path) -> io::Result<Box<dyn BufRead>> {
    let file = fs::File::open(path)?;
    Ok(if path.extension().is_some_and(|e| e == "gz") {
        Box::new(BufReader::with_capacity(1 << 20, flate2::read::GzDecoder::new(file)))
    } else {
        Box::new(BufReader::with_capacity(1 << 20, file))
    })
}

/// Writes the stars of the catalogue that have a proper name to `out` (see `NAMES_FILE`); the number written.
pub fn build_star_names(csv: &Path, out: &Path) -> io::Result<usize> {
    let mut lines = open_lines(csv)?.lines();
    let header = lines.next().ok_or_else(|| bad("empty catalogue"))??;
    let cols = csv_fields(&header);
    let find = |name: &str| cols.iter().position(|c| c.trim() == name).ok_or_else(|| bad("missing catalogue column"));
    let (i_name, i_ra, i_dec, i_mag, i_ci) = (find("proper")?, find("ra")?, find("dec")?, find("mag")?, find("ci")?);
    let tmp = out.with_extension("tmp");
    let mut n = 0;
    {
        let mut w = BufWriter::new(fs::File::create(&tmp)?);
        for line in lines {
            let line = line?;
            let f = csv_fields(&line);
            let name = f.get(i_name).map(|s| s.trim()).unwrap_or("");
            if name.is_empty() || name.contains('\t') {
                continue;
            }
            let get = |i: usize| f.get(i).and_then(|s| s.trim().parse::<f64>().ok());
            let (Some(ra), Some(dec), Some(mag)) = (get(i_ra), get(i_dec), get(i_mag)) else { continue };
            // the Sun is in the catalogue as a star with a name
            if mag < -5.0 || mag > MAG_LIMIT as f64 {
                continue;
            }
            writeln!(w, "{}\t{}\t{}\t{}\t{}", name, ra, dec, mag, get(i_ci).unwrap_or(0.65))?;
            n += 1;
        }
        w.flush()?;
    }
    fs::rename(tmp, out)?;
    Ok(n)
}

/// The named stars of `NAMES_FILE` as bright as `NAMED_MAG_LIMIT`, brightest first.
pub fn load_star_names(path: &Path) -> io::Result<Vec<Named>> {
    let mut v = Vec::new();
    for line in open_lines(path)?.lines() {
        let line = line?;
        let f: Vec<&str> = line.split('\t').collect();
        let num = |i: usize| f.get(i).and_then(|s| s.parse::<f64>().ok());
        let (Some(ra_h), Some(dec), Some(mag)) = (num(1), num(2), num(3)) else { continue };
        if mag as f32 > NAMED_MAG_LIMIT || f[0].is_empty() {
            continue;
        }
        let rgb = bv_to_rgb(num(4).unwrap_or(0.65) as f32);
        v.push(Named { name: intern(f[0]), dir: unit_radec(ra_h * 15.0, dec), mag: mag as f32, rgb, deep: None, major_deg: 0.0, minor_deg: 0.0, pa_deg: 0.0 });
    }
    v.sort_by(|a, b| a.mag.total_cmp(&b.mag));
    Ok(v)
}

/// "hh:mm:ss.s" or "+dd:mm:ss.s" as hours or degrees.
fn sexagesimal(s: &str) -> Option<f64> {
    let s = s.trim();
    let neg = s.starts_with('-');
    let mut parts = s.trim_start_matches(['+', '-']).split(':').map(|p| p.parse::<f64>().ok());
    let (a, b, c) = (parts.next()??, parts.next().flatten().unwrap_or(0.0), parts.next().flatten().unwrap_or(0.0));
    let v = a + b / 60.0 + c / 3600.0;
    Some(if neg { -v } else { v })
}

/// "NGC0253" as "NGC 253".
fn designation(s: &str) -> String {
    let split = s.find(|c: char| c.is_ascii_digit()).unwrap_or(s.len());
    let (cat, num) = s.split_at(split);
    let num = num.trim_start_matches('0');
    format!("{} {}", cat, if num.is_empty() { "0" } else { num })
}

/// The galaxies, nebulae and clusters of the OpenNGC catalogue (`NGC_CSV`, semicolons between the fields) that K turns to: every
/// Messier object, every one with a common name, the galaxies as bright as `DEEP_GALAXY_MAG` and the others as bright as
/// `DEEP_OTHER_MAG`; and the Magellanic Clouds and the Pleiades, which the catalogue has not. Brightest first.
pub fn load_deep_sky(path: &Path) -> io::Result<Vec<Named>> {
    let mut lines = open_lines(path)?.lines();
    let header = lines.next().ok_or_else(|| bad("empty catalogue"))??;
    let cols: Vec<&str> = header.split(';').collect();
    let find = |name: &str| cols.iter().position(|c| c.trim() == name).ok_or_else(|| bad("missing catalogue column"));
    let (i_name, i_type, i_ra, i_dec, i_maj, i_min, i_pa) = (find("Name")?, find("Type")?, find("RA")?, find("Dec")?, find("MajAx")?, find("MinAx")?, find("PosAng")?);
    let (i_b, i_v, i_m, i_common) = (find("B-Mag")?, find("V-Mag")?, find("M")?, find("Common names")?);
    let mut v = Vec::new();
    for line in lines {
        let line = line?;
        let f: Vec<&str> = line.split(';').collect();
        let field = |i: usize| f.get(i).map(|s| s.trim()).unwrap_or("");
        let num = |i: usize| field(i).parse::<f32>().ok();
        let Some(kind) = DeepKind::of(field(i_type)) else { continue };
        let (Some(ra_h), Some(dec)) = (sexagesimal(field(i_ra)), sexagesimal(field(i_dec))) else { continue };
        let messier = field(i_m).trim_start_matches('0');
        let common = field(i_common).split(',').next().unwrap_or("").trim();
        // the visual magnitude, or the blue one made visual by the colour of old stars
        let mag = num(i_v).or(num(i_b).map(|b| b - 0.8));
        let bright = mag.is_some_and(|m| m <= if kind == DeepKind::Galaxy { DEEP_GALAXY_MAG } else { DEEP_OTHER_MAG });
        if messier.is_empty() && common.is_empty() && !bright {
            continue;
        }
        let id = if messier.is_empty() { designation(field(i_name)) } else { format!("M{}", messier) };
        let name = if common.is_empty() { id } else { format!("{} {}", id, common) };
        let major = num(i_maj).unwrap_or(1.0).max(0.05);
        let minor = num(i_min).unwrap_or(major).clamp(0.05, major);
        v.push(Named {
            name: intern(&name),
            dir: unit_radec(ra_h * 15.0, dec),
            mag: mag.unwrap_or(9.0),
            rgb: kind.rgb(),
            deep: Some(kind),
            major_deg: major / 60.0,
            minor_deg: minor / 60.0,
            pa_deg: num(i_pa).unwrap_or(0.0),
        });
    }
    for (name, ra_h, dec, mag, major_arcmin, minor_arcmin, pa, kind) in [
        ("Large Magellanic Cloud", 5.3929, -69.756, 0.9, 645.0, 550.0, 170.0, DeepKind::Galaxy),
        ("Small Magellanic Cloud", 0.8791, -72.829, 2.7, 320.0, 185.0, 45.0, DeepKind::Galaxy),
        ("M45 Pleiades", 3.79, 24.117, 1.6, 110.0, 110.0, 0.0, DeepKind::OpenCluster),
    ] {
        v.push(Named { name, dir: unit_radec(ra_h * 15.0, dec), mag, rgb: kind.rgb(), deep: Some(kind), major_deg: major_arcmin / 60.0, minor_deg: minor_arcmin / 60.0, pa_deg: pa });
    }
    v.sort_by(|a, b| a.mag.total_cmp(&b.mag));
    Ok(v)
}

impl StarCatalog {
    pub fn load(path: &Path) -> io::Result<StarCatalog> {
        let bytes = fs::read(path)?;
        if bytes.len() < 12 || &bytes[0..4] != MAGIC {
            return Err(bad("not a star cache"));
        }
        let n = u32::from_le_bytes(bytes[8..12].try_into().unwrap()) as usize;
        if bytes.len() < 12 + n * 16 {
            return Err(bad("truncated star cache"));
        }
        let mut stars = Vec::with_capacity(n);
        for i in 0..n {
            let o = 12 + i * 16;
            let f = |k: usize| f32::from_le_bytes(bytes[o + 4 * k..o + 4 * k + 4].try_into().unwrap());
            let (ra, dec, mag, bv) = (f(0), f(1), f(2), f(3));
            let (sd, cd) = dec.sin_cos();
            let (sr, cr) = ra.sin_cos();
            stars.push(Star { dir: [cd * cr, cd * sr, sd], mag, rgb: bv_to_rgb(bv) });
        }
        Ok(StarCatalog { stars, named: Vec::new() })
    }

    /// Number of stars at or brighter than `mag_limit`.
    pub fn count_to(&self, mag_limit: f32) -> usize {
        self.stars.partition_point(|s| s.mag <= mag_limit)
    }

    pub(crate) fn direction(&self, star: &Star) -> V3 {
        let cached = V3::new(star.dir[0] as f64, star.dir[1] as f64, star.dir[2] as f64);
        if star.mag <= NAMED_MAG_LIMIT {
            let first = self.named.partition_point(|n| n.deep.is_none() && n.mag < star.mag);
            for n in self.named[first..].iter().take_while(|n| n.deep.is_none() && n.mag == star.mag) {
                let d = V3::new(n.dir[0], n.dir[1], n.dir[2]);
                // The compact cache rounded the catalogue angles to f32 radians.
                if (d - cached).norm() < 1e-6 {
                    return d;
                }
            }
        }
        cached
    }
}

/// The Milky Way background, 8-bit gamma encoded; `sample` returns relative linear brightness (0..1). `maps` are the
/// detailed maps of the sky behind it in every band (`skymaps`), for the views that need more than its 5.3' pixels.
pub struct MilkyWay {
    pub w: usize,
    pub h: usize,
    pub rgb: Vec<u8>,
    lut: [f32; 256],
    pub maps: Option<std::sync::Arc<crate::skymaps::SkyMaps>>,
}

const MW_GAMMA: f32 = 2.2;

impl MilkyWay {
    pub fn from_rgb(w: usize, h: usize, rgb: Vec<u8>) -> MilkyWay {
        let mut lut = [0.0f32; 256];
        for (i, l) in lut.iter_mut().enumerate() {
            *l = (i as f32 / 255.0).powf(MW_GAMMA);
        }
        MilkyWay { w, h, rgb, lut, maps: None }
    }

    pub fn load(path: &Path) -> io::Result<MilkyWay> {
        let dec = png::Decoder::new(fs::File::open(path)?);
        let mut reader = dec.read_info().map_err(|e| bad(&e.to_string()))?;
        let mut buf = vec![0u8; reader.output_buffer_size()];
        let info = reader.next_frame(&mut buf).map_err(|e| bad(&e.to_string()))?;
        if info.bit_depth != png::BitDepth::Eight || info.color_type != png::ColorType::Rgb {
            return Err(bad("unexpected milky way png format"));
        }
        buf.truncate(info.width as usize * info.height as usize * 3);
        Ok(MilkyWay::from_rgb(info.width as usize, info.height as usize, buf))
    }

    /// The picture as `convert-data` stores it (a JPEG XL set instead of the PNG, `mosaic`).
    pub fn load_set(dir: &Path) -> io::Result<MilkyWay> {
        let set = crate::mosaic::Mosaic::open(dir)?;
        let l = set.layout();
        if l.bits != 8 || l.channels != 3 {
            return Err(bad("unexpected milky way set format"));
        }
        Ok(MilkyWay::from_rgb(l.width, l.height, set.read_all()?))
    }

    /// The set of this picture when there is a whole one, else the PNG itself.
    pub fn load_any(png: &Path) -> io::Result<MilkyWay> {
        match crate::mosaic::whole_set(png) {
            Some((dir, _)) => MilkyWay::load_set(&dir),
            None => MilkyWay::load(png),
        }
    }

    /// Texture coordinates (0..1) of an ICRF direction: RA 0h in the centre, RA growing to the left.
    pub fn uv(dir: V3) -> (f32, f32) {
        let ra = dir.y.atan2(dir.x).rem_euclid(TAU);
        let dec = dir.z.clamp(-1.0, 1.0).asin();
        let u = (0.5 - ra / TAU).rem_euclid(1.0);
        let v = 0.5 - dec / std::f64::consts::PI;
        (u as f32, v as f32)
    }

    /// Bilinear linear-light RGB (0..1) towards an ICRF direction.
    pub fn sample(&self, dir: V3) -> [f32; 3] {
        let (u, v) = Self::uv(dir);
        let x = u * self.w as f32 - 0.5;
        let y = (v * self.h as f32 - 0.5).clamp(0.0, (self.h as f32 - 1.001).max(0.0));
        let (x0, y0) = (x.floor(), y.floor());
        let (fx, fy) = (x - x0, y - y0);
        let xi = |i: f32| (i as i64).rem_euclid(self.w as i64) as usize;
        let (xa, xb) = (xi(x0), xi(x0 + 1.0));
        let (ya, yb) = (y0 as usize, (y0 as usize + 1).min(self.h - 1));
        let mut out = [0.0f32; 3];
        for (c, o) in out.iter_mut().enumerate() {
            let p = |xx: usize, yy: usize| self.lut[self.rgb[(yy * self.w + xx) * 3 + c] as usize];
            let top = p(xa, ya) * (1.0 - fx) + p(xb, ya) * fx;
            let bot = p(xa, yb) * (1.0 - fx) + p(xb, yb) * fx;
            *o = top * (1.0 - fy) + bot * fy;
        }
        out
    }
}

struct Accum {
    w: usize,
    f: usize,
    sum: Vec<f32>,
}

/// Box-reduce the 16k OpenEXR star map to 4096 x 2048 and store it as a gamma encoded PNG.
pub fn build_milkyway(exr_path: &Path, out_png: &Path) -> io::Result<()> {
    use exr::prelude::*;
    let image = read()
        .no_deep_data()
        .largest_resolution_level()
        .rgba_channels(
            |res: Vec2<usize>, _: &_| {
                let f = (res.width() / 4096).max(1);
                Accum { w: res.width() / f, f, sum: vec![0.0f32; (res.width() / f) * (res.height() / f) * 3] }
            },
            |acc: &mut Accum, pos: Vec2<usize>, (r, g, b, _a): (f32, f32, f32, f32)| {
                let (x, y) = (pos.x() / acc.f, pos.y() / acc.f);
                if x < acc.w {
                    let o = (y * acc.w + x) * 3;
                    if o + 2 < acc.sum.len() {
                        acc.sum[o] += r.max(0.0);
                        acc.sum[o + 1] += g.max(0.0);
                        acc.sum[o + 2] += b.max(0.0);
                    }
                }
            },
        )
        .first_valid_layer()
        .all_attributes()
        .from_file(exr_path)
        .map_err(|e| bad(&e.to_string()))?;
    let acc = image.layer_data.channel_data.pixels;
    let norm = 1.0 / (acc.f * acc.f) as f32;
    let (w, h) = (acc.w, acc.sum.len() / 3 / acc.w);
    store_milkyway(&acc.sum, norm, w, h, out_png)
}

/// Box-reduces the star map from its set of tiles of 8 bit colour (`convert::convert_exr_tiled`, on the scale of its
/// `convert::Tone`), read a row at a time, the way `build_milkyway` reduces the map itself.
pub fn build_milkyway_from_set(set: &Path, out_png: &Path) -> io::Result<()> {
    let tone = crate::convert::Tone::read(set)?;
    let lin = tone.linear();
    let m = crate::mosaic::Mosaic::open(set)?;
    let l = crate::mosaic::Index::read(set)?.layout;
    if l.channels != 3 || l.bits != 8 {
        return Err(bad("the set of the star map is not one of 8 bit colour"));
    }
    let f = (l.width / 4096).max(1);
    let (w, h) = (l.width / f, l.height / f);
    let mut sum = vec![0.0f32; w * h * 3];
    let mut row = vec![0u8; l.width * 3];
    for y in 0..h * f {
        m.read_row(y, 0, l.width, &mut row)?;
        let line = &mut sum[(y / f) * w * 3..(y / f + 1) * w * 3];
        for x in 0..w * f {
            for c in 0..3 {
                line[(x / f) * 3 + c] += lin[row[x * 3 + c] as usize];
            }
        }
    }
    store_milkyway(&sum, 1.0 / (f * f) as f32, w, h, out_png)
}

/// Stores the sums of the boxes of a reduced star map (`norm` makes them means) as the gamma encoded picture of the game.
fn store_milkyway(sum: &[f32], norm: f32, w: usize, h: usize, out_png: &Path) -> io::Result<()> {
    if h == 0 {
        return Err(bad("the star map has fewer rows than a box of the reduction"));
    }
    let mut lum: Vec<f32> = sum.chunks(3).map(|p| (p[0] + p[1] + p[2]) * norm / 3.0).collect();
    lum.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    // reference white: the 99.9th percentile, so that the galactic core is bright but not clipped away
    let reference = lum[(lum.len() as f64 * 0.999) as usize].max(1e-9);
    let mut data = Vec::with_capacity(w * h * 3);
    for v in sum {
        let x = (v * norm / reference).clamp(0.0, 1.0);
        data.push((x.powf(1.0 / MW_GAMMA) * 255.0 + 0.5) as u8);
    }
    let tmp = out_png.with_extension("tmp");
    {
        let mut enc = png::Encoder::new(BufWriter::new(fs::File::create(&tmp)?), w as u32, h as u32);
        enc.set_color(png::ColorType::Rgb);
        enc.set_depth(png::BitDepth::Eight);
        let mut writer = enc.write_header().map_err(|e| bad(&e.to_string()))?;
        writer.write_image_data(&data).map_err(|e| bad(&e.to_string()))?;
    }
    fs::rename(tmp, out_png)
}

pub struct Sky {
    pub catalog: StarCatalog,
    pub milkyway: Option<MilkyWay>,
}

impl Sky {
    /// Open the caches, building them from the downloaded files when they are missing.
    pub fn open(data_dir: &Path) -> io::Result<Sky> {
        Self::open_with(data_dir, std::sync::Arc::default())
    }

    pub(crate) fn open_with(data_dir: &Path, transfers: std::sync::Arc<crate::transfers::Transfers>) -> io::Result<Sky> {
        let stars = data_dir.join(STARS_FILE);
        if !stars.exists() {
            let csv: PathBuf = data_dir.join(CATALOG_CSV);
            eprintln!("building the star cache from {} ...", csv.display());
            let n = build_star_cache(&csv, &stars)?;
            eprintln!("  {} stars", n);
        }
        let png = data_dir.join(MILKYWAY_FILE);
        if !crate::mosaic::present(&png) {
            let exr = data_dir.join(MILKYWAY_EXR);
            if exr.exists() {
                eprintln!("reducing the Milky Way map ...");
                // the picture is optional: a damaged EXR must not take the stars with it
                if let Err(e) = build_milkyway(&exr, &png) {
                    eprintln!("the Milky Way map {} cannot be reduced ({}): the sky goes without it", exr.display(), e);
                }
            } else if let Some((set, _)) = crate::mosaic::whole_set(&exr).filter(|(set, i)| i.layout.bits == 8 && set.join(crate::convert::TONE_FILE).is_file()) {
                // a map too big for the memory of `convert-data` was cut into tiles of 8 bit colour: read a row at a time
                eprintln!("reducing the Milky Way map (from its tiles) ...");
                if let Err(e) = build_milkyway_from_set(&set, &png) {
                    eprintln!("the Milky Way map {} cannot be reduced ({}): the sky goes without it", set.display(), e);
                }
            } else if let Some((set, _)) = crate::mosaic::whole_set(&exr) {
                // `convert-data` stored the map as JPEG XL: it is decoded to a file of the kind the reduction reads
                eprintln!("reducing the Milky Way map (from its JPEG XL set) ...");
                let tmp = data_dir.join("sky/_milkyway_decoded.exr");
                let made = crate::jxl::decode_to_file(&set.join(crate::mosaic::tile_name(0, 0, 0)), &tmp, 4).and_then(|_| build_milkyway(&tmp, &png));
                let _ = fs::remove_file(&tmp);
                if let Err(e) = made {
                    eprintln!("the Milky Way map {} cannot be reduced ({}): the sky goes without it", set.display(), e);
                }
            }
        }
        // a damaged Milky Way picture must not take the stars with it
        let milkyway = if crate::mosaic::present(&png) {
            MilkyWay::load_any(&png).map_err(|e| eprintln!("the Milky Way picture {} cannot be read ({}): the sky goes without it", png.display(), e)).ok()
        } else {
            None
        };
        let milkyway = milkyway.map(|mw| MilkyWay { maps: crate::skymaps::SkyMaps::open_with(data_dir, transfers), ..mw });
        let mut catalog = StarCatalog::load(&stars)?;
        catalog.named = named_sky(data_dir);
        Ok(Sky { catalog, milkyway })
    }
}

/// The named stars (their list made from the catalogue the first time) and the deep sky; what cannot be read is left out.
fn named_sky(data_dir: &Path) -> Vec<Named> {
    let names = data_dir.join(NAMES_FILE);
    let csv = data_dir.join(CATALOG_CSV);
    if !names.exists() && csv.exists() {
        eprintln!("listing the named stars of {} ...", csv.display());
        match build_star_names(&csv, &names) {
            Ok(n) => eprintln!("  {} named stars", n),
            Err(e) => eprintln!("the named stars cannot be listed ({}): K finds no stars", e),
        }
    }
    let mut named = load_star_names(&names).unwrap_or_default();
    let ngc = data_dir.join(NGC_CSV);
    if ngc.exists() {
        match load_deep_sky(&ngc) {
            Ok(deep) => named.extend(deep),
            Err(e) => eprintln!("the catalogue of galaxies {} cannot be read ({}): the sky goes without them", ngc.display(), e),
        }
    }
    named
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tmp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("marsrover_stars_{}_{}", std::process::id(), name));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn colours_follow_temperature() {
        let blue = bv_to_rgb(-0.3);
        let sun = bv_to_rgb(0.65);
        let red = bv_to_rgb(1.8);
        assert!(blue[2] > blue[0], "{:?}", blue);
        assert!(red[0] > red[2], "{:?}", red);
        assert!((sun[0] - sun[2]).abs() < 0.25, "{:?}", sun);
    }

    #[test]
    fn csv_quotes_are_handled() {
        let f = csv_fields("1,\"a,b\",3,\"x\"\"y\"");
        assert_eq!(f.iter().map(|c| c.to_string()).collect::<Vec<_>>(), vec!["1", "a,b", "3", "x\"y"]);
        assert_eq!(csv_fields("a,b,,c").len(), 4);
    }

    #[test]
    fn star_cache_round_trip_sorted_and_filtered() {
        let dir = tmp("cache");
        let csv = dir.join("cat.csv.gz");
        {
            let mut enc = flate2::write::GzEncoder::new(fs::File::create(&csv).unwrap(), flate2::Compression::fast());
            writeln!(enc, "id,ra,dec,mag,ci,proper").unwrap();
            writeln!(enc, "1,0.0,0.0,-26.74,,Sol").unwrap();
            writeln!(enc, "2,6.752,-16.716,-1.46,0.0,\"Sirius\"").unwrap();
            writeln!(enc, "3,18.6156,38.78,0.03,0.0,Vega").unwrap();
            writeln!(enc, "4,1.0,10.0,11.5,0.5,faint").unwrap();
            writeln!(enc, "5,12.0,89.0,5.0,,").unwrap();
            enc.finish().unwrap();
        }
        let out = dir.join("stars.bin");
        let n = build_star_cache(&csv, &out).unwrap();
        assert_eq!(n, 3);
        let cat = StarCatalog::load(&out).unwrap();
        assert_eq!(cat.stars.len(), 3);
        assert!(cat.stars[0].mag < cat.stars[1].mag && cat.stars[1].mag < cat.stars[2].mag);
        assert_eq!(cat.count_to(1.0), 2);
        // Sirius: RA 6h45m, Dec -16.7
        let s = cat.stars[0];
        let ra = (s.dir[1] as f64).atan2(s.dir[0] as f64).rem_euclid(TAU) / DEG / 15.0;
        let dec = (s.dir[2] as f64).asin() / DEG;
        assert!((ra - 6.752).abs() < 1e-3 && (dec + 16.716).abs() < 1e-3, "{} {}", ra, dec);
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn named_star_light_is_centred_at_one_arcsecond() {
        use crate::sky::Projector;
        let dir = tmp("stellar-aim");
        fs::create_dir_all(dir.join("sky")).unwrap();
        let data = "id,ra,dec,mag,ci,proper\n1,10.33282324,19.84185946,2.366,1.426,First\n2,19.84638927,8.86832102,2.366,0.0,Other\n3,19.0,22.0,2.366,0.5,\n";
        let mut enc = flate2::write::GzEncoder::new(fs::File::create(dir.join(CATALOG_CSV)).unwrap(), flate2::Compression::fast());
        enc.write_all(data.as_bytes()).unwrap();
        enc.finish().unwrap();
        let cat = Sky::open(&dir).unwrap().catalog;
        fs::remove_dir_all(dir).unwrap();
        assert_eq!((cat.stars.len(), cat.named.len()), (3, 2));
        let m = crate::sky::tests::model(-50.0, 0.0).without_air();
        let (w, h) = (2048, 1075);
        for b in m.named_all(&cat) {
            let (az, el) = crate::astro::az_el(b.dir);
            let p = Projector::new(az, el, DEG / 3600.0, w, h);
            let mut image = vec![[0.0; 3]; w * h];
            m.draw_bodies(&mut image, &p, Some(&cat), 1e5, 9.0);
            let k = h / 2 * w + w / 2;
            let peak = image.iter().map(|px| px[1]).fold(0.0, f32::max);
            assert!(peak > 0.0 && image[k][1].min(image[k - 1][1]) >= peak * 0.999, "{} missed the centre", b.name);
            assert_eq!(image.iter().filter(|px| px[1] > 0.0).count(), 25);
        }
        assert_eq!(cat.named[0].dir, unit_radec(10.33282324 * 15.0, 19.84185946));
    }

    #[test]
    fn the_named_stars_and_the_deep_sky_are_what_k_finds_beyond_the_solar_system() {
        let dir = tmp("named");
        fs::create_dir_all(dir.join("sky")).unwrap();
        let mut enc = flate2::write::GzEncoder::new(fs::File::create(dir.join(CATALOG_CSV)).unwrap(), flate2::Compression::fast());
        writeln!(enc, "id,ra,dec,mag,ci,proper").unwrap();
        writeln!(enc, "1,0.0,0.0,-26.74,,Sol").unwrap();
        writeln!(enc, "2,6.752,-16.716,-1.46,0.0,\"Sirius\"").unwrap();
        writeln!(enc, "3,18.6156,38.78,0.03,0.0,Vega").unwrap();
        writeln!(enc, "4,4.5987,16.509,0.87,1.54,Aldebaran").unwrap();
        writeln!(enc, "5,1.0,10.0,4.5,0.5,Faintstar").unwrap();
        writeln!(enc, "6,12.0,89.0,2.0,,").unwrap();
        enc.finish().unwrap();
        // a few rows of OpenNGC: a Messier galaxy with a common name, a galaxy too faint and without one, a bright nebula, a
        // duplicate and a star (left out), a bright open cluster without a Messier number
        let header = "Name;Type;RA;Dec;Const;MajAx;MinAx;PosAng;B-Mag;V-Mag;J-Mag;H-Mag;K-Mag;SurfBr;Hubble;Pax;Pm-RA;Pm-Dec;RadVel;Redshift;Cstar U-Mag;Cstar B-Mag;Cstar V-Mag;M;NGC;IC;Cstar Names;Identifiers;Common names;NED notes;OpenNGC notes;Sources";
        let rows = [
            "NGC0224;G;00:42:44.35;+41:16:08.6;And;177.83;69.66;35;4.29;3.44;;;;;;;;;;;;;;031;;;;;Andromeda Galaxy;;;",
            "IC0002;G;00:11:00.88;-12:49:22.3;Cet;0.98;0.32;142;15.46;;;;;;;;;;;;;;;;;;;;;;;",
            "NGC1976;Cl+N;05:35:16.48;-05:23:22.8;Ori;90.00;60.00;;4.00;4.00;;;;;;;;;;;;;;042;;;;;Great Orion Nebula,Orion Nebula;;;",
            "NGC0225;Dup;00:43:31.62;+61:47:00.0;Cas;;;;;;;;;;;;;;;;;;;;;;;;;;;",
            "NGC0007;*;00:08:20.94;-29:54:54.8;Scl;;;;;;;;;;;;;;;;;;;;;;;;;;;",
            "NGC0869;OCl;02:19:02.03;+57:08:09.9;Per;18.00;;;;3.70;;;;;;;;;;;;;;;;;;;;;;",
        ];
        fs::write(dir.join(NGC_CSV), format!("{}\n{}\n", header, rows.join("\n"))).unwrap();
        let sky = Sky::open(&dir).unwrap();
        let named: Vec<&str> = sky.catalog.named.iter().map(|n| n.name).collect();
        // the stars with a name as bright as the limit, brightest first, and the Sun is no star of the night
        assert_eq!(&named[..3], &["Sirius", "Vega", "Aldebaran"], "{:?}", named);
        assert!(!named.contains(&"Sol") && !named.contains(&"Faintstar"));
        let deep: Vec<&Named> = sky.catalog.named.iter().filter(|n| n.deep.is_some()).collect();
        let names: Vec<&str> = deep.iter().map(|n| n.name).collect();
        assert_eq!(names, ["Large Magellanic Cloud", "M45 Pleiades", "Small Magellanic Cloud", "M31 Andromeda Galaxy", "NGC 869", "M42 Great Orion Nebula"], "{:?}", names);
        let m31 = deep.iter().find(|n| n.name.starts_with("M31")).unwrap();
        assert_eq!((m31.deep, m31.mag, m31.pa_deg), (Some(DeepKind::Galaxy), 3.44, 35.0));
        assert!((m31.major_deg - 177.83 / 60.0).abs() < 1e-5 && (m31.minor_deg - 69.66 / 60.0).abs() < 1e-5);
        let ra = m31.dir[1].atan2(m31.dir[0]).rem_euclid(TAU) / DEG;
        let dec = m31.dir[2].asin() / DEG;
        assert!((ra - 10.6848).abs() < 1e-3 && (dec - 41.2691).abs() < 1e-3, "{} {}", ra, dec);
        // a cluster without a size of its short axis is round; the list of names lasts, and is made once
        let h = deep.iter().find(|n| n.name == "NGC 869").unwrap();
        assert_eq!((h.deep, h.major_deg, h.minor_deg), (Some(DeepKind::OpenCluster), 0.3, 0.3));
        assert!(dir.join(NAMES_FILE).exists());
        fs::remove_file(dir.join(CATALOG_CSV)).unwrap();
        assert_eq!(Sky::open(&dir).unwrap().catalog.named.len(), sky.catalog.named.len(), "the list of the named stars is kept");
        // without the catalogue of galaxies, the named stars are still there
        fs::remove_file(dir.join(NGC_CSV)).unwrap();
        assert!(Sky::open(&dir).unwrap().catalog.named.iter().all(|n| n.deep.is_none()));
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn the_real_catalogues_name_the_brightest_stars_and_the_messier_objects() {
        let data = Path::new(env!("CARGO_MANIFEST_DIR")).join("data");
        if !data.join(NGC_CSV).exists() || !(data.join(CATALOG_CSV).exists() || data.join(NAMES_FILE).exists()) {
            eprintln!("skipped: the catalogues of stars and galaxies are not downloaded");
            return;
        }
        let names = data.join(NAMES_FILE);
        let stars = if names.exists() { load_star_names(&names).unwrap() } else { Vec::new() };
        let deep = load_deep_sky(&data.join(NGC_CSV)).unwrap();
        if !stars.is_empty() {
            assert!((100..300).contains(&stars.len()), "{} named stars", stars.len());
            assert_eq!(stars[0].name, "Sirius");
        }
        let messier = deep.iter().filter(|n| n.name.starts_with('M') && n.name[1..2].chars().all(|c| c.is_ascii_digit())).count();
        // OpenNGC has 107 of the 110 (no M40, a double star; M45, added here; M102, a duplicate), one an asterism left out
        assert!(messier >= 105, "{} Messier objects", messier);
        assert!((200..800).contains(&deep.len()), "{} deep-sky objects", deep.len());
        for want in ["M31 Andromeda Galaxy", "M1 Crab Nebula", "Large Magellanic Cloud", "M13 Hercules Globular Cluster"] {
            assert!(deep.iter().any(|n| n.name == want), "{} is missing", want);
        }
    }

    #[test]
    fn milky_way_orientation_matches_the_svs_convention() {
        // RA 0h is the centre, RA grows to the left, north is up
        let (w, h) = (64usize, 32usize);
        let mut rgb = vec![0u8; w * h * 3];
        let (px, py) = (w / 4, h / 4);
        for c in 0..3 {
            rgb[(py * w + px) * 3 + c] = 255;
        }
        let mw = MilkyWay::from_rgb(w, h, rgb);
        // centre of the marked pixel
        let u = (px as f64 + 0.5) / w as f64;
        let v = (py as f64 + 0.5) / h as f64;
        let (ra, dec) = ((0.5 - u) * 360.0, (0.5 - v) * 180.0);
        let dir = |ra: f64, dec: f64| V3::new((dec * DEG).cos() * (ra * DEG).cos(), (dec * DEG).cos() * (ra * DEG).sin(), (dec * DEG).sin());
        assert!(mw.sample(dir(ra, dec))[0] > 0.9);
        assert!(mw.sample(dir(-ra, dec))[0] < 0.05);
        assert!(mw.sample(dir(ra, -dec))[0] < 0.05);
        let (u0, v0) = MilkyWay::uv(dir(0.0, 0.0));
        assert!((u0 - 0.5).abs() < 1e-6 && (v0 - 0.5).abs() < 1e-6);
    }

    #[test]
    fn a_one_row_milky_way_map_can_be_sampled() {
        let mw = MilkyWay::from_rgb(8, 1, vec![128; 8 * 3]);
        for dec in [-90.0f64, 0.0, 90.0] {
            let c = mw.sample(V3::new((dec * DEG).cos(), 0.0, (dec * DEG).sin()));
            assert!(c.iter().all(|v| (0.2..0.3).contains(v)), "{:?}", c);
        }
    }

    #[test]
    fn a_damaged_milky_way_picture_leaves_the_stars_working() {
        let dir = tmp("sky");
        fs::create_dir_all(dir.join("sky")).unwrap();
        let mut enc = flate2::write::GzEncoder::new(fs::File::create(dir.join(CATALOG_CSV)).unwrap(), flate2::Compression::fast());
        writeln!(enc, "id,ra,dec,mag,ci,proper").unwrap();
        writeln!(enc, "2,6.752,-16.716,-1.46,0.0,\"Sirius\"").unwrap();
        enc.finish().unwrap();
        fs::write(dir.join(MILKYWAY_FILE), b"this is not a picture").unwrap();
        let sky = Sky::open(&dir).unwrap();
        assert_eq!(sky.catalog.stars.len(), 1);
        assert!(sky.milkyway.is_none());
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_damaged_milky_way_map_to_reduce_leaves_the_stars_working() {
        let dir = tmp("sky_exr");
        fs::create_dir_all(dir.join("sky")).unwrap();
        let mut enc = flate2::write::GzEncoder::new(fs::File::create(dir.join(CATALOG_CSV)).unwrap(), flate2::Compression::fast());
        writeln!(enc, "id,ra,dec,mag,ci,proper").unwrap();
        writeln!(enc, "2,6.752,-16.716,-1.46,0.0,\"Sirius\"").unwrap();
        enc.finish().unwrap();
        // an EXR that stops after its magic number, and no reduced picture yet
        fs::write(dir.join(MILKYWAY_EXR), [0x76, 0x2f, 0x31, 0x01, 2, 0, 0, 0]).unwrap();
        let sky = Sky::open(&dir).unwrap();
        assert_eq!(sky.catalog.stars.len(), 1);
        assert!(sky.milkyway.is_none());
        assert!(!dir.join(MILKYWAY_FILE).exists(), "no half-made picture is left to be trusted");
        fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn a_star_map_too_flat_to_reduce_is_refused_not_a_crash() {
        let dir = tmp("sky_flat_exr");
        fs::create_dir_all(dir.join("sky")).unwrap();
        let mut enc = flate2::write::GzEncoder::new(fs::File::create(dir.join(CATALOG_CSV)).unwrap(), flate2::Compression::fast());
        writeln!(enc, "id,ra,dec,mag,ci,proper").unwrap();
        writeln!(enc, "2,6.752,-16.716,-1.46,0.0,\"Sirius\"").unwrap();
        enc.finish().unwrap();
        // a valid picture of 8192 x 1 pixels: boxes of two pixels leave no row at all
        exr::prelude::write_rgba_file(dir.join(MILKYWAY_EXR), 8192, 1, |x, _| (x as f32 / 8192.0, 0.2f32, 0.1f32, 1.0f32)).unwrap();
        assert!(build_milkyway(&dir.join(MILKYWAY_EXR), &dir.join("flat.png")).is_err());
        let sky = Sky::open(&dir).unwrap();
        assert_eq!(sky.catalog.stars.len(), 1);
        assert!(sky.milkyway.is_none());
        assert!(!dir.join(MILKYWAY_FILE).exists());
        fs::remove_dir_all(dir).ok();
    }

    /// Galactic -> ICRS direction (Hipparcos/Gaia matrix).
    fn galactic(l_deg: f64, b_deg: f64) -> V3 {
        let (l, b) = (l_deg * DEG, b_deg * DEG);
        let g = [b.cos() * l.cos(), b.cos() * l.sin(), b.sin()];
        let m = [
            [-0.054_875_560_416_215_4, -0.873_437_090_234_885, -0.483_835_015_548_713_2],
            [0.494_109_427_875_583_7, -0.444_829_629_960_011_2, 0.746_982_244_497_219],
            [-0.867_666_149_019_004_7, -0.198_076_373_431_201_5, 0.455_983_776_175_066_9],
        ];
        V3::new(
            m[0][0] * g[0] + m[1][0] * g[1] + m[2][0] * g[2],
            m[0][1] * g[0] + m[1][1] * g[1] + m[2][1] * g[2],
            m[0][2] * g[0] + m[1][2] * g[1] + m[2][2] * g[2],
        )
    }

    #[test]
    fn real_milky_way_is_bright_along_the_galactic_plane() {
        let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("data").join(MILKYWAY_FILE);
        if !crate::mosaic::present(&p) {
            eprintln!("skipped: Milky Way picture not downloaded");
            return;
        }
        let mw = MilkyWay::load_any(&p).unwrap();
        let lum = |v: V3| {
            let c = mw.sample(v);
            (c[0] + c[1] + c[2]) / 3.0
        };
        let core = (0..5).map(|i| lum(galactic(-4.0 + 2.0 * i as f64, 0.0))).fold(0.0f32, f32::max);
        let pole = lum(galactic(0.0, 90.0)).max(lum(galactic(0.0, -90.0)));
        let anti = lum(galactic(180.0, 0.0));
        assert!(core > 5.0 * pole, "core {} pole {}", core, pole);
        assert!(core > anti, "core {} anticentre {}", core, anti);
        for l in [30.0, 90.0, 150.0, 210.0, 270.0, 330.0] {
            assert!(lum(galactic(l, 0.0)) > 2.0 * lum(galactic(l, 60.0)), "l {}", l);
        }
    }
}
