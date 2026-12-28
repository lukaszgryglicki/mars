//! Offline Mars rover operator game.

// Drawing and generator code passes many plain numbers around; wrapping them in structs would only add noise.
#![allow(clippy::too_many_arguments, clippy::type_complexity, clippy::manual_is_multiple_of, clippy::chunks_exact_to_as_chunks)]

pub mod app;
pub mod astro;
pub mod audio;
pub mod autocam;
pub mod bodies;
pub mod chaos;
pub mod charts;
pub mod cli;
pub mod clock;
pub mod comms;
pub mod convert;
pub mod ctx;
mod detail;
pub mod dev;
pub mod entry;
pub mod env;
pub mod font_data;
pub mod fx;
pub mod game;
pub mod geo;
pub mod globe;
pub mod gl;
pub mod gfx;
pub mod gravity;
pub mod ground;
pub mod healpix;
pub mod jxl;
pub mod mappage;
pub mod mapview;
pub mod memcap;
pub mod mid;
pub mod mosaic;
pub mod objects;
pub mod orbiter;
pub mod orbview;
pub mod overview;
pub mod pages;
pub mod panels;
pub mod polar;
pub mod prefs;
pub mod radio;
pub mod rayobj;
pub mod readiness;
pub mod recover;
pub mod region;
pub mod rover;
pub mod render;
pub mod runner;
pub mod save;
pub mod screens;
pub mod session;
pub mod setup;
pub mod sim;
pub mod skymaps;
pub mod sky;
pub mod spk;
pub mod stars;
pub mod telemetry;
pub mod terrain;
pub mod tiff;
pub mod ui;
pub mod units;
mod transfers;
pub mod util;
pub mod world;

/// The data directory of a data command: `--data DIR` (removed from `args`), else $MARS_DATA, else ./data.
fn take_data_option(args: &mut Vec<String>) -> Result<String, String> {
    let mut data = std::env::var("MARS_DATA").unwrap_or_else(|_| "data".to_string());
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--data" {
            data = args.get(i + 1).cloned().ok_or("--data needs a value")?;
            args.drain(i..i + 2);
        } else if let Some(v) = args[i].strip_prefix("--data=") {
            data = v.to_string();
            args.remove(i);
        } else {
            i += 1;
        }
    }
    Ok(data)
}

pub fn run_cli() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    if args.iter().skip(1).any(|a| a == "--help" || a == "-h") {
        print!("{}", cli::USAGE);
        return;
    }
    if let Err(e) = memcap::take_option(&mut args) {
        eprintln!("{}", e);
        std::process::exit(2);
    }
    let mut data = std::env::var("MARS_DATA").unwrap_or_else(|_| "data".to_string());
    if matches!(args.first().map(|s| s.as_str()), Some("prepare-sky" | "ctx-import" | "ctx-fetch" | "prepare-overview" | "check-data" | "convert-data" | "sky-fetch" | "terrain-map" | "render-test")) {
        match take_data_option(&mut args) {
            Ok(d) => data = d,
            Err(e) => {
                eprintln!("{}", e);
                std::process::exit(1);
            }
        }
    }
    if args.len() == 1 && matches!(args[0].as_str(), "ctx-import" | "ctx-fetch") {
        eprintln!("{} needs at least one operand\n\n{}", args[0], cli::USAGE);
        std::process::exit(2);
    }
    let mut failed = false;
    match args.first().map(|s| s.as_str()) {
        Some("prepare-sky") => match stars::Sky::open(std::path::Path::new(&data)) {
            Ok(sky) => println!("sky ready: {} stars, milky way {}", sky.catalog.stars.len(), sky.milkyway.is_some()),
            Err(e) => {
                eprintln!("prepare-sky failed: {}", e);
                std::process::exit(1);
            }
        },
        Some("ctx-import") => {
            let store = ctx::CtxStore::new(std::path::Path::new(&data));
            for zip in &args[1..] {
                let Some(tile) = ctx::TileId::parse(zip) else {
                    eprintln!("not a CTX tile zip name: {}", zip);
                    failed = true;
                    continue;
                };
                if store.is_ready(tile) {
                    println!("{} already imported", tile.name());
                    continue;
                }
                let progress = ctx::Progress::new();
                let t0 = std::time::Instant::now();
                match store.import_zip(tile, std::path::Path::new(zip), &progress) {
                    Ok(()) => println!("{} imported in {:.0} s", tile.name(), t0.elapsed().as_secs_f64()),
                    Err(e) => {
                        eprintln!("{} failed: {}", tile.name(), e);
                        failed = true;
                    }
                }
            }
        }
        Some("ctx-fetch") => {
            let store = std::sync::Arc::new(ctx::CtxStore::new(std::path::Path::new(&data)));
            store.clean_work();
            let repair = args[1..].iter().any(|a| a == "--repair");
            let mut tiles = if repair { readiness::installed_tiles(std::path::Path::new(&data)) } else { Vec::new() };
            for a in &args[1..] {
                if a == "--repair" {
                    continue;
                }
                if a == "presets" || a == "all-places" {
                    for t in setup::tiles_of_places(if a == "presets" { setup::CORE_PLACES } else { setup::PRESETS.len() }) {
                        if !tiles.contains(&t) {
                            tiles.push(t);
                        }
                    }
                } else if let Some(t) = ctx::TileId::parse(a) {
                    if !tiles.contains(&t) {
                        tiles.push(t);
                    }
                } else {
                    eprintln!("not a tile name: {} (use a name like E136_N-08, or the word presets or all-places)", a);
                    failed = true;
                }
            }
            let threads = rayon::current_num_threads().clamp(1, 8);
            for (i, &t) in tiles.iter().enumerate() {
                if repair && store.tile_dir(t).exists() {
                    println!("verifying every chunk of {} ({} of {})", t.name(), i + 1, tiles.len());
                    if let Err(e) = store.verify_or_repair(t, &t.url(), threads) {
                        eprintln!("{}: repair failed: {}", t.name(), e);
                        failed = true;
                    }
                    continue;
                }
                if store.is_ready(t) {
                    println!("{} ready", t.name());
                    continue;
                }
                let progress = store.ensure(t);
                let t0 = std::time::Instant::now();
                let mut last_print = -100.0;
                while !progress.is_finished() {
                    let el = t0.elapsed().as_secs_f64();
                    if el - last_print >= 20.0 {
                        println!("{} {}", t.name(), progress.label());
                        last_print = el;
                    }
                    std::thread::sleep(std::time::Duration::from_millis(500));
                }
                println!("{}: {} after {:.0} s", t.name(), progress.label(), t0.elapsed().as_secs_f64());
                if !store.is_ready(t) {
                    failed = true;
                } else if repair {
                    if let Err(e) = ctx::verify_tile(&store.tile_dir(t), threads) {
                        eprintln!("{}: verification failed: {}", t.name(), e);
                        failed = true;
                    }
                }
            }
            // every tile here that has no quarter-size copy (one made before the copies were) gets it, from its own chunks
            let mut old: Vec<ctx::TileId> = std::fs::read_dir(std::path::Path::new(&data).join("ctx")).into_iter().flatten().flatten().filter_map(|e| ctx::TileId::parse(&e.file_name().to_string_lossy())).filter(|t| store.is_ready(*t) && !store.has_quarter(*t)).collect();
            old.sort_by_key(|t| t.name());
            old.dedup();
            for (i, t) in old.iter().filter(|_| !repair).enumerate() {
                let t0 = std::time::Instant::now();
                match store.add_quarter(*t, &ctx::Progress::new()) {
                    Ok(true) => println!("{}: quarter-size copy (20 m) made from the tile in {:.0} s ({} of {})", t.name(), t0.elapsed().as_secs_f64(), i + 1, old.len()),
                    Ok(false) => {}
                    Err(e) => {
                        eprintln!("{}: the quarter-size copy could not be made: {}", t.name(), e);
                        failed = true;
                    }
                }
            }
        }
        Some("prepare-overview") => {
            let rebuild = args[1..].iter().any(|a| a == "--rebuild");
            let verify = args[1..].iter().any(|a| a == "--verify");
            if let Some(other) = args[1..].iter().find(|a| *a != "--rebuild" && *a != "--verify") {
                eprintln!("prepare-overview: unknown option {}\n\n{}", other, cli::USAGE);
                std::process::exit(2);
            }
            let assets = match session::Assets::open(std::path::Path::new(&data)) {
                Ok(a) => std::sync::Arc::new(a),
                Err(e) => {
                    eprintln!("prepare-overview failed: {}", e);
                    std::process::exit(1);
                }
            };
            let t0 = std::time::Instant::now();
            if rebuild {
                assets.rebuild_overview();
            } else {
                assets.start_overview();
            }
            let mut last = String::new();
            loop {
                match assets.overview_status() {
                    None => {
                        match assets.overview_origin() {
                            Some(overview::Origin::Kept(why)) => {
                                eprintln!("prepare-overview failed: {}; the cache of an earlier run is kept, it is out of date", why);
                                std::process::exit(1);
                            }
                            Some(overview::Origin::Cached) => println!("global map is current: the cache was made from the rasters that are here (--rebuild makes it again)"),
                            _ => println!("global map ready in {:.0} s", t0.elapsed().as_secs_f64()),
                        }
                        break;
                    }
                    Some(s) if s.contains("unavailable") => {
                        eprintln!("prepare-overview failed: {}", s);
                        std::process::exit(1);
                    }
                    Some(s) => {
                        if s != last {
                            println!("{}", s);
                            last = s;
                        }
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(500));
            }
            // the pyramid between the global map and the rasters follows it
            assets.start_mid();
            let (t0, mut said) = (std::time::Instant::now(), -100.0);
            loop {
                match assets.mid_status() {
                    None => {
                        match assets.mid_origin() {
                            Some(overview::Origin::Kept(why)) => {
                                eprintln!("prepare-overview failed: {}; the pyramid of an earlier run is kept, it is out of date", why);
                                std::process::exit(1);
                            }
                            Some(overview::Origin::Cached) => println!("global map pyramid is current: it was made from the rasters that are here (--rebuild makes it again)"),
                            _ => println!("global map pyramid ready in {:.0} s", t0.elapsed().as_secs_f64()),
                        }
                        if verify {
                            println!("verifying every layer of the global map pyramid");
                            if !assets.mid().is_some_and(|m| m.verify()) {
                                let path = mid::path(std::path::Path::new(&data));
                                let progress = std::sync::atomic::AtomicU32::new(0);
                                if !mid::prepare(&assets.geo, &path, true, &progress).is_ok_and(|(m, _)| m.verify()) {
                                    eprintln!("prepare-overview: could not repair the global map pyramid");
                                    std::process::exit(1);
                                }
                            }
                        }
                        break;
                    }
                    Some(s) if s.contains("unavailable") => {
                        eprintln!("prepare-overview failed: {}", s);
                        std::process::exit(1);
                    }
                    Some(s) => {
                        let now = t0.elapsed().as_secs_f64();
                        if now - said >= 20.0 {
                            println!("{}", s);
                            said = now;
                        }
                    }
                }
                std::thread::sleep(std::time::Duration::from_millis(500));
            }
        }
        Some("check-data") => {
            let all = args[1..].iter().any(|a| a == "--all");
            let verify = args[1..].iter().any(|a| a == "--verify");
            if let Some(other) = args[1..].iter().find(|a| *a != "--all" && *a != "--verify") {
                eprintln!("check-data: unknown option {}\n\n{}", other, cli::USAGE);
                std::process::exit(2);
            }
            let report = readiness::check(std::path::Path::new(&data), &jxl::find_tool);
            print!("{}", report.text);
            let bad = if verify { readiness::verify_tiles(std::path::Path::new(&data)) } else { 0 };
            if !report.can_start || (all && !report.complete) || bad > 0 {
                std::process::exit(1);
            }
        }
        Some("convert-data") => std::process::exit(convert::command(&args[1..], std::path::Path::new(&data))),
        Some("sky-fetch") => std::process::exit(skymaps::command(&args[1..], std::path::Path::new(&data))),
        Some("terrain-map") => dev::terrain_map(&args[1..], std::path::Path::new(&data)),
        Some("render-test") => dev::render_test(&args[1..], std::path::Path::new(&data)),
        _ => std::process::exit(cli::main(&args)),
    }
    if failed {
        std::process::exit(1);
    }
}
