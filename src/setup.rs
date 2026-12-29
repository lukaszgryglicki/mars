//! The start screen's logic: where and when the game begins (typed, preset, random or "best"), and how random it is.

use crate::astro::{self, Astro, BODY_SUN};
use crate::chaos::{Chaos, MAX_LEVEL};
use crate::clock;
use crate::comms::{self, LinkKind};
use crate::rover::{SLOPE_DEFAULT_DEG, SLOPE_MAX_DEG, SLOPE_MIN_DEG};
use crate::sim::{StartSpec, MAST_MAX_M};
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

/// Characters of the camera mast field: 150.25 and a little more.
const MAST_CHARS: usize = 8;

/// A height of the camera mast as the form shows it: whole metres without a point (30), others with up to two decimals.
pub fn mast_text(m: f64) -> String {
    trim_num(m, 2)
}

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

/// Interesting places (east longitude, planetocentric latitude). The first `CORE_PLACES` are the ones that
/// `marsrover ctx-fetch presets` downloads the 5 m tiles of (`all-places` takes all of them); the start screen lists them all.
pub const PRESETS: [Preset; 89] = [
    Preset { name: "Gale crater", lon: 137.4417, lat: -4.5895, note: "Curiosity's plains below Mount Sharp" },
    Preset { name: "Jezero crater", lon: 77.4509, lat: 18.4447, note: "river delta, Perseverance" },
    Preset { name: "Meridiani Planum", lon: -5.5265, lat: -1.9462, note: "flat hematite plain, Opportunity" },
    Preset { name: "Gusev crater", lon: 175.4729, lat: -14.5684, note: "Spirit's basalt plains" },
    Preset { name: "Utopia Planitia", lon: 109.925, lat: 25.066, note: "Zhurong, ice-rich plains" },
    Preset { name: "Chryse Planitia", lon: -47.9497, lat: 22.2697, note: "Viking 1, outflow plain" },
    Preset { name: "Elysium Planitia", lon: 135.6234, lat: 4.5024, note: "InSight, smooth lava" },
    Preset { name: "Olympus Mons", lon: -133.8, lat: 18.65, note: "the summit caldera, 20 km up (the rim is at 21)" },
    Preset { name: "Valles Marineris", lon: -73.0, lat: -10.3, note: "Melas Chasma, canyon floor" },
    Preset { name: "Hellas Planitia", lon: 70.0, lat: -42.0, note: "the deepest basin" },
    Preset { name: "Noctis Labyrinthus", lon: -100.0, lat: -7.0, note: "maze of canyons" },
    Preset { name: "Cydonia Mensae", lon: -9.5, lat: 40.75, note: "mesas and knobs" },
    Preset { name: "Arsia Mons", lon: -120.1, lat: -8.35, note: "volcano flank" },
    Preset { name: "Planum Boreum edge", lon: 0.0, lat: 80.0, note: "polar ice cap margin" },
    // the poles and the caps
    Preset { name: "North Pole", lon: 0.0, lat: 90.0, note: "the exact pole: the Sun circles the horizon, CO2 frost in winter" },
    Preset { name: "South Pole", lon: 0.0, lat: -90.0, note: "the exact pole: the residual CO2 cap, 3.9 km up" },
    Preset { name: "Planum Australe", lon: 0.0, lat: -87.0, note: "the south polar layered deposits, 4.7 km up" },
    Preset { name: "Korolev crater", lon: 165.0, lat: 73.0, note: "an 82 km crater of ice, far north" },
    Preset { name: "Mars Polar Lander", lon: 165.0, lat: -76.0, note: "the far south, where a lander was lost in 1999" },
    Preset { name: "Phoenix", lon: -125.75, lat: 68.22, note: "ice just under the soil, far north" },
    // landers
    Preset { name: "Viking 2", lon: 134.2809, lat: 47.6673, note: "Utopia Planitia, frost on the stones in winter" },
    Preset { name: "Pathfinder", lon: -33.22, lat: 19.13, note: "Ares Vallis, a flood plain, Sojourner" },
    Preset { name: "Beagle 2", lon: 90.4314, lat: 11.5288, note: "Isidis Planitia, the lander that was lost" },
    Preset { name: "Schiaparelli crash", lon: -6.21, lat: -2.07, note: "Meridiani, where the 2016 lander fell" },
    Preset { name: "Mars 3", lon: -158.0, lat: -45.0, note: "the first soft landing, 1971" },
    Preset { name: "Mars 2", lon: 47.0, lat: -45.0, note: "the first thing to reach the ground, 1971" },
    // volcanoes
    Preset { name: "Ascraeus Mons", lon: -104.6, lat: 11.74, note: "the summit, 18 km up" },
    Preset { name: "Pavonis Mons", lon: -113.06, lat: 0.02, note: "the summit, 14 km up, on the equator" },
    Preset { name: "Elysium Mons", lon: 146.66, lat: 24.6, note: "a volcano 14 km up" },
    Preset { name: "Alba Mons", lon: -109.6, lat: 40.5, note: "the widest volcano, a low dome 6 km up" },
    Preset { name: "Apollinaris Mons", lon: 173.6, lat: -8.92, note: "a volcano beside Gusev, 3.5 km up" },
    // basins and canyons
    Preset { name: "Hellas floor", lon: 62.14, lat: -32.8, note: "the lowest ground: 8.5 km down, the thickest air" },
    Preset { name: "Lyot crater", lon: 29.16, lat: 50.58, note: "7 km down, a deep crater of the northern plains" },
    Preset { name: "Argyre Planitia", lon: -44.66, lat: -44.84, note: "a southern basin, 5 km down" },
    Preset { name: "Isidis Planitia", lon: 84.86, lat: 12.58, note: "an impact basin, 5 km down" },
    Preset { name: "Coprates Chasma", lon: -57.76, lat: -14.36, note: "a canyon floor, 5.8 km down" },
    Preset { name: "Candor Chasma", lon: -71.2, lat: -6.04, note: "a canyon floor with layered hills" },
    Preset { name: "Ius Chasma", lon: -83.26, lat: -7.22, note: "the western canyon, 4.3 km down" },
    // other places worth a look
    Preset { name: "Oxia Planum", lon: -24.5, lat: 18.2, note: "a plain rich in clay, the ExoMars site" },
    Preset { name: "Eberswalde delta", lon: -33.7, lat: -23.9, note: "an old river delta inside a crater" },
    Preset { name: "Nili Fossae", lon: 74.5, lat: 21.0, note: "trenches rich in clay and carbonate" },
    Preset { name: "Nili Patera", lon: 67.3, lat: 8.9, note: "dark dunes on a volcano, Syrtis Major" },
    Preset { name: "Airy-0", lon: 0.0, lat: -5.07, note: "the crater that defines longitude zero" },
    Preset { name: "Acidalia Planitia", lon: -21.0, lat: 49.0, note: "a dark northern plain, 4.9 km down" },
    // where the rovers went, and one more lander
    Preset { name: "Mount Sharp", lon: 137.85, lat: -5.08, note: "the layered mountain in Gale, 5 km over its floor" },
    Preset { name: "Endeavour crater", lon: -5.23, lat: -2.28, note: "Opportunity's last crater, 22 km wide" },
    Preset { name: "Victoria crater", lon: -5.5, lat: -2.05, note: "the scalloped crater Opportunity circled" },
    Preset { name: "Home Plate", lon: 175.53, lat: -14.64, note: "Spirit's volcanic plateau, Columbia Hills" },
    Preset { name: "Mars 6", lon: -19.42, lat: -23.9, note: "the lander that fell silent landing, 1974" },
    // craters
    Preset { name: "Holden crater", lon: -34.0, lat: -26.0, note: "lake beds behind a breached rim" },
    Preset { name: "Mawrth Vallis", lon: -19.0, lat: 24.0, note: "layers of clay along an old channel" },
    Preset { name: "Huygens crater", lon: 55.6, lat: -13.9, note: "a 470 km crater of the highlands" },
    Preset { name: "Schiaparelli crater", lon: 16.77, lat: -2.71, note: "a 460 km crater on the equator" },
    Preset { name: "Becquerel crater", lon: -8.0, lat: 21.9, note: "rhythmic layered rock in a crater" },
    Preset { name: "Danielson crater", lon: -7.0, lat: 7.9, note: "layers in Arabia Terra, worn by wind" },
    Preset { name: "Hale crater", lon: -36.4, lat: -35.7, note: "gullies and dark streaks on its walls" },
    Preset { name: "Newton crater", lon: -158.1, lat: -40.8, note: "dark streaks on its warm slopes" },
    Preset { name: "Russell crater dunes", lon: 12.9, lat: -54.4, note: "a megadune with gullies, frosted in winter" },
    Preset { name: "Richardson crater", lon: 179.4, lat: -72.4, note: "dunes that defrost in spots in spring" },
    Preset { name: "Galle crater", lon: -30.9, lat: -50.9, note: "the crater with a smiling face" },
    Preset { name: "Tooting crater", lon: -152.2, lat: 23.2, note: "a young crater on the lava plains" },
    Preset { name: "Zunil crater", lon: 166.2, lat: 7.7, note: "a young crater of countless secondaries" },
    Preset { name: "Mojave crater", lon: -33.0, lat: 7.5, note: "a young crater with fans down its walls" },
    Preset { name: "Lomonosov crater", lon: -9.3, lat: 65.0, note: "a 150 km crater in the northern plains" },
    Preset { name: "Terby crater", lon: 74.1, lat: -27.9, note: "layered deposits on the rim of Hellas" },
    // volcanoes
    Preset { name: "Olympus Mons scarp", lon: -128.9, lat: 18.65, note: "the foot of the cliff round the volcano" },
    Preset { name: "Tharsis Tholus", lon: -90.8, lat: 13.4, note: "a broken volcano among the giants" },
    Preset { name: "Hecates Tholus", lon: 150.2, lat: 32.1, note: "a volcano with young glacial deposits" },
    Preset { name: "Albor Tholus", lon: 150.4, lat: 18.8, note: "a volcano with a deep caldera" },
    Preset { name: "Tyrrhenus Mons", lon: 106.5, lat: -21.4, note: "an old volcano, worn into valleys" },
    Preset { name: "Hadriacus Mons", lon: 91.8, lat: -32.1, note: "a low volcano on the rim of Hellas" },
    // channels, canyons and chaos
    Preset { name: "Kasei Valles", lon: -65.0, lat: 24.6, note: "the largest outflow channel" },
    Preset { name: "Echus Chasma", lon: -79.9, lat: 1.0, note: "the head of Kasei, under 4 km cliffs" },
    Preset { name: "Hebes Chasma", lon: -75.59, lat: -1.38, note: "the floor of a closed canyon, a mesa in it" },
    Preset { name: "Ophir Chasma", lon: -72.15, lat: -3.48, note: "a canyon floor below layered mounds" },
    Preset { name: "Juventae Chasma", lon: -61.5, lat: -4.3, note: "hills of sulphate in a canyon" },
    Preset { name: "Eos Chasma", lon: -40.0, lat: -12.0, note: "the eastern end of Valles Marineris" },
    Preset { name: "Aram Chaos", lon: -21.0, lat: 2.6, note: "jumbled blocks in a crater" },
    Preset { name: "Nanedi Valles", lon: -48.4, lat: 5.1, note: "a winding canyon cut by water" },
    Preset { name: "Nirgal Vallis", lon: -42.0, lat: -28.0, note: "a valley sapped by groundwater" },
    Preset { name: "Ma'adim Vallis", lon: 177.19, lat: -22.42, note: "the long valley that fed Gusev" },
    Preset { name: "Mangala Valles", lon: -151.2, lat: -11.4, note: "an outflow channel off the lava plains" },
    Preset { name: "Athabasca Valles", lon: 155.4, lat: 9.0, note: "the youngest flood channel, lava-paved" },
    Preset { name: "Cerberus Fossae", lon: 166.4, lat: 11.3, note: "the faults the marsquakes come from" },
    Preset { name: "Medusae Fossae", lon: -163.0, lat: -3.2, note: "wind-carved ridges of soft rock" },
    Preset { name: "Gorgonum Chaos", lon: -170.6, lat: -37.4, note: "a basin of gullies and blocks" },
    // the high latitudes
    Preset { name: "Chasma Boreale", lon: -47.0, lat: 84.0, note: "a canyon cut into the north polar cap" },
    Preset { name: "Inca City", lon: -63.6, lat: -81.3, note: "ridges of the far south, spiders in spring" },
    Preset { name: "Louth crater", lon: 103.2, lat: 70.5, note: "a crater with a mound of water ice" },
];

/// How many of the first places `marsrover ctx-fetch presets` fetches the 5 m tiles of (a tile is about 2 GB).
pub const CORE_PLACES: usize = 14;

/// The 5 m CTX tiles of the first `places` places of the list, each once (a place at the poles, beyond the mosaic, has none).
pub fn tiles_of_places(places: usize) -> Vec<crate::ctx::TileId> {
    let mut tiles = Vec::new();
    for p in PRESETS.iter().take(places) {
        if let Some(t) = crate::ctx::TileId::containing(p.lon, p.lat) {
            if !tiles.contains(&t) {
                tiles.push(t);
            }
        }
    }
    tiles
}

/// Rows of the places list and of the dates list on the start screen; both scroll.
pub const PLACE_ROWS: usize = 9;
pub const WHEN_ROWS: usize = 4;

/// A moment worth starting at: a landing, a planet-wide dust storm, a close approach or a conjunction of Earth, a season.
pub struct When {
    pub name: &'static str,
    /// UTC, in the format of the date field.
    pub utc: &'static str,
    /// The place that goes with it (a name in `PRESETS`), if there is one.
    pub place: Option<&'static str>,
    pub note: &'static str,
}

/// The dates of the start screen. Landings are the touchdown on the rover's clock to within a few minutes; the rest
/// is the geometry of the ephemeris and the storms of the environment model (both are checked by tests). The moments of
/// the relay orbiters are five minutes before their event as the operator sees it (one light time after it happens),
/// to have time to get ready: O looks through an orbiter, K finds the other vehicles.
pub const WHENS: [When; 42] = [
    When { name: "Viking 1 lands", utc: "1976-07-20 11:53:06", place: Some("Chryse Planitia"), note: "the first lander that sent pictures from the ground" },
    When { name: "Viking 2 lands", utc: "1976-09-03 22:37:50", place: Some("Viking 2"), note: "Utopia Planitia, where frost later covered the stones" },
    When { name: "Pathfinder lands", utc: "1997-07-04 16:56:55", place: Some("Pathfinder"), note: "airbags, and the first rover, Sojourner" },
    When { name: "Spirit lands", utc: "2004-01-04 04:25:00", place: Some("Gusev crater"), note: "the first of the twin rovers" },
    When { name: "Opportunity lands", utc: "2004-01-25 04:54:00", place: Some("Meridiani Planum"), note: "it landed in a small crater and drove for fourteen years" },
    When { name: "Phoenix lands", utc: "2008-05-25 23:38:00", place: Some("Phoenix"), note: "it dug into the ice just under the soil" },
    When { name: "Curiosity lands", utc: "2012-08-06 05:17:57", place: Some("Gale crater"), note: "the sky crane, in Gale crater" },
    When { name: "InSight lands", utc: "2018-11-26 19:44:52", place: Some("Elysium Planitia"), note: "a seismometer on smooth lava" },
    When { name: "Perseverance lands", utc: "2021-02-18 20:43:38", place: Some("Jezero crater"), note: "Jezero crater, at the foot of an ancient delta" },
    When { name: "Ingenuity's first flight", utc: "2021-04-19 07:34:00", place: Some("Jezero crater"), note: "the first powered flight on another planet" },
    When { name: "Zhurong lands", utc: "2021-05-14 23:00:00", place: Some("Utopia Planitia"), note: "the first Chinese rover, on the plains of Utopia" },
    When { name: "Mariner 9 storm 1971", utc: "1971-11-14 12:00:00", place: None, note: "Mariner 9 arrived to find a planet-wide dust storm hiding the surface" },
    When { name: "Global dust storm 1977", utc: "1977-06-13 00:00:00", place: None, note: "the second storm of the Viking years, at its height" },
    When { name: "Global dust storm 2001", utc: "2001-07-31 00:00:00", place: None, note: "it began in Hellas in late June and covered the planet within weeks" },
    When { name: "Global dust storm 2007", utc: "2007-07-21 00:00:00", place: None, note: "Spirit and Opportunity ran short of sunlight" },
    When { name: "Global dust storm 2018", utc: "2018-07-05 00:00:00", place: None, note: "the storm that ended Opportunity's mission, a dark orange sky" },
    When { name: "Halloween solar storm 2003", utc: "2003-10-28 18:00:00", place: None, note: "the particles that ended Mars Odyssey's MARIE: some 15 times the cosmic rays (an estimate)" },
    When { name: "Solar storm Sept 2017", utc: "2017-09-11 08:00:00", place: Some("Gale crater"), note: "Curiosity's RAD measured 2 to 3 times the dose of the cosmic rays for half a day" },
    When { name: "X12 solar flare 2024", utc: "2024-05-20 07:45:00", place: Some("Gale crater"), note: "8.1 mGy at Curiosity, the most since its landing; the relays were blinded at 05:45" },
    When { name: "Closest to Earth 2003", utc: "2003-08-27 09:51:00", place: None, note: "55.8 million km, one-way light time 3 min 6 s: the closest in nearly 60 000 years" },
    When { name: "Closest to Earth 2018", utc: "2018-07-31 07:49:00", place: None, note: "57.6 million km, 3 min 12 s, in the middle of a global dust storm" },
    When { name: "Closest to Earth 2020", utc: "2020-10-06 14:18:00", place: None, note: "62.1 million km, 3 min 27 s" },
    When { name: "Solar conjunction 2021", utc: "2021-10-08 05:25:00", place: None, note: "the Sun is in the way: no link, 22 minutes one way" },
    When { name: "Solar conjunction 2023", utc: "2023-11-18 05:45:00", place: None, note: "the Sun is in the way: no link, 21 minutes one way" },
    When { name: "Solar conjunction 2026", utc: "2026-01-09 10:07:00", place: None, note: "the Sun is in the way: no link, 20 minutes one way" },
    When { name: "Ls 0, northern spring", utc: "2024-11-12 09:32:00", place: None, note: "northern spring equinox: the north polar cap starts to retreat" },
    When { name: "Ls 90, northern summer", utc: "2025-05-29 23:01:00", place: None, note: "the far side of the orbit: cold, clear air and the aphelion clouds" },
    When { name: "Ls 180, northern autumn", utc: "2025-11-29 12:07:00", place: None, note: "autumn equinox: the dusty season is about to start" },
    When { name: "Ls 251, perihelion", utc: "2026-03-26 03:23:00", place: None, note: "closest to the Sun: the season of the dust storms" },
    When { name: "Ls 270, southern summer", utc: "2026-04-25 03:50:00", place: None, note: "southern summer solstice: the Sun never sets at the south pole" },
    When { name: "North polar night", utc: "2026-04-25 03:50:00", place: Some("North Pole"), note: "midwinter: the Sun 25 degrees down all sol, the stars, a link via MPO (X: two exposures)" },
    When { name: "South polar night", utc: "2025-05-30 10:33:00", place: Some("South Pole"), note: "midwinter on the CO2 cap: stars all sol long and a link via MPO (X: two exposures)" },
    When { name: "Polar night at Louth", utc: "2026-04-25 19:52:00", place: Some("Louth crater"), note: "the ice mound at midnight in the polar winter, the Sun 43 degrees down, a link via MPO" },
    When { name: "Polar day at Chasma Boreale", utc: "2025-05-29 23:01:00", place: Some("Chasma Boreale"), note: "northern midsummer: the Sun circles the canyon in the cap all sol, Earth in view" },
    When { name: "Polar day at Inca City", utc: "2026-04-25 03:50:00", place: Some("Inca City"), note: "southern midsummer: the Sun never sets over the ridges, Earth in view" },
    When { name: "MPO closest to Mars", utc: "2026-02-01 16:53:36", place: None, note: "3350 km over Tharsis in full sun, 5 minutes after the start (O looks through MPO)" },
    When { name: "MPO farthest from Mars", utc: "2026-10-27 20:35:37", place: None, note: "23 580 km up over Valles Marineris: the whole lit disc, 5 minutes after the start (O)" },
    When { name: "MPO over the north cap", utc: "2026-11-17 07:15:58", place: Some("Phoenix"), note: "63.4 N, the farthest north it flies, over the spring frost, the pole in view, in 5 minutes (O)" },
    When { name: "MPO over the south cap", utc: "2025-12-20 13:25:11", place: Some("Mars Polar Lander"), note: "63.4 S, the farthest south it flies, over the spring frost, the pole in view, in 5 minutes (O)" },
    When { name: "LMO over Pavonis Mons", utc: "2026-06-01 19:17:53", place: Some("Pavonis Mons"), note: "the equatorial relay 393 km right above the summit, in the sun, in 5 minutes (K finds it)" },
    When { name: "LMO over Meridiani Planum", utc: "2026-06-01 11:23:02", place: Some("Meridiani Planum"), note: "over Opportunity's plains (115 km off its track), in the sun, in 5 minutes (K finds it)" },
    When { name: "LMO and MPO closest", utc: "2026-06-30 23:29:18", place: None, note: "2957 km apart over the equator in 5 minutes: each sees the other close up (K)" },
];

pub const F_LON: usize = 0;
pub const F_LAT: usize = 1;
pub const F_DATE: usize = 2;
pub const F_LEVEL: usize = 3;
pub const F_RADIO: usize = 4;
pub const F_SLOPE: usize = 5;
pub const F_MAST: usize = 6;
pub const F_SEED: usize = 7;
pub const F_AUTOSAVE: usize = 8;
pub const FIELDS: usize = 9;

/// The shortest time between two autosaves in the background, minutes (`--autosave`, the AUTOSAVE field of the form).
pub const AUTOSAVE_MIN_MINUTES: u32 = 10;
const AUTOSAVE_CHARS: usize = 7;

/// Minutes of play between two autosaves as typed: 0 for none, else a whole number from `AUTOSAVE_MIN_MINUTES` on.
pub fn parse_autosave(text: &str) -> Result<u32, String> {
    match text.trim().parse::<u32>() {
        Ok(m) if m == 0 || m >= AUTOSAVE_MIN_MINUTES => Ok(m),
        _ => Err(format!("autosave: 0 (none) or a whole number of minutes from {} on", AUTOSAVE_MIN_MINUTES)),
    }
}

/// A game ready to be started.
#[derive(Clone, Copy, Debug)]
pub struct Choice {
    pub spec: StartSpec,
    pub chaos: Chaos,
    /// The radio level of the game (see `radio`): not part of the simulation, so not part of `spec`.
    pub radio: f32,
    /// Minutes of play between two autosaves in the background (0: none).
    pub autosave_min: u32,
}

pub struct Setup {
    pub lon: TextField,
    pub lat: TextField,
    pub date: TextField,
    pub level: TextField,
    pub radio: TextField,
    pub slope: TextField,
    /// How high the camera mast is raised at the start, metres (the game can move it later: a command like any other).
    pub mast: TextField,
    pub seed: TextField,
    /// Minutes of play between two autosaves in the background, 0 for none (`parse_autosave`).
    pub autosave: TextField,
    pub focus: usize,
    pub preset: usize,
    /// The first row of the places list and of the dates list that is shown (both scroll), and the date picked last.
    pub place_top: usize,
    pub when_top: usize,
    pub when: Option<usize>,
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

/// The first row of a window of `rows` rows over a list of `len` that shows row `sel`, moving the window `top` as little as possible.
fn show_row(top: usize, sel: usize, rows: usize, len: usize) -> usize {
    let top = if sel < top {
        sel
    } else if sel >= top + rows {
        sel + 1 - rows
    } else {
        top
    };
    top.min(len.saturating_sub(rows))
}

/// The first row of the window after it is moved by `by` rows, kept inside the list.
fn scrolled(top: usize, by: i32, rows: usize, len: usize) -> usize {
    (top as i64 + by as i64).clamp(0, len.saturating_sub(rows) as i64) as usize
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
            mast: TextField::new("0", MAST_CHARS),
            seed: TextField::new("", 20),
            autosave: TextField::new("0", AUTOSAVE_CHARS),
            focus: F_LON,
            preset: 0,
            place_top: 0,
            when_top: 0,
            when: None,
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
            F_MAST => &mut self.mast,
            F_AUTOSAVE => &mut self.autosave,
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
            F_MAST => &self.mast,
            F_AUTOSAVE => &self.autosave,
            _ => &self.seed,
        }
    }

    pub fn apply_preset(&mut self, i: usize) {
        self.preset = i % PRESETS.len();
        self.place_top = show_row(self.place_top, self.preset, PLACE_ROWS, PRESETS.len());
        let p = &PRESETS[self.preset];
        self.lon.set(&lon_text(p.lon));
        self.lat.set(&lat_text(p.lat));
        self.message = format!("{}: {}", p.name, p.note);
    }

    pub(crate) fn place_selected(&self) -> Option<usize> {
        let p = PRESETS.get(self.preset)?;
        let lon = parse_lon(&self.lon.text)?;
        let lat = parse_lat(&self.lat.text)?;
        (wrap180(p.lon - lon).abs() < 1e-4 && (p.lat - lat).abs() < 1e-4).then_some(self.preset)
    }

    pub fn next_preset(&mut self, step: i32) {
        let n = PRESETS.len() as i32;
        self.apply_preset((self.preset as i32 + step).rem_euclid(n) as usize);
    }

    /// Picks a moment of the dates list: the date field gets it, and so do the fields of its place, when it has one.
    pub fn apply_when(&mut self, i: usize) {
        let i = i % WHENS.len();
        let w = &WHENS[i];
        if let Some(p) = w.place.and_then(|name| PRESETS.iter().position(|p| p.name == name)) {
            self.apply_preset(p);
        }
        self.date.set(w.utc);
        self.when = Some(i);
        self.when_top = show_row(self.when_top, i, WHEN_ROWS, WHENS.len());
        self.message = format!("{}: {}", w.name, w.note);
    }

    /// The next (or previous) moment of the dates list: the first one when none is picked, the last one going back.
    pub fn next_when(&mut self, step: i32) {
        let n = WHENS.len() as i32;
        let from = self.when_selected().map_or(if step < 0 { 0 } else { -1 }, |i| i as i32);
        self.apply_when((from + step).rem_euclid(n) as usize);
    }

    /// The listed moment that the date field holds, if it holds one: typing another date takes the mark away.
    pub fn when_selected(&self) -> Option<usize> {
        let i = self.when?;
        (self.date.text.trim() == WHENS[i].utc).then_some(i)
    }

    /// Moves the window of the places list (the mouse wheel) by `rows`, down when positive.
    pub fn scroll_places(&mut self, rows: i32) {
        self.place_top = scrolled(self.place_top, rows, PLACE_ROWS, PRESETS.len());
    }

    /// Moves the window of the dates list by `rows`, down when positive.
    pub fn scroll_whens(&mut self, rows: i32) {
        self.when_top = scrolled(self.when_top, rows, WHEN_ROWS, WHENS.len());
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
        let t = best_moment_before(astro, lon, lat, now, self.known_chaos().as_ref()).unwrap_or(from);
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

    /// The height of the camera mast at the start as typed: metres, from 0 to `MAST_MAX_M`.
    pub fn mast_value(&self) -> Result<f64, String> {
        match self.mast.text.trim().parse::<f64>() {
            Ok(v) if v.is_finite() && (0.0..=MAST_MAX_M).contains(&v) => Ok(v),
            _ => Err(format!("the camera mast is a number of metres from 0 to {}", MAST_MAX_M)),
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
            F_MAST => self.mast_value().is_ok(),
            F_AUTOSAVE => parse_autosave(&self.autosave.text).is_ok(),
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
        let mast_m = self.mast_value()?;
        let autosave_min = parse_autosave(&self.autosave.text)?;
        let seed = explicit.unwrap_or_else(Chaos::entropy_seed);
        // the heading follows from the start itself: level 0 (and any typed seed) repeats the same game
        let hseed = if level <= 0.0 { 0 } else { seed };
        let mut h = Rng::new(hseed ^ lon.to_bits().rotate_left(13) ^ lat.to_bits().rotate_left(29) ^ unix.to_bits().rotate_left(47));
        let heading = h.range(0.0, 360.0).floor();
        Ok(Choice { spec: StartSpec { lon, lat, unix, heading_deg: heading, max_slope_deg, mast_m }, chaos: Chaos::new(level, seed), radio, autosave_min })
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

/// The solar particle events of a moment as the game will have them: all of them with the randomness the game will have
/// (`ch`, see `Setup::known_chaos`), else those of the history, which every game has.
fn storm_of(unix: f64, ch: Option<&Chaos>) -> crate::env::Storm {
    ch.map_or_else(|| crate::env::historic_storm(unix), |c| crate::env::solar_storm(unix, c))
}

/// The moment of a start: the Sun, the season and the radio link as the game will have it, with its solar particle events
/// (one that blinds the relays leaves only the direct link); the ground around is not known yet, so the horizon is open.
pub fn preview(astro: &Astro, lon: f64, lat: f64, unix: f64, ch: Option<&Chaos>) -> Option<Preview> {
    let et = clock::et_from_unix(unix);
    let frame = astro.frame(et);
    let sun = astro.mars_to(BODY_SUN, et)?;
    let enu = astro::enu(lon, lat);
    let (_, el) = astro::az_el(enu.local(frame.m.mulv(sun.unit())));
    let link = comms::link_state_in(astro, et, lon, lat, 0.0, 0.5, &storm_of(unix, ch), &|_| 0.0)?;
    Some(Preview {
        ltst_h: astro::ltst_hours(frame.m.mulv(sun), lon),
        sun_el_deg: el / DEG,
        ls_deg: astro.ls_deg(et).unwrap_or(0.0),
        mars_date: astro.mars_date(unix, lon).map(|m| format!("{} {:02}, Mars year {}", m.month_name, m.sol, m.year)),
        link,
    })
}

impl Setup {
    /// The randomness the game will have, when it is known before it starts: at level 0 (nothing depends on the seed) or
    /// with a typed seed; None when the seed is left to chance.
    pub fn known_chaos(&self) -> Option<Chaos> {
        let level = self.level_value().ok()?;
        match self.explicit_seed().ok()? {
            _ if level <= 0.0 => Some(Chaos::new(0.0, 0)),
            Some(seed) => Some(Chaos::new(level, seed)),
            None => None,
        }
    }

    /// Longitude, latitude and date when all three fields hold concrete values (not "random" or "best").
    pub fn concrete(&self) -> Option<(f64, f64, f64)> {
        Some((parse_lon(&self.lon.text)?, parse_lat(&self.lat.text)?, clock::parse_utc(&self.date.text)?))
    }
}

/// The best moment (see `best_moment`) in the year before `now`: the first one found from four months before it, else from
/// two months earlier, and so on back for about a Mars year in all (near a pole the Sun and Earth are above the horizon
/// together for only a part of it).
pub fn best_moment_before(astro: &Astro, lon: f64, lat: f64, now: f64, ch: Option<&Chaos>) -> Option<f64> {
    let from = (now - 120.0 * 86_400.0).max(MIN_UNIX);
    (0..BEST_WINDOWS).find_map(|k| best_moment(astro, lon, lat, (from - k as f64 * 60.0 * 86_400.0).max(MIN_UNIX), ch))
}

/// First moment from `from` (up to four sols later) with a working link and a pleasant afternoon sun; failing that,
/// the first daylight moment with a link in the next two months. The link is the one the game will have, with the solar
/// particle events of the moment (`ch` as in `preview`).
pub fn best_moment(astro: &Astro, lon: f64, lat: f64, from: f64, ch: Option<&Chaos>) -> Option<f64> {
    let probe = |t: f64| -> Option<(f64, f64, bool, f32)> {
        let et = clock::et_from_unix(t);
        let frame = astro.frame(et);
        let sun = astro.mars_to(BODY_SUN, et)?;
        let enu = astro::enu(lon, lat);
        let (_, el) = astro::az_el(enu.local(frame.m.mulv(sun.unit())));
        let ltst = astro::ltst_hours(frame.m.mulv(sun), lon);
        let link = comms::link_state_in(astro, et, lon, lat, 0.0, 0.5, &storm_of(t, ch), &|_| 0.0)?;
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
    fn the_tiles_of_the_places_are_listed_once_the_core_ones_first_and_each_place_is_on_its_tile() {
        let core = tiles_of_places(CORE_PLACES);
        let all = tiles_of_places(PRESETS.len());
        assert!(!core.is_empty() && core.len() <= CORE_PLACES && all.len() <= PRESETS.len() && core.len() <= all.len());
        assert_eq!(all[..core.len()], core[..], "the tiles of the first places come first");
        let unique: std::collections::HashSet<_> = all.iter().collect();
        assert_eq!(unique.len(), all.len(), "a tile is listed once");
        for p in PRESETS.iter() {
            let t = crate::ctx::TileId::containing(p.lon, p.lat);
            assert_eq!(t.is_some(), p.lat.abs() < 88.0, "{}: the mosaic ends at 88 degrees", p.name);
            if let Some(t) = t {
                assert!(all.contains(&t), "{}: its tile is not listed", p.name);
            }
        }
    }

    /// Every place of the New game list is ready to play on this computer: the 5 m tile it stands on is here, as stored JPEG
    /// XL (`marsrover ctx-fetch all-places`), so no start in the list waits for a download.
    #[test]
    fn every_place_of_the_list_has_its_5_m_tile_on_this_computer() {
        let data = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("data");
        if !data.join("ctx").is_dir() {
            eprintln!("SKIP: no 5 m CTX tiles on this computer");
            return;
        }
        let store = crate::ctx::CtxStore::new(&data);
        let missing: Vec<String> = PRESETS
            .iter()
            .filter_map(|p| crate::ctx::TileId::containing(p.lon, p.lat).filter(|t| !store.is_ready(*t)).map(|t| format!("{} ({})", p.name, t.name())))
            .collect();
        assert!(missing.is_empty(), "not ready to play (marsrover ctx-fetch all-places): {}", missing.join(", "));
    }

    #[test]
    fn the_places_and_the_dates_are_listed_once_fit_their_rows_and_are_dates_a_game_can_start_at() {
        let mut seen = std::collections::HashSet::new();
        for p in PRESETS.iter() {
            assert!(seen.insert(p.name), "{} is listed twice", p.name);
            assert!(p.name.chars().count() <= 27 && !p.note.is_empty(), "{}", p.name);
        }
        assert_eq!(PRESETS[0].name, "Gale crater", "the first place is the one the form starts at");
        assert!(CORE_PLACES <= PRESETS.len());
        let latest = clock::unix_from_ymdhms(2026, 12, 22, 0, 0, 0.0);
        let mut seen = std::collections::HashSet::new();
        for w in WHENS.iter() {
            assert!(seen.insert(w.name), "{} is listed twice", w.name);
            assert!(w.name.chars().count() <= 27 && !w.note.is_empty(), "{}", w.name);
            let t = clock::parse_utc(w.utc).unwrap_or_else(|| panic!("{}: {:?} is not a date", w.name, w.utc));
            assert_eq!(clock::format_utc(t), w.utc, "{} is written as the date field writes a date", w.name);
            assert!((MIN_UNIX..=latest).contains(&t), "{}: a game starts between 1970 and today", w.name);
            if let Some(place) = w.place {
                assert!(PRESETS.iter().any(|p| p.name == place), "{}: there is no place called {}", w.name, place);
            }
        }
        // every moment makes a game, with or without its place
        let now = clock::unix_from_ymdhms(2026, 12, 22, 12, 0, 0.0);
        let mut s = Setup::new(1.0, now, None);
        for (i, w) in WHENS.iter().enumerate() {
            s.apply_when(i);
            let c = s.choice(now, None).unwrap_or_else(|e| panic!("{}: {}", w.name, e));
            assert_eq!(c.spec.unix, clock::parse_utc(w.utc).unwrap());
        }
    }

    #[test]
    fn a_place_is_marked_only_while_both_coordinates_match() {
        let mut s = Setup::new(1.0, 1.6e9, None);
        for i in 0..PRESETS.len() {
            s.apply_preset(i);
            assert_eq!(s.place_selected(), Some(i));
        }
        s.apply_preset(1);
        s.lat.set("");
        assert_eq!(s.place_selected(), None);
        s.lat.set(&PRESETS[1].lat.to_string());
        assert_eq!(s.place_selected(), Some(1));
        s.lon.set(&PRESETS[0].lon.to_string());
        assert_eq!(s.place_selected(), None);
        s.next_preset(1);
        assert_eq!(s.place_selected(), Some(2));
        s.seed.set("789");
        s.random_place();
        assert_eq!(s.place_selected(), None);
    }

    #[test]
    fn the_places_list_keeps_the_choice_in_view_and_the_wheel_moves_only_the_window() {
        let mut s = Setup::new(1.0, 1.6e9, None);
        assert_eq!((s.preset, s.place_top), (0, 0));
        // stepping through the places moves the window only when the choice would leave it, and never past the end
        for k in 1..PRESETS.len() {
            s.next_preset(1);
            assert_eq!(s.preset, k);
            assert!((s.place_top..s.place_top + PLACE_ROWS).contains(&k), "place {} is in view with the window at {}", k, s.place_top);
            assert!(s.place_top + PLACE_ROWS <= PRESETS.len());
        }
        s.next_preset(1);
        assert_eq!((s.preset, s.place_top), (0, 0), "after the last place comes the first");
        s.next_preset(-1);
        assert_eq!((s.preset, s.place_top), (PRESETS.len() - 1, PRESETS.len() - PLACE_ROWS), "and before the first the last");
        // the wheel moves the window and leaves the choice and the fields alone, and stops at both ends
        let fields = (s.lon.text.clone(), s.lat.text.clone());
        s.scroll_places(-1000);
        assert_eq!((s.place_top, s.preset), (0, PRESETS.len() - 1));
        s.scroll_places(3);
        assert_eq!(s.place_top, 3);
        s.scroll_places(1000);
        assert_eq!(s.place_top, PRESETS.len() - PLACE_ROWS);
        assert_eq!((s.lon.text.clone(), s.lat.text.clone()), fields);
        // clicking a place far down the list shows it in the window as well
        s.apply_preset(0);
        s.apply_preset(PLACE_ROWS + 2);
        assert_eq!(s.place_top, 3, "the window moves just far enough");
        s.scroll_whens(1000);
        assert_eq!(s.when_top, WHENS.len() - WHEN_ROWS);
        s.scroll_whens(-1000);
        assert_eq!(s.when_top, 0);
    }

    #[test]
    fn a_moment_of_the_dates_list_sets_the_date_and_its_place_and_is_marked_only_while_the_field_holds_it() {
        let now = clock::unix_from_ymdhms(2026, 12, 21, 12, 0, 0.0);
        let mut s = Setup::new(1.0, now, None);
        assert_eq!(s.when_selected(), None, "nothing is picked at first");
        s.next_when(1);
        assert_eq!((s.when_selected(), s.date.text.as_str()), (Some(0), WHENS[0].utc));
        // a landing brings its place: the form then starts there at that moment, and the place is marked in its list
        let curiosity = WHENS.iter().position(|w| w.name == "Curiosity lands").unwrap();
        s.apply_when(curiosity);
        let c = s.choice(now, None).unwrap();
        assert!((c.spec.lon - 137.4417).abs() < 1e-3 && (c.spec.lat + 4.5895).abs() < 1e-3);
        assert_eq!(c.spec.unix, clock::unix_from_ymdhms(2012, 8, 6, 5, 17, 57.0));
        assert_eq!(PRESETS[s.preset].name, "Gale crater");
        assert!(s.message.starts_with("Curiosity lands: "), "{}", s.message);
        // a moment without a place leaves the place as it was
        let storm = WHENS.iter().position(|w| w.place.is_none()).unwrap();
        let fields = (s.lon.text.clone(), s.lat.text.clone(), s.preset);
        s.apply_when(storm);
        assert_eq!((s.lon.text.clone(), s.lat.text.clone(), s.preset), fields);
        // typing another date takes the mark away; stepping then starts from the ends of the list
        s.date.set("2020-01-01 00:00:00");
        assert_eq!(s.when_selected(), None);
        s.next_when(1);
        assert_eq!(s.when_selected(), Some(0));
        s.date.set("2020-01-01 00:00:00");
        s.next_when(-1);
        assert_eq!(s.when_selected(), Some(WHENS.len() - 1), "going back from nothing is the last moment");
        s.next_when(1);
        assert_eq!(s.when_selected(), Some(0), "and after the last comes the first");
        assert_eq!(s.when_top, 0);
    }

    #[test]
    fn the_listed_moments_are_what_their_names_say() {
        let Some(astro) = astro() else { return };
        let moment = |name: &str| clock::parse_utc(WHENS.iter().find(|w| w.name == name).unwrap().utc).unwrap();
        // the closest approaches: the distance is the one in the note and a minimum of the days around it
        for (name, million_km) in [("Closest to Earth 2003", 55.8), ("Closest to Earth 2018", 57.6), ("Closest to Earth 2020", 62.1)] {
            let et = clock::et_from_unix(moment(name));
            let d = astro.earth_distance_km(et).unwrap();
            assert!((d / 1e6 - million_km).abs() < 0.05, "{}: {:.2} million km", name, d / 1e6);
            for dt in [-86_400.0, 86_400.0] {
                assert!(astro.earth_distance_km(et + dt).unwrap() > d, "{}: a day {} it is closer", name, if dt < 0.0 { "before" } else { "after" });
            }
        }
        // the conjunctions: the Sun nearly on the line to Earth, and no way to talk to the rover from anywhere
        for name in ["Solar conjunction 2021", "Solar conjunction 2023", "Solar conjunction 2026"] {
            let t = moment(name);
            let sep = astro.sep_deg(clock::et_from_unix(t)).unwrap();
            assert!(sep < 1.5, "{}: the Sun is {:.2} degrees from Mars", name, sep);
            for (lon, lat) in [(137.44, -4.59), (-133.8, 18.65), (0.0, 80.0)] {
                assert!(!preview(&astro, lon, lat, t, None).unwrap().link.up(), "{} at {} {}: there is a link", name, lon, lat);
            }
        }
        // the relay orbiters: each event happens 5 minutes after the start as the operator sees it (one light time after the
        // moment on Mars), within half a minute, and is what the note says
        {
            use crate::comms::Node;
            use crate::orbiter::fix;
            let event = |name: &str| {
                let t = moment(name);
                t - astro.earth_distance_km(clock::et_from_unix(t)).unwrap() / 299_792.458 + 300.0
            };
            // the moment of the least of `f` within ten minutes of `t`
            let least = |t: f64, f: &dyn Fn(f64) -> f64| (-600..=600).map(|k| t + k as f64).min_by(|a, b| f(*a).total_cmp(&f(*b))).unwrap();
            let at = |name: &str, f: &dyn Fn(f64) -> f64| {
                let (e, t) = (event(name), least(event(name), f));
                assert!((t - e).abs() < 30.0, "{}: the event is {:.0} s from 5 minutes after the start", name, t - e);
                t
            };
            let r = |t: f64| fix(&astro, t, Node::Mpo).unwrap().alt_m / 1000.0;
            assert!((r(at("MPO closest to Mars", &r)) - 3350.0).abs() < 10.0);
            assert!((r(at("MPO farthest from Mars", &|t| -r(t))) - 23_580.0).abs() < 10.0);
            for (name, sign) in [("MPO over the north cap", 1.0), ("MPO over the south cap", -1.0)] {
                let t = at(name, &|t| -sign * fix(&astro, t, Node::Mpo).unwrap().lat);
                let f = fix(&astro, t, Node::Mpo).unwrap();
                let ls = astro.ls_deg(clock::et_from_unix(t)).unwrap();
                assert!(sign * f.lat > 63.4 && crate::polar::ice(f.lat, 0.0, 0.25, 200.0, ls).cover > 0.6, "{}: {:.2} degrees, Ls {:.0}", name, f.lat, ls);
                assert!(f.pos.unit().dot(f.sun) > 0.3 && astro.sep_deg(clock::et_from_unix(t)).unwrap() > 5.0, "{}: in the sun, and no conjunction", name);
            }
            for (name, place, off) in [("LMO over Pavonis Mons", "Pavonis Mons", 0.1), ("LMO over Meridiani Planum", "Meridiani Planum", 2.1)] {
                let p = PRESETS.iter().find(|p| p.name == place).unwrap();
                let up = crate::astro::enu(p.lon, p.lat).u;
                let angle = |t: f64| fix(&astro, t, Node::Lmo).unwrap().pos.unit().dot(up).clamp(-1.0, 1.0).acos() / DEG;
                let t = at(name, &angle);
                assert!(angle(t) < off && up.dot(fix(&astro, t, Node::Lmo).unwrap().sun) > 0.6, "{}: {:.3} degrees off, in the sun", name, angle(t));
            }
            let apart = |t: f64| (fix(&astro, t, Node::Lmo).unwrap().pos - fix(&astro, t, Node::Mpo).unwrap().pos).norm();
            assert!((apart(at("LMO and MPO closest", &apart)) - 2957.0).abs() < 5.0);
        }
        // the polar nights and days: at their place the Sun stays down (under the twilight at the start, so the stars are
        // out) or up for the whole sol, and the link works from the start for the next 40 minutes
        for (name, night) in [("North polar night", true), ("South polar night", true), ("Polar night at Louth", true), ("Polar day at Chasma Boreale", false), ("Polar day at Inca City", false)] {
            let w = WHENS.iter().find(|w| w.name == name).unwrap();
            let p = PRESETS.iter().find(|p| Some(p.name) == w.place).unwrap();
            let t = moment(name);
            let sun = |t: f64| preview(&astro, p.lon, p.lat, t, None).unwrap().sun_el_deg;
            assert!(if night { sun(t) < -18.0 } else { sun(t) > 5.0 }, "{}: the Sun at {:.1} degrees", name, sun(t));
            assert!((0..50).all(|k| (sun(t + k as f64 * 1_800.0) < 0.0) == night), "{}: the Sun crosses the horizon within a sol", name);
            assert!((0..=8).all(|k| preview(&astro, p.lon, p.lat, t + k as f64 * 300.0, None).unwrap().link.up()), "{}: no link", name);
        }
        // the seasons: the solar longitude of the name
        for (name, ls) in [("Ls 0, northern spring", 0.0), ("Ls 90, northern summer", 90.0), ("Ls 180, northern autumn", 180.0), ("Ls 251, perihelion", 251.0), ("Ls 270, southern summer", 270.0)] {
            let got = astro.ls_deg(clock::et_from_unix(moment(name))).unwrap();
            assert!(((got - ls + 540.0).rem_euclid(360.0) - 180.0).abs() < 0.2, "{}: Ls {:.2}", name, got);
        }
        // the storms: the dust of the environment model is thick over Gale, thicker than in the clear season of the year
        let gale = crate::env::Site { lon: 137.4, lat: -4.6, alt_m: -4400.0 };
        let tau_at = |t: f64| {
            let m = astro.mars_date(t, gale.lon).unwrap();
            (crate::env::dust_tau(&gale, m.ls, m.year, t, &Chaos::new(1.0, 7)), m)
        };
        // the solar particle events: at their height, as many times the dose of the cosmic rays as RAD measured (2017 and
        // 2024) or as estimated (2003); in the first hour of the X12 flare the relays were blinded, later they are not
        for (name, (lo, hi), what) in [("Halloween solar storm 2003", (12.0, 18.0), "HALLOWEEN STORMS OF 2003 (MARIE LOST)"), ("Solar storm Sept 2017", (1.8, 3.0), "SOLAR STORM OF SEPTEMBER 2017"), ("X12 solar flare 2024", (25.0, 35.0), "X12 FLARE OF 20 MAY 2024")] {
            let t = moment(name);
            let (gcr, sep, on) = crate::env::radiation_parts(&gale, 750.0, t, &Chaos::new(1.0, 7));
            assert!(on && ((gcr + sep) / gcr) > lo && ((gcr + sep) / gcr) < hi, "{}: {:.0} + {:.0} uSv/h", name, gcr, sep);
            let storm = crate::env::solar_storm(t, &Chaos::deterministic());
            assert_eq!((storm.name, storm.blind), (Some(what), false), "{}", name);
        }
        assert!(crate::env::solar_storm(clock::parse_utc("2024-05-20 06:00:00").unwrap(), &Chaos::deterministic()).blind);
        let clear = tau_at(moment("Ls 90, northern summer")).0;
        assert!(clear < 1.0, "the clear season is {:.2}", clear);
        for name in ["Mariner 9 storm 1971", "Global dust storm 1977", "Global dust storm 2001", "Global dust storm 2007", "Global dust storm 2018"] {
            let (tau, m) = tau_at(moment(name));
            assert!(tau >= 2.5 && tau > 2.0 * clear, "{}: the optical depth is {:.2} (Mars year {}, Ls {:.0}), {:.2} in the clear season", name, tau, m.year, m.ls, clear);
        }
    }

    #[test]
    fn the_named_places_are_where_the_elevation_model_says_they_are() {
        let data = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("data");
        if !crate::mosaic::present(&data.join(crate::geo::DEM_FILE)) {
            eprintln!("SKIP: the elevation model is not downloaded");
            return;
        }
        let geo = crate::geo::Geo::open(&data);
        // the height of the ground (metres) in the model, with room for the way it is read
        for (name, height) in [
            ("Olympus Mons", 19_970.0),
            ("Ascraeus Mons", 18_300.0),
            ("Pavonis Mons", 14_050.0),
            ("Elysium Mons", 14_120.0),
            ("Alba Mons", 5_940.0),
            ("Apollinaris Mons", 3_510.0),
            ("Hellas floor", -8_530.0),
            ("Lyot crater", -7_110.0),
            ("Argyre Planitia", -5_230.0),
            ("Isidis Planitia", -5_010.0),
            ("Coprates Chasma", -5_760.0),
            ("Candor Chasma", -5_120.0),
            ("Ius Chasma", -4_310.0),
            ("Acidalia Planitia", -4_860.0),
            ("Viking 2", -4_460.0),
            ("Phoenix", -4_130.0),
            ("Pathfinder", -3_670.0),
            ("Beagle 2", -3_730.0),
            ("Schiaparelli crash", -1_430.0),
            ("Korolev crater", -4_430.0),
            ("North Pole", -1_980.0),
            ("Planum Australe", 4_685.0),
            ("Airy-0", -2_360.0),
            ("Oxia Planum", -3_125.0),
            ("Endeavour crater", -1_730.0),
            ("Mars 6", -390.0),
            ("Holden crater", -2_230.0),
            ("Becquerel crater", -4_360.0),
            ("Tooting crater", -4_800.0),
            ("Lomonosov crater", -6_420.0),
            ("Terby crater", -5_070.0),
            ("Olympus Mons scarp", 2_380.0),
            ("Hecates Tholus", 3_950.0),
            ("Tyrrhenus Mons", 2_590.0),
            ("Echus Chasma", -890.0),
            ("Hebes Chasma", -4_190.0),
            ("Ophir Chasma", -4_810.0),
            ("Eos Chasma", -3_890.0),
            ("Ma'adim Vallis", -1_020.0),
            ("Athabasca Valles", -2_580.0),
            ("Chasma Boreale", -4_140.0),
            ("Louth crater", -3_650.0),
        ] {
            let p = PRESETS.iter().find(|p| p.name == name).unwrap_or_else(|| panic!("no place called {}", name));
            let h = geo.height(p.lon, p.lat).unwrap_or(f32::NAN) as f64;
            assert!((h - height).abs() < 250.0, "{} ({}, {}) is at {:.0} m, the model said {:.0} m", name, p.lon, p.lat, h, height);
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
        let p = preview(&a, 137.4417, -4.5895, t, None).unwrap();
        assert!((0.0..24.0).contains(&p.ltst_h) && p.sun_el_deg.abs() <= 90.0);
        assert!(p.link.owlt_s > 150.0 && p.link.owlt_s < 1300.0, "{}", p.link.owlt_s);
        assert!(p.mars_date.is_some());
        let mut s = Setup::new(1.0, t, None);
        s.date.set("2021-03-10 12:00:00");
        assert!(s.concrete().is_some());
        s.date.set("best");
        assert!(s.concrete().is_none());
    }

    /// The preview has the link the game starts with: in the X12 flare of May 2024 the relays over Chryse are blinded and the
    /// game begins in a blackout, at level 0 and with any seed; a quiet date keeps its relay; and with a typed seed the
    /// preview foresees the random events of that seed as the game has them.
    #[test]
    fn the_preview_has_the_link_the_game_starts_with_in_a_solar_particle_event() {
        let Some(a) = astro() else {
            eprintln!("SKIP: no ephemeris");
            return;
        };
        let (lon, lat) = (-47.9497, 22.2697);
        let game_link = |t: f64, ch: Chaos| crate::sim::tests::flat_sim(&a, lon, lat, t, ch).link;
        // the same way to Earth; the quality differs a little with the height of the rover over its ground, not known yet
        let same = |p: &comms::LinkState, g: &comms::LinkState| p.kind == g.kind && p.up() == g.up() && (p.quality - g.quality).abs() < 0.05;
        let flare = clock::parse_utc("2024-05-20 06:30:00").unwrap();
        let quiet = comms::link_state(&a, clock::et_from_unix(flare), lon, lat, 0.0, 0.5, &|_| 0.0).unwrap();
        assert!(quiet.up() && quiet.kind != LinkKind::Direct, "without the flare a relay would pass the link on");
        let mut s = Setup::new(0.0, flare, None);
        assert!(s.known_chaos().is_some(), "at level 0 the seed does not matter");
        s.level.set("1.3");
        assert!(s.known_chaos().is_none(), "a random seed of a random game is not known before it starts");
        s.seed.set("42");
        assert_eq!(s.known_chaos().map(|c| (c.level(), c.seed)), Some((1.3, 42)));
        let calm = (0..500).map(|i| flare - 8.0 * 86_400.0 + i as f64 * 600.0).find(|&t| quiet_up(&a, lon, lat, t)).expect("a quiet moment with a link");
        for ch in [None, Some(Chaos::new(0.0, 0)), Some(Chaos::new(1.3, 42))] {
            let p = preview(&a, lon, lat, flare, ch.as_ref()).unwrap();
            assert!(!p.link.up(), "{:?}: the relays are blinded and Earth is down: {:?}", ch, p.link);
            // with the seed left to chance, any game has the flare of the history
            assert!(same(&p.link, &game_link(flare, ch.unwrap_or(Chaos::new(1.3, 7)))), "{:?}: the game starts as the preview says", ch);
            let p = preview(&a, lon, lat, calm, ch.as_ref()).unwrap();
            assert!(p.link.up(), "{:?}: a quiet date keeps its link: {:?}", ch, p.link);
            if let Some(ch) = ch {
                assert!(same(&p.link, &game_link(calm, ch)), "{:?}: the game starts as the preview says", ch);
            }
        }
        // a random event of a typed seed that blinds the relays: the preview of that seed has it, the history alone does not
        let wild = Chaos::new(2.0, 42);
        let t = (0..20_000)
            .map(|i| clock::unix_from_ymdhms(2022, 1, 1, 0, 0, 0.0) + i as f64 * 1800.0)
            .find(|&t| crate::env::solar_storm(t, &wild).blind && !crate::env::historic_storm(t).blind && comms::link_state(&a, clock::et_from_unix(t), lon, lat, 0.0, 0.5, &|_| 0.0).is_some_and(|l| l.kind != LinkKind::Direct && l.kind != LinkKind::None))
            .expect("a random event that blinds the relays while one is over Chryse");
        let p = preview(&a, lon, lat, t, Some(&wild)).unwrap();
        assert!(matches!(p.link.kind, LinkKind::None | LinkKind::Direct) && same(&p.link, &game_link(t, wild)), "{}: {:?}", clock::format_utc(t), p.link);
        assert!(preview(&a, lon, lat, t, None).unwrap().link.up(), "the history alone has no event then");
        // the best date is one the game has a good link at: a strong random event of the seed that spoils the links for a day
        // (at 19:00 on 1 January 2022 the quiet sky would have had the best moment at once) puts it a sol later
        let (from, lon) = (clock::parse_utc("2022-01-01 19:00:00").unwrap(), -100.0);
        let good = |t: f64| {
            let l = crate::sim::tests::flat_sim(&a, lon, 0.0, t, wild).link;
            l.up() && l.quality >= 0.45
        };
        let quiet_best = (0..144).map(|i| from + i as f64 * 600.0).find(|&t| quiet_up(&a, lon, 0.0, t) && comms::link_state(&a, clock::et_from_unix(t), lon, 0.0, 0.0, 0.5, &|_| 0.0).unwrap().quality >= 0.45).unwrap();
        assert!(quiet_best < from + 3600.0 && !good(quiet_best), "the quiet sky's best moment {} is spoilt by the event", clock::format_utc(quiet_best));
        let best = best_moment(&a, lon, 0.0, from, Some(&wild)).unwrap();
        assert!(best > from + 12.0 * 3600.0 && good(best), "{}", clock::format_utc(best));
    }

    fn quiet_up(a: &Astro, lon: f64, lat: f64, t: f64) -> bool {
        comms::link_state(a, clock::et_from_unix(t), lon, lat, 0.0, 0.5, &|_| 0.0).is_some_and(|l| l.up())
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
        let texts = [&s.lon.text, &s.lat.text, &s.date.text, &s.level.text, &s.radio.text, &s.slope.text, &s.mast.text, &s.seed.text, &s.autosave.text];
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
