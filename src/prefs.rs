//! Operator preferences kept between runs (`saves/prefs.txt`): units, picture effects, sound.

use crate::ui::Pace;
use crate::units::Units;
use crate::util::trim_num;
use std::path::Path;

pub const TV_NAMES: [&str; 5] = ["off", "very light", "light", "normal", "heavy"];
/// The Old-TV effect of a new preferences file.
pub const TV_DEFAULT: u8 = 3;
pub const QUALITY_NAMES: [&str; 4] = ["auto", "low", "medium", "high"];
/// Window sizes to choose from. The picture is 800x600, which is what a new window has (`DEFAULT_SIZE`): a smaller window
/// scales it down, the largest one (and full screen or a dragged window edge) scales it up.
pub const WINDOW_SIZES: [(u32, u32); 7] = [(400, 300), (512, 384), (640, 480), (800, 600), (1024, 768), (1600, 1200), (2048, 1536)];
/// Index of the 800x600 window in `WINDOW_SIZES`.
pub const DEFAULT_SIZE: u8 = 3;

#[derive(Clone, Debug)]
pub struct Prefs {
    pub units: Units,
    /// Old-TV effect, an index into `TV_NAMES`: 0 off, 1 very light, 2 light, 3 normal, 4 heavy. The file keeps its name
    /// (`tv=very light`); an older file has the number of the four levels it knew (0 off, 1 light, 2 normal, 3 heavy).
    pub tv: u8,
    pub scanlines: bool,
    /// Camera picture size: 0 chosen from the frame rate, else the place in `game::RESOLUTIONS` plus one (1 low, 2 medium,
    /// 3 high, then 800x420 up to 2048x1075).
    pub quality: u8,
    pub volume: f32,
    pub muted: bool,
    /// The game was started with `--no-sound`: the sound system is never opened. For this run only, never saved.
    pub no_sound: bool,
    /// Window size: an index into `WINDOW_SIZES`.
    pub size: u8,
    /// Full screen. For this run only, never saved: a game always opens in a window unless `--fullscreen` says otherwise.
    pub fullscreen: bool,
    /// How many pixels of the window a pixel of the 800x600 layout has now (`gfx::Canvas::scale`, 1 in a window that is
    /// not larger than 800x600): the automatic camera resolution grows up to the pixels of the picture. Never saved.
    pub view_scale: f32,
    /// Randomness of new games, 0 (deterministic) .. 2.
    pub level: f32,
    /// The climb ability of the rover in new games: the steepest slope on loose sand, degrees (`rover::Limits`).
    pub slope: f64,
    /// How high the camera mast of the rover is raised at the start of new games, metres (0 .. `sim::MAST_MAX_M`).
    pub mast: f64,
    /// The charts drawn on a logarithmic scale: bit n is channel n of `telemetry::CHANNELS` (see `charts::log_scale_ok`).
    pub chart_log: u64,
    /// The radio level of the game that runs, 0 (an ideal link: no loss of quality) .. 2 (a rescue mode); 1 is the game as it
    /// was made. See `radio`. It is a parameter of the game, like its randomness and its max slope: the new game form asks
    /// for it and a saved game keeps it. The last level used is written here and starts the next form (`--radio-level`
    /// overrides it for one run); the settings change it in a game only with `--allow-params-edit`.
    pub radio: f32,
    /// The game was started with `--allow-params-edit`: the settings can change the random level of the game, the radio
    /// level and the max slope of the rover. For this run only, never saved, and nothing in the game turns it on or off.
    pub params_edit: bool,
    /// The views of the rover and the orbiters see no air (`SkyModel::without_air`): set in the settings, only with
    /// `--allow-params-edit` (`no_air`). For this run only, never saved; off by default.
    pub no_atmosphere: bool,
    pub detail_use_time_s: f64,
    /// The rover and the orbiters share their target, following, body of K, sensor row, map, charts and units (Ctrl+O); off,
    /// each vehicle keeps its own (`Game::look_through`).
    pub share_vehicles: bool,
}

/// A randomness level as text: three decimals, more only when they are needed to keep the value (0.0004, 0.7555).
/// The text always reads back as the same number; a tiny level is written as 4e-7 rather than rounded to 0.
pub fn level_text(l: f32) -> String {
    let short = format!("{:.3}", l);
    if short.parse::<f32>().is_ok_and(|v| v == l) {
        return short;
    }
    let (plain, sci) = (format!("{}", l), format!("{:e}", l));
    if plain.len() <= 8 || plain.len() <= sci.len() {
        plain
    } else {
        sci
    }
}

impl Default for Prefs {
    fn default() -> Self {
        Prefs {
            units: Units::new(),
            tv: TV_DEFAULT,
            scanlines: true,
            quality: 0,
            volume: 0.7,
            muted: false,
            no_sound: false,
            size: DEFAULT_SIZE,
            fullscreen: false,
            view_scale: 1.0,
            level: crate::chaos::DEFAULT_LEVEL,
            slope: crate::rover::SLOPE_DEFAULT_DEG,
            mast: 0.0,
            chart_log: 0,
            radio: crate::radio::DEFAULT_LEVEL,
            params_edit: false,
            no_atmosphere: false,
            detail_use_time_s: 3.0,
            share_vehicles: false,
        }
    }
}

/// The Old-TV level of a line of the preferences file: its name, or the number of an older file (0 off, 1 light, 2 normal,
/// 3 heavy, and more is heavy).
fn tv_level(v: &str) -> Option<u8> {
    if let Some(i) = TV_NAMES.iter().position(|n| *n == v.trim()) {
        return Some(i as u8);
    }
    v.trim().parse::<u8>().ok().map(|n| [0, 2, 3, 4][n.min(3) as usize])
}

impl Prefs {
    /// The views leave out the air: the setting is on, and parameter editing too (without it the setting is always off).
    pub fn no_air(&self) -> bool {
        self.params_edit && self.no_atmosphere
    }

    pub fn to_text(&self) -> String {
        format!(
            "{}tv={}\nscanlines={}\nquality={}\nvolume={:.3}\nmuted={}\nsize={}\nlevel={}\nslope={}\nmast={}\nradio={}\nchartlog={:x}\nsharevehicles={}\n",
            self.units.to_text(),
            TV_NAMES[self.tv.min(TV_NAMES.len() as u8 - 1) as usize],
            self.scanlines,
            self.quality,
            self.volume,
            self.muted,
            self.size,
            level_text(self.level),
            crate::setup::slope_text(self.slope),
            crate::setup::mast_text(self.mast),
            level_text(self.radio),
            self.chart_log,
            self.share_vehicles
        )
    }

    pub fn from_text(text: &str) -> Prefs {
        let mut p = Prefs::default();
        p.units.apply_text(text);
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else { continue };
            let v = v.trim();
            match k.trim() {
                "tv" => p.tv = tv_level(v).unwrap_or(p.tv),
                "scanlines" => p.scanlines = v.parse().unwrap_or(p.scanlines),
                "quality" => p.quality = v.parse::<u8>().map_or(p.quality, |n| n.min(crate::game::RESOLUTIONS.len() as u8)),
                "volume" => p.volume = v.parse::<f32>().map_or(p.volume, |n| n.clamp(0.0, 1.0)),
                "muted" => p.muted = v.parse().unwrap_or(p.muted),
                "size" => p.size = v.parse::<u8>().map_or(p.size, |n| n.min(WINDOW_SIZES.len() as u8 - 1)),
                "level" => p.level = v.parse::<f32>().map_or(p.level, |n| if n.is_finite() { n.clamp(0.0, crate::chaos::MAX_LEVEL) } else { p.level }),
                "slope" => p.slope = v.parse::<f64>().map_or(p.slope, |n| if n.is_finite() { n.clamp(crate::rover::SLOPE_MIN_DEG, crate::rover::SLOPE_MAX_DEG) } else { p.slope }),
                "mast" => p.mast = v.parse::<f64>().map_or(p.mast, |n| if n.is_finite() { n.clamp(0.0, crate::sim::MAST_MAX_M) } else { p.mast }),
                "radio" => p.radio = v.parse::<f32>().map_or(p.radio, |n| if n.is_finite() { crate::radio::clamp_level(n) } else { p.radio }),
                "chartlog" => p.chart_log = u64::from_str_radix(v, 16).map_or(0, |n| n & ((1u64 << crate::telemetry::NCH) - 1)),
                "sharevehicles" => p.share_vehicles = v.parse().unwrap_or(p.share_vehicles),
                _ => {}
            }
        }
        p
    }

    pub fn load(root: &Path) -> Prefs {
        std::fs::read_to_string(root.join("prefs.txt")).map(|t| Prefs::from_text(&t)).unwrap_or_default()
    }

    pub fn save(&self, root: &Path) -> std::io::Result<()> {
        std::fs::create_dir_all(root)?;
        std::fs::write(root.join("prefs.txt"), self.to_text())
    }

    /// Link quality as the picture degradation sees it, after the TV effect setting.
    pub fn picture_quality(&self, link_quality: f32) -> Option<f32> {
        let bad = (1.0 - link_quality).clamp(0.0, 1.0);
        match self.tv {
            0 => None,
            1 => Some(1.0 - bad * 0.25),
            2 => Some(1.0 - bad * 0.5),
            3 => Some(1.0 - bad),
            _ => Some((1.0 - bad * 1.35 - 0.04).clamp(0.0, 1.0)),
        }
    }

    /// How much of the grain and the hum of even a clean link the Old-TV setting draws (`fx::Tv::noise`, times the share
    /// that the radio level leaves): less at the very light and light levels.
    pub fn tv_floor(&self) -> f32 {
        match self.tv {
            0 => 0.0,
            1 => 0.35,
            2 => 0.7,
            _ => 1.0,
        }
    }

    /// Raises (or lowers, when `steps` is negative) the volume by `steps` steps of the pace: a percent at the plain step, 5 % at
    /// the coarse one (Shift), a tenth of a percent at the finest (Ctrl); a louder volume also ends the mute.
    pub fn step_volume(&mut self, steps: i32, pace: Pace) {
        self.set_volume(self.volume + steps as f32 * pace.pick(0.001, 0.01, 0.05));
        if steps > 0 {
            self.muted = false;
        }
    }

    /// Sets the volume, 0 to 1, to a tenth of a percent.
    pub fn set_volume(&mut self, v: f32) {
        if v.is_finite() {
            self.volume = ((v * 1000.0).round() / 1000.0).clamp(0.0, 1.0);
        }
    }

    /// The volume as the screens show it: percents, with a decimal only where it has one.
    pub fn volume_text(&self) -> String {
        format!("{} %", trim_num(self.volume as f64 * 100.0, 1))
    }

    /// The sound state as the screens show it.
    pub fn sound_text(&self) -> &'static str {
        if self.no_sound {
            "off (--no-sound)"
        } else if self.muted {
            "muted"
        } else {
            "on"
        }
    }

    /// The chosen window size in pixels.
    pub fn window_size(&self) -> (u32, u32) {
        WINDOW_SIZES[(self.size as usize).min(WINDOW_SIZES.len() - 1)]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::units::Quantity;

    #[test]
    fn preferences_round_trip_and_survive_garbage() {
        let mut p = Prefs { tv: 3, scanlines: false, quality: 2, volume: 0.25, muted: true, size: 1, fullscreen: true, no_sound: true, level: 0.755, radio: 0.4, params_edit: true, slope: 33.5, share_vehicles: true, ..Prefs::default() };
        p.units.cycle(Quantity::Pressure);
        p.units.cycle_coord_style();
        let q = Prefs::from_text(&p.to_text());
        assert_eq!((q.tv, q.scanlines, q.quality, q.muted, q.size), (3, false, 2, true, 1));
        assert!((q.volume - 0.25).abs() < 1e-6 && (q.level - 0.755).abs() < 1e-6);
        assert_eq!(q.slope, 33.5, "the climb ability of the last game is the one of the next");
        assert!(q.share_vehicles && !Prefs::default().share_vehicles, "the shared views are remembered; each vehicle has its own by default");
        assert!(!Prefs::from_text("sharevehicles=maybe\n").share_vehicles);
        assert_eq!(q.units.label(Quantity::Pressure), p.units.label(Quantity::Pressure));
        assert_eq!(q.units.coord_style(), p.units.coord_style());
        assert!(!q.fullscreen && !q.no_sound && !q.params_edit, "full screen, --no-sound and --allow-params-edit are for one run only: they are never saved");
        let clear = Prefs { params_edit: true, no_atmosphere: true, ..p.clone() };
        assert!(clear.no_air() && clear.to_text() == p.to_text(), "the views without the air are for one run only too");
        assert_eq!(q.radio, 0.4, "the radio level of the last game is the one the next form starts with");
        assert!(p.to_text().contains("radio=0.400") && !p.to_text().contains("params"));
        assert_eq!(Prefs::default().slope, 14.0);
        for (text, want) in [("mast=200\n", 150.0), ("mast=-3\n", 0.0), ("mast=NaN\n", 0.0), ("mast=37.5\n", 37.5), ("", 0.0)] {
            assert_eq!(Prefs::from_text(text).mast, want, "{:?}", text);
        }
        assert_eq!(Prefs::from_text(&Prefs { mast: 12.25, ..Prefs::default() }.to_text()).mast, 12.25);
        for (text, want) in [("slope=99\n", 60.0), ("slope=-3\n", 4.0), ("slope=abc\n", 14.0), ("slope=NaN\n", 14.0), ("slope=inf\n", 14.0), ("slope=12.5\n", 12.5), ("", 14.0)] {
            assert_eq!(Prefs::from_text(text).slope, want, "{:?}", text);
        }
        for (text, want) in [("radio=0\n", 0.0), ("radio=0.002\n", 0.002), ("radio=2\n", 2.0), ("radio=9\n", 2.0), ("radio=-1\n", 0.0), ("radio=abc\n", 1.0), ("radio=NaN\n", 1.0), ("radio=inf\n", 1.0), ("", 1.0)] {
            assert_eq!(Prefs::from_text(text).radio, want, "{:?}", text);
        }
        for radio in [0.0f32, 0.002, 0.755, 1.0, 1.234_567_9e-8, 2.0] {
            assert_eq!(Prefs::from_text(&Prefs { radio, ..Prefs::default() }.to_text()).radio, radio, "{}", radio);
        }

        let g = Prefs::from_text("tv=9\nvolume=abc\nlevel=99\nnonsense\nscanlines=maybe\nquality=-1\nsize=9\nradio=0\nparams_edit=true\n");
        assert_eq!((g.tv, g.quality), (4, Prefs::default().quality), "a number beyond the old levels is the heaviest");
        assert_eq!(g.size as usize, WINDOW_SIZES.len() - 1, "a size beyond the list is the largest");
        assert_eq!(Prefs::from_text("size=-1\n").size, DEFAULT_SIZE);
        assert_eq!(g.volume, Prefs::default().volume);
        assert_eq!(g.level, 2.0);
        assert!(g.scanlines);
        assert!(!g.params_edit, "a file edited by hand cannot turn the editing mode on");
        let h = Prefs::from_text("no_atmosphere=true\nno_air=true\n");
        assert!(!h.no_atmosphere && !Prefs { params_edit: true, ..h }.no_air(), "nor the views without the air");
        assert_eq!(g.radio, 0.0, "but it can say which radio level the next game form starts with");
    }

    #[test]
    fn a_new_window_has_the_size_of_the_picture_and_the_sound_text_tells_why_it_is_silent() {
        assert_eq!((WINDOW_SIZES[DEFAULT_SIZE as usize].0 as usize, WINDOW_SIZES[DEFAULT_SIZE as usize].1 as usize), (crate::gfx::W, crate::gfx::H), "a new window shows the picture as it is");
        assert_eq!(WINDOW_SIZES.iter().copied().max(), Some((2048, 1536)), "the largest window");
        assert_eq!(WINDOW_SIZES.last(), Some(&(2048, 1536)), "the sizes are listed from the smallest to the largest");
        assert!(WINDOW_SIZES.iter().all(|&(w, h)| w * 3 == h * 4), "every size keeps the 4:3 of the picture");
        assert!(WINDOW_SIZES.windows(2).all(|p| p[0].0 < p[1].0));
        // a remembered 800x600 stays what it was when sizes are added after it
        assert_eq!(Prefs::from_text("size=3\n").window_size(), (800, 600));
        assert_eq!(Prefs::from_text("size=4\n").window_size(), (1024, 768));
        assert_eq!((Prefs::from_text("size=5\n").window_size(), Prefs::from_text("size=6\n").window_size()), ((1600, 1200), (2048, 1536)));
        let mut p = Prefs::default();
        assert_eq!(p.sound_text(), "on");
        p.muted = true;
        assert_eq!(p.sound_text(), "muted");
        p.no_sound = true;
        assert_eq!(p.sound_text(), "off (--no-sound)");
    }

    #[test]
    fn the_volume_moves_by_a_percent_five_when_coarse_a_tenth_when_finest_and_a_louder_volume_ends_the_mute() {
        let mut p = Prefs { volume: 0.7, ..Prefs::default() };
        p.step_volume(1, Pace::Normal);
        assert_eq!(p.volume, 0.71);
        p.step_volume(-4, Pace::Normal);
        assert_eq!(p.volume, 0.67);
        p.step_volume(1, Pace::Coarse);
        assert_eq!(p.volume, 0.72);
        p.step_volume(-1, Pace::Fine);
        assert_eq!(p.volume, 0.719);
        for _ in 0..300 {
            p.step_volume(1, Pace::Normal);
        }
        assert_eq!(p.volume, 1.0, "the loudest volume is 100 %");
        for _ in 0..300 {
            p.step_volume(-1, Pace::Normal);
        }
        assert_eq!(p.volume, 0.0, "the quietest volume is 0 %");
        // the steps stay on thousandths instead of drifting
        for _ in 0..70 {
            p.step_volume(1, Pace::Normal);
        }
        assert_eq!(p.volume, 0.7);
        for _ in 0..13 {
            p.step_volume(1, Pace::Fine);
        }
        assert_eq!(p.volume, 0.713);
        p.muted = true;
        p.step_volume(-1, Pace::Normal);
        assert!(p.muted, "a quieter volume keeps the mute");
        p.step_volume(1, Pace::Fine);
        assert!(!p.muted, "a louder volume ends it");
        let mut off_grid = Prefs { volume: 0.7344, ..Prefs::default() };
        off_grid.step_volume(0, Pace::Normal);
        assert_eq!(off_grid.volume, 0.734, "a volume typed into the file snaps to a tenth of a percent");
        for (typed, kept) in [(0.5, 0.5), (1.7, 1.0), (-1.0, 0.0), (0.0005, 0.001)] {
            off_grid.set_volume(typed);
            assert_eq!(off_grid.volume, kept, "{}", typed);
        }
        off_grid.set_volume(f32::NAN);
        assert_eq!(off_grid.volume, 0.001, "not a number: unchanged");
    }

    #[test]
    fn the_volume_reads_as_percents_with_a_decimal_only_where_it_has_one() {
        for (v, shown) in [(0.7, "70 %"), (0.073, "7.3 %"), (0.0, "0 %"), (1.0, "100 %"), (0.005, "0.5 %"), (0.12, "12 %")] {
            assert_eq!(Prefs { volume: v, ..Prefs::default() }.volume_text(), shown, "{}", v);
        }
        let p = Prefs { volume: 0.073, ..Prefs::default() };
        assert!(p.to_text().contains("volume=0.073\n"));
        assert_eq!(Prefs::from_text(&p.to_text()).volume, 0.073, "a fine volume survives a restart");
    }

    #[test]
    fn the_level_keeps_its_digits_when_written_and_read_back() {
        assert_eq!(level_text(1.0), "1.000");
        assert_eq!(level_text(0.755), "0.755");
        assert_eq!(level_text(0.0004), "0.0004");
        assert_eq!(level_text(0.7555), "0.7555");
        for l in [0.0f32, 0.0004, 0.123_456, 0.7555, 1.0, 1.999_999, 2.0, 4e-7, 1.234e-5, 1e-6, 1e-30, 0.123_456_78] {
            assert_eq!(level_text(l).parse::<f32>().unwrap(), l, "{}", l);
        }
        assert_eq!(level_text(4e-7), "4e-7");
        // what a person can type in the 8 characters of the setup field is kept whole
        for l in [4e-7f32, 1.234e-5, 1e-6, 0.0004, 0.123_456] {
            let field = crate::ui::TextField::new(&level_text(l), 8);
            assert_eq!(field.text.parse::<f32>().unwrap(), l, "{}", field.text);
        }
        let p = Prefs { level: 4e-7, ..Prefs::default() };
        assert_eq!(Prefs::from_text(&p.to_text()).level, 4e-7, "a small level must not turn into the deterministic 0");
        let p = Prefs { level: 0.7555, ..Prefs::default() };
        assert_eq!(Prefs::from_text(&p.to_text()).level, 0.7555);
    }

    #[test]
    fn the_log_scales_of_the_charts_are_written_in_hex_and_a_file_edited_by_hand_cannot_set_more_than_there_are_charts() {
        let nch = crate::telemetry::NCH;
        let p = Prefs { chart_log: 1 | 1 << 10 | 1 << (nch - 1), ..Prefs::default() };
        assert!(p.to_text().contains(&format!("chartlog={:x}\n", p.chart_log)));
        assert_eq!(Prefs::from_text(&p.to_text()).chart_log, p.chart_log);
        assert_eq!(Prefs::default().chart_log, 0, "every chart starts linear");
        for (text, want) in [("chartlog=ffffffffffffffff\n", (1u64 << nch) - 1), ("chartlog=0\n", 0), ("chartlog=zz\n", 0), ("chartlog=-1\n", 0), ("chartlog=\n", 0), ("", 0)] {
            assert_eq!(Prefs::from_text(text).chart_log, want, "{:?}", text);
        }
    }

    #[test]
    fn preferences_are_stored_in_a_directory() {
        let dir = std::env::temp_dir().join(format!("marsrover_prefs_{}", std::process::id()));
        let p = Prefs { level: 0.5, ..Prefs::default() };
        p.save(&dir).unwrap();
        assert!((Prefs::load(&dir).level - 0.5).abs() < 1e-6);
        std::fs::remove_dir_all(&dir).ok();
        assert_eq!(Prefs::load(&dir).level, 1.0);
    }

    #[test]
    fn the_tv_effect_follows_the_link() {
        let mut p = Prefs { tv: 0, ..Prefs::default() };
        assert_eq!(p.picture_quality(0.3), None);
        p.tv = 3;
        assert!((p.picture_quality(0.3).unwrap() - 0.3).abs() < 1e-6);
        p.tv = 2;
        assert!(p.picture_quality(0.3).unwrap() > 0.6);
        p.tv = 4;
        assert!(p.picture_quality(0.3).unwrap() < 0.3);
        assert!(p.picture_quality(1.0).unwrap() > 0.95);
    }

    /// The very light level lies between off and light: a quarter of what the link spoils and a third of the grain of a
    /// clean link; every level is ever stronger.
    #[test]
    fn the_very_light_tv_effect_lies_between_off_and_light() {
        let q = |tv: u8| Prefs { tv, ..Prefs::default() }.picture_quality(0.3).unwrap_or(1.0);
        let f = |tv: u8| Prefs { tv, ..Prefs::default() }.tv_floor();
        assert!((q(1) - 0.825).abs() < 1e-6, "{}", q(1));
        assert!(q(0) > q(1) && q(1) > q(2) && q(2) > q(3) && q(3) > q(4), "{} {} {} {} {}", q(0), q(1), q(2), q(3), q(4));
        assert!(f(0) < f(1) && f(1) < f(2) && f(2) < f(3) && f(3) == f(4));
        assert_eq!(TV_NAMES[1], "very light");
    }

    /// The file keeps the name of the level, and a file of an older game keeps the meaning of its number (it knew four
    /// levels: off, light, normal and heavy).
    #[test]
    fn the_tv_level_is_saved_by_its_name_and_an_older_file_keeps_its_meaning() {
        for tv in 0..TV_NAMES.len() as u8 {
            let p = Prefs { tv, ..Prefs::default() };
            assert!(p.to_text().contains(&format!("tv={}\n", TV_NAMES[tv as usize])));
            assert_eq!(Prefs::from_text(&p.to_text()).tv, tv);
        }
        let old = |n: &str| Prefs::from_text(&format!("tv={}\n", n)).tv;
        assert_eq!([old("0"), old("1"), old("2"), old("3"), old("7")], [0, 2, 3, 4, 4]);
        assert_eq!((old("loud"), old(""), Prefs::default().tv, TV_NAMES[TV_DEFAULT as usize]), (TV_DEFAULT, TV_DEFAULT, TV_DEFAULT, "normal"));
    }
}
