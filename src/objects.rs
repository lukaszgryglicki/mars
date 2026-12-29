//! Human-made objects on Mars: landers, rovers, wrecks and entry hardware.
//! Every object exists only from its landing date; rovers follow their real traverses
//! (NASA/JPL, CNSA via azmth.space, data/objects/traverse_*.json), ended missions stay where they stopped.

use crate::clock::parse_utc;
use crate::util::*;
use std::path::Path;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Rover,
    Helicopter,
    Lander,
    Wreck,
    Hardware,
    Depot,
}

impl Kind {
    pub fn label(self) -> &'static str {
        match self {
            Kind::Rover => "rover",
            Kind::Helicopter => "helicopter",
            Kind::Lander => "lander",
            Kind::Wreck => "wreck",
            Kind::Hardware => "entry hardware",
            Kind::Depot => "sample depot",
        }
    }
    /// One-letter map marker.
    pub fn glyph(self) -> char {
        match self {
            Kind::Rover => 'R',
            Kind::Helicopter => 'H',
            Kind::Lander => 'L',
            Kind::Wreck => 'W',
            Kind::Hardware => 'E',
            Kind::Depot => 'D',
        }
    }
    /// Powered machines are warm and radio-active while their mission lasts.
    pub fn powered(self) -> bool {
        matches!(self, Kind::Rover | Kind::Helicopter | Kind::Lander)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Model {
    RoverLarge,
    RoverMer,
    Sojourner,
    Zhurong,
    Ingenuity,
    Viking,
    Pathfinder,
    Phoenix,
    InSight,
    Mars3,
    Beagle2,
    PropM,
    Platform,
    Camera,
    Wreck,
    HeatShield,
    Backshell,
    DescentStage,
    Depot,
}

/// Primitive in object space: x forward, y left, z up, metres, origin on the ground below the centre.
#[derive(Clone, Copy, Debug)]
pub enum Shape {
    Box { c: [f32; 3], h: [f32; 3] },
    CylX { c: [f32; 3], r: f32, h: f32 },
    CylY { c: [f32; 3], r: f32, h: f32 },
    CylZ { c: [f32; 3], r: f32, h: f32 },
    Sphere { c: [f32; 3], r: f32 },
}

impl Shape {
    pub fn centre(&self) -> [f32; 3] {
        match *self {
            Shape::Box { c, .. } | Shape::CylX { c, .. } | Shape::CylY { c, .. } | Shape::CylZ { c, .. } | Shape::Sphere { c, .. } => c,
        }
    }
    pub(crate) fn inner_radius(&self) -> f32 {
        match *self {
            Shape::Box { h, .. } => h[0].min(h[1]).min(h[2]),
            Shape::CylX { r, h, .. } | Shape::CylY { r, h, .. } | Shape::CylZ { r, h, .. } => r.min(h),
            Shape::Sphere { r, .. } => r,
        }
    }

    /// Radius of a sphere around the centre that contains the shape.
    pub fn extent(&self) -> f32 {
        match *self {
            Shape::Box { h, .. } => (h[0] * h[0] + h[1] * h[1] + h[2] * h[2]).sqrt(),
            Shape::CylX { r, h, .. } | Shape::CylY { r, h, .. } | Shape::CylZ { r, h, .. } => (r * r + h * h).sqrt(),
            Shape::Sphere { r, .. } => r,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Material {
    Paint,
    Metal,
    Foil,
    Solar,
    Rubber,
    Fabric,
    Scorch,
}

impl Material {
    /// Relative radar return (metal 1.0).
    pub fn radar(self) -> f32 {
        match self {
            Material::Metal => 1.0,
            Material::Foil => 0.9,
            Material::Solar => 0.6,
            Material::Paint => 0.55,
            Material::Rubber => 0.2,
            Material::Fabric => 0.12,
            Material::Scorch => 0.05,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Part {
    pub shape: Shape,
    /// Clean linear albedo; the renderer dusts it with age.
    pub color: [f32; 3],
    pub mat: Material,
    /// Surface temperature above ambient while the machine is alive, kelvin.
    pub heat: f32,
}

const WHITE: [f32; 3] = [0.72, 0.72, 0.70];
const SILVER: [f32; 3] = [0.50, 0.50, 0.52];
const ALU: [f32; 3] = [0.42, 0.42, 0.43];
const BLACK: [f32; 3] = [0.04, 0.04, 0.04];
const SOLAR: [f32; 3] = [0.06, 0.08, 0.16];
const GOLD: [f32; 3] = [0.62, 0.42, 0.10];
const ORANGE: [f32; 3] = [0.80, 0.30, 0.12];
const SCORCH: [f32; 3] = [0.035, 0.03, 0.028];
const SHIELD: [f32; 3] = [0.12, 0.075, 0.05];

fn part(shape: Shape, color: [f32; 3], mat: Material) -> Part {
    Part { shape, color, mat, heat: 0.0 }
}
fn hot(mut p: Part, k: f32) -> Part {
    p.heat = k;
    p
}
fn bx(c: [f32; 3], h: [f32; 3]) -> Shape {
    Shape::Box { c, h }
}
fn cx(c: [f32; 3], r: f32, h: f32) -> Shape {
    Shape::CylX { c, r, h }
}
fn cy(c: [f32; 3], r: f32, h: f32) -> Shape {
    Shape::CylY { c, r, h }
}
fn cz(c: [f32; 3], r: f32, h: f32) -> Shape {
    Shape::CylZ { c, r, h }
}

struct Wheeled {
    len: f32,
    wid: f32,
    wheel_r: f32,
    six: bool,
    clearance: f32,
    body_h: f32,
    mast_h: f32,
    paint: [f32; 3],
    rtg: bool,
    wings: bool,
    deck: bool,
}

fn wheeled(w: &Wheeled) -> Vec<Part> {
    let mut v = Vec::new();
    let hw = w.wheel_r * 0.78;
    let top = w.clearance + w.body_h;
    v.push(hot(part(bx([0.0, 0.0, w.clearance + w.body_h / 2.0], [w.len / 2.0, w.wid * 0.32, w.body_h / 2.0]), w.paint, Material::Paint), 4.0));
    let xs: &[f32] = if w.six { &[0.34, 0.0, -0.40] } else { &[0.32, -0.32] };
    for &fx in xs {
        for s in [-1.0f32, 1.0] {
            v.push(part(cy([fx * w.len, s * (w.wid / 2.0 - hw), w.wheel_r], w.wheel_r, hw), ALU, Material::Metal));
        }
    }
    for s in [-1.0f32, 1.0] {
        v.push(part(bx([-0.03 * w.len, s * (w.wid / 2.0 - hw), w.wheel_r + 0.35 * w.clearance], [w.len * 0.38, 0.025 * w.wid, 0.025 * w.wid]), SILVER, Material::Metal));
    }
    if w.deck {
        v.push(part(bx([0.0, 0.0, top + 0.012], [w.len * 0.46, w.wid * 0.36, 0.012]), SOLAR, Material::Solar));
    }
    if w.wings {
        for s in [-1.0f32, 1.0] {
            v.push(part(bx([0.0, s * (w.wid * 0.32 + 0.45), top + 0.15], [w.len * 0.5, 0.45, 0.01]), SOLAR, Material::Solar));
        }
    }
    if w.mast_h > 0.0 {
        let (mx, my) = (0.30 * w.len, 0.18 * w.wid);
        v.push(part(cz([mx, my, top + w.mast_h / 2.0], 0.03 + 0.012 * w.mast_h, w.mast_h / 2.0), SILVER, Material::Metal));
        v.push(hot(part(bx([mx, my, top + w.mast_h + 0.07 * w.mast_h], [0.08 * w.mast_h, 0.2 * w.mast_h, 0.07 * w.mast_h]), WHITE, Material::Paint), 3.0));
    }
    if w.rtg {
        v.push(hot(part(cx([-0.5 * w.len - 0.1, 0.0, w.clearance + w.body_h * 0.55], w.body_h * 0.55, w.len * 0.16), BLACK, Material::Metal), 95.0));
    }
    v
}

fn legs(r: f32, h: f32, n: usize) -> Vec<Part> {
    let mut v = Vec::new();
    for i in 0..n {
        let a = std::f32::consts::TAU * i as f32 / n as f32;
        v.push(part(cz([r * a.cos(), r * a.sin(), h / 2.0], 0.04, h / 2.0), SILVER, Material::Metal));
        v.push(part(cz([r * a.cos(), r * a.sin(), 0.02], 0.16, 0.02), ALU, Material::Metal));
    }
    v
}

fn wreck(size: f32, seed: u64, n: usize) -> Vec<Part> {
    let mut r = Rng::new(seed);
    let mut v = vec![part(cz([0.0, 0.0, 0.002], size, 0.002), SCORCH, Material::Scorch)];
    for _ in 0..n {
        let a = r.f32() * std::f32::consts::TAU;
        let d = r.f32().sqrt() * size * 0.9;
        let s = 0.06 + r.f32() * 0.12 * size.max(2.0);
        let col = match r.below(4) {
            0 => SILVER,
            1 => GOLD,
            2 => BLACK,
            _ => WHITE,
        };
        v.push(part(bx([a.cos() * d, a.sin() * d, s * 0.4], [s, s * (0.3 + r.f32()), s * 0.4]), col, Material::Metal));
    }
    v
}

/// Builds the primitives of `model`; `size` is the characteristic diameter/radius where a model uses one.
pub fn build_parts(model: Model, size: f32, seed: u64) -> Vec<Part> {
    match model {
        Model::RoverLarge => wheeled(&Wheeled {
            len: 3.0,
            wid: 2.7,
            wheel_r: 0.26,
            six: true,
            clearance: 0.66,
            body_h: 0.55,
            mast_h: 1.0,
            paint: WHITE,
            rtg: true,
            wings: false,
            deck: false,
        }),
        Model::RoverMer => wheeled(&Wheeled {
            len: 1.6,
            wid: 2.2,
            wheel_r: 0.13,
            six: true,
            clearance: 0.3,
            body_h: 0.35,
            mast_h: 0.85,
            paint: GOLD,
            rtg: false,
            wings: false,
            deck: true,
        }),
        Model::Sojourner => wheeled(&Wheeled {
            len: 0.65,
            wid: 0.48,
            wheel_r: 0.065,
            six: true,
            clearance: 0.1,
            body_h: 0.17,
            mast_h: 0.0,
            paint: SILVER,
            rtg: false,
            wings: false,
            deck: true,
        }),
        Model::Zhurong => wheeled(&Wheeled {
            len: 1.8,
            wid: 1.6,
            wheel_r: 0.15,
            six: true,
            clearance: 0.35,
            body_h: 0.5,
            mast_h: 1.0,
            paint: WHITE,
            rtg: false,
            wings: true,
            deck: false,
        }),
        Model::Ingenuity => {
            let mut v = vec![
                hot(part(bx([0.0, 0.0, 0.38], [0.07, 0.07, 0.1]), GOLD, Material::Foil), 3.0),
                part(bx([0.0, 0.0, 0.52], [0.19, 0.14, 0.005]), SOLAR, Material::Solar),
                part(bx([0.0, 0.0, 0.62], [0.6, 0.02, 0.004]), BLACK, Material::Rubber),
                part(bx([0.0, 0.0, 0.74], [0.02, 0.6, 0.004]), BLACK, Material::Rubber),
            ];
            for sx in [-1.0f32, 1.0] {
                for sy in [-1.0f32, 1.0] {
                    v.push(part(cz([sx * 0.2, sy * 0.2, 0.19], 0.008, 0.19), SILVER, Material::Metal));
                }
            }
            v
        }
        Model::Viking => {
            let mut v = vec![
                hot(part(bx([0.0, 0.0, 1.0], [0.9, 0.6, 0.3]), SILVER, Material::Foil), 6.0),
                part(cz([-0.9, 0.3, 1.62], 0.5, 0.012), WHITE, Material::Metal),
                part(cz([-0.9, 0.3, 1.4], 0.03, 0.25), SILVER, Material::Metal),
                part(cz([0.2, -0.6, 2.0], 0.02, 0.9), SILVER, Material::Metal),
                hot(part(cz([-0.8, 0.8, 0.95], 0.2, 0.3), BLACK, Material::Metal), 40.0),
                hot(part(cz([-0.8, -0.8, 0.95], 0.2, 0.3), BLACK, Material::Metal), 40.0),
                part(cx([1.1, 0.0, 0.8], 0.03, 0.9), SILVER, Material::Metal),
            ];
            v.extend(legs(1.45, 0.8, 3));
            v
        }
        Model::Pathfinder => {
            let mut v = vec![hot(part(bx([0.0, 0.0, 0.3], [0.35, 0.35, 0.22]), SILVER, Material::Foil), 5.0), part(cz([0.0, 0.0, 0.95], 0.02, 0.45), SILVER, Material::Metal), part(bx([0.0, 0.0, 1.42], [0.06, 0.12, 0.06]), WHITE, Material::Paint)];
            for (dx, dy) in [(1.0f32, 0.0f32), (-1.0, 0.0), (0.0, 1.0), (0.0, -1.0)] {
                let (cxp, cyp) = (dx * 0.8, dy * 0.8);
                let (hx, hy) = if dx != 0.0 { (0.5, 0.4) } else { (0.4, 0.5) };
                v.push(part(bx([cxp, cyp, 0.04], [hx, hy, 0.015]), SOLAR, Material::Solar));
            }
            v
        }
        Model::Phoenix => {
            let mut v = vec![
                hot(part(cz([0.0, 0.0, 0.95], 1.1, 0.04), SILVER, Material::Metal), 3.0),
                hot(part(bx([0.0, 0.0, 1.2], [0.6, 0.4, 0.2]), WHITE, Material::Paint), 6.0),
                part(cz([0.0, 1.95, 1.05], 1.05, 0.01), SOLAR, Material::Solar),
                part(cz([0.0, -1.95, 1.05], 1.05, 0.01), SOLAR, Material::Solar),
                part(cz([0.7, -0.6, 1.55], 0.03, 0.7), SILVER, Material::Metal),
                part(bx([1.0, 0.3, 1.15], [0.8, 0.04, 0.04]), SILVER, Material::Metal),
            ];
            v.extend(legs(1.2, 0.9, 3));
            v
        }
        Model::InSight => {
            let mut v = vec![
                hot(part(cz([0.0, 0.0, 0.85], 0.8, 0.12), SILVER, Material::Metal), 4.0),
                part(cz([0.0, 1.65, 1.0], 1.1, 0.01), SOLAR, Material::Solar),
                part(cz([0.0, -1.65, 1.0], 1.1, 0.01), SOLAR, Material::Solar),
                part(Shape::Sphere { c: [2.8, -0.8, 0.0], r: 0.22 }, SILVER, Material::Foil),
                part(cz([3.0, 0.9, 0.05], 0.38, 0.04), ALU, Material::Metal),
                part(bx([2.6, 1.9, 0.1], [0.12, 0.2, 0.1]), WHITE, Material::Paint),
                part(cx([2.4, 1.9, 0.18], 0.02, 0.4), BLACK, Material::Rubber),
            ];
            v.extend(legs(0.9, 0.8, 3));
            v
        }
        Model::Mars3 => {
            let mut v = vec![part(Shape::Sphere { c: [0.0, 0.0, 0.5], r: 0.5 }, SILVER, Material::Metal)];
            for (dx, dy) in [(1.0f32, 0.0f32), (-1.0, 0.0), (0.0, 1.0), (0.0, -1.0)] {
                v.push(part(bx([dx * 0.6, dy * 0.6, 0.3], [0.45, 0.25, 0.01]), GOLD, Material::Foil));
            }
            v
        }
        Model::Beagle2 => vec![
            part(cz([0.0, 0.0, 0.1], 0.46, 0.06), BLACK, Material::Paint),
            part(bx([0.0, 0.0, 0.34], [0.44, 0.3, 0.01]), SOLAR, Material::Solar),
            part(bx([0.58, 0.0, 0.25], [0.3, 0.28, 0.01]), SOLAR, Material::Solar),
            part(bx([-0.55, 0.0, 0.18], [0.3, 0.28, 0.01]), SOLAR, Material::Solar),
            part(bx([0.0, 0.55, 0.12], [0.28, 0.3, 0.01]), SOLAR, Material::Solar),
        ],
        Model::PropM => vec![part(bx([0.0, 0.0, 0.04], [0.14, 0.12, 0.04]), SILVER, Material::Metal), part(bx([0.0, 0.14, 0.01], [0.16, 0.03, 0.01]), ALU, Material::Metal), part(bx([0.0, -0.14, 0.01], [0.16, 0.03, 0.01]), ALU, Material::Metal)],
        Model::Platform => {
            let mut v = vec![
                hot(part(bx([0.0, 0.0, 1.0], [1.6, 1.5, 0.25]), SILVER, Material::Foil), 5.0),
                part(bx([1.9, 0.0, 0.5], [1.0, 0.6, 0.02]), SILVER, Material::Metal),
                part(cz([-0.8, 0.0, 1.5], 0.45, 0.01), WHITE, Material::Metal),
            ];
            v.extend(legs(1.6, 0.8, 4));
            v
        }
        Model::Camera => vec![part(bx([0.0, 0.0, 0.1], [0.1, 0.1, 0.1]), WHITE, Material::Paint), part(cx([0.12, 0.0, 0.1], 0.04, 0.04), BLACK, Material::Rubber)],
        Model::Wreck => wreck(size.max(2.0), seed, 16),
        Model::DescentStage => {
            let mut v = wreck(size.max(3.0) * 1.2, seed, 12);
            v.push(part(bx([0.0, 0.0, 0.3], [size * 0.3, size * 0.25, 0.3]), BLACK, Material::Metal));
            v
        }
        Model::HeatShield => vec![part(cz([0.0, 0.0, 0.06], size * 0.5, 0.06), SHIELD, Material::Scorch), part(cz([0.0, 0.0, 0.14], size * 0.18, 0.04), SCORCH, Material::Scorch)],
        Model::Backshell => {
            let r = size * 0.5;
            vec![
                part(cz([0.0, 0.0, r * 0.45], r * 0.8, r * 0.45), WHITE, Material::Paint),
                part(cz([0.0, 0.0, r * 0.95], r * 0.35, r * 0.05), SILVER, Material::Metal),
                part(cz([r * 2.2, r * 1.3, 0.01], size * 2.6, 0.01), ORANGE, Material::Fabric),
                part(cz([r * 2.2, r * 1.3, 0.025], size * 1.9, 0.01), WHITE, Material::Fabric),
                part(cz([r * 2.2, r * 1.3, 0.04], size * 1.1, 0.01), ORANGE, Material::Fabric),
            ]
        }
        Model::Depot => {
            let mut v = Vec::new();
            for i in 0..10 {
                let (row, col) = ((i / 5) as f32, (i % 5) as f32);
                v.push(part(cx([col * 5.0 + 2.0 * (row % 2.0), row * 6.0, 0.04], 0.03, 0.12), SILVER, Material::Metal));
            }
            v
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Node {
    pub t: f64,
    pub lon: f64,
    pub lat: f64,
}

#[derive(Clone, Debug)]
pub struct Object {
    pub slug: String,
    pub name: String,
    pub agency: &'static str,
    pub kind: Kind,
    pub model: Model,
    /// Landing (or, for rovers with a traverse, starting) place, degrees east -180..180, planetocentric.
    pub lon: f64,
    pub lat: f64,
    pub t_start: f64,
    /// Last contact; `None` while the mission still runs.
    pub t_end: Option<f64>,
    /// Position or geometry is a best guess (wrecks never located, entry hardware).
    pub approx: bool,
    /// Heading while stationary, degrees clockwise from north.
    pub heading: f64,
    pub note: String,
    pub track: Vec<Node>,
    pub parts: Vec<Part>,
    pub radius: f32,
}

impl Object {
    pub fn exists_at(&self, t: f64) -> bool {
        t >= self.t_start
    }
    /// Powered, warm and still talking to Earth.
    pub fn active_at(&self, t: f64) -> bool {
        self.kind.powered() && t >= self.t_start && self.t_end.is_none_or(|e| t < e)
    }
    pub fn position_at(&self, t: f64) -> Option<(f64, f64)> {
        if t < self.t_start {
            return None;
        }
        let n = self.track.len();
        if n < 2 || t <= self.track[0].t {
            return Some((self.lon, self.lat));
        }
        let last = self.track[n - 1];
        if t >= last.t {
            return Some((last.lon, last.lat));
        }
        let i = self.track.partition_point(|p| p.t <= t).clamp(1, n - 1);
        let (a, b) = (self.track[i - 1], self.track[i]);
        let f = ((t - a.t) / (b.t - a.t).max(1e-6)).clamp(0.0, 1.0);
        Some((wrap180(a.lon + wrap180(b.lon - a.lon) * f), a.lat + (b.lat - a.lat) * f))
    }
    /// Direction of the latest significant motion, else the resting heading.
    pub fn heading_at(&self, t: f64) -> f64 {
        let n = self.track.len();
        if n < 2 || t <= self.track[0].t {
            return self.heading;
        }
        let i = self.track.partition_point(|p| p.t <= t).clamp(1, n - 1);
        let b = self.track[i];
        let mut j = i;
        let mut steps = 0;
        while j > 0 && steps < 400 {
            j -= 1;
            steps += 1;
            let a = self.track[j];
            let (d, brg) = dist_bearing(a.lon, a.lat, b.lon, b.lat);
            if d > 1.0 {
                return brg;
            }
        }
        self.heading
    }
}

/// An object resolved for a given time and observer.
#[derive(Clone, Copy, Debug)]
pub struct Placed {
    pub idx: usize,
    pub lon: f64,
    pub lat: f64,
    pub heading: f64,
    pub active: bool,
    pub age_s: f64,
    pub dist_m: f64,
    pub bearing: f64,
}

#[derive(Clone, Debug, Default)]
pub struct Catalog {
    pub items: Vec<Object>,
}

struct Row {
    slug: &'static str,
    name: &'static str,
    agency: &'static str,
    kind: Kind,
    model: Model,
    lat: f64,
    lon: f64,
    start: &'static str,
    end: Option<&'static str>,
    approx: bool,
    note: &'static str,
}

const fn row(slug: &'static str, name: &'static str, agency: &'static str, kind: Kind, model: Model, lat: f64, lon: f64, start: &'static str, end: Option<&'static str>, approx: bool, note: &'static str) -> Row {
    Row { slug, name, agency, kind, model, lat, lon, start, end, approx, note }
}

const ROWS: &[Row] = &[
    row("mars-2", "Mars 2 lander", "USSR", Kind::Wreck, Model::Wreck, -45.0, 47.0, "1971-11-27 13:19:00", None, true, "first human object on Mars; crashed, wreck never located"),
    row("mars-3", "Mars 3 lander", "USSR", Kind::Lander, Model::Mars3, -45.0, -158.0, "1971-12-02 13:50:35", Some("1971-12-02 13:52:30"), false, "first soft landing; silent after ~110 s"),
    row("prop-m", "PrOP-M mini-rover", "USSR", Kind::Rover, Model::PropM, -44.99987, -157.99982, "1971-12-02 13:50:35", Some("1971-12-02 13:52:30"), true, "ski-walker tethered to Mars 3, never drove"),
    row("mars-6", "Mars 6 lander", "USSR", Kind::Wreck, Model::Wreck, -23.9, -19.42, "1974-03-12 09:11:00", None, true, "contact lost during descent, crashed"),
    row("viking-1", "Viking 1 lander", "NASA", Kind::Lander, Model::Viking, 22.273, -47.946, "1976-07-20 11:53:06", Some("1982-11-11 12:00:00"), false, "Chryse Planitia; 2,245 sols of work"),
    row("viking-2", "Viking 2 lander", "NASA", Kind::Lander, Model::Viking, 47.6673, 134.2809, "1976-09-03 22:37:50", Some("1980-04-11 12:00:00"), false, "Utopia Planitia; 1,281 sols of work"),
    row("pathfinder", "Mars Pathfinder (Sagan Station)", "NASA", Kind::Lander, Model::Pathfinder, 19.13, -33.22, "1997-07-04 16:56:55", Some("1997-09-27 12:00:00"), false, "airbag landing in Ares Vallis"),
    row("sojourner", "Sojourner", "NASA", Kind::Rover, Model::Sojourner, 19.13, -33.22, "1997-07-06 12:00:00", Some("1997-09-27 12:00:00"), false, "first wheeled rover on Mars, 132 m driven"),
    row("mpl", "Mars Polar Lander and Deep Space 2", "NASA", Kind::Wreck, Model::Wreck, -76.0, 165.0, "1999-12-03 20:15:00", None, true, "lost on descent, never found; nominal site"),
    row("beagle-2", "Beagle 2", "ESA/UK", Kind::Lander, Model::Beagle2, 11.52879, 90.43139, "2003-12-25 02:45:00", Some("2003-12-25 02:45:00"), false, "landed intact, panels half open, never spoke"),
    row("spirit", "Spirit (MER-A)", "NASA", Kind::Rover, Model::RoverMer, -14.5658282, 175.4758369, "2004-01-04 04:35:00", Some("2010-03-22 12:00:00"), false, "Gusev crater; stuck in sand, 7.1 km driven"),
    row("opportunity", "Opportunity (MER-B)", "NASA", Kind::Rover, Model::RoverMer, -1.9487931, -5.525785, "2004-01-25 04:54:23", Some("2018-06-10 12:00:00"), false, "Meridiani Planum; 45.2 km driven"),
    row("phoenix", "Phoenix", "NASA", Kind::Lander, Model::Phoenix, 68.22, -125.75, "2008-05-25 23:53:44", Some("2008-11-02 12:00:00"), false, "arctic lander, touched water ice"),
    row("curiosity", "Curiosity (MSL)", "NASA", Kind::Rover, Model::RoverLarge, -4.589467, 137.441633, "2012-08-06 05:17:57", None, false, "Gale crater, climbing Mount Sharp"),
    row("schiaparelli", "Schiaparelli EDM", "ESA", Kind::Wreck, Model::Wreck, -2.07, -6.21, "2016-10-19 14:47:28", None, false, "crashed at ~150 m/s, Meridiani Planum"),
    row("insight", "InSight", "NASA", Kind::Lander, Model::InSight, 4.502, 135.623, "2018-11-26 19:52:59", Some("2022-12-15 12:00:00"), false, "Elysium Planitia; seismometer lander"),
    row("perseverance", "Perseverance (Mars 2020)", "NASA", Kind::Rover, Model::RoverLarge, 18.4446272, 77.4508857, "2021-02-18 20:43:48", None, false, "Jezero crater, collecting samples"),
    row("ingenuity", "Ingenuity helicopter", "NASA", Kind::Helicopter, Model::Ingenuity, 18.444863, 77.4510191, "2021-04-03 19:55:39", Some("2024-01-18 12:00:00"), false, "72 flights, grounded at Valinor Hills"),
    row("zhurong-platform", "Tianwen-1 landing platform", "CNSA", Kind::Lander, Model::Platform, 25.083318, 109.90844, "2021-05-14 23:18:00", Some("2022-05-18 12:00:00"), false, "Utopia Planitia; carried Zhurong"),
    row("zhurong", "Zhurong rover", "CNSA", Kind::Rover, Model::Zhurong, 25.083318, 109.90844, "2021-05-22 02:40:00", Some("2022-05-18 12:00:00"), false, "silent since 2022-05-18, 1.9 km driven"),
    row("tianwen-camera", "Tianwen-1 deployable camera", "CNSA", Kind::Lander, Model::Camera, 25.066, 109.925, "2021-06-01 12:00:00", Some("2021-06-01 14:00:00"), false, "took the rover selfie"),
    row("three-forks", "Three Forks sample depot", "NASA", Kind::Depot, Model::Depot, 18.4529, 77.4082, "2022-12-21 00:00:00", None, false, "ten sealed sample tubes, uncollected"),
];

/// (parent slug, model, name, size m, min/max distance m from parent, exact lat/lon if known).
type HardwareRow = (&'static str, Model, &'static str, f32, f64, f64, Option<(f64, f64)>);

const HARDWARE: &[HardwareRow] = &[
    ("pathfinder", Model::Backshell, "Pathfinder backshell and parachute", 2.65, 500.0, 1500.0, None),
    ("spirit", Model::HeatShield, "Spirit heat shield", 2.65, 800.0, 1500.0, None),
    ("spirit", Model::Backshell, "Spirit backshell and parachute", 2.65, 900.0, 2000.0, None),
    ("opportunity", Model::HeatShield, "Opportunity heat shield", 2.65, 300.0, 900.0, None),
    ("opportunity", Model::Backshell, "Opportunity backshell and parachute", 2.65, 900.0, 2000.0, None),
    ("phoenix", Model::HeatShield, "Phoenix heat shield", 2.65, 500.0, 1300.0, None),
    ("phoenix", Model::Backshell, "Phoenix backshell and parachute", 2.65, 600.0, 1500.0, None),
    ("curiosity", Model::HeatShield, "Curiosity heat shield", 4.5, 1000.0, 1800.0, None),
    ("curiosity", Model::Backshell, "Curiosity backshell and parachute", 4.5, 600.0, 1400.0, None),
    ("curiosity", Model::DescentStage, "Curiosity sky-crane crash site", 3.0, 500.0, 800.0, None),
    ("insight", Model::HeatShield, "InSight heat shield", 2.65, 700.0, 1500.0, None),
    ("insight", Model::Backshell, "InSight backshell and parachute", 2.65, 600.0, 1500.0, None),
    ("perseverance", Model::HeatShield, "Perseverance heat shield", 4.5, 1000.0, 1800.0, None),
    ("perseverance", Model::Backshell, "Perseverance backshell and parachute", 4.5, 0.0, 0.0, Some((18.465, 77.43))),
    ("perseverance", Model::DescentStage, "Perseverance sky-crane crash site", 3.0, 600.0, 900.0, None),
    ("zhurong-platform", Model::HeatShield, "Tianwen-1 heat shield", 3.4, 800.0, 1600.0, None),
    ("zhurong-platform", Model::Backshell, "Tianwen-1 backshell and parachute", 3.4, 800.0, 1800.0, None),
    ("schiaparelli", Model::HeatShield, "Schiaparelli heat shield", 2.4, 800.0, 1600.0, None),
    ("schiaparelli", Model::Backshell, "Schiaparelli backshell and parachute", 2.4, 1000.0, 2500.0, None),
];

fn slug_seed(s: &str) -> u64 {
    s.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ b as u64).wrapping_mul(0x0100_0000_01b3))
}

fn radius_of(parts: &[Part]) -> f32 {
    parts
        .iter()
        .map(|p| {
            let c = p.shape.centre();
            (c[0] * c[0] + c[1] * c[1] + c[2] * c[2]).sqrt() + p.shape.extent()
        })
        .fold(0.0, f32::max)
}

fn make(slug: &str, name: &str, agency: &'static str, kind: Kind, model: Model, lon: f64, lat: f64, t_start: f64, t_end: Option<f64>, approx: bool, size: f32, note: &str) -> Object {
    let seed = slug_seed(slug);
    let parts = build_parts(model, size, seed);
    let radius = radius_of(&parts);
    Object {
        slug: slug.to_string(),
        name: name.to_string(),
        agency,
        kind,
        model,
        lon,
        lat,
        t_start,
        t_end,
        approx,
        heading: (seed >> 20) as f64 % 360.0,
        note: note.to_string(),
        track: Vec::new(),
        parts,
        radius,
    }
}

impl Catalog {
    /// The built-in table of sites (no files needed). Rovers stay at their landing spot until `load` adds traverses.
    pub fn builtin() -> Catalog {
        let mut items: Vec<Object> = Vec::new();
        for r in ROWS {
            let t0 = parse_utc(r.start).expect("catalogue date");
            let t1 = r.end.map(|e| parse_utc(e).expect("catalogue date"));
            let size = if r.model == Model::Wreck { 6.0 } else { 0.0 };
            items.push(make(r.slug, r.name, r.agency, r.kind, r.model, r.lon, r.lat, t0, t1, r.approx, size, r.note));
        }
        for &(parent, model, name, size, dmin, dmax, exact) in HARDWARE {
            let Some(p) = items.iter().find(|o| o.slug == parent) else { continue };
            let slug = format!("{}-{}", parent, name.to_lowercase().replace(' ', "-"));
            let mut rng = Rng::new(slug_seed(&slug));
            let (lon, lat) = match exact {
                Some((la, lo)) => (lo, la),
                None => destination(p.lon, p.lat, rng.range(0.0, 360.0), rng.range(dmin, dmax)),
            };
            let kind = if model == Model::DescentStage { Kind::Wreck } else { Kind::Hardware };
            let note = if exact.is_some() { "identified from orbit (HiRISE)" } else { "approximate position, identified from orbit" };
            let t0 = p.t_start;
            let agency = p.agency;
            items.push(make(&slug, name, agency, kind, model, lon, lat, t0, None, exact.is_none(), size, note));
        }
        Catalog { items }
    }

    /// Built-in table plus the real traverses found in `<data>/objects`.
    pub fn load(data: &Path) -> Catalog {
        let mut cat = Catalog::builtin();
        for o in cat.items.iter_mut() {
            let key = match o.slug.as_str() {
                "zhurong" | "spirit" | "opportunity" | "curiosity" | "perseverance" | "ingenuity" | "sojourner" => o.slug.clone(),
                _ => continue,
            };
            let file = data.join("objects").join(format!("traverse_{}.json", key));
            if let Some(track) = load_track(&file, o.t_start, o.lon, o.lat) {
                o.track = track;
            }
        }
        cat
    }

    pub fn find(&self, slug: &str) -> Option<usize> {
        self.items.iter().position(|o| o.slug == slug)
    }

    pub fn placed(&self, idx: usize, t: f64, from_lon: f64, from_lat: f64) -> Option<Placed> {
        let o = self.items.get(idx)?;
        let (lon, lat) = o.position_at(t)?;
        let (dist_m, bearing) = dist_bearing(from_lon, from_lat, lon, lat);
        Some(Placed { idx, lon, lat, heading: o.heading_at(t), active: o.active_at(t), age_s: t - o.t_start, dist_m, bearing })
    }

    /// Everything that exists at `t`, nearest first, with distance and bearing from the observer.
    pub fn all_at(&self, t: f64, from_lon: f64, from_lat: f64) -> Vec<Placed> {
        let mut v: Vec<Placed> = (0..self.items.len()).filter_map(|i| self.placed(i, t, from_lon, from_lat)).collect();
        v.sort_by(|a, b| a.dist_m.total_cmp(&b.dist_m));
        v
    }

    pub fn near(&self, t: f64, lon: f64, lat: f64, range_m: f64) -> Vec<Placed> {
        let mut v = self.all_at(t, lon, lat);
        v.retain(|p| p.dist_m <= range_m);
        v
    }
}

fn load_track(path: &Path, t_start: f64, lon0: f64, lat0: f64) -> Option<Vec<Node>> {
    let v: serde_json::Value = serde_json::from_slice(&std::fs::read(path).ok()?).ok()?;
    let epoch = v["sol"]["epochUnixS"].as_f64()?;
    let sol_s = v["sol"]["solS"].as_f64().unwrap_or(SOL_S);
    let (lon, lat, sol) = (v["path"]["lon"].as_array()?, v["path"]["lat"].as_array()?, v["path"]["sol"].as_array()?);
    let n = lon.len().min(lat.len()).min(sol.len());
    let mut out: Vec<Node> = Vec::with_capacity(n + 1);
    out.push(Node { t: t_start, lon: lon0, lat: lat0 });
    let mut i = 0;
    while i < n {
        let Some(s) = sol[i].as_f64() else {
            i += 1;
            continue;
        };
        let mut j = i;
        while j < n && sol[j].as_f64() == Some(s) {
            j += 1;
        }
        let k = j - i;
        for m in 0..k {
            let (Some(lo), Some(la)) = (lon[i + m].as_f64(), lat[i + m].as_f64()) else { continue };
            // drives happen around local noon: spread the points of one sol over 08:30-15:30
            let frac = if k == 1 { 0.5 } else { 0.35 + 0.30 * m as f64 / (k - 1) as f64 };
            let prev = out.last().map_or(t_start, |p| p.t);
            let t = epoch + (s + frac) * sol_s;
            // positions from before the machine's own start (it is still riding its lander) are left out
            if t <= prev {
                continue;
            }
            out.push(Node { t, lon: wrap180(lo), lat: la });
        }
        i = j;
    }
    if out.len() < 2 {
        return None;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(s: &str) -> f64 {
        parse_utc(s).unwrap()
    }

    fn data_dir() -> std::path::PathBuf {
        std::path::PathBuf::from(std::env::var("MARS_DATA").unwrap_or_else(|_| "data".into()))
    }

    #[test]
    fn objects_exist_only_from_their_landing_date() {
        let c = Catalog::builtin();
        let at = |slug: &str, when: &str| c.items[c.find(slug).unwrap()].exists_at(t(when));
        assert!(!at("viking-1", "1976-07-20 11:53:05"));
        assert!(at("viking-1", "1976-07-20 11:53:06"));
        assert!(!at("curiosity", "2012-08-06 05:17:56"));
        assert!(at("curiosity", "2012-08-06 05:17:57"));
        assert!(!at("perseverance", "2020-12-31 00:00:00"));
        assert!(!at("ingenuity", "2021-04-02 00:00:00"));
        assert!(!at("three-forks", "2022-12-20 00:00:00"));
        assert!(c.all_at(t("1970-06-01 00:00:00"), 0.0, 0.0).is_empty());
        let in_1980 = c.all_at(t("1980-01-01 00:00:00"), 0.0, 0.0);
        let names: Vec<&str> = in_1980.iter().map(|p| c.items[p.idx].slug.as_str()).collect();
        assert_eq!(names.len(), 6, "{:?}", names);
        for s in ["mars-2", "mars-3", "prop-m", "mars-6", "viking-1", "viking-2"] {
            assert!(names.contains(&s), "{} missing from {:?}", s, names);
        }
    }

    #[test]
    fn missions_go_silent_at_their_end_date() {
        let c = Catalog::builtin();
        let v1 = &c.items[c.find("viking-1").unwrap()];
        assert!(v1.active_at(t("1982-01-01 00:00:00")));
        assert!(!v1.active_at(t("1983-01-01 00:00:00")));
        assert!(v1.exists_at(t("2026-12-01 00:00:00")));
        let cur = &c.items[c.find("curiosity").unwrap()];
        assert!(cur.active_at(t("2026-12-21 00:00:00")));
        let w = &c.items[c.find("schiaparelli").unwrap()];
        assert!(!w.active_at(t("2016-10-20 00:00:00")) && w.exists_at(t("2016-10-20 00:00:00")));
        let beagle = &c.items[c.find("beagle-2").unwrap()];
        assert!(!beagle.active_at(t("2004-01-01 00:00:00")));
    }

    #[test]
    fn catalogue_is_consistent() {
        let c = Catalog::builtin();
        assert!(c.items.len() >= 40, "{} objects", c.items.len());
        let mut slugs: Vec<&str> = c.items.iter().map(|o| o.slug.as_str()).collect();
        slugs.sort();
        slugs.dedup();
        assert_eq!(slugs.len(), c.items.len(), "duplicate slugs");
        for o in &c.items {
            assert!((-180.0..=180.0).contains(&o.lon) && (-90.0..=90.0).contains(&o.lat), "{}", o.slug);
            assert!(!o.parts.is_empty() && o.radius > 0.1, "{} has no model", o.slug);
            assert!(o.t_end.is_none_or(|e| e >= o.t_start), "{} ends before it starts", o.slug);
            for p in &o.parts {
                assert!(p.shape.extent().is_finite() && p.color.iter().all(|c| (0.0..=1.0).contains(c)));
            }
        }
    }

    #[test]
    fn hardware_is_placed_near_its_parent_and_is_reproducible() {
        let a = Catalog::builtin();
        let b = Catalog::builtin();
        let sh = a.find("curiosity-curiosity-heat-shield").expect("heat shield");
        let parent = &a.items[a.find("curiosity").unwrap()];
        let h = &a.items[sh];
        let (d, _) = dist_bearing(parent.lon, parent.lat, h.lon, h.lat);
        assert!((1000.0..=1800.0).contains(&d), "{} m", d);
        assert_eq!(h.lon, b.items[sh].lon);
        assert_eq!(h.lat, b.items[sh].lat);
        assert_eq!(h.t_start, parent.t_start);
        assert!(h.approx);
        let exact = &a.items[a.find("perseverance-perseverance-backshell-and-parachute").unwrap()];
        assert!(!exact.approx && (exact.lat - 18.465).abs() < 1e-9);
    }

    #[test]
    fn near_sorts_by_distance_and_filters_range() {
        let c = Catalog::builtin();
        let now = t("2026-12-18 00:00:00");
        let cur = &c.items[c.find("curiosity").unwrap()];
        let near = c.near(now, cur.lon, cur.lat, 5000.0);
        assert_eq!(c.items[near[0].idx].slug, "curiosity");
        assert!(near[0].dist_m < 1.0);
        assert!(near.windows(2).all(|w| w[0].dist_m <= w[1].dist_m));
        assert!(near.iter().all(|p| p.dist_m <= 5000.0));
        assert!(near.iter().any(|p| c.items[p.idx].slug.starts_with("curiosity-")), "entry hardware is within 2 km");
        assert!(!near.iter().any(|p| c.items[p.idx].slug == "perseverance"));
    }

    #[test]
    fn real_traverses_drive_the_rovers() {
        let data = data_dir();
        if !data.join("objects/traverse_curiosity.json").exists() {
            eprintln!("SKIP traverse test: no data/objects");
            return;
        }
        let c = Catalog::load(&data);
        let cur = &c.items[c.find("curiosity").unwrap()];
        assert!(cur.track.len() > 10_000, "{} nodes", cur.track.len());
        assert!(cur.track.windows(2).all(|w| w[1].t > w[0].t), "track times must increase");
        let landing = cur.t_start;
        let (lon, lat) = cur.position_at(landing + 100.0 * SOL_S).unwrap();
        let (d100, _) = dist_bearing(cur.lon, cur.lat, lon, lat);
        let (lon, lat) = cur.position_at(landing + 2000.0 * SOL_S).unwrap();
        let (d2000, _) = dist_bearing(cur.lon, cur.lat, lon, lat);
        assert!(d100 > 20.0 && d100 < 5000.0, "sol 100 at {} m", d100);
        assert!(d2000 > 1000.0, "sol 2000 at {} m", d2000);
        // final position of the traverse (sol 5107)
        let (lon, lat) = cur.position_at(t("2026-12-21 00:00:00")).unwrap();
        assert!((lon - 137.3896708).abs() < 1e-4 && (lat + 4.8290824).abs() < 1e-4, "{} {}", lon, lat);
        // never teleports: slower than 1 m/s everywhere along every track (Sojourner's early points once crowded into 1 ms)
        for o in c.items.iter().filter(|o| !o.track.is_empty()) {
            for w in o.track.windows(2) {
                let (d, _) = dist_bearing(w[0].lon, w[0].lat, w[1].lon, w[1].lat);
                assert!(d / (w[1].t - w[0].t) < 1.0, "{}: {} m in {} s", o.slug, d, w[1].t - w[0].t);
            }
        }
        // a stopped mission stays at its last place and the heading follows the last real drive
        let opp = &c.items[c.find("opportunity").unwrap()];
        let last = opp.track.last().unwrap();
        let after = opp.position_at(t("2020-01-01 00:00:00")).unwrap();
        assert_eq!(after, (last.lon, last.lat));
        assert!(!opp.active_at(t("2020-01-01 00:00:00")));
        let moving = cur.position_at(landing + 500.5 * SOL_S).unwrap();
        let later = cur.position_at(landing + 500.52 * SOL_S).unwrap();
        let (d, _) = dist_bearing(moving.0, moving.1, later.0, later.1);
        assert!(d < 100.0);
        assert!((0.0..360.0).contains(&cur.heading_at(landing + 700.0 * SOL_S)));
        // Ingenuity sits at its airfield until its first flight, then moves
        let ing = &c.items[c.find("ingenuity").unwrap()];
        let first = ing.position_at(t("2021-04-10 00:00:00")).unwrap();
        assert_eq!(first, (ing.lon, ing.lat));
        let end = ing.position_at(t("2024-06-01 00:00:00")).unwrap();
        assert!((end.1 - 18.4972687).abs() < 1e-4);
    }

    #[test]
    fn embedded_table_matches_the_downloaded_catalogue() {
        let file = data_dir().join("objects/mars-sites.json");
        let Ok(bytes) = std::fs::read(&file) else {
            eprintln!("SKIP catalogue cross-check: no data/objects");
            return;
        };
        let rows: Vec<serde_json::Value> = serde_json::from_slice(&bytes).unwrap();
        let c = Catalog::builtin();
        let mut checked = 0;
        for (slug, with) in [("viking-1", "viking-1"), ("viking-2", "viking-2"), ("mars-3", "mars-3"), ("beagle-2", "beagle-2"), ("phoenix", "phoenix"), ("insight", "insight"), ("schiaparelli", "schiaparelli"), ("mars-6", "mars-4-7"), ("mpl", "mars-polar-lander"), ("pathfinder", "mars-pathfinder"), ("perseverance", "perseverance"), ("curiosity", "curiosity"), ("three-forks", "three-forks-depot"), ("zhurong-platform", "zhurong")] {
            let o = &c.items[c.find(slug).unwrap()];
            let r = rows.iter().find(|r| r["slug"] == with).unwrap_or_else(|| panic!("{} not in catalogue", with));
            let (lat, lon) = (r["latitude"].as_f64().unwrap(), r["longitude_east_180"].as_f64().unwrap());
            let (d, _) = dist_bearing(o.lon, o.lat, lon, lat);
            let tol = if slug == "zhurong-platform" { 3000.0 } else { 1500.0 };
            assert!(d < tol, "{} is {} m from the catalogue", slug, d);
            checked += 1;
        }
        assert_eq!(checked, 14);
    }
}
