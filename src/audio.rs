//! Procedural sound of the Martian surface heard through the rover's microphone: thin-air wind that grows with the
//! wind speed, dust and sand hissing across the diaphragm, the hum and crunch of the wheels, and the radio static
//! of a poor or lost link. Everything is synthesised; no sample files are needed.

use std::sync::{Arc, Mutex};

pub const RATE: u32 = 22_050;

#[derive(Clone, Copy, Debug)]
pub struct SoundParams {
    pub wind_ms: f32,
    pub pressure_pa: f32,
    pub dust_tau: f32,
    pub speed_ms: f32,
    /// 0 = bare rock under the wheels, 1 = loose sand.
    pub sand: f32,
    pub link_quality: f32,
    pub blackout: bool,
    pub volume: f32,
    pub muted: bool,
}

impl Default for SoundParams {
    fn default() -> Self {
        SoundParams { wind_ms: 3.0, pressure_pa: 610.0, dust_tau: 0.5, speed_ms: 0.0, sand: 0.3, link_quality: 1.0, blackout: false, volume: 0.6, muted: false }
    }
}

/// The sound generator. Mono; the audio callback copies it to both channels.
pub struct Synth {
    rng: u32,
    t: f64,
    wind: [f32; 4],
    dust: [f32; 2],
    hum_phase: f32,
    click: f32,
    click_lp: f32,
    hiss: [f32; 2],
    pop: f32,
    gust: f32,
    level_wind: f32,
    level_speed: f32,
}

impl Synth {
    pub fn new(seed: u32) -> Synth {
        Synth { rng: seed | 1, t: 0.0, wind: [0.0; 4], dust: [0.0; 2], hum_phase: 0.0, click: 0.0, click_lp: 0.0, hiss: [0.0; 2], pop: 0.0, gust: 0.0, level_wind: 3.0, level_speed: 0.0 }
    }

    #[inline]
    fn noise(&mut self) -> f32 {
        // xorshift32 -> -1..1
        let mut x = self.rng;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.rng = x;
        (x as f32 / u32::MAX as f32) * 2.0 - 1.0
    }

    /// Fills `out` (mono, -1..1) for the given conditions.
    pub fn fill(&mut self, p: &SoundParams, out: &mut [f32]) {
        if p.muted || p.volume <= 0.0 {
            out.fill(0.0);
            return;
        }
        let dt = 1.0 / RATE as f64;
        // the air is thin: a tenth of Earth's pressure carries much less sound
        let thin = (p.pressure_pa.max(1.0) / 610.0).sqrt().clamp(0.25, 1.5);
        let tau = p.dust_tau.clamp(0.0, 8.0);
        let (q, bad) = (p.link_quality.clamp(0.0, 1.0), 1.0 - p.link_quality.clamp(0.0, 1.0));
        for o in out.iter_mut() {
            // smooth the control values so that changes do not click
            self.level_wind += (p.wind_ms - self.level_wind) * 0.0002;
            self.level_speed += (p.speed_ms - self.level_speed) * 0.0004;
            let w = self.level_wind.clamp(0.0, 40.0);
            self.t += dt;
            let tt = self.t as f32;
            // gusts: slow incommensurate swells plus a random walk
            self.gust += (self.noise() * 0.02 - self.gust * 0.0005).clamp(-0.05, 0.05);
            self.gust = self.gust.clamp(-1.0, 1.0);
            let swell = 0.65 + 0.2 * (tt * 0.31).sin() + 0.12 * (tt * 0.83 + 1.3).sin() + 0.25 * self.gust;

            // wind: low rumble, two cascaded one-pole low-passes; the cutoff rises with the speed
            let fc = (60.0 + 22.0 * w) / RATE as f32;
            let a = (std::f32::consts::TAU * fc).min(0.9);
            let n = self.noise();
            self.wind[0] += a * (n - self.wind[0]);
            self.wind[1] += a * (self.wind[0] - self.wind[1]);
            self.wind[2] += a * 0.5 * (self.wind[1] - self.wind[2]);
            let wind_amp = (0.03 + 0.55 * (w / 25.0).powf(1.3)) * swell * thin * 5.5;
            let wind = self.wind[2] * wind_amp * 3.0 + self.wind[1] * wind_amp * 0.8;

            // dust and sand grains tick against the microphone: gated high-passed noise
            let grain = (w / 22.0).powi(2) * (0.25 + 0.2 * tau.min(4.0)) * swell;
            let n2 = self.noise();
            self.dust[0] += 0.25 * (n2 - self.dust[0]);
            let hp = n2 - self.dust[0];
            let gate = if self.noise() > 1.0 - 2.0 * grain.clamp(0.0, 0.9) * 0.6 { 1.0 } else { 0.0 };
            let dust = hp * gate * 0.5 * thin;

            // wheels: motor hum following the speed, and crunching clicks on the ground
            let v = self.level_speed;
            let hum_f = 38.0 + 9.0 * v;
            self.hum_phase = (self.hum_phase + hum_f / RATE as f32).fract();
            let hum_amp = (v / 7.0).clamp(0.0, 1.0) * 0.18 * thin.max(0.6);
            let ph = std::f32::consts::TAU * self.hum_phase;
            let hum = hum_amp * (ph.sin() + 0.5 * (2.0 * ph).sin() + 0.25 * (3.0 * ph + 0.7).sin());
            let rate = 4.0 * v + 0.5;
            if v > 0.05 && self.noise() * 0.5 + 0.5 < rate / RATE as f32 {
                self.click = 0.5 + 0.5 * self.noise().abs();
            }
            self.click *= 0.9985 - 0.002 * (1.0 - p.sand);
            let crisp = self.noise() * self.click;
            self.click_lp += (0.5 - 0.35 * p.sand) * (crisp - self.click_lp);
            let crunch = self.click_lp * (v / 6.0).clamp(0.0, 1.0) * 0.55;

            // radio: static grows as the link degrades; a lost link is loud, continuous noise
            let hn = self.noise();
            self.hiss[0] += 0.6 * (hn - self.hiss[0]);
            let white = hn - 0.5 * self.hiss[0];
            let mut radio = 0.0;
            if p.blackout {
                radio = white * 0.28;
            } else if bad > 0.12 {
                let level = bad.powf(1.5) * 0.22;
                self.pop = if self.noise() > 0.9993 - bad * 0.002 { 1.0 } else { self.pop * 0.995 };
                radio = white * level * (0.7 + 0.3 * (tt * 7.0).sin()) + self.pop * self.noise() * bad * 0.35;
            }
            let air = if p.blackout { 0.0 } else { 1.0 };
            let s = (wind + dust + hum * 0.8 + crunch) * air * (0.4 + 0.6 * q) + radio;
            *o = (s * p.volume * 1.2).tanh();
        }
    }
}

/// Shared with the audio device thread.
pub type Shared = Arc<Mutex<SoundParams>>;

pub fn shared() -> Shared {
    Arc::new(Mutex::new(SoundParams::default()))
}

pub struct Device {
    pub params: Shared,
    pub synth: Synth,
}

impl sdl2::audio::AudioCallback for Device {
    type Channel = f32;
    fn callback(&mut self, out: &mut [f32]) {
        let p = self.params.lock().map(|p| *p).unwrap_or_default();
        let frames = out.len() / 2;
        let mut mono = vec![0.0f32; frames];
        self.synth.fill(&p, &mut mono);
        for (i, m) in mono.iter().enumerate() {
            out[2 * i] = *m;
            out[2 * i + 1] = *m;
        }
    }
}

/// Opens the audio device; `None` when there is no sound hardware (the game then runs silently).
pub fn open(audio: &sdl2::AudioSubsystem, params: Shared) -> Option<sdl2::audio::AudioDevice<Device>> {
    let spec = sdl2::audio::AudioSpecDesired { freq: Some(RATE as i32), channels: Some(2), samples: Some(1024) };
    let dev = audio.open_playback(None, &spec, |_| Device { params, synth: Synth::new(0x5EED_1234) }).ok()?;
    dev.resume();
    Some(dev)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rms(p: &SoundParams, secs: f32) -> f32 {
        let mut s = Synth::new(42);
        let mut warm = vec![0.0; RATE as usize];
        s.fill(p, &mut warm);
        let mut buf = vec![0.0; (RATE as f32 * secs) as usize];
        s.fill(p, &mut buf);
        assert!(buf.iter().all(|v| v.is_finite() && v.abs() <= 1.0), "samples stay in range");
        (buf.iter().map(|v| v * v).sum::<f32>() / buf.len() as f32).sqrt()
    }

    #[test]
    fn wind_speed_and_air_pressure_set_the_loudness() {
        let base = SoundParams { wind_ms: 2.0, ..Default::default() };
        let calm = rms(&base, 2.0);
        let gale = rms(&SoundParams { wind_ms: 25.0, ..base }, 2.0);
        assert!(gale > calm * 2.0, "calm {} gale {}", calm, gale);
        let thin_air = rms(&SoundParams { wind_ms: 25.0, pressure_pa: 150.0, ..base }, 2.0);
        assert!(thin_air < gale, "less air, less sound: {} vs {}", thin_air, gale);
        assert!(calm > 0.001, "never completely silent: {}", calm);
    }

    #[test]
    fn wheels_static_and_blackout_are_audible_and_mute_is_silent() {
        let base = SoundParams { wind_ms: 1.0, ..Default::default() };
        let parked = rms(&base, 2.0);
        let driving = rms(&SoundParams { speed_ms: 6.0, ..base }, 2.0);
        assert!(driving > parked * 1.5, "driving {} parked {}", driving, parked);
        let noisy_link = rms(&SoundParams { link_quality: 0.1, ..base }, 2.0);
        assert!(noisy_link > parked, "a poor link crackles: {} vs {}", noisy_link, parked);
        let black = rms(&SoundParams { blackout: true, ..base }, 2.0);
        assert!(black > 0.05, "blackout is full of static: {}", black);
        let mut s = Synth::new(1);
        let mut b = vec![1.0; 1000];
        s.fill(&SoundParams { muted: true, ..base }, &mut b);
        assert!(b.iter().all(|v| *v == 0.0));
        let loud = rms(&SoundParams { volume: 1.0, ..base }, 1.0);
        let soft = rms(&SoundParams { volume: 0.2, ..base }, 1.0);
        assert!(loud > soft * 2.0);
    }

    #[test]
    fn the_wheels_crunch_about_four_times_per_metre_per_second() {
        let clicks = |speed_ms: f32| {
            let mut s = Synth::new(5);
            let p = SoundParams { speed_ms, ..Default::default() };
            let mut one = [0.0f32; 1];
            for _ in 0..RATE {
                s.fill(&p, &mut one);
            }
            let (mut last, mut n) = (0.0f32, 0);
            for _ in 0..10 * RATE {
                s.fill(&p, &mut one);
                if s.click > last + 0.2 {
                    n += 1;
                }
                last = s.click;
            }
            n
        };
        assert_eq!(clicks(0.0), 0, "parked wheels are silent");
        let n = clicks(4.0);
        assert!((100..260).contains(&n), "{} clicks in 10 s at 4 m/s", n);
    }

    #[test]
    fn the_same_seed_gives_the_same_sound() {
        let p = SoundParams { wind_ms: 9.0, speed_ms: 3.0, ..Default::default() };
        let (mut a, mut b) = (Synth::new(7), Synth::new(7));
        let (mut x, mut y) = (vec![0.0; 4000], vec![0.0; 4000]);
        a.fill(&p, &mut x);
        b.fill(&p, &mut y);
        assert_eq!(x, y);
    }
}
