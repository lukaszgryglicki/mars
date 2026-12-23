//! Display units. The default is metric with a "best fit" SI prefix (5e-8 Sv/h is shown as 50.0 nSv/h), with
//! imperial and plain-SI systems and a per-quantity override that the operator can cycle.
//! All values handed to this module are in SI base units (kelvin, pascal, metre, sievert per hour, ...);
//! slope is the exception and is given in degrees.

use crate::util::*;

/// How many quantities there are.
pub const NQ: usize = 15;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Quantity {
    Temperature,
    Pressure,
    WindSpeed,
    RoverSpeed,
    Length,
    Distance,
    DoseRate,
    Dose,
    Irradiance,
    Illuminance,
    Density,
    Power,
    Slope,
    Fraction,
    Gravity,
}

impl Quantity {
    pub const ALL: [Quantity; NQ] = [
        Quantity::Temperature,
        Quantity::Pressure,
        Quantity::WindSpeed,
        Quantity::RoverSpeed,
        Quantity::Length,
        Quantity::Distance,
        Quantity::DoseRate,
        Quantity::Dose,
        Quantity::Irradiance,
        Quantity::Illuminance,
        Quantity::Density,
        Quantity::Power,
        Quantity::Slope,
        Quantity::Fraction,
        Quantity::Gravity,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Quantity::Temperature => "Temperature",
            Quantity::Pressure => "Pressure",
            Quantity::WindSpeed => "Wind speed",
            Quantity::RoverSpeed => "Rover speed",
            Quantity::Length => "Length/altitude",
            Quantity::Distance => "Planet distance",
            Quantity::DoseRate => "Radiation rate",
            Quantity::Dose => "Radiation dose",
            Quantity::Irradiance => "UV irradiance",
            Quantity::Illuminance => "Illuminance",
            Quantity::Density => "Air density",
            Quantity::Power => "Power",
            Quantity::Slope => "Slope",
            Quantity::Fraction => "Gas fractions",
            Quantity::Gravity => "Gravity",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum System {
    Metric,
    Imperial,
    Science,
}

impl System {
    pub fn name(self) -> &'static str {
        match self {
            System::Metric => "metric",
            System::Imperial => "imperial",
            System::Science => "SI base",
        }
    }

    pub fn next(self) -> System {
        match self {
            System::Metric => System::Imperial,
            System::Imperial => System::Science,
            System::Science => System::Metric,
        }
    }

    fn idx(self) -> usize {
        self as usize
    }

    fn parse(s: &str) -> Option<System> {
        match s {
            "metric" => Some(System::Metric),
            "imperial" => Some(System::Imperial),
            "science" | "si" => Some(System::Science),
            _ => None,
        }
    }

    fn key(self) -> &'static str {
        match self {
            System::Metric => "metric",
            System::Imperial => "imperial",
            System::Science => "science",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CoordStyle {
    Dms,
    Decimal,
    Signed,
}

impl CoordStyle {
    pub fn name(self) -> &'static str {
        match self {
            CoordStyle::Dms => "deg min sec",
            CoordStyle::Decimal => "decimal N/S E/W",
            CoordStyle::Signed => "signed decimal",
        }
    }

    fn next(self) -> CoordStyle {
        match self {
            CoordStyle::Dms => CoordStyle::Decimal,
            CoordStyle::Decimal => CoordStyle::Signed,
            CoordStyle::Signed => CoordStyle::Dms,
        }
    }

    fn key(self) -> &'static str {
        match self {
            CoordStyle::Dms => "dms",
            CoordStyle::Decimal => "decimal",
            CoordStyle::Signed => "signed",
        }
    }

    fn parse(s: &str) -> Option<CoordStyle> {
        match s {
            "dms" => Some(CoordStyle::Dms),
            "decimal" => Some(CoordStyle::Decimal),
            "signed" => Some(CoordStyle::Signed),
            _ => None,
        }
    }
}

/// How a field of view is written: degrees, minutes and seconds (the default, 0°00'36.0") or decimal degrees (0.01000°).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FovStyle {
    Dms,
    Decimal,
}

impl FovStyle {
    pub fn name(self) -> &'static str {
        match self {
            FovStyle::Dms => "deg min sec",
            FovStyle::Decimal => "decimal degrees",
        }
    }

    fn key(self) -> &'static str {
        match self {
            FovStyle::Dms => "dms",
            FovStyle::Decimal => "decimal",
        }
    }

    fn parse(s: &str) -> Option<FovStyle> {
        match s {
            "dms" => Some(FovStyle::Dms),
            "decimal" => Some(FovStyle::Decimal),
            _ => None,
        }
    }
}

/// A field of view in degrees, minutes and seconds to a tenth of a second: 0°00'36.0" for 0.01 degree, 70°00'00.0".
pub fn fov_dms(deg: f64) -> String {
    let tenths = (deg.abs() * 36_000.0).round() as u64;
    let (d, m, s) = (tenths / 36_000, tenths / 600 % 60, tenths % 600);
    format!("{}\u{b0}{:02}'{:02}.{}\"", d, m, s / 10, s % 10)
}

/// A field of view in decimal degrees: five decimals, seven under a thousandth of a degree so that the narrowest view
/// (one second, 0.0002778°) keeps its digits.
pub fn fov_decimal(deg: f64) -> String {
    format!("{:.*}\u{b0}", if deg.abs() < 0.001 { 7 } else { 5 }, deg)
}

/// Parses an angle in degrees: a plain number ("0.01", "1e-3") or degrees, minutes and seconds with their marks ("0 0 36",
/// "36\"", "36s", "1'30\"", "0°00'36.0\"", "1d 30m"). A number without a mark is the unit after the one before it
/// (degrees first); the units must come in that order, and the minutes and seconds after a bigger unit stay under 60.
pub fn parse_angle(text: &str) -> Option<f64> {
    let t = text.trim();
    if let Some(v) = crate::entry::parse_number(t) {
        return Some(v);
    }
    let mut parts: Vec<(f64, Option<usize>)> = Vec::new();
    let mut cur = String::new();
    let mut sign = 1.0;
    let flush = |cur: &mut String, parts: &mut Vec<(f64, Option<usize>)>, unit: Option<usize>| -> Option<()> {
        if cur.is_empty() {
            // a mark needs a number before it
            return if unit.is_some() { None } else { Some(()) };
        }
        let v = cur.replace(',', ".").parse::<f64>().ok().filter(|v| v.is_finite())?;
        cur.clear();
        parts.push((v, unit));
        Some(())
    };
    for (i, ch) in t.chars().enumerate() {
        match ch {
            '0'..='9' | '.' | ',' => cur.push(ch),
            '-' if i == 0 => sign = -1.0,
            '+' if i == 0 => {}
            '\u{b0}' | 'd' | 'D' => flush(&mut cur, &mut parts, Some(0))?,
            '\'' | '\u{2032}' | 'm' | 'M' => flush(&mut cur, &mut parts, Some(1))?,
            '"' | '\u{2033}' | 's' | 'S' => flush(&mut cur, &mut parts, Some(2))?,
            ' ' | '\t' | ':' => flush(&mut cur, &mut parts, None)?,
            _ => return None,
        }
    }
    flush(&mut cur, &mut parts, None)?;
    if parts.is_empty() || parts.len() > 3 {
        return None;
    }
    let mut next = 0;
    let mut deg = 0.0;
    for (v, unit) in parts {
        let u = unit.unwrap_or(next);
        if u < next || u > 2 || (u > 0 && next > 0 && v >= 60.0) {
            return None;
        }
        deg += v / [1.0, 60.0, 3600.0][u];
        next = u + 1;
    }
    Some(sign * deg)
}

#[derive(Clone, Copy, Debug)]
enum Conv {
    /// value = si * scale + offset
    Lin(f64, f64),
    /// slope in degrees -> grade in percent
    Grade,
    /// slope in degrees -> n of "1:n"
    Ratio,
}

impl Conv {
    fn apply(self, si: f64) -> f64 {
        match self {
            Conv::Lin(s, o) => si * s + o,
            Conv::Grade => si.to_radians().tan() * 100.0,
            Conv::Ratio => {
                let t = si.to_radians().tan().abs();
                if t < 1e-9 {
                    f64::INFINITY
                } else {
                    1.0 / t
                }
            }
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum Fit {
    Fixed,
    /// SI prefixes from 10^(3*lo) to 10^(3*hi), mantissa kept in [1, 1000).
    Si { lo: i8, hi: i8 },
    /// Explicit steps, smallest unit first: (multiplier, symbol); the largest step with |value| >= 1 wins.
    Ladder(&'static [(f64, &'static str)]),
}

#[derive(Clone, Copy, Debug)]
struct UnitDef {
    label: &'static str,
    symbol: &'static str,
    conv: Conv,
    fit: Fit,
    sig: u8,
}

const fn u(label: &'static str, symbol: &'static str, conv: Conv, fit: Fit, sig: u8) -> UnitDef {
    UnitDef { label, symbol, conv, fit, sig }
}

const LEN_LADDER: &[(f64, &str)] = &[(39.370_078_74, "in"), (3.280_839_895, "ft"), (6.213_711_922e-4, "mi")];
const FRACTION_LADDER: &[(f64, &str)] = &[(1e9, "ppb"), (1e6, "ppm"), (100.0, "%")];

const TEMPERATURE: &[UnitDef] = &[
    u("°C", "°C", Conv::Lin(1.0, -273.15), Fit::Fixed, 3),
    u("K", "K", Conv::Lin(1.0, 0.0), Fit::Fixed, 4),
    u("°F", "°F", Conv::Lin(1.8, -459.67), Fit::Fixed, 3),
];
const PRESSURE: &[UnitDef] = &[
    u("Pa (auto kPa)", "Pa", Conv::Lin(1.0, 0.0), Fit::Si { lo: 0, hi: 2 }, 3),
    u("hPa", "hPa", Conv::Lin(0.01, 0.0), Fit::Fixed, 3),
    u("mbar", "mbar", Conv::Lin(0.01, 0.0), Fit::Fixed, 3),
    u("mmHg", "mmHg", Conv::Lin(0.007_500_62, 0.0), Fit::Fixed, 3),
    u("psi", "psi", Conv::Lin(1.450_377e-4, 0.0), Fit::Fixed, 3),
    u("atm", "atm", Conv::Lin(9.869_233e-6, 0.0), Fit::Fixed, 3),
    u("Pa", "Pa", Conv::Lin(1.0, 0.0), Fit::Fixed, 4),
];
const WIND: &[UnitDef] = &[
    u("m/s", "m/s", Conv::Lin(1.0, 0.0), Fit::Fixed, 3),
    u("km/h", "km/h", Conv::Lin(3.6, 0.0), Fit::Fixed, 3),
    u("mph", "mph", Conv::Lin(2.236_936, 0.0), Fit::Fixed, 3),
    u("knots", "kn", Conv::Lin(1.943_844, 0.0), Fit::Fixed, 3),
    u("ft/s", "ft/s", Conv::Lin(3.280_840, 0.0), Fit::Fixed, 3),
];
const ROVER_SPEED: &[UnitDef] = &[
    u("km/h", "km/h", Conv::Lin(3.6, 0.0), Fit::Fixed, 3),
    u("m/s", "m/s", Conv::Lin(1.0, 0.0), Fit::Fixed, 3),
    u("mph", "mph", Conv::Lin(2.236_936, 0.0), Fit::Fixed, 3),
    u("knots", "kn", Conv::Lin(1.943_844, 0.0), Fit::Fixed, 3),
];
const LENGTH: &[UnitDef] = &[
    u("m (auto mm/km)", "m", Conv::Lin(1.0, 0.0), Fit::Si { lo: -1, hi: 1 }, 4),
    u("in/ft/mi (auto)", "", Conv::Lin(1.0, 0.0), Fit::Ladder(LEN_LADDER), 4),
    u("m", "m", Conv::Lin(1.0, 0.0), Fit::Fixed, 5),
];
const DISTANCE: &[UnitDef] = &[
    u("million km", "Mkm", Conv::Lin(1e-9, 0.0), Fit::Fixed, 5),
    u("AU", "AU", Conv::Lin(1.0 / 1.495_978_707e11, 0.0), Fit::Fixed, 5),
    u("light-minutes", "light-min", Conv::Lin(1.0 / (299_792_458.0 * 60.0), 0.0), Fit::Fixed, 4),
    u("million miles", "Mmi", Conv::Lin(1.0 / 1.609_344e9, 0.0), Fit::Fixed, 5),
    u("m (auto)", "m", Conv::Lin(1.0, 0.0), Fit::Si { lo: 0, hi: 4 }, 5),
];
const DOSE_RATE: &[UnitDef] = &[
    u("Sv/h (auto)", "Sv/h", Conv::Lin(1.0, 0.0), Fit::Si { lo: -4, hi: 0 }, 3),
    u("Sv/day (auto)", "Sv/day", Conv::Lin(24.0, 0.0), Fit::Si { lo: -4, hi: 0 }, 3),
    u("rem/h (auto)", "rem/h", Conv::Lin(100.0, 0.0), Fit::Si { lo: -4, hi: 0 }, 3),
    u("Sv/h", "Sv/h", Conv::Lin(1.0, 0.0), Fit::Fixed, 3),
];
const DOSE: &[UnitDef] = &[
    u("Sv (auto)", "Sv", Conv::Lin(1.0, 0.0), Fit::Si { lo: -4, hi: 0 }, 3),
    u("rem (auto)", "rem", Conv::Lin(100.0, 0.0), Fit::Si { lo: -4, hi: 0 }, 3),
    u("Sv", "Sv", Conv::Lin(1.0, 0.0), Fit::Fixed, 3),
];
const IRRADIANCE: &[UnitDef] = &[
    u("W/m² (auto)", "W/m²", Conv::Lin(1.0, 0.0), Fit::Si { lo: -4, hi: 1 }, 3),
    u("mW/cm²", "mW/cm²", Conv::Lin(0.1, 0.0), Fit::Fixed, 3),
    u("W/m²", "W/m²", Conv::Lin(1.0, 0.0), Fit::Fixed, 3),
];
const ILLUMINANCE: &[UnitDef] = &[
    u("lux (auto)", "lx", Conv::Lin(1.0, 0.0), Fit::Si { lo: -2, hi: 2 }, 3),
    u("foot-candles", "fc", Conv::Lin(0.092_903_04, 0.0), Fit::Fixed, 3),
    u("lux", "lx", Conv::Lin(1.0, 0.0), Fit::Fixed, 3),
];
const DENSITY: &[UnitDef] = &[
    u("g/m³ (auto)", "g/m³", Conv::Lin(1000.0, 0.0), Fit::Si { lo: -2, hi: 1 }, 3),
    u("lb/ft³", "lb/ft³", Conv::Lin(0.062_427_96, 0.0), Fit::Fixed, 3),
    u("kg/m³", "kg/m³", Conv::Lin(1.0, 0.0), Fit::Fixed, 3),
];
const POWER: &[UnitDef] = &[
    u("W (auto kW)", "W", Conv::Lin(1.0, 0.0), Fit::Si { lo: 0, hi: 2 }, 4),
    u("hp", "hp", Conv::Lin(1.0 / 745.699_87, 0.0), Fit::Fixed, 4),
    u("W", "W", Conv::Lin(1.0, 0.0), Fit::Fixed, 5),
];
const SLOPE: &[UnitDef] = &[
    u("degrees", "°", Conv::Lin(1.0, 0.0), Fit::Fixed, 3),
    u("grade %", "%", Conv::Grade, Fit::Fixed, 3),
    u("ratio 1:n", "", Conv::Ratio, Fit::Fixed, 3),
];
const FRACTION: &[UnitDef] = &[
    u("% / ppm (auto)", "", Conv::Lin(1.0, 0.0), Fit::Ladder(FRACTION_LADDER), 3),
    u("ppm", "ppm", Conv::Lin(1e6, 0.0), Fit::Fixed, 3),
    u("fraction", "", Conv::Lin(1.0, 0.0), Fit::Fixed, 4),
];
/// Seven significant digits: what changes as the rover drives (a few parts in a million for a metre of height).
const GRAVITY: &[UnitDef] = &[
    u("m/s²", "m/s²", Conv::Lin(1.0, 0.0), Fit::Fixed, 7),
    u("mGal", "mGal", Conv::Lin(1e5, 0.0), Fit::Fixed, 7),
    u("g (Earth)", "g", Conv::Lin(1.0 / 9.806_65, 0.0), Fit::Fixed, 7),
    u("ft/s²", "ft/s²", Conv::Lin(3.280_839_895, 0.0), Fit::Fixed, 7),
];

fn options(q: Quantity) -> &'static [UnitDef] {
    match q {
        Quantity::Temperature => TEMPERATURE,
        Quantity::Pressure => PRESSURE,
        Quantity::WindSpeed => WIND,
        Quantity::RoverSpeed => ROVER_SPEED,
        Quantity::Length => LENGTH,
        Quantity::Distance => DISTANCE,
        Quantity::DoseRate => DOSE_RATE,
        Quantity::Dose => DOSE,
        Quantity::Irradiance => IRRADIANCE,
        Quantity::Illuminance => ILLUMINANCE,
        Quantity::Density => DENSITY,
        Quantity::Power => POWER,
        Quantity::Slope => SLOPE,
        Quantity::Fraction => FRACTION,
        Quantity::Gravity => GRAVITY,
    }
}

/// Default option index per system: (metric, imperial, SI base).
fn defaults(q: Quantity) -> [usize; 3] {
    match q {
        Quantity::Temperature => [0, 2, 1],
        Quantity::Pressure => [0, 4, 6],
        Quantity::WindSpeed => [0, 2, 0],
        Quantity::RoverSpeed => [0, 2, 1],
        Quantity::Length => [0, 1, 2],
        Quantity::Distance => [0, 3, 4],
        Quantity::DoseRate => [0, 2, 3],
        Quantity::Dose => [0, 1, 2],
        Quantity::Irradiance => [0, 0, 2],
        Quantity::Illuminance => [0, 1, 2],
        Quantity::Density => [0, 1, 2],
        Quantity::Power => [0, 1, 2],
        Quantity::Slope => [0, 1, 0],
        Quantity::Fraction => [0, 0, 2],
        Quantity::Gravity => [0, 3, 0],
    }
}

const SI_PREFIX: [&str; 10] = ["p", "n", "µ", "m", "", "k", "M", "G", "T", "P"];

/// Prefix of 10^(3*e3), from pico (-4) to peta (5).
fn si_prefix(e3: i32) -> &'static str {
    SI_PREFIX[(e3 + 4).clamp(0, 9) as usize]
}

/// A unit chosen for a value: display = conv(si) * mult, shown with `symbol`.
#[derive(Clone, Debug)]
pub struct Shown {
    pub text: String,
    pub unit: String,
}

impl Shown {
    pub fn joined(&self) -> String {
        if self.unit.is_empty() {
            self.text.clone()
        } else if self.unit.starts_with('%') || self.unit.starts_with('°') {
            format!("{}{}", self.text, self.unit)
        } else {
            format!("{} {}", self.text, self.unit)
        }
    }
}

/// Fixed-significant-digit text: 3 digits give 610, 27.8, 1.23, 0.0123; huge/tiny values use an exponent.
pub fn sig_text(x: f64, sig: usize) -> String {
    if !x.is_finite() {
        return if x.is_nan() { "--".to_string() } else if x > 0.0 { "inf".to_string() } else { "-inf".to_string() };
    }
    if x == 0.0 {
        return "0".to_string();
    }
    if !(1e-4..1e7).contains(&x.abs()) {
        return format!("{:.*e}", sig.saturating_sub(1), x);
    }
    // round to the significant digits first so that 0.9998 reads 1.00 and not 1.000
    let rounded: f64 = format!("{:.*e}", sig.saturating_sub(1), x).parse().unwrap_or(x);
    let mag = rounded.abs().log10().floor() as i32;
    let dec = (sig as i32 - 1 - mag).clamp(0, 9) as usize;
    format!("{:.*}", dec, rounded)
}

#[derive(Clone, Debug)]
pub struct Units {
    system: System,
    over: [Option<u8>; NQ],
    coord: CoordStyle,
    fov: FovStyle,
}

impl Default for Units {
    fn default() -> Self {
        Units { system: System::Metric, over: [None; NQ], coord: CoordStyle::Dms, fov: FovStyle::Dms }
    }
}

impl Units {
    pub fn new() -> Units {
        Units::default()
    }

    pub fn system(&self) -> System {
        self.system
    }

    /// Switching the system drops the per-quantity overrides.
    pub fn set_system(&mut self, s: System) {
        self.system = s;
        self.over = [None; NQ];
    }

    pub fn cycle_system(&mut self) {
        let s = self.system.next();
        self.set_system(s);
    }

    pub fn coord_style(&self) -> CoordStyle {
        self.coord
    }

    pub fn cycle_coord_style(&mut self) {
        self.coord = self.coord.next();
    }

    pub fn fov_style(&self) -> FovStyle {
        self.fov
    }

    pub fn cycle_fov_style(&mut self) {
        self.fov = if self.fov == FovStyle::Dms { FovStyle::Decimal } else { FovStyle::Dms };
    }

    /// A field of view (degrees) in the chosen style.
    pub fn fov(&self, deg: f64) -> String {
        match self.fov {
            FovStyle::Dms => fov_dms(deg),
            FovStyle::Decimal => fov_decimal(deg),
        }
    }

    fn index(&self, q: Quantity) -> usize {
        let n = options(q).len();
        self.over[q as usize].map(|i| i as usize % n).unwrap_or_else(|| defaults(q)[self.system.idx()])
    }

    fn def(&self, q: Quantity) -> UnitDef {
        options(q)[self.index(q)]
    }

    /// Next unit option for one quantity.
    pub fn cycle(&mut self, q: Quantity) {
        let n = options(q).len();
        self.over[q as usize] = Some(((self.index(q) + 1) % n) as u8);
    }

    pub fn label(&self, q: Quantity) -> &'static str {
        self.def(q).label
    }

    pub fn parts(&self, q: Quantity, si: f64) -> Shown {
        self.parts_sig(q, si, self.def(q).sig as usize)
    }

    /// As `parts`, with `sig` significant digits instead of the unit's own (a reading whose slow change must show).
    pub fn parts_sig(&self, q: Quantity, si: f64, sig: usize) -> Shown {
        let d = self.def(q);
        let v = d.conv.apply(si);
        if !v.is_finite() {
            let text = if matches!(d.conv, Conv::Ratio) { "flat".to_string() } else { sig_text(v, sig) };
            return Shown { text, unit: d.symbol.to_string() };
        }
        let plain = |v: f64, unit: &str| Shown { text: sig_text(v, sig), unit: unit.to_string() };
        match d.fit {
            Fit::Fixed => plain(v, d.symbol),
            Fit::Si { lo, hi } => {
                let a = v.abs();
                let mut e3 = if a == 0.0 { 0 } else { (a.log10() / 3.0).floor() as i32 };
                e3 = e3.clamp(lo as i32, hi as i32);
                let mut text = sig_text(v / 10f64.powi(3 * e3), sig);
                // rounding may carry into the next prefix (999.6 -> 1000)
                if e3 < hi as i32 && text.trim_start_matches('-').parse::<f64>().map(|t| t >= 1000.0).unwrap_or(false) {
                    e3 += 1;
                    text = sig_text(v / 10f64.powi(3 * e3), sig);
                }
                Shown { text, unit: format!("{}{}", si_prefix(e3), d.symbol) }
            }
            Fit::Ladder(steps) => {
                let a = v.abs();
                let mut pick = 0;
                for (i, (m, _)) in steps.iter().enumerate() {
                    if a * m >= 1.0 {
                        pick = i;
                    }
                }
                let (m, s) = steps[pick];
                Shown { text: sig_text(v * m, sig), unit: s.to_string() }
            }
        }
    }

    pub fn fmt(&self, q: Quantity, si: f64) -> String {
        self.parts(q, si).joined()
    }

    pub fn fmt_sig(&self, q: Quantity, si: f64, sig: usize) -> String {
        self.parts_sig(q, si, sig).joined()
    }

    /// Scale and symbol for a chart axis whose largest magnitude is `max_si` (one prefix for the whole axis).
    pub fn axis(&self, q: Quantity, max_si: f64) -> AxisUnit {
        let d = self.def(q);
        let probe = d.conv.apply(max_si.abs().max(1e-30));
        match d.fit {
            Fit::Fixed => AxisUnit { conv: d.conv, mult: 1.0, symbol: d.symbol.to_string() },
            Fit::Si { lo, hi } => {
                let a = probe.abs();
                let e3 = (if a == 0.0 { 0 } else { (a.log10() / 3.0).floor() as i32 }).clamp(lo as i32, hi as i32);
                AxisUnit { conv: d.conv, mult: 10f64.powi(-3 * e3), symbol: format!("{}{}", si_prefix(e3), d.symbol) }
            }
            Fit::Ladder(steps) => {
                let a = probe.abs();
                let mut pick = 0;
                for (i, (m, _)) in steps.iter().enumerate() {
                    if a * m >= 1.0 {
                        pick = i;
                    }
                }
                AxisUnit { conv: d.conv, mult: steps[pick].0, symbol: steps[pick].1.to_string() }
            }
        }
    }

    /// Longitude or latitude in the chosen style.
    pub fn coord(&self, deg: f64, is_lat: bool) -> String {
        let (pos, neg) = if is_lat { ('N', 'S') } else { ('E', 'W') };
        match self.coord {
            CoordStyle::Dms => fmt_dms(deg, pos, neg),
            CoordStyle::Decimal => format!("{:.5}°{}", deg.abs(), if deg < 0.0 { neg } else { pos }),
            CoordStyle::Signed => format!("{:+.5}°", deg),
        }
    }

    /// Settings text (one `key=value` per line).
    pub fn to_text(&self) -> String {
        let mut s = format!("system={}\ncoord={}\nfov={}\n", self.system.key(), self.coord.key(), self.fov.key());
        for q in Quantity::ALL {
            if let Some(i) = self.over[q as usize] {
                s.push_str(&format!("unit.{:?}={}\n", q, i));
            }
        }
        s
    }

    pub fn apply_text(&mut self, text: &str) {
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else { continue };
            let (k, v) = (k.trim(), v.trim());
            if k == "system" {
                if let Some(s) = System::parse(v) {
                    self.system = s;
                }
            } else if k == "coord" {
                if let Some(c) = CoordStyle::parse(v) {
                    self.coord = c;
                }
            } else if k == "fov" {
                if let Some(f) = FovStyle::parse(v) {
                    self.fov = f;
                }
            } else if let Some(name) = k.strip_prefix("unit.") {
                if let (Some(q), Ok(i)) = (Quantity::ALL.iter().find(|q| format!("{:?}", q) == name), v.parse::<u8>()) {
                    if (i as usize) < options(*q).len() {
                        self.over[*q as usize] = Some(i);
                    }
                }
            }
        }
    }
}

/// How to turn an SI value into chart axis numbers.
#[derive(Clone, Debug)]
pub struct AxisUnit {
    conv: Conv,
    mult: f64,
    pub symbol: String,
}

/// "Flat" is infinite as a 1:n ratio: on a chart axis everything flatter than this is drawn at this value.
const RATIO_FLAT: f64 = 1e4;

impl AxisUnit {
    pub fn apply(&self, si: f64) -> f64 {
        let v = self.conv.apply(si) * self.mult;
        if matches!(self.conv, Conv::Ratio) && !v.is_nan() {
            v.min(RATIO_FLAT)
        } else {
            v
        }
    }

    /// Whether an axis value is at the flat end of a 1:n axis.
    pub fn is_flat(&self, v: f64) -> bool {
        matches!(self.conv, Conv::Ratio) && v >= RATIO_FLAT
    }
}

/// Generic best-fit SI prefix for a value with a known base symbol (e.g. "Sv/h").
pub fn si_fit(value: f64, base: &str, sig: usize) -> String {
    if value == 0.0 || !value.is_finite() {
        return format!("{} {}", sig_text(value, sig), base);
    }
    let mut e3 = ((value.abs().log10() / 3.0).floor() as i32).clamp(-4, 5);
    let mut text = sig_text(value / 10f64.powi(3 * e3), sig);
    if e3 < 5 && text.trim_start_matches('-').parse::<f64>().map(|t| t >= 1000.0).unwrap_or(false) {
        e3 += 1;
        text = sig_text(value / 10f64.powi(3 * e3), sig);
    }
    format!("{} {}{}", text, si_prefix(e3), base)
}

/// Duration like "12m 34s", "1h 05m 09s" or "2d 03h".
pub fn fmt_duration(seconds: f64) -> String {
    if !seconds.is_finite() {
        return "--".to_string();
    }
    let neg = seconds < 0.0;
    let s = seconds.abs().round() as u64;
    let (d, h, m, sec) = (s / 86_400, s % 86_400 / 3600, s % 3600 / 60, s % 60);
    let body = if d > 0 {
        format!("{}d {:02}h", d, h)
    } else if h > 0 {
        format!("{}h {:02}m {:02}s", h, m, sec)
    } else if m > 0 {
        format!("{}m {:02}s", m, sec)
    } else {
        format!("{}s", sec)
    };
    if neg {
        format!("-{}", body)
    } else {
        body
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dose_rate_uses_the_best_fitting_prefix() {
        let m = Units::new();
        // the example from the request: 0.00005 mSv/h is 50 nSv/h
        assert_eq!(m.fmt(Quantity::DoseRate, 0.00005e-3), "50.0 nSv/h");
        assert_eq!(m.fmt(Quantity::DoseRate, 27.8e-6), "27.8 µSv/h");
        assert_eq!(m.fmt(Quantity::DoseRate, 2e-3), "2.00 mSv/h");
        assert_eq!(m.fmt(Quantity::DoseRate, 0.0), "0 Sv/h");
        // rounding carries into the next prefix
        assert_eq!(m.fmt(Quantity::DoseRate, 999.8e-9), "1.00 µSv/h");
        assert_eq!(m.fmt(Quantity::DoseRate, 5e-6), "5.00 µSv/h");
    }

    #[test]
    fn tiny_readings_reach_pico_and_a_flat_slope_reads_flat() {
        let m = Units::new();
        assert_eq!(m.fmt(Quantity::DoseRate, 1e-12), "1.00 pSv/h");
        assert_eq!(m.fmt(Quantity::Irradiance, 5e-10), "500 pW/m²");
        assert_eq!(si_fit(2e-12, "Sv/h", 3), "2.00 pSv/h");
        let mut r = Units::new();
        r.cycle(Quantity::Slope);
        r.cycle(Quantity::Slope);
        assert_eq!(r.label(Quantity::Slope), "ratio 1:n");
        assert_eq!(r.fmt(Quantity::Slope, 0.0), "flat");
        assert_eq!(r.fmt(Quantity::Slope, 10.0), "5.67");
    }

    #[test]
    fn metric_defaults() {
        let m = Units::new();
        assert_eq!(m.fmt(Quantity::Pressure, 610.0), "610 Pa");
        assert_eq!(m.fmt(Quantity::Pressure, 101_325.0), "101 kPa");
        assert_eq!(m.fmt(Quantity::Temperature, 210.0), "-63.1°C");
        assert_eq!(m.fmt(Quantity::Length, 0.5), "500.0 mm");
        assert_eq!(m.fmt(Quantity::Length, 1234.0), "1.234 km");
        assert_eq!(m.fmt(Quantity::Length, -2543.0), "-2.543 km");
        assert_eq!(m.fmt(Quantity::RoverSpeed, 25.0 / 3.6), "25.0 km/h");
        assert_eq!(m.fmt(Quantity::Distance, 2.2561e11), "225.61 Mkm");
        assert_eq!(m.fmt(Quantity::Illuminance, 55_000.0), "55.0 klx");
        assert_eq!(m.fmt(Quantity::Illuminance, 0.0003), "300 µlx");
        assert_eq!(m.fmt(Quantity::Irradiance, 0.0123), "12.3 mW/m²");
        assert_eq!(m.fmt(Quantity::Density, 0.0147), "14.7 g/m³");
        assert_eq!(m.fmt(Quantity::Power, 50_000.0), "50.00 kW");
        assert_eq!(m.fmt(Quantity::Fraction, 0.953), "95.3%");
        assert_eq!(m.fmt(Quantity::Fraction, 0.0007), "700 ppm");
        assert_eq!(m.fmt(Quantity::Fraction, 0.019), "1.90%");
        assert_eq!(m.fmt(Quantity::Slope, 12.3), "12.3°");
    }

    #[test]
    fn imperial_system_and_cycling() {
        let mut m = Units::new();
        m.set_system(System::Imperial);
        assert_eq!(m.fmt(Quantity::Temperature, 210.0), "-81.7°F");
        assert_eq!(m.fmt(Quantity::Length, 0.1), "3.937 in");
        assert_eq!(m.fmt(Quantity::Length, 100.0), "328.1 ft");
        assert_eq!(m.fmt(Quantity::Length, 5000.0), "3.107 mi");
        assert_eq!(m.fmt(Quantity::Pressure, 610.0), "0.0885 psi");
        assert_eq!(m.fmt(Quantity::WindSpeed, 10.0), "22.4 mph");
        assert_eq!(m.fmt(Quantity::Slope, 45.0), "100%");
        // a per-quantity override survives, switching the system clears it
        let mut m = Units::new();
        m.cycle(Quantity::Pressure);
        assert_eq!(m.fmt(Quantity::Pressure, 610.0), "6.10 hPa");
        m.cycle(Quantity::Pressure);
        m.cycle(Quantity::Pressure);
        assert_eq!(m.fmt(Quantity::Pressure, 610.0), "4.58 mmHg");
        m.cycle_system();
        assert_eq!(m.fmt(Quantity::Pressure, 610.0), "0.0885 psi");
    }

    #[test]
    fn si_base_system_uses_plain_units_and_exponents() {
        let mut m = Units::new();
        m.set_system(System::Science);
        assert_eq!(m.fmt(Quantity::Temperature, 210.0), "210.0 K");
        assert_eq!(m.fmt(Quantity::DoseRate, 2.78e-5), "2.78e-5 Sv/h");
        assert_eq!(m.fmt(Quantity::Pressure, 610.0), "610.0 Pa");
    }

    #[test]
    fn settings_round_trip() {
        let mut a = Units::new();
        a.cycle_system();
        a.cycle(Quantity::DoseRate);
        a.cycle_coord_style();
        let text = a.to_text();
        let mut b = Units::new();
        b.apply_text(&text);
        for q in Quantity::ALL {
            assert_eq!(a.label(q), b.label(q));
        }
        assert_eq!(a.system(), b.system());
        assert_eq!(a.coord_style(), b.coord_style());
        // garbage is ignored
        b.apply_text("system=bogus\nunit.Pressure=99\nnonsense\n");
        assert_eq!(b.system(), a.system());
    }

    #[test]
    fn coordinates_and_durations() {
        let mut m = Units::new();
        assert_eq!(m.coord(77.45, false), fmt_dms(77.45, 'E', 'W'));
        m.cycle_coord_style();
        assert_eq!(m.coord(-4.59, true), "4.59000°S");
        m.cycle_coord_style();
        assert_eq!(m.coord(-4.59, true), "-4.59000°");
        assert_eq!(fmt_duration(754.0), "12m 34s");
        assert_eq!(fmt_duration(3909.0), "1h 05m 09s");
        assert_eq!(fmt_duration(190_000.0), "2d 04h");
        assert_eq!(fmt_duration(9.0), "9s");
        assert_eq!(si_fit(0.00005e-3, "Sv/h", 3), "50.0 nSv/h");
    }

    #[test]
    fn a_field_of_view_is_written_in_degrees_minutes_and_seconds_or_in_decimal_degrees_and_reads_back() {
        let mut u = Units::new();
        assert_eq!(u.fov_style(), FovStyle::Dms, "degrees, minutes and seconds are the default");
        for (deg, dms, dec) in [
            (0.01, "0\u{b0}00'36.0\"", "0.01000\u{b0}"),
            (1.0 / 3600.0, "0\u{b0}00'01.0\"", "0.0002778\u{b0}"),
            (70.0, "70\u{b0}00'00.0\"", "70.00000\u{b0}"),
            (180.0, "180\u{b0}00'00.0\"", "180.00000\u{b0}"),
            (1.5, "1\u{b0}30'00.0\"", "1.50000\u{b0}"),
            // 59.99 seconds round up into the next minute, never to 60.0
            (0.999_997, "1\u{b0}00'00.0\"", "1.00000\u{b0}"),
        ] {
            assert_eq!(u.fov(deg), dms, "{}", deg);
            assert!((parse_angle(dms).expect(dms) - deg).abs() < 0.05 / 3600.0, "{} reads back", dms);
            u.cycle_fov_style();
            assert_eq!(u.fov(deg), dec, "{}", deg);
            u.cycle_fov_style();
        }
        // the style is kept with the other units
        u.cycle_fov_style();
        let mut back = Units::new();
        back.apply_text(&u.to_text());
        assert_eq!(back.fov_style(), FovStyle::Decimal);
        back.apply_text("fov=dms\n");
        assert_eq!(back.fov_style(), FovStyle::Dms);
    }

    #[test]
    fn an_angle_is_typed_as_a_number_or_with_the_marks_of_its_units() {
        let near = |t: &str, want: f64| assert!(parse_angle(t).is_some_and(|v| (v - want).abs() < 1e-12), "{:?} -> {:?}, not {}", t, parse_angle(t), want);
        near("0.01", 0.01);
        near("1e-3", 0.001);
        near("36\"", 0.01);
        near("36s", 0.01);
        near("36\u{2033}", 0.01);
        near("0 0 36", 0.01);
        near("0:00:36", 0.01);
        near("1'30\"", 1.5 / 60.0);
        near("1' 30", 1.5 / 60.0);
        near("2\u{b0}30'", 2.5);
        near("2d 30m 36s", 2.51);
        near("0\u{b0}00'01.0\"", 1.0 / 3600.0);
        near("90'", 1.5);
        near(" 70 ", 70.0);
        for bad in ["", "abc", "36\" 1'", "1 2 3 4", "1\u{b0}60'", "1'75\"", "''", "1..2", "--1", "1 2 3s 4", "\"36"] {
            assert_eq!(parse_angle(bad), None, "{:?}", bad);
        }
    }

    #[test]
    fn a_flat_slope_stays_on_a_ratio_axis() {
        let mut m = Units::new();
        m.cycle(Quantity::Slope);
        m.cycle(Quantity::Slope);
        let ax = m.axis(Quantity::Slope, 12.0);
        assert!(ax.apply(0.0).is_finite() && ax.is_flat(ax.apply(0.0)));
        assert!(ax.is_flat(ax.apply(0.001)), "flatter than 1:10000");
        assert!((ax.apply(10.0) - 5.67).abs() < 0.01 && !ax.is_flat(ax.apply(10.0)));
        assert!(ax.apply(f64::NAN).is_nan(), "a missing value is still missing");
        // the other slope units never have a flat end
        let d = Units::new().axis(Quantity::Slope, 12.0);
        assert_eq!(d.apply(0.0), 0.0);
        assert!(!d.is_flat(1e9));
    }

    #[test]
    fn axis_scaling_uses_one_prefix() {
        let m = Units::new();
        let ax = m.axis(Quantity::DoseRate, 30e-6);
        assert_eq!(ax.symbol, "µSv/h");
        assert!((ax.apply(27.8e-6) - 27.8).abs() < 1e-9);
        let t = m.axis(Quantity::Temperature, 250.0);
        assert_eq!(t.symbol, "°C");
        assert!((t.apply(273.15) - 0.0).abs() < 1e-9);
    }
}
