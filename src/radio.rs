//! The radio level: how much the radio link spoils what the operator gets of the rover (the camera picture, the sound of
//! the link and the quality that the console reports).
//!
//! * level 0 is an ideal link at every moment: nothing is degraded and nothing changes, the best that the data allow
//!   (no grain, the faintest stars);
//! * level 1, the default, is the game as it was made: the picture is as good as the real link of that moment (its
//!   distance, Earth's elevation, the dust and the Sun), with a slow drift around it;
//! * level 2 is a rescue mode: every link is nearly gone, and the quality keeps swinging between snow and a glimpse of
//!   a picture, with fades and held frames.
//!
//! Any value in between is allowed, like the randomness level, and the swings are the larger the higher the randomness
//! of the game is. The quality is a function of the real time, the seed of the game and its randomness level. Nothing
//! here touches the simulation, but the level is a parameter of the game like its randomness and its max slope: the new
//! game form asks for it (it starts with the last level used, or that of `--radio-level`; 1 at the very first run), a
//! saved game keeps it (saves of version 5 and later; an older one leaves the level of the run as it is), and the
//! settings can change it in the game only when the run was started with `--allow-params-edit`.

use crate::chaos::Chaos;
use crate::ui::Pace;

pub const DEFAULT_LEVEL: f32 = 1.0;
pub const MAX_LEVEL: f32 = 2.0;
/// Where Enter or a click in the settings goes next (after the last one it starts again at the first).
pub const NOTCHES: [f32; 5] = [0.0, 0.5, 1.0, 1.5, 2.0];

/// Relative swing of the quality at level 1 with the default randomness, for the slow drift.
const SWING: f32 = 0.15;
/// Held frames: the time a picture is held or let go in one go.
const HOLD_S: f64 = 0.6;

/// A level that can be used: NaN is the default, the rest is kept between 0 and 2.
pub fn clamp_level(level: f32) -> f32 {
    if level.is_nan() {
        DEFAULT_LEVEL
    } else {
        level.clamp(0.0, MAX_LEVEL)
    }
}

/// The level after one step in the settings (the radio level and the randomness level of a game go the same way): -1 and
/// +1 (Left and Right) move it by a hundredth, by a tenth at the coarse pace (Shift) and by a thousandth at the finest
/// (Ctrl); 0 (Enter, a click) goes to the next of `NOTCHES`.
pub fn step(level: f32, dir: i32, pace: Pace) -> f32 {
    let level = clamp_level(level);
    if dir == 0 {
        return NOTCHES.iter().copied().find(|n| *n > level + 1e-4).unwrap_or(NOTCHES[0]);
    }
    clamp_level(((level + pace.pick(0.001, 0.01, 0.1) * dir.signum() as f32) * 1000.0).round() / 1000.0)
}

/// A word for a level.
pub fn name(level: f32) -> &'static str {
    let level = clamp_level(level);
    if level <= 0.0 {
        "ideal"
    } else if level < 0.95 {
        "clear"
    } else if level <= 1.05 {
        "normal"
    } else if level < 1.8 {
        "poor"
    } else {
        "rescue mode"
    }
}

/// How much the randomness of the game stirs the radio: 0.35 when it is fully deterministic, 1 at the default, 2 at most.
fn wildness(chaos: &Chaos) -> f32 {
    (0.35 + 0.65 * chaos.mix()) * chaos.boost()
}

/// Slow drifts with a quick flutter on top, between -1 and 1.
fn wobble(chaos: &Chaos, t: f64) -> f32 {
    0.55 * chaos.tnoise(0x7AD1, t, 23.0) + 0.3 * chaos.tnoise(0x7AD2, t, 6.1) + 0.15 * chaos.tnoise(0x7AD3, t, 1.7)
}

/// How deep the quality has fallen into a fade, 0 (none) to 1 (gone). Fades come with the levels above 1.
fn fade(level: f32, wild: f32, chaos: &Chaos, t: f64) -> f32 {
    let reach = ((level - 1.0) * wild).clamp(0.0, 1.0);
    if reach <= 0.0 {
        return 0.0;
    }
    let at = 1.1 - 0.65 * reach;
    ((chaos.tnoise(0x7AD4, t, 9.0) - at) / 0.25).clamp(0.0, 1.0)
}

/// The quality of the link, 0 (noise) to 1 (clean), as the operator gets it at the real time `t` (seconds). `link` is the
/// quality of the real link of the moment, 0 when there is none: without a link there is nothing to get, whatever the
/// level, and with a link level 0 is an ideal one.
pub fn quality(level: f32, link: f32, chaos: &Chaos, t: f64) -> f32 {
    let level = clamp_level(level);
    let link = if link.is_nan() { 0.0 } else { link.clamp(0.0, 1.0) };
    if link <= 0.0 {
        return 0.0;
    }
    if level <= 0.0 {
        return 1.0;
    }
    let wild = wildness(chaos);
    // below 1 only a part of what is wrong with the link remains, the less the nearer 0 (a quarter at 0.5); above 1 less and
    // less of its quality
    let base = if level < 1.0 { 1.0 - (1.0 - link) * level * level } else { link * (1.0 - 0.82 * (level - 1.0).powf(1.3)) };
    let swing = SWING * level.powf(2.5) * wild;
    let q = base * (1.0 + swing * wobble(chaos, t)) * (1.0 - 0.92 * fade(level, wild, chaos, t));
    q.clamp(0.0, 1.0)
}

/// How much of the noise of a real camera and a real link the pictures get at a level: none at 0 (no grain, no hum, no
/// speckle of the radar and no hits of solar particles, whatever happens), a quarter at 0.5, all of it from 1 up (where
/// the worse quality of the link adds the rest).
pub fn noise(level: f32) -> f32 {
    clamp_level(level).min(1.0).powi(2)
}

/// Whether the picture is held at this moment, the way a link that loses frames holds the last one: never at levels up to 1,
/// never while the quality `q` is good, and ever more often as it sinks. A picture is held or let go for `HOLD_S` at a time.
pub fn held(level: f32, q: f32, chaos: &Chaos, t: f64) -> bool {
    let level = clamp_level(level);
    if level <= 1.0 {
        return false;
    }
    let want = ((0.5 - q) / 0.5).clamp(0.0, 1.0).powf(1.2) * 0.8 * (level - 1.0).min(1.0);
    chaos.draw((t / HOLD_S).floor() as i64, 0, 0x7AD5) < want
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Quality sampled every quarter of a second for ten minutes.
    fn series(level: f32, link: f32, chaos: &Chaos) -> Vec<f32> {
        (0..2400).map(|k| quality(level, link, chaos, 100.0 + k as f64 * 0.25)).collect()
    }

    fn mean(v: &[f32]) -> f32 {
        v.iter().sum::<f32>() / v.len() as f32
    }

    fn spread(v: &[f32]) -> f32 {
        let m = mean(v);
        (v.iter().map(|x| (x - m) * (x - m)).sum::<f32>() / v.len() as f32).sqrt()
    }

    #[test]
    fn level_zero_is_an_ideal_link_whatever_the_real_one_is() {
        for chaos in [Chaos::new(0.0, 1), Chaos::new(1.0, 7), Chaos::new(2.0, 9)] {
            for link in [0.08, 0.3, 0.7, 1.0] {
                assert!(series(0.0, link, &chaos).iter().all(|q| *q == 1.0), "link {}", link);
            }
            assert!(series(0.0, 0.0, &chaos).iter().all(|q| *q == 0.0), "no link, nothing to get");
            assert!((0..2400).all(|k| !held(0.0, 0.0, &chaos, k as f64 * 0.25)));
        }
    }

    /// Between 0 and 1 the picture gets much better as the level goes down: a quarter of what is wrong with the link at 0.5,
    /// a hundredth at 0.1, and a quarter of the noise of the camera too (`noise`).
    #[test]
    fn below_level_one_the_link_is_much_better_the_nearer_the_level_is_to_0() {
        let chaos = Chaos::new(1.0, 7);
        let bad = |level: f32| 1.0 - mean(&series(level, 0.6, &chaos));
        assert!((bad(0.5) - 0.25 * 0.4).abs() < 0.01 && (bad(0.1) - 0.01 * 0.4).abs() < 0.002, "{} {}", bad(0.5), bad(0.1));
        assert_eq!((noise(0.0), noise(0.5), noise(1.0), noise(2.0), noise(f32::NAN)), (0.0, 0.25, 1.0, 1.0, 1.0));
    }

    #[test]
    fn level_one_follows_the_real_link_with_a_gentle_drift_that_never_stops() {
        let chaos = Chaos::new(1.0, 7);
        for link in [0.3, 0.6, 0.85] {
            let v = series(1.0, link, &chaos);
            assert!((mean(&v) - link).abs() < 0.06, "link {} gives {} on average", link, mean(&v));
            assert!(v.iter().all(|q| (q - link).abs() < 0.2 * link.max(0.3)), "link {}: {:?}", link, v.iter().cloned().fold((1.0f32, 0.0f32), |(a, b), q| (a.min(q), b.max(q))));
            assert!(spread(&v) > 0.01, "link {}: the quality keeps changing", link);
        }
        assert!(series(1.0, 0.0, &chaos).iter().all(|q| *q == 0.0));
        assert!((0..2400).all(|k| !held(1.0, 0.05, &chaos, k as f64 * 0.25)), "no held frames at the default level");
    }

    #[test]
    fn level_two_is_a_rescue_mode_whatever_the_real_link_is() {
        let chaos = Chaos::new(1.0, 7);
        let v = series(2.0, 0.9, &chaos);
        assert!(mean(&v) < 0.25, "on average {}", mean(&v));
        assert!(v.iter().cloned().fold(0.0, f32::max) < 0.6, "never a good picture");
        assert!(v.iter().any(|q| *q < 0.03), "and it fades out altogether now and then");
        assert!(spread(&v) > 0.04, "and keeps swinging: {}", spread(&v));
        let held_n = (0..2400).filter(|k| held(2.0, v[*k], &chaos, 100.0 + *k as f64 * 0.25)).count();
        assert!((400..1700).contains(&held_n), "frames are held often, not always: {} of 2400", held_n);
        assert!((0..2400).all(|k| !held(2.0, 0.9, &chaos, k as f64 * 0.25)), "a good picture is never held");
    }

    #[test]
    fn the_quality_sinks_with_the_level_and_its_swings_grow_with_the_randomness() {
        let chaos = Chaos::new(1.0, 11);
        let means: Vec<f32> = [0.0f32, 0.5, 1.0, 1.5, 2.0].iter().map(|l| mean(&series(*l, 0.8, &chaos))).collect();
        eprintln!("mean quality of a link of 0.8 at the levels 0 0.5 1 1.5 2: {:.3?}", means);
        assert!(means.windows(2).all(|w| w[0] > w[1] + 0.02), "{:?}", means);
        assert!((means[2] - 0.8).abs() < 0.05, "the default level reports the link itself: {}", means[2]);
        for level in [1.0f32, 1.5, 2.0] {
            let sd: Vec<f32> = [0.0f32, 1.0, 2.0].iter().map(|r| spread(&series(level, 0.8, &Chaos::new(*r, 11)))).collect();
            assert!(sd[0] < sd[1] && sd[1] < sd[2], "level {}: the swing follows the randomness: {:?}", level, sd);
        }
        // between the levels it is continuous: no jumps
        let mut last = quality(0.0, 0.8, &chaos, 5.0);
        for k in 1..=100 {
            let q = quality(k as f32 * 0.02, 0.8, &chaos, 5.0);
            assert!((q - last).abs() < 0.12, "level {}: {} after {}", k as f32 * 0.02, q, last);
            last = q;
        }
    }

    #[test]
    fn the_quality_is_a_function_of_the_game_and_the_time() {
        let a = Chaos::new(1.0, 111);
        let b = Chaos::new(1.0, 222);
        assert_eq!(series(1.5, 0.7, &a), series(1.5, 0.7, &a));
        assert_ne!(series(1.5, 0.7, &a), series(1.5, 0.7, &b), "each game has its own radio weather");
        // a deterministic game repeats its weather whatever its seed is
        assert_eq!(series(1.5, 0.7, &Chaos::new(0.0, 111)), series(1.5, 0.7, &Chaos::new(0.0, 222)));
        // nothing jumps from one frame to the next
        let v: Vec<f32> = (0..3000).map(|k| quality(1.4, 0.8, &a, 50.0 + k as f64 / 30.0)).collect();
        assert!(v.windows(2).all(|w| (w[0] - w[1]).abs() < 0.12), "the quality moves smoothly");
    }

    #[test]
    fn frames_are_held_for_a_while_at_a_time() {
        let chaos = Chaos::new(1.0, 5);
        for slot in 0..200 {
            let t0 = slot as f64 * HOLD_S + 0.01;
            let seen = (0..5).map(|k| held(2.0, 0.05, &chaos, t0 + 0.1 * k as f64)).collect::<Vec<bool>>();
            assert!(seen.iter().all(|h| *h == seen[0]), "slot {} is held or let go as a whole: {:?}", slot, seen);
        }
        let more = |q: f32| (0..3000).filter(|k| held(2.0, q, &chaos, *k as f64 * HOLD_S)).count();
        assert!(more(0.05) > more(0.3) && more(0.3) > more(0.45) && more(0.5) == 0, "{} {} {}", more(0.05), more(0.3), more(0.45));
        assert!(more(0.05) > 1500 && more(0.05) < 2700);
    }

    #[test]
    fn the_settings_step_by_hundredths_tenths_when_coarse_thousandths_when_finest_and_go_round_the_notches() {
        use Pace::{Coarse, Fine, Normal};
        assert_eq!(step(1.0, 1, Normal), 1.01);
        assert_eq!(step(1.0, -1, Normal), 0.99);
        assert_eq!(step(1.0, 1, Coarse), 1.1);
        assert_eq!(step(1.0, -1, Coarse), 0.9);
        assert_eq!(step(1.0, 1, Fine), 1.001);
        assert_eq!(step(1.0, -1, Fine), 0.999);
        assert_eq!(step(2.0, 1, Normal), 2.0);
        assert_eq!(step(0.0, -1, Coarse), 0.0);
        assert_eq!(step(0.755, 1, Normal), 0.765);
        assert_eq!(step(0.755, 1, Fine), 0.756, "a level off the grid stays on the thousandths");
        let mut l = 0.0;
        for _ in 0..30 {
            l = step(l, 1, Coarse);
        }
        assert_eq!(l, 2.0, "thirty coarse steps up stay at the top");
        let mut l = 0.0;
        for _ in 0..200 {
            l = step(l, 1, Normal);
        }
        assert_eq!(l, 2.0, "and two hundred plain ones reach it exactly, with no rounding left over");
        let mut seen = vec![0.0f32];
        for _ in 0..5 {
            seen.push(step(*seen.last().unwrap(), 0, Normal));
        }
        assert_eq!(seen, [0.0, 0.5, 1.0, 1.5, 2.0, 0.0], "Enter goes round");
        assert_eq!(step(0.7, 0, Fine), 1.0, "and the pace does not matter to it");
        assert_eq!(step(f32::NAN, 0, Normal), 1.5, "an unusable level counts as the default");
        assert_eq!(step(f32::NAN, 1, Normal), 1.01);
        assert_eq!(clamp_level(-3.0), 0.0);
        assert_eq!(clamp_level(9.0), 2.0);
        assert_eq!(clamp_level(f32::NAN), 1.0);
    }

    #[test]
    fn the_level_has_a_name() {
        assert_eq!([0.0f32, 0.5, 1.0, 1.5, 2.0].map(name), ["ideal", "clear", "normal", "poor", "rescue mode"]);
        assert_eq!([0.94f32, 0.95, 1.05, 1.06, 1.79, 1.8].map(name), ["clear", "normal", "normal", "poor", "poor", "rescue mode"]);
        assert_eq!(name(f32::NAN), "normal");
    }
}
