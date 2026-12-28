//! Everything the game needs around the simulation: the opened data files (`Assets`), and the background job that
//! prepares a new or resumed game (fetching CTX imagery on demand, loading map windows, building the terrain).

use crate::astro::Astro;
use crate::bodies::Library;
use crate::chaos::Chaos;
use crate::ctx::{self, GameTiles, TileId, TileSet};
use crate::geo::Geo;
use crate::ground::{Ground, PlanetGround};
use crate::mid::Mid;
use crate::objects::Catalog;
use crate::overview::{Origin, Overview};
use crate::region::Region;
use crate::save::SimState;
use crate::sim::{GroundFactory, Sim, StartSpec};
use crate::stars::Sky;
use crate::terrain::{Generator, Terrain, World};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

enum OverviewState {
    Missing,
    Building(Arc<AtomicU32>),
    Ready(Arc<Overview>, Origin),
    Failed(String),
}

enum MidState {
    Missing,
    Building(Arc<AtomicU32>),
    Ready(Arc<Mid>, Origin),
    Failed(String),
}

/// What a missing data folder says (a fresh clone has none).
const GET_THE_DATA: &str = "the game data is downloaded with `make data` (python3 tools/fetch_data.py, --data DIR for another folder), see README.md";

/// The opened data files shared by everything.
pub struct Assets {
    pub data: PathBuf,
    pub geo: Arc<Geo>,
    pub astro: Arc<Astro>,
    pub sky: Option<Arc<Sky>>,
    pub catalog: Arc<Catalog>,
    /// The maps of the Sun, the planets and their moons (none: the bodies of the sky stay plain discs and points of light).
    pub bodies: Arc<Library>,
    overview: Mutex<OverviewState>,
    mid: Mutex<MidState>,
    /// The grid of the pyramid (the game's; a test makes a small one).
    mid_layout: crate::mid::Layout,
}

impl Assets {
    pub fn open(data: &Path) -> Result<Assets, String> {
        let astro = Astro::open(&data.join("spice")).map_err(|e| format!("planetary ephemeris {} in {}: {}; {}", if crate::spk::damaged(&e) { "damaged" } else { "missing" }, data.join("spice").display(), e, GET_THE_DATA))?;
        let geo = Geo::open(data);
        if geo.dem.is_none() {
            return Err(format!("elevation model missing in {}; {}", data.display(), GET_THE_DATA));
        }
        let sky = match Sky::open_with(data, geo.ctx.transfers.clone()) {
            Ok(s) => Some(Arc::new(s)),
            Err(e) => {
                eprintln!("note: star catalogue unavailable ({}), the night sky will be plain", e);
                None
            }
        };
        Ok(Assets { data: data.to_path_buf(), geo: Arc::new(geo), astro: Arc::new(astro), sky, catalog: Arc::new(Catalog::load(data)), bodies: Arc::new(Library::open(data)), overview: Mutex::new(OverviewState::Missing), mid: Mutex::new(MidState::Missing), mid_layout: crate::mid::Layout::STANDARD })
    }

    /// The whole-planet picture if it is ready.
    pub fn overview(&self) -> Option<Arc<Overview>> {
        match &*self.overview.lock().ok()? {
            OverviewState::Ready(o, _) => Some(o.clone()),
            _ => None,
        }
    }

    /// Whether the whole-planet picture came from the cache or was made just now, once it is ready.
    pub fn overview_origin(&self) -> Option<Origin> {
        match &*self.overview.lock().ok()? {
            OverviewState::Ready(_, origin) => Some(origin.clone()),
            _ => None,
        }
    }

    /// Text for the map page while the overview is not ready.
    pub fn overview_status(&self) -> Option<String> {
        match &*self.overview.lock().ok()? {
            OverviewState::Missing => Some("global map not started".to_string()),
            OverviewState::Building(n) => Some(format!("building the global map {}/4", n.load(Ordering::Relaxed))),
            OverviewState::Ready(..) => None,
            OverviewState::Failed(e) => Some(format!("global map unavailable: {}", e)),
        }
    }

    /// Loads or builds the whole-planet picture in the background (once): the cache while it was made from the rasters
    /// that are here, else a new one.
    pub fn start_overview(self: &Arc<Self>) {
        self.start_overview_with(false);
    }

    /// The same, but a new picture even when the cache looks current (`marsrover prepare-overview --rebuild`).
    pub fn rebuild_overview(self: &Arc<Self>) {
        self.start_overview_with(true);
    }

    fn start_overview_with(self: &Arc<Self>, rebuild: bool) {
        let counter = Arc::new(AtomicU32::new(0));
        {
            let Ok(mut st) = self.overview.lock() else { return };
            if !matches!(&*st, OverviewState::Missing) {
                return;
            }
            *st = OverviewState::Building(counter.clone());
        }
        let me = self.clone();
        std::thread::spawn(move || {
            let result = crate::overview::prepare(&me.geo, &crate::overview::path(&me.data), rebuild, &counter);
            // the pyramid follows the global map: it is under way by the time the global map says it is ready
            if result.is_ok() && (!cfg!(test) || me.mid_layout != crate::mid::Layout::STANDARD || crate::mid::path(&me.data).is_file()) {
                me.start_mid_with(rebuild);
            }
            if let Ok(mut st) = me.overview.lock() {
                *st = match result {
                    Ok((o, origin)) => OverviewState::Ready(Arc::new(o), origin),
                    Err(e) => OverviewState::Failed(e.to_string()),
                };
            }
        });
    }

    /// The pyramid of the whole planet between the global map and the rasters (`mid`) if it is ready.
    pub fn mid(&self) -> Option<Arc<Mid>> {
        match &*self.mid.lock().ok()? {
            MidState::Ready(m, _) => Some(m.clone()),
            _ => None,
        }
    }

    /// Whether the pyramid came from its file or was made just now, once it is ready.
    pub fn mid_origin(&self) -> Option<Origin> {
        match &*self.mid.lock().ok()? {
            MidState::Ready(_, origin) => Some(origin.clone()),
            _ => None,
        }
    }

    /// Text for a status line while the pyramid is not ready.
    pub fn mid_status(&self) -> Option<String> {
        match &*self.mid.lock().ok()? {
            MidState::Missing => Some("global map pyramid not started".to_string()),
            MidState::Building(n) => Some(format!("building the global map pyramid {}%", n.load(Ordering::Relaxed) * 100 / crate::mid::PROGRESS_DONE)),
            MidState::Ready(..) => None,
            MidState::Failed(e) => Some(format!("global map pyramid unavailable: {}", e)),
        }
    }

    /// Loads or builds the pyramid in the background (once): its file while it was made from the rasters that are here,
    /// else a new one. `start_overview` does it when the global map is ready.
    pub fn start_mid(self: &Arc<Self>) {
        self.start_mid_with(false);
    }

    fn start_mid_with(self: &Arc<Self>, rebuild: bool) {
        let counter = Arc::new(AtomicU32::new(0));
        {
            let Ok(mut st) = self.mid.lock() else { return };
            if !matches!(&*st, MidState::Missing) {
                return;
            }
            *st = MidState::Building(counter.clone());
        }
        let me = self.clone();
        std::thread::spawn(move || {
            let result = crate::mid::prepare_as(&me.mid_layout, &me.geo, &crate::mid::path(&me.data), rebuild, &counter);
            if let Ok(mut st) = me.mid.lock() {
                *st = match result {
                    Ok((m, origin)) => MidState::Ready(Arc::new(m), origin),
                    Err(e) => MidState::Failed(e.to_string()),
                };
            }
        });
    }
}

/// Farther than this from the anchor of the local frame, the frame gets a new anchor (the flat map stretches with distance).
pub const REANCHOR_M: f64 = 400_000.0;

/// Map windows around a place and the terrain generator, made from the 5 m imagery `tiles` (the game's, see
/// `ctx::GameTiles`). The procedural detail stays on the frame anchored at `anchor` (the start of the game), so the ground
/// does not change when the windows follow the rover or a game is loaded.
pub fn build_generator(geo: &Geo, tiles: Arc<TileSet>, chaos: Chaos, anchor: (f64, f64), lon: f64, lat: f64) -> Result<Arc<Generator>, String> {
    let region = Region::load(geo, lon, lat).map_err(|e| format!("cannot load the map windows: {}", e))?;
    let anchor = if crate::util::dist_bearing(anchor.0, anchor.1, lon, lat).0 > REANCHOR_M { (lon, lat) } else { anchor };
    Ok(Arc::new(Generator::with_tiles(World::new(anchor.0, anchor.1), region, geo.ctx.clone(), tiles, chaos)))
}

pub fn build_ground(geo: &Geo, tiles: Arc<TileSet>, chaos: Chaos, anchor: (f64, f64), lon: f64, lat: f64) -> Result<Arc<dyn Ground>, String> {
    let gen = build_generator(geo, tiles, chaos, anchor, lon, lat)?;
    Ok(Arc::new(PlanetGround::new(gen)))
}

/// The closure the simulation uses to move the map windows to the rover (arguments: longitude, latitude, anchor,
/// randomness, the 5 m tiles of the ground the rover is on), with the imagery of the game's `tiles` as they are then: a
/// tile that ground lacks arrives where the rover is (see `GameTiles::view_at`).
pub fn ground_factory(assets: &Assets, tiles: Arc<GameTiles>) -> GroundFactory {
    let geo = assets.geo.clone();
    Box::new(move |lon, lat, anchor, chaos, have| build_ground(&geo, tiles.view_at(have, lon, lat), chaos, anchor, lon, lat).ok())
}

pub enum Request {
    New { spec: StartSpec, chaos: Chaos },
    Resume(Box<SimState>),
}

pub struct Loaded {
    pub sim: Sim,
    pub terrain: Terrain,
    /// The 5 m imagery of this game (see `ctx::GameTiles`): it is the game's from the moment it is put in use, and a
    /// loading that is cancelled changes no other game's.
    pub tiles: Arc<GameTiles>,
}

/// A game being prepared in a background thread.
pub struct Job {
    pub status: Mutex<String>,
    /// 0..=LOAD_STEPS steps done.
    pub step: AtomicU32,
    /// The CTX tile being fetched and its progress.
    pub ctx: Mutex<Option<(TileId, Arc<ctx::Progress>)>>,
    pub warnings: Mutex<Vec<String>>,
    pub cancel: AtomicBool,
    result: Mutex<Option<Result<Loaded, String>>>,
    pub finished: AtomicBool,
    t0: std::time::Instant,
}

pub const LOAD_STEPS: u32 = 5;

impl Job {
    pub(crate) fn new() -> Job {
        Job { status: Mutex::new("starting".to_string()), step: AtomicU32::new(0), ctx: Mutex::new(None), warnings: Mutex::new(Vec::new()), cancel: AtomicBool::new(false), result: Mutex::new(None), finished: AtomicBool::new(false), t0: std::time::Instant::now() }
    }

    fn say(&self, s: &str) {
        if std::env::var_os("MARS_TRACE").is_some() {
            eprintln!("[load {:>7.2}s] {}", self.t0.elapsed().as_secs_f64(), s);
        }
        if let Ok(mut g) = self.status.lock() {
            *g = s.to_string();
        }
    }

    pub fn status(&self) -> String {
        self.status.lock().map(|s| s.clone()).unwrap_or_default()
    }

    pub fn take(&self) -> Option<Result<Loaded, String>> {
        self.result.lock().ok()?.take()
    }

    pub fn is_finished(&self) -> bool {
        self.finished.load(Ordering::Acquire)
    }
}

fn run(assets: &Assets, req: Request, job: &Job) -> Result<Loaded, String> {
    let (lon, lat, chaos) = match &req {
        Request::New { spec, chaos } => (spec.lon, spec.lat, *chaos),
        Request::Resume(st) => (st.lon, st.lat, Chaos::new(st.level, st.seed)),
    };
    // 1. the 5 m imagery of the tile around the start, downloaded on demand
    job.say("looking for the 5 m CTX imagery of this place");
    if let Some(tile) = TileId::containing(lon, lat) {
        if !assets.geo.ctx.is_ready(tile) {
            job.say("downloading data...");
            // the download is needed only while this loading goes on: cancelling it stops the transfer (see `Claim`)
            let claim = assets.geo.ctx.claim(tile);
            let p = claim.progress().clone();
            if let Ok(mut g) = job.ctx.lock() {
                *g = Some((tile, p.clone()));
            }
            while !p.is_finished() {
                if job.cancel.load(Ordering::Relaxed) {
                    return Err("cancelled".to_string());
                }
                std::thread::sleep(std::time::Duration::from_millis(60));
            }
            if p.stage() == ctx::Stage::Failed {
                if let Ok(mut w) = job.warnings.lock() {
                    w.push(format!("CTX imagery {} unavailable ({}): using the coarser Viking colour map here", tile.name(), p.message()));
                }
            }
        }
    }
    job.step.store(1, Ordering::Relaxed);
    if job.cancel.load(Ordering::Relaxed) {
        return Err("cancelled".to_string());
    }
    // 2. map windows and terrain generator
    job.say("reading the elevation and colour maps");
    // a new game is made from every tile that is here now, the one that was just fetched included: none of them arrives
    // while it runs; a saved one from the tiles of the ground it was saved with (see `GameTiles`). Either belongs to this
    // loading only until the game is put in use.
    let tiles = Arc::new(match &req {
        Request::Resume(st) if st.tiles.is_some() => {
            let (tiles, gone) = GameTiles::resume(&assets.geo.ctx, st.tiles.as_ref().unwrap(), lon, lat);
            if !gone.is_empty() {
                if let Ok(mut w) = job.warnings.lock() {
                    let names: Vec<String> = gone.iter().map(|t| t.name()).collect();
                    w.push(format!("CTX imagery {} of the saved game is no longer here: the ground has the 232 m map there until it is fetched again", names.join(", ")));
                }
            }
            tiles
        }
        _ => GameTiles::begin(&assets.geo.ctx),
    });
    let anchor = match &req {
        Request::New { spec, .. } => (spec.lon, spec.lat),
        Request::Resume(st) => st.anchor,
    };
    let gen = build_generator(&assets.geo, tiles.view(), chaos, anchor, lon, lat)?;
    job.step.store(2, Ordering::Relaxed);
    job.say("building the 3D terrain");
    let (cx, cy) = gen.world.to_xy(lon, lat);
    let terrain = Terrain::build(gen.clone(), cx, cy, &|k| job.say(&format!("building the 3D terrain {}/{}", k, crate::terrain::LEVELS)));
    job.step.store(3, Ordering::Relaxed);
    if job.cancel.load(Ordering::Relaxed) {
        return Err("cancelled".to_string());
    }
    // 3. the rover and its first hours of telemetry
    job.say("simulating the rover's sensor history");
    let ground: Arc<dyn Ground> = Arc::new(PlanetGround::new(gen));
    let mut sim = match req {
        Request::New { spec, chaos } => Sim::new(assets.astro.clone(), assets.catalog.clone(), ground, chaos, &spec)?,
        Request::Resume(st) => Sim::restore(assets.astro.clone(), assets.catalog.clone(), ground, *st)?,
    };
    sim.set_ground_factory(ground_factory(assets, tiles.clone()));
    sim.set_async_rebase(true);
    job.step.store(LOAD_STEPS, Ordering::Relaxed);
    Ok(Loaded { sim, terrain, tiles })
}

pub fn start(assets: Arc<Assets>, req: Request) -> Arc<Job> {
    let job = Arc::new(Job::new());
    let j = job.clone();
    std::thread::spawn(move || {
        let r = run(&assets, req, &j);
        if let Ok(mut g) = j.result.lock() {
            *g = Some(r);
        }
        j.finished.store(true, Ordering::Release);
    });
    job
}

/// Synchronous version for tools and tests.
pub fn load_blocking(assets: Arc<Assets>, req: Request) -> Result<Loaded, String> {
    let job = Job::new();
    run(&assets, req, &job)
}

/// For tests on the real data: the opened assets of `data`, or `None` and a `SKIP` line when what every game needs (the
/// SPICE kernels, the elevation model) is not downloaded. Data that is there but does not open (damaged, half converted)
/// fails the test: a test may end early only with a line that says it was skipped.
#[cfg(test)]
pub(crate) fn test_assets(data: &Path) -> Option<Assets> {
    match open_test_assets(data) {
        Ok(a) => Some(a),
        Err(what) => {
            eprintln!("SKIP: {} is not on this computer ({})", what, GET_THE_DATA);
            None
        }
    }
}

/// `test_assets` without its `SKIP` line: what is missing, or the opened assets (a panic when they do not open).
#[cfg(test)]
fn open_test_assets(data: &Path) -> Result<Assets, String> {
    if let Some(what) = test_data_missing(data) {
        return Err(what);
    }
    match Assets::open(data) {
        Ok(a) => Ok(a),
        Err(e) => panic!("the data in {} is there but does not open: {}", data.display(), e),
    }
}

/// What `test_assets` needs and is not downloaded at all (a file that is there, however broken, is not "missing").
#[cfg(test)]
fn test_data_missing(data: &Path) -> Option<String> {
    let spice = data.join("spice");
    if let Some(k) = ["de440s.bsp", "mar099s.bsp"].iter().find(|k| !spice.join(k).exists()) {
        return Some(format!("the SPICE kernel {}", k));
    }
    let dem = data.join(crate::geo::DEM_FILE);
    if !dem.exists() && !crate::mosaic::set_path(&dem).exists() {
        return Some(format!("the elevation model {}", crate::geo::DEM_FILE));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn is_send<T: Send>() {}

    #[test]
    fn what_a_loading_thread_returns_can_cross_threads() {
        is_send::<Loaded>();
        is_send::<Sim>();
        is_send::<Terrain>();
    }

    #[test]
    fn a_missing_data_folder_says_how_to_get_the_data() {
        let nowhere = std::env::temp_dir().join(format!("marsrover_no_data_{}", std::process::id()));
        let e = Assets::open(&nowhere).err().expect("there is no data");
        assert!(e.contains("planetary ephemeris missing") && e.contains("make data") && e.contains("tools/fetch_data.py"), "{}", e);
        assert!(!e.contains("damaged"), "{}", e);
    }

    #[test]
    fn a_damaged_ephemeris_names_the_file_and_says_to_download_it_again() {
        let data = std::env::temp_dir().join(format!("marsrover_bad_spice_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(data.join("spice")).unwrap();
        // a file of the right kind whose first summary record claims 26 summaries, and another that is cut short
        let mut kernel = vec![0u8; 2048];
        kernel[0..8].copy_from_slice(b"DAF/SPK ");
        kernel[8..12].copy_from_slice(&2i32.to_le_bytes());
        kernel[12..16].copy_from_slice(&6i32.to_le_bytes());
        kernel[76..80].copy_from_slice(&2i32.to_le_bytes());
        kernel[88..96].copy_from_slice(b"LTL-IEEE");
        kernel[1040..1048].copy_from_slice(&26.0f64.to_le_bytes());
        for (bytes, file) in [(&kernel[..], "de440s.bsp"), (&kernel[..100], "de440s.bsp")] {
            std::fs::write(data.join("spice").join(file), bytes).unwrap();
            std::fs::write(data.join("spice").join("mar099s.bsp"), bytes).unwrap();
            let e = Assets::open(&data).err().expect("the ephemeris is damaged");
            assert!(e.contains("planetary ephemeris damaged") && e.contains("de440s.bsp") && e.contains("download it again") && e.contains("make data"), "{}", e);
            assert!(!e.contains("missing"), "{}", e);
        }
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn a_game_loads_from_the_real_data_when_it_is_present() {
        let data = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("data");
        let Some(assets) = test_assets(&data) else { return };
        let assets = Arc::new(assets);
        let spec = StartSpec { lon: 137.4417, lat: -4.5895, unix: crate::clock::unix_from_ymdhms(2021, 3, 10, 12, 0, 0.0), heading_deg: 0.0, max_slope_deg: crate::rover::SLOPE_DEFAULT_DEG, mast_m: 0.0 };
        let t0 = std::time::Instant::now();
        let loaded = load_blocking(assets, Request::New { spec, chaos: Chaos::default() }).expect("loads");
        eprintln!("game ready in {:.1} s", t0.elapsed().as_secs_f64());
        assert!(loaded.sim.history.len() > 700);
        let p = loaded.sim.view_pose();
        assert!((p.lon - 137.4417).abs() < 1e-3);
        assert!(p.alt < -3000.0 && p.alt > -6000.0, "Gale crater floor: {}", p.alt);
    }

    /// A scratch data folder with empty `spice` and `dem` folders.
    fn bare(name: &str) -> PathBuf {
        let data = std::env::temp_dir().join(format!("marsrover_test_assets_{}_{}", std::process::id(), name));
        let _ = std::fs::remove_dir_all(&data);
        std::fs::create_dir_all(data.join("spice")).unwrap();
        std::fs::create_dir_all(data.join("dem")).unwrap();
        data
    }

    /// The message of the panic of `f`, which has to panic.
    fn panic_of<T>(f: impl FnOnce() -> T + std::panic::UnwindSafe) -> String {
        let e = std::panic::catch_unwind(f).err().expect("it panics");
        e.downcast_ref::<String>().cloned().or_else(|| e.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_default()
    }

    #[test]
    fn a_test_on_the_real_data_is_skipped_only_when_the_kernels_or_the_elevation_model_are_not_downloaded() {
        let data = bare("missing");
        assert_eq!(test_data_missing(&data).as_deref(), Some("the SPICE kernel de440s.bsp"));
        // (without the SKIP line, which would count this test as skipped)
        assert_eq!(open_test_assets(&data).err().as_deref(), Some("the SPICE kernel de440s.bsp"));
        for k in ["de440s.bsp", "mar099s.bsp"] {
            std::fs::write(data.join("spice").join(k), b"not a kernel").unwrap();
        }
        assert_eq!(test_data_missing(&data), Some(format!("the elevation model {}", crate::geo::DEM_FILE)));
        assert_eq!(open_test_assets(&data).err(), Some(format!("the elevation model {}", crate::geo::DEM_FILE)));
        // an elevation model that is there, as the original or as its converted set (whole or half made), is not missing
        let dem = data.join(crate::geo::DEM_FILE);
        std::fs::create_dir_all(crate::mosaic::set_path(&dem)).unwrap();
        assert_eq!(test_data_missing(&data), None);
        std::fs::remove_dir(crate::mosaic::set_path(&dem)).unwrap();
        std::fs::write(&dem, b"not a tiff").unwrap();
        assert_eq!(test_data_missing(&data), None);
        // and what is there but does not open fails the test instead of skipping it
        let msg = panic_of(|| test_assets(&data));
        assert!(msg.contains("is there but does not open") && msg.contains("planetary ephemeris"), "{}", msg);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn the_pyramid_follows_the_global_map_and_is_made_once() {
        let spice = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("data").join("spice");
        if !spice.join("de440s.bsp").exists() || !spice.join("mar099s.bsp").exists() {
            eprintln!("SKIP: SPICE kernels not downloaded");
            return;
        }
        // a data folder with the real kernels and an elevation model of 144 x 72 pixels (10 m higher at every pixel
        // eastwards), and a pyramid of 480 cells round the planet for it
        let small = crate::mid::Layout { nx: 480, tile: 64 };
        let assets_of = |name: &str| {
            let data = bare(name);
            std::fs::remove_dir(data.join("spice")).unwrap();
            std::os::unix::fs::symlink(&spice, data.join("spice")).unwrap();
            let heights: Vec<u8> = (0..144 * 72).flat_map(|i| ((i % 144) as i16 * 10).to_le_bytes()).collect();
            crate::geo::tests::write_global_raster(&data.join(crate::geo::DEM_FILE), (144, 72), 16, 1, &heights);
            data
        };
        let open = |data: &Path| {
            let mut assets = Assets::open(data).unwrap_or_else(|e| panic!("{}", e));
            assets.mid_layout = small;
            Arc::new(assets)
        };
        let wait = |ready: &dyn Fn() -> bool| {
            let t0 = std::time::Instant::now();
            while !ready() && t0.elapsed().as_secs() < 120 {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
        };
        let data = assets_of("pyramid");
        let assets = open(&data);
        assert!(assets.mid().is_none() && assets.mid_origin().is_none());
        assert_eq!(assets.mid_status().as_deref(), Some("global map pyramid not started"));
        assets.start_overview();
        wait(&|| assets.overview().is_some());
        assert!(assets.overview().is_some(), "{:?}", assets.overview_status());
        // nobody asked for the pyramid: it is under way by the time the global map is ready
        assert_ne!(assets.mid_status().as_deref(), Some("global map pyramid not started"));
        wait(&|| assets.mid().is_some());
        let m = assets.mid().unwrap_or_else(|| panic!("{:?}", assets.mid_status()));
        assert_eq!((assets.mid_status(), assets.mid_origin()), (None, Some(Origin::Built("no cache yet".to_string()))));
        assert!(crate::mid::path(&data).is_file());
        assert!((m.elevation(0, 0.0, 0.0) - 715.0).abs() < 15.0, "{}", m.elevation(0, 0.0, 0.0));
        // asked for again it is the one that is there
        assets.start_mid();
        assert!(Arc::ptr_eq(&assets.mid().unwrap(), &m));
        // the next start of the game finds the file
        let again = open(&data);
        again.start_mid();
        assert!(again.mid_status().is_some_and(|s| s.starts_with("building the global map pyramid ")) || again.mid().is_some());
        wait(&|| again.mid().is_some());
        assert_eq!(again.mid_origin(), Some(Origin::Cached), "{:?}", again.mid_status());
        // a pyramid that cannot be made says why, and the game goes on without it (a folder is where its file belongs)
        let blocked = assets_of("pyramid_blocked");
        std::fs::create_dir_all(crate::mid::path(&blocked).join("in the way")).unwrap();
        let without = open(&blocked);
        without.start_mid();
        wait(&|| without.mid_status().is_some_and(|s| s.contains("unavailable")));
        assert!(without.mid().is_none() && without.mid_status().is_some_and(|s| s.starts_with("global map pyramid unavailable: ")), "{:?}", without.mid_status());
        let _ = std::fs::remove_dir_all(&data);
        let _ = std::fs::remove_dir_all(&blocked);
    }

    #[test]
    fn a_half_converted_elevation_model_fails_a_test_on_the_real_data_instead_of_skipping_it() {
        let spice = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("data").join("spice");
        if !spice.join("de440s.bsp").exists() || !spice.join("mar099s.bsp").exists() {
            eprintln!("SKIP: SPICE kernels not downloaded");
            return;
        }
        let data = bare("half");
        std::fs::remove_dir(data.join("spice")).unwrap();
        std::os::unix::fs::symlink(&spice, data.join("spice")).unwrap();
        std::fs::create_dir_all(crate::mosaic::set_path(&data.join(crate::geo::DEM_FILE))).unwrap();
        let msg = panic_of(|| test_assets(&data));
        assert!(msg.contains("is there but does not open") && msg.contains("elevation model"), "{}", msg);
        let _ = std::fs::remove_dir_all(&data);
    }
}
