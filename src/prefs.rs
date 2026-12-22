//! Operator preferences kept between runs (`saves/prefs.txt`): units, picture effects, sound.

use crate::units::Units;
use std::path::Path;

pub const TV_NAMES: [&str; 4] = ["off", "light", "normal", "heavy"];
pub const QUALITY_NAMES: [&str; 4] = ["auto", "low", "medium", "high"];

#[derive(Clone, Debug)]
pub struct Prefs {
    pub units: Units,
    /// Old-TV effect: 0 off, 1 light, 2 normal, 3 heavy.
    pub tv: u8,
    pub scanlines: bool,
    /// Camera picture size: 0 chosen from the frame rate, 1 low, 2 medium, 3 high.
    pub quality: u8,
    pub volume: f32,
    pub muted: bool,
    /// Randomness of new games, 0 (deterministic) .. 2.
    pub level: f32,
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
        Prefs { units: Units::new(), tv: 2, scanlines: true, quality: 0, volume: 0.7, muted: false, level: crate::chaos::DEFAULT_LEVEL }
    }
}

impl Prefs {
    pub fn to_text(&self) -> String {
        format!(
            "{}tv={}\nscanlines={}\nquality={}\nvolume={:.2}\nmuted={}\nlevel={}\n",
            self.units.to_text(),
            self.tv,
            self.scanlines,
            self.quality,
            self.volume,
            self.muted,
            level_text(self.level)
        )
    }

    pub fn from_text(text: &str) -> Prefs {
        let mut p = Prefs::default();
        p.units.apply_text(text);
        for line in text.lines() {
            let Some((k, v)) = line.split_once('=') else { continue };
            let v = v.trim();
            match k.trim() {
                "tv" => p.tv = v.parse::<u8>().map_or(p.tv, |n| n.min(3)),
                "scanlines" => p.scanlines = v.parse().unwrap_or(p.scanlines),
                "quality" => p.quality = v.parse::<u8>().map_or(p.quality, |n| n.min(3)),
                "volume" => p.volume = v.parse::<f32>().map_or(p.volume, |n| n.clamp(0.0, 1.0)),
                "muted" => p.muted = v.parse().unwrap_or(p.muted),
                "level" => p.level = v.parse::<f32>().map_or(p.level, |n| if n.is_finite() { n.clamp(0.0, crate::chaos::MAX_LEVEL) } else { p.level }),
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
            1 => Some(1.0 - bad * 0.5),
            2 => Some(1.0 - bad),
            _ => Some((1.0 - bad * 1.35 - 0.04).clamp(0.0, 1.0)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::units::Quantity;

    #[test]
    fn preferences_round_trip_and_survive_garbage() {
        let mut p = Prefs { tv: 3, scanlines: false, quality: 2, volume: 0.25, muted: true, level: 0.755, ..Prefs::default() };
        p.units.cycle(Quantity::Pressure);
        p.units.cycle_coord_style();
        let q = Prefs::from_text(&p.to_text());
        assert_eq!((q.tv, q.scanlines, q.quality, q.muted), (3, false, 2, true));
        assert!((q.volume - 0.25).abs() < 1e-6 && (q.level - 0.755).abs() < 1e-6);
        assert_eq!(q.units.label(Quantity::Pressure), p.units.label(Quantity::Pressure));
        assert_eq!(q.units.coord_style(), p.units.coord_style());

        let g = Prefs::from_text("tv=9\nvolume=abc\nlevel=99\nnonsense\nscanlines=maybe\nquality=-1\n");
        assert_eq!((g.tv, g.quality), (3, Prefs::default().quality));
        assert_eq!(g.volume, Prefs::default().volume);
        assert_eq!(g.level, 2.0);
        assert!(g.scanlines);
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
        p.tv = 2;
        assert!((p.picture_quality(0.3).unwrap() - 0.3).abs() < 1e-6);
        p.tv = 1;
        assert!(p.picture_quality(0.3).unwrap() > 0.6);
        p.tv = 3;
        assert!(p.picture_quality(0.3).unwrap() < 0.3);
        assert!(p.picture_quality(1.0).unwrap() > 0.95);
    }
}
