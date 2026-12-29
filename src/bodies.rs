//! The Sun, the planets and their larger moons as bodies with a face: how each is turned in space (the IAU rotation elements
//! of the NAIF planetary constants kernel, leading terms) and the maps of their surfaces in the bands of the cameras.
//! `globe.rs` paints them; `tools/make_bodies.py` makes the maps.

use crate::chaos::Chaos;
use crate::mosaic;
use crate::util::*;
use std::collections::HashMap;
use std::f64::consts::FRAC_PI_2;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Body {
    Sun,
    Mercury,
    Venus,
    Earth,
    Moon,
    Phobos,
    Deimos,
    Jupiter,
    Io,
    Europa,
    Ganymede,
    Callisto,
    Saturn,
    Titan,
    Uranus,
    Neptune,
    Ceres,
    Vesta,
    Pluto,
    Charon,
    Mimas,
    Enceladus,
    Tethys,
    Dione,
    Rhea,
    Iapetus,
    Phoebe,
    Ariel,
    Umbriel,
    Titania,
    Oberon,
    Miranda,
    Triton,
}

/// The pole (right ascension, declination: value at J2000 and change per Julian century, degrees) and the prime meridian
/// (angle at J2000 and change per day, degrees) of a body, and its radii (km, the axis towards the prime meridian first).
struct Row {
    body: Body,
    name: &'static str,
    ra: [f64; 2],
    dec: [f64; 2],
    pm: [f64; 2],
    axes: [f64; 3],
    /// Bare rock or ice: its brightness falls off by Lommel-Seeliger's law; a body with clouds by Minnaert's.
    airless: bool,
}

const ROWS: [Row; 33] = [
    Row { body: Body::Sun, name: "Sun", ra: [286.13, 0.0], dec: [63.87, 0.0], pm: [84.176, 14.1844], axes: [695_700.0, 695_700.0, 695_700.0], airless: false },
    Row { body: Body::Mercury, name: "Mercury", ra: [281.0103, -0.0328], dec: [61.4155, -0.0049], pm: [329.5988, 6.1385108], axes: [2440.53, 2440.53, 2438.26], airless: true },
    Row { body: Body::Venus, name: "Venus", ra: [272.76, 0.0], dec: [67.16, 0.0], pm: [160.20, -1.4813688], axes: [6051.8, 6051.8, 6051.8], airless: false },
    Row { body: Body::Earth, name: "Earth", ra: [0.0, -0.641], dec: [90.0, -0.557], pm: [190.147, 360.9856235], axes: [6378.1366, 6378.1366, 6356.7519], airless: false },
    Row { body: Body::Moon, name: "Moon", ra: [269.9949, 0.0031], dec: [66.5392, 0.0130], pm: [38.3213, 13.17635815], axes: [1737.4, 1737.4, 1737.4], airless: true },
    Row { body: Body::Phobos, name: "Phobos", ra: [317.67071657, -0.10844326], dec: [52.88627266, -0.06134706], pm: [35.18774440, 1128.84475928], axes: [13.0, 11.4, 9.1], airless: true },
    Row { body: Body::Deimos, name: "Deimos", ra: [316.65705808, -0.10518014], dec: [53.50992033, -0.05979094], pm: [79.39932954, 285.16188899], axes: [7.8, 6.0, 5.1], airless: true },
    Row { body: Body::Jupiter, name: "Jupiter", ra: [268.056595, -0.006499], dec: [64.495303, 0.002413], pm: [284.95, 870.536], axes: [71_492.0, 71_492.0, 66_854.0], airless: false },
    Row { body: Body::Io, name: "Io", ra: [268.05, -0.009], dec: [64.50, 0.003], pm: [200.39, 203.4889538], axes: [1829.4, 1819.4, 1815.7], airless: true },
    Row { body: Body::Europa, name: "Europa", ra: [268.08, -0.009], dec: [64.51, 0.003], pm: [36.022, 101.3747235], axes: [1562.6, 1560.3, 1559.5], airless: true },
    Row { body: Body::Ganymede, name: "Ganymede", ra: [268.20, -0.009], dec: [64.57, 0.003], pm: [44.064, 50.3176081], axes: [2631.2, 2631.2, 2631.2], airless: true },
    Row { body: Body::Callisto, name: "Callisto", ra: [268.72, -0.009], dec: [64.83, 0.003], pm: [259.51, 21.5710715], axes: [2410.3, 2410.3, 2410.3], airless: true },
    Row { body: Body::Saturn, name: "Saturn", ra: [40.589, -0.036], dec: [83.537, -0.004], pm: [38.90, 810.7939024], axes: [60_268.0, 60_268.0, 54_364.0], airless: false },
    Row { body: Body::Titan, name: "Titan", ra: [39.4827, 0.0], dec: [83.4279, 0.0], pm: [186.5855, 22.5769768], axes: [2575.15, 2574.78, 2574.47], airless: false },
    Row { body: Body::Uranus, name: "Uranus", ra: [257.311, 0.0], dec: [-15.175, 0.0], pm: [203.81, -501.1600928], axes: [25_559.0, 25_559.0, 24_973.0], airless: false },
    Row { body: Body::Neptune, name: "Neptune", ra: [299.36, 0.0], dec: [43.46, 0.0], pm: [249.978, 541.1397757], axes: [24_764.0, 24_764.0, 24_341.0], airless: false },
    Row { body: Body::Ceres, name: "Ceres", ra: [291.418, 0.0], dec: [66.764, 0.0], pm: [170.650, 952.1532], axes: [487.3, 487.3, 446.0], airless: true },
    Row { body: Body::Vesta, name: "Vesta", ra: [309.031, 0.0], dec: [42.235, 0.0], pm: [285.39, 1617.3329428], axes: [289.0, 280.0, 229.0], airless: true },
    Row { body: Body::Pluto, name: "Pluto", ra: [132.993, 0.0], dec: [-6.163, 0.0], pm: [302.695, 56.3625225], axes: [1188.3, 1188.3, 1188.3], airless: true },
    Row { body: Body::Charon, name: "Charon", ra: [132.993, 0.0], dec: [-6.163, 0.0], pm: [122.695, 56.3625225], axes: [605.0, 605.0, 605.0], airless: true },
    Row { body: Body::Mimas, name: "Mimas", ra: [40.66, -0.036], dec: [83.52, -0.004], pm: [333.46, 381.9945550], axes: [207.8, 196.7, 190.6], airless: true },
    Row { body: Body::Enceladus, name: "Enceladus", ra: [40.66, -0.036], dec: [83.52, -0.004], pm: [6.32, 262.7318996], axes: [256.6, 251.4, 248.3], airless: true },
    Row { body: Body::Tethys, name: "Tethys", ra: [40.66, -0.036], dec: [83.52, -0.004], pm: [8.95, 190.6979085], axes: [538.4, 528.3, 526.3], airless: true },
    Row { body: Body::Dione, name: "Dione", ra: [40.66, -0.036], dec: [83.52, -0.004], pm: [357.6, 131.5349316], axes: [563.4, 561.3, 559.6], airless: true },
    Row { body: Body::Rhea, name: "Rhea", ra: [40.38, -0.036], dec: [83.55, -0.004], pm: [235.16, 79.6900478], axes: [765.0, 763.1, 762.4], airless: true },
    Row { body: Body::Iapetus, name: "Iapetus", ra: [318.16, -3.949], dec: [75.03, -1.143], pm: [355.2, 4.5379572], axes: [745.7, 745.7, 712.1], airless: true },
    Row { body: Body::Phoebe, name: "Phoebe", ra: [356.90, 0.0], dec: [77.80, 0.0], pm: [178.58, 931.639], axes: [109.4, 108.5, 101.8], airless: true },
    Row { body: Body::Ariel, name: "Ariel", ra: [257.43, 0.0], dec: [-15.10, 0.0], pm: [156.22, -142.8356681], axes: [581.1, 577.9, 577.7], airless: true },
    Row { body: Body::Umbriel, name: "Umbriel", ra: [257.43, 0.0], dec: [-15.10, 0.0], pm: [108.05, -86.8688923], axes: [584.7, 584.7, 584.7], airless: true },
    Row { body: Body::Titania, name: "Titania", ra: [257.43, 0.0], dec: [-15.10, 0.0], pm: [77.74, -41.3514316], axes: [788.9, 788.9, 788.9], airless: true },
    Row { body: Body::Oberon, name: "Oberon", ra: [257.43, 0.0], dec: [-15.10, 0.0], pm: [6.77, -26.7394932], axes: [761.4, 761.4, 761.4], airless: true },
    Row { body: Body::Miranda, name: "Miranda", ra: [257.43, 0.0], dec: [-15.08, 0.0], pm: [30.70, -254.6906892], axes: [240.4, 234.2, 232.9], airless: true },
    Row { body: Body::Triton, name: "Triton", ra: [299.36, 0.0], dec: [41.17, 0.0], pm: [296.53, -61.2572637], axes: [1352.6, 1352.6, 1352.6], airless: true },
];

impl Body {
    pub const ALL: [Body; 33] = [
        Body::Sun,
        Body::Mercury,
        Body::Venus,
        Body::Earth,
        Body::Moon,
        Body::Phobos,
        Body::Deimos,
        Body::Jupiter,
        Body::Io,
        Body::Europa,
        Body::Ganymede,
        Body::Callisto,
        Body::Saturn,
        Body::Titan,
        Body::Uranus,
        Body::Neptune,
        Body::Ceres,
        Body::Vesta,
        Body::Pluto,
        Body::Charon,
        Body::Mimas,
        Body::Enceladus,
        Body::Tethys,
        Body::Dione,
        Body::Rhea,
        Body::Iapetus,
        Body::Phoebe,
        Body::Ariel,
        Body::Umbriel,
        Body::Titania,
        Body::Oberon,
        Body::Miranda,
        Body::Triton,
    ];

    fn row(self) -> &'static Row {
        ROWS.iter().find(|r| r.body == self).expect("every body has a row")
    }

    pub fn name(self) -> &'static str {
        self.row().name
    }

    /// The word of the map files: `earth` for the maps `earth_vis`, `earth_nir`...
    pub fn key(self) -> String {
        self.name().to_lowercase()
    }

    pub fn from_name(name: &str) -> Option<Body> {
        ROWS.iter().find(|r| r.name == name).map(|r| r.body)
    }

    /// The radii of the body (km): the axis towards the prime meridian, the one 90 degrees east of it, the polar one.
    pub fn axes_km(self) -> [f64; 3] {
        self.row().axes
    }

    pub fn airless(self) -> bool {
        self.row().airless
    }

    /// The pole's right ascension and declination (radians) and the prime meridian's angle (radians) at `et` (seconds
    /// after J2000).
    fn angles(self, et: f64) -> (f64, f64, f64) {
        let r = self.row();
        let (d, t) = (et / 86_400.0, et / (86_400.0 * 36_525.0));
        ((r.ra[0] + r.ra[1] * t) * DEG, (r.dec[0] + r.dec[1] * t) * DEG, ((r.pm[0] + r.pm[1] * d) % 360.0) * DEG)
    }

    /// ICRF -> body fixed (x to the prime meridian, z to the north pole), as the frame of Mars is built.
    pub fn rotation(self, et: f64) -> M3 {
        let (ra, dec, w) = self.angles(et);
        M3::rz(w).mul(&M3::rx(FRAC_PI_2 - dec).mul(&M3::rz(ra + FRAC_PI_2)))
    }

    /// The direction of the north pole in the ICRF.
    pub fn pole(self, et: f64) -> V3 {
        let (ra, dec, _) = self.angles(et);
        V3::new(dec.cos() * ra.cos(), dec.cos() * ra.sin(), dec.sin())
    }
}

/// The kinds of map a body can have: its reflectance in the bands of the cameras, its brightness temperature by day and by
/// night, how bright it is to a radar (the backscatter of a radar mosaic, a reflectance map too) and its relief (the height
/// above or below its reference ellipsoid, metres: the 3D cameras and the lidar show it, the radar sees its slopes).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Band {
    Vis,
    Nir,
    Uv,
    TDay,
    TNight,
    Radar,
    Elev,
}

impl Band {
    pub const ALL: [Band; 7] = [Band::Vis, Band::Nir, Band::Uv, Band::TDay, Band::TNight, Band::Radar, Band::Elev];

    pub fn key(self) -> &'static str {
        match self {
            Band::Vis => "vis",
            Band::Nir => "nir",
            Band::Uv => "uv",
            Band::TDay => "tday",
            Band::TNight => "tnight",
            Band::Radar => "radar",
            Band::Elev => "elev",
        }
    }

    /// A map whose samples are linear between `kmin` and `kmax` (a temperature, a height); the others are reflectances.
    pub fn linear(self) -> bool {
        matches!(self, Band::TDay | Band::TNight | Band::Elev)
    }
}

/// What `bodies.json` says about one map.
#[derive(Clone, Debug)]
pub struct Meta {
    pub file: String,
    /// A reflectance map holds `rmax * (v / 255) ** 2.2` for its byte `v`.
    pub rmax: f32,
    /// A temperature map holds `kmin + (kmax - kmin) * v / 255`.
    pub kmin: f32,
    pub kmax: f32,
    /// Mean of the map (the reflectance by colour channel, or the temperature in K).
    pub mean: [f32; 3],
    /// Minnaert's exponent of the body in this band (the maps of the giants were corrected for it).
    pub k: Option<f32>,
    /// Measured, not derived from another band.
    pub real: bool,
}

const GAMMA: f64 = 2.2;

fn gamma_lut() -> &'static [f32; 256] {
    static LUT: OnceLock<[f32; 256]> = OnceLock::new();
    LUT.get_or_init(|| {
        let mut t = [0.0f32; 256];
        for (v, x) in t.iter_mut().enumerate() {
            *x = (v as f64 / 255.0).powf(GAMMA) as f32;
        }
        t
    })
}

fn encode(linear: f32) -> u8 {
    ((linear.clamp(0.0, 1.0) as f64).powf(1.0 / GAMMA) * 255.0 + 0.5) as u8
}

struct Level {
    w: usize,
    h: usize,
    data: Vec<u8>,
    /// The samples of a map of 16 bits (a relief map, one channel); `data` is empty then.
    wide: Vec<u16>,
}

/// A map of the surface of a body, longitude from -180 to 180 degrees east to the right and the north up (a picture of
/// the Sun's disc: `lookup_uv`), with its halved copies for the small discs.
pub struct Map {
    levels: Vec<Level>,
    ch: usize,
    gamma: bool,
    scale: f32,
    offset: f32,
}

impl Map {
    /// `data` are the bytes of the picture, `ch` (1 or 3) per pixel. A reflectance map has its bytes in gamma 2.2: `scale`
    /// is `rmax` and `offset` 0; a temperature map has them linear: `offset` is `kmin` and `scale` the span of the map.
    pub fn new(w: usize, h: usize, ch: usize, data: Vec<u8>, gamma: bool, scale: f32, offset: f32) -> Map {
        assert!(w > 0 && h > 0 && (ch == 1 || ch == 3) && data.len() == w * h * ch);
        let mut levels = vec![Level { w, h, data, wide: Vec::new() }];
        while levels.last().is_some_and(|l| l.w >= 128 && l.h >= 64) {
            let l = levels.last().expect("there is a level");
            let (nw, nh) = (l.w / 2, l.h / 2);
            let mut data = vec![0u8; nw * nh * ch];
            let lut = gamma_lut();
            for y in 0..nh {
                for x in 0..nw {
                    for c in 0..ch {
                        let at = |dx: usize, dy: usize| l.data[((2 * y + dy) * l.w + 2 * x + dx) * ch + c];
                        data[(y * nw + x) * ch + c] = if gamma {
                            encode((lut[at(0, 0) as usize] + lut[at(1, 0) as usize] + lut[at(0, 1) as usize] + lut[at(1, 1) as usize]) * 0.25)
                        } else {
                            ((at(0, 0) as u32 + at(1, 0) as u32 + at(0, 1) as u32 + at(1, 1) as u32 + 2) / 4) as u8
                        };
                    }
                }
            }
            levels.push(Level { w: nw, h: nh, data, wide: Vec::new() });
        }
        Map { levels, ch, gamma, scale, offset }
    }

    /// A map of one channel of 16 bit samples, linear: a sample `v` is `offset + scale * v / 65535` (a relief map, in metres).
    pub fn new_wide(w: usize, h: usize, data: Vec<u16>, scale: f32, offset: f32) -> Map {
        assert!(w > 0 && h > 0 && data.len() == w * h);
        let mut levels = vec![Level { w, h, data: Vec::new(), wide: data }];
        while levels.last().is_some_and(|l| l.w >= 128 && l.h >= 64) {
            let l = levels.last().expect("there is a level");
            let (nw, nh) = (l.w / 2, l.h / 2);
            let mut half = vec![0u16; nw * nh];
            for y in 0..nh {
                for x in 0..nw {
                    let at = |dx: usize, dy: usize| l.wide[(2 * y + dy) * l.w + 2 * x + dx] as u32;
                    half[y * nw + x] = ((at(0, 0) + at(1, 0) + at(0, 1) + at(1, 1) + 2) / 4) as u16;
                }
            }
            levels.push(Level { w: nw, h: nh, data: Vec::new(), wide: half });
        }
        Map { levels, ch: 1, gamma: false, scale, offset }
    }

    pub fn size(&self) -> (usize, usize) {
        (self.levels[0].w, self.levels[0].h)
    }

    pub fn channels(&self) -> usize {
        self.ch
    }

    fn texel(&self, l: &Level, x: i64, y: i64, wrap: bool) -> [f32; 3] {
        let x = if wrap { x.rem_euclid(l.w as i64) } else { x.clamp(0, l.w as i64 - 1) } as usize;
        let y = y.clamp(0, l.h as i64 - 1) as usize;
        if !l.wide.is_empty() {
            let v = self.offset + self.scale * l.wide[y * l.w + x] as f32 / 65535.0;
            return [v, v, v];
        }
        let at = (y * l.w + x) * self.ch;
        let dec = |v: u8| if self.gamma { gamma_lut()[v as usize] * self.scale } else { self.offset + self.scale * v as f32 / 255.0 };
        if self.ch == 1 {
            let v = dec(l.data[at]);
            [v, v, v]
        } else {
            [dec(l.data[at]), dec(l.data[at + 1]), dec(l.data[at + 2])]
        }
    }

    fn bilinear(&self, l: &Level, u: f64, v: f64, wrap: bool) -> [f32; 3] {
        let (x, y) = (u * l.w as f64 - 0.5, v * l.h as f64 - 0.5);
        let (x0, y0) = (x.floor(), y.floor());
        let (fx, fy) = ((x - x0) as f32, (y - y0) as f32);
        let (x0, y0) = (x0 as i64, y0 as i64);
        let (a, b, c, d) = (self.texel(l, x0, y0, wrap), self.texel(l, x0 + 1, y0, wrap), self.texel(l, x0, y0 + 1, wrap), self.texel(l, x0 + 1, y0 + 1, wrap));
        let mut out = [0.0f32; 3];
        for k in 0..3 {
            out[k] = (a[k] * (1.0 - fx) + b[k] * fx) * (1.0 - fy) + (c[k] * (1.0 - fx) + d[k] * fx) * fy;
        }
        out
    }

    /// The map at (`u`, `v`) in 0..1 from the left and from the top, between the two levels around `lod` (0 the full map,
    /// 1 its half); `wrap` lets the longitude go round.
    pub fn lookup_uv(&self, u: f64, v: f64, lod: f32, wrap: bool) -> [f32; 3] {
        let lod = lod.clamp(0.0, (self.levels.len() - 1) as f32);
        let (l0, t) = (lod.floor() as usize, lod.fract());
        let a = self.bilinear(&self.levels[l0], u, v, wrap);
        if t < 1e-3 || l0 + 1 >= self.levels.len() {
            return a;
        }
        let b = self.bilinear(&self.levels[l0 + 1], u, v, wrap);
        [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t, a[2] + (b[2] - a[2]) * t]
    }

    /// The map at a longitude (east) and a latitude, radians.
    pub fn lookup(&self, lon: f64, lat: f64, lod: f32) -> [f32; 3] {
        self.lookup_uv(lon / TAU + 0.5, 0.5 - lat / std::f64::consts::PI, lod, true)
    }

    /// A texel of the full map, decoded (`x`, `y` inside it).
    fn texel0(&self, x: usize, y: usize) -> [f32; 3] {
        self.texel(&self.levels[0], x as i64, y as i64, false)
    }

    /// The bytes the map holds with its halved copies.
    fn bytes(&self) -> usize {
        self.levels.iter().map(|l| l.data.len() + 2 * l.wide.len()).sum()
    }

    /// How many halvings of the map make a texel as big as a pixel, when `texels` texels of the full map lie in one.
    pub fn lod_for(texels: f64) -> f32 {
        texels.max(1.0).log2() as f32
    }
}

// A missed request is re-evaluated by the next picture. Sweeping past many discs cannot build up a
// thread per map, or starve an active reader by filling a queue with views the camera has already left.
static READERS: AtomicUsize = AtomicUsize::new(0);
static FINISHED: AtomicUsize = AtomicUsize::new(0);

pub(crate) fn finished_reads() -> usize {
    FINISHED.load(Ordering::Acquire)
}

struct Reader;

impl Reader {
    fn try_start() -> Option<Self> {
        let mut used = READERS.load(Ordering::Acquire);
        while used < 4 {
            match READERS.compare_exchange_weak(used, used + 1, Ordering::AcqRel, Ordering::Acquire) {
                Ok(_) => return Some(Self),
                Err(actual) => used = actual,
            }
        }
        None
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        READERS.fetch_sub(1, Ordering::Release);
        FINISHED.fetch_add(1, Ordering::Release);
    }
}

enum Slot {
    Loading,
    Ready(crate::memcap::Cached<Map>),
    /// The map could not be read; with when its file (or its JPEG XL set) was last changed then, `None` when it was not there:
    /// it is read again once that changes (`make data` made it since).
    Failed(Option<std::time::SystemTime>),
}

impl Slot {
    fn ready(map: &Arc<Map>) -> Self {
        Slot::Ready(crate::memcap::Cached::new(map, map.bytes()))
    }
}

/// When the file of a map, or the JPEG XL set that stands for it, was last changed; `None` when neither is there.
fn changed(dir: &Path, file: &str) -> Option<std::time::SystemTime> {
    std::fs::metadata(mosaic::stamp_file(&dir.join(file))).and_then(|m| m.modified()).ok()
}

/// The maps of the bodies that are on this computer, read when a body is first seen as a disc (in a thread, so that the
/// picture is never held up: until a map is there the body is painted in its mean colour).
pub struct Library {
    dir: PathBuf,
    meta: HashMap<(Body, Band), Meta>,
    /// The finer copy of a map (`"fine"` in `bodies.json`, with the same scale): read only when a disc is so large that the map
    /// is coarser than its pixels.
    fine: HashMap<(Body, Band), String>,
    /// The maps that are read or being read; `true` for a finer copy.
    slots: Arc<Mutex<HashMap<(Body, Band, bool), Slot>>>,
    /// The finer copies are left alone (for the tests that compare the pictures with and without them).
    coarse: std::sync::atomic::AtomicBool,
    /// The copies at the full size of their data (`"native"` in `bodies.json`), read a tile at a time when a disc is larger
    /// still than the finer copy.
    native: HashMap<(Body, Band), Arc<Native>>,
    /// How random the game is: the detail that `globe.rs` makes up below the finest map follows it.
    chaos: Mutex<Chaos>,
}

fn number(v: &serde_json::Value) -> Option<f32> {
    v.as_f64().map(|x| x as f32)
}

impl Library {
    /// The maps in `data/bodies/maps` that `bodies.json` lists (none when there is no such file).
    pub fn open(data: &Path) -> Library {
        let dir = data.join("bodies").join("maps");
        let mut meta = HashMap::new();
        let mut fine = HashMap::new();
        let mut native = HashMap::new();
        let listed = std::fs::read(dir.join("bodies.json")).ok().and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok());
        if let Some(bodies) = listed.as_ref().and_then(|v| v.get("bodies")).and_then(|b| b.as_object()) {
            for body in Body::ALL {
                for band in Band::ALL {
                    let Some(e) = bodies.get(&body.key()).and_then(|b| b.get(band.key())) else { continue };
                    let Some(file) = e.get("file").and_then(|f| f.as_str()) else { continue };
                    let mean = match e.get("mean") {
                        Some(serde_json::Value::Array(a)) if a.len() == 3 => [number(&a[0]).unwrap_or(0.1), number(&a[1]).unwrap_or(0.1), number(&a[2]).unwrap_or(0.1)],
                        Some(m) => {
                            let m = number(m).unwrap_or(0.1);
                            [m, m, m]
                        }
                        None => [0.1; 3],
                    };
                    let get = |k: &str, d: f32| e.get(k).and_then(number).unwrap_or(d);
                    if let Some(f) = e.get("fine").and_then(|f| f.as_str()) {
                        fine.insert((body, band), f.to_string());
                    }
                    if let Some(f) = e.get("native").and_then(|f| f.as_str()) {
                        let measured = e.get("native_measured").and_then(|m| m.as_u64()).map(|m| m as usize);
                        let mut copy = Native::new(dir.join(f), measured);
                        copy.span = e.get("native_min").and_then(number).zip(e.get("native_max").and_then(number));
                        native.insert((body, band), Arc::new(copy));
                    }
                    meta.insert(
                        (body, band),
                        Meta { file: file.to_string(), rmax: get("rmax", 1.0), kmin: get("kmin", 0.0), kmax: get("kmax", 1.0), mean, k: e.get("k").and_then(number), real: e.get("real").and_then(|r| r.as_bool()).unwrap_or(false) },
                    );
                }
            }
        }
        Library { dir, meta, fine, slots: Arc::new(Mutex::new(HashMap::new())), coarse: Default::default(), native, chaos: Mutex::new(Chaos::default()) }
    }

    /// A library of maps that are made at once, for the tests.
    #[cfg(test)]
    pub fn from_maps(maps: Vec<(Body, Band, Meta, Map)>) -> Library {
        let mut meta = HashMap::new();
        let mut slots = HashMap::new();
        for (body, band, m, map) in maps {
            meta.insert((body, band), m);
            slots.insert((body, band, false), Slot::ready(&Arc::new(map)));
        }
        Library { dir: PathBuf::new(), meta, fine: HashMap::new(), slots: Arc::new(Mutex::new(slots)), coarse: Default::default(), native: HashMap::new(), chaos: Mutex::new(Chaos::default()) }
    }

    /// Whether the map has a finer copy.
    pub fn has_fine(&self, body: Body, band: Band) -> bool {
        self.fine.contains_key(&(body, band))
    }

    /// Leaves the finer copies alone (`true`) or uses them again, for the tests.
    #[cfg(test)]
    pub fn set_coarse(&self, coarse: bool) {
        self.coarse.store(coarse, std::sync::atomic::Ordering::Relaxed);
    }

    /// The library with a finer copy of a map that is read already, for the tests.
    #[cfg(test)]
    pub fn with_fine(mut self, body: Body, band: Band, map: Map) -> Library {
        self.fine.insert((body, band), String::new());
        self.slots.lock().unwrap_or_else(|e| e.into_inner()).insert((body, band, true), Slot::ready(&Arc::new(map)));
        self
    }

    pub fn meta(&self, body: Body, band: Band) -> Option<&Meta> {
        self.meta.get(&(body, band))
    }

    pub fn has(&self, body: Body) -> bool {
        [Band::Vis, Band::Nir, Band::Uv].iter().any(|b| self.meta.contains_key(&(body, *b)))
    }

    /// The mean reflectance of a body in a band (what its disc is painted in until the map is read); a middling grey for a
    /// body without a map.
    pub fn mean(&self, body: Body, band: Band) -> [f32; 3] {
        self.meta(body, band).map_or([0.12; 3], |m| m.mean)
    }

    /// The map, when it is read; the first ask starts reading it.
    pub fn map(&self, body: Body, band: Band) -> Option<Arc<Map>> {
        self.get(body, band, false)
    }

    /// The map for a disc whose circumference is `need` pixels (for the Sun, whose map is the picture of its disc: the side of
    /// that picture): its finer copy when there is one, the map is coarser than that and the copy is read (the first such ask
    /// starts reading it; the map stands in until then), else the map.
    pub fn map_for(&self, body: Body, band: Band, need: f64) -> Option<Arc<Map>> {
        let map = self.map(body, band);
        if self.has_fine(body, band) && !self.coarse.load(std::sync::atomic::Ordering::Relaxed) && map.as_ref().is_some_and(|m| (m.size().0 as f64) < need) {
            if let Some(fine) = self.get(body, band, true) {
                return Some(fine);
            }
        }
        map
    }

    fn get(&self, body: Body, band: Band, fine: bool) -> Option<Arc<Map>> {
        let meta = self.meta.get(&(body, band))?;
        let meta = if fine { Meta { file: self.fine.get(&(body, band))?.clone(), ..meta.clone() } } else { meta.clone() };
        let key = (body, band, fine);
        let reader = {
            let mut slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
            match slots.get(&key) {
                Some(Slot::Ready(m)) => {
                    if let Some(value) = m.get() { return Some(value); }
                }
                Some(Slot::Loading) => return None,
                Some(Slot::Failed(when)) if *when == changed(&self.dir, &meta.file) => return None,
                _ => {}
            }
            let reader = Reader::try_start()?;
            slots.insert(key, Slot::Loading);
            reader
        };
        let (slots, dir) = (self.slots.clone(), self.dir.clone());
        let what = if fine { "fine map" } else { "map" };
        let spawned = std::thread::Builder::new().name(format!("map-{}-{}{}", body.key(), band.key(), if fine { "-fine" } else { "" })).spawn(move || {
            let _reader = reader;
            let when = changed(&dir, &meta.file);
            let loaded = load(&dir, &meta, band);
            let slot = match loaded {
                Ok(m) => Slot::ready(&Arc::new(m)),
                Err(e) => {
                    eprintln!("note: the {} {} of {} cannot be read ({}): {}", band.key(), what, body.name(), e, if fine { "the coarser map stands in" } else { "it is drawn in its mean colour" });
                    Slot::Failed(when)
                }
            };
            slots.lock().unwrap_or_else(|e| e.into_inner()).insert(key, slot);
        });
        if spawned.is_err() {
            self.slots.lock().unwrap_or_else(|e| e.into_inner()).insert(key, Slot::Failed(None));
        }
        None
    }

    /// Reads the map now (for the tests and the tools).
    pub fn map_now(&self, body: Body, band: Band) -> io::Result<Arc<Map>> {
        let meta = self.meta.get(&(body, band)).ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "no such map"))?;
        let mut slots = self.slots.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(Slot::Ready(m)) = slots.get(&(body, band, false)) {
            if let Some(map) = m.get() { return Ok(map); }
        }
        let m = Arc::new(load(&self.dir, meta, band)?);
        slots.insert((body, band, false), Slot::ready(&m));
        Ok(m)
    }

    /// The library with a copy at the full size of a map's data, for the tests.
    #[cfg(test)]
    pub fn with_native(mut self, body: Body, band: Band, original: &Path, measured: Option<usize>) -> Library {
        self.native.insert((body, band), Arc::new(Native::new(original.to_path_buf(), measured)));
        self
    }

    /// Whether the map has a copy at the full size of its data.
    pub fn has_native(&self, body: Body, band: Band) -> bool {
        self.native.contains_key(&(body, band))
    }

    /// How random the game is (the detail below the maps follows it).
    pub fn set_chaos(&self, chaos: Chaos) {
        *self.chaos.lock().unwrap_or_else(|e| e.into_inner()) = chaos;
    }

    pub fn chaos(&self) -> Chaos {
        *self.chaos.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The surface of a body in a band for a disc whose circumference is `need` pixels: the map `map_for` gives and, when the
    /// disc is larger than that map and the map has a copy at the full size of its data, the tiles of that copy that are read
    /// (the ones the picture asks for and that are not read yet are read in the background when the surface is dropped; the
    /// map stands in for them until then).
    pub fn surface(&self, body: Body, band: Band, need: f64) -> Option<Surface> {
        let map = self.map_for(body, band, need)?;
        let w = map.size().0;
        let lod = Map::lod_for(w as f64 / need);
        let native = match self.native.get(&(body, band)) {
            Some(n) if (w as f64) < need && !self.coarse.load(Ordering::Relaxed) => {
                let meta = self.meta.get(&(body, band))?.clone();
                n.view(&meta, band, need).filter(|v| v.grid.w > w)
            }
            _ => None,
        };
        Some(Surface { map, lod, native })
    }
}

/// What a picture paints of one body in one band (`Library::surface`).
pub struct Surface {
    map: Arc<Map>,
    lod: f32,
    native: Option<NativeView>,
}

impl Surface {
    /// The surface at a longitude (east) and a latitude, radians, and the size (radians) of the texels of the data it was
    /// read from: below that size the data say nothing.
    pub fn sample(&self, lon: f64, lat: f64) -> ([f32; 3], f64) {
        if let Some(v) = self.native.as_ref().and_then(|n| n.lookup(lon, lat)) {
            return v;
        }
        (self.map.lookup(lon, lat, self.lod), TAU / self.map.size().0 as f64)
    }

    pub fn lookup(&self, lon: f64, lat: f64) -> [f32; 3] {
        self.sample(lon, lat).0
    }

    /// The size (radians) of a texel at the level of detail that is drawn.
    pub fn step(&self) -> f64 {
        match &self.native {
            Some(n) => TAU / n.grid.w as f64 * 2f64.powf(n.lod as f64),
            None => TAU / self.map.size().0 as f64 * 2f64.powf(self.lod as f64),
        }
    }

    /// Whether a copy at the full size of the data is drawn (where its tiles are read).
    pub fn native(&self) -> bool {
        self.native.is_some()
    }
}

/// The most tiles that wait to be read: a view that moved on has no use for the older ones.
const NATIVE_QUEUE: usize = 64;

struct Grid {
    w: usize,
    h: usize,
    n: usize,
    bx: Vec<usize>,
    by: Vec<usize>,
}

impl Grid {
    fn tile_of(&self, x: usize, y: usize) -> (usize, usize) {
        (self.bx.partition_point(|&b| b <= x.min(self.w - 1)) - 1, self.by.partition_point(|&b| b <= y.min(self.h - 1)) - 1)
    }
}

#[derive(PartialEq)]
struct NativeRevision {
    files: Vec<(PathBuf, u64, Option<std::time::SystemTime>)>,
}

impl NativeRevision {
    fn read(original: &Path) -> Self {
        let set = mosaic::set_path(original);
        let mut files = Vec::new();
        let paths = std::fs::read_dir(&set).into_iter().flatten().flatten().map(|e| e.path());
        for path in paths.chain(std::iter::once(original.to_owned())) {
            if let Ok(m) = path.metadata() {
                files.push((path, m.len(), m.modified().ok()));
            }
        }
        files.sort_unstable();
        Self { files }
    }
}

#[derive(Default)]
struct NativeState {
    reader: Option<Arc<mosaic::Mosaic>>,
    grid: Option<Arc<Grid>>,
    revision: Option<NativeRevision>,
    failed_at: Option<std::time::Instant>,
    /// The decoded tiles (each a map of its own, with its halved copies) and when each was last used.
    tiles: HashMap<usize, (crate::memcap::Cached<Map>, u64)>,
    bytes: usize,
    tick: u64,
    /// The tiles to read, the latest asked for last (it is read first).
    queue: Vec<usize>,
    worker: bool,
}

/// A copy of a map at the full size of its data: a set of tiles (`mosaic::Mosaic`), never read whole; a background thread
/// decodes the tiles that the pictures ask for and keeps the ones used last in the shared cache.
struct Native {
    original: PathBuf,
    /// The width of the finest detail measured everywhere on it, when it is less than its size (a copy of the Earth whose
    /// gaps are filled at a finer size than the rest has).
    measured: Option<usize>,
    span: Option<(f32, f32)>,
    budget: usize,
    state: Mutex<NativeState>,
}

impl Native {
    fn new(original: PathBuf, measured: Option<usize>) -> Native {
        Native { original, measured, span: None, budget: crate::memcap::bytes() as usize, state: Mutex::new(NativeState::default()) }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, NativeState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The tiles read so far, for a disc `need` pixels round; the first ask opens the set in the background.
    fn view(self: &Arc<Self>, meta: &Meta, band: Band, need: f64) -> Option<NativeView> {
        let st = self.state();
        let Some(grid) = st.grid.clone() else {
            drop(st);
            self.ask(&[], &[], meta, band);
            return None;
        };
        let tiles = (0..grid.n * grid.n).map(|k| st.tiles.get(&k).and_then(|t| t.0.get())).collect();
        drop(st);
        let touched = (0..grid.n * grid.n).map(|_| AtomicBool::new(false)).collect();
        let texel = TAU / self.measured.unwrap_or(grid.w).min(grid.w) as f64;
        Some(NativeView { native: self.clone(), meta: meta.clone(), band, lod: Map::lod_for(grid.w as f64 / need), texel, grid, tiles, touched })
    }

    /// Marks the tiles `used` as used now and queues the tiles `wanted` that are not read yet (starting the reader when it is
    /// not running).
    fn ask(self: &Arc<Self>, wanted: &[usize], used: &[usize], meta: &Meta, band: Band) {
        let mut st = self.state();
        if st.failed_at.is_some_and(|at| at.elapsed() < std::time::Duration::from_secs(1)) {
            return;
        }
        for k in used {
            st.tick += 1;
            let tick = st.tick;
            if let Some(t) = st.tiles.get_mut(k) {
                t.0.touch();
                t.1 = tick;
            }
        }
        for &k in wanted {
            if st.grid.as_ref().is_none_or(|g| k >= g.n * g.n) {
                continue;
            }
            if !st.tiles.get(&k).is_some_and(|t| t.0.present()) {
                st.queue.retain(|&q| q != k);
                st.queue.push(k);
            }
        }
        let over = st.queue.len().saturating_sub(NATIVE_QUEUE);
        st.queue.drain(..over);
        if st.worker || (st.grid.is_some() && st.queue.is_empty()) {
            return;
        }
        let Some(reader) = Reader::try_start() else { return };
        st.worker = true;
        drop(st);
        let (me, mut meta) = (self.clone(), meta.clone());
        if let Some((lo, hi)) = self.span {
            (meta.kmin, meta.kmax) = (lo, hi);
        }
        let spawned = std::thread::Builder::new().name("map-native".into()).spawn(move || {
            let _reader = reader;
            me.work(&meta, band);
        });
        if spawned.is_err() {
            self.state().worker = false;
        }
    }

    /// The reader: opens the set, then decodes the queued tiles one by one until none is left.
    fn work(&self, meta: &Meta, band: Band) {
        let fail = |e: String, revision: Option<NativeRevision>| {
            eprintln!("note: the copy at the full size of the data {} cannot be read ({}): the finer copy stands in", self.original.display(), e);
            let mut st = self.state();
            *st = NativeState { revision: revision.or_else(|| st.revision.take()), failed_at: Some(std::time::Instant::now()), ..NativeState::default() };
        };
        if self.state().reader.is_none() {
            let revision = NativeRevision::read(&self.original);
            {
                let mut st = self.state();
                if st.failed_at.is_some() && st.revision.as_ref() == Some(&revision) {
                    st.failed_at = Some(std::time::Instant::now());
                    st.worker = false;
                    return;
                }
                st.failed_at = None;
            }
            // a copy that is not a set of tiles would have to be decoded whole: it is not used
            let Some((set, _)) = mosaic::whole_set(&self.original) else { return fail("it is not a whole JPEG XL set".into(), Some(revision)) };
            match mosaic::Mosaic::open(&set) {
                Ok(m) => {
                    let (bx, by) = m.grid();
                    let grid = Grid { w: m.layout().width, h: m.layout().height, n: bx.len() - 1, bx: bx.to_vec(), by: by.to_vec() };
                    let mut st = self.state();
                    st.revision = Some(revision);
                    st.grid = Some(Arc::new(grid));
                    st.reader = Some(Arc::new(m));
                }
                Err(e) => return fail(e.to_string(), Some(revision)),
            }
        }
        loop {
            let (reader, grid, k) = {
                let mut st = self.state();
                let Some(k) = st.queue.pop() else {
                    st.worker = false;
                    return;
                };
                if st.tiles.get(&k).is_some_and(|t| t.0.present()) {
                    continue;
                }
                (st.reader.clone().expect("the set is open"), st.grid.clone().expect("the set is open"), k)
            };
            let (i, j) = (k % grid.n, k / grid.n);
            let pixels = (grid.bx[i + 1] - grid.bx[i]) * (grid.by[j + 1] - grid.by[j]);
            let scratch = map_memory(pixels, reader.layout());
            let map = match reader.read_tile(k).and_then(|data| tile_map(&grid, reader.layout(), k, data, meta, band)) {
                Ok(m) => Arc::new(m),
                Err(e) => return fail(e.to_string(), None),
            };
            drop(scratch);
            let mut st = self.state();
            st.tick += 1;
            let (tick, size) = (st.tick, map.bytes());
            if let Some((gone, _)) = st.tiles.insert(k, (crate::memcap::Cached::new(&map, size), tick)) {
                st.bytes -= gone.bytes();
            }
            st.bytes += size;
            while st.bytes > self.budget && st.tiles.len() > 1 {
                let Some(oldest) = st.tiles.iter().filter(|(&t, _)| t != k).min_by_key(|(_, e)| e.1).map(|(&t, _)| t) else { break };
                if let Some((gone, _)) = st.tiles.remove(&oldest) {
                    st.bytes -= gone.bytes();
                }
            }
        }
    }
}

/// Tile `k` of a copy at the full size of a map's data as a map of its own (in the scale of the map).
fn tile_map(grid: &Grid, l: &mosaic::Layout, k: usize, data: Vec<u8>, meta: &Meta, band: Band) -> io::Result<Map> {
    let (i, j) = (k % grid.n, k / grid.n);
    let (w, h) = (grid.bx[i + 1] - grid.bx[i], grid.by[j + 1] - grid.by[j]);
    let bad = |m: &str| io::Error::new(io::ErrorKind::InvalidData, m.to_string());
    if band == Band::Elev {
        if l.bits != 16 || l.channels != 1 {
            return Err(bad("a relief map has one channel of 16 bit samples"));
        }
        return Ok(Map::new_wide(w, h, data.chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]])).collect(), meta.kmax - meta.kmin, meta.kmin));
    }
    if l.bits != 8 {
        return Err(bad("the map has not 8 bit samples"));
    }
    let (data, ch) = match l.channels {
        1 | 3 => (data, l.channels),
        2 => (data.chunks_exact(2).map(|p| p[0]).collect(), 1),
        4 => (data.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]).collect(), 3),
        _ => return Err(bad("the map has a strange number of channels")),
    };
    Ok(if band.linear() { Map::new(w, h, ch, data, false, meta.kmax - meta.kmin, meta.kmin) } else { Map::new(w, h, ch, data, true, meta.rmax, 0.0) })
}

/// The tiles of a copy at the full size of a map's data that were read when a picture began, and the ones it looked for.
struct NativeView {
    native: Arc<Native>,
    meta: Meta,
    band: Band,
    grid: Arc<Grid>,
    tiles: Vec<Option<Arc<Map>>>,
    touched: Vec<AtomicBool>,
    lod: f32,
    texel: f64,
}

impl NativeView {
    /// A texel of the full size, from whichever tile has it (`None` when that tile is not read).
    fn texel_at(&self, x: i64, y: i64) -> Option<[f32; 3]> {
        let g = &self.grid;
        let (x, y) = (x.rem_euclid(g.w as i64) as usize, y.clamp(0, g.h as i64 - 1) as usize);
        let (i, j) = g.tile_of(x, y);
        let k = j * g.n + i;
        self.touched[k].store(true, Ordering::Relaxed);
        self.tiles[k].as_ref().map(|t| t.texel0(x - g.bx[i], y - g.by[j]))
    }

    fn lookup(&self, lon: f64, lat: f64) -> Option<([f32; 3], f64)> {
        let g = &self.grid;
        let u = (lon / TAU + 0.5).rem_euclid(1.0);
        let v = (0.5 - lat / std::f64::consts::PI).clamp(0.0, 1.0);
        let (x, y) = (u * g.w as f64, v * g.h as f64);
        let (i, j) = g.tile_of(x as usize, y as usize);
        let k = j * g.n + i;
        self.touched[k].store(true, Ordering::Relaxed);
        let tile = self.tiles[k].as_ref()?;
        let (tw, th) = tile.size();
        let (lu, lv) = ((x - g.bx[i] as f64) / tw as f64, (y - g.by[j] as f64) / th as f64);
        if self.lod >= 1.0 {
            return Some((tile.lookup_uv(lu, lv, self.lod, false), self.texel));
        }
        // the full size: the four texels around the point, across the edges of the tiles (and round the map)
        let (fx, fy) = (x - 0.5, y - 0.5);
        let (x0, y0) = (fx.floor(), fy.floor());
        let (tx, ty) = ((fx - x0) as f32, (fy - y0) as f32);
        let (x0, y0) = (x0 as i64, y0 as i64);
        let own = |dx: i64, dy: i64| tile.texel0((x0 + dx - g.bx[i] as i64).clamp(0, tw as i64 - 1) as usize, (y0 + dy - g.by[j] as i64).clamp(0, th as i64 - 1) as usize);
        let at = |dx: i64, dy: i64| self.texel_at(x0 + dx, y0 + dy).unwrap_or_else(|| own(dx, dy));
        let (a, b, c, d) = (at(0, 0), at(1, 0), at(0, 1), at(1, 1));
        let mut out = [0.0f32; 3];
        for n in 0..3 {
            out[n] = (a[n] * (1.0 - tx) + b[n] * tx) * (1.0 - ty) + (c[n] * (1.0 - tx) + d[n] * tx) * ty;
        }
        if self.lod > 1e-3 {
            let half = tile.lookup_uv(lu, lv, 1.0, false);
            for n in 0..3 {
                out[n] += (half[n] - out[n]) * self.lod;
            }
        }
        Some((out, self.texel))
    }
}

impl Drop for NativeView {
    fn drop(&mut self) {
        let touched: Vec<usize> = (0..self.touched.len()).filter(|&k| self.touched[k].load(Ordering::Relaxed)).collect();
        let (used, wanted): (Vec<usize>, Vec<usize>) = touched.into_iter().partition(|&k| self.tiles[k].is_some());
        if !used.is_empty() || !wanted.is_empty() {
            self.native.ask(&wanted, &used, &self.meta, self.band);
        }
    }
}

fn map_memory(pixels: usize, layout: &mosaic::Layout) -> crate::memcap::Hold {
    let bytes = pixels * layout.channels * (layout.bits as usize / 8);
    let copies = if layout.bits == 16 || layout.channels.is_multiple_of(2) { bytes } else { bytes / 3 };
    crate::memcap::reserve(crate::memcap::Work::Data, bytes + copies)
}

fn load(dir: &Path, meta: &Meta, band: Band) -> io::Result<Map> {
    let original = dir.join(&meta.file);
    let _memory = match mosaic::whole_set(&original) {
        Some((_, index)) => map_memory(index.layout.width * index.layout.height, &index.layout),
        None => {
            let png = png::Decoder::new(io::BufReader::new(std::fs::File::open(&original)?)).read_info().map_err(io::Error::other)?;
            crate::memcap::reserve(crate::memcap::Work::Data, 2 * png.output_buffer_size())
        }
    };
    if band == Band::Elev {
        let (w, h, data) = read_wide(&original)?;
        return Ok(Map::new_wide(w, h, data, meta.kmax - meta.kmin, meta.kmin));
    }
    let (w, h, ch, data) = match mosaic::whole_set(&original) {
        Some((set, _)) => {
            let m = mosaic::Mosaic::open(&set)?;
            let l = m.layout().clone();
            if l.bits != 8 {
                return Err(io::Error::new(io::ErrorKind::InvalidData, "the map has not 8 bit samples"));
            }
            (l.width, l.height, l.channels, m.read_all()?)
        }
        None => read_png(&original)?,
    };
    let thermal = band.linear();
    let (data, ch) = match ch {
        1 | 3 => (data, ch),
        2 => (data.chunks_exact(2).map(|p| p[0]).collect(), 1),
        4 => (data.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]).collect(), 3),
        _ => return Err(io::Error::new(io::ErrorKind::InvalidData, "the map has a strange number of channels")),
    };
    Ok(if thermal { Map::new(w, h, ch, data, false, meta.kmax - meta.kmin, meta.kmin) } else { Map::new(w, h, ch, data, true, meta.rmax, 0.0) })
}

/// A map of 16 bit samples of one channel (a relief map): from its JPEG XL set or from the PNG file it was made as.
fn read_wide(path: &Path) -> io::Result<(usize, usize, Vec<u16>)> {
    let bad = |m: &str| io::Error::new(io::ErrorKind::InvalidData, m.to_string());
    if let Some((set, _)) = mosaic::whole_set(path) {
        let m = mosaic::Mosaic::open(&set)?;
        let l = m.layout().clone();
        if l.bits != 16 || l.channels != 1 {
            return Err(bad("a relief map has one channel of 16 bit samples"));
        }
        let data = m.read_all()?.chunks_exact(2).map(|b| u16::from_le_bytes([b[0], b[1]])).collect();
        return Ok((l.width, l.height, data));
    }
    let mut reader = png::Decoder::new(io::BufReader::new(std::fs::File::open(path)?)).read_info().map_err(|e| bad(&e.to_string()))?;
    let mut buf = vec![0u8; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).map_err(|e| bad(&e.to_string()))?;
    if info.bit_depth != png::BitDepth::Sixteen || info.color_type != png::ColorType::Grayscale {
        return Err(bad("a relief map has one channel of 16 bit samples"));
    }
    buf.truncate(info.buffer_size());
    Ok((info.width as usize, info.height as usize, buf.chunks_exact(2).map(|b| u16::from_be_bytes([b[0], b[1]])).collect()))
}

/// A map that is still a PNG file (the libjxl tools were not there to store it as JPEG XL).
fn read_png(path: &Path) -> io::Result<(usize, usize, usize, Vec<u8>)> {
    let bad = |m: &str| io::Error::new(io::ErrorKind::InvalidData, m.to_string());
    let mut reader = png::Decoder::new(io::BufReader::new(std::fs::File::open(path)?)).read_info().map_err(|e| bad(&e.to_string()))?;
    let mut buf = vec![0u8; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).map_err(|e| bad(&e.to_string()))?;
    if info.bit_depth != png::BitDepth::Eight {
        return Err(bad("the map has not 8 bit samples"));
    }
    buf.truncate(info.buffer_size());
    let ch = match info.color_type {
        png::ColorType::Grayscale => 1,
        png::ColorType::GrayscaleAlpha => 2,
        png::ColorType::Rgb => 3,
        png::ColorType::Rgba => 4,
        png::ColorType::Indexed => return Err(bad("an indexed map")),
    };
    Ok((info.width as usize, info.height as usize, ch, buf))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The elements of the table are the ones of the kernel `data/spice/pck00011.tpc` (IAU 2009), which has them for every
    /// body, its radii too.
    #[test]
    fn the_rotation_elements_and_radii_are_those_of_the_planetary_constants_kernel() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("data/spice/pck00011.tpc");
        let Ok(text) = std::fs::read_to_string(&path) else {
            eprintln!("skipped: the planetary constants kernel is not downloaded");
            return;
        };
        let text = text.replace("D+", "e+").replace("D-", "e-");
        let values = |id: i32, what: &str| -> Vec<f64> {
            let key = format!("BODY{}_{}", id, what);
            let at = text.find(&key).unwrap_or_else(|| panic!("{} is not in the kernel", key));
            let rest = &text[at + key.len()..];
            let open = rest.find('(').expect("an opening bracket");
            let close = rest.find(')').expect("a closing bracket");
            rest[open + 1..close].split_whitespace().map(|v| v.parse().unwrap_or_else(|_| panic!("{} is not a number", v))).collect()
        };
        let ids = [(Body::Sun, 10), (Body::Mercury, 199), (Body::Venus, 299), (Body::Earth, 399), (Body::Moon, 301), (Body::Phobos, 401), (Body::Deimos, 402), (Body::Jupiter, 599), (Body::Io, 501), (Body::Europa, 502), (Body::Ganymede, 503), (Body::Callisto, 504), (Body::Saturn, 699), (Body::Titan, 606), (Body::Uranus, 799), (Body::Neptune, 899)];
        let smaller = [(Body::Ceres, 2_000_001), (Body::Vesta, 2_000_004), (Body::Pluto, 999), (Body::Charon, 901), (Body::Mimas, 601), (Body::Enceladus, 602), (Body::Tethys, 603), (Body::Dione, 604), (Body::Rhea, 605), (Body::Iapetus, 608), (Body::Phoebe, 609), (Body::Ariel, 701), (Body::Umbriel, 702), (Body::Titania, 703), (Body::Oberon, 704), (Body::Miranda, 705), (Body::Triton, 801)];
        assert_eq!(ids.len() + smaller.len(), Body::ALL.len(), "every body is checked");
        for (body, id) in ids.into_iter().chain(smaller) {
            assert_eq!(crate::astro::SMALL_BODIES.iter().find(|b| b.0 == id).map_or(body.name(), |b| b.1), body.name(), "the sky model names {} as its row", id);
            let r = body.row();
            let (ra, dec, pm, radii) = (values(id, "POLE_RA"), values(id, "POLE_DEC"), values(id, "PM"), values(id, "RADII"));
            assert!((ra[0] - r.ra[0]).abs() < 1e-6 && (ra[1] - r.ra[1]).abs() < 1e-9, "{} pole ra {:?} {:?}", r.name, ra, r.ra);
            assert!((dec[0] - r.dec[0]).abs() < 1e-6 && (dec[1] - r.dec[1]).abs() < 1e-9, "{} pole dec {:?} {:?}", r.name, dec, r.dec);
            assert!((pm[0] - r.pm[0]).abs() < 1e-6 && (pm[1] - r.pm[1]).abs() < 1e-9, "{} prime meridian {:?} {:?}", r.name, pm, r.pm);
            for k in 0..3 {
                assert!((radii[k] - r.axes[k]).abs() < 1e-6, "{} radius {} {:?} {:?}", r.name, k, radii, r.axes);
            }
        }
    }

    fn checks() -> Map {
        // 4 x 2 pixels: grey levels of the byte, so that the decoded values are easy to tell
        Map::new(4, 2, 1, vec![0, 64, 128, 255, 255, 128, 64, 0], true, 1.0, 0.0)
    }

    #[test]
    fn a_map_decodes_its_gamma_wraps_round_in_longitude_and_stops_at_the_poles() {
        let m = checks();
        let lut = gamma_lut();
        // the middle of the first pixel (longitude -135, latitude +45 degrees)
        let a = m.lookup(-135.0 * DEG, 45.0 * DEG, 0.0)[0];
        assert!((a - lut[0]).abs() < 1e-6, "{}", a);
        let b = m.lookup(135.0 * DEG, 45.0 * DEG, 0.0)[0];
        assert!((b - lut[255]).abs() < 1e-6, "{}", b);
        // halfway between the last pixel and the first one is a seam that is closed: the two are mixed
        let seam = m.lookup(180.0 * DEG, 45.0 * DEG, 0.0)[0];
        assert!((seam - (lut[0] + lut[255]) * 0.5).abs() < 1e-6, "{}", seam);
        assert!((m.lookup(-180.0 * DEG, 45.0 * DEG, 0.0)[0] - seam).abs() < 1e-6);
        // the poles repeat the row at the edge instead of reading beyond it
        assert!((m.lookup(-135.0 * DEG, 90.0 * DEG, 0.0)[0] - lut[0]).abs() < 1e-6);
        assert!((m.lookup(-135.0 * DEG, -90.0 * DEG, 0.0)[0] - lut[255]).abs() < 1e-6);
    }

    #[test]
    fn a_halved_copy_of_a_map_averages_the_light_not_the_bytes() {
        // a 128 x 64 map of black and white pixels in a checker pattern: its halved copy is the mean light, 0.5
        let mut data = vec![0u8; 128 * 64];
        for (i, v) in data.iter_mut().enumerate() {
            *v = if (i % 128 + i / 128) % 2 == 0 { 0 } else { 255 };
        }
        let m = Map::new(128, 64, 1, data, true, 1.0, 0.0);
        let half = m.lookup_uv(0.3, 0.4, 1.0, true)[0];
        assert!((half - 0.5).abs() < 0.02, "{}", half);
        // the byte in the middle (128) would have been 0.22
        assert!(half > 0.4);
    }

    #[test]
    fn a_temperature_map_is_linear_in_kelvin() {
        let m = Map::new(2, 2, 1, vec![0, 255, 0, 255], false, 150.0, 180.0);
        assert!((m.lookup_uv(0.25, 0.5, 0.0, true)[0] - 180.0).abs() < 1e-3);
        assert!((m.lookup_uv(0.75, 0.5, 0.0, true)[0] - 330.0).abs() < 1e-3);
    }

    #[test]
    fn the_library_lists_the_maps_of_the_json_and_says_what_it_has() {
        let dir = std::env::temp_dir().join(format!("marsrover_bodies_{}", std::process::id()));
        let maps = dir.join("bodies").join("maps");
        std::fs::create_dir_all(&maps).unwrap();
        std::fs::write(
            maps.join("bodies.json"),
            r#"{"version":1,"gamma":2.2,"bodies":{"earth":{"vis":{"file":"earth_vis.png","mean":[0.3,0.35,0.4],"rmax":1.02,"real":true,"note":"x"},
            "tday":{"file":"earth_tday.png","mean":267.0,"kmin":180.0,"kmax":330.0,"real":true,"note":"y"}},"jupiter":{"nir":{"file":"j.png","mean":0.6,"rmax":1.3,"k":0.9,"real":false,"note":"z"}}}}"#,
        )
        .unwrap();
        let lib = Library::open(&dir);
        assert!(lib.has(Body::Earth) && lib.has(Body::Jupiter) && !lib.has(Body::Moon));
        assert_eq!(lib.mean(Body::Earth, Band::Vis), [0.3, 0.35, 0.4]);
        assert_eq!(lib.mean(Body::Jupiter, Band::Nir), [0.6; 3]);
        assert_eq!(lib.meta(Body::Jupiter, Band::Nir).unwrap().k, Some(0.9));
        assert_eq!(lib.meta(Body::Earth, Band::TDay).unwrap().kmin, 180.0);
        assert_eq!(lib.mean(Body::Moon, Band::Vis), [0.12; 3]);
        // a map that is not on the disk is never there, and says so once
        assert!(lib.map(Body::Moon, Band::Vis).is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_png_map_is_read_when_it_was_not_stored_as_jpeg_xl() {
        let dir = std::env::temp_dir().join(format!("marsrover_bodies_png_{}", std::process::id()));
        let maps = dir.join("bodies").join("maps");
        std::fs::create_dir_all(&maps).unwrap();
        let pixels: Vec<u8> = (0..8 * 4 * 3).map(|i| (i * 5 % 256) as u8).collect();
        crate::util::write_png(&maps.join("moon_vis.png"), 8, 4, 3, &pixels).unwrap();
        std::fs::write(maps.join("bodies.json"), r#"{"bodies":{"moon":{"vis":{"file":"moon_vis.png","mean":[0.1,0.1,0.1],"rmax":0.5,"real":true}}}}"#).unwrap();
        let lib = Library::open(&dir);
        let m = lib.map_now(Body::Moon, Band::Vis).unwrap();
        assert_eq!((m.size(), m.channels()), ((8, 4), 3));
        let v = m.lookup_uv(0.5 / 8.0, 0.5 / 4.0, 0.0, true);
        assert!((v[0] - gamma_lut()[pixels[0] as usize] * 0.5).abs() < 1e-6 && (v[2] - gamma_lut()[pixels[2] as usize] * 0.5).abs() < 1e-6, "{:?}", v);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Waits (at most 20 s) for what `get` gives to be there.
    fn ready(get: impl Fn() -> Option<Arc<Map>>) -> Arc<Map> {
        let t0 = std::time::Instant::now();
        loop {
            if let Some(m) = get() {
                return m;
            }
            assert!(t0.elapsed().as_secs() < 20, "the map was not read");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    #[test]
    fn the_finer_copy_of_a_map_is_read_only_for_a_disc_that_the_map_is_too_coarse_for_and_has_the_scale_of_the_map() {
        let dir = std::env::temp_dir().join(format!("marsrover_bodies_fine_{}", std::process::id()));
        let maps = dir.join("bodies").join("maps");
        std::fs::create_dir_all(&maps).unwrap();
        crate::util::write_png(&maps.join("moon_vis.png"), 8, 4, 1, &[200u8; 32]).unwrap();
        crate::util::write_png(&maps.join("moon_fine_vis.png"), 32, 16, 1, &[100u8; 512]).unwrap();
        std::fs::write(maps.join("bodies.json"), r#"{"bodies":{"moon":{"vis":{"file":"moon_vis.png","fine":"moon_fine_vis.png","mean":0.1,"rmax":0.5,"real":true}},
            "mercury":{"vis":{"file":"moon_vis.png","mean":0.1,"rmax":0.5,"real":true}}}}"#).unwrap();
        let lib = Library::open(&dir);
        // a disc of 8 pixels round or less: the map, and the finer copy is not even read
        assert_eq!(ready(|| lib.map_for(Body::Moon, Band::Vis, 8.0)).size(), (8, 4));
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert!(!lib.slots.lock().unwrap().contains_key(&(Body::Moon, Band::Vis, true)), "the finer copy was read for a small disc");
        // a larger one: the map until the copy is read, then the copy, decoded with the scale of the map
        let fine = ready(|| lib.map_for(Body::Moon, Band::Vis, 9.0).filter(|m| m.size().0 == 32));
        assert!((fine.lookup_uv(0.3, 0.6, 0.0, true)[0] - gamma_lut()[100] * 0.5).abs() < 1e-6);
        assert_eq!(lib.map(Body::Moon, Band::Vis).unwrap().size(), (8, 4), "the map itself stays");
        // a body without a finer copy keeps its map
        assert_eq!(ready(|| lib.map_for(Body::Mercury, Band::Vis, 1e6)).size(), (8, 4));
        // a copy that cannot be read leaves the map in its place
        std::fs::remove_file(maps.join("moon_fine_vis.png")).unwrap();
        let lib = Library::open(&dir);
        let _ = ready(|| lib.map(Body::Moon, Band::Vis));
        assert!(lib.map_for(Body::Moon, Band::Vis, 1e6).is_some());
        let t0 = std::time::Instant::now();
        while !matches!(lib.slots.lock().unwrap().get(&(Body::Moon, Band::Vis, true)), Some(Slot::Failed(_))) {
            assert!(t0.elapsed().as_secs() < 20);
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        assert_eq!(lib.map_for(Body::Moon, Band::Vis, 1e6).unwrap().size(), (8, 4));
        // and is read once it is there (made by `make data` while the game runs)
        crate::util::write_png(&maps.join("moon_fine_vis.png"), 32, 16, 1, &[100u8; 512]).unwrap();
        assert_eq!(ready(|| lib.map_for(Body::Moon, Band::Vis, 1e6).filter(|m| m.size().0 == 32)).size(), (32, 16));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A folder of the tests in `data/_work`, empty.
    fn work(name: &str) -> PathBuf {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("data/_work").join(format!("bodies_{}_{}", name, std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("bodies/maps")).unwrap();
        dir
    }

    fn write_png16(path: &Path, w: usize, h: usize, v: impl Fn(usize, usize) -> u16) {
        let mut enc = png::Encoder::new(std::io::BufWriter::new(std::fs::File::create(path).unwrap()), w as u32, h as u32);
        enc.set_color(png::ColorType::Grayscale);
        enc.set_depth(png::BitDepth::Sixteen);
        let data: Vec<u8> = (0..w * h).flat_map(|i| v(i % w, i / w).to_be_bytes()).collect();
        enc.write_header().unwrap().write_image_data(&data).unwrap();
    }

    /// A relief of the Moon of 8 by 4 pixels, all 1000 m, with a copy at the full size of its data of 64 by 32 whose texel
    /// (x, y) is `x + 64 y` m, stored as a set of tiles (`png` keeps it a PNG).
    fn native_relief(name: &str, png: bool) -> PathBuf {
        let dir = work(name);
        let maps = dir.join("bodies/maps");
        write_png16(&maps.join("moon_elev.png"), 8, 4, |_, _| 1000);
        write_png16(&maps.join("moon_native_elev.png"), 64, 32, |x, y| (x + 64 * y) as u16);
        std::fs::write(maps.join("bodies.json"), r#"{"bodies":{"moon":{"elev":{"file":"moon_elev.png","native":"moon_native_elev.png","mean":0.0,"kmin":0.0,"kmax":65535.0,"real":true}}}}"#).unwrap();
        if !png {
            let opts = crate::convert::Options { budget: mosaic::DEFAULT_BUDGET, jobs: 2, keep_source: false, tile_pixels: 300 };
            crate::convert::run(&dir, &["moon_native".to_string()], &opts, &|_| {});
            assert!(mosaic::whole_set(&maps.join("moon_native_elev.png")).is_some(), "the copy is a set");
        }
        dir
    }

    /// The point at the centre of texel (x, y) of a map `w` by `h`.
    fn centre(x: f64, y: f64, w: f64, h: f64) -> (f64, f64) {
        (((x + 0.5) / w - 0.5) * TAU, (0.5 - (y + 0.5) / h) * std::f64::consts::PI)
    }

    /// Waits (at most 20 s) for `done`.
    fn until(mut done: impl FnMut() -> bool) {
        let t0 = std::time::Instant::now();
        while !done() {
            assert!(t0.elapsed().as_secs() < 20, "it did not happen");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    #[test]
    fn the_copy_at_the_full_size_of_the_data_is_read_a_tile_at_a_time_in_the_background_and_the_map_stands_in_until_then() {
        if !crate::jxl::tools_available() {
            eprintln!("skipped: cjxl/djxl missing");
            return;
        }
        let dir = native_relief("native", false);
        let lib = Library::open(&dir);
        assert!(lib.has_native(Body::Moon, Band::Elev));
        let native = lib.native.get(&(Body::Moon, Band::Elev)).unwrap().clone();
        // a disc the map is fine enough for: the copy is not even opened
        let _ = ready(|| lib.map_for(Body::Moon, Band::Elev, 8.0));
        let s = lib.surface(Body::Moon, Band::Elev, 8.0).unwrap();
        assert!(!s.native() && s.lookup(0.3, 0.2)[0] == 1000.0);
        drop(s);
        std::thread::sleep(std::time::Duration::from_millis(50));
        assert!(native.state().grid.is_none() && !native.state().worker, "the copy was opened for a small disc");
        // a larger disc: the map until the tiles the picture looked at are read, then exactly the texels of the copy
        let (lon, lat) = centre(5.0, 3.0, 64.0, 32.0);
        let mut first = true;
        until(|| {
            let s = lib.surface(Body::Moon, Band::Elev, 64.0).unwrap();
            let (v, texel) = s.sample(lon, lat);
            if v[0] == 1000.0 {
                assert!(texel == TAU / 8.0, "the map stands in with its own texels");
                first = false;
                return false;
            }
            assert!(s.native() && (v[0] - (5.0 + 64.0 * 3.0)).abs() < 1e-2 && (texel - TAU / 64.0).abs() < 1e-12, "{:?} {}", v, texel);
            true
        });
        assert!(!first, "the map stood in while the copy was read");
        let st = native.state();
        let g = st.grid.clone().unwrap();
        assert!(g.n >= 2 && (g.w, g.h) == (64, 32), "the copy is in tiles");
        assert_eq!(st.tiles.keys().copied().collect::<Vec<_>>(), vec![0], "only the tile the picture looked at is read");
        drop(st);
        // between two tiles the texels of both are blended, once both are read
        let x = g.bx[1] as f64 - 0.5;
        let (lon, lat) = (((x + 0.5) / 64.0 - 0.5) * TAU, centre(0.0, 3.0, 64.0, 32.0).1);
        let want = x + 64.0 * 3.0;
        until(|| (lib.surface(Body::Moon, Band::Elev, 64.0).unwrap().lookup(lon, lat)[0] - want as f32).abs() < 1e-2);
        // every texel of the copy is reached
        until(|| {
            let s = lib.surface(Body::Moon, Band::Elev, 64.0).unwrap();
            (0..32).all(|y| (0..64).all(|x| {
                let (lon, lat) = centre(x as f64, y as f64, 64.0, 32.0);
                (s.lookup(lon, lat)[0] - (x + 64 * y) as f32).abs() < 1e-2
            }))
        });
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_tiles_of_the_copy_at_the_full_size_of_the_data_keep_within_their_memory_and_the_last_used_stay() {
        if !crate::jxl::tools_available() {
            eprintln!("skipped: cjxl/djxl missing");
            return;
        }
        let dir = native_relief("native_lru", false);
        let mut lib = Library::open(&dir);
        let tile = 64 * 32 * 2 / 4;
        Arc::get_mut(lib.native.get_mut(&(Body::Moon, Band::Elev)).unwrap()).unwrap().budget = 2 * tile + tile / 2;
        let native = lib.native.get(&(Body::Moon, Band::Elev)).unwrap().clone();
        let _ = ready(|| lib.map_for(Body::Moon, Band::Elev, 64.0));
        until(|| native.state().grid.is_some() || lib.surface(Body::Moon, Band::Elev, 64.0).is_some_and(|s| s.native()));
        let g = native.state().grid.clone().unwrap();
        // every tile once, in order; the one used last is kept, the bytes within the budget
        for k in 0..g.n * g.n {
            let (x, y) = (g.bx[k % g.n], g.by[k / g.n]);
            let (lon, lat) = centre(x as f64, y as f64, 64.0, 32.0);
            until(|| (lib.surface(Body::Moon, Band::Elev, 64.0).unwrap().lookup(lon, lat)[0] - (x + 64 * y) as f32).abs() < 1e-2);
            let st = native.state();
            assert!(st.tiles.contains_key(&k) && st.bytes <= native.budget.max(st.tiles.get(&k).unwrap().0.bytes()), "{} bytes", st.bytes);
            assert_eq!(st.bytes, st.tiles.values().map(|t| t.0.bytes()).sum::<usize>());
        }
        let st = native.state();
        assert!(st.tiles.len() < g.n * g.n, "{} of {} tiles kept", st.tiles.len(), g.n * g.n);
        drop(st);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn native_elevation_preserves_extrema_beyond_the_coarse_range() {
        if !crate::jxl::tools_available() {
            eprintln!("skipped: cjxl/djxl missing");
            return;
        }
        let dir = native_relief("native_span", false);
        let path = dir.join("bodies/maps/bodies.json");
        let mut meta: serde_json::Value = serde_json::from_slice(&std::fs::read(&path).unwrap()).unwrap();
        let entry = &mut meta["bodies"]["moon"]["elev"];
        entry["native_min"] = (-500).into();
        entry["native_max"] = 65035.into();
        std::fs::write(path, meta.to_string()).unwrap();
        let lib = Library::open(&dir);
        let _ = ready(|| lib.map_for(Body::Moon, Band::Elev, 8.0));
        let (lon, lat) = centre(5.0, 3.0, 64.0, 32.0);
        assert_eq!(lib.surface(Body::Moon, Band::Elev, 8.0).unwrap().lookup(lon, lat)[0], 1000.0);
        until(|| (lib.surface(Body::Moon, Band::Elev, 64.0).unwrap().lookup(lon, lat)[0] + 303.0).abs() < 0.01);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn native_tiles_can_arrive_or_be_repaired_while_the_library_is_open() {
        if !crate::jxl::tools_available() {
            eprintln!("skipped: cjxl/djxl missing");
            return;
        }
        let dir = native_relief("native_retry", false);
        let set = dir.join("bodies/maps/moon_native_elev.jxlset");
        let tile = set.join(mosaic::tile_name(mosaic::Index::read(&set).unwrap().depth, 0, 0));
        let bytes = std::fs::read(&tile).unwrap();
        let (lon, lat) = centre(5.0, 3.0, 64.0, 32.0);
        for damage in 0..3 {
            let hidden = dir.join("unfinished");
            match damage {
                0 => std::fs::rename(&set, &hidden).unwrap(),
                1 => std::fs::remove_file(&tile).unwrap(),
                _ => std::fs::write(&tile, vec![0; bytes.len()]).unwrap(),
            }
            let lib = Library::open(&dir);
            let native = &lib.native[&(Body::Moon, Band::Elev)];
            let _ = ready(|| lib.map_for(Body::Moon, Band::Elev, 64.0));
            let sample = || lib.surface(Body::Moon, Band::Elev, 64.0).unwrap().sample(lon, lat);
            until(|| {
                assert_eq!(sample().0[0], 1000.0);
                native.state().failed_at.is_some()
            });
            if damage == 0 {
                std::fs::rename(&hidden, &set).unwrap();
            } else {
                std::fs::write(&tile, &bytes).unwrap();
            }
            until(|| {
                let (v, texel) = sample();
                (v[0] - 197.0).abs() < 0.01 && (texel - TAU / 64.0).abs() < 1e-12
            });
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_copy_at_the_full_size_of_the_data_that_is_not_a_set_of_tiles_is_never_decoded_whole_and_the_map_stays() {
        let dir = native_relief("native_png", true);
        let lib = Library::open(&dir);
        let native = lib.native.get(&(Body::Moon, Band::Elev)).unwrap().clone();
        let _ = ready(|| lib.map_for(Body::Moon, Band::Elev, 64.0));
        until(|| {
            let _ = lib.surface(Body::Moon, Band::Elev, 64.0);
            native.state().failed_at.is_some()
        });
        let s = lib.surface(Body::Moon, Band::Elev, 64.0).unwrap();
        assert!(!s.native() && s.lookup(0.1, 0.1)[0] == 1000.0 && native.state().tiles.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_copy_at_the_full_size_of_the_data_no_larger_than_the_finer_copy_is_never_used() {
        if !crate::jxl::tools_available() {
            eprintln!("skipped: cjxl/djxl missing");
            return;
        }
        let dir = native_relief("native_small", false);
        let maps = dir.join("bodies/maps");
        write_png16(&maps.join("moon_fine_elev.png"), 64, 32, |_, _| 2000);
        std::fs::write(maps.join("bodies.json"), r#"{"bodies":{"moon":{"elev":{"file":"moon_elev.png","fine":"moon_fine_elev.png","native":"moon_native_elev.png","mean":0.0,"kmin":0.0,"kmax":65535.0,"real":true}}}}"#).unwrap();
        let lib = Library::open(&dir);
        let _ = ready(|| lib.map_for(Body::Moon, Band::Elev, 128.0).filter(|m| m.size().0 == 64));
        let t0 = std::time::Instant::now();
        while t0.elapsed().as_secs() < 3 {
            let s = lib.surface(Body::Moon, Band::Elev, 128.0).unwrap();
            assert!(!s.native() && s.lookup(0.3, 0.2)[0] == 2000.0, "the copy no finer than the finer map was used");
            drop(s);
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The sources of the maps (`tools/make_bodies.py`) and how many pixels round they are, whole (a GIBS layer of the Earth is
    /// in four quarters, of which the first is named); the bands derived from the visible map are with it.
    const SOURCES: &[(Body, &[Band], &str, usize)] = {
        const V: &[Band] = &[Band::Vis, Band::Nir, Band::Uv];
        &[
            (Body::Sun, &[Band::Vis, Band::Nir], "sun/sdo_hmi_continuum_4096.jxlset", 4096),
            (Body::Sun, &[Band::Uv], "sun/sdo_aia_1700_4096.jxlset", 4096),
            (Body::Mercury, V, "mercury/messenger_md3_color_665m.jxlset", 23040),
            (Body::Mercury, &[Band::Elev], "mercury/dem_messenger_665m.jxlset", 23040),
            (Body::Venus, &[Band::Radar], "venus/magellan_c3mdir_radar_2025m.jxlset", 18775),
            (Body::Venus, &[Band::Elev], "venus/dem_magellan_gtdr_4641m.jxlset", 8192),
            (Body::Venus, &[Band::Uv], "venus/akatsuki_uvi_20160505_151714.nc", 2880),
            (Body::Venus, &[Band::TDay, Band::TNight], "venus/akatsuki_lir_20160115_104625.nc", 1440),
            (Body::Earth, &[Band::Vis, Band::Uv], "earth/gibs_viirs_truecolor_20210621_16k_q0.jxlset", 16384),
            (Body::Earth, &[Band::Nir], "earth/gibs_viirs_swir_nir_red_20210621_16k_q0.jxlset", 16384),
            // where VIIRS saw no ground the Blue Marble fills in, at its own size
            (Body::Earth, &[Band::Vis, Band::Nir], "earth/bmng_topo_bathy_200403_21600x10800.jxlset", 21600),
            (Body::Earth, &[Band::TDay], "earth/gibs_viirs_bt_i5_day_20210621_16k_q0.jxlset", 16384),
            (Body::Earth, &[Band::TNight], "earth/gibs_viirs_bt_i5_night_20210621_16k_q0.jxlset", 16384),
            (Body::Earth, &[Band::Elev], "earth/dem_etopo_2022_60s.tif", 21600),
            (Body::Moon, V, "moon/lroc_color_poles_8k.jxlset", 8192),
            (Body::Moon, &[Band::Radar], "moon/minirf_s1_32ppd.img", 11520),
            (Body::Moon, &[Band::Elev], "moon/dem_lola_ldem_16.img", 5760),
            (Body::Phobos, V, "phobos/viking_mosaic_40ppd.jxlset", 14400),
            (Body::Phobos, &[Band::Elev], "phobos/dem_me_hrsc_2ppd.jxlset", 699),
            (Body::Deimos, V, "deimos/nasa3d_viking_deimos.jxlset", 1440),
            (Body::Jupiter, V, "jupiter/opal_2017a_f631n.jxlset", 3600),
            (Body::Io, V, "io/galileo_voyager_clrmerge_1km.jxlset", 11445),
            (Body::Europa, V, "europa/voyager_galileo_500m.jxlset", 19631),
            (Body::Ganymede, V, "ganymede/voyager_galileo_clr_1435m.jxlset", 11520),
            (Body::Callisto, V, "callisto/voyager_galileo_1km.jxlset", 15138),
            (Body::Saturn, V, "saturn/opal_2018a_f631n.jxlset", 1800),
            (Body::Titan, V, "titan/cassini_iss_938nm_4km.jxlset", 4040),
            (Body::Titan, &[Band::Radar], "titan/cassini_sar_hisar_128ppd.jxlset", 46080),
            (Body::Uranus, V, "uranus/opal_2014a_f547m.jxlset", 721),
            (Body::Neptune, V, "neptune/opal_2016a_f547m.jxlset", 721),
            (Body::Ceres, V, "ceres/dawn_fc_dlr_global_20ppd.jxlset", 7383),
            (Body::Ceres, &[Band::Elev], "ceres/dem_dawn_hamo_60ppd.jxlset", 21600),
            (Body::Vesta, V, "vesta/dawn_fc_hamo_global_74ppd.jxlset", 26704),
            (Body::Vesta, &[Band::Elev], "vesta/dem_dawn_hamo_48ppd.tif", 17280),
            (Body::Pluto, V, "pluto/new_horizons_global_300m.jxlset", 24888),
            (Body::Pluto, &[Band::Elev], "pluto/dem_new_horizons_300m.jxlset", 24888),
            (Body::Charon, V, "charon/new_horizons_global_300m.jxlset", 12693),
            (Body::Charon, &[Band::Elev], "charon/dem_new_horizons_300m.jxlset", 12693),
            (Body::Mimas, V, "mimas/cassini_pia17214.jxlset", 5760),
            (Body::Enceladus, V, "enceladus/cassini_global_110m.jxlset", 14401),
            (Body::Enceladus, &[Band::Elev], "enceladus/dem_cassini_bland_2019.tif", 720),
            (Body::Tethys, V, "tethys/cassini_global_293m.jxlset", 11520),
            (Body::Dione, V, "dione/cassini_voyager_global_154m.jxlset", 23040),
            (Body::Rhea, V, "rhea/cassini_voyager_global_417m.jxlset", 11520),
            (Body::Iapetus, V, "iapetus/cassini_voyager_global_783m.jxlset", 5760),
            (Body::Phoebe, V, "phoebe/cassini_pia07775.jxlset", 3228),
            (Body::Ariel, V, "ariel/voyager_jpl_1440.jxlset", 1440),
            (Body::Umbriel, V, "umbriel/voyager_jpl_1440.jxlset", 1440),
            (Body::Titania, V, "titania/voyager_jpl_1440.jxlset", 1440),
            (Body::Oberon, V, "oberon/voyager_jpl_1440.jxlset", 1440),
            (Body::Miranda, V, "miranda/voyager_jpl_1440.jxlset", 1440),
            (Body::Triton, V, "triton/voyager_jpl_1440.jxlset", 1440),
        ]
    };

    /// How many pixels round a map is (its JPEG XL set, else its PNG), not read.
    fn width_of(dir: &Path, name: &str) -> usize {
        let path = dir.join(name);
        if let Some((_, index)) = mosaic::whole_set(&path) {
            return index.layout.width;
        }
        let head = std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {}", path.display(), e));
        u32::from_be_bytes([head[16], head[17], head[18], head[19]]) as usize
    }

    /// Every map of real data is as fine as the largest disc of its body in the sky of Mars needs, at the narrowest view of the
    /// cameras (one arc second) over their widest picture (2048 pixels), or as the data it is made of are (no pixel of the data
    /// is left out where the disc needs it): the map itself, its finer copy or its copy at the full size of its data, which
    /// the disc takes when the map is too coarse for it (a source that fills the gaps of another counts as a source). The largest discs are those of 2025 to 2041 (every 4 days; the orbiters are as far as the ground from all
    /// but the moons of Mars, whose maps are their whole data); the Sun's map is the picture of its disc, as wide as it.
    #[test]
    fn every_map_is_as_fine_as_the_largest_disc_of_its_body_or_its_data_allow() {
        let data = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("data");
        let lib = Library::open(&data);
        let Ok(astro) = crate::astro::Astro::open(&data.join("spice")) else {
            eprintln!("SKIP: the SPICE kernels are not on this computer");
            return;
        };
        if lib.meta.is_empty() {
            eprintln!("SKIP: the maps of the bodies are not made");
            return;
        }
        // the sources are those of the table, as wide as it says
        let src = data.join("bodies");
        let mut have = Vec::new();
        for &(body, bands, file, whole) in SOURCES {
            let path = src.join(file);
            if !path.exists() {
                eprintln!("note: {} is not on this computer", file);
                continue;
            }
            if file.ends_with(".jxlset") {
                let w = mosaic::Index::read(&path).unwrap().layout.width * if file.contains("_16k_q") { 2 } else { 1 };
                assert_eq!(w, whole, "{}", file);
            }
            have.extend(bands.iter().map(|&b| (body, b, whole)));
        }
        for (&(body, band), m) in &lib.meta {
            assert!(!m.real || SOURCES.iter().any(|s| s.0 == body && s.1.contains(&band)), "the source of the real {} map of {} is in the table", band.key(), body.name());
        }
        // the largest discs
        let site = crate::env::Site { lon: 0.0, lat: 0.0, alt_m: 0.0 };
        let e = crate::astro::enu(site.lon, site.lat);
        let mut largest: HashMap<Body, f64> = HashMap::new();
        let (from, to) = (crate::clock::unix_from_ymdhms(2025, 1, 1, 0, 0, 0.0), crate::clock::unix_from_ymdhms(2041, 1, 1, 0, 0, 0.0));
        let mut t = from;
        while t < to {
            let snap = astro.snapshot(crate::clock::et_from_unix(t)).unwrap();
            for g in crate::sky::SkyModel::space(&site, &snap, &e, true, 1).globes {
                let a = largest.entry(g.body).or_insert(0.0);
                *a = a.max(g.angular_radius());
            }
            t += 4.0 * 86_400.0;
        }
        let px_per_rad = crate::game::RESOLUTIONS.iter().map(|r| r.0).max().unwrap() as f64 / crate::game::CameraView::FOV_MIN.to_radians();
        let (mut report, mut short) = (Vec::new(), Vec::new());
        for (body, band, whole) in have {
            let Some(m) = lib.meta(body, band) else { continue };
            let a = *largest.get(&body).unwrap_or_else(|| panic!("{} is in the sky", body.name()));
            let need = if body == Body::Sun { 2.0 * crate::globe::SUN_PICTURE_REACH * a } else { std::f64::consts::TAU * a } * px_per_rad;
            let finest = width_of(&lib.dir, &m.file)
                .max(lib.fine.get(&(body, band)).map_or(0, |f| width_of(&lib.dir, f)))
                .max(lib.native.get(&(body, band)).map_or(0, |n| width_of(&lib.dir, &n.original.to_string_lossy())));
            let want = need.min(whole as f64);
            report.push(format!("{} {}: need {:.0}, data {}, map {}", body.name(), band.key(), need, whole, finest));
            if (finest as f64) < 0.97 * want {
                short.push(format!("the {} map of {} is {} pixels round: its largest disc needs {:.0}, its data have {}", band.key(), body.name(), finest, need, whole));
            }
        }
        eprintln!("{}", report.join("\n"));
        assert!(short.is_empty(), "{}", short.join("\n"));
    }

}
