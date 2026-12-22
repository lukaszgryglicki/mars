//! The start screen's logic: where and when the game begins (typed, preset, random or "best"), and how random it is.

use crate::astro::{self, Astro, BODY_SUN};
use crate::chaos::{Chaos, MAX_LEVEL};
use crate::clock;
use crate::comms::{self, LinkKind};
use crate::rover::{SLOPE_DEFAULT_DEG, SLOPE_MAX_DEG, SLOPE_MIN_DEG};
use crate::sim::StartSpec;
use crate::ui::{Pace, TextField};
use crate::util::*;

pub const MIN_UNIX: f64 = 0.0;
pub const MAX_LAT: f64 = 90.0;
/// Two-month windows that "best" looks through, the nearest to `now` first: about a Mars year back.
const BEST_WINDOWS: usize = 12;
/// Mixed into a typed seed to make the stream of random picks.
const SEED_MIX: u64 = 0x57A2_7C0D_E5EE_D001;
/// The year (1 January) before which the random dates of a game with a typed seed fall.
const SEEDED_DATES_END: i32 = 2026;
/// Characters of the randomness field: the longest `prefs::level_text` (1.23456789e-38).
const LEVEL_CHARS: usize = 14;
/// Characters of the slope field: three digits and a decimal point leave room for 60.5.
const SLOPE_CHARS: usize = 6;

/// A climb ability as the form shows it: whole degrees without a point (14), others with up to two decimals (14.25).
pub fn slope_text(deg: f64) -> String {
    trim_num(deg, 2)
}

/// What a climb ability is called: the default, harder or stronger than it, or extreme.
pub fn slope_name(deg: f64) -> &'static str {
    if deg == SLOPE_DEFAULT_DEG {
        "default"
    } else if deg < SLOPE_DEFAULT_DEG {
        "harder"
    } else if deg <= 30.0 {
        "stronger"
    } else {
        "extreme"
    }
}

/// The climb ability after a step in the settings: a tenth of a degree up or down for `dir` +1 and -1 (a degree at the
/// coarse pace, a hundredth at the finest), and for 0 the next of the usual abilities (the one after the last is the first).
pub fn step_slope(deg: f64, dir: i32, pace: Pace) -> f64 {
    const USUAL: [f64; 7] = [4.0, 8.0, 14.0, 20.0, 30.0, 45.0, 60.0];
    let next = if dir == 0 { USUAL.iter().copied().find(|u| *u > deg + 1e-9).unwrap_or(USUAL[0]) } else { deg + dir.signum() as f64 * pace.pick(0.01, 0.1, 1.0) };
    ((next * 100.0).round() / 100.0).clamp(SLOPE_MIN_DEG, SLOPE_MAX_DEG)
}

pub struct Preset {
    pub name: &'static str,
    pub lon: f64,
    pub lat: f64,
    pub note: &'static str,
}

/// Interesting places (east longitude, planetocentric latitude).
pub const PRESETS: [Preset; 14] = [
    Preset { name: "Gale crater", lon: 137.4417, lat: -4.5895, note: "Curiosity's plains below Mount Sharp" },
    Preset { name: "Jezero crater", lon: 77.4509, lat: 18.4447, note: "river delta, Perseverance" },
    Preset { name: "Meridiani Planum", lon: -5.5265, lat: -1.9462, note: "flat hematite plain, Opportunity" },
    Preset { name: "Gusev crater", lon: 175.4729, lat: -14.5684, note: "Spirit's basalt plains" },
    Preset { name: "Utopia Planitia", lon: 109.925, lat: 25.066, note: "Zhurong, ice-rich plains" },
    Preset { name: "Chryse Planitia", lon: -47.9497, lat: 22.2697, note: "Viking 1, outflow plain" },
    Preset { name: "Elysium Planitia", lon: 135.6234, lat: 4.5024, note: "InSight, smooth lava" },
    Preset { name: "Olympus Mons", lon: -133.8, lat: 18.65, note: "the summit caldera, 22 km up" },
    Preset { name: "Valles Marineris", lon: -73.0, lat: -10.3, note: "Melas Chasma, canyon floor" },
    Preset { name: "Hellas Planitia", lon: 70.0, lat: -42.0, note: "the deepest basin" },
    Preset { name: "Noctis Labyrinthus", lon: -100.0, lat: -7.0, note: "maze of canyons" },
    Preset { name: "Cydonia Mensae", lon: -9.5, lat: 40.75, note: "mesas and knobs" },
    Preset { name: "Arsia Mons", lon: -120.1, lat: -8.35, note: "volcano flank" },
    Preset { name: "Planum Boreum edge", lon: 0.0, lat: 80.0, note: "polar ice cap margin" },
];

pub const F_LON: usize = 0;
pub const F_LAT: usize = 1;
pub const F_DATE: usize = 2;
pub const F_LEVEL: usize = 3;
pub const F_RADIO: usize = 4;
pub const F_SLOPE: usize = 5;
pub const F_SEED: usize = 6;
pub const FIELDS: usize = 7;

/// A game ready to be started.
#[derive(Clone, Copy, Debug)]
pub struct Choice {
    pub spec: StartSpec,
    pub chaos: Chaos,
    /// The radio level of the game (see `radio`): not part of the simulation, so not part of `spec`.
    pub radio: f32,
}

pub struct Setup {
    pub lon: TextField,
    pub lat: TextField,
    pub date: TextField,
    pub level: TextField,
    pub radio: TextField,
    pub slope: TextField,
    pub seed: TextField,
    pub focus: usize,
    pub preset: usize,
    pub message: String,
    rng: Rng,
    /// The typed seed the random stream was started from (None: from chance).
    seeded: Option<u64>,
}

pub fn lon_text(lon: f64) -> String {
    fmt_dms(lon, 'E', 'W')
}

pub fn lat_text(lat: f64) -> String {
    fmt_dms(lat, 'N', 'S')
}

pub fn parse_lon(text: &str) -> Option<f64> {
    let v = parse_dms(text, 'E', 'W')?;
    if v.abs() > 360.0 {
        return None;
    }
    Some(wrap180(v))
}

pub fn parse_lat(text: &str) -> Option<f64> {
    let v = parse_dms(text, 'N', 'S')?;
    if v.abs() > MAX_LAT {
        return None;
    }
    Some(v)
}

fn is_word(text: &str, words: &[&str]) -> bool {
    let t = text.trim().to_lowercase();
    words.iter().any(|w| t == *w)
}

impl Setup {
    pub fn new(level: f32, now: f64, astro: Option<&Astro>) -> Setup {
        Setup::with_params(level, crate::radio::DEFAULT_LEVEL, SLOPE_DEFAULT_DEG, now, astro)
    }

    /// The form with the randomness, the radio level and the max slope that it starts with (the last ones used).
    pub fn with_params(level: f32, radio: f32, slope: f64, now: f64, astro: Option<&Astro>) -> Setup {
        let rng = Rng::new(Chaos::entropy_seed() ^ now.to_bits());
        let mut s = Setup {
            lon: TextField::new("", 40),
            lat: TextField::new("", 40),
            date: TextField::new("", 24),
            level: TextField::new(&crate::prefs::level_text(level), LEVEL_CHARS),
            radio: TextField::new(&crate::prefs::level_text(crate::radio::clamp_level(radio)), LEVEL_CHARS),
            slope: TextField::new(&slope_text(slope), SLOPE_CHARS),
            seed: TextField::new("", 20),
            focus: F_LON,
            preset: 0,
            message: String::new(),
            rng,
            seeded: None,
        };
        s.apply_preset(0);
        s.best_date(now, astro);
        s
    }

    pub fn field(&mut self, i: usize) -> &mut TextField {
        match i {
            F_LON => &mut self.lon,
            F_LAT => &mut self.lat,
            F_DATE => &mut self.date,
            F_LEVEL => &mut self.level,
            F_RADIO => &mut self.radio,
            F_SLOPE => &mut self.slope,
            _ => &mut self.seed,
        }
    }

    pub fn field_ref(&self, i: usize) -> &TextField {
        match i {
            F_LON => &self.lon,
            F_LAT => &self.lat,
            F_DATE => &self.date,
            F_LEVEL => &self.level,
            F_RADIO => &self.radio,
            F_SLOPE => &self.slope,
            _ => &self.seed,
        }
    }

    pub fn apply_preset(&mut self, i: usize) {
        self.preset = i % PRESETS.len();
        let p = &PRESETS[self.preset];
        self.lon.set(&lon_text(p.lon));
        self.lat.set(&lat_text(p.lat));
        self.message = format!("{}: {}", p.name, p.note);
    }

    pub fn next_preset(&mut self, step: i32) {
        let n = PRESETS.len() as i32;
        self.apply_preset((self.preset as i32 + step).rem_euclid(n) as usize);
    }

    /// A typed seed drives the random shortcuts too: their stream starts over when the seed changes, and goes back to
    /// chance when it is cleared.
    fn sync_seed(&mut self) {
        let typed = self.explicit_seed().ok().flatten();
        if typed != self.seeded {
            self.rng = Rng::new(typed.map_or_else(Chaos::entropy_seed, |s| s ^ SEED_MIX));
            self.seeded = typed;
        }
    }

    /// A random place, uniform over the surface between 80°S and 80°N.
    pub fn random_place(&mut self) {
        self.sync_seed();
        let lon = self.rng.range(-180.0, 180.0);
        let lat = (self.rng.range(-1.0, 1.0) * (80.0 * DEG).sin()).asin() / DEG;
        self.lon.set(&lon_text(lon));
        self.lat.set(&lat_text(lat));
        self.message = "random place".to_string();
    }

    /// A random moment between 1970-01-01 and now. With a typed seed the draw is over a range that ends on a fixed day
    /// (before `now`, unless the clock is earlier still), so that the seed gives the same date whatever day it is.
    pub fn random_date(&mut self, now: f64) {
        self.sync_seed();
        let end = if self.seeded.is_some() { clock::unix_from_ymdhms(SEEDED_DATES_END, 1, 1, 0, 0, 0.0).min(now) } else { now };
        let t = self.rng.range(MIN_UNIX, end.max(1.0)).floor();
        self.date.set(&clock::format_utc(t));
        self.message = "random date".to_string();
    }

    /// The best moment for the place in the fields: link to Earth up and a long-shadow afternoon, shortly before `now`.
    pub fn best_date(&mut self, now: f64, astro: Option<&Astro>) {
        let (Some(astro), Some(lon), Some(lat)) = (astro, parse_lon(&self.lon.text), parse_lat(&self.lat.text)) else {
            self.date.set(&clock::format_utc((now - 30.0 * 86_400.0).floor()));
            return;
        };
        let from = (now - 120.0 * 86_400.0).max(MIN_UNIX);
        let t = best_moment_before(astro, lon, lat, now).unwrap_or(from);
        self.date.set(&clock::format_utc(t));
        self.message = "best date: link up, afternoon light".to_string();
    }

    /// The seed as typed: Some for a number, None when the field is empty or says "random".
    fn explicit_seed(&self) -> Result<Option<u64>, String> {
        let t = self.seed.text.trim();
        if t.is_empty() || is_word(t, &["random", "r"]) {
            return Ok(None);
        }
        let v = if let Some(h) = t.strip_prefix("0x").or_else(|| t.strip_prefix("0X")) { u64::from_str_radix(h, 16) } else { t.parse::<u64>() };
        v.map(Some).map_err(|_| "the seed must be a whole number (or empty for a random one)".to_string())
    }

    pub fn seed_value(&mut self) -> Result<u64, String> {
        Ok(self.explicit_seed()?.unwrap_or_else(Chaos::entropy_seed))
    }

    pub fn level_value(&self) -> Result<f32, String> {
        match self.level.text.trim().parse::<f32>() {
            Ok(v) if v.is_finite() && (0.0..=MAX_LEVEL).contains(&v) => Ok(v),
            _ => Err(format!("the randomness level is a number from 0 to {}", MAX_LEVEL)),
        }
    }

    pub fn adjust_level(&mut self, delta: f32) {
        let v = self.level_value().unwrap_or(1.0);
        let v = ((v + delta) * 1000.0).round() / 1000.0;
        self.level.set(&format!("{:.3}", v.clamp(0.0, MAX_LEVEL)));
    }

    /// The radio level as typed: from 0 (an ideal link, no loss of quality) to `radio::MAX_LEVEL` (a rescue mode).
    pub fn radio_value(&self) -> Result<f32, String> {
        match self.radio.text.trim().parse::<f32>() {
            Ok(v) if v.is_finite() && (0.0..=crate::radio::MAX_LEVEL).contains(&v) => Ok(v),
            _ => Err(format!("the radio level is a number from 0 to {}", crate::radio::MAX_LEVEL)),
        }
    }

    pub fn adjust_radio(&mut self, delta: f32) {
        let v = self.radio_value().unwrap_or(crate::radio::DEFAULT_LEVEL);
        let v = ((v + delta) * 1000.0).round() / 1000.0;
        self.radio.set(&format!("{:.3}", v.clamp(0.0, crate::radio::MAX_LEVEL)));
    }

    /// The climb ability as typed: degrees, from `SLOPE_MIN_DEG` to `SLOPE_MAX_DEG`.
    pub fn slope_value(&self) -> Result<f64, String> {
        match self.slope.text.trim().parse::<f64>() {
            Ok(v) if v.is_finite() && (SLOPE_MIN_DEG..=SLOPE_MAX_DEG).contains(&v) => Ok(v),
            _ => Err(format!("the maximum slope is a number of degrees from {} to {}", SLOPE_MIN_DEG, SLOPE_MAX_DEG)),
        }
    }

    pub fn adjust_slope(&mut self, delta: f64) {
        let v = self.slope_value().unwrap_or(SLOPE_DEFAULT_DEG);
        self.slope.set(&slope_text((((v + delta) * 100.0).round() / 100.0).clamp(SLOPE_MIN_DEG, SLOPE_MAX_DEG)));
    }

    pub fn valid(&self, i: usize) -> bool {
        match i {
            F_LON => self.lon.text.trim().is_empty() || is_word(&self.lon.text, &["random", "r"]) || parse_lon(&self.lon.text).is_some(),
            F_LAT => self.lat.text.trim().is_empty() || is_word(&self.lat.text, &["random", "r"]) || parse_lat(&self.lat.text).is_some(),
            F_DATE => self.date.text.trim().is_empty() || is_word(&self.date.text, &["random", "r", "best", "b"]) || clock::parse_utc(&self.date.text).is_some(),
            F_LEVEL => self.level_value().is_ok(),
            F_RADIO => self.radio_value().is_ok(),
            F_SLOPE => self.slope_value().is_ok(),
            _ => self.seed.text.trim().is_empty() || is_word(&self.seed.text, &["random", "r"]) || {
                let t = self.seed.text.trim();
                t.parse::<u64>().is_ok() || t.strip_prefix("0x").is_some_and(|h| u64::from_str_radix(h, 16).is_ok())
            },
        }
    }

    /// Turns the fields into a game. "random" (or an empty field) picks at random, "best" picks the best date.
    /// A seed that is typed makes the random picks repeat: the same seed gives the same place, date and heading.
    pub fn choice(&mut self, now: f64, astro: Option<&Astro>) -> Result<Choice, String> {
        let explicit = self.explicit_seed()?;
        if let Some(s) = explicit {
            self.rng = Rng::new(s ^ SEED_MIX);
            self.seeded = explicit;
        }
        if is_word(&self.lon.text, &["random", "r", ""]) || is_word(&self.lat.text, &["random", "r", ""]) {
            let (lon_blank, lat_blank) = (is_word(&self.lon.text, &["random", "r", ""]), is_word(&self.lat.text, &["random", "r", ""]));
            let (keep_lon, keep_lat) = (self.lon.text.clone(), self.lat.text.clone());
            self.random_place();
            if !lon_blank {
                self.lon.set(&keep_lon);
            }
            if !lat_blank {
                self.lat.set(&keep_lat);
            }
        }
        let lon = parse_lon(&self.lon.text).ok_or("longitude: use degrees, minutes, seconds like 137°26'30\"E, or decimal degrees (negative = west)")?;
        let lat = parse_lat(&self.lat.text).ok_or_else(|| format!("latitude: use degrees, minutes, seconds like 4°35'22\"S, or decimal degrees; at most {}° from the equator", MAX_LAT))?;
        if is_word(&self.date.text, &["random", "r", ""]) {
            self.random_date(now);
        } else if is_word(&self.date.text, &["best", "b"]) {
            self.best_date(now, astro);
        }
        let unix = clock::parse_utc(&self.date.text).ok_or("date: use YYYY-MM-DD HH:MI:SS (UTC)")?;
        if unix < MIN_UNIX {
            return Err("the date cannot be before 1970-01-01 00:00:00".to_string());
        }
        if unix > now {
            return Err(format!("the date cannot be in the future (now is {})", clock::format_utc(now)));
        }
        let level = self.level_value()?;
        let radio = self.radio_value()?;
        let max_slope_deg = self.slope_value()?;
        let seed = explicit.unwrap_or_else(Chaos::entropy_seed);
        // the heading follows from the start itself: level 0 (and any typed seed) repeats the same game
        let hseed = if level <= 0.0 { 0 } else { seed };
        let mut h = Rng::new(hseed ^ lon.to_bits().rotate_left(13) ^ lat.to_bits().rotate_left(29) ^ unix.to_bits().rotate_left(47));
        let heading = h.range(0.0, 360.0).floor();
        Ok(Choice { spec: StartSpec { lon, lat, unix, heading_deg: heading, max_slope_deg }, chaos: Chaos::new(level, seed), radio })
    }
}

/// First moment after `from` (within `span_s`) at which the link to Earth is lost after having been up for at least
/// `up_for_s` (a short relay pass does not count), scanning every minute.
pub fn first_link_loss(astro: &Astro, lon: f64, lat: f64, from: f64, span_s: f64, up_for_s: f64) -> Option<f64> {
    let up = |t: f64| comms::link_state(astro, clock::et_from_unix(t), lon, lat, 0.0, 0.5, &|_| 0.0).map(|l| l.up());
    let mut t = from;
    let mut up_since = up(t)?.then_some(t);
    while t < from + span_s {
        t += 60.0;
        if up(t)? {
            up_since.get_or_insert(t);
        } else if up_since.is_some_and(|s| t - s >= up_for_s) {
            return Some(t);
        } else {
            up_since = None;
        }
    }
    None
}

/// What the chosen place and date will be like, shown on the start screen before the game begins.
pub struct Preview {
    pub ltst_h: f64,
    pub sun_el_deg: f64,
    pub ls_deg: f64,
    pub mars_date: Option<String>,
    pub link: comms::LinkState,
}

pub fn preview(astro: &Astro, lon: f64, lat: f64, unix: f64) -> Option<Preview> {
    let et = clock::et_from_unix(unix);
    let frame = astro.frame(et);
    let sun = astro.mars_to(BODY_SUN, et)?;
    let enu = astro::enu(lon, lat);
    let (_, el) = astro::az_el(enu.local(frame.m.mulv(sun.unit())));
    let link = comms::link_state(astro, et, lon, lat, 0.0, 0.5, &|_| 0.0)?;
    Some(Preview {
        ltst_h: astro::ltst_hours(frame.m.mulv(sun), lon),
        sun_el_deg: el / DEG,
        ls_deg: astro.ls_deg(et).unwrap_or(0.0),
        mars_date: astro.mars_date(unix, lon).map(|m| format!("{} {:02}, Mars year {}", m.month_name, m.sol, m.year)),
        link,
    })
}

impl Setup {
    /// Longitude, latitude and date when all three fields hold concrete values (not "random" or "best").
    pub fn concrete(&self) -> Option<(f64, f64, f64)> {
        Some((parse_lon(&self.lon.text)?, parse_lat(&self.lat.text)?, clock::parse_utc(&self.date.text)?))
    }
}

/// The best moment (see `best_moment`) in the year before `now`: the first one found from four months before it, else from
/// two months earlier, and so on back for about a Mars year in all (near a pole the Sun and Earth are above the horizon
/// together for only a part of it).
pub fn best_moment_before(astro: &Astro, lon: f64, lat: f64, now: f64) -> Option<f64> {
    let from = (now - 120.0 * 86_400.0).max(MIN_UNIX);
    (0..BEST_WINDOWS).find_map(|k| best_moment(astro, lon, lat, (from - k as f64 * 60.0 * 86_400.0).max(MIN_UNIX)))
}

/// First moment from `from` (up to four sols later) with a working link and a pleasant afternoon sun; failing that,
/// the first daylight moment with a link in the next two months.
pub fn best_moment(astro: &Astro, lon: f64, lat: f64, from: f64) -> Option<f64> {
    let probe = |t: f64| -> Option<(f64, f64, bool, f32)> {
        let et = clock::et_from_unix(t);
        let frame = astro.frame(et);
        let sun = astro.mars_to(BODY_SUN, et)?;
        let enu = astro::enu(lon, lat);
        let (_, el) = astro::az_el(enu.local(frame.m.mulv(sun.unit())));
        let ltst = astro::ltst_hours(frame.m.mulv(sun), lon);
        let link = comms::link_state(astro, et, lon, lat, 0.0, 0.5, &|_| 0.0)?;
        Some((el / DEG, ltst, link.kind != LinkKind::None, link.quality))
    };
    let mut t = from;
    while t < from + 4.0 * SOL_S {
        if let Some((el, ltst, up, q)) = probe(t) {
            if up && q >= 0.45 && (14.0..=17.0).contains(&ltst) && (12.0..=45.0).contains(&el) {
                return Some(t.floor());
            }
        }
        t += 600.0;
    }
    let mut t = from;
    while t < from + 60.0 * 86_400.0 {
        if let Some((el, _, up, q)) = probe(t) {
            if up && q >= 0.3 && el >= 8.0 {
                return Some(t.floor());
            }
        }
        t += 1200.0;
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn astro() -> Option<std::sync::Arc<Astro>> {
        crate::sim::tests::astro()
    }

    #[test]
    fn coordinates_accept_degrees_minutes_seconds_and_decimals() {
        let lon = parse_lon("137°26'30\"E").unwrap();
        assert!((lon - 137.441_666).abs() < 1e-4);
        assert!((parse_lon("137 26 30 W").unwrap() + 137.441_666).abs() < 1e-4);
        assert!((parse_lon("200").unwrap() + 160.0).abs() < 1e-9, "east longitudes beyond 180 wrap");
        assert!(parse_lon("400").is_none() && parse_lon("east").is_none());
        assert!((parse_lat("4 35 22 S").unwrap() + 4.589_444).abs() < 1e-4);
        assert_eq!((parse_lat("86"), parse_lat("-90"), parse_lat("90 N")), (Some(86.0), Some(-90.0), Some(90.0)));
        assert!((parse_lat("89 59 59.9 S").unwrap() + 89.999_972).abs() < 1e-6);
        assert!(parse_lat("90.1").is_none() && parse_lat("95").is_none() && parse_lat("-91 S").is_none());
        assert_eq!(parse_lat("N"), None);
        let text = lat_text(-4.5895);
        assert!((parse_lat(&text).unwrap() + 4.5895).abs() < 2e-4, "{}", text);
    }

    #[test]
    fn every_preset_is_a_valid_place() {
        for p in PRESETS.iter() {
            assert!(parse_lon(&lon_text(p.lon)).is_some(), "{}", p.name);
            assert!(parse_lat(&lat_text(p.lat)).is_some(), "{}", p.name);
        }
    }

    #[test]
    fn the_form_makes_a_game_or_explains_what_is_wrong() {
        let now = clock::unix_from_ymdhms(2026, 12, 21, 12, 0, 0.0);
        let mut s = Setup::new(1.0, now, None);
        s.date.set("2021-03-10 12:00:00");
        let c = s.choice(now, None).unwrap();
        assert!((c.spec.lon - 137.4417).abs() < 1e-3 && (c.spec.lat + 4.5895).abs() < 1e-3);
        assert_eq!(c.spec.unix, clock::unix_from_ymdhms(2021, 3, 10, 12, 0, 0.0));
        assert_eq!(c.chaos.level(), 1.0);

        s.level.set("0");
        assert!(s.choice(now, None).unwrap().chaos.is_deterministic());
        s.level.set("0.755");
        assert!((s.choice(now, None).unwrap().chaos.level() - 0.755).abs() < 1e-6);
        s.level.set("2.5");
        assert!(s.choice(now, None).unwrap_err().contains("randomness"));
        s.level.set("1");

        s.date.set("1969-12-31 23:59:59");
        assert!(s.choice(now, None).unwrap_err().contains("1970"));
        s.date.set("2027-01-01 00:00:00");
        assert!(s.choice(now, None).unwrap_err().contains("future"));
        s.date.set("2021-13-40 00:00:00");
        assert!(s.choice(now, None).unwrap_err().contains("YYYY-MM-DD"));
        s.date.set("1970-01-01 00:00:00");
        assert!(s.choice(now, None).is_ok());
        s.date.set("2021-03-10 12:00:00");

        s.lat.set("95");
        assert!(s.choice(now, None).unwrap_err().contains("latitude"));
        s.lat.set("-4.5895");
        s.seed.set("abc");
        assert!(!s.valid(F_SEED) && s.choice(now, None).is_err());
        s.seed.set("0xFF");
        assert!(s.valid(F_SEED));
        assert_eq!(s.seed_value(), Ok(255));
    }

    #[test]
    fn the_max_slope_field_starts_at_the_default_is_kept_in_range_and_goes_into_the_game() {
        let now = clock::unix_from_ymdhms(2026, 12, 21, 12, 0, 0.0);
        let mut s = Setup::new(1.0, now, None);
        s.date.set("2021-03-10 12:00:00");
        assert_eq!((s.slope.text.as_str(), s.slope_value(), s.valid(F_SLOPE)), ("14", Ok(14.0), true));
        assert_eq!(s.choice(now, None).unwrap().spec.max_slope_deg, 14.0);
        // a game that was given another one at the start (the last one played) shows it
        let t = Setup::with_params(1.0, 1.0, 33.5, now, None);
        assert_eq!((t.slope.text.as_str(), t.slope_value()), ("33.5", Ok(33.5)));
        // the arrows move it by a degree, and stop at both ends
        s.adjust_slope(1.0);
        assert_eq!(s.slope_value(), Ok(15.0));
        s.adjust_slope(-1.0);
        s.adjust_slope(-1.0);
        assert_eq!(s.slope_value(), Ok(13.0));
        for _ in 0..80 {
            s.adjust_slope(-1.0);
        }
        assert_eq!(s.slope.text, "4", "no harder than the hardest game");
        for _ in 0..80 {
            s.adjust_slope(5.0);
        }
        assert_eq!(s.slope.text, "60", "and no stronger than the strongest rover");
        // typed values: in range they are the game's, outside the range or text they are refused with the reason
        for (typed, ok) in [("4", true), ("60", true), ("14.5", true), (" 20 ", true), ("3.9", false), ("60.1", false), ("0", false), ("-5", false), ("abc", false), ("", false), ("NaN", false), ("inf", false)] {
            s.slope.set(typed);
            assert_eq!(s.valid(F_SLOPE), ok, "{:?}", typed);
            let r = s.choice(now, None);
            assert_eq!(r.is_ok(), ok, "{:?}", typed);
            if !ok {
                assert!(r.unwrap_err().contains("maximum slope"), "{:?}", typed);
            } else {
                assert_eq!(r.unwrap().spec.max_slope_deg, typed.trim().parse::<f64>().unwrap());
            }
        }
        // an arrow on a field with nonsense starts from the default
        s.slope.set("abc");
        s.adjust_slope(1.0);
        assert_eq!(s.slope_value(), Ok(15.0));
    }

    #[test]
    fn climb_abilities_are_named_and_stepped_in_the_settings() {
        use Pace::{Coarse, Fine, Normal};
        assert_eq!((slope_text(14.0), slope_text(14.04), slope_text(14.004), slope_text(14.5), slope_text(60.0)), ("14".to_string(), "14.04".to_string(), "14".to_string(), "14.5".to_string(), "60".to_string()));
        assert_eq!((slope_name(14.0), slope_name(4.0), slope_name(13.9), slope_name(14.1), slope_name(30.0), slope_name(30.1), slope_name(60.0)), ("default", "harder", "harder", "stronger", "stronger", "extreme", "extreme"));
        // a tenth of a degree a step, a degree when coarse, a hundredth at the finest; no step leaves a rounding error behind
        assert_eq!((step_slope(14.0, 1, Normal), step_slope(14.0, -1, Normal), step_slope(14.0, 1, Coarse), step_slope(14.0, -1, Coarse), step_slope(14.0, 1, Fine), step_slope(14.0, -1, Fine)), (14.1, 13.9, 15.0, 13.0, 14.01, 13.99));
        assert_eq!((step_slope(4.0, -1, Normal), step_slope(4.05, -1, Coarse), step_slope(60.0, 1, Normal), step_slope(59.5, 1, Coarse)), (4.0, 4.0, 60.0, 60.0), "both ends stop it");
        let mut v = 4.0;
        for _ in 0..30 {
            v = step_slope(v, 1, Normal);
        }
        assert_eq!(v, 7.0, "thirty steps of a tenth");
        for _ in 0..30 {
            v = step_slope(v, -1, Normal);
        }
        assert_eq!(v, 4.0, "and back to where it began");
        // Enter goes through the usual abilities and round again
        let mut v = 4.0;
        let mut seen = vec![v];
        for _ in 0..7 {
            v = step_slope(v, 0, Fine);
            seen.push(v);
        }
        assert_eq!(seen, [4.0, 8.0, 14.0, 20.0, 30.0, 45.0, 60.0, 4.0]);
        assert_eq!(step_slope(10.0, 0, Normal), 14.0, "from between two it goes to the next");
    }

    #[test]
    fn the_slope_field_steps_by_tenths_hundredths_and_degrees() {
        let now = clock::unix_from_ymdhms(2026, 12, 21, 12, 0, 0.0);
        let mut s = Setup::new(1.0, now, None);
        s.adjust_slope(0.1);
        assert_eq!(s.slope.text, "14.1");
        s.adjust_slope(0.01);
        assert_eq!(s.slope.text, "14.11");
        s.adjust_slope(-0.1);
        s.adjust_slope(-0.01);
        assert_eq!(s.slope.text, "14", "no rounding error is left behind");
        s.adjust_slope(1.0);
        assert_eq!(s.slope.text, "15");
        for _ in 0..3 {
            s.adjust_level(0.01);
        }
        assert_eq!(s.level.text, "1.030");
        s.adjust_level(-0.001);
        assert_eq!(s.level.text, "1.029");
        s.adjust_level(-0.1);
        assert_eq!(s.level.text, "0.929");
    }

    #[test]
    fn a_seed_or_level_zero_repeats_the_whole_start() {
        let now = clock::unix_from_ymdhms(2026, 12, 21, 12, 0, 0.0);
        let start = |level: &str, seed: &str, random_place: bool| {
            let mut s = Setup::new(1.0, now, None);
            s.date.set("2021-03-10 12:00:00");
            s.level.set(level);
            s.seed.set(seed);
            if random_place {
                s.lon.set("random");
                s.lat.set("random");
                s.date.set("random");
            }
            let c = s.choice(now, None).unwrap();
            (c.spec.lon, c.spec.lat, c.spec.unix, c.spec.heading_deg, c.chaos.seed)
        };
        // level 0 needs no seed for the same heading
        assert_eq!(start("0", "", false).3, start("0", "", false).3);
        // a typed seed repeats a random place, date and heading
        assert_eq!(start("1", "7", true), start("1", "7", true));
        assert_ne!(start("1", "7", true).0, start("1", "8", true).0);
        // without a seed a new game is different
        assert_ne!(start("1", "", true).4, start("1", "", true).4);
    }

    #[test]
    fn a_typed_seed_repeats_the_shortcut_keys_too() {
        let (day1, day2) = (clock::unix_from_ymdhms(2028, 6, 1, 12, 0, 0.0), clock::unix_from_ymdhms(2031, 5, 1, 6, 0, 0.0));
        let presses = |seed: &str, now: f64, n: usize| {
            let mut s = Setup::new(1.0, now, None);
            s.seed.set(seed);
            (0..n)
                .map(|_| {
                    s.random_place();
                    s.random_date(now);
                    (s.lon.text.clone(), s.lat.text.clone(), s.date.text.clone())
                })
                .collect::<Vec<_>>()
        };
        let a = presses("7", day1, 3);
        assert_eq!(a, presses("7", day1, 3), "the same seed and presses give the same picks");
        assert_eq!(a, presses("7", day2, 3), "on any day");
        assert_ne!(a[0], a[1], "every press draws the next place");
        assert_ne!(a[0], presses("8", day1, 1)[0]);
        // the blank fields of a start made without the keys get the very same first picks
        let mut s = Setup::new(1.0, day1, None);
        s.seed.set("7");
        s.lon.set("");
        s.lat.set("");
        s.date.set("");
        let c = s.choice(day1, None).unwrap();
        assert_eq!((lon_text(c.spec.lon), lat_text(c.spec.lat)), (a[0].0.clone(), a[0].1.clone()));
        assert_eq!(clock::format_utc(c.spec.unix), a[0].2);
        // a seed that is cleared again leaves the keys to chance
        let cleared = || {
            let mut s = Setup::new(1.0, day1, None);
            s.seed.set("7");
            s.random_place();
            s.seed.set("");
            std::thread::sleep(std::time::Duration::from_millis(2));
            s.random_place();
            s.lon.text.clone()
        };
        assert_ne!(cleared(), cleared());
        // a draw that is cut by the clock must not make the same seed give another date on another day
        let (before, after) = (clock::unix_from_ymdhms(2026, 12, 21, 12, 0, 0.0), clock::unix_from_ymdhms(2026, 12, 28, 12, 0, 0.0));
        for seed in 1..2500u32 {
            let date = |now: f64| {
                let mut s = Setup::new(1.0, now, None);
                s.seed.set(&seed.to_string());
                s.random_date(now);
                s.date.text
            };
            assert_eq!(date(before), date(after), "seed {}", seed);
        }
        // a clock set before the end of the drawn range is respected
        let early = clock::unix_from_ymdhms(1990, 1, 1, 0, 0, 0.0);
        for seed in 1..40 {
            let mut s = Setup::new(1.0, early, None);
            s.seed.set(&seed.to_string());
            s.random_date(early);
            assert!(clock::parse_utc(&s.date.text).unwrap() <= early);
        }
    }

    #[test]
    fn without_a_seed_the_random_dates_reach_up_to_now() {
        let now = clock::unix_from_ymdhms(2040, 3, 1, 0, 0, 0.0);
        let mut s = Setup::new(1.0, now, None);
        let dates: Vec<f64> = (0..300)
            .map(|_| {
                s.random_date(now);
                clock::parse_utc(&s.date.text).unwrap()
            })
            .collect();
        assert!(dates.iter().all(|t| (MIN_UNIX..=now).contains(t)));
        assert!(dates.iter().any(|t| *t > clock::unix_from_ymdhms(2027, 1, 1, 0, 0, 0.0)), "dates after 2026 are drawn too");
    }

    #[test]
    fn the_randomness_field_holds_any_level_the_game_can_write() {
        for level in [0.0f32, 1.0, 2.0, 0.755, 4e-7, 1.234567e-8, 0.123_456_79, 1.9999999, 1.234_567_9e-38] {
            let mut s = Setup::new(level, 1.6e9, None);
            assert_eq!(s.level_value().unwrap(), level, "{}", s.level.text);
            // typed in whole, as a person could
            let text = crate::prefs::level_text(level);
            s.level.set("");
            s.level.insert(&text);
            assert_eq!(s.level_value().unwrap(), level, "typed {}", text);
        }
    }

    #[test]
    fn random_choices_stay_in_range() {
        let now = clock::unix_from_ymdhms(2026, 12, 21, 12, 0, 0.0);
        let mut s = Setup::new(1.0, now, None);
        let mut dates = Vec::new();
        for _ in 0..200 {
            s.random_place();
            s.random_date(now);
            let (lon, lat) = (parse_lon(&s.lon.text).unwrap(), parse_lat(&s.lat.text).unwrap());
            assert!(lat.abs() <= 80.001 && lon.abs() <= 180.0);
            let t = clock::parse_utc(&s.date.text).unwrap();
            assert!((MIN_UNIX..=now).contains(&t));
            dates.push(t);
        }
        let (lo, hi) = (dates.iter().cloned().fold(f64::MAX, f64::min), dates.iter().cloned().fold(f64::MIN, f64::max));
        assert!(hi - lo > 20.0 * 365.0 * 86_400.0, "the random dates spread over the whole range");

        // the words "random" and "best" work in the fields, and blank fields are randomised
        s.lon.set("random");
        s.lat.set("");
        s.date.set("random");
        let c = s.choice(now, None).unwrap();
        assert!(c.spec.lat.abs() <= 85.0 && c.spec.unix <= now);
        s.lon.set("10 E");
        s.lat.set("random");
        let c = s.choice(now, None).unwrap();
        assert!((c.spec.lon - 10.0).abs() < 1e-6, "a typed longitude is kept when only the latitude is random");
    }

    #[test]
    fn the_preview_describes_the_chosen_moment() {
        let Some(a) = astro() else {
            eprintln!("SKIP: no ephemeris");
            return;
        };
        let t = clock::unix_from_ymdhms(2021, 3, 10, 12, 0, 0.0);
        let p = preview(&a, 137.4417, -4.5895, t).unwrap();
        assert!((0.0..24.0).contains(&p.ltst_h) && p.sun_el_deg.abs() <= 90.0);
        assert!(p.link.owlt_s > 150.0 && p.link.owlt_s < 1300.0, "{}", p.link.owlt_s);
        assert!(p.mars_date.is_some());
        let mut s = Setup::new(1.0, t, None);
        s.date.set("2021-03-10 12:00:00");
        assert!(s.concrete().is_some());
        s.date.set("best");
        assert!(s.concrete().is_none());
    }

    #[test]
    fn the_level_buttons_stay_within_zero_and_two() {
        let mut s = Setup::new(1.0, 1.6e9, None);
        for _ in 0..40 {
            s.adjust_level(0.05);
        }
        assert_eq!(s.level.text, "2.000");
        for _ in 0..60 {
            s.adjust_level(-0.05);
        }
        assert_eq!(s.level.text, "0.000");
        s.adjust_level(0.755);
        assert_eq!(s.level.text, "0.755");
    }

    #[test]
    fn the_radio_level_field_starts_at_the_given_level_is_kept_in_range_and_goes_into_the_game() {
        let now = clock::unix_from_ymdhms(2026, 12, 21, 12, 0, 0.0);
        let mut s = Setup::new(1.0, now, None);
        s.date.set("2021-03-10 12:00:00");
        assert_eq!((s.radio.text.as_str(), s.radio_value(), s.valid(F_RADIO)), ("1.000", Ok(1.0), true));
        assert_eq!(s.choice(now, None).unwrap().radio, 1.0);
        // a form given the level last used shows it; a level that cannot be used shows the default or the nearest one
        let t = Setup::with_params(1.0, 0.25, 14.0, now, None);
        assert_eq!((t.radio.text.as_str(), t.radio_value()), ("0.250", Ok(0.25)));
        assert_eq!(Setup::with_params(1.0, 7.0, 14.0, now, None).radio.text, "2.000");
        assert_eq!(Setup::with_params(1.0, -3.0, 14.0, now, None).radio.text, "0.000");
        assert_eq!(Setup::with_params(1.0, f32::NAN, 14.0, now, None).radio.text, "1.000");
        // typed values: in range they are the game's, outside it or text they are refused with the reason
        for (typed, ok) in [("0", true), ("2", true), ("0.002", true), (" 1.5 ", true), ("2.001", false), ("-0.1", false), ("abc", false), ("", false), ("NaN", false), ("inf", false)] {
            s.radio.set(typed);
            assert_eq!(s.valid(F_RADIO), ok, "{:?}", typed);
            let r = s.choice(now, None);
            assert_eq!(r.is_ok(), ok, "{:?}", typed);
            match r {
                Ok(c) => assert_eq!(c.radio, typed.trim().parse::<f32>().unwrap(), "{:?}", typed),
                Err(e) => assert!(e.contains("radio level"), "{:?}: {}", typed, e),
            }
        }
        // the radio level is no part of the simulation: the same start with another level is the same game
        s.radio.set("0");
        let a = s.choice(now, None).unwrap();
        s.radio.set("2");
        let b = s.choice(now, None).unwrap();
        assert_eq!((a.radio, b.radio), (0.0, 2.0));
        assert_eq!((a.spec.lon, a.spec.lat, a.spec.unix, a.spec.max_slope_deg), (b.spec.lon, b.spec.lat, b.spec.unix, b.spec.max_slope_deg));
        // randomness is checked first, then the radio level, then the slope
        s.level.set("9");
        s.radio.set("9");
        s.slope.set("99");
        assert!(s.choice(now, None).unwrap_err().contains("randomness"));
        s.level.set("1");
        assert!(s.choice(now, None).unwrap_err().contains("radio level"));
        s.radio.set("1");
        assert!(s.choice(now, None).unwrap_err().contains("maximum slope"));
    }

    #[test]
    fn the_radio_buttons_step_finely_and_stay_within_zero_and_two() {
        let mut s = Setup::new(1.0, 1.6e9, None);
        s.adjust_radio(0.001);
        assert_eq!(s.radio.text, "1.001");
        s.adjust_radio(0.01);
        s.adjust_radio(0.1);
        assert_eq!(s.radio.text, "1.111");
        s.adjust_radio(-0.1);
        s.adjust_radio(-0.01);
        s.adjust_radio(-0.001);
        assert_eq!(s.radio.text, "1.000", "no rounding error is left behind");
        for _ in 0..40 {
            s.adjust_radio(0.1);
        }
        assert_eq!(s.radio.text, "2.000");
        for _ in 0..60 {
            s.adjust_radio(-0.1);
        }
        assert_eq!(s.radio.text, "0.000", "level 0 is reached: the ideal link");
        // an arrow on a field with nonsense starts from the default
        s.radio.set("abc");
        s.adjust_radio(0.1);
        assert_eq!(s.radio.text, "1.100");
        // the radio buttons never touch the other levels
        assert_eq!((s.level.text.as_str(), s.slope.text.as_str()), ("1.000", "14"));
    }

    #[test]
    fn every_field_of_the_form_is_a_field_of_its_own() {
        let mut s = Setup::new(1.0, 1.6e9, None);
        for i in 0..FIELDS {
            s.field(i).set(&format!("{}", i + 10));
        }
        let texts = [&s.lon.text, &s.lat.text, &s.date.text, &s.level.text, &s.radio.text, &s.slope.text, &s.seed.text];
        assert_eq!(texts.len(), FIELDS);
        for (i, t) in texts.iter().enumerate() {
            assert_eq!(**t, format!("{}", i + 10), "field {}", i);
            assert_eq!(s.field_ref(i).text, format!("{}", i + 10), "field_ref {}", i);
        }
    }

    #[test]
    fn a_link_loss_comes_after_a_long_stretch_of_link() {
        let Some(a) = astro() else {
            eprintln!("SKIP: no ephemeris");
            return;
        };
        let (lon, lat) = (137.4417, -4.5895);
        let from = clock::unix_from_ymdhms(2021, 3, 1, 0, 0, 0.0);
        let up = |t: f64| comms::link_state(&a, clock::et_from_unix(t), lon, lat, 0.0, 0.5, &|_| 0.0).unwrap().up();
        let short = first_link_loss(&a, lon, lat, from, 30.0 * 86_400.0, 0.0).expect("some loss in 30 days");
        let long = first_link_loss(&a, lon, lat, from, 30.0 * 86_400.0, 2_600.0).expect("a loss after a long link in 30 days");
        assert!(long >= short && !up(long));
        // the link was there at every minute of the 2600 s before it
        for k in 1..=43 {
            assert!(up(long - 60.0 * k as f64), "down {} s before the loss", 60 * k);
        }
    }

    #[test]
    fn the_best_moment_has_a_link_and_afternoon_light() {
        let Some(a) = astro() else {
            eprintln!("SKIP: no ephemeris");
            return;
        };
        let now = clock::unix_from_ymdhms(2026, 12, 21, 12, 0, 0.0);
        let mut s = Setup::new(1.0, now, Some(&*a));
        s.apply_preset(0);
        s.best_date(now, Some(&*a));
        let t = clock::parse_utc(&s.date.text).unwrap();
        assert!(t <= now && t > now - 200.0 * 86_400.0);
        let (lon, lat) = (137.4417, -4.5895);
        let et = clock::et_from_unix(t);
        let link = comms::link_state(&a, et, lon, lat, 0.0, 0.5, &|_| 0.0).unwrap();
        assert!(link.kind != LinkKind::None, "{}", clock::format_utc(t));
        let at = crate::world::atmosphere(&a, &Chaos::default(), &crate::env::Site { lon, lat, alt_m: -4400.0 }, 0.0, t, &Default::default()).unwrap();
        assert!(at.sky.sun_el > 5.0 * DEG, "sun {:.1} deg at {}", at.sky.sun_el / DEG, clock::format_utc(t));
    }

    #[test]
    fn the_best_moment_at_a_pole_has_the_link_and_the_sun_up() {
        let Some(a) = astro() else {
            eprintln!("SKIP: no ephemeris");
            return;
        };
        let now = clock::unix_from_ymdhms(2026, 12, 21, 12, 0, 0.0);
        for (lon, lat) in [(0.0, 90.0), (0.0, -90.0), (100.0, 89.5), (-40.0, -88.0)] {
            let mut s = Setup::new(1.0, now, Some(&*a));
            s.lon.set(&lon_text(lon));
            s.lat.set(&lat_text(lat));
            s.best_date(now, Some(&*a));
            let t = clock::parse_utc(&s.date.text).unwrap();
            assert!(t <= now && t > now - 900.0 * 86_400.0, "{} {}: {}", lon, lat, s.date.text);
            let link = comms::link_state(&a, clock::et_from_unix(t), lon, lat, 0.0, 0.5, &|_| 0.0).unwrap();
            assert!(link.kind != LinkKind::None, "{} {}: no link at {}", lon, lat, s.date.text);
            let at = crate::world::atmosphere(&a, &Chaos::default(), &crate::env::Site { lon, lat, alt_m: -3500.0 }, 0.0, t, &Default::default()).unwrap();
            assert!(at.sky.sun_el > 5.0 * DEG, "{} {}: sun {:.1} deg at {}", lon, lat, at.sky.sun_el / DEG, s.date.text);
        }
    }
}
