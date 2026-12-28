//! Command line: the game itself, a headless screenshot tool, a self test that walks through the main screens, and
//! the data tools.

use crate::app::{App, Screen};
use crate::clock;
use crate::game::{Page, RESOLUTIONS};
use crate::mapview::Layer;
use crate::prefs::{QUALITY_NAMES, WINDOW_SIZES};
use crate::render::CamMode;
use crate::rover::{SLOPE_MAX_DEG, SLOPE_MIN_DEG};
use crate::runner::{self, Options};
use crate::screens::SaveMode;
use crate::session::{self, Assets, Request};
use crate::ui::{Ev, Key, Mods};
use std::collections::HashMap;
use std::path::PathBuf;
use std::str::FromStr;
use std::sync::Arc;

pub const USAGE: &str = "\
marsrover: an offline Mars rover operator game (real maps, real light-time delays, real planetary geometry)

USAGE
  marsrover [play] [options]       play the game (the default)
  marsrover screenshot --out FILE  render one screen without a window and save it as a PNG
  marsrover selftest [--out DIR]   walk through the main screens and a blackout, check them and time them
  marsrover ctx-fetch TILE...|presets|all-places [--repair]
                                   download 5 m CTX tiles now (E136_N-08 ...) instead of on demand; presets: the tiles of
                                   the first 14 places of the New game list, all-places: those of every place of it
  marsrover ctx-import ZIP...      import tile zips that were downloaded by hand
  marsrover prepare-overview [--rebuild] [--verify]
                                   build the global map cache and its pyramid (the whole planet at 412 m to 3.3 km a
                                   pixel, some minutes) now; they are also built when needed (missing, or made from other
                                   rasters than are here now); --rebuild makes them again even when they look current
  marsrover prepare-sky            build the star cache
  marsrover convert-data [--list] [--keep-source] [--budget-gb N] [--jobs N] [PATTERN...]
                                   store the raster images of the data folder as JPEG XL (pictures lossy, measurements
                                   lossless, big ones in 2x2 tiles within the memory cap, default 32 GB; --budget-gb is
                                   the --memory-cap of this command), prove each set good, and only then delete the
                                   original; --list says what would be done
  marsrover sky-fetch [--list] [--jobs N] [--verify | --repair]
                                   --verify decodes installed survey tiles including finer orders, --repair fetches missing or damaged tiles
                                   download the coarse maps of the infrared, ultraviolet, thermal and radio sky (2MASS,
                                   GALEX, WISE W3, Haslam 408 MHz, NVSS, SUMSS; about 20,600 tiles) now; their detailed
                                   maps and those of the visible sky (DSS2, Pan-STARRS) come when a view needs them
  marsrover check-data [--all] [--verify]
                                   say which data files and tools are there, what the game does without the missing ones and
                                   how much is still to download; exit status 1 when the game cannot start (--all: when
                                   anything at all is missing: every map that bodies.json names, every sky survey tile that
                                   comes with the data ...); --verify also decodes every chunk of every 5 m tile on this
                                   computer and says which are damaged (exit status 1 then); it decodes nothing else
  marsrover saves [--delete-all]   list the saved games of the saves folder (the autosave of every game, slots 1 to 20);
                                   --delete-all deletes them all (the preferences stay)
  marsrover help

PLAY OPTIONS
  --random-level X   randomness of new games, 0 (deterministic) to 2, default 1 (any value, e.g. 0.755)
  --radio-level X    radio level of new games, 0 (an ideal link: no loss of quality, no picture effects) to 2 (a rescue mode),
                     default 1 (any value, e.g. 0.5); the new game form starts with it and a saved game keeps its own
  --max-slope DEG    the steepest slope the rover climbs on loose sand, 4 (a hard game) to 60 degrees, default 14; other
                     ground is better or worse in step with it; chosen once for a game (a saved game keeps it)
  --camera-elevation M
                     how high the camera mast lifts the rover's cameras at the start of a new game, 0 (on the rover,
                     default) to 150 metres; in the game the Commands page (M) sends the mast up or down like any other
                     command, at 0.15 m/s
  --allow-params-edit
                     let the settings (F8) change the random level of the game, the radio level and the max slope while
                     playing; off by default (all three are locked) and fixed for the run: nothing in the game turns it on
                     or off
  --seed N           seed of the random choices (a number repeats a game)
  --lon L --lat L    start place: 137.4417 / 137d26m30sE, -4.5895 / 4d35m22sS, or the word random
  --date D           start moment, UTC \"YYYY-MM-DD HH:MI:SS\" (1970-01-01 .. now), or random or best
  --new              skip the menu and start the game with these values
  --fullscreen       full screen (F11 or the settings switch it while playing)
  --size WxH         window: 400x300, 512x384, 640x480, 800x600 (default), 1024x768, 1600x1200 or 2048x1536; remembered
  --resolution R     camera picture: auto, low 320x168, medium 480x252, high 640x336, 800x420, 1024x538, 1280x672,
                     1536x806, 1600x840 or 2048x1075; remembered
  --software         no OpenGL: copy the picture to the window
  --no-sound         silent: never open the sound system (no sound card needed)
  --autosave N       autosave the game every N minutes of play, in the background while it goes on: 0 (none, default) or
                     10 and more; the new game form starts with it (its AUTOSAVE field). The game is saved when the
                     program ends either way
  --frames N         leave after N frames        --screenshot FILE   save the last frame as PNG
  --data DIR         data directory (default $MARS_DATA or ./data)
  --saves DIR        saved games and preferences (default $MARS_SAVES or ./saves)
  --memory-cap GB    the most memory the data conversions and the caches of the game may use, in GB (at least 1; default
                     $MARS_MEMORY_CAP or 32): more lets the caches keep more decoded data and the conversions run more
                     parts at once, less makes the conversions cut big rasters into more, smaller parts

SCREENSHOT OPTIONS (besides the place options above)
  --screen game|menu|setup|help   default game          --overlay pause|help|saves
  --page 1..8        console page (F1..F8)              --advance SECONDS   let the game run first (0..604800)
  --mode 1..11       camera: visible night near-IR thermal UV radar lidar multispectrum thermal-triple 3D-elevation 3D-slope
  --vehicle rover|lmo|mpo         look through the rover (default) or a relay orbiter (straight down at first)
  --az DEG --el DEG --fov DEG      camera direction (el up to 90 = the zenith, down to -45, -90 from orbit), field of view 1 second
                                   (0.0002778) .. 180 degrees: a number of degrees, or deg min sec as in 36s, 0:0:36 or 1m30s
  --labels           name the Sun, moons, planets and the relay orbiters in the picture
  --map-layer 1..5   colour, IR day, IR night, elevation, slope        --map-zoom 0..11   --map-km KM (0.03 .. 4000, 0 = planet)
  --chart N          selected reading on the charts page               --chart-window 1..7
  --size WxH         drawn at the pixels of a window of that size      --resolution R   camera picture (as for play)
  (--data DIR also works for ctx-fetch, ctx-import, prepare-overview, prepare-sky, convert-data, sky-fetch and check-data;
   --memory-cap GB works for every command)
";

struct Flags {
    values: HashMap<String, String>,
    switches: Vec<String>,
}

impl Flags {
    fn parse(args: &[String], valued: &[&str], switches: &[&str]) -> Result<Flags, String> {
        let mut f = Flags { values: HashMap::new(), switches: Vec::new() };
        let mut i = 0;
        while i < args.len() {
            let Some(name) = args[i].strip_prefix("--") else {
                return Err(format!("unexpected argument {:?}\n\n{}", args[i], USAGE));
            };
            let (name, inline) = match name.split_once('=') {
                Some((n, v)) => (n, Some(v.to_string())),
                None => (name, None),
            };
            if switches.contains(&name) {
                if inline.is_some() {
                    return Err(format!("--{} takes no value", name));
                }
                f.switches.push(name.to_string());
            } else if valued.contains(&name) {
                let v = match inline {
                    Some(v) => v,
                    None => {
                        i += 1;
                        args.get(i).cloned().ok_or_else(|| format!("--{} needs a value", name))?
                    }
                };
                f.values.insert(name.to_string(), v);
            } else {
                return Err(format!("unknown option --{}\n\n{}", name, USAGE));
            }
            i += 1;
        }
        Ok(f)
    }

    fn get(&self, k: &str) -> Option<&str> {
        self.values.get(k).map(|s| s.as_str())
    }

    fn has(&self, k: &str) -> bool {
        self.switches.iter().any(|s| s == k)
    }

    fn num<T: FromStr>(&self, k: &str) -> Result<Option<T>, String> {
        match self.get(k) {
            None => Ok(None),
            Some(v) => v.trim().parse::<T>().map(Some).map_err(|_| format!("--{}: {:?} is not a valid number", k, v)),
        }
    }

    fn level(&self) -> Result<Option<f32>, String> {
        match self.num::<f32>("random-level")? {
            Some(l) if !(0.0..=crate::chaos::MAX_LEVEL).contains(&l) => Err(format!("--random-level must be between 0 and {}", crate::chaos::MAX_LEVEL)),
            other => Ok(other),
        }
    }

    fn radio_level(&self) -> Result<Option<f32>, String> {
        match self.num::<f32>("radio-level")? {
            Some(l) if !(0.0..=crate::radio::MAX_LEVEL).contains(&l) => Err(format!("--radio-level must be between 0 and {}", crate::radio::MAX_LEVEL)),
            other => Ok(other),
        }
    }

    fn camera_elevation(&self) -> Result<Option<f64>, String> {
        match self.num::<f64>("camera-elevation")? {
            Some(m) if !(0.0..=crate::sim::MAST_MAX_M).contains(&m) => Err(format!("--camera-elevation must be between 0 and {} metres", crate::sim::MAST_MAX_M)),
            other => Ok(other),
        }
    }

    fn max_slope(&self) -> Result<Option<f64>, String> {
        match self.num::<f64>("max-slope")? {
            Some(s) if !(SLOPE_MIN_DEG..=SLOPE_MAX_DEG).contains(&s) => Err(format!("--max-slope must be between {} and {} degrees", SLOPE_MIN_DEG, SLOPE_MAX_DEG)),
            other => Ok(other),
        }
    }
}

const COMMON: [&str; 10] = ["data", "saves", "random-level", "radio-level", "max-slope", "camera-elevation", "seed", "lon", "lat", "date"];

fn dirs(f: &Flags) -> (PathBuf, PathBuf) {
    let data = f.get("data").map(String::from).or_else(|| std::env::var("MARS_DATA").ok()).unwrap_or_else(|| "data".to_string());
    let saves = f.get("saves").map(String::from).or_else(|| std::env::var("MARS_SAVES").ok()).unwrap_or_else(|| "saves".to_string());
    (PathBuf::from(data), PathBuf::from(saves))
}

/// Runs a command; returns the process exit code.
pub fn main(args: &[String]) -> i32 {
    let result = match args.first().map(|s| s.as_str()) {
        None => play(&[]),
        Some("play") => play(&args[1..]),
        Some("screenshot") => screenshot(&args[1..]),
        Some("selftest") => selftest(&args[1..]),
        Some("saves") => saves(&args[1..]),
        Some("help") | Some("--help") | Some("-h") => {
            print!("{}", USAGE);
            Ok(())
        }
        Some(a) if a.starts_with("--") => play(args),
        Some(other) => Err(format!("unknown command {:?}\n\n{}", other, USAGE)),
    };
    match result {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("{}", e);
            1
        }
    }
}

fn play(args: &[String]) -> Result<(), String> {
    runner::play(play_options(args)?)
}

/// `marsrover saves`: lists the saved games of the saves folder, or deletes them all (`--delete-all`; the preferences stay).
fn saves(args: &[String]) -> Result<(), String> {
    let f = Flags::parse(args, &["saves"], &["delete-all"])?;
    let (_, root) = dirs(&f);
    let slots = crate::save::list_slots(&root);
    if f.has("delete-all") {
        for s in &slots {
            crate::save::delete_slot(&root, s.slot)?;
        }
        // a cleanup: the folders of the slots that hold nothing but their lock go too
        for e in std::fs::read_dir(&root).into_iter().flatten().flatten() {
            let slot = e.file_name().to_string_lossy().strip_prefix("slot").is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()));
            let only_lock = std::fs::read_dir(e.path()).map(|d| d.flatten().all(|f| f.file_name() == "save.lock")).unwrap_or(false);
            if slot && only_lock {
                let _ = std::fs::remove_dir_all(e.path());
            }
        }
        println!("{} saved games deleted from {} (the preferences stay)", slots.len(), root.display());
        return Ok(());
    }
    if slots.is_empty() {
        println!("no saved games in {}", root.display());
    }
    for s in &slots {
        let slot = if crate::save::is_auto(s.slot) { "auto".to_string() } else { format!("slot {}", s.slot) };
        let game = if s.game.is_empty() || s.game == s.label { String::new() } else { format!("  (game: {})", s.game) };
        println!("{:>7}  saved {}  game time {}  {}{}", slot, s.saved, s.game_time, s.label, game);
    }
    Ok(())
}

fn play_options(args: &[String]) -> Result<Options, String> {
    let mut valued = COMMON.to_vec();
    valued.extend(["frames", "screenshot", "size", "resolution", "autosave"]);
    let f = Flags::parse(args, &valued, &["new", "fullscreen", "software", "no-sound", "allow-params-edit"])?;
    let (data, saves) = dirs(&f);
    Ok(Options {
        data,
        saves,
        level: f.level()?,
        max_slope: f.max_slope()?,
        mast: f.camera_elevation()?,
        radio: f.radio_level()?,
        allow_params_edit: f.has("allow-params-edit"),
        seed: f.get("seed").map(String::from),
        lon: f.get("lon").map(String::from),
        lat: f.get("lat").map(String::from),
        date: f.get("date").map(String::from),
        new_game: f.has("new"),
        frames: f.num("frames")?,
        screenshot: f.get("screenshot").map(PathBuf::from),
        fullscreen: f.has("fullscreen"),
        software: f.has("software"),
        no_sound: f.has("no-sound"),
        size: f.get("size").map(parse_size).transpose()?,
        quality: f.get("resolution").map(parse_resolution).transpose()?,
        autosave: f.get("autosave").map(|t| crate::setup::parse_autosave(t).map_err(|e| format!("--{}", e))).transpose()?,
    })
}

/// A window size, `WIDTHxHEIGHT` as listed in the settings: its place in `WINDOW_SIZES`.
fn parse_size(text: &str) -> Result<u8, String> {
    let wanted = text.trim().to_ascii_lowercase();
    let name = |&(w, h): &(u32, u32)| format!("{}x{}", w, h);
    WINDOW_SIZES
        .iter()
        .position(|s| name(s) == wanted)
        .map(|i| i as u8)
        .ok_or_else(|| format!("--size {}: the window sizes are {}", text, WINDOW_SIZES.iter().map(name).collect::<Vec<_>>().join(", ")))
}

/// A camera picture size: `auto`, `low`, `medium`, `high`, or the pixels of any of them (640x336, 2048x1075): its number in
/// the settings.
fn parse_resolution(text: &str) -> Result<u8, String> {
    let wanted = text.trim().to_ascii_lowercase();
    QUALITY_NAMES
        .iter()
        .position(|n| *n == wanted)
        .or_else(|| RESOLUTIONS.iter().position(|(w, h)| format!("{}x{}", w, h) == wanted).map(|i| i + 1))
        .map(|i| i as u8)
        .ok_or_else(|| {
            let sizes: Vec<String> = RESOLUTIONS.iter().enumerate().map(|(i, (w, h))| QUALITY_NAMES.get(i + 1).map_or(format!("{}x{}", w, h), |n| format!("{} {}x{}", n, w, h))).collect();
            format!("--resolution {}: auto, {}", text, sizes.join(", "))
        })
}

/// An app with the form pre-filled from the options.
fn prepared_app(f: &Flags, assets: Arc<Assets>, saves: PathBuf) -> Result<App, String> {
    let mut app = App::with_assets(assets, saves);
    if let Some(l) = f.level()? {
        app.prefs.level = l;
    }
    if let Some(s) = f.max_slope()? {
        app.prefs.slope = s;
    }
    if let Some(r) = f.radio_level()? {
        app.prefs.radio = r;
    }
    if let Some(m) = f.camera_elevation()? {
        app.prefs.mast = m;
    }
    app.prefs.params_edit = f.has("allow-params-edit");
    let (level, slope, radio, mast) = (app.prefs.level, app.prefs.slope, app.prefs.radio, app.prefs.mast);
    let form = app.setup_form();
    form.level.set(&crate::prefs::level_text(level));
    form.radio.set(&crate::prefs::level_text(radio));
    form.slope.set(&crate::setup::slope_text(slope));
    form.mast.set(&crate::setup::mast_text(mast));
    for (name, field) in [("lon", &mut form.lon), ("lat", &mut form.lat), ("date", &mut form.date), ("seed", &mut form.seed)] {
        if let Some(v) = f.get(name) {
            field.set(v);
        }
    }
    Ok(app)
}

fn start_blocking(app: &mut App, assets: &Arc<Assets>) -> Result<(), String> {
    let choice = app.setup_form().choice(clock::now_unix(), Some(&*assets.astro))?;
    let loaded = session::load_blocking(assets.clone(), Request::New { spec: choice.spec, chaos: choice.chaos })?;
    app.install_game(loaded);
    app.prefs.radio = choice.radio;
    Ok(())
}

/// The longest `screenshot --advance` (a week).
const MAX_ADVANCE_S: f64 = 7.0 * 86_400.0;

fn settle(app: &mut App, frames: usize) {
    for _ in 0..frames {
        app.update(0.05);
        app.draw();
    }
}

fn screenshot(args: &[String]) -> Result<(), String> {
    let mut valued = COMMON.to_vec();
    valued.extend(["out", "screen", "overlay", "page", "advance", "mode", "az", "el", "fov", "map-layer", "map-zoom", "map-km", "chart", "chart-window", "vehicle", "size", "resolution"]);
    let f = Flags::parse(args, &valued, &["labels", "allow-params-edit"])?;
    let out = PathBuf::from(f.get("out").ok_or("screenshot needs --out FILE.png")?);
    let (data, saves) = dirs(&f);
    let assets = Arc::new(Assets::open(&data)?);
    // a tile that the game starts to download must not be left downloading when the tool ends, however it ends
    let _stop = crate::ctx::ShutdownOnDrop(assets.geo.ctx.clone());
    let mut app = prepared_app(&f, assets.clone(), saves)?;
    // looking at a game must not write into the saved games
    app.set_autosave(false);
    // drawn at the pixels of a window of that size (the camera picture too, with --resolution)
    if let Some(s) = f.get("size") {
        let (w, h) = WINDOW_SIZES[parse_size(s)? as usize];
        app.set_view_scale(crate::gl::Gl::view_scale(crate::gfx::W, crate::gfx::H, w as i32, h as i32, 4096));
    }
    if let Some(r) = f.get("resolution") {
        app.prefs.quality = parse_resolution(r)?;
    }
    match f.get("screen").unwrap_or("game") {
        "menu" => {}
        "setup" => app.open_new_game_screen(),
        "help" => app.handle(Ev::Key(Key::Char('h'), Mods::NONE)),
        "game" => {
            start_blocking(&mut app, &assets)?;
            if let Some(s) = f.num::<f64>("advance")? {
                if !(0.0..=MAX_ADVANCE_S).contains(&s) {
                    return Err(format!("--advance is 0 to {} seconds", MAX_ADVANCE_S));
                }
                let mut left = s;
                while left > 0.0 {
                    let d = left.min(0.5);
                    app.update(d);
                    left -= d;
                }
            }
            let g = app.game_mut().ok_or("no game")?;
            if let Some(v) = f.get("vehicle") {
                let node = match v.to_ascii_lowercase().as_str() {
                    "rover" => crate::comms::Node::Rover,
                    "lmo" => crate::comms::Node::Lmo,
                    "mpo" => crate::comms::Node::Mpo,
                    _ => return Err("--vehicle is rover, lmo or mpo".to_string()),
                };
                g.look_through(node);
                if g.vehicle != node {
                    return Err(format!("{} is not in this game", node.short()));
                }
            }
            if let Some(n) = f.num::<u8>("page")? {
                g.page = Page::from_f(n).ok_or("--page is 1 to 8")?;
            }
            if let Some(n) = f.num::<usize>("mode")? {
                g.cam.mode = *CamMode::ALL.get(n.wrapping_sub(1)).ok_or_else(|| format!("--mode is 1 to {}", CamMode::ALL.len()))?;
            }
            if let Some(v) = f.num::<f64>("az")? {
                g.cam.az = v.rem_euclid(360.0);
            }
            if let Some(v) = f.num::<f64>("el")? {
                g.cam.el = v.clamp(g.cam.el_min, crate::game::CameraView::EL_MAX);
            }
            g.cam.labels = f.has("labels");
            if let Some(t) = f.get("fov") {
                let v = crate::units::parse_angle(t).ok_or_else(|| format!("--fov: {:?} is not an angle (degrees, or deg min sec as in 36s or 0:0:36)", t))?;
                g.cam.fov = v.clamp(crate::game::CameraView::FOV_MIN, crate::game::CameraView::FOV_MAX);
            }
            if let Some(n) = f.num::<usize>("map-layer")? {
                g.map.layer = *Layer::ALL.get(n.wrapping_sub(1)).ok_or("--map-layer is 1 to 5")?;
            }
            if let Some(n) = f.num::<usize>("map-zoom")? {
                g.map.set_preset(n);
            }
            if let Some(km) = f.num::<f64>("map-km")? {
                g.map.set_extent(km);
            }
            if let Some(n) = f.num::<usize>("chart")? {
                g.chart.sel = n.min(crate::telemetry::NCH - 1);
            }
            if let Some(n) = f.num::<usize>("chart-window")? {
                if !(1..=crate::game::CHART_WINDOWS_S.len()).contains(&n) {
                    return Err(format!("--chart-window is 1 to {}", crate::game::CHART_WINDOWS_S.len()));
                }
                g.chart.set_preset(n - 1);
            }
            g.dirty = true;
            match f.get("overlay") {
                None => {}
                Some("pause") => app.show_pause_menu(),
                Some("help") => app.handle(Ev::Key(Key::F(10), Mods::NONE)),
                Some("saves") => app.open_saves_screen(SaveMode::Save, Screen::Game),
                Some(o) => return Err(format!("--overlay: unknown {:?} (pause, help or saves)", o)),
            }
        }
        other => return Err(format!("--screen: unknown {:?} (game, menu, setup or help)", other)),
    }
    settle(&mut app, 4);
    // a close look from orbit is drawn again once the windows of the global maps around the place are read (in the
    // background, as in the game)
    let t0 = std::time::Instant::now();
    if app.game().is_some_and(|g| g.reading_patch()) {
        while app.game().is_some_and(|g| g.reading_patch()) && t0.elapsed().as_secs() < 120 {
            std::thread::sleep(std::time::Duration::from_millis(50));
            if let Some(g) = app.game_mut() {
                g.update(0.0);
            }
        }
        settle(&mut app, 4);
    }
    // a close map is drawn finer once the ground model has made its pixels (in the background, as in the game)
    let t0 = std::time::Instant::now();
    while app.game().is_some_and(|g| g.page == crate::game::Page::Map && g.map.refining()) && t0.elapsed().as_secs() < 120 {
        std::thread::sleep(std::time::Duration::from_millis(50));
        settle(&mut app, 1);
    }
    app.screenshot(&out)?;
    println!("screenshot written to {}", out.display());
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// self test

struct Report {
    lines: Vec<String>,
    failures: Vec<String>,
}

impl Report {
    fn check(&mut self, ok: bool, what: &str) {
        self.lines.push(format!("  {} {}", if ok { "ok  " } else { "FAIL" }, what));
        if !ok {
            self.failures.push(what.to_string());
        }
    }
}

fn lit_pixels(app: &App) -> usize {
    app.canvas.px.iter().filter(|p| **p != crate::gfx::pal::BG).count()
}

fn shot(app: &mut App, dir: &std::path::Path, name: &str, rep: &mut Report, min_lit: usize) -> Result<f64, String> {
    // one warm-up frame (the camera picture is drawn the first time), then the timed ones
    app.update(0.05);
    app.draw();
    let t0 = std::time::Instant::now();
    let n = 6;
    for _ in 0..n {
        app.update(0.1);
        app.draw();
    }
    let ms = t0.elapsed().as_secs_f64() * 1000.0 / n as f64;
    app.screenshot(&dir.join(format!("{}.png", name)))?;
    let lit = lit_pixels(app);
    rep.check(lit >= min_lit, &format!("{:<22} {:>7} lit pixels, {:>6.1} ms per frame", name, lit, ms));
    Ok(ms)
}

fn selftest(args: &[String]) -> Result<(), String> {
    let mut valued = COMMON.to_vec();
    valued.push("out");
    let f = Flags::parse(args, &valued, &[])?;
    let (data, _) = dirs(&f);
    let out = PathBuf::from(f.get("out").unwrap_or("shots/selftest"));
    std::fs::create_dir_all(&out).map_err(|e| format!("cannot create {}: {}", out.display(), e))?;
    // a folder of its own, so that nothing in the picture folder is touched
    let scratch = out.join(format!(".selftest-saves-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&scratch);
    let assets = Arc::new(Assets::open(&data)?);
    let _stop = crate::ctx::ShutdownOnDrop(assets.geo.ctx.clone());
    let mut rep = Report { lines: Vec::new(), failures: Vec::new() };
    let mut app = App::with_assets(assets.clone(), scratch.clone());
    app.set_autosave(false);
    app.prefs.level = 1.0;

    rep.lines.push("menus".to_string());
    shot(&mut app, &out, "01_menu", &mut rep, 200_000)?;
    app.open_new_game_screen();
    shot(&mut app, &out, "02_setup", &mut rep, 8_000)?;
    app.handle(Ev::Key(Key::Escape, Mods::NONE));
    app.handle(Ev::Key(Key::Char('h'), Mods::NONE));
    shot(&mut app, &out, "03_help", &mut rep, 5_000)?;
    app.handle(Ev::Key(Key::Escape, Mods::NONE));

    rep.lines.push("a game at Gale crater (afternoon, link up)".to_string());
    let tile_ready = crate::ctx::TileId::containing(137.4417, -4.5895).is_some_and(|t| assets.geo.ctx.is_ready(t));
    rep.check(tile_ready, "the 5 m CTX tile of Gale is on this computer");
    app.open_new_game_screen();
    app.setup_form().apply_preset(0);
    app.setup_form().best_date(clock::now_unix(), Some(&*assets.astro));
    app.setup_form().level.set("1");
    let t0 = std::time::Instant::now();
    start_blocking(&mut app, &assets)?;
    rep.lines.push(format!("  game loaded in {:.1} s", t0.elapsed().as_secs_f64()));
    let mut camera_ms = 0.0;
    for (n, name) in [(1u8, "10_camera"), (2, "11_sensors"), (3, "12_map"), (4, "13_charts"), (5, "14_commands"), (6, "15_system"), (7, "16_objects"), (8, "17_settings")] {
        if let Some(g) = app.game_mut() {
            g.page = Page::from_f(n).ok_or("page")?;
        }
        let ms = shot(&mut app, &out, name, &mut rep, 25_000)?;
        if n == 1 {
            camera_ms = ms;
        }
    }
    rep.lines.push("camera modes".to_string());
    for (i, mode) in CamMode::ALL.iter().enumerate() {
        if let Some(g) = app.game_mut() {
            g.page = Page::Camera;
            g.cam.mode = *mode;
            g.dirty = true;
        }
        shot(&mut app, &out, &format!("20_camera_mode{}", i + 1), &mut rep, 200_000)?;
    }
    if let Some(g) = app.game_mut() {
        g.cam.mode = CamMode::Visible;
    }
    rep.lines.push("the auto camera".to_string());
    if let Some(g) = app.game_mut() {
        g.page = Page::Camera;
        g.dirty = true;
    }
    let before = app.game().map(|g| g.cam).ok_or("no game")?;
    app.handle(Ev::Key(Key::Char('a'), Mods::NONE));
    for _ in 0..60 {
        app.update(1.0);
    }
    shot(&mut app, &out, "21_auto_camera", &mut rep, 200_000)?;
    {
        let g = app.game().ok_or("no game")?;
        rep.lines.push(format!(
            "  after a minute: azimuth {:.0} -> {:.0}, elevation {:+.0} -> {:+.0}, field of view {:.0} -> {:.0}, {}",
            before.az,
            g.cam.az,
            before.el,
            g.cam.el,
            before.fov,
            g.cam.fov,
            g.auto.status()
        ));
        rep.check(g.auto.on && (g.cam.az, g.cam.el, g.cam.fov) != (before.az, before.el, before.fov), "the auto camera moved the camera by itself");
    }
    app.handle(Ev::Key(Key::Char('a'), Mods::NONE));
    rep.check(app.game().is_some_and(|g| !g.auto.on), "the A key switches the auto camera off again");
    rep.lines.push("the sky at the highest magnification (K, then a telescope's field of view)".to_string());
    match telescope_scenario(&mut app, &assets, &out, &mut rep) {
        Ok(()) => {}
        Err(e) => rep.check(false, &format!("telescope scenario: {}", e)),
    }
    rep.lines.push("the relay orbiters as viewers (O)".to_string());
    match orbiter_scenario(&mut app, &out, &mut rep) {
        Ok(()) => {}
        Err(e) => rep.check(false, &format!("orbiter scenario: {}", e)),
    }
    if let Some(g) = app.game_mut() {
        g.cam = crate::game::CameraView::new(g.sim.view_pose().heading as f64);
    }
    rep.lines.push("map layers".to_string());
    for (i, layer) in Layer::ALL.iter().enumerate() {
        if let Some(g) = app.game_mut() {
            g.page = Page::Map;
            g.map.layer = *layer;
            g.map.forget();
        }
        shot(&mut app, &out, &format!("30_map_layer{}", i + 1), &mut rep, 100_000)?;
    }
    if let Some(g) = app.game_mut() {
        g.map.layer = Layer::Colour;
        g.map.extent_km = 0.0;
        g.map.forget();
        g.page = Page::Map;
    }
    shot(&mut app, &out, "31_map_global", &mut rep, 100_000)?;
    app.show_pause_menu();
    shot(&mut app, &out, "40_pause", &mut rep, 100_000)?;
    app.handle(Ev::Key(Key::Escape, Mods::NONE));
    app.open_saves_screen(SaveMode::Save, Screen::Game);
    shot(&mut app, &out, "41_saves", &mut rep, 5_000)?;
    app.handle(Ev::Key(Key::Escape, Mods::NONE));
    rep.check(camera_ms < 400.0, &format!("camera page frame time {:.0} ms is below 400 ms", camera_ms));

    rep.lines.push("a blackout".to_string());
    match blackout_scenario(&mut app, &assets, &out, &mut rep) {
        Ok(()) => {}
        Err(e) => rep.check(false, &format!("blackout scenario: {}", e)),
    }

    rep.lines.push("the north polar cap and the pole in the spring".to_string());
    match polar_scenario(&mut app, &assets, &out, &mut rep) {
        Ok(()) => {}
        Err(e) => rep.check(false, &format!("polar scenario: {}", e)),
    }

    let _ = std::fs::remove_dir_all(&scratch);
    for l in &rep.lines {
        println!("{}", l);
    }
    if rep.failures.is_empty() {
        println!("selftest passed; pictures are in {}", out.display());
        Ok(())
    } else {
        Err(format!("selftest failed: {}", rep.failures.join("; ")))
    }
}

/// O through the rover, LMO and MPO: each orbiter draws Mars from its orbit (and the close maps around where it looks), its
/// sensors read space, K lists what Mars does not hide, and it refuses commands (pictures `23_lmo*.png`, `24_mpo*.png`).
fn orbiter_scenario(app: &mut App, out: &std::path::Path, rep: &mut Report) -> Result<(), String> {
    use crate::comms::Node;
    let wait_for_maps = |app: &mut App| {
        let t0 = std::time::Instant::now();
        while app.game().is_some_and(|g| g.reading_patch()) && t0.elapsed().as_secs() < 120 {
            std::thread::sleep(std::time::Duration::from_millis(50));
            if let Some(g) = app.game_mut() {
                g.update(0.0);
            }
        }
    };
    if let Some(g) = app.game_mut() {
        g.page = Page::Camera;
        g.cam.mode = CamMode::Visible;
    }
    let sent = app.game().map(|g| g.sim.commands_len()).ok_or("no game")?;
    app.handle(Ev::Key(Key::Char('o'), Mods::NONE));
    rep.check(app.game().is_some_and(|g| g.vehicle == Node::Lmo), "O looks through LMO");
    let ms = shot(app, out, "23_lmo", rep, 200_000)?;
    rep.check(ms < 400.0, &format!("an LMO picture takes {:.0} ms (below 400 ms)", ms));
    wait_for_maps(app);
    shot(app, out, "23_lmo_close", rep, 200_000)?;
    {
        let g = app.game().ok_or("no game")?;
        let f = g.orbiter_fix().ok_or("LMO has no place")?;
        let aim = g.orbit_aim().ok_or("LMO's camera meets no ground")?;
        rep.lines.push(format!("  LMO at {:.0} km over {:.2} {:.2}, a pixel of {:.0} m below, {} bodies for K", f.alt_m / 1000.0, f.lon, f.lat, aim.2, g.sky_bodies().len()));
        rep.check(f.alt_m > 250e3 && f.alt_m < 600e3 && aim.2 < 2500.0, "LMO looks down from a low orbit at the close maps");
        rep.check(g.picture.is_some() && !g.reading_patch(), "LMO's close look is drawn");
    }
    app.handle(Ev::Key(Key::Enter, Mods::NONE));
    rep.check(app.game().is_some_and(|g| g.sim.commands_len() == sent && g.toast_text().is_some_and(|t| t.contains("viewer only"))), "an orbiter takes no commands");
    app.handle(Ev::Key(Key::Char('o'), Mods::NONE));
    rep.check(app.game().is_some_and(|g| g.vehicle == Node::Mpo), "O again looks through MPO");
    shot(app, out, "24_mpo", rep, 200_000)?;
    {
        let g = app.game().ok_or("no game")?;
        let f = g.orbiter_fix().ok_or("MPO has no place")?;
        // the selftest starts at the best date after now: MPO may be anywhere on its orbit, 3356 to 23591 km up
        let k = g.sky_bodies().len();
        rep.check(f.alt_m > 3.0e6 && f.alt_m < 24.0e6 && k > 100, &format!("MPO sees the whole disc from its high orbit ({:.0} km) and K has the sky ({} bodies)", f.alt_m / 1000.0, k));
    }
    if let Some(g) = app.game_mut() {
        g.page = Page::Sensors;
    }
    shot(app, out, "24_mpo_sensors", rep, 25_000)?;
    {
        let g = app.game_mut().ok_or("no game")?;
        let r = g.reading().cloned().ok_or("MPO has no readings")?;
        rep.check(r.env.pressure_pa < 1e-3 && r.env.wind_ms == 0.0, "MPO's sensors read space");
        g.page = Page::Camera;
    }
    app.handle(Ev::Key(Key::Char('o'), Mods::NONE));
    rep.check(app.game().is_some_and(|g| g.vehicle == Node::Rover), "O a third time looks through the rover again");
    Ok(())
}

/// K to the bodies of the sky and the field of view of a telescope: the camera follows each body that is above the horizon, and
/// the picture shows it as a disc with the face its map gives it (pictures `22_telescope_<body>.png`).
fn telescope_scenario(app: &mut App, assets: &Arc<Assets>, out: &std::path::Path, rep: &mut Report) -> Result<(), String> {
    use crate::bodies::{Band, Body};
    let wanted = [("Sun", Body::Sun, 0.6), ("Earth", Body::Earth, 0.01), ("Jupiter", Body::Jupiter, 0.02), ("Saturn", Body::Saturn, 0.02), ("Venus", Body::Venus, 0.01), ("Phobos", Body::Phobos, 0.35), ("Deimos", Body::Deimos, 0.05)];
    if let Some(g) = app.game_mut() {
        g.page = Page::Camera;
        g.cam = crate::game::CameraView::new(g.sim.view_pose().heading as f64);
        g.dirty = true;
    }
    let mut seen = 0;
    for (name, body, fov) in wanted {
        let mut found = false;
        for _ in 0..30 {
            app.handle(Ev::Key(Key::Char('k'), Mods::NONE));
            if app.game().is_some_and(|g| g.cam.body == name) {
                found = true;
                break;
            }
        }
        if !found {
            rep.lines.push(format!("  {} is not above the horizon now", name));
            continue;
        }
        // the map of a body is read in a thread the first time the body is a disc
        let t0 = std::time::Instant::now();
        while assets.bodies.meta(body, Band::Vis).is_some() && assets.bodies.map(body, Band::Vis).is_none() && t0.elapsed().as_secs() < 60 {
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        if let Some(g) = app.game_mut() {
            g.cam.fov = fov;
            g.dirty = true;
        }
        // a few seconds of the game: the sky turns and the camera follows
        for _ in 0..5 {
            app.update(1.0);
        }
        shot(app, out, &format!("22_telescope_{}", name.to_lowercase()), rep, 200_000)?;
        let g = app.game().ok_or("no game")?;
        let followed = g.tracking() == Some(name) || !g.sky_bodies().iter().any(|b| b.name == name);
        rep.check(followed, &format!("the camera follows {} at {} degrees", name, fov));
        seen += 1;
    }
    rep.check(seen > 0, "at least one body of the sky was pointed at and drawn");
    if let Some(g) = app.game_mut() {
        g.stop_tracking();
    }
    Ok(())
}

/// Starts shortly before the rover loses the link (far side of Mars) and checks that the black screen shows, the time
/// skips ahead and the console comes back with a working link.
fn blackout_scenario(app: &mut App, assets: &Arc<Assets>, out: &std::path::Path, rep: &mut Report) -> Result<(), String> {
    let (lon, lat) = (137.4417, -4.5895);
    let now = clock::now_unix();
    // the game starts 900 s (plus the light time, at most ~1300 s) before the loss, so the link must be up well before that
    let loss = crate::setup::first_link_loss(&assets.astro, lon, lat, now - 40.0 * 86_400.0, 30.0 * 86_400.0, 3_000.0).ok_or("no link loss after a long link found in 30 days")?;
    app.open_new_game_screen();
    {
        let form = app.setup_form();
        form.apply_preset(0);
        form.date.set(&clock::format_utc((loss - 900.0).floor()));
        form.level.set("0");
    }
    start_blocking(app, assets)?;
    let mut waited = 0.0;
    while app.game().is_some_and(|g| g.sim.blackout().is_none()) && waited < 4.0 * 3600.0 {
        app.update(0.5);
        waited += 0.5;
    }
    let g = app.game().ok_or("no game")?;
    rep.lines.push(format!(
        "  link lost at {} (rover time); game started {}; light time {:.0} s; blackout from {} ({})",
        clock::format_utc(loss),
        clock::format_utc(loss - 900.0),
        g.sim.owlt(),
        g.sim.blackout().map_or("-".to_string(), |b| clock::format_utc(b.from)),
        g.sim.blackout().map_or("-", |b| b.reason)
    ));
    rep.check(g.sim.blackout().is_some() && waited > 60.0, &format!("the blackout began after {:.0} s of game time (not at the start)", waited));
    let earth_before = g.sim.earth_time();
    shot(app, out, "50_blackout", rep, 200_000)?;
    let mut real = 0.0;
    while app.game().is_some_and(|g| g.sim.blackout().is_some()) && real < 90.0 {
        app.update(1.0);
        real += 1.0;
    }
    let g = app.game().ok_or("no game")?;
    rep.check(g.sim.blackout().is_none(), &format!("the blackout ended after {:.0} s of black screen (at most 60 s)", real));
    rep.check(real <= 62.0, "the black screen lasts at most about a minute");
    rep.check(g.sim.earth_time() > earth_before + real, &format!("time skipped ahead by {:.0} s while the screen was black", g.sim.earth_time() - earth_before));
    shot(app, out, "51_after_blackout", rep, 25_000)?;
    Ok(())
}

/// Starts on the northern cap (85 N) and at the pole itself in the spring, when the Sun is up for good and turns the slab of
/// dry ice to gas: the rover must feel the ice, and every page, the polar map included, must draw.
fn polar_scenario(app: &mut App, assets: &Arc<Assets>, out: &std::path::Path, rep: &mut Report) -> Result<(), String> {
    let astro = &assets.astro;
    let now = clock::now_unix();
    let in_spring = |t: f64| astro.ls_deg(clock::et_from_unix(t)).is_some_and(|ls| (25.0..=75.0).contains(&ls));
    for (lon, lat, tag) in [(20.0, 85.0, "cap"), (0.0, 90.0, "pole")] {
        let moment = (0..72)
            .find_map(|k| crate::setup::best_moment(astro, lon, lat, now - 10.0 * 86_400.0 * k as f64, None).filter(|t| *t <= now && in_spring(*t)))
            .ok_or(format!("no spring moment with the Sun up and a link at {} N in the last Mars year", lat))?;
        app.open_new_game_screen();
        {
            let form = app.setup_form();
            form.lon.set(&lon.to_string());
            form.lat.set(&lat.to_string());
            form.date.set(&clock::format_utc(moment));
            form.level.set("0");
        }
        start_blocking(app, assets)?;
        let mut real = 0.0;
        while app.game().is_some_and(|g| g.sim.blackout().is_some()) && real < 90.0 {
            app.update(1.0);
            real += 1.0;
        }
        let g = app.game().ok_or("no game")?;
        let (frost, thaw, health) = (g.sim.rover().frost, g.sim.rover().thaw, g.sim.rover().health);
        rep.lines.push(format!("  {} at {} UTC: the ice covers {:.0} % of the ground, thaw {:.2}", tag, clock::format_utc(moment), frost * 100.0, thaw));
        rep.check(frost > 0.9 && health == 100.0, &format!("{}: the rover stands on a complete slab of dry ice", tag));
        for (page, name) in [(Page::Camera, "camera"), (Page::Sensors, "sensors"), (Page::Map, "map")] {
            if let Some(g) = app.game_mut() {
                g.page = page;
                g.map.forget();
                g.dirty = true;
            }
            shot(app, out, &format!("60_{}_{}", tag, name), rep, 20_000)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    /// `marsrover saves` lists the saved games of the folder and `--delete-all` deletes every one of them, autosaves and
    /// manual slots, but not the preferences.
    #[test]
    fn the_saves_command_lists_and_deletes_every_saved_game_but_not_the_preferences() {
        let dir = std::env::temp_dir().join(format!("marsrover_saves_cmd_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for (slot, game) in [(0, ""), (1, "a"), (crate::save::AUTO_FIRST, "a"), (crate::save::AUTO_FIRST + 150, "b")] {
            let d = crate::save::slot_dir(&dir, slot);
            std::fs::create_dir_all(&d).unwrap();
            std::fs::write(d.join("state.bin"), b"x").unwrap();
            std::fs::write(d.join("meta.txt"), format!("label=x\ngame={}\n", game)).unwrap();
        }
        std::fs::write(dir.join("prefs.txt"), b"system=metric\n").unwrap();
        let at = dir.to_string_lossy().to_string();
        assert_eq!(main(&args(&["saves", "--saves", &at])), 0);
        assert_eq!(crate::save::list_slots(&dir).len(), 4);
        assert_eq!(main(&args(&["saves", "--saves", &at, "--everything"])), 1, "an unknown option deletes nothing");
        assert_eq!(crate::save::list_slots(&dir).len(), 4);
        assert_eq!(main(&args(&["saves", "--saves", &at, "--delete-all"])), 0);
        assert!(crate::save::list_slots(&dir).is_empty());
        assert_eq!(std::fs::read(dir.join("prefs.txt")).unwrap(), b"system=metric\n");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1, "no empty slot folders stay, only the preferences");
        assert!(USAGE.contains("marsrover saves [--delete-all]"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn no_sound_is_a_switch_of_the_play_command() {
        assert!(!play_options(&args(&[])).unwrap().no_sound);
        assert!(play_options(&args(&["--no-sound"])).unwrap().no_sound);
        let o = play_options(&args(&["--new", "--no-sound", "--lon", "10", "--fullscreen"])).unwrap();
        assert!(o.no_sound && o.new_game && o.fullscreen);
        assert_eq!(o.lon.as_deref(), Some("10"));
        // it takes no value, and the screenshot tool has no sound to switch off
        assert!(play_options(&args(&["--no-sound=1"])).is_err());
        assert!(screenshot(&args(&["--out", "x.png", "--no-sound"])).is_err());
        assert!(USAGE.contains("--no-sound"));
    }

    #[test]
    fn the_autosave_is_none_unless_asked_for_and_then_every_ten_minutes_or_more() {
        assert_eq!(play_options(&args(&[])).unwrap().autosave, None);
        for (text, m) in [("0", 0), ("10", 10), (" 45 ", 45), ("100000", 100_000)] {
            assert_eq!(play_options(&args(&["--autosave", text])).unwrap().autosave, Some(m), "{}", text);
        }
        for bad in ["5", "9", "-1", "10.5", "often", ""] {
            let e = play_options(&args(&["--autosave", bad])).err().unwrap_or_default();
            assert!(e.contains("--autosave: 0 (none) or a whole number of minutes from 10 on"), "{}: {}", bad, e);
        }
        assert!(play_options(&args(&["--autosave"])).is_err());
        assert!(USAGE.contains("--autosave N"));
    }

    #[test]
    fn the_random_and_radio_levels_are_chosen_on_the_command_line_and_editing_them_is_a_switch() {
        let o = play_options(&args(&[])).unwrap();
        assert_eq!((o.level, o.radio, o.allow_params_edit), (None, None, false), "nothing given: a normal game, both levels locked");
        let o = play_options(&args(&["--random-level", "0.755", "--radio-level", "1.75", "--allow-params-edit"])).unwrap();
        assert_eq!((o.level, o.radio, o.allow_params_edit), (Some(0.755), Some(1.75), true));
        for (text, level) in [("0", 0.0), ("2", 2.0), ("0.5", 0.5), (" 1 ", 1.0)] {
            assert_eq!(play_options(&args(&["--radio-level", text])).unwrap().radio, Some(level), "{}", text);
        }
        for bad in ["-0.1", "2.01", "NaN", "inf"] {
            let e = play_options(&args(&["--radio-level", bad])).err().unwrap_or_default();
            assert!(e.contains("--radio-level must be between 0 and 2"), "{}: {}", bad, e);
        }
        assert!(play_options(&args(&["--radio-level", "loud"])).is_err() && play_options(&args(&["--radio-level"])).is_err());
        // a switch takes no value, the shorter name of the radio level is gone, and the help tells how it all goes
        assert!(play_options(&args(&["--allow-params-edit=1"])).is_err() && play_options(&args(&["--radio", "1"])).is_err());
        assert!(USAGE.contains("--allow-params-edit") && USAGE.contains("--radio-level X"));
    }

    #[test]
    fn the_max_slope_is_chosen_on_the_command_line_between_4_and_60_degrees() {
        assert_eq!(play_options(&args(&[])).unwrap().max_slope, None, "nothing given: the remembered one, 14 at first");
        for (text, deg) in [("4", 4.0), ("60", 60.0), ("14.5", 14.5), (" 30 ", 30.0)] {
            assert_eq!(play_options(&args(&["--max-slope", text])).unwrap().max_slope, Some(deg), "{}", text);
        }
        for bad in ["3.9", "60.1", "0", "-14", "NaN", "inf"] {
            let e = play_options(&args(&["--max-slope", bad])).err().unwrap_or_default();
            assert!(e.contains("--max-slope must be between 4 and 60 degrees"), "{}: {}", bad, e);
        }
        assert!(play_options(&args(&["--max-slope", "steep"])).is_err() && play_options(&args(&["--max-slope"])).is_err());
        // the help tells about it and about its being editable only in the editing mode
        assert!(USAGE.contains("--max-slope DEG") && USAGE.contains("the max slope"));
    }

    #[test]
    fn the_camera_elevation_is_chosen_on_the_command_line_between_0_and_150_metres() {
        assert_eq!(play_options(&args(&[])).unwrap().mast, None, "nothing given: the remembered one, 0 at first");
        for (text, m) in [("0", 0.0), ("150", 150.0), ("37.5", 37.5)] {
            assert_eq!(play_options(&args(&["--camera-elevation", text])).unwrap().mast, Some(m), "{}", text);
        }
        for bad in ["-0.1", "150.1", "NaN", "inf"] {
            let e = play_options(&args(&["--camera-elevation", bad])).err().unwrap_or_default();
            assert!(e.contains("--camera-elevation must be between 0 and 150 metres"), "{}: {}", bad, e);
        }
        assert!(play_options(&args(&["--camera-elevation", "high"])).is_err() && USAGE.contains("--camera-elevation M"));
    }

    #[test]
    fn the_window_and_the_camera_picture_sizes_are_chosen_from_their_lists() {
        let o = play_options(&args(&[])).unwrap();
        assert_eq!((o.size, o.quality), (None, None), "nothing given: the remembered settings stay");
        for (text, index) in [("400x300", 0), ("512x384", 1), ("640x480", 2), ("800x600", 3), ("800X600", 3), ("1024x768", 4), ("1600x1200", 5), ("2048x1536", 6)] {
            assert_eq!(play_options(&args(&["--size", text])).unwrap().size, Some(index), "{}", text);
        }
        let e = play_options(&args(&["--size", "1280x1024"])).err().expect("1280x1024 is not a window size");
        assert!(e.contains("400x300") && e.contains("512x384") && e.contains("640x480") && e.contains("800x600") && e.contains("1024x768") && e.contains("2048x1536"), "{}", e);
        assert!(play_options(&args(&["--size", "wide"])).is_err() && play_options(&args(&["--size"])).is_err());
        for (text, quality) in [("auto", 0), ("low", 1), ("medium", 2), ("high", 3), ("HIGH", 3), ("320x168", 1), ("480x252", 2), ("640x336", 3), ("800x420", 4), ("1024x538", 5), ("1600x840", 8), ("2048x1075", 9)] {
            assert_eq!(play_options(&args(&["--resolution", text])).unwrap().quality, Some(quality), "{}", text);
        }
        let e = play_options(&args(&["--resolution", "800x600"])).err().expect("no camera picture is of that shape");
        assert!(e.contains("high 640x336") && e.contains(", 2048x1075"), "the camera pictures: {}", e);
        assert!(play_options(&args(&["--resolution", "ultra"])).is_err());
        assert!(USAGE.contains("--size WxH") && USAGE.contains("--resolution R"));
    }
}
