mod pool;
pub use pool::{stats, Stats};
pub(crate) use pool::{reserve, Cached, Hold, Work};

use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};

/// A gigabyte of the cap (binary, like the 32 GB budget of the conversions always was).
pub const GB: u64 = 1 << 30;
/// The cap when none is given.
pub const DEFAULT_GB: u64 = 32;
/// The least cap that is taken (a CTX tile is made with one encoder in about half of it).
pub const MIN_GB: u64 = 1;

static CAP: AtomicU64 = AtomicU64::new(DEFAULT_GB * GB);

static BACKGROUND: AtomicUsize = AtomicUsize::new(usize::MAX);

fn play_workers(cores: usize) -> usize {
    cores.saturating_sub((cores / 4).max(1)).max(1)
}

pub(crate) fn start_play() {
    let cores = std::thread::available_parallelism().map_or(4, |n| n.get());
    let requested = std::env::var("RAYON_NUM_THREADS").ok().and_then(|s| s.parse::<usize>().ok()).filter(|&n| n > 0);
    if requested.is_none() {
        let _ = rayon::ThreadPoolBuilder::new().num_threads(play_workers(cores)).build_global();
    }
    let render = rayon::current_num_threads().min(cores);
    BACKGROUND.store((render / 3).clamp(1, 4), Ordering::Relaxed);
}

pub(crate) fn background() -> usize {
    BACKGROUND.load(Ordering::Relaxed)
}

/// The cap, bytes.
pub fn bytes() -> u64 {
    CAP.load(Ordering::Relaxed)
}

/// How many times the default cap the cap is (1 at the default).
pub fn scale() -> f64 {
    bytes() as f64 / (DEFAULT_GB * GB) as f64
}

/// A size that is right for the default cap, in step with the cap that is set.
pub fn scaled(base: usize) -> usize {
    scaled_by(base, bytes())
}

fn scaled_by(base: usize, cap: u64) -> usize {
    if cap == DEFAULT_GB * GB {
        base
    } else {
        (base as f64 * cap as f64 / (DEFAULT_GB * GB) as f64) as usize
    }
}

/// The cap of a text in GB (a whole or a decimal number, at least 1), bytes.
pub fn parse_gb(text: &str) -> Result<u64, String> {
    match text.trim().parse::<f64>() {
        Ok(v) if v.is_finite() && v >= MIN_GB as f64 && v <= 1e6 => Ok((v * GB as f64) as u64),
        Ok(v) if v.is_finite() && v < MIN_GB as f64 => Err(format!("the memory cap must be at least {} GB, not {}", MIN_GB, text.trim())),
        _ => Err(format!("the memory cap is a number of GB (at least {}, default {}), not {:?}", MIN_GB, DEFAULT_GB, text)),
    }
}

/// Takes `--memory-cap N` (or `--memory-cap=N`) out of the arguments of any command, else uses $MARS_MEMORY_CAP, and sets
/// the cap; a value below 1 GB or that is not a number is an error.
pub fn take_option(args: &mut Vec<String>) -> Result<(), String> {
    let mut given = std::env::var("MARS_MEMORY_CAP").ok().filter(|v| !v.trim().is_empty()).map(|v| (v, "$MARS_MEMORY_CAP"));
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--memory-cap" {
            let v = args.get(i + 1).cloned().ok_or("--memory-cap needs a value (GB, default 32)")?;
            given = Some((v, "--memory-cap"));
            args.drain(i..i + 2);
        } else if let Some(v) = args[i].strip_prefix("--memory-cap=") {
            given = Some((v.to_string(), "--memory-cap"));
            args.remove(i);
        } else {
            i += 1;
        }
    }
    if let Some((v, from)) = given {
        let b = parse_gb(&v).map_err(|e| format!("{}: {}", from, e))?;
        CAP.store(b, Ordering::Relaxed);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_memory_cap_is_32_gb_by_default_and_the_caches_follow_a_larger_or_a_smaller_one() {
        assert_eq!(parse_gb("32").unwrap(), 32 << 30);
        assert_eq!(parse_gb(" 48.5 ").unwrap(), (48.5 * GB as f64) as u64);
        assert_eq!(parse_gb("8").unwrap(), 8 << 30);
        assert_eq!(parse_gb("1").unwrap(), 1 << 30);
        let low = parse_gb("0.5").unwrap_err();
        assert!(low.contains("at least 1 GB"), "{}", low);
        assert!(parse_gb("-3").is_err() && parse_gb("lots").is_err() && parse_gb("nan").is_err() && parse_gb("inf").is_err() && parse_gb("").is_err());
        // at the default every size is what it always was; twice the cap, twice the cache; a quarter, a quarter
        assert_eq!(scaled_by(160 << 20, 32 << 30), 160 << 20);
        assert_eq!(scaled_by(160 << 20, 64 << 30), 320 << 20);
        assert_eq!(scaled_by(96 << 20, 8 << 30), 24 << 20);
        // nothing in the tests sets the cap: it is the default here
        assert_eq!(bytes(), 32 << 30);
        assert_eq!(scale(), 1.0);
        assert_eq!(scaled(12345), 12345);
    }

    #[test]
    fn the_memory_cap_option_is_taken_out_of_the_arguments_of_any_command() {
        // only the parsing of the arguments: a value that would change the cap of the test run is never given here
        let mut args: Vec<String> = ["screenshot", "--memory-cap", "0.25", "--out", "x.png"].iter().map(|s| s.to_string()).collect();
        let e = take_option(&mut args).unwrap_err();
        assert!(e.starts_with("--memory-cap: the memory cap must be at least 1 GB"), "{}", e);
        let mut args: Vec<String> = ["play", "--memory-cap"].iter().map(|s| s.to_string()).collect();
        assert!(take_option(&mut args).is_err());
        let mut args: Vec<String> = ["play", "--memory-cap=32", "--new"].iter().map(|s| s.to_string()).collect();
        take_option(&mut args).unwrap();
        assert_eq!(args, ["play", "--new"]);
        assert_eq!(bytes(), 32 << 30);
    }
    #[test]
    fn play_leaves_room_for_the_display_and_decoders() {
        for cores in 2..=128 {
            let workers = play_workers(cores);
            assert!(workers >= 1 && workers < cores && workers >= cores / 2);
        }
        assert_eq!(play_workers(1), 1);
    }

}
