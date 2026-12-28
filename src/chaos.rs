//! Randomness control. One `Chaos` value tells every generator (terrain detail, weather, storms, hazards,
//! sensor noise) how much of the world is random:
//!
//! * level 0   - fully reproducible: every generator uses its fixed built-in seed and sensors are noise free;
//! * level 1   - default: the game's world seed (taken from the system entropy for a new game, then stored in
//!   the save file) is mixed into every generator, so each game has its own terrain details, weather and events;
//! * level 2   - maximum: same as 1 but random effects are stronger and more frequent; from 1.95 to 2 the extreme mode
//!   comes in (`extreme`): sudden swings of the pressure, the wind and the radiation, solar particle storms ten times as
//!   often and stronger, dust storms that history never saw, wild clouds, gas jets and a sky of another tint. Up to 1.95
//!   the world is as it always was.
//!
//! Any value in between is allowed (for example 0.755): below 1 only that fraction of the procedural
//! features is re-rolled per game while the rest keeps its fixed pattern; above 1 the spread grows.
//! Everything is a pure function of (world seed, level, place, time), so a loaded game replays the same world.

use crate::util::*;

pub const DEFAULT_LEVEL: f32 = 1.0;
pub const MAX_LEVEL: f32 = 2.0;
const FIXED_SEED: u64 = 0x4D41_5253_524F_5645;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Chaos {
    level: f32,
    pub seed: u64,
}

impl Default for Chaos {
    fn default() -> Self {
        Chaos::new(DEFAULT_LEVEL, FIXED_SEED)
    }
}

impl Chaos {
    pub fn new(level: f32, seed: u64) -> Chaos {
        let level = if level.is_nan() { DEFAULT_LEVEL } else { level.clamp(0.0, MAX_LEVEL) };
        Chaos { level, seed }
    }

    /// Level 0: nothing depends on a world seed.
    pub fn deterministic() -> Chaos {
        Chaos { level: 0.0, seed: 0 }
    }

    /// A new world seed from the system clock, process id and address-space layout.
    pub fn entropy_seed() -> u64 {
        let t = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos() as u64).unwrap_or(1);
        let local = 0u8;
        let addr = &local as *const u8 as usize as u64;
        let mut x = t ^ addr.rotate_left(32) ^ (std::process::id() as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
        x ^= x >> 30;
        x = x.wrapping_mul(0xBF58_476D_1CE4_E5B9);
        x ^= x >> 27;
        x = x.wrapping_mul(0x94D0_49BB_1331_11EB);
        x ^ (x >> 31)
    }

    pub fn level(&self) -> f32 {
        self.level
    }

    pub fn is_deterministic(&self) -> bool {
        self.level <= 0.0
    }

    /// A word for a randomness level (the settings show it beside the number).
    pub fn level_name(level: f32) -> &'static str {
        let level = Chaos::new(level, 0).level;
        if level <= 0.0 {
            "deterministic"
        } else if level < 0.95 {
            "partly random"
        } else if level <= 1.05 {
            "default"
        } else if level < 1.95 {
            "more random"
        } else if level < MAX_LEVEL {
            "most random"
        } else {
            "extreme"
        }
    }

    /// Fraction (0..1) of the procedural features that are re-rolled for this world.
    pub fn mix(&self) -> f32 {
        self.level.min(1.0)
    }

    /// Multiplier (1..2) for the spread and frequency of random effects.
    pub fn boost(&self) -> f32 {
        self.level.max(1.0)
    }

    /// How much of the extreme mode is on (0..1): nothing up to 1.95, all of it at 2.
    pub fn extreme(&self) -> f32 {
        smoothstep(1.95, MAX_LEVEL, self.level)
    }

    /// How much more often random solar particle events come than in the default game: as the other random effects, and
    /// twenty times that in the extreme mode.
    pub fn sep_rate(&self) -> f64 {
        self.boost() as f64 * (1.0 + 19.0 * self.extreme() as f64)
    }

    /// The peak of a random solar particle event (multiples of the cosmic rays at the surface) for a uniform draw `u`: mostly
    /// weak, now and then some ten times the cosmic rays; in the extreme mode many are like the X12 flare of 2024 and the
    /// strongest five times that, a storm of the size of Carrington's.
    pub fn sep_peak(&self, u: f64) -> f64 {
        0.3 + 9.0 * u.powi(3) + 150.0 * self.extreme() as f64 * u.powi(4)
    }

    fn seed32(&self) -> u32 {
        (self.seed ^ (self.seed >> 32)) as u32
    }

    fn world_tag(&self, tag: u32) -> u32 {
        hash_u32(tag.wrapping_mul(0x9E37_79B1) ^ self.seed32() ^ 0x85EB_CA6B)
    }

    /// Seed for generator `tag` of the feature `key` (a storm slot, a rock cell, ...). It is either the fixed
    /// built-in tag or a world-specific one; the chance of the latter is `mix()`.
    pub fn feature_seed(&self, key: i64, tag: u32) -> u32 {
        let w = self.mix();
        if w <= 0.0 {
            return tag;
        }
        if hash2f(key, 0x5E1, tag) < w {
            self.world_tag(tag)
        } else {
            tag
        }
    }

    /// Value noise in [0, 1): a blend of the fixed field and a world-specific field with unchanged variance.
    pub fn noise(&self, x: f64, y: f64, tag: u32) -> f32 {
        let w = self.mix();
        if w <= 0.0 {
            return vnoise(x, y, tag);
        }
        if w >= 1.0 {
            return vnoise(x, y, self.world_tag(tag));
        }
        let a = vnoise(x, y, tag) - 0.5;
        let b = vnoise(x, y, self.world_tag(tag)) - 0.5;
        let norm = ((1.0 - w) * (1.0 - w) + w * w).sqrt();
        (0.5 + ((1.0 - w) * a + w * b) / norm).clamp(0.0, 0.9999)
    }

    // A wind angle or wavelength sets phase over hundreds of kilometres in a terrain patch.
    pub(crate) fn phase_noise(&self, x: f64, y: f64, tag: u32) -> f64 {
        let (ix, iy) = (x.floor(), y.floor());
        let smooth = |t: f64| t * t * t * (t * (t * 6.0 - 15.0) + 10.0);
        let (u, v) = (smooth(x - ix), smooth(y - iy));
        let sample = |seed| {
            let [a, b, c, d] = noise_corners(ix as i64, iy as i64, seed).map(f64::from);
            let low = a + (b - a) * u;
            low + (c + (d - c) * u - low) * v
        };
        let w = self.mix() as f64;
        if w <= 0.0 { return sample(tag); }
        let b = sample(self.world_tag(tag));
        if w >= 1.0 { return b; }
        let norm = ((1.0 - w) * (1.0 - w) + w * w).sqrt();
        (0.5 + ((1.0 - w) * (sample(tag) - 0.5) + w * (b - 0.5)) / norm).clamp(0.0, 0.9999)
    }

    /// Time-varying noise in [-1, 1] with the given period (seconds).
    pub fn tnoise(&self, tag: u32, t: f64, period: f64) -> f32 {
        self.noise(t / period, 3.7, tag) * 2.0 - 1.0
    }

    /// Uniform [0, 1) draw tied to a place/time key, fixed at level 0.
    pub fn draw(&self, ix: i64, iy: i64, tag: u32) -> f32 {
        hash2f(ix, iy, self.feature_seed(ix ^ iy.rotate_left(17), tag))
    }

    /// Gaussian draw (sigma 1) tied to a key, zero at level 0 so sensors are noise free.
    pub fn gauss(&self, ix: i64, iy: i64, tag: u32) -> f32 {
        if self.is_deterministic() {
            return 0.0;
        }
        let s = self.world_tag(tag);
        let u1 = hash2f(ix, iy, s).max(1e-7);
        let u2 = hash2f(ix, iy, s ^ 0x68E3_1DA4);
        (-2.0 * u1.ln()).sqrt() * (std::f32::consts::TAU * u2).cos() * self.level
    }

    /// Seed for the run-time random stream of the game (events, start picks): the world seed itself.
    pub fn stream_seed(&self) -> u64 {
        if self.seed == 0 {
            FIXED_SEED
        } else {
            self.seed
        }
    }

    pub fn describe(&self) -> String {
        if self.is_deterministic() {
            "0 (deterministic)".to_string()
        } else {
            format!("{:.3} (seed {:08X})", self.level, self.seed32())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn level_is_clamped_and_helpers_follow_it() {
        assert_eq!(Chaos::new(-3.0, 1).level(), 0.0);
        assert_eq!(Chaos::new(7.0, 1).level(), 2.0);
        assert_eq!(Chaos::new(f32::NAN, 1).level(), 1.0);
        let c = Chaos::new(0.755, 9);
        assert!((c.mix() - 0.755).abs() < 1e-6 && c.boost() == 1.0);
        let c = Chaos::new(1.5, 9);
        assert!(c.mix() == 1.0 && (c.boost() - 1.5).abs() < 1e-6);
        assert_eq!(Chaos::default().level(), 1.0);
    }

    #[test]
    fn the_level_has_a_name() {
        assert_eq!([0.0f32, 0.5, 1.0, 1.5, 2.0].map(Chaos::level_name), ["deterministic", "partly random", "default", "more random", "extreme"]);
        assert_eq!([0.755f32, 0.95, 1.05, 1.06, 1.94, 1.95, 1.999, 9.0, f32::NAN].map(Chaos::level_name), ["partly random", "default", "default", "more random", "more random", "most random", "most random", "extreme", "default"]);
        // the extreme mode: none of it up to 1.95, all of it at 2
        assert_eq!([1.0f32, 1.95, 2.0, 9.0].map(|l| Chaos::new(l, 1).extreme()), [0.0, 0.0, 1.0, 1.0]);
        assert!((Chaos::new(1.975, 1).extreme() - 0.5).abs() < 1e-6);
    }

    #[test]
    fn level_zero_ignores_the_world_seed() {
        let a = Chaos::new(0.0, 111);
        let b = Chaos::new(0.0, 222);
        for k in 0..200 {
            assert_eq!(a.feature_seed(k, 901), 901);
            assert_eq!(a.feature_seed(k, 901), b.feature_seed(k, 901));
            assert_eq!(a.noise(k as f64 * 0.37, 1.1, 5), b.noise(k as f64 * 0.37, 1.1, 5));
            assert_eq!(a.draw(k, 3, 7), b.draw(k, 3, 7));
            assert_eq!(a.gauss(k, 3, 7), 0.0);
        }
    }

    #[test]
    fn level_one_depends_on_the_world_seed_and_is_reproducible() {
        let a = Chaos::new(1.0, 111);
        let b = Chaos::new(1.0, 222);
        let mut diff = 0;
        for k in 0..200 {
            assert_eq!(a.feature_seed(k, 901), a.feature_seed(k, 901));
            assert_eq!(a.noise(k as f64 * 0.37, 1.1, 5), a.noise(k as f64 * 0.37, 1.1, 5));
            diff += (a.draw(k, 3, 7) != b.draw(k, 3, 7)) as i32;
            assert_ne!(a.feature_seed(k, 901), 901);
        }
        assert!(diff > 190);
    }

    #[test]
    fn fractional_level_rerolls_that_fraction_of_features() {
        let a = Chaos::new(0.755, 4242);
        let n = 20_000;
        let rerolled = (0..n).filter(|k| a.feature_seed(*k, 901) != 901).count() as f64 / n as f64;
        assert!((rerolled - 0.755).abs() < 0.02, "{}", rerolled);
        let h = Chaos::new(0.5, 4242);
        let rerolled = (0..n).filter(|k| h.feature_seed(*k, 77) != 77).count() as f64 / n as f64;
        assert!((rerolled - 0.5).abs() < 0.02, "{}", rerolled);
    }

    #[test]
    fn phase_noise_uses_the_same_field_and_world_blend() {
        for level in [0.0, 0.1, 0.5, 0.95, 1.0, 2.0] {
            let chaos = Chaos::new(level, 777);
            for i in -250..250 {
                for tag in [0x5400, 0x5401] {
                    let (x, y) = (i as f64 * 0.057, i as f64 * -0.035);
                    let value = chaos.phase_noise(x, y, tag);
                    assert!((value - chaos.noise(x, y, tag) as f64).abs() < 3e-6);
                    assert_eq!(value, chaos.phase_noise(x, y, tag));
                }
            }
        }
    }

    #[test]
    fn blended_noise_keeps_its_spread() {
        for level in [0.0f32, 0.3, 0.755, 1.0, 2.0] {
            let c = Chaos::new(level, 99);
            let (mut s, mut s2, n) = (0.0f64, 0.0f64, 40_000);
            for i in 0..n {
                let v = c.noise(i as f64 * 0.731, i as f64 * 0.113, 3) as f64;
                assert!((0.0..1.0).contains(&v));
                s += v;
                s2 += v * v;
            }
            let mean = s / n as f64;
            let sd = (s2 / n as f64 - mean * mean).sqrt();
            assert!((mean - 0.5).abs() < 0.03, "level {} mean {}", level, mean);
            assert!((0.16..0.26).contains(&sd), "level {} sd {}", level, sd);
        }
    }

    #[test]
    fn gauss_has_unit_spread_scaled_by_level() {
        let c = Chaos::new(1.0, 5);
        let n = 30_000;
        let (mut s, mut s2) = (0.0f64, 0.0f64);
        for i in 0..n {
            let g = c.gauss(i, 7, 11) as f64;
            s += g;
            s2 += g * g;
        }
        let mean = s / n as f64;
        let sd = (s2 / n as f64 - mean * mean).sqrt();
        assert!(mean.abs() < 0.03 && (sd - 1.0).abs() < 0.05, "{} {}", mean, sd);
        let c2 = Chaos::new(2.0, 5);
        let (mut t2, mut t) = (0.0f64, 0.0f64);
        for i in 0..n {
            let g = c2.gauss(i, 7, 11) as f64;
            t += g;
            t2 += g * g;
        }
        let sd2 = (t2 / n as f64 - (t / n as f64).powi(2)).sqrt();
        assert!((sd2 - 2.0).abs() < 0.1, "{}", sd2);
    }

    #[test]
    fn entropy_seeds_differ() {
        let a = Chaos::entropy_seed();
        std::thread::sleep(std::time::Duration::from_millis(2));
        let b = Chaos::entropy_seed();
        assert_ne!(a, b);
    }
}
