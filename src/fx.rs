//! Old-TV degradation of the camera pictures: grain, snow, line jitter, rolling hum bars, colour bleed, scanlines,
//! dropout blocks and vertical-hold slips, all driven by the quality of the radio link (1 clean .. 0 hardly any picture).

use crate::util::hash2f;

#[derive(Clone, Copy, Debug)]
pub struct Tv {
    /// Link quality 0..1.
    pub quality: f32,
    pub frame: u32,
    /// Seconds, for the slow drifts.
    pub t: f32,
    pub scanlines: bool,
    /// How much of the grain and the hum of even a clean link the picture gets (`radio::noise` of the radio level): 1 from
    /// level 1 up, less and less below it.
    pub noise: f32,
}

#[derive(Clone, Copy)]
pub(crate) struct Signal {
    pub tv: Tv,
    pub enabled: bool,
    pub particles: f32,
}

impl Signal {
    pub fn active(self) -> bool {
        self.enabled || self.particles > 0.0
    }

    pub fn paint(self, rgb: &mut [u8], w: usize, h: usize) {
        if self.enabled { apply(rgb, w, h, &self.tv); }
        if self.particles > 0.0 { particle_hits(rgb, w, h, self.tv.frame, self.particles); }
    }
}

#[inline]
fn rnd(frame: u32, a: i64, b: i64, tag: u32) -> f32 {
    hash2f(a, b, frame.wrapping_mul(0x9E37_79B1) ^ tag)
}

/// Approximately Gaussian (sum of three uniforms), zero mean, unit-ish spread.
#[inline]
fn gauss3(frame: u32, a: i64, b: i64, tag: u32) -> f32 {
    (rnd(frame, a, b, tag) + rnd(frame, a, b, tag ^ 0x55) + rnd(frame, a, b, tag ^ 0xAA) - 1.5) * 2.0
}

/// The width of a picture whose pixels are the grain of the effect: a larger picture has the same grain, lines and blocks,
/// each of more of its pixels (the effect looks the same at every camera resolution).
const GRAIN_COLS: f32 = 640.0;

/// How many pixels of a picture `w` wide a grain of the effect has (1 up to `GRAIN_COLS`).
fn grain_px(w: usize) -> f32 {
    (w as f32 / GRAIN_COLS).max(1.0)
}

/// Degrades an RGB picture in place.
pub fn apply(rgb: &mut [u8], w: usize, h: usize, tv: &Tv) {
    if rgb.len() < w * h * 3 || w < 8 || h < 8 {
        return;
    }
    let bad = (1.0 - tv.quality).clamp(0.0, 1.0);
    let f = tv.frame;
    let cell = grain_px(w);
    let at = |v: usize| (v as f32 / cell) as i64;

    // vertical hold: the picture slips up the screen for a few frames when the link is poor
    let slot = (tv.t * 0.5) as i64;
    let slipping = bad > 0.45 && rnd(0, slot, 0, 0x5A1) < (bad - 0.3) * 0.7 && (tv.t * 0.5).fract() < 0.35;
    if slipping {
        let off = (((tv.t * 0.5).fract() / 0.35) * h as f32 * 0.8) as usize % h;
        rgb.rotate_left(off * w * 3);
    }

    // dropout blocks: the rate-starved "digital" artefact, blocks smeared to their average colour
    let blocks_p = bad * bad * 0.05;
    if blocks_p > 0.0005 {
        let bs = (16.0 * cell).round() as usize;
        for by in 0..h / bs {
            for bx in 0..w / bs {
                if rnd(f / 3, bx as i64, by as i64, 0xB10C) < blocks_p {
                    let mut acc = [0u32; 3];
                    for y in 0..bs {
                        for x in 0..bs {
                            let i = ((by * bs + y) * w + bx * bs + x) * 3;
                            for k in 0..3 {
                                acc[k] += rgb[i + k] as u32;
                            }
                        }
                    }
                    let n = (bs * bs) as u32;
                    let avg = [(acc[0] / n) as u8, (acc[1] / n) as u8, (acc[2] / n) as u8];
                    for y in 0..bs {
                        for x in 0..bs {
                            let i = ((by * bs + y) * w + bx * bs + x) * 3;
                            rgb[i..i + 3].copy_from_slice(&avg);
                        }
                    }
                }
            }
        }
    }

    let floor = tv.noise.clamp(0.0, 1.0);
    let sigma = 0.012 * floor + bad.powf(1.8) * 0.42;
    let snow_p = bad.powi(3) * 0.25;
    let jitter_p = bad * bad * 0.55;
    let shift_max = (bad * 7.0 * cell).max(0.0);
    let bleed = (bad * 3.2 * cell).round() as usize;
    let hum_amp = 0.02 * floor + 0.13 * bad;
    let mut row = vec![0u8; w * 3];
    let mut level = vec![0.0f32; w * 3];
    let columns: Vec<_> = (0..w).map(|x| {
        let nx = x as f32 / w as f32 - 0.5;
        (at(x) as usize, nx * nx)
    }).collect();
    let mut grain = vec![(0.0, None); at(w - 1) as usize + 1];
    let mut last = -1;
    for y in 0..h {
        let yi = at(y);
        if yi != last {
            for (xi, sample) in grain.iter_mut().enumerate() {
                let x = xi as i64;
                let noise = gauss3(f, x, yi, 0x6A1) * sigma * 255.0;
                let snow = (snow_p > 0.0 && rnd(f, x, yi, 0x5A0) < snow_p).then(|| 110.0 + rnd(f, x, yi, 0x5A2) * 145.0);
                *sample = (noise, snow);
            }
            last = yi;
        }
        // horizontal wobble plus occasional torn lines
        let wobble = (yi as f32 * 0.045 + tv.t * 2.7).sin() * bad * 2.5 * cell;
        let torn = if rnd(f, yi, 0, 0x7E4) < jitter_p { (rnd(f, yi, 1, 0x7E5) * 2.0 - 1.0) * shift_max } else { 0.0 };
        let shift = (wobble + torn).round() as i64;
        let src = &rgb[y * w * 3..(y + 1) * w * 3];
        let hum = 1.0 + hum_amp * ((y as f32 / h as f32) * std::f32::consts::TAU + tv.t * 1.9).sin();
        let line_gain = hum * if tv.scanlines && yi % 2 == 1 { 0.84 } else { 1.0 };
        let ny = y as f32 / h as f32 - 0.5;
        let start = (-shift).rem_euclid(w as i64) as usize;
        if bad > 0.15 {
            // Smear and line gain precede the colour shifts. Repeat the last pixel at the right edge.
            let smear = |v: u8, n: u8| (v as f32 * (1.0 - 0.45 * bad) + n as f32 * 0.45 * bad) * line_gain;
            for ((l, &v), &n) in level.iter_mut().zip(src).zip(&src[3..]) { *l = smear(v, n); }
            for k in src.len() - 3..src.len() { level[k] = smear(src[k], src[k]); }
        } else {
            for (l, &v) in level.iter_mut().zip(src) { *l = v as f32 * line_gain; }
        }
        for (x, (&(xi, nx2), dst)) in columns.iter().zip(row.chunks_exact_mut(3)).enumerate() {
            let xs = if x + start < w { x + start } else { x + start - w };
            let vig = 1.0 - 0.38 * (nx2 + ny * ny) * (1.0 + 0.8 * bad);
            let (noise, snow) = grain[xi];
            if let Some(value) = snow {
                dst.fill(value as u8);
                continue;
            }
            let dark = 0.5 + 0.5 * (src[xs * 3 + 1] as f32 / 64.0).min(1.0);
            let g = noise * dark;
            // Red leaks to the right, blue to the left.
            dst[0] = (level[xs.saturating_sub(bleed) * 3] * vig + g * 0.8) as u8;
            dst[1] = (level[xs * 3 + 1] * vig + g) as u8;
            dst[2] = (level[(xs + bleed).min(w - 1) * 3 + 2] * vig + g * 1.2) as u8;
        }
        rgb[y * w * 3..(y + 1) * w * 3].copy_from_slice(&row);
    }
}

/// The share of the pixels of a picture that solar particles hit (`particle_hits`) in a solar particle event of `mag` times
/// the cosmic rays at the surface (on an orbiter, above the air that shields the rover, `orbiter::SEP_ORBIT_OVER_GROUND`
/// times as strong), `noise` of it (`radio::noise` of the radio level: none at level 0). It grows slower than the event:
/// some specks a picture in the storm of September 2017, some tens in the X12 flare of May 2024 on the surface and some
/// hundreds on an orbiter (Mars Odyssey's star camera was blinded for an hour), at most 2 % of the pixels.
pub fn particle_rate(mag: f64, orbit: bool, noise: f32) -> f32 {
    let m = mag.max(0.0) * if orbit { crate::orbiter::SEP_ORBIT_OVER_GROUND } else { 1.0 };
    if m <= 0.0 || noise <= 0.0 {
        return 0.0;
    }
    ((3.0e-5 * m.powf(0.72)).min(0.02) * noise.min(1.0) as f64) as f32
}

/// Solar particles hitting the sensor of the camera, as in the pictures of Curiosity's Navcam in May 2024: bright dots and
/// short streaks (the particles that cross the sensor at a slant), `rate` of the pixels, others in every frame.
pub fn particle_hits(rgb: &mut [u8], w: usize, h: usize, frame: u32, rate: f32) {
    if rate <= 0.0 || w == 0 || h == 0 || rgb.len() < w * h * 3 {
        return;
    }
    // a hit is a grain of the picture (`grain_px`), so that a larger picture shows as many of them, as large
    let cell = grain_px(w);
    let dot = cell.round().max(1.0) as i64;
    let total = (w * h) as f32 / (cell * cell) * rate.min(0.02);
    let n = total as usize + usize::from(rnd(frame, 0, 0, 0x9A70) < total.fract());
    for k in 0..n as i64 {
        let (x0, y0) = (rnd(frame, k, 1, 0x9A71) * w as f32, rnd(frame, k, 2, 0x9A71) * h as f32);
        let len = if rnd(frame, k, 3, 0x9A71) < 0.3 { 2 + (rnd(frame, k, 4, 0x9A71) * 6.0) as usize } else { 1 };
        let a = rnd(frame, k, 5, 0x9A71) * std::f32::consts::TAU;
        let v = (170.0 + 85.0 * rnd(frame, k, 6, 0x9A71)) as u8;
        for s in 0..len {
            let (cx, cy) = ((x0 + a.cos() * s as f32 * cell) as i64, (y0 + a.sin() * s as f32 * cell) as i64);
            for (x, y) in (0..dot * dot).map(|d| (cx + d % dot, cy + d / dot)) {
                if (0..w as i64).contains(&x) && (0..h as i64).contains(&y) {
                    let i = (y as usize * w + x as usize) * 3;
                    for c in &mut rgb[i..i + 3] {
                        *c = (*c).max(v);
                    }
                }
            }
        }
    }
}

/// Pure snow: no usable picture.
pub fn static_screen(rgb: &mut [u8], w: usize, h: usize, frame: u32, level: f32) {
    for y in 0..h {
        for x in 0..w {
            let v = (rnd(frame, x as i64, y as i64, 0x57A7) * 255.0 * level) as u8;
            let i = (y * w + x) * 3;
            rgb[i] = v;
            rgb[i + 1] = v;
            rgb[i + 2] = v;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Solar particles hit a dark picture in bright specks: none in a quiet time, a few in a weak event, hundreds in the X12
    /// flare of 2024 on the surface and far more on an orbiter; others in the next frame.
    #[test]
    fn solar_particles_speckle_the_pictures_as_strongly_as_the_event_is() {
        let (w, h) = (640, 352);
        let hits = |mag: f64, orbit: bool, frame: u32| {
            let mut rgb = vec![10u8; w * h * 3];
            particle_hits(&mut rgb, w, h, frame, particle_rate(mag, orbit, 1.0));
            let lit: Vec<usize> = (0..w * h).filter(|&i| rgb[i * 3] >= 170 && rgb[i * 3] == rgb[i * 3 + 2]).collect();
            lit
        };
        assert!(hits(0.0, false, 1).is_empty() && hits(0.0, true, 1).is_empty(), "a quiet Sun leaves the picture as it is");
        let (weak, x12, x12_orbit) = (hits(1.2, false, 1).len(), hits(30.0, false, 1).len(), hits(30.0, true, 1).len());
        assert!((2..25).contains(&weak), "September 2017 on the surface: {} specks", weak);
        assert!((40..160).contains(&x12), "May 2024 on the surface: {} specks", x12);
        assert!((5 * x12..20 * x12).contains(&x12_orbit), "and on an orbiter: {} specks", x12_orbit);
        assert_ne!(hits(30.0, false, 1), hits(30.0, false, 2), "others in the next frame");
        // the strongest event of the extreme mode does not cover the picture
        assert!(particle_rate(200.0, true, 1.0) <= 0.02 && particle_rate(200.0, true, 1.0) > particle_rate(30.0, true, 1.0));
    }

    /// The grain, the hits and the scan lines look the same at every camera resolution: a picture of 2048 columns gets as
    /// many grains and hits as one of 640, each of more of its pixels, and the 640 one is as it always was.
    #[test]
    fn the_effect_looks_the_same_at_every_camera_resolution() {
        let grains = |w: usize, h: usize| {
            let mut rgb = vec![10u8; w * h * 3];
            particle_hits(&mut rgb, w, h, 5, particle_rate(30.0, true, 1.0));
            (0..w * h).filter(|&i| rgb[i * 3] >= 170).count() as f64 / (w * h) as f64
        };
        let (small, large) = (grains(640, 336), grains(2048, 1075));
        assert!((large / small - 1.0).abs() < 0.35, "the share of the picture that the hits cover: {} against {}", large, small);
        // the grain of a flat picture changes as often along a row at 640 as at 2048 over the same share of the row
        let flips = |w: usize| {
            let h = w * 21 / 40;
            let mut rgb = vec![128u8; w * h * 3];
            apply(&mut rgb, w, h, &Tv { quality: 0.3, frame: 4, t: 0.0, scanlines: false, noise: 1.0 });
            let row = h / 2;
            (1..w).filter(|&x| rgb[(row * w + x) * 3 + 1] != rgb[(row * w + x - 1) * 3 + 1]).count() as f64 / w as f64
        };
        assert!(flips(2048) < 0.5 * flips(640), "{} against {}", flips(2048), flips(640));
    }

    /// The radio level 0 is an ideal camera as well as an ideal link: no solar particle reaches its pictures, however strong
    /// the event; below level 1 fewer and fewer do.
    #[test]
    fn no_solar_particle_hits_the_pictures_at_radio_level_0_and_fewer_below_level_1() {
        let noise = crate::radio::noise;
        for orbit in [false, true] {
            assert_eq!(particle_rate(30.0, orbit, noise(0.0)), 0.0);
            assert_eq!(particle_rate(200.0, orbit, noise(0.0)), 0.0);
            let (low, half, one, two) = (particle_rate(30.0, orbit, noise(0.2)), particle_rate(30.0, orbit, noise(0.5)), particle_rate(30.0, orbit, noise(1.0)), particle_rate(30.0, orbit, noise(2.0)));
            assert!(0.0 < low && low < 0.05 * one && (half - 0.25 * one).abs() < 1e-7 && two == one, "{} {} {} {}", low, half, one, two);
        }
        let mut rgb = vec![10u8; 64 * 48 * 3];
        particle_hits(&mut rgb, 64, 48, 3, particle_rate(200.0, true, noise(0.0)));
        assert!(rgb.iter().all(|&v| v == 10));
    }

    fn picture(w: usize, h: usize) -> Vec<u8> {
        let mut v = vec![0u8; w * h * 3];
        for y in 0..h {
            for x in 0..w {
                let i = (y * w + x) * 3;
                v[i] = (60 + x * 120 / w) as u8;
                v[i + 1] = (70 + y * 100 / h) as u8;
                v[i + 2] = 90;
            }
        }
        v
    }

    fn mean_abs_diff(a: &[u8], b: &[u8]) -> f64 {
        a.iter().zip(b).map(|(x, y)| (*x as f64 - *y as f64).abs()).sum::<f64>() / a.len() as f64
    }

    #[test]
    fn horizontal_smear_and_colour_bleed_stop_at_the_ends_of_each_row() {
        let (w, h) = (35, 8);
        let mut a = vec![0; w * h * 3];
        a[0] = 255;
        a[3 * w - 1] = 255;
        let mut b = a.clone();
        b[3 * w..].fill(255);
        let tv = Tv { quality: 0.75, frame: 2, t: 0.0, scanlines: false, noise: 0.0 };
        for img in [&mut a, &mut b] { apply(img, w, h, &tv); }
        assert_eq!(&a[..3 * w], &b[..3 * w]);
        assert!(a[0] > 150 && a[3] > 150 && a[6] < 30);
        assert!(a[3 * w - 1] > 170 && a[3 * w - 4] > 170 && a[3 * w - 7] < 55);
    }

    #[test]
    fn degradation_grows_as_the_link_gets_worse() {
        let (w, h) = (128, 96);
        let clean = picture(w, h);
        let mut last = -1.0;
        for q in [1.0f32, 0.8, 0.55, 0.3, 0.05] {
            let mut p = clean.clone();
            apply(&mut p, w, h, &Tv { quality: q, frame: 7, t: 3.3, scanlines: false, noise: 1.0 });
            let d = mean_abs_diff(&clean, &p);
            assert!(d > last, "quality {} gave {} after {}", q, d, last);
            last = d;
        }
        // a clean link still shows a little analogue grain but stays close to the original
        let mut p = clean.clone();
        apply(&mut p, w, h, &Tv { quality: 1.0, frame: 1, t: 0.0, scanlines: false, noise: 1.0 });
        assert!(mean_abs_diff(&clean, &p) < 12.0);
        assert!(mean_abs_diff(&clean, &p) > 0.3);
    }

    /// Below radio level 1 the grain and the hum of a clean link fade out with the level, and the same picture comes in
    /// every frame when there is none of them.
    #[test]
    fn the_grain_of_a_clean_link_fades_out_below_radio_level_1() {
        let (w, h) = (128, 96);
        let clean = picture(w, h);
        let run = |noise: f32, frame: u32| {
            let mut p = clean.clone();
            apply(&mut p, w, h, &Tv { quality: 1.0, frame, t: 2.0, scanlines: false, noise });
            p
        };
        let flicker = |noise: f32| mean_abs_diff(&run(noise, 1), &run(noise, 2));
        let (none, quarter, all) = (flicker(0.0), flicker(crate::radio::noise(0.5)), flicker(1.0));
        assert!(none == 0.0 && quarter > 0.0 && quarter < 0.5 * all, "{} {} {}", none, quarter, all);
    }

    #[test]
    fn frames_differ_so_the_noise_animates_and_the_result_is_reproducible() {
        let (w, h) = (64, 48);
        let clean = picture(w, h);
        let run = |frame: u32| {
            let mut p = clean.clone();
            apply(&mut p, w, h, &Tv { quality: 0.5, frame, t: 1.0, scanlines: true, noise: 1.0 });
            p
        };
        assert_eq!(run(5), run(5));
        assert_ne!(run(5), run(6));
    }

    #[test]
    fn scanlines_darken_odd_rows_and_static_is_noise() {
        let (w, h) = (64, 48);
        let flat = vec![200u8; w * h * 3];
        let mut p = flat.clone();
        apply(&mut p, w, h, &Tv { quality: 1.0, frame: 2, t: 0.0, scanlines: true, noise: 1.0 });
        let avg_row = |y: usize| (0..w).map(|x| p[(y * w + x) * 3 + 1] as f64).sum::<f64>() / w as f64;
        assert!(avg_row(21) < avg_row(20) - 15.0, "{} vs {}", avg_row(21), avg_row(20));
        let mut s = flat;
        static_screen(&mut s, w, h, 3, 1.0);
        let mean = s.iter().map(|v| *v as f64).sum::<f64>() / s.len() as f64;
        assert!(mean > 100.0 && mean < 155.0, "{}", mean);
        assert!(s.iter().any(|v| *v < 40) && s.iter().any(|v| *v > 215));
    }
}
