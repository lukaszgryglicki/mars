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

/// Degrades an RGB picture in place.
pub fn apply(rgb: &mut [u8], w: usize, h: usize, tv: &Tv) {
    if rgb.len() < w * h * 3 || w < 8 || h < 8 {
        return;
    }
    let bad = (1.0 - tv.quality).clamp(0.0, 1.0);
    let f = tv.frame;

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
        let bs = 16usize;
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
                    let avg = [(acc[0] / 256) as u8, (acc[1] / 256) as u8, (acc[2] / 256) as u8];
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

    let sigma = 0.012 + bad.powf(1.8) * 0.42;
    let snow_p = bad.powi(3) * 0.25;
    let jitter_p = bad * bad * 0.55;
    let shift_max = (bad * 7.0).max(0.0);
    let bleed = (bad * 3.2).round() as usize;
    let hum_amp = 0.02 + 0.13 * bad;
    let mut row = vec![0u8; w * 3];
    for y in 0..h {
        let yi = y as i64;
        // horizontal wobble plus occasional torn lines
        let wobble = (yi as f32 * 0.045 + tv.t * 2.7).sin() * bad * 2.5;
        let torn = if rnd(f, yi, 0, 0x7E4) < jitter_p { (rnd(f, yi, 1, 0x7E5) * 2.0 - 1.0) * shift_max } else { 0.0 };
        let shift = (wobble + torn).round() as i64;
        let src = &rgb[y * w * 3..(y + 1) * w * 3];
        let hum = 1.0 + hum_amp * ((y as f32 / h as f32) * std::f32::consts::TAU + tv.t * 1.9).sin();
        let line_gain = hum * if tv.scanlines && y % 2 == 1 { 0.84 } else { 1.0 };
        for x in 0..w {
            let xs = (x as i64 - shift).rem_euclid(w as i64) as usize;
            let vig = {
                let (nx, ny) = (x as f32 / w as f32 - 0.5, y as f32 / h as f32 - 0.5);
                1.0 - 0.38 * (nx * nx + ny * ny) * (1.0 + 0.8 * bad)
            };
            // dark pictures (the night sky) keep part of their detail: the grain is weaker where there is little light
            let dark = 0.5 + 0.5 * (src[xs * 3 + 1] as f32 / 64.0).min(1.0);
            let g = gauss3(f, x as i64, yi, 0x6A1) * sigma * 255.0 * dark;
            let snow = rnd(f, x as i64, yi, 0x5A0) < snow_p;
            for k in 0..3 {
                // colour bleed: red leaks to the right, blue to the left
                let xk = match k {
                    0 => xs.saturating_sub(bleed),
                    2 => (xs + bleed).min(w - 1),
                    _ => xs,
                };
                let mut v = src[xk * 3 + k] as f32;
                if bad > 0.15 {
                    // soft horizontal smear
                    let xn = (xk + 1).min(w - 1);
                    v = v * (1.0 - 0.45 * bad) + src[xn * 3 + k] as f32 * 0.45 * bad;
                }
                v = v * line_gain * vig + g * (0.8 + 0.2 * (k as f32));
                if snow {
                    v = 110.0 + rnd(f, x as i64, yi, 0x5A2) * 145.0;
                }
                row[x * 3 + k] = v.clamp(0.0, 255.0) as u8;
            }
        }
        rgb[y * w * 3..(y + 1) * w * 3].copy_from_slice(&row);
    }
}

/// The share of the pixels of a picture that solar particles hit (`particle_hits`) in a solar particle event of `mag` times
/// the cosmic rays at the surface: on an orbiter, above the air that shields the rover, `orbiter::SEP_ORBIT_OVER_GROUND`
/// times as many. Some specks a picture in the storm of September 2017, hundreds in the X12 flare of May 2024, and an
/// orbiter's camera snowed under then (Mars Odyssey's star camera was blinded for an hour).
pub fn particle_rate(mag: f64, orbit: bool) -> f32 {
    (2e-5 * mag.max(0.0) * if orbit { crate::orbiter::SEP_ORBIT_OVER_GROUND } else { 1.0 }) as f32
}

/// Solar particles hitting the sensor of the camera, as in the pictures of Curiosity's Navcam in May 2024: bright dots and
/// short streaks (the particles that cross the sensor at a slant), `rate` of the pixels, others in every frame.
pub fn particle_hits(rgb: &mut [u8], w: usize, h: usize, frame: u32, rate: f32) {
    if rate <= 0.0 || w == 0 || h == 0 || rgb.len() < w * h * 3 {
        return;
    }
    let total = (w * h) as f32 * rate.min(0.05);
    let n = total as usize + usize::from(rnd(frame, 0, 0, 0x9A70) < total.fract());
    for k in 0..n as i64 {
        let (x0, y0) = (rnd(frame, k, 1, 0x9A71) * w as f32, rnd(frame, k, 2, 0x9A71) * h as f32);
        let len = if rnd(frame, k, 3, 0x9A71) < 0.3 { 2 + (rnd(frame, k, 4, 0x9A71) * 6.0) as usize } else { 1 };
        let a = rnd(frame, k, 5, 0x9A71) * std::f32::consts::TAU;
        let v = (170.0 + 85.0 * rnd(frame, k, 6, 0x9A71)) as u8;
        for s in 0..len {
            let (x, y) = ((x0 + a.cos() * s as f32) as i64, (y0 + a.sin() * s as f32) as i64);
            if (0..w as i64).contains(&x) && (0..h as i64).contains(&y) {
                let i = (y as usize * w + x as usize) * 3;
                for c in &mut rgb[i..i + 3] {
                    *c = (*c).max(v);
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
            particle_hits(&mut rgb, w, h, frame, particle_rate(mag, orbit));
            let lit: Vec<usize> = (0..w * h).filter(|&i| rgb[i * 3] >= 170 && rgb[i * 3] == rgb[i * 3 + 2]).collect();
            lit
        };
        assert!(hits(0.0, false, 1).is_empty() && hits(0.0, true, 1).is_empty(), "a quiet Sun leaves the picture as it is");
        let (weak, x12, x12_orbit) = (hits(1.6, false, 1).len(), hits(30.0, false, 1).len(), hits(30.0, true, 1).len());
        assert!((2..40).contains(&weak), "September 2017 on the surface: {} specks", weak);
        assert!((100..600).contains(&x12), "May 2024 on the surface: {} specks", x12);
        assert!(x12_orbit > 20 * x12, "and on an orbiter: {} specks", x12_orbit);
        assert_ne!(hits(30.0, false, 1), hits(30.0, false, 2), "others in the next frame");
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
    fn degradation_grows_as_the_link_gets_worse() {
        let (w, h) = (128, 96);
        let clean = picture(w, h);
        let mut last = -1.0;
        for q in [1.0f32, 0.8, 0.55, 0.3, 0.05] {
            let mut p = clean.clone();
            apply(&mut p, w, h, &Tv { quality: q, frame: 7, t: 3.3, scanlines: false });
            let d = mean_abs_diff(&clean, &p);
            assert!(d > last, "quality {} gave {} after {}", q, d, last);
            last = d;
        }
        // a clean link still shows a little analogue grain but stays close to the original
        let mut p = clean.clone();
        apply(&mut p, w, h, &Tv { quality: 1.0, frame: 1, t: 0.0, scanlines: false });
        assert!(mean_abs_diff(&clean, &p) < 12.0);
        assert!(mean_abs_diff(&clean, &p) > 0.3);
    }

    #[test]
    fn frames_differ_so_the_noise_animates_and_the_result_is_reproducible() {
        let (w, h) = (64, 48);
        let clean = picture(w, h);
        let run = |frame: u32| {
            let mut p = clean.clone();
            apply(&mut p, w, h, &Tv { quality: 0.5, frame, t: 1.0, scanlines: true });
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
        apply(&mut p, w, h, &Tv { quality: 1.0, frame: 2, t: 0.0, scanlines: true });
        let avg_row = |y: usize| (0..w).map(|x| p[(y * w + x) * 3 + 1] as f64).sum::<f64>() / w as f64;
        assert!(avg_row(21) < avg_row(20) - 15.0, "{} vs {}", avg_row(21), avg_row(20));
        let mut s = flat;
        static_screen(&mut s, w, h, 3, 1.0);
        let mean = s.iter().map(|v| *v as f64).sum::<f64>() / s.len() as f64;
        assert!(mean > 100.0 && mean < 155.0, "{}", mean);
        assert!(s.iter().any(|v| *v < 40) && s.iter().any(|v| *v > 215));
    }
}
