//! 5 m imagery that arrives while the rover drives, through the running game: `Game::update`, the background download,
//! extraction and conversion of the store, and the ground that is built again. A little world on this computer stands
//! in for the planet (a smooth elevation model, the ephemeris of the real data, tiles that a server here hands out the
//! way each test wants), so that every test goes through the same code as a real tile does.

use super::*;
use crate::ctx::fixtures::*;
use crate::ctx::{CtxStore, FRESH_KEEP_M, MANIFEST};
use crate::session::Request;
use crate::sim::StartSpec;
use crate::telemetry::{ch, NCH};
use std::path::PathBuf;
use std::time::{Duration, Instant};

const A: TileId = TileId { lon0: 136, lat0: -8 };
const B: TileId = TileId { lon0: 136, lat0: -4 };
/// East of `A`, and east of `B`: the four tiles meet at 140 degrees east, 4 degrees south.
const C: TileId = TileId { lon0: 140, lat0: -8 };
const D: TileId = TileId { lon0: 140, lat0: -4 };
/// The tiles on both sides of the antimeridian, just south of the equator.
const WEST_OF_180: TileId = TileId { lon0: 176, lat0: -4 };
const EAST_OF_180: TileId = TileId { lon0: -180, lat0: -4 };
/// Pixels along a side of the tiles of the little world.
const PX: usize = 256;
const LON: f64 = 137.4417;

/// The folder of the ephemeris of the real data, when the tools the tests need are here and the ephemeris is: `None`
/// (and a line that says so) otherwise, and the test that asked does not count.
fn tools_and_kernels() -> Option<PathBuf> {
    if !can_download() {
        eprintln!("skipped: cjxl/djxl or curl missing");
        return None;
    }
    let spice = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("data").join("spice");
    if !spice.join("de440s.bsp").exists() || !spice.join("mar099s.bsp").exists() {
        eprintln!("skipped: SPICE kernels not downloaded");
        return None;
    }
    Some(spice)
}

struct Fx {
    dir: PathBuf,
    server: Server,
    assets: Arc<Assets>,
    /// A start (UTC) from which the link stays up for hours.
    start: f64,
    _turn: std::sync::MutexGuard<'static, ()>,
}

impl Drop for Fx {
    fn drop(&mut self) {
        self.assets.geo.ctx.shutdown(crate::ctx::SHUTDOWN_WAIT);
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Fx {
    /// `None` (and a line that says so) when what the tests need is not on this computer: those tests do not count.
    fn new(name: &str) -> Option<Fx> {
        Fx::at(name, LON, -4.0)
    }

    fn live_orbit(name: &str, node: Node) -> Option<Fx> {
        let mut fx = Self::new(name)?;
        if node == Node::Lmo {
            fx.start -= 300.0;
        }
        Some(fx)
    }

    /// The little world, with a start (UTC) from which the link to Earth stays up for hours at (`lon`, `lat`).
    fn at(name: &str, lon: f64, lat: f64) -> Option<Fx> {
        // sixteen waves round the planet: the elevation model is the same on both sides of the antimeridian
        Fx::on(name, lon, lat, &|x, y| (3000.0 + 400.0 * (x as f64 * std::f64::consts::TAU * 16.0 / 1440.0).sin() * (y as f64 * 0.05).cos()) as u16)
    }

    /// `at` with the elevation model `metres(column, row)`: 1440 x 720 pixels, 180 degrees west at the left, the north at the top.
    fn on(name: &str, lon: f64, lat: f64, metres: &dyn Fn(usize, usize) -> u16) -> Option<Fx> {
        let spice = tools_and_kernels()?;
        let turn = take_turn();
        let dir = scratch(name);
        std::os::unix::fs::symlink(&spice, dir.join("spice")).unwrap();
        let (w, h) = (1440usize, 720usize);
        let metres: Vec<u8> = (0..w * h).flat_map(|i| metres(i % w, i / w).to_le_bytes()).collect();
        crate::geo::tests::write_global_raster(&dir.join(crate::geo::DEM_FILE), (w, h), 16, 1, &metres);
        Some(Fx::finish(dir, lon, lat, turn))
    }

    /// The real planet of the data folder: its elevation model, maps and ephemeris are linked into a scratch folder (nothing
    /// is written to `data`), the 5 m imagery `tiles` has to be there and is put into the store by `link`. The store is
    /// offline. `None` (and a line that says so) when what it needs is not on this computer: such a test does not count.
    fn real(name: &str, lon: f64, lat: f64, tiles: &[TileId]) -> Option<Fx> {
        use crate::geo::{DEM_FILE, MDIM_FILE, THEMIS_DAY_FILE, THEMIS_NIGHT_FILE};
        let spice = tools_and_kernels()?;
        let data = spice.parent().unwrap().to_path_buf();
        if let Some(f) = [DEM_FILE, MDIM_FILE, THEMIS_DAY_FILE, THEMIS_NIGHT_FILE].iter().find(|f| !crate::mosaic::present(&data.join(f))) {
            eprintln!("skipped: {} is not downloaded", f);
            return None;
        }
        if let Some(t) = tiles.iter().find(|t| !data.join("ctx").join(t.name()).join("ov.jxl").is_file()) {
            eprintln!("skipped: the 5 m imagery {} is not downloaded", t.name());
            return None;
        }
        let turn = take_turn();
        let dir = scratch(name);
        for folder in ["spice", "dem", "imagery"] {
            std::os::unix::fs::symlink(data.join(folder), dir.join(folder)).unwrap();
        }
        let fx = Fx::finish(dir, lon, lat, turn);
        fx.assets.geo.ctx.set_offline(true);
        Some(fx)
    }

    fn finish(dir: PathBuf, lon: f64, lat: f64, turn: std::sync::MutexGuard<'static, ()>) -> Fx {
        let server = Server::start();
        let assets = Arc::new(Assets::open(&dir).expect("the world opens"));
        assets.geo.ctx.set_offline(false);
        assets.geo.ctx.set_base_url(&server.base);
        // the operator sees the rover as it was one light time ago (some 13 minutes): the link is up from then on, too
        let start = crate::sim::tests::linked_start(&assets.astro, lon, lat, crate::clock::unix_from_ymdhms(2021, 3, 10, 6, 0, 0.0), 270) + 1200.0;
        Fx { dir, server, assets, start, _turn: turn }
    }

    /// A tile of the real data comes into the store the way a tile that another program imported does: the folder of the
    /// tile, whole, is there from one moment to the next.
    fn link(&self, t: TileId) {
        let from = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("data").join("ctx").join(t.name());
        std::os::unix::fs::symlink(from, self.dir.join("ctx").join(t.name())).unwrap();
    }

    fn ctx(&self) -> Arc<CtxStore> {
        self.assets.geo.ctx.clone()
    }

    /// A tile that is in the store before the game begins.
    fn have(&self, t: TileId, f: &dyn Fn(usize, usize) -> u8) {
        install(&self.assets.geo.ctx, &self.dir, t, PX, PX, f);
    }

    /// A tile the server has; the size of its file (some 400 kB: a transfer that stops half way has written something).
    fn serve(&self, t: TileId, f: &dyn Fn(usize, usize) -> u8) -> usize {
        self.serve_sized(t, PX, 400_000, f)
    }

    /// A tile of `px` x `px` pixels the server has, with `pad` bytes of noise in its file.
    fn serve_sized(&self, t: TileId, px: usize, pad: usize, f: &dyn Fn(usize, usize) -> u8) -> usize {
        let zip = padded_zip_bytes(t, px, px, f, pad);
        let n = zip.len();
        self.server.add(t, zip);
        n
    }

    fn game(&self, lon: f64, lat: f64, heading: f64) -> Game {
        let spec = StartSpec { lon, lat, unix: self.start, heading_deg: heading, max_slope_deg: 45.0, mast_m: 0.0 };
        let loaded = session::load_blocking(self.assets.clone(), Request::New { spec, chaos: Chaos::deterministic() }).expect("the game loads");
        Game::new(self.assets.clone(), loaded)
    }

    /// The program ends and runs again on the same folder: the store is closed the way quitting closes it, and a new
    /// store and new assets open what was left. The server is the same.
    fn reopen(&mut self) {
        self.assets.geo.ctx.shutdown(crate::ctx::SHUTDOWN_WAIT);
        let assets = Arc::new(Assets::open(&self.dir).expect("the world opens again"));
        assets.geo.ctx.set_offline(false);
        assets.geo.ctx.set_base_url(&self.server.base);
        self.assets = assets;
    }

    /// What is in the work folder besides the locks.
    fn leftovers(&self) -> Vec<String> {
        let names = |d: &str| -> Vec<String> { std::fs::read_dir(self.dir.join(d)).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().to_string()).filter(|n| !n.ends_with(".lock")).collect() };
        let mut v = names("_work");
        v.extend(names("ctx").into_iter().filter(|n| n.ends_with(".partial")));
        v
    }
}

/// Plays on in steps of `dt` console seconds until `done` says so; false when `real_secs` of real time went by first.
fn play_until(g: &mut Game, dt: f64, real_secs: u64, mut done: impl FnMut(&mut Game) -> bool) -> bool {
    let t0 = Instant::now();
    while !done(g) {
        if t0.elapsed() > Duration::from_secs(real_secs) {
            return false;
        }
        g.update(dt);
        std::thread::sleep(Duration::from_millis(3));
    }
    true
}

fn north_of_border(g: &Game, m: f64) -> bool {
    g.sim.truth_pose().lat > -4.0 + m / M_PER_DEG
}

/// How far (m) the rover is east of the antimeridian, negative while it is west of it.
fn east_of_180(g: &Game) -> f64 {
    let p = g.sim.truth_pose();
    wrap180(p.lon - 180.0) * M_PER_DEG * (p.lat * DEG).cos()
}

/// The place `east` m east and `north` m north of (`lon`, `lat`).
fn offset(lon: f64, lat: f64, east: f64, north: f64) -> (f64, f64) {
    let (lo, la) = destination(lon, lat, 90.0, east);
    destination(lo, la, 0.0, north)
}

/// Waits (real time) until `f` is true; the test fails with `what` after `secs`.
fn wait_for(what: &str, secs: u64, f: &dyn Fn() -> bool) {
    let t0 = Instant::now();
    while !f() {
        assert!(t0.elapsed() < Duration::from_secs(secs), "{}", what);
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Plays on for `n` calls of `dt` seconds; how long the slowest call took.
fn play(g: &mut Game, dt: f64, n: usize) -> Duration {
    let mut slowest = Duration::ZERO;
    for _ in 0..n {
        let t = Instant::now();
        g.update(dt);
        slowest = slowest.max(t.elapsed());
    }
    slowest
}

/// The telemetry the rover recorded as numbers that compare bit for bit (a sensor without a value is NaN). The camera of the
/// operator is left out: it is written into a sample when it reaches Earth (`Sim::note_camera`).
fn signature(h: &[crate::sim::Stamped<[f32; NCH]>]) -> Vec<(u64, u64, Vec<u32>)> {
    h.iter().map(|s| (s.t.to_bits(), s.known.to_bits(), s.v[..ch::CAM_FOV].iter().map(|v| v.to_bits()).collect())).collect()
}

fn commands(g: &Game) -> Vec<(u32, u64, u64)> {
    g.sim.cmds.iter().map(|c| (c.id, c.sent.to_bits(), c.arrive.to_bits())).collect()
}

/// What two grounds say about the places around (lon, lat) at the given distances (m) and at twelve bearings: for each
/// place its longitude, latitude and whether the grounds differ there (in height, material, albedo or thermal inertia).
fn compare(old: &Arc<dyn Ground>, new: &Arc<dyn Ground>, (lon, lat): (f64, f64), distances: &[f64]) -> Vec<(f64, f64, bool)> {
    let mut out = Vec::new();
    for &d in distances {
        for bearing in (0..360).step_by(30) {
            let (lo, la) = destination(lon, lat, bearing as f64, d);
            let ((xo, yo), (xn, yn)) = (old.to_xy(lo, la), new.to_xy(lo, la));
            let (so, sn) = (old.surface(xo, yo), new.surface(xn, yn));
            let same = (old.height_at(xo, yo, 0.5) - new.height_at(xn, yn, 0.5)).abs() < 1e-3 && old.material(xo, yo) == new.material(xn, yn) && so.albedo == sn.albedo && so.ti == sn.ti;
            out.push((lo, la, !same));
        }
    }
    out
}

/// The ground the rover drives on, around where it is: height, surface class, albedo and thermal inertia on a 9 x 9 grid
/// 0.5 m apart under the wheels and at twelve bearings at each of the distances `rings` (m), and the pose the rover has
/// settled in.
#[derive(Debug)]
struct Underfoot {
    cells: Vec<(f32, u8, f32, f32)>,
    pose: [f64; 5],
}

/// Out to where an arrival at the rover leaves the ground as it was (`FRESH_KEEP_M`), and beyond, through the zone where
/// it fades in (`FRESH_FULL_M`).
const NEAR: [f64; 5] = [7.0, 15.0, 25.0, 35.0, 45.0];
const FAR: [f64; 9] = [7.0, 15.0, 25.0, 35.0, 45.0, 60.0, 100.0, 140.0, 300.0];

fn ground_around(g: &Game, rings: impl AsRef<[f64]>) -> Underfoot {
    let ground = g.sim.ground();
    let p = g.sim.truth_pose();
    let mut places = Vec::new();
    for i in -4..=4 {
        for j in -4..=4 {
            places.push(offset(p.lon, p.lat, 0.5 * i as f64, 0.5 * j as f64));
        }
    }
    for &d in rings.as_ref() {
        for bearing in (0..360).step_by(30) {
            places.push(destination(p.lon, p.lat, bearing as f64, d));
        }
    }
    let cells = places
        .into_iter()
        .map(|(lo, la)| {
            let (x, y) = ground.to_xy(lo, la);
            let s = ground.surface(x, y);
            (ground.height_at(x, y, 0.5), ground.material(x, y), s.albedo, s.ti)
        })
        .collect();
    Underfoot { cells, pose: [p.lon, p.lat, p.alt as f64, p.pitch as f64, p.roll as f64] }
}

impl PartialEq for Underfoot {
    /// The same ground: heights within a millimetre, the rest exactly; the same pose within a millimetre and a hundredth of a degree.
    fn eq(&self, o: &Underfoot) -> bool {
        let pose = (self.pose[0] - o.pose[0]).abs() * M_PER_DEG < 1e-3 && (self.pose[1] - o.pose[1]).abs() * M_PER_DEG < 1e-3 && (self.pose[2] - o.pose[2]).abs() < 1e-3 && (self.pose[3] - o.pose[3]).abs() < 0.01 && (self.pose[4] - o.pose[4]).abs() < 0.01;
        pose && self.cells.len() == o.cells.len() && self.cells.iter().zip(&o.cells).all(|(a, b)| (a.0 - b.0).abs() < 1e-3 && a.1 == b.1 && a.2 == b.2 && a.3 == b.3)
    }
}

/// A game on the 5 m tile `A` whose rover has driven 180 m north onto `B`, which is not here (the store is offline): it
/// stands on the 232 m map there, the fallback.
fn on_the_fallback_of_b(fx: &Fx) -> Game {
    fx.have(A, &checker(70, 190, 3));
    fx.ctx().set_offline(true);
    let (lon, lat) = destination(LON, -4.0, 180.0, 100.0);
    let mut g = fx.game(lon, lat, 0.0);
    let id = g.sim.send_drive(vec![destination(LON, -4.0, 0.0, 180.0)], 4.0).unwrap();
    let done = |g: &Game| g.sim.cmds.iter().find(|c| c.id == id).is_some_and(|c| matches!(c.truth_state(), crate::sim::CmdState::Completed));
    assert!(play_until(&mut g, 5.0, 120, |g| done(g)), "the drive ends: {:?}", g.sim.cmds.iter().map(|c| c.truth_state().clone()).collect::<Vec<_>>());
    assert!(north_of_border(&g, 160.0) && !g.terrain.gen.tiles.contains(B) && g.sim.game_over().is_none());
    g
}

/// Saves a game into a slot and loads it, the way the saves screen does.
fn saved_and_loaded(fx: &Fx, g: &Game, slot: u32) -> Game {
    let root = fx.dir.join("saves");
    crate::save::save_slot(&g.sim, 1.0, &root, slot, "a test").unwrap();
    let st = crate::save::load_slot(&root, slot).unwrap();
    Game::new(fx.assets.clone(), session::load_blocking(fx.assets.clone(), Request::Resume(Box::new(st))).expect("the game loads"))
}

/// The same drive of 30 m north sent to two games that should be one: both go the same way, to the millimetre, and end it alike.
fn same_drive(a: &mut Game, b: &mut Game) {
    let p = a.sim.truth_pose();
    let target = destination(p.lon, p.lat, 0.0, 30.0);
    let (ia, ib) = (a.sim.send_drive(vec![target], 4.0).unwrap(), b.sim.send_drive(vec![target], 4.0).unwrap());
    let state = |g: &Game, id: u32| g.sim.cmds.iter().find(|c| c.id == id).map(|c| c.truth_state().clone());
    for _ in 0..4000 {
        a.sim.update(0.5);
        b.sim.update(0.5);
        if matches!(state(a, ia), Some(crate::sim::CmdState::Completed)) && matches!(state(b, ib), Some(crate::sim::CmdState::Completed)) {
            break;
        }
    }
    assert!(matches!(state(a, ia), Some(crate::sim::CmdState::Completed)), "{:?}", state(a, ia));
    assert_eq!(state(a, ia), state(b, ib));
    let (pa, pb) = (a.sim.truth_pose(), b.sim.truth_pose());
    assert!(dist_bearing(pa.lon, pa.lat, pb.lon, pb.lat).0 < 1e-3 && (pa.alt - pb.alt).abs() < 1e-3, "{:?} against {:?}", pa, pb);
    assert!((a.sim.rover.odometer - b.sim.rover.odometer).abs() < 1e-3 && a.sim.rover.health == b.sim.rover.health);
    assert!(a.sim.game_over().is_none() && b.sim.game_over().is_none());
}

/// Plays the game at the pace of real time, as it is played (the rover drives on while the ground is built), until it has
/// taken in the tile `new`. Every step has to be one that a rover can make: it does not jump, and its speed changes by no
/// more than its motors and brakes can do; `each` looks at the game before every step. Returns the ground the game had
/// before the step that took the tile in, the one it has now, and the pose of the rover then.
fn play_at_real_pace_until_taken_in(g: &mut Game, new: TileId, describe: &dyn Fn() -> String, mut each: impl FnMut(&Game)) -> (Arc<dyn Ground>, Arc<dyn Ground>, Pose) {
    let (t0, mut last) = (Instant::now(), Instant::now());
    loop {
        assert!(t0.elapsed() < Duration::from_secs(120), "the tile was not worked in: {}", describe());
        each(g);
        let had = g.terrain.gen.tiles.contains(new);
        let (ground0, pose0) = (g.sim.ground().clone(), g.sim.truth_pose());
        let dt = last.elapsed().as_secs_f64().clamp(0.005, 0.25);
        last = Instant::now();
        g.update(dt);
        let pose1 = g.sim.truth_pose();
        // the simulation takes steps of 0.1 s: a call may carry the rover on by one step more than the time it was given
        let span = dt + 0.1;
        let moved = dist_bearing(pose0.lon, pose0.lat, pose1.lon, pose1.lat).0;
        assert!(moved < 4.0 * span * 1.25 + 0.3, "the rover jumped {} m in {} s (speed {} -> {}, tile in {} -> {}, {})", moved, dt, pose0.speed, pose1.speed, had, g.terrain.gen.tiles.contains(new), describe());
        let dv = (pose1.speed - pose0.speed) as f64;
        assert!(
            (-2.0 * span - 1e-6..=0.6 * span + 1e-6).contains(&dv),
            "the speed changed by more than the rover can: {} -> {} (tile in {} -> {}, {}, over {:?}, commands {:?}, toast {:?})",
            pose0.speed,
            pose1.speed,
            had,
            g.terrain.gen.tiles.contains(new),
            describe(),
            g.sim.game_over(),
            g.sim.cmds.iter().map(|c| (c.id, c.truth_state().clone())).collect::<Vec<_>>(),
            g.toast_text()
        );
        if !had && g.terrain.gen.tiles.contains(new) {
            return (ground0, g.sim.ground().clone(), pose1);
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

/// What the arrival of a tile did to the ground, seen from the rover at `p`: the ground was built again; within 50 m of the
/// place the tile was taken in at, which is near the rover, it is what it was (height, surface class, albedo, thermal
/// inertia); farther away the new imagery counts, at more than `far_share` of the places looked at.
fn ground_after_an_arrival(g: &Game, old: &Arc<dyn Ground>, after: &Arc<dyn Ground>, p: Pose, far_share: f64) {
    assert!(!Arc::ptr_eq(old, after), "the ground was built again");
    assert_eq!(g.terrain.gen.tiles.fresh().len(), 1, "the tile is one that arrived");
    let anchor = g.terrain.gen.tiles.fresh()[0];
    let off = dist_bearing(anchor.lon, anchor.lat, p.lon, p.lat).0;
    assert!(off <= 0.6 * FRESH_KEEP_M, "the tile was taken in {} m from where the rover is", off);
    let near = compare(old, after, (p.lon, p.lat), &[0.0, 2.0, 7.0, 15.0, 25.0, 35.0, 45.0, 60.0, 80.0]);
    let kept: Vec<_> = near.iter().filter(|&&(lo, la, _)| dist_bearing(anchor.lon, anchor.lat, lo, la).0 < FRESH_KEEP_M).collect();
    assert!(kept.len() > 4 * 12, "places that are in the zone of the old ground: {}", kept.len());
    assert!(kept.iter().all(|&&(_, _, differs)| !differs), "the ground within {} m of {:.6} {:.6} changed ({} m from the rover): {:?}", FRESH_KEEP_M, anchor.lon, anchor.lat, off, kept.iter().filter(|k| k.2).collect::<Vec<_>>());
    let far = compare(old, after, (p.lon, p.lat), &[300.0, 500.0, 800.0]);
    let changed = far.iter().filter(|f| f.2).count();
    assert!(changed as f64 > far_share * far.len() as f64, "the imagery changes the ground far from the rover: {} of {}", changed, far.len());
}

#[test]
fn crossing_into_a_tile_that_is_here_downloads_and_converts_nothing() {
    let Some(fx) = Fx::new("flow_cached") else { return };
    fx.have(A, &checker(70, 190, 3));
    fx.have(B, &checker(190, 70, 3));
    let (lon, lat) = destination(LON, -4.0, 180.0, 400.0);
    let mut g = fx.game(lon, lat, 0.0);
    let ctx = fx.ctx();
    assert!(g.terrain.gen.tiles.contains(A) && g.terrain.gen.tiles.contains(B) && g.terrain.gen.tiles.fresh().is_empty(), "a game that begins with both tiles has them in full");
    g.sim.send_drive(vec![destination(lon, lat, 0.0, 1_000.0)], 6.0).unwrap();
    assert!(play_until(&mut g, 1.0, 180, |g| north_of_border(g, 150.0)), "the rover drives across the border");
    let p = g.sim.truth_pose();
    assert_eq!(TileId::containing(p.lon, p.lat), Some(B));
    for _ in 0..30 {
        g.update(1.0);
    }
    assert!(fx.server.hits().is_empty(), "nothing was asked for: {:?}", fx.server.hits());
    assert!(ctx.job(A).is_none() && ctx.job(B).is_none(), "no job was made");
    assert!(g.prefetch.is_empty() && g.downloads().is_empty() && !g.refresh_terrain && !g.rebuilding());
    assert!(g.tiles.view().fresh().is_empty() && g.terrain.gen.tiles.fresh().is_empty(), "nothing arrived");
    assert!(fx.leftovers().is_empty(), "nothing was converted: {:?}", fx.leftovers());
    assert!(g.sim.game_over().is_none());
}

#[test]
fn a_tile_that_arrives_while_the_rover_drives_into_it_is_worked_in_and_the_rover_is_left_alone() {
    let Some(fx) = Fx::new("flow_arrival") else { return };
    let start = destination(LON, -4.0, 180.0, 400.0);
    arrival_while_driving(&fx, A, B, start, 0.0, &|g| north_of_border(g, 150.0));
}

/// The tile `have` is in the store, `new` is not: the server has it and keeps it half way until the test lets it go. The
/// rover starts on `have` near the border and drives towards `bearing` across it, on the fallback, until `across` says
/// it is well on `new`; then the tile is let through and the game is played at the pace of real time until the tile is
/// worked in. Returns the game and the grounds it had before and after.
fn arrival_while_driving(fx: &Fx, have: TileId, new: TileId, (lon, lat): (f64, f64), bearing: f64, across: &dyn Fn(&Game) -> bool) -> (Game, Arc<dyn Ground>, Arc<dyn Ground>) {
    fx.have(have, &checker(70, 190, 3));
    let len = fx.serve(new, &checker(190, 70, 3));
    // the download stops half way, at the gate, until the test lets it go on
    fx.server.set(new, Mode::Gate { after: len / 2 });
    let mut g = fx.game(lon, lat, bearing);
    let ctx = fx.ctx();
    assert!(g.terrain.gen.tiles.contains(have) && !g.terrain.gen.tiles.contains(new));

    // the border is near: the tile is asked for at once, in the background
    g.update(0.5);
    let job = ctx.job(new).expect("a job for the tile across the border");
    assert!(g.toast_text().is_some_and(|t| t.starts_with(&format!("downloading 5 m imagery {}", new.name()))), "{:?}", g.toast_text());
    assert!(play_until(&mut g, 0.5, 60, |_| fx.server.gets(new) == 1 && job.stage() == Stage::Download && job.done.load(Ordering::Relaxed) > 0), "the download starts: {}", job.label());

    // the download waits and the game goes on: every call returns, and the clocks run by what was asked for
    let (play0, earth0) = (g.play_t, g.sim.earth_time());
    let mut slowest = Duration::ZERO;
    for _ in 0..100 {
        let t = Instant::now();
        g.update(0.5);
        slowest = slowest.max(t.elapsed());
        std::thread::sleep(Duration::from_millis(3));
    }
    assert!(slowest < Duration::from_secs(2), "an update took {:?} while a tile was being fetched", slowest);
    assert!(
        (g.play_t - play0 - 50.0).abs() < 1e-6 && (g.sim.earth_time() - earth0 - 50.0).abs() < 1e-3,
        "the clocks ran by {} (play) and {} (console) seconds for 50 asked for, {:?}",
        g.play_t - play0,
        g.sim.earth_time() - earth0,
        g.sim.blackout().map(|_| "a blackout")
    );
    assert_eq!(job.stage(), Stage::Download);
    let shown = g.downloads();
    assert!(shown.iter().any(|(t, s)| *t == new && s.starts_with("downloading") && s.contains("MB")), "{:?}", shown);
    assert!(!ctx.is_ready(new) && !ctx.tile_dir(new).exists() && !g.terrain.gen.tiles.contains(new), "nothing of a tile that is not whole is seen");

    // the rover drives across the border on the fallback: the colour map and the procedural detail
    let id = g.sim.send_drive(vec![destination(lon, lat, bearing, 1_400.0)], 4.0).unwrap();
    assert!(play_until(&mut g, 1.0, 240, |g| across(g)), "the rover drives across the border");
    let p = g.sim.truth_pose();
    assert_eq!(TileId::containing(p.lon, p.lat), Some(new));
    assert!(Arc::ptr_eq(&ctx.job(new).unwrap(), &job) && fx.server.gets(new) == 1, "crossing the border asks for nothing again");
    assert!(!g.terrain.gen.tiles.contains(new) && !ctx.is_ready(new));
    assert!(g.sim.truth_pose().speed > 3.0, "the rover is on its way");

    // the download goes on: while the tile is extracted and converted the ground is the old one and it never shows a half tile.
    // From here the game is played at the pace of real time, as it is: the ground is built in a second or two while the rover drives.
    let (cmds0, hist0, earth0) = (commands(&g), signature(&g.sim.history), g.sim.earth_time());
    fx.server.open(new);
    let mut stages = Vec::new();
    let (old, after, p) = play_at_real_pace_until_taken_in(&mut g, new, &|| format!("{} ({})", job.label(), job.message()), |g| {
        if ctx.is_ready(new) {
            assert!(ctx.tile_dir(new).join("ov.jxl").is_file() && ctx.tile_dir(new).join(MANIFEST).is_file() && ctx.tile_dir(new).join("c_0_0.jxl").is_file(), "a tile is seen whole or not at all");
        } else {
            assert!(!ctx.tile_dir(new).exists(), "a tile that is not whole is not there");
            assert!(!g.terrain.gen.tiles.contains(new));
        }
        if stages.last() != Some(&job.stage()) {
            stages.push(job.stage());
        }
    });
    assert!(stages.contains(&Stage::Download) && job.stage() == Stage::Done, "{:?} {}", stages, job.label());
    assert!(g.prefetch.is_empty() && g.downloads().is_empty(), "the tile is no longer being fetched");
    assert_eq!(fx.server.gets(new), 1);
    ground_after_an_arrival(&g, &old, &after, p, 0.25);
    // the game was not reset: the same commands, the same telemetry so far, the clocks ran on
    let cmds1 = commands(&g);
    assert_eq!(cmds1[..cmds0.len()], cmds0[..]);
    let hist1 = signature(&g.sim.history);
    assert!(hist1.len() >= hist0.len() && hist1[..hist0.len()] == hist0[..], "the telemetry that was recorded is the same");
    assert!(g.sim.earth_time() > earth0 && g.sim.game_over().is_none());
    assert!(!matches!(g.sim.cmds.iter().find(|c| c.id == id).map(|c| c.truth_state().clone()), Some(crate::sim::CmdState::Aborted(_))), "the drive was not stopped");
    assert!(g.toast_text().is_none_or(|t| !t.contains("failed")));

    // the rover drives on into the ground that has the new imagery in it and is not stopped by it
    for _ in 0..120 {
        g.update(1.0);
    }
    assert!(g.sim.game_over().is_none() && !matches!(g.sim.cmds.iter().find(|c| c.id == id).map(|c| c.truth_state().clone()), Some(crate::sim::CmdState::Aborted(_))));
    assert!(fx.leftovers().is_empty(), "{:?}", fx.leftovers());
    (g, old, after)
}

#[test]
fn a_rover_that_stands_still_keeps_its_pose_to_the_last_digit_when_imagery_arrives() {
    let Some(fx) = Fx::new("flow_standing") else { return };
    fx.have(A, &checker(70, 190, 3));
    fx.serve(B, &checker(190, 70, 3));
    let (lon, lat) = destination(LON, -4.0, 180.0, 60.0);
    let mut g = fx.game(lon, lat, 0.0);
    let ctx = fx.ctx();
    let pose = |g: &Game| {
        let p = g.sim.truth_pose();
        [p.lon, p.lat, p.alt as f64, p.heading as f64, p.pitch as f64, p.roll as f64, p.speed as f64]
    };
    let first = pose(&g);
    let (cmds0, hist0) = (commands(&g), signature(&g.sim.history));
    assert!(play_until(&mut g, 0.5, 120, |g| g.terrain.gen.tiles.contains(B)), "the tile arrives and is worked in: {:?}", ctx.job(B).map(|j| j.label()));
    assert_eq!(pose(&g), first, "a rover that stands still stays where it is, as it is");
    assert!(ctx.job(B).is_some_and(|j| j.stage() == Stage::Done));
    assert_eq!(commands(&g), cmds0);
    let hist1 = signature(&g.sim.history);
    assert_eq!(hist1[..hist0.len()], hist0[..]);
    // and the rover does not move afterwards either
    for _ in 0..60 {
        g.update(1.0);
    }
    assert_eq!(pose(&g)[..6], first[..6]);
}

#[test]
fn a_download_that_fails_is_shown_with_its_next_try_and_is_not_asked_for_again_before_then() {
    let Some(fx) = Fx::new("flow_failure") else { return };
    fx.have(A, &checker(70, 190, 3));
    fx.serve(B, &checker(190, 70, 3));
    fx.server.set(B, Mode::Status(404));
    let (lon, lat) = destination(LON, -4.0, 180.0, 400.0);
    let mut g = fx.game(lon, lat, 0.0);
    let ctx = fx.ctx();
    g.update(0.5);
    let first = ctx.job(B).expect("the tile is asked for");
    // a small step: the retry is counted from the ask in the game's own time, which must not run far ahead of the real one while a loaded machine is slow to refuse
    assert!(play_until(&mut g, 0.01, 60, |_| first.stage() == Stage::Failed), "the refusal is noticed: {}", first.label());
    let asked = fx.server.hits().len();
    assert!(asked > 0, "the server was asked");
    let shown = g.downloads();
    assert!(shown.len() == 1 && shown[0].0 == B && shown[0].1.starts_with("failed: ") && (shown[0].1.ends_with("asks again in 10 min") || shown[0].1.ends_with("asks again in 9 min")), "{:?}", shown);
    assert!(!ctx.is_ready(B) && !g.terrain.gen.tiles.contains(B) && g.sim.game_over().is_none() && !g.rebuilding(), "the game goes on with what it has");

    // the ten minutes (of the game's real time, which the clocks of the game follow) are nearly over: nothing was asked for,
    // the game stayed quick and its clocks ran
    let (play0, earth0, steps) = (g.play_t, g.sim.earth_time(), ((590.0 - g.real_t) / 10.0).ceil() as usize);
    let slowest = play(&mut g, 10.0, steps);
    assert!((590.0..600.0).contains(&g.real_t), "{}", g.real_t);
    assert!(slowest < Duration::from_secs(2), "an update took {:?}", slowest);
    assert!((g.play_t - play0 - 10.0 * steps as f64).abs() < 1e-6 && (g.sim.earth_time() - earth0 - 10.0 * steps as f64).abs() < 1e-3);
    assert_eq!(fx.server.hits().len(), asked, "nothing is asked for before the ten minutes are over");
    assert!(Arc::ptr_eq(&ctx.job(B).unwrap(), &first), "the job that failed is the one that is shown: {} / {}", ctx.job(B).unwrap().label(), first.label());
    assert!(g.downloads()[0].1.ends_with("asks again in 1 min"), "{:?}", g.downloads());

    // the server is well again: the next try goes through and the tile is worked in
    fx.server.set(B, Mode::Normal);
    play(&mut g, 10.0, 3);
    let second = ctx.job(B).unwrap();
    assert!(!Arc::ptr_eq(&second, &first) && second.stage() != Stage::Failed, "a new job: {}", second.label());
    assert!(play_until(&mut g, 0.5, 120, |g| g.terrain.gen.tiles.contains(B)), "the tile arrives: {}", second.label());
    assert!(second.stage() == Stage::Done && g.downloads().is_empty());
    assert!(fx.server.hits().len() > asked && fx.leftovers().is_empty(), "{:?}", fx.leftovers());
}

/// What the badge of the background work says on the message line of every page, which is a button to the list of the
/// SYSTEM page (F6) exactly while something runs.
fn badge(g: &mut Game) -> Option<String> {
    let prefs = crate::prefs::Prefs::default();
    let mut canvas = crate::gfx::Canvas::new(crate::gfx::W, crate::gfx::H);
    let mut ui = crate::ui::Ui::default();
    let mut d = crate::pages::Draw { c: &mut canvas, ui: &mut ui, prefs: &prefs, frame: 0, t: 0.0 };
    crate::pages::frame(&mut d, g);
    let r = crate::pages::busy_rect(g.paused);
    let button = ui.hits.iter().any(|h| h.rect == r && h.act == crate::ui::Act::Key(crate::ui::Key::F(6), crate::ui::Mods::NONE));
    let text = crate::pages::busy_badge(&g.background_jobs()).map(|b| b.0);
    assert_eq!(button, text.is_some(), "the badge is a button exactly while something runs: {:?}", text);
    text
}

#[test]
fn a_tile_that_takes_long_to_convert_shows_each_stage_while_the_game_stays_quick_and_keeps_its_ground() {
    let Some(fx) = Fx::new("flow_slow") else { return };
    fx.have(A, &checker(70, 190, 3));
    // noise does not compress: the encoder needs seconds for a tile of this size
    fx.serve_sized(B, 2048, 0, &noise);
    let (lon, lat) = destination(LON, -4.0, 180.0, 400.0);
    let mut g = fx.game(lon, lat, 0.0);
    let ctx = fx.ctx();
    let before = g.sim.ground().clone();
    g.update(0.5);
    let job = ctx.job(B).expect("the tile is asked for");
    let (mut samples, mut slowest, t0) = (Vec::<(Stage, f32)>::new(), Duration::ZERO, Instant::now());
    // every page tells that the tile is being made in the background, and in which stage it is
    let mut told = Vec::<Stage>::new();
    while !g.terrain.gen.tiles.contains(B) {
        assert!(t0.elapsed() < Duration::from_secs(240), "the tile was not worked in: {} ({})", job.label(), job.message());
        assert_ne!(job.stage(), Stage::Failed, "{}", job.message());
        samples.push((job.stage(), job.fraction()));
        if job.stage() == Stage::Convert {
            assert!(job.label().starts_with("converting to JPEG XL "), "{}", job.label());
        }
        let (s0, text, s1) = (job.stage(), badge(&mut g), job.stage());
        if s0 == s1 && !job.is_finished() {
            let word = match s0 {
                Stage::Download => "downloading",
                Stage::Extract => "unpacking",
                Stage::Convert => "converting",
                _ => "queued",
            };
            let text = text.expect("a tile that is being made has its badge");
            assert!(text.starts_with(&format!("DATA: CTX {} {} ", B.name(), word)), "{} ({:?})", text, s0);
            if told.last() != Some(&s0) {
                told.push(s0);
            }
        }
        if !ctx.is_ready(B) {
            assert!(Arc::ptr_eq(g.sim.ground(), &before) && !ctx.tile_dir(B).exists() && !g.rebuilding(), "until the tile is whole the ground is the one the rover has");
        }
        let t = Instant::now();
        g.update(0.05);
        slowest = slowest.max(t.elapsed());
        std::thread::sleep(Duration::from_millis(10));
    }
    assert!(slowest < Duration::from_secs(2), "an update took {:?} while the tile was converted", slowest);
    let stages: Vec<Stage> = samples.iter().map(|s| s.0).fold(Vec::new(), |mut v, s| {
        if v.last() != Some(&s) {
            v.push(s);
        }
        v
    });
    assert!(stages.contains(&Stage::Convert), "the stages that were seen: {:?}", stages);
    assert!(told.contains(&Stage::Convert), "the badge told of the conversion: {:?}", told);
    assert!(g.background_jobs().iter().all(|(t, _)| *t != B), "the tile that is in is no longer made");
    assert!(badge(&mut g).is_none_or(|t| !t.contains(&B.name())));
    let order = |s: &Stage| [Stage::Idle, Stage::Download, Stage::Extract, Stage::Convert, Stage::Done].iter().position(|x| x == s).unwrap();
    assert!(stages.windows(2).all(|w| order(&w[0]) < order(&w[1])), "the stages follow each other: {:?}", stages);
    // within a stage the progress only grows (the first and last look of a stage may be torn by the switch to the next one)
    for stage in [Stage::Download, Stage::Convert] {
        let run: Vec<f32> = samples.windows(3).filter(|w| w[0].0 == stage && w[1].0 == stage && w[2].0 == stage).map(|w| w[1].1).collect();
        assert!(run.windows(2).all(|w| w[1] >= w[0] - 1e-6), "the progress of {:?} went back: {:?}", stage, run);
    }
    assert_eq!(job.stage(), Stage::Done);
    assert!(fx.leftovers().is_empty(), "{:?}", fx.leftovers());
}

#[test]
fn offline_a_missing_tile_is_told_once_nothing_is_downloaded_and_a_tile_that_appears_is_worked_in() {
    let Some(fx) = Fx::new("flow_offline") else { return };
    fx.have(A, &checker(70, 190, 3));
    fx.serve(B, &checker(190, 70, 3));
    fx.ctx().set_offline(true);
    let (lon, lat) = destination(LON, -4.0, 180.0, 400.0);
    let mut g = fx.game(lon, lat, 0.0);
    let ctx = fx.ctx();
    g.update(0.5);
    assert!(g.toast_text().is_some_and(|t| t.contains("E136_N-04") && t.contains("(offline)") && t.contains("232 m map")), "{:?}", g.toast_text());
    g.toast = None;
    play(&mut g, 2.0, 100);
    assert!(g.toast_text().is_none(), "it is told once: {:?}", g.toast_text());
    assert!(fx.server.hits().is_empty() && ctx.job(B).is_none(), "nothing is asked for and no job is made");
    assert_eq!(g.downloads(), vec![(B, "offline: not downloaded, the 232 m map is used".to_string())]);
    assert!(!g.terrain.gen.tiles.contains(B) && g.sim.game_over().is_none());

    // another program puts the tile there: the game finds it and works it in
    install(&CtxStore::new(&fx.dir), &fx.dir, B, PX, PX, &checker(190, 70, 3));
    assert!(play_until(&mut g, 0.5, 60, |g| g.terrain.gen.tiles.contains(B)), "the tile that was put there is found");
    assert!(g.downloads().is_empty() && fx.server.hits().is_empty());
}

#[test]
fn crossing_the_border_back_and_forth_asks_for_the_tile_once_and_the_one_job_serves_every_crossing() {
    let Some(fx) = Fx::new("flow_back_forth") else { return };
    fx.have(A, &checker(70, 190, 3));
    let len = fx.serve(B, &checker(190, 70, 3));
    fx.server.set(B, Mode::Gate { after: len / 2 });
    let (lon, lat) = destination(LON, -4.0, 180.0, 400.0);
    let mut g = fx.game(lon, lat, 0.0);
    let ctx = fx.ctx();
    g.update(0.5);
    let job = ctx.job(B).expect("the tile is asked for");
    // north across the border, back south across it, and north across it again
    let north = destination(lon, lat, 0.0, 1_000.0);
    g.sim.send_drive(vec![north, (lon, lat), north], 4.0).unwrap();
    let (mut crossings, mut north_side) = (0, false);
    assert!(
        play_until(&mut g, 1.0, 600, |g| {
            let now = north_of_border(g, 0.0);
            if now != north_side {
                crossings += 1;
                north_side = now;
            }
            crossings >= 3 && g.sim.truth_pose().speed < 0.05
        }),
        "the rover crossed {} times",
        crossings
    );
    assert_eq!(crossings, 3, "north, south and north again");
    assert!(Arc::ptr_eq(&ctx.job(B).unwrap(), &job) && job.stage() == Stage::Download, "{}", job.label());
    assert_eq!(fx.server.gets(B), 1, "one download for all the crossings");
    assert_eq!(g.prefetch.len(), 1, "one tile is being fetched: {:?}", g.downloads());
    assert!(!g.terrain.gen.tiles.contains(B) && g.sim.game_over().is_none());

    fx.server.open(B);
    assert!(play_until(&mut g, 0.5, 120, |g| g.terrain.gen.tiles.contains(B)), "the tile arrives: {}", job.label());
    assert!(job.stage() == Stage::Done && fx.server.gets(B) == 1 && g.downloads().is_empty());
}

#[test]
fn at_a_four_tile_junction_the_tile_under_the_rover_is_fetched_before_the_ones_that_were_asked_for_earlier() {
    let (lon, lat) = offset(140.0, -4.0, -300.0, -300.0);
    let Some(fx) = Fx::at("flow_junction", lon, lat) else { return };
    fx.have(A, &checker(70, 190, 3));
    let len = fx.serve(C, &checker(120, 150, 3));
    fx.serve(B, &checker(190, 70, 3));
    fx.serve(D, &checker(60, 200, 3));
    // the download that begins first waits half way: the others wait for their turn behind it
    fx.server.set(C, Mode::Gate { after: len / 2 });
    let mut g = fx.game(lon, lat, 45.0);
    let ctx = fx.ctx();
    assert_eq!(TileId::containing(lon, lat), Some(A));
    // (tiles that are asked for at the same moment begin in no fixed order, so the first of them is asked for before the others)
    let first = ctx.ensure(C);
    wait_for("the first download begins", 60, &|| fx.server.gets(C) == 1 && first.stage() == Stage::Download);
    let (second, third) = (ctx.ensure(B), ctx.ensure(D));
    // the game asks for what it needs around the rover: the tiles that are being fetched are joined, none is started twice
    g.update(0.5);
    assert!(Arc::ptr_eq(&ctx.job(C).unwrap(), &first) && Arc::ptr_eq(&ctx.job(B).unwrap(), &second) && Arc::ptr_eq(&ctx.job(D).unwrap(), &third));
    assert_eq!(g.prefetch.len(), 3, "{:?}", g.downloads());
    play(&mut g, 0.5, 20);
    assert_eq!((fx.server.gets(B), fx.server.gets(D)), (0, 0), "the others wait for their turn: {} / {}", second.label(), third.label());
    assert!(second.label().starts_with("waiting") && third.label().starts_with("waiting"), "{} / {}", second.label(), third.label());

    // the rover drives across the junction and stops on the tile that is across it from where it began
    g.sim.send_drive(vec![destination(lon, lat, 45.0, 850.0)], 4.0).unwrap();
    assert!(play_until(&mut g, 1.0, 600, |g| { TileId::containing(g.sim.truth_pose().lon, g.sim.truth_pose().lat) == Some(D) && g.sim.truth_pose().speed < 0.05 }), "the rover is on {}", D.name());
    play(&mut g, 1.0, 10);
    assert_eq!(fx.server.order(), vec![C.name()], "the download that runs is not stopped, and no other has started");
    assert!(third.label().starts_with("waiting: the tile under the rover goes first") || third.label().starts_with("waiting for another download"), "{}", third.label());

    // it goes on: the tile under the rover comes next, then the one that was asked for before it
    fx.server.open(C);
    assert!(play_until(&mut g, 0.5, 180, |g| [B, C, D].iter().all(|t| g.terrain.gen.tiles.contains(*t))), "all of them arrive: {:?}", g.downloads());
    assert_eq!(fx.server.order(), vec![C.name(), D.name(), B.name()], "the order the downloads were started in");
    assert!([B, C, D].iter().all(|t| ctx.job(*t).is_some_and(|j| j.stage() == Stage::Done)) && g.downloads().is_empty());
    assert!(g.sim.game_over().is_none() && fx.leftovers().is_empty(), "{:?}", fx.leftovers());
}

#[test]
fn across_the_antimeridian_the_tile_that_arrives_is_the_one_on_the_other_side_and_nothing_shifts() {
    let (lon, lat) = offset(180.0, -2.0, -400.0, 0.0);
    let Some(fx) = Fx::at("flow_antimeridian", lon, lat) else { return };
    assert_eq!((TileId::containing(lon, lat), TileId::containing(180.0, lat), TileId::containing(-179.9999, lat)), (Some(WEST_OF_180), Some(EAST_OF_180), Some(EAST_OF_180)));
    let (g, old, after) = arrival_while_driving(&fx, WEST_OF_180, EAST_OF_180, (lon, lat), 90.0, &|g| east_of_180(g) > 150.0);
    assert!(g.terrain.gen.tiles.contains(WEST_OF_180) && g.terrain.gen.tiles.contains(EAST_OF_180));
    // the two sides of the antimeridian are one place: positions, heights and the map frame do not jump
    let world = &g.terrain.gen.world;
    let (a, b) = (world.to_xy(179.9999, -2.0), world.to_xy(-179.9999, -2.0));
    assert!((a.0 - b.0).abs() < 30.0 && (a.1 - b.1).abs() < 1.0, "{:?} {:?}", a, b);
    for ground in [&old, &after] {
        for k in 0..5 {
            let la = -2.0 + 0.00001 * k as f64;
            let (w, e) = ((ground.to_xy(179.999_999, la)), ground.to_xy(-179.999_999, la));
            let (hw, he) = (ground.height_at(w.0, w.1, 0.5), ground.height_at(e.0, e.1, 0.5));
            assert!((hw - he).abs() < 0.5, "the ground is {} m higher on the east side of the antimeridian than 12 cm west of it (latitude {})", he - hw, la);
        }
    }
}

#[test]
fn a_paused_game_takes_in_nothing_and_its_clocks_stand_still_while_the_tile_is_made_and_it_is_worked_in_when_the_game_goes_on() {
    let Some(fx) = Fx::new("flow_pause") else { return };
    fx.have(A, &checker(70, 190, 3));
    // The compressed noise alone can fit in curl’s output buffer on FreeBSD. Gate a real partial file.
    let len = fx.serve_sized(B, 2048, 400_000, &noise);
    fx.server.set(B, Mode::Gate { after: len / 2 });
    let (lon, lat) = destination(LON, -4.0, 180.0, 400.0);
    let mut g = fx.game(lon, lat, 0.0);
    let ctx = fx.ctx();
    g.update(0.5);
    let job = ctx.job(B).expect("the tile is asked for");
    assert!(play_until(&mut g, 0.5, 60, |_| fx.server.gets(B) == 1 && job.stage() == Stage::Download && job.done.load(Ordering::Relaxed) > 0), "{}", job.label());

    // paused in the middle of the download: the tile goes through all its stages in the store while the game stands still
    g.paused = true;
    let (earth0, play0, real0, ground0) = (g.sim.earth_time(), g.play_t, g.real_t, g.sim.ground().clone());
    let (cmds0, hist0) = (commands(&g), signature(&g.sim.history));
    fx.server.open(B);
    let (mut stages, t0) = (Vec::new(), Instant::now());
    while job.stage() != Stage::Done {
        assert!(t0.elapsed() < Duration::from_secs(180), "{} ({})", job.label(), job.message());
        assert_ne!(job.stage(), Stage::Failed, "{}", job.message());
        if stages.last() != Some(&job.stage()) {
            stages.push(job.stage());
        }
        g.update(0.25);
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(stages.contains(&Stage::Convert), "{:?}", stages);
    play(&mut g, 1.0, 40);
    assert!(ctx.is_ready(B) && !g.tiles.view().contains(B), "the tile is here and a game that is paused does not take it in");
    assert!(!g.terrain.gen.tiles.contains(B) && Arc::ptr_eq(g.sim.ground(), &ground0) && !g.rebuilding());
    assert!(g.real_t > real0 + 10.0 && g.play_t == play0 && g.sim.earth_time() == earth0, "the clocks of a paused game stand still");
    assert!(commands(&g) == cmds0 && signature(&g.sim.history) == hist0);

    // the game goes on and builds the ground for the tile; it is paused again while the ground is built
    g.paused = false;
    assert!(play_until(&mut g, 0.5, 30, |g| g.rebuilding()), "the ground is built for the tile");
    g.paused = true;
    let t0 = Instant::now();
    while !g.rebase.as_ref().is_some_and(|j| j.done.load(Ordering::Acquire)) {
        assert!(t0.elapsed() < Duration::from_secs(60), "the ground is not built");
        std::thread::sleep(Duration::from_millis(50));
    }
    play(&mut g, 1.0, 20);
    assert!(g.rebuilding() && !g.terrain.gen.tiles.contains(B), "a paused game does not put in use the ground that was built meanwhile");
    g.paused = false;
    assert!(play_until(&mut g, 0.5, 30, |g| g.terrain.gen.tiles.contains(B)), "the ground is put in use when the game goes on");
    assert!(g.sim.earth_time() > earth0 && g.sim.game_over().is_none() && fx.server.gets(B) == 1);
    assert!(fx.leftovers().is_empty(), "{:?}", fx.leftovers());
}

#[test]
fn leaving_saving_and_loading_while_a_tile_is_fetched_share_one_job_and_the_game_that_comes_after_has_the_tile_around_the_ground_it_was_saved_on() {
    let Some(fx) = Fx::new("flow_ownership") else { return };
    fx.have(A, &checker(70, 190, 3));
    let len = fx.serve(B, &checker(190, 70, 3));
    fx.server.set(B, Mode::Gate { after: len / 2 });
    let (lon, lat) = destination(LON, -4.0, 180.0, 100.0);
    let mut g = fx.game(lon, lat, 0.0);
    let ctx = fx.ctx();
    g.update(0.5);
    let job = ctx.job(B).expect("the tile is asked for");
    assert!(play_until(&mut g, 0.5, 60, |_| fx.server.gets(B) == 1 && job.stage() == Stage::Download && job.done.load(Ordering::Relaxed) > 0), "{}", job.label());

    // the rover drives into the tile that is not here, and the game is saved there
    g.sim.send_drive(vec![destination(lon, lat, 0.0, 400.0)], 4.0).unwrap();
    assert!(play_until(&mut g, 1.0, 600, |g| north_of_border(g, 120.0)), "the rover is on the tile");
    let (saved, at) = (g.sim.state(), g.sim.truth_pose());
    assert!(!ctx.is_ready(B) && !g.terrain.gen.tiles.contains(B));

    // leaving the game does not stop what it asked for
    drop(g);
    std::thread::sleep(Duration::from_millis(500));
    assert!(Arc::ptr_eq(&ctx.job(B).unwrap(), &job) && job.stage() == Stage::Download && fx.server.gets(B) == 1, "{}", job.label());

    // loading the saved game puts the rover on a tile that is not here: the loading waits for the job that is running,
    // and gives it up without stopping it
    let first = session::start(fx.assets.clone(), Request::Resume(Box::new(saved.clone())));
    wait_for("the loading joins the job", 60, &|| first.ctx.lock().unwrap().as_ref().is_some_and(|(t, p)| *t == B && Arc::ptr_eq(p, &job)));
    first.cancel.store(true, Ordering::Relaxed);
    wait_for("the loading ends", 60, &|| first.is_finished());
    assert!(matches!(first.take(), Some(Err(e)) if e == "cancelled"));
    std::thread::sleep(Duration::from_millis(500));
    assert!(Arc::ptr_eq(&ctx.job(B).unwrap(), &job) && job.stage() == Stage::Download && fx.server.gets(B) == 1, "the download the game asked for goes on: {}", job.label());

    // loading it again, the tile comes while the loading waits: the game has the tile, but it was saved on a ground without
    // it, so the tile arrives where the rover is and the ground under the wheels is the one it was saved on
    let (slon, slat) = (saved.lon, saved.lat);
    let second = session::start(fx.assets.clone(), Request::Resume(Box::new(saved)));
    wait_for("the loading joins the job again", 60, &|| second.ctx.lock().unwrap().is_some());
    fx.server.open(B);
    wait_for("the game loads", 120, &|| second.is_finished());
    let g = Game::new(fx.assets.clone(), second.take().expect("a result").expect("the game loads"));
    let tiles = &g.terrain.gen.tiles;
    assert!(tiles.contains(A) && tiles.contains(B));
    let fresh: Vec<(TileId, f64, f64)> = tiles.fresh().iter().map(|f| (f.tile, f.lon, f.lat)).collect();
    assert_eq!(fresh, vec![(B, slon, slat)]);
    assert!(Arc::ptr_eq(&g.tiles.view(), tiles), "the game's set is the one its ground was made from");
    let p = g.sim.truth_pose();
    assert!(dist_bearing(at.lon, at.lat, p.lon, p.lat).0 < 1.0, "the rover is where it was saved");
    assert_eq!(fx.server.gets(B), 1, "one download for the game, the saves and the loadings");
    assert!(job.stage() == Stage::Done && fx.leftovers().is_empty(), "{:?}", fx.leftovers());
}

#[test]
fn quitting_while_a_tile_downloads_keeps_what_was_fetched_and_the_next_run_goes_on_from_there() {
    let Some(mut fx) = Fx::new("flow_quit_download") else { return };
    fx.have(A, &checker(70, 190, 3));
    let len = fx.serve(B, &checker(190, 70, 3));
    fx.server.set(B, Mode::Gate { after: len / 2 });
    let (lon, lat) = destination(LON, -4.0, 180.0, 400.0);
    let mut g = fx.game(lon, lat, 0.0);
    let ctx = fx.ctx();
    g.update(0.5);
    let job = ctx.job(B).expect("the tile is asked for");
    assert!(play_until(&mut g, 0.5, 60, |_| fx.server.gets(B) == 1 && job.stage() == Stage::Download && job.done.load(Ordering::Relaxed) > 50_000), "{}", job.label());

    // quitting: the download is stopped, what was fetched stays, nothing else does
    drop(g);
    let t = Instant::now();
    ctx.shutdown(crate::ctx::SHUTDOWN_WAIT);
    assert!(t.elapsed() < Duration::from_secs(5) && job.stage() == Stage::Failed, "{:?} {}", t.elapsed(), job.label());
    assert_eq!(fx.leftovers(), vec!["MurrayLab_GlobalCTXMosaic_V01_E136_N-04.zip.part".to_string()]);
    assert!(std::fs::metadata(fx.dir.join("_work/MurrayLab_GlobalCTXMosaic_V01_E136_N-04.zip.part")).unwrap().len() > 0 && !ctx.is_ready(B));

    // the next run asks for the rest of the file, not for all of it, and the tile arrives
    fx.reopen();
    fx.server.open(B);
    let mut g = fx.game(lon, lat, 0.0);
    assert!(play_until(&mut g, 0.5, 120, |g| g.terrain.gen.tiles.contains(B)), "the tile arrives: {:?}", g.downloads());
    let gets: Vec<_> = fx.server.hits().into_iter().filter(|h| !h.head && h.tile == B.name()).collect();
    assert!(gets.len() == 2 && gets[0].from == 0 && gets[1].from > 0, "the second try goes on from where the first stopped: {:?}", gets);
    assert!(fx.leftovers().is_empty(), "{:?}", fx.leftovers());
}

#[test]
fn quitting_while_a_tile_converts_leaves_nothing_half_made_and_the_next_run_converts_the_file_it_has() {
    let Some(mut fx) = Fx::new("flow_quit_convert") else { return };
    fx.have(A, &checker(70, 190, 3));
    fx.serve_sized(B, 2048, 0, &noise);
    let (lon, lat) = destination(LON, -4.0, 180.0, 400.0);
    let mut g = fx.game(lon, lat, 0.0);
    let ctx = fx.ctx();
    g.update(0.5);
    let job = ctx.job(B).expect("the tile is asked for");
    assert!(play_until(&mut g, 0.1, 120, |_| job.stage() == Stage::Convert || job.stage() == Stage::Failed), "{}", job.label());
    assert_eq!(job.stage(), Stage::Convert, "{}", job.message());

    // quitting while the encoders work: they are stopped and what they made is removed, the file that was fetched stays
    drop(g);
    ctx.shutdown(crate::ctx::SHUTDOWN_WAIT);
    assert_eq!(job.stage(), Stage::Failed);
    assert_eq!(fx.leftovers(), vec!["MurrayLab_GlobalCTXMosaic_V01_E136_N-04.zip".to_string()]);
    assert!(!ctx.is_ready(B) && !ctx.tile_dir(B).exists());

    // the next run converts that file and downloads nothing
    fx.reopen();
    let mut g = fx.game(lon, lat, 0.0);
    assert!(play_until(&mut g, 0.5, 180, |g| g.terrain.gen.tiles.contains(B)), "the tile arrives: {:?}", g.downloads());
    assert_eq!(fx.server.gets(B), 1, "the file that was whole is not fetched again");
    assert!(fx.leftovers().is_empty(), "{:?}", fx.leftovers());
}

#[test]
fn a_ground_that_was_built_for_a_tile_taken_in_far_from_the_rover_is_never_put_in_use_and_the_one_built_at_the_rover_is() {
    let Some(fx) = Fx::new("flow_guard") else { return };
    // the rover stands on the tile that arrives, on the fallback: the tile in full would change the ground under it
    let mut g = on_the_fallback_of_b(&fx);
    fx.have(B, &checker(190, 70, 3));
    let p0 = g.sim.truth_pose();
    let far = destination(p0.lon, p0.lat, 90.0, 450.0);
    let world = |g: &Game| {
        let p = g.sim.truth_pose();
        crate::game::build_world(&fx.assets, g.tiles.view(), g.sim.chaos, (g.terrain.gen.world.lon0, g.terrain.gen.world.lat0), p.lon, p.lat).expect("the ground is built")
    };
    // taken in 450 m from the rover: the ground of that arrival is not put in use, the place is moved to the rover and the
    // ground built again; however often that comes out wrong (the rover turns, stops or is faster than the guess), the ground
    // under the rover never changes, and after the third try in a row the next one waits a little longer each time
    assert_eq!(g.tiles.take_in(far.0, far.1), vec![B]);
    let (ground0, before) = (g.sim.ground().clone(), ground_around(&g, NEAR));
    for tries in 1..=6u32 {
        g.tiles.reanchor(&[B], far.0, far.1);
        let built = world(&g);
        g.inject_finished_rebase(built, g.sim.ground_gen());
        g.update(0.1);
        assert_eq!(g.guard_tries, tries);
        assert!(Arc::ptr_eq(g.sim.ground(), &ground0) && !g.terrain.gen.tiles.contains(B) && g.refresh_terrain, "try {}: the ground that was built is not put in use", tries);
        let anchor = g.tiles.view().fresh()[0];
        let p = g.sim.truth_pose();
        assert!(dist_bearing(anchor.lon, anchor.lat, p.lon, p.lat).0 < 1.0, "the place moves to where the rover is");
        let wait = g.rebase_retry_at - g.real_t;
        if tries < 3 {
            assert!(wait <= 0.0, "try {}: built again at once ({} s)", tries, wait);
        } else {
            assert!(wait > 0.0 && wait <= 20.0 + 1e-9, "try {}: the next try waits {} s", tries, wait);
        }
        g.refresh_terrain = false;
    }
    assert_eq!(ground_around(&g, NEAR), before, "nothing changed under the wheels");
    assert!(g.sim.game_over().is_none());

    // a ground with the arrival and no place for it at all (a place forgotten while the rover was away) would have the tile in
    // full under the rover: it is not put in use either, and the arrival is given the place of the rover again
    let tries = g.guard_tries;
    let p = g.sim.truth_pose();
    let bare = Arc::new(crate::ctx::TileSet::from_parts(g.tiles.view().sorted(), Vec::new()));
    let built = crate::game::build_world(&fx.assets, bare, g.sim.chaos, (g.terrain.gen.world.lon0, g.terrain.gen.world.lat0), p.lon, p.lat).expect("the ground is built");
    g.inject_finished_rebase(built, g.sim.ground_gen());
    g.update(0.1);
    assert_eq!(g.guard_tries, tries + 1);
    assert!(Arc::ptr_eq(g.sim.ground(), &ground0) && !g.terrain.gen.tiles.contains(B) && g.refresh_terrain);
    let anchor = g.tiles.view().fresh()[0];
    let p = g.sim.truth_pose();
    assert!(anchor.tile == B && dist_bearing(anchor.lon, anchor.lat, p.lon, p.lat).0 < 1.0, "{:?}", anchor);
    assert_eq!(ground_around(&g, NEAR), before, "nothing changed under the wheels");
    g.refresh_terrain = false;

    // the ground built with the arrival at the rover is put in use, and the ground under the rover is what it was
    let built = world(&g);
    g.inject_finished_rebase(built, g.sim.ground_gen());
    g.update(0.1);
    assert!(g.terrain.gen.tiles.contains(B) && g.guard_tries == 0 && !Arc::ptr_eq(g.sim.ground(), &ground0));
    assert_eq!(ground_around(&g, NEAR), before, "the arrival leaves the ground under the wheels as it was");
    assert!(g.sim.game_over().is_none());
}

#[test]
fn stale_grounds_for_an_arrival_while_the_rover_turns_and_brakes_on_it_never_change_its_ground_and_the_drive_goes_on() {
    let Some(fx) = Fx::new("flow_guard_driving") else { return };
    let mut g = on_the_fallback_of_b(&fx);
    fx.have(B, &checker(190, 70, 3));
    let p0 = g.sim.truth_pose();
    let far = destination(p0.lon, p0.lat, 90.0, 450.0);
    assert_eq!(g.tiles.take_in(far.0, far.1), vec![B]);
    // a way with two corners on the tile that arrives: the rover slows down and turns at each
    let way = vec![offset(p0.lon, p0.lat, 0.0, 25.0), offset(p0.lon, p0.lat, 25.0, 25.0), offset(p0.lon, p0.lat, 25.0, 0.0)];
    let id = g.sim.send_drive(way, 6.0).unwrap();
    assert!(play_until(&mut g, 5.0, 120, |g| g.sim.truth_pose().speed > 0.3), "the rover drives");
    let dts = [0.05, 0.3, 0.12, 0.25, 0.07, 0.2];
    let mut turned = 0.0f64;
    for (i, dt) in dts.iter().enumerate() {
        let ground = g.sim.ground().clone();
        g.tiles.reanchor(&[B], far.0, far.1);
        let p = g.sim.truth_pose();
        let built = crate::game::build_world(&fx.assets, g.tiles.view(), g.sim.chaos, g.sim.ground().origin(), p.lon, p.lat).unwrap();
        g.inject_finished_rebase(built, g.sim.ground_gen());
        g.update(*dt);
        assert_eq!(g.guard_tries, i as u32 + 1);
        assert!(Arc::ptr_eq(g.sim.ground(), &ground) && !g.terrain.gen.tiles.contains(B), "stale ground {} was put in use", i + 1);
        g.refresh_terrain = false;
        // the rover drives on in uneven steps between the stale grounds
        for k in 0..25 {
            let h0 = g.sim.truth_pose().heading;
            g.update(dts[(i + k) % dts.len()]);
            turned = turned.max(crate::util::wrap180((g.sim.truth_pose().heading - h0) as f64).abs());
            assert!(Arc::ptr_eq(g.sim.ground(), &ground), "the ground changed while the rover drove");
        }
    }
    assert!(g.sim.game_over().is_none());

    // then the game goes on by itself: the arrival is worked in near the rover, the ground around the wheels is what it was,
    // and the drive is finished
    g.refresh_terrain = true;
    let (old, after, p) = play_at_real_pace_until_taken_in(&mut g, B, &|| "a stale arrival".to_string(), |_| {});
    ground_after_an_arrival(&g, &old, &after, p, 0.1);
    let done = |g: &mut Game| g.sim.cmds.iter().find(|c| c.id == id).is_some_and(|c| matches!(c.truth_state(), crate::sim::CmdState::Completed));
    assert!(play_until(&mut g, 0.5, 120, done), "the drive goes on and ends: {:?}", g.sim.cmds.iter().map(|c| c.truth_state().clone()).collect::<Vec<_>>());
    assert!(turned > 1.0 && g.sim.game_over().is_none(), "the rover turned ({} degrees in a step) and is well", turned);
}

#[test]
fn a_game_saved_after_a_tile_arrived_at_the_rover_and_loaded_drives_on_the_ground_of_the_one_that_went_on() {
    let Some(fx) = Fx::new("flow_save_arrival") else { return };
    let mut g = on_the_fallback_of_b(&fx);
    let before = ground_around(&g, NEAR);
    fx.have(B, &checker(190, 70, 3));
    assert!(play_until(&mut g, 0.02, 120, |g| g.terrain.gen.tiles.contains(B)), "the tile is worked in");
    assert_eq!(g.terrain.gen.tiles.fresh().len(), 1);
    assert_eq!(ground_around(&g, NEAR), before, "the arrival leaves the ground under the wheels as it was");

    // the loaded game has the tiles and the place of the arrival, so the ground under the wheels and where the arrival
    // fades in, the pose and the commands are those of the game that was saved
    let mut back = saved_and_loaded(&fx, &g, 1);
    let set = |g: &Game| (g.terrain.gen.tiles.sorted(), g.terrain.gen.tiles.fresh().iter().map(|f| (f.tile, f.lon.to_bits(), f.lat.to_bits())).collect::<Vec<_>>());
    assert_eq!(set(&back), set(&g));
    assert_eq!(ground_around(&back, FAR), ground_around(&g, FAR));
    assert_eq!(commands(&back), commands(&g));
    same_drive(&mut g, &mut back);
}

#[test]
fn a_game_saved_on_the_fallback_and_loaded_after_the_tile_arrived_has_the_ground_under_the_wheels_it_was_saved_on() {
    let Some(fx) = Fx::new("flow_save_fallback") else { return };
    let mut g = on_the_fallback_of_b(&fx);
    let root = fx.dir.join("saves");
    crate::save::save_slot(&g.sim, 1.0, &root, 1, "on the fallback").unwrap();
    let st = crate::save::load_slot(&root, 1).unwrap();
    assert!(st.tiles.as_ref().is_some_and(|s| s.contains(A) && !s.contains(B)));
    let (slon, slat) = (st.lon, st.lat);
    // the tile comes after the save, before the load: it arrives where the rover was saved, not under it
    fx.have(B, &checker(190, 70, 3));
    let mut back = Game::new(fx.assets.clone(), session::load_blocking(fx.assets.clone(), Request::Resume(Box::new(st))).expect("the game loads"));
    let fresh: Vec<(TileId, f64, f64)> = back.terrain.gen.tiles.fresh().iter().map(|f| (f.tile, f.lon, f.lat)).collect();
    assert_eq!(fresh, vec![(B, slon, slat)]);
    assert_eq!(ground_around(&back, NEAR), ground_around(&g, NEAR), "the ground under the wheels is the one the game was saved on");
    assert_eq!(commands(&back), commands(&g));
    let p = g.sim.truth_pose();
    let far = compare(g.sim.ground(), back.sim.ground(), (p.lon, p.lat), &[300.0, 500.0]);
    assert!(far.iter().filter(|f| f.2).count() * 10 > far.len(), "farther away the tile counts");
    // a drive within the place where the arrival does not count goes as it would have gone on the saved ground
    same_drive(&mut g, &mut back);
}

#[test]
fn a_ground_the_simulation_moves_by_itself_keeps_an_arrival_off_the_ground_under_the_rover() {
    let Some(fx) = Fx::new("flow_factory") else { return };
    let g = on_the_fallback_of_b(&fx);
    fx.have(B, &checker(190, 70, 3));
    let p = g.sim.truth_pose();
    // the game took the tile in at a place the rover never got to; the simulation, skipping a blackout, then moves its ground
    let far = destination(p.lon, p.lat, 90.0, 450.0);
    assert_eq!(g.tiles.take_in(far.0, far.1), vec![B]);
    let have = g.sim.ground().generator().map(|gen| gen.tiles.clone());
    let factory = g.sim.factory.as_ref().expect("the game moves its ground");
    let moved = factory(p.lon, p.lat, g.sim.ground().origin(), g.sim.chaos, have.as_deref()).expect("a ground");
    let near = compare(g.sim.ground(), &moved, (p.lon, p.lat), &[0.0, 2.0, 7.0, 15.0, 25.0, 35.0, 45.0]);
    assert!(near.iter().all(|c| !c.2), "the ground under the rover changed: {:?}", near.iter().filter(|c| c.2).collect::<Vec<_>>());
    let gen = moved.generator().unwrap();
    assert_eq!(gen.tiles.fresh().iter().map(|f| (f.tile, f.lon, f.lat)).collect::<Vec<_>>(), vec![(B, p.lon, p.lat)]);
    assert!(Arc::ptr_eq(&gen.tiles, &g.tiles.view()), "the game keeps the place for the grounds it builds after");
}

#[test]
fn preparing_another_game_and_leaving_it_at_any_stage_leaves_the_running_game_its_tiles_and_it_takes_the_arrival_in_once() {
    use crate::app::{App, Screen};
    use crate::ui::{Ev, Key, Mods};
    let Some(fx) = Fx::new("flow_app_cancel") else { return };
    fx.have(A, &checker(70, 190, 3));
    fx.ctx().set_offline(true);
    let (lon, lat) = destination(LON, -4.0, 180.0, 100.0);
    let spec = StartSpec { lon, lat, unix: fx.start, heading_deg: 0.0, max_slope_deg: 45.0, mast_m: 0.0 };
    let loaded = session::load_blocking(fx.assets.clone(), Request::New { spec, chaos: Chaos::deterministic() }).unwrap();
    let mut app = App::with_assets(fx.assets.clone(), fx.dir.join("app-saves"));
    app.set_autosave(false);
    app.install_game(loaded);
    app.show_pause_menu();
    app.update(0.0);
    let (kept, ground0) = (app.game().unwrap().tiles.view(), app.game().unwrap().sim.ground().clone());
    let under = ground_around(app.game().unwrap(), NEAR);
    // the tile 100 m north of the rover comes into the store while the game is paused
    fx.have(B, &checker(190, 70, 3));
    let untouched = |app: &App, when: &str| {
        let g = app.game().unwrap();
        assert!(Arc::ptr_eq(&g.tiles.view(), &kept) && Arc::ptr_eq(g.sim.ground(), &ground0) && !g.terrain.gen.tiles.contains(B), "{}: the running game keeps its tiles and its ground", when);
    };
    let esc = |app: &mut App| app.handle(Ev::Key(Key::Escape, Mods::NONE));
    // a new game at the same place, from the pause menu, left at once (while it reads the maps)
    app.handle(Ev::Key(Key::Char('n'), Mods::NONE));
    assert_eq!(app.screen, Screen::Setup);
    {
        let f = app.setup_form();
        f.lon.set(&lon.to_string());
        f.lat.set(&lat.to_string());
        f.date.set(&crate::clock::format_utc(fx.start));
        f.level.set("0");
        f.slope.set("45");
    }
    app.start_new_game();
    assert_eq!(app.screen, Screen::Loading);
    esc(&mut app);
    assert_eq!(app.screen, Screen::Setup);
    untouched(&app, "left while it read the maps");
    // left while it builds the terrain: it has made its own set of tiles, the new one in it
    app.start_new_game();
    let job = app.loading_job().expect("a loading");
    wait_for("the terrain is being built", 60, &|| job.step.load(Ordering::Relaxed) >= 2 || job.is_finished());
    esc(&mut app);
    untouched(&app, "left while it built the terrain");
    // left when it was ready: the new game, made with the tile in full, is not put in use
    app.start_new_game();
    let job = app.loading_job().expect("a loading");
    wait_for("the new game is ready", 120, &|| job.is_finished());
    esc(&mut app);
    assert_eq!(app.screen, Screen::Setup);
    untouched(&app, "left when it was ready");
    // started and left twice in a row
    for _ in 0..2 {
        app.start_new_game();
        esc(&mut app);
    }
    untouched(&app, "started and left twice");
    // a saved game that cannot be loaded (a clock runs ahead in it): the loading fails after it made its own set of tiles
    let mut bad = app.game().unwrap().sim.state();
    bad.link_t = bad.earth + 100.0;
    app.begin_loading(Request::Resume(Box::new(bad)), Screen::Setup);
    let job = app.loading_job().expect("a loading");
    wait_for("the loading fails", 120, &|| job.is_finished());
    app.update(0.0);
    assert!(app.loading_error().is_some_and(|e| e.contains("clock")), "{:?}", app.loading_error());
    esc(&mut app);
    untouched(&app, "a loading that failed");

    // back in the game, it takes the tile in, once, and the ground under the rover is what it was
    for _ in 0..3 {
        if app.screen != Screen::Game {
            esc(&mut app);
        }
    }
    assert_eq!(app.screen, Screen::Game);
    esc(&mut app);
    let gen0 = app.game().unwrap().sim.ground_gen();
    let t0 = Instant::now();
    while !app.game().unwrap().terrain.gen.tiles.contains(B) {
        assert!(t0.elapsed() < Duration::from_secs(120), "the game does not take the tile in (paused {})", app.game().unwrap().paused);
        app.update(0.05);
        std::thread::sleep(Duration::from_millis(5));
    }
    for _ in 0..100 {
        app.update(0.05);
    }
    let g = app.game().unwrap();
    assert_eq!(g.sim.ground_gen(), gen0 + 1, "one new ground for the tile");
    assert!(!g.rebuilding() && !g.refresh_terrain);
    assert_eq!(ground_around(g, NEAR), under);
    assert!(g.sim.game_over().is_none());
}

#[test]
fn a_rebuild_that_fails_for_a_tile_that_has_arrived_is_asked_for_again_and_the_tile_is_worked_in_after_the_pause() {
    let Some(fx) = Fx::new("flow_failed_rebuild") else { return };
    fx.have(A, &checker(70, 190, 3));
    let (lon, lat) = destination(LON, -4.0, 180.0, 400.0);
    let mut g = fx.game(lon, lat, 0.0);
    let on_show = Arc::as_ptr(&g.terrain.gen);

    // the ground that a tile that has arrived asks for is built by a job that knows what it was begun for
    g.refresh_terrain = true;
    g.manage_rebase();
    assert!(g.rebase.as_ref().is_some_and(|j| j.refresh) && !g.refresh_terrain, "the job took the request with it");
    assert!(play_until(&mut g, 0.1, 120, |g| !g.rebuilding()), "the ground is built");
    assert!(!g.refresh_terrain && Arc::as_ptr(&g.terrain.gen) != on_show, "a ground that was built asks for nothing more");

    // the job fails: the arrival is not forgotten, and the ground is built again once the pause after a failure is over
    let on_show = Arc::as_ptr(&g.terrain.gen);
    g.inject_failed_rebase(true);
    g.manage_rebase();
    assert!(g.refresh_terrain && !g.rebuilding(), "the ground is asked for again");
    assert!(g.toast_text().is_some_and(|t| t.contains("terrain rebuild failed")), "{:?}", g.toast_text());
    g.manage_rebase();
    assert!(!g.rebuilding(), "the pause after a failure is kept");
    g.real_t += 31.0;
    g.manage_rebase();
    assert!(g.rebase.as_ref().is_some_and(|j| j.refresh) && !g.refresh_terrain, "the ground is built again");
    assert!(play_until(&mut g, 0.1, 120, |g| !g.rebuilding()), "the ground is built");
    assert!(!g.refresh_terrain && Arc::as_ptr(&g.terrain.gen) != on_show);

    // a job that no arrival asked for leaves nothing to ask for when it fails
    g.inject_failed_rebase(false);
    g.manage_rebase();
    assert!(!g.refresh_terrain && !g.rebuilding());
}

/// The real planet: a rover on Meridiani Planum (west of 4 degrees west, where Opportunity drove) drives east out of the
/// 5 m imagery it has, across the border, onto a tile that is not in the store when the game begins and comes into it
/// while the rover drives. The real elevation model, maps and tiles go through the real chunk decoder and the real
/// ground; only the download is not real (a store that is offline makes none: the tests above have it go through the
/// whole pipeline, and `ctx-fetch` has done it with the real server for every tile of the data folder). The two tiles
/// are different images that were registered on their own, so the ground differs across the border: the rover has
/// to be left alone by that, too.
#[test]
fn real_tiles_a_rover_drives_across_the_border_onto_the_tile_that_comes_into_the_store_on_the_way() {
    let (west, east) = (TileId { lon0: -8, lat0: -4 }, TileId { lon0: -4, lat0: -4 });
    let Some(fx) = Fx::real("flow_real", -4.0, -2.0, &[west, east]) else { return };
    fx.link(west);
    let ctx = fx.ctx();
    let east_of_border = |g: &Game| {
        let p = g.sim.truth_pose();
        (p.lon + 4.0) * M_PER_DEG * (p.lat * DEG).cos()
    };
    let (lon, lat) = destination(-4.0, -2.0, 270.0, 300.0);
    let t0 = Instant::now();
    let mut g = fx.game(lon, lat, 90.0);
    eprintln!("real data: the game begins after {:.1} s", t0.elapsed().as_secs_f64());
    assert!(g.terrain.gen.tiles.contains(west) && !g.terrain.gen.tiles.contains(east) && g.terrain.gen.tiles.fresh().is_empty());

    // the tile across the border is not here and nothing is downloaded: the game says so once and goes on with the 232 m map
    g.update(0.5);
    assert!(g.toast_text().is_some_and(|t| t.contains(&east.name()) && t.contains("(offline)")), "{:?}", g.toast_text());
    assert!(ctx.job(east).is_none() && fx.server.hits().is_empty());
    assert_eq!(g.downloads(), vec![(east, "offline: not downloaded, the 232 m map is used".to_string())]);

    // the rover drives over the border onto the 232 m map and well beyond it
    let id = g.sim.send_drive(vec![destination(lon, lat, 90.0, 1_800.0)], 4.0).unwrap();
    assert!(play_until(&mut g, 1.0, 300, |g| east_of_border(g) > 400.0), "the rover drives over the border: {:?}", g.sim.truth_pose());
    assert!(g.sim.truth_pose().speed > 3.0 && g.sim.game_over().is_none() && !g.terrain.gen.tiles.contains(east));
    assert_eq!(TileId::containing(g.sim.truth_pose().lon, g.sim.truth_pose().lat), Some(east));

    // the tile comes into the store: the game is played at the pace of real time until it has taken it in
    let (cmds0, hist0, earth0) = (commands(&g), signature(&g.sim.history), g.sim.earth_time());
    fx.link(east);
    let mut previous: Option<Pose> = None;
    let (mut worst_alt, mut worst_tilt) = (0.0f64, 0.0f64);
    let t1 = Instant::now();
    let (old, after, p) = play_at_real_pace_until_taken_in(&mut g, east, &|| format!("the real tile {}", east.name()), |g| {
        let p = g.sim.truth_pose();
        if let Some(q) = previous {
            worst_alt = worst_alt.max((p.alt - q.alt).abs() as f64);
            worst_tilt = worst_tilt.max((p.pitch - q.pitch).abs().max((p.roll - q.roll).abs()) as f64);
        }
        previous = Some(p);
    });
    eprintln!("real data: the tile was taken in {:.1} s after it came, the ground built in about {:.1} s; per step at most {:.2} m of height and {:.2} degrees of tilt", t1.elapsed().as_secs_f64(), g.build_secs, worst_alt, worst_tilt);
    assert!(worst_alt < 1.6 && worst_tilt < 10.0, "the rover's height or tilt jumped: {} m, {} degrees", worst_alt, worst_tilt);
    // the step in which the new ground was put in use: the rover is on the same ground, so it does not jump
    let before = previous.expect("the game ran");
    let (jump_alt, jump_tilt) = ((p.alt - before.alt).abs(), (p.pitch - before.pitch).abs().max((p.roll - before.roll).abs()));
    eprintln!("real data: in the step that put the new ground in use the rover's height changed by {:.3} m and its tilt by {:.2} degrees", jump_alt, jump_tilt);
    assert!(jump_alt < 0.3 && jump_tilt < 3.0, "the rover's height or tilt jumped when the ground was put in use: {} m, {} degrees", jump_alt, jump_tilt);
    ground_after_an_arrival(&g, &old, &after, p, 0.1);
    let near = compare(&old, &after, (p.lon, p.lat), &[300.0, 500.0, 800.0]);
    eprintln!("real data: {} of {} places 300 to 800 m from the rover are different with the tile", near.iter().filter(|f| f.2).count(), near.len());

    // nothing of the game was reset, and the rover goes on over the ground that has the tile in it
    assert_eq!(commands(&g)[..cmds0.len()], cmds0[..]);
    let hist1 = signature(&g.sim.history);
    assert!(hist1.len() >= hist0.len() && hist1[..hist0.len()] == hist0[..] && g.sim.earth_time() > earth0);
    for _ in 0..120 {
        g.update(1.0);
    }
    assert!(g.sim.game_over().is_none(), "{:?}", g.sim.game_over());
    assert!(!matches!(g.sim.cmds.iter().find(|c| c.id == id).map(|c| c.truth_state().clone()), Some(crate::sim::CmdState::Aborted(_))), "the drive was not stopped");
    assert!(g.downloads().is_empty() && ctx.job(east).is_none() && fx.server.hits().is_empty(), "nothing was downloaded");
}

/// A tile at a gate half way through its download, its job started and seen downloading.
fn half_sent(fx: &Fx, t: TileId) -> Arc<crate::ctx::Progress> {
    let n = fx.serve(t, &checker(70, 190, 3));
    fx.server.set(t, Mode::Gate { after: n / 2 });
    let p = fx.ctx().ensure(t);
    wait_for("the download is on its way", 60, &|| p.done.load(Ordering::Relaxed) > 0 || p.is_finished());
    assert!(p.done.load(Ordering::Relaxed) > 0, "{}", p.label());
    p
}

#[test]
fn a_quit_while_a_tile_is_on_its_way_asks_and_by_default_finishes_that_tile_drops_those_that_wait_and_then_quits() {
    use crate::app::{interrupted_tiles, App, Quitting};
    use crate::ui::{Act, Ev, Key, Mods};
    let Some(fx) = Fx::new("flow_quit_finish") else { return };
    let saves = fx.dir.join("saves");
    let mut app = App::with_assets(fx.assets.clone(), saves.clone());
    let a = half_sent(&fx, A);
    fx.serve(B, &checker(190, 70, 3));
    let b = fx.ctx().ensure(B);
    wait_for("the second tile waits for its turn", 30, &|| b.message().contains("waiting for another download"));
    // Q on the main menu asks first, with a button for each choice; Esc stays
    app.handle(Ev::Key(Key::Char('q'), Mods::NONE));
    assert_eq!((app.quitting(), app.quit), (Some(Quitting::Ask), false));
    app.draw();
    let acts: Vec<Act> = app.clickable().into_iter().map(|h| h.1).collect();
    for k in [Key::Enter, Key::Char('s'), Key::Char('d'), Key::Escape] {
        assert!(acts.contains(&Act::Key(k, Mods::NONE)), "the dialog has a button for {:?}: {:?}", k, acts);
    }
    assert_eq!(acts.len(), 4, "only the dialog can be clicked");
    app.handle(Ev::Key(Key::Char('n'), Mods::NONE));
    assert!(app.quitting().is_some(), "the dialog takes the keys");
    app.handle(Ev::Key(Key::Escape, Mods::NONE));
    assert_eq!((app.quitting(), app.quit), (None, false));
    assert!(!a.is_finished() && !b.is_finished(), "staying stops nothing");
    // the window closed: asked again; ENTER (the default) finishes the tile on its way and drops the one that waits
    app.handle(Ev::Quit);
    assert_eq!(app.quitting(), Some(Quitting::Ask));
    app.handle(Ev::Key(Key::Enter, Mods::NONE));
    assert_eq!((app.quitting(), app.quit), (Some(Quitting::Finishing(Some(A))), false));
    wait_for("the waiting tile is dropped", 30, &|| b.is_finished());
    assert!(b.label().contains("cancelled"), "{}", b.label());
    assert_eq!(fx.server.gets(B), 0, "the waiting tile never started");
    let c = fx.ctx().ensure(C);
    wait_for("a new tile is stopped as it starts", 30, &|| c.is_finished());
    assert!(c.label().contains("cancelled") && fx.server.hits().iter().all(|h| h.tile != C.name()), "and no new tile starts now: {}", c.label());
    app.update(0.1);
    app.draw();
    assert_eq!(app.clickable().into_iter().map(|h| h.1).collect::<Vec<_>>(), vec![Act::Key(Key::Char('s'), Mods::NONE)], "while it finishes, only S (stop now)");
    assert!(!app.quit, "the program waits for its tile");
    fx.server.open(A);
    let t0 = Instant::now();
    while !app.quit && t0.elapsed() < Duration::from_secs(120) {
        app.update(0.1);
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(app.quit && fx.ctx().is_ready(A), "the tile was made, then the program quit: {}", a.label());
    assert!(!fx.ctx().is_ready(B) && interrupted_tiles(&saves).is_empty(), "nothing is left for the next start");
}

#[test]
fn discard_in_the_quit_dialog_removes_incomplete_transfers_and_conversions_only() {
    use crate::app::{App, Quitting, INTERRUPTED_FILE};
    use crate::ui::{Ev, Key, Mods};
    for converting in [false, true] {
        let Some(fx) = Fx::new(if converting { "discard_convert" } else { "discard_partial" }) else { return };
        fx.have(B, &checker(190, 70, 3));
        let saves = fx.dir.join("saves");
        let mut app = App::with_assets(fx.assets.clone(), saves.clone());
        let job = if converting {
            fx.serve_sized(A, 2048, 0, &noise);
            let job = fx.ctx().ensure(A);
            wait_for("the encoder to run", 120, &|| job.stage() == Stage::Convert || job.is_finished());
            assert_eq!(job.stage(), Stage::Convert, "{}", job.message());
            job
        } else {
            half_sent(&fx, A)
        };
        app.handle(Ev::Quit);
        assert_eq!(app.quitting(), Some(Quitting::Ask));
        std::fs::create_dir_all(&saves).unwrap();
        std::fs::write(saves.join(INTERRUPTED_FILE), A.name()).unwrap();
        app.handle(Ev::Key(Key::Char(if converting { '3' } else { 'd' }), Mods::NONE));
        assert!(app.quit);
        app.shutdown();
        assert!(job.is_finished() && !fx.ctx().is_ready(A) && fx.ctx().is_ready(B));
        assert!(fx.leftovers().is_empty(), "{:?}", fx.leftovers());
        assert!(!saves.join(INTERRUPTED_FILE).exists());
    }
}

#[test]
fn quitting_keeps_the_selected_tile_even_if_it_finishes_or_fails_while_deciding() {
    use crate::app::{interrupted_tiles, App, Quitting, INTERRUPTED_FILE};
    use crate::ui::{Ev, Key, Mods};
    for (fail, choice) in [(true, '3'), (true, '2'), (false, '2'), (false, '3')] {
        let Some(fx) = Fx::new("quit_ended") else { return };
        let saves = fx.dir.join("saves");
        let mut app = App::with_assets(fx.assets.clone(), saves.clone());
        let job = half_sent(&fx, A);
        app.handle(Ev::Quit);
        let blocked = fx.dir.join("ctx").join(format!("{}.partial", A.name()));
        if fail {
            std::fs::create_dir_all(blocked.parent().unwrap()).unwrap();
            std::fs::write(&blocked, b"cannot create the conversion directory").unwrap();
        }
        fx.server.open(A);
        wait_for("the transfer to end with the dialog still open", 60, &|| job.is_finished() && fx.ctx().transfers.current().is_none());
        app.update(0.1);
        assert_eq!(app.quitting(), Some(Quitting::Ask));
        if fail {
            assert_eq!(job.stage(), Stage::Failed);
            std::fs::remove_file(blocked).unwrap();
            assert!(fx.leftovers().iter().any(|n| n.ends_with(".zip")));
        }
        if choice == '3' {
            std::fs::create_dir_all(&saves).unwrap();
            std::fs::write(saves.join(INTERRUPTED_FILE), A.name()).unwrap();
        }
        app.handle(Ev::Key(Key::Char(choice), Mods::NONE));
        assert!(app.quit);
        app.shutdown();
        let retry = fail && choice == '2';
        assert_eq!(interrupted_tiles(&saves), if retry { vec![A] } else { vec![] });
        assert_eq!(fx.leftovers().is_empty(), !retry);
        assert_eq!(fx.ctx().is_ready(A), !fail);
        assert_eq!(fx.server.gets(A), 1);
    }
}

#[test]
fn a_tile_stopped_at_the_quit_is_finished_at_the_next_start_before_a_game_can_begin_or_discarded_if_it_cannot_be() {
    use crate::app::{interrupted_tiles, App, Quitting, Screen, INTERRUPTED_FILE};
    use crate::ui::{Act, Ev, Key, Mods};
    let Some(fx) = Fx::new("flow_quit_stop") else { return };
    let saves = fx.dir.join("saves");
    // a saved game that could be continued
    let (lon, lat) = destination(LON, -4.0, 180.0, 100.0);
    fx.ctx().set_offline(true);
    crate::save::save_slot(&fx.game(lon, lat, 0.0).sim, 1.0, &saves, 1, "a save").unwrap();
    fx.ctx().set_offline(false);
    let mut app = App::with_assets(fx.assets.clone(), saves.clone());
    let a = half_sent(&fx, A);
    app.handle(Ev::Key(Key::Char('q'), Mods::NONE));
    assert_eq!(app.quitting(), Some(Quitting::Ask));
    app.handle(Ev::Key(Key::Char('s'), Mods::NONE));
    assert!(app.quit && app.quitting().is_none());
    assert_eq!(interrupted_tiles(&saves), vec![A], "the tile is noted for the next start");
    app.shutdown();
    assert!(a.is_finished() && !fx.ctx().is_ready(A), "it stopped: {}", a.label());
    let zip = fx.dir.join("_work").join(format!("MurrayLab_GlobalCTXMosaic_V01_{}.zip.part", A.name()));
    assert!(zip.is_file(), "its download is kept to be resumed");
    fx.server.open(A);
    // the next start (a program of its own on the same folders) finishes it first
    let next_program = || {
        let assets = Arc::new(Assets::open(&fx.dir).expect("the world opens"));
        assets.geo.ctx.set_offline(false);
        assets.geo.ctx.set_base_url(&fx.server.base);
        assets
    };
    let assets = next_program();
    let _stop = crate::ctx::ShutdownOnDrop(assets.geo.ctx.clone());
    let mut next = App::with_assets(assets.clone(), saves.clone());
    assert_eq!(next.resuming(), vec![(A, false)]);
    next.draw();
    let acts: Vec<Act> = next.clickable().into_iter().map(|h| h.1).collect();
    assert!(!acts.contains(&Act::Key(Key::Char('c'), Mods::NONE)) && !acts.contains(&Act::Key(Key::Char('l'), Mods::NONE)), "no saved game can be continued or loaded yet");
    let spec = StartSpec { lon, lat, unix: fx.start, heading_deg: 0.0, max_slope_deg: 45.0, mast_m: 0.0 };
    next.begin_loading(Request::New { spec, chaos: Chaos::deterministic() }, Screen::Menu);
    assert!(next.loading_job().is_none() && next.screen == Screen::Menu, "no new game begins either");
    let t0 = Instant::now();
    while !next.resuming().is_empty() && t0.elapsed() < Duration::from_secs(120) {
        next.update(0.1);
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(next.resuming().is_empty() && assets.geo.ctx.is_ready(A), "the tile was made");
    assert!(fx.server.hits().iter().any(|h| !h.head && h.tile == A.name() && h.from > 0), "its download was resumed, not begun again");
    assert!(!saves.join(INTERRUPTED_FILE).exists(), "and the note is gone");
    next.draw();
    let acts: Vec<Act> = next.clickable().into_iter().map(|h| h.1).collect();
    assert!(acts.contains(&Act::Key(Key::Char('c'), Mods::NONE)) && acts.contains(&Act::Key(Key::Char('l'), Mods::NONE)), "the saved game can be continued now");
    next.begin_loading(Request::New { spec, chaos: Chaos::deterministic() }, Screen::Menu);
    assert!(next.loading_job().is_some(), "now a game begins");
    // a tile that cannot be made at the next start (the server refuses it): T tries again, D discards what was made of it
    fx.serve(C, &checker(70, 190, 3));
    fx.server.set(C, Mode::Status(404));
    std::fs::write(saves.join(INTERRUPTED_FILE), format!("{}\n", C.name())).unwrap();
    let part = fx.dir.join("_work").join(format!("MurrayLab_GlobalCTXMosaic_V01_{}.zip.part", C.name()));
    std::fs::write(&part, b"half a download").unwrap();
    let assets = next_program();
    let _stop2 = crate::ctx::ShutdownOnDrop(assets.geo.ctx.clone());
    let mut third = App::with_assets(assets.clone(), saves.clone());
    let t0 = Instant::now();
    while third.resuming() != vec![(C, true)] && t0.elapsed() < Duration::from_secs(60) {
        third.update(0.1);
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(third.resuming(), vec![(C, true)], "it failed");
    third.draw();
    let acts: Vec<Act> = third.clickable().into_iter().map(|h| h.1).collect();
    assert!(acts.contains(&Act::Key(Key::Char('t'), Mods::NONE)) && acts.contains(&Act::Key(Key::Char('d'), Mods::NONE)), "{:?}", acts);
    let gets = fx.server.gets(C);
    third.handle(Ev::Key(Key::Char('t'), Mods::NONE));
    wait_for("it is tried again", 30, &|| fx.server.hits().iter().filter(|h| h.tile == C.name()).count() > gets || third.resuming() == vec![(C, true)]);
    let t0 = Instant::now();
    while third.resuming() != vec![(C, true)] && t0.elapsed() < Duration::from_secs(60) {
        third.update(0.1);
        std::thread::sleep(Duration::from_millis(20));
    }
    third.handle(Ev::Key(Key::Char('d'), Mods::NONE));
    assert!(third.resuming().is_empty() && !part.exists() && !saves.join(INTERRUPTED_FILE).exists(), "discarded: {:?}", third.resuming());
    third.begin_loading(Request::New { spec, chaos: Chaos::deterministic() }, Screen::Menu);
    assert!(third.loading_job().is_some(), "and a game begins");
}

#[test]
fn a_gap_in_lmo_reports_keeps_fine_imagery_at_the_last_reported_position() {
    let Some(fx) = Fx::new("held_lmo") else { return };
    fx.have(A, &checker(70, 190, 3));
    let mut g = fx.game(LON, -4.0, 0.0);
    g.look_through(Node::Lmo);
    let at = g.history().last().unwrap().t;
    assert_eq!(g.view(), (at, false));
    let place = g.vehicle_place();
    let t = TileId::containing(place.0, place.1).unwrap();
    let n = fx.serve(t, &checker(70, 190, 3));
    fx.server.set(t, Mode::Gate { after: n / 2 });
    let prefs = Prefs { quality: 1, ..Prefs::default() };
    (g.cam.el, g.cam.roll, g.cam.fov) = (-90.0, 0.0, CameraView::FOV_MIN);
    assert!(g.render_camera(&prefs));
    let (lon, lat, _) = g.orbit_aim().unwrap();
    assert_eq!(TileId::containing(lon, lat), Some(t));
    wait_for("the held camera requests the tile", 30, &|| fx.server.gets(t) == 1);
    g.update(1.0);
    assert_eq!(g.view(), (at, false));
    g.map.extent_km = 9.0;
    let mut view = crate::mappage::view_geom(&mut g);
    g.map_detail(&mut view, &prefs);
    for level in [g.views.detail.ground, g.views.map_level] {
        assert!(level.seconds.is_infinite() && level.fetch && level.scale == 1.0, "{level:?}");
    }
    assert_eq!(g.map.travel_px, 0.0);
    fx.server.open(t);
    wait_for("the held tile is ready", 120, &|| fx.ctx().is_ready(t));
    assert_eq!(fx.server.gets(t), 1);
}

#[test]
fn an_orbiter_that_looks_closely_at_a_place_without_its_5_m_imagery_downloads_it_in_the_background_and_says_so() {
    let Some(fx) = Fx::live_orbit("flow_orbit_close", Node::Lmo) else { return };
    fx.have(A, &checker(70, 190, 3));
    let mut g = fx.game(LON, -4.0, 0.0);
    let prefs = Prefs { quality: 1, ..Prefs::default() };
    g.look_through(Node::Lmo);
    assert!(g.view().1);
    // a wide look straight down: its pixels are far coarser than the 5 m imagery, nothing is asked for
    (g.cam.el, g.cam.roll, g.cam.fov) = (-90.0, 0.0, CameraView::ORBIT_FOV);
    assert!(g.render_camera(&prefs));
    let (lon, lat, fp) = g.orbit_aim().expect("LMO looks at the ground");
    assert!(fp > crate::orbview::GEN_FP_M, "a pixel of {:.0} m", fp);
    let t = TileId::containing(lon, lat).unwrap();
    assert!(t != A && t != B && t != C, "the place under LMO, {}, is far from the rover's", t.name());
    assert!(fx.ctx().job(t).is_none() && fx.server.hits().iter().all(|h| h.tile != t.name()), "a wide look asks for nothing");
    // the narrowest look at the same place: a pixel of centimetres, the tile is fetched first and the console says so
    let n = fx.serve(t, &checker(70, 190, 3));
    fx.server.set(t, Mode::Gate { after: n / 2 });
    g.cam.fov = CameraView::FOV_MIN;
    assert!(g.render_camera(&prefs));
    let (lon2, lat2, fp2) = g.orbit_aim().unwrap();
    assert!(fp2 <= crate::orbview::GEN_FP_M && TileId::containing(lon2, lat2) == Some(t), "{:.3} m at {} {}", fp2, lon2, lat2);
    assert!(!g.views.detail.ground.fetch && g.views.detail.ground.scale > 1.0);
    assert!(fx.ctx().job(t).is_none());
    eprintln!("LMO nadir {:?}", g.views.detail.ground);
    g.take_target(Target::Ground { lon, lat, h_m: 0.0 });
    for _ in 0..10 {
        g.update(0.1);
        assert!(g.render_camera(&prefs));
        if fx.ctx().job(t).is_some() { break; }
    }
    eprintln!("LMO tracking {:?}", g.views.detail.ground);
    assert!(g.views.detail.ground.fetch && g.views.detail.ground.scale == 1.0 && g.following().is_some());
    let say = g.toast_text().unwrap_or("").to_string();
    assert!(say.contains(&t.name()) && say.contains("close look of LMO"), "{:?}", say);
    let job = fx.ctx().job(t).expect("the tile is being made");
    wait_for("the download is on its way", 60, &|| job.done.load(Ordering::Relaxed) > 0 || job.is_finished());
    let shown = badge(&mut g).expect("the badge shows a download");
    assert!(shown.contains(&t.name()) && shown.contains("downloading"), "{:?}", shown);
    assert!(g.downloads().iter().any(|(d, _)| *d == t), "the system page lists it");
    fx.server.open(t);
    wait_for("the tile is made", 120, &|| fx.ctx().is_ready(t));
    // no second request on the next pictures of the close look
    let gets = fx.server.gets(t);
    assert!(g.render_camera(&prefs));
    assert_eq!(fx.server.gets(t), gets);
}

#[test]
fn an_orbiter_that_looks_closely_across_four_tiles_downloads_each_and_draws_their_5_m_imagery_all_over_its_picture() {
    use crate::astro::{az_el, enu, surface_radius};
    let Some(fx) = Fx::new("flow_orbit_four") else { return };
    // a start (every 5 minutes) at which the ground under LMO is in full daylight: in twilight the glow of the air outshines
    // the ground and the imagery shows faintly
    let probe = Prefs { quality: 1, ..Prefs::default() };
    let (mut g, f) = (0..30)
        .find_map(|k| {
            let spec = StartSpec { lon: LON, lat: -4.0, unix: fx.start + 300.0 * k as f64, heading_deg: 0.0, max_slope_deg: 45.0, mast_m: 0.0 };
            let loaded = session::load_blocking(fx.assets.clone(), Request::New { spec, chaos: Chaos::deterministic() }).expect("the game loads");
            let mut g = Game::new(fx.assets.clone(), loaded);
            g.look_through(Node::Lmo);
            g.paused = true;
            (g.cam.el, g.cam.roll, g.cam.fov) = (-90.0, 0.0, CameraView::ORBIT_FOV);
            if !g.render_camera(&probe) {
                return None;
            }
            let f = *g.orbiter_fix()?;
            (enu(f.lon, f.lat).u.dot(f.sun) > 0.5 && f.lat.abs() < 60.0).then_some((g, f))
        })
        .expect("LMO flies over the day side within two hours and a half");
    // the largest picture (2048 pixels across), no noise of the radio
    let prefs = Prefs { quality: 9, radio: 0.0, ..Prefs::default() };
    let overview = g.overview_map();
    let ground_m = |lon: f64, lat: f64| overview.as_ref().map_or(0.0, |o| o.elevation(lon, lat) as f64);
    // the camera turned to a place, zoomed to pixels of `fp_m` there
    let look_at = |g: &mut Game, lon: f64, lat: f64, fp_m: f64| {
        let q = enu(lon, lat).u * ((surface_radius(lat) + ground_m(lon, lat)) / 1000.0);
        let (az, el) = az_el(enu(f.lon, f.lat).local((q - f.pos).unit()));
        let w = g.resolution(&prefs).0 as f64;
        (g.cam.az, g.cam.el, g.cam.fov) = (wrap360(az / DEG), el / DEG, fp_m * w / ((q - f.pos).norm() * 1000.0) / DEG);
        assert!(g.render_camera(&prefs));
        let (alon, alat, fp) = g.orbit_aim().expect("LMO looks at the ground");
        assert!((fp / fp_m - 1.0).abs() < 0.2 && dist_bearing(alon, alat, lon, lat).0 < 3000.0, "{:.1} m at {} {} for {} {}", fp, alon, alat, lon, lat);
    };
    // the corner of four tiles nearest to the place under LMO
    let (clon, clat) = ((f.lon / 4.0).round() * 4.0, (f.lat / 4.0).round() * 4.0);
    let around = |dl: f64, dp: f64| TileId::containing(clon + dl, clat + dp).unwrap();
    let four = [around(-0.1, -0.1), around(0.1, -0.1), around(-0.1, 0.1), around(0.1, 0.1)];
    assert!(four.iter().all(|t| ![A, B, C, D].contains(t)), "far from the rover's tiles: {:?}", four);
    for t in four {
        fx.serve(t, &checker(60, 200, 8));
    }
    // a look of 90 m pixels at the corner: every tile under them is asked for, not only the one in the middle
    look_at(&mut g, clon, clat, 90.0);
    for t in four {
        assert!(fx.ctx().job(t).is_some(), "{} is asked for: {:?}", t.name(), g.downloads());
    }
    let middle = TileId::containing(clon, clat).unwrap();
    let say = g.toast_text().unwrap_or("").to_string();
    assert!(say.contains(&middle.name()) && say.contains("close look of LMO"), "the line on show is of the tile in the middle: {:?}", say);
    wait_for("the four tiles are made", 300, &|| four.iter().all(|t| fx.ctx().is_ready(*t)));
    // the bright and the dark squares of each tile in the picture (a tile of the little world has pixels of some 900 m, its
    // squares are some 7 km wide: they show in a look of 10 m pixels as the imagery a few pixels wide shows in a real one)
    let store = fx.ctx();
    let shown = |g: &Game, lon0: f64, lat0: f64| -> Vec<((f64, usize), (f64, usize))> {
        let (w, h) = g.resolution(&prefs);
        let pic = g.picture.as_ref().expect("a picture");
        assert_eq!((pic.w, pic.h), (w, h));
        let mut sm = store.sampler();
        let mut v = vec![((0.0f64, 0usize), (0.0f64, 0usize)); 4];
        let km_lon = M_PER_DEG / 1000.0 * (lat0 * DEG).cos();
        for i in -30..=30 {
            for j in -30..=30 {
                let (lon, lat) = (lon0 + 0.5 * i as f64 / km_lon, lat0 + 0.5 * j as f64 * 1000.0 / M_PER_DEG);
                let Some(k) = four.iter().position(|t| TileId::containing(lon, lat) == Some(*t)) else { continue };
                let Some((x, y, _)) = g.orbit_project(lon, lat, ground_m(lon, lat), w, h) else { continue };
                let Some(s) = sm.sample(lon, lat, 5.0) else { continue };
                let p = (y as usize * w + x as usize) * 3;
                let lum = pic.rgb[p..p + 3].iter().map(|&c| c as f64).sum::<f64>() / 3.0;
                let into = match s {
                    s if s <= 70.0 => &mut v[k].1,
                    s if s >= 190.0 => &mut v[k].0,
                    _ => continue,
                };
                into.0 += lum;
                into.1 += 1;
            }
        }
        v
    };
    let contrast = |what: &str, tiles: &[usize], v: &[((f64, usize), (f64, usize))]| {
        for &k in tiles {
            let (b, d) = v[k];
            assert!(b.1 >= 10 && d.1 >= 10, "{} {}: {} bright and {} dark places in the picture", four[k].name(), what, b.1, d.1);
            let (mb, md) = (b.0 / b.1 as f64, d.0 / d.1 as f64);
            eprintln!("{} {}: the bright squares {:.1}, the dark ones {:.1} ({} and {} places)", four[k].name(), what, mb, md, b.1, d.1);
            assert!(mb > md + 20.0, "{} {}: the 5 m imagery shows (bright {:.1}, dark {:.1})", four[k].name(), what, mb, md);
        }
    };
    // a look of 10 m pixels at the corner, once the ground model of the place is read: the imagery of each tile shows
    look_at(&mut g, clon, clat, 10.0);
    let t0 = Instant::now();
    while g.reading_patch() {
        assert!(t0.elapsed() < Duration::from_secs(60), "the windows of the place are read");
        std::thread::sleep(Duration::from_millis(20));
        g.poll_patch();
    }
    assert!(g.render_camera(&prefs));
    contrast("near the corner, in the ground model", &[0, 1, 2, 3], &shown(&g, clon, clat));
    // the camera turned to a place 165 km from there, past the fine windows of that ground model: its first picture has no
    // ground model of its own yet (it is read in the background), and the imagery shows all the same
    let (plon, plat) = (clon + 2.6, clat + if clat >= 0.0 { 1.0 } else { -1.0 });
    let k = four.iter().position(|t| TileId::containing(plon, plat) == Some(*t)).unwrap();
    let held = g.orbit_patch().expect("the ground model of the corner").region.near_fade().0;
    look_at(&mut g, plon, plat, 10.0);
    assert!(dist_bearing(plon, plat, clon, clat).0 > held + 5_000.0 && g.reading_patch(), "a ground model is read for the new place");
    contrast("165 km away, past the window of the ground model", &[k], &shown(&g, plon, plat));
}

#[test]
fn an_arrival_forgotten_while_the_rover_was_away_never_lets_a_later_tile_change_the_ground_under_it_when_it_is_back() {
    let Some(fx) = Fx::new("flow_forgotten") else { return };
    fx.ctx().set_offline(true);
    let start = destination(LON, -4.0, 0.0, 180.0);
    let mut g = fx.game(start.0, start.1, 0.0);
    assert!(!g.terrain.gen.tiles.contains(A) && !g.terrain.gen.tiles.contains(B));
    fx.have(B, &checker(190, 70, 3));
    assert!(play_until(&mut g, 0.02, 120, |g| g.terrain.gen.tiles.contains(B)));
    assert_eq!(g.terrain.gen.tiles.fresh().len(), 1, "B arrived at the rover");
    let origin = g.sim.truth_pose();
    let world = |g: &Game| {
        let p = g.sim.truth_pose();
        crate::game::build_world(&fx.assets, g.tiles.view(), g.sim.chaos, (g.terrain.gen.world.lon0, g.terrain.gen.world.lat0), p.lon, p.lat).expect("the ground is built")
    };

    // the game forgets the arrival (as when the rover is over 2 km away) while the rover still stands at it: a ground built
    // then would have B in full under the rover; it is not put in use, and B counts as on the rover's ground again
    let (ground0, before) = (g.sim.ground().clone(), ground_around(&g, NEAR));
    let far = destination(origin.lon, origin.lat, 0.0, 2500.0);
    assert!(g.tiles.take_in(far.0, far.1).is_empty() && g.tiles.view().fresh().is_empty());
    let built = world(&g);
    g.inject_finished_rebase(built, g.sim.ground_gen());
    g.update(0.1);
    assert!(Arc::ptr_eq(g.sim.ground(), &ground0) && g.refresh_terrain, "the ground that forgot the arrival is not put in use");
    assert_eq!(g.tiles.view().fresh(), g.terrain.gen.tiles.fresh(), "the arrival counts where it did");
    assert_eq!(ground_around(&g, NEAR), before, "nothing changed under the wheels");
    // the ground the simulation moves by itself keeps it the same way
    assert!(g.tiles.take_in(far.0, far.1).is_empty() && g.tiles.view().fresh().is_empty());
    let have = g.terrain.gen.tiles.clone();
    assert_eq!(g.tiles.view_at(Some(&have), origin.lon, origin.lat).fresh(), have.fresh());
    assert!(play_until(&mut g, 0.02, 60, |g| !g.refresh_terrain && g.rebase.is_none()));
    assert_eq!(ground_around(&g, NEAR), before, "nothing changed under the wheels");

    // the real trip: 2.2 km out and back. While the rover is away its ground forgets the arrival too (B counts in full where
    // it arrived: the detail comes), so when it is back a later tile changes nothing under it
    let ground1 = g.sim.ground().clone();
    let drive = |g: &mut Game, to: (f64, f64)| {
        let id = g.sim.send_drive(vec![to], 4.0).unwrap();
        let done = |g: &Game| g.sim.cmds.iter().find(|c| c.id == id).is_some_and(|c| matches!(c.truth_state(), crate::sim::CmdState::Completed));
        assert!(play_until(g, 5.0, 240, |g| done(g) && g.rebase.is_none() && !g.refresh_terrain), "the drive ends: {:?}", g.sim.cmds.iter().map(|c| c.truth_state().clone()).collect::<Vec<_>>());
    };
    drive(&mut g, destination(origin.lon, origin.lat, 0.0, 2200.0));
    assert!(g.terrain.gen.tiles.fresh().is_empty() && g.tiles.view().fresh().is_empty(), "its ground forgot the arrival while it was away");
    drive(&mut g, (origin.lon, origin.lat));
    let p = g.sim.truth_pose();
    assert!(dist_bearing(p.lon, p.lat, origin.lon, origin.lat).0 < 5.0, "the rover is back");
    assert!(g.terrain.gen.tiles.fresh().is_empty() && g.tiles.view().fresh().is_empty());
    let adopted = compare(&ground1, g.sim.ground(), (origin.lon, origin.lat), &[0.0, 7.0, 15.0, 25.0]);
    assert!(adopted.iter().any(|c| c.2), "B counts in full where it arrived");
    let (ground2, before) = (g.sim.ground().clone(), ground_around(&g, NEAR));
    fx.have(A, &checker(70, 190, 3));
    assert!(play_until(&mut g, 0.02, 120, |g| g.terrain.gen.tiles.contains(A) && g.rebase.is_none()), "the new tile is taken in");
    assert!(!Arc::ptr_eq(g.sim.ground(), &ground2), "the ground was built again");
    assert_eq!(ground_around(&g, NEAR), before, "the later arrival changed nothing under the rover: height, material, albedo, thermal inertia, pose");
    assert!(g.sim.game_over().is_none());
}

#[test]
fn a_stopped_sky_tile_blocks_play_until_retried_and_installed_or_discarded() {
    use crate::app::{App, Quitting, Screen, INTERRUPTED_FILE};
    use crate::skymaps::{tests::Server, Resuming, TileKey};
    use crate::ui::{Ev, Key, Mods};
    let Some(fx) = Fx::new("sky_restart") else { return };
    let stars = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("data").join(crate::stars::STARS_FILE);
    if !stars.is_file() {
        eprintln!("skipped: the star catalogue is not here");
        return;
    }
    let picture = fx.dir.join(crate::stars::MILKYWAY_FILE);
    std::fs::create_dir_all(picture.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&stars, fx.dir.join(crate::stars::STARS_FILE)).unwrap();
    crate::util::write_png(&picture, 64, 32, 3, &vec![20u8; 64 * 32 * 3]).unwrap();
    let saves = fx.dir.join("saves");
    let file = saves.join(INTERRUPTED_FILE);
    let server = Server::start();
    let start = |offline| {
        let assets = Arc::new(Assets::open(&fx.dir).unwrap());
        let maps = assets.sky.as_ref().unwrap().milkyway.as_ref().unwrap().maps.clone().unwrap();
        maps.serve_from(&server.base);
        maps.set_offline(offline);
        (App::with_assets(assets, saves.clone()), maps)
    };
    for bad in ["sky ../../ 5 0", "sky dss2 255 0", "sky dss2 5 12288", "sky dss2 5 1 ."] {
        assert_eq!(TileKey::from_marker(bad), None);
    }
    let key = TileKey::from_marker("sky dss2 5 123").unwrap();
    server.hold_image(key, &fx.dir);
    for discard in [true, false] {
        let (mut app, maps) = start(false);
        maps.resume(key);
        let path = maps.tile_path(key);
        wait_for("the server to hold a tile", 15, &|| maps.transfers() == 1 && path.with_extension("jpg.part").exists());
        app.handle(Ev::Quit);
        assert_eq!(app.quitting(), Some(Quitting::Ask));
        app.handle(Ev::Key(Key::Char(if discard { '3' } else { '2' }), Mods::NONE));
        assert!(app.quit);
        app.shutdown();
        assert_eq!(file.exists(), !discard);
        assert!(!path.exists() && !path.with_extension("jpg.part").exists() && !path.with_extension("jxl.part").exists());
    }
    assert_eq!(std::fs::read_to_string(&file).unwrap().trim(), key.marker().unwrap());
    let (mut app, maps) = start(true);
    wait_for("a clear offline failure", 10, &|| maps.resuming() == Some(Resuming::Failed));
    let spec = StartSpec { lon: LON, lat: -4.0, unix: fx.start, heading_deg: 0.0, max_slope_deg: 45.0, mast_m: 0.0 };
    app.begin_loading(Request::New { spec, chaos: Chaos::deterministic() }, Screen::Menu);
    assert!(app.loading_job().is_none() && app.screen == Screen::Menu);
    maps.set_offline(false);
    app.handle(Ev::Key(Key::Char('t'), Mods::NONE));
    wait_for("the exact sky tile to restart", 10, &|| maps.transfers() == 1);
    server.open.store(true, Ordering::Relaxed);
    wait_for("a complete sky tile", 30, &|| maps.resuming() == Some(Resuming::Done));
    app.update(0.1);
    assert!(!file.exists() && maps.tile_path(key).is_file() && maps.downloaded() == 1);
    assert!(server.hits().iter().all(|h| h.ends_with("Npix123.jpg")));
    app.shutdown();
}

#[test]
fn sky_and_terrain_share_one_transfer_and_opening_quit_freezes_both_queues() {
    use crate::app::{interrupted_tiles, App, Quitting};
    use crate::ui::{Act, Ev, Key, Mods};
    if std::process::Command::new("curl").arg("--version").output().is_err() {
        eprintln!("skipped: curl missing");
        return;
    }
    let stars = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("data").join(crate::stars::STARS_FILE);
    if !stars.is_file() {
        eprintln!("skipped: the star catalogue is not here");
        return;
    }
    let Some(fx) = Fx::new("flow_quit_both") else { return };
    // the program opens the folder with the stars and a Milky Way picture in it: it has maps of the sky that download
    // (into the folder)
    let picture = fx.dir.join(crate::stars::MILKYWAY_FILE);
    std::fs::create_dir_all(picture.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&stars, fx.dir.join(crate::stars::STARS_FILE)).unwrap();
    crate::util::write_png(&picture, 64, 32, 3, &vec![20u8; 64 * 32 * 3]).unwrap();
    let assets = Arc::new(Assets::open(&fx.dir).expect("the world opens"));
    let _stop = crate::ctx::ShutdownOnDrop(assets.geo.ctx.clone());
    assets.geo.ctx.set_offline(false);
    assets.geo.ctx.set_base_url(&fx.server.base);
    let maps = assets.sky.as_ref().and_then(|s| s.milkyway.as_ref()).and_then(|m| m.maps.clone()).expect("the maps of the sky");
    let sky = crate::skymaps::tests::Server::start();
    sky.open.store(false, Ordering::Relaxed);
    maps.serve_from(&sky.base);
    maps.set_offline(false);
    let saves = fx.dir.join("saves");
    let mut app = App::with_assets(assets.clone(), saves.clone());
    // a tile of the imagery half way through its download, and a tile of the sky on its way
    let n = fx.serve(A, &checker(70, 190, 3));
    fx.server.set(A, Mode::Gate { after: n / 2 });
    let a = assets.geo.ctx.ensure(A);
    wait_for("the tile of the imagery is on its way", 60, &|| a.done.load(Ordering::Relaxed) > 0 || a.is_finished());
    let d = crate::util::V3::new(0.1, 0.6, -0.79).unit();
    let view = || drop(maps.view(crate::skymaps::SkyBand::Visible, 13.0 / 206_265.0, &[d], &[]));
    for _ in 0..5 { view(); }
    assert!(maps.activity().is_some() && sky.hits().is_empty() && maps.transfers() == 0);
    app.handle(Ev::Key(Key::Char('q'), Mods::NONE));
    assert_eq!((app.quitting(), app.quit), (Some(Quitting::Ask), false));
    app.draw();
    let acts: Vec<Act> = app.clickable().into_iter().map(|h| h.1).collect();
    assert!(acts.contains(&Act::Key(Key::Enter, Mods::NONE)) && acts.contains(&Act::Key(Key::Char('s'), Mods::NONE)), "{:?}", acts);
    fx.server.open(A);
    let t0 = Instant::now();
    while !assets.geo.ctx.is_ready(A) && t0.elapsed() < Duration::from_secs(120) {
        app.update(0.1);
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(assets.geo.ctx.is_ready(A), "{}", a.label());
    for _ in 0..10 {
        app.update(0.1);
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(!app.quit && maps.transfers() == 0 && sky.hits().is_empty());
    assert_eq!(app.quitting(), Some(Quitting::Ask));
    app.handle(Ev::Key(Key::Escape, Mods::NONE));
    wait_for("the new view admits a sky tile after Back", 10, &|| {
        view();
        maps.transfers() == 1 && !sky.hits().is_empty()
    });
    let b = assets.geo.ctx.ensure(B);
    wait_for("the imagery waits behind the sky tile", 10, &|| b.message().contains("waiting for another download"));
    assert_eq!(fx.server.gets(B), 0);
    app.handle(Ev::Quit);
    app.handle(Ev::Key(Key::Enter, Mods::NONE));
    assert_eq!((app.quitting(), app.quit), (Some(Quitting::Finishing(None)), false));
    sky.open.store(true, Ordering::Relaxed);
    let t0 = Instant::now();
    while !app.quit && t0.elapsed() < Duration::from_secs(30) {
        app.update(0.1);
        std::thread::sleep(Duration::from_millis(30));
    }
    assert!(app.quit && maps.transfers() == 0 && sky.hits().len() == 1, "{:?}", sky.hits());
    assert!(interrupted_tiles(&saves).is_empty());
    assert_eq!(fx.server.gets(B), 0);
    app.shutdown();
}

/// The cell the picture has drawn at (`lon`, `lat`) on its finest level that covers the place, and the cell the generator
/// of the ground the rover drives on gives there now.
fn drawn_and_now(g: &Game, lon: f64, lat: f64) -> (crate::terrain::Cell, crate::terrain::Cell) {
    let gen = g.sim.ground().generator().expect("a ground with imagery");
    let (x, y) = gen.world.to_xy(lon, lat);
    let lv = g.terrain.levels.iter().find(|lv| lv.covers(x, y)).expect("the picture covers the place");
    let (ix, iy) = ((x / lv.cell).floor() as i64, (y / lv.cell).floor() as i64);
    let drawn = lv.cells[lv.idx(ix, iy)];
    (drawn, gen.cell((ix as f64 + 0.5) * lv.cell, (iy as f64 + 0.5) * lv.cell, lv.cell, &mut gen.sampler()))
}

#[test]
fn a_chunk_that_could_not_be_read_comes_into_the_ground_once_it_can_away_from_the_rover_and_what_is_drawn_is_what_it_drives_on() {
    let Some(fx) = Fx::new("flow_recovered") else { return };
    fx.have(A, &checker(70, 190, 3));
    fx.have(B, &checker(190, 70, 3));
    fx.ctx().set_offline(true);
    // the only chunk of B cannot be read when the game begins on B, 300 m north of A
    let chunk = fx.ctx().tile_dir(B).join("c_0_0.jxl");
    let good = std::fs::read(&chunk).unwrap();
    std::fs::write(&chunk, b"a chunk that cannot be read for a while").unwrap();
    let start = destination(LON, -4.0, 0.0, 300.0);
    let mut g = fx.game(start.0, start.1, 0.0);
    assert!(g.terrain.gen.tiles.contains(B));
    // the ground the game keeps and one made now from the same generator (with new samplers) agree everywhere
    let agree = |g: &Game, at: (f64, f64)| {
        let fresh: Arc<dyn Ground> = Arc::new(crate::ground::PlanetGround::new(g.sim.ground().generator().unwrap()));
        compare(g.sim.ground(), &fresh, at, &[0.0, 7.0, 25.0, 60.0, 150.0, 400.0]).iter().filter(|c| c.2).count()
    };
    // a minute has passed since the last try
    let retry = |g: &mut Game| {
        g.ctx_retry_at = g.real_t;
        g.prefetch_at = -100.0;
        g.update(0.1);
        assert!(g.ctx_retry_at > g.real_t, "the game tried again");
        wait_for("the retry ends", 30, &|| !fx.ctx().retrying());
    };
    let in_b = destination(LON, -4.0, 0.0, 400.0);
    let readable = |at: (f64, f64)| fx.ctx().sampler().sample(at.0, at.1, 1.0).is_some();

    // readable again while the rover stands on it: a minute later it stays as it was, for every reader, so nothing
    // changes under the rover and the ground it keeps agrees with a new one
    let p = g.sim.truth_pose();
    let (before, recovered0) = (ground_around(&g, NEAR), fx.ctx().recoveries());
    assert_eq!(agree(&g, (p.lon, p.lat)), 0);
    std::fs::write(&chunk, &good).unwrap();
    retry(&mut g);
    assert_eq!(fx.ctx().recoveries(), recovered0, "near the rover a failure is not tried again");
    assert!(!readable((p.lon, p.lat)) && !readable(in_b));
    assert_eq!(ground_around(&g, NEAR), before, "nothing changed under the rover");
    assert_eq!(agree(&g, (p.lon, p.lat)), 0);

    // the rover drives 400 m south of B; the chunk is still damaged: tried once, still unreadable, no new ground, and no
    // reader decodes it again for every pixel
    std::fs::write(&chunk, b"still damaged").unwrap();
    let to = destination(LON, -4.0, 180.0, 400.0);
    let id = g.sim.send_drive(vec![to], 4.0).unwrap();
    let done = |g: &Game| g.sim.cmds.iter().find(|c| c.id == id).is_some_and(|c| matches!(c.truth_state(), crate::sim::CmdState::Completed));
    assert!(play_until(&mut g, 5.0, 240, |g| done(g) && g.rebase.is_none() && !g.refresh_terrain), "the drive ends");
    let (ground1, before) = (g.sim.ground().clone(), ground_around(&g, NEAR));
    retry(&mut g);
    for _ in 0..20 {
        g.update(0.1);
    }
    assert_eq!(fx.ctx().recoveries(), recovered0, "a chunk that is still damaged is not recovered");
    assert!(Arc::ptr_eq(g.sim.ground(), &ground1) && !g.refresh_terrain, "and no ground is built for it");
    let t0 = Instant::now();
    for i in 0..2000 {
        assert!(!readable(destination(in_b.0, in_b.1, (i % 360) as f64, (i % 31) as f64 * 10.0)));
    }
    assert!(t0.elapsed() < Duration::from_secs(1), "2000 readers took {:?}: a damaged chunk is not decoded again for each", t0.elapsed());
    let (drawn, now) = drawn_and_now(&g, in_b.0, in_b.1);
    assert_eq!(drawn, now);
    // a reader kept for long (as a ground keeps its own) that last found the chunk unreadable
    let mut kept = g.sim.ground().generator().unwrap().sampler_shared();
    assert!(kept.sample(in_b.0, in_b.1, 1.0).is_none());

    // repaired: the next try (a minute later) reads it, the ground the game keeps has it at once, the ground is built
    // again so that what is drawn has it too, and nothing changed under the rover
    std::fs::write(&chunk, &good).unwrap();
    retry(&mut g);
    assert_eq!(fx.ctx().recoveries(), recovered0 + 1);
    assert!(readable(in_b), "a reader of the store has it");
    assert!(kept.sample(in_b.0, in_b.1, 1.0).is_some(), "and so has the reader kept from before");
    assert_eq!(agree(&g, in_b), 0, "the ground the game keeps has it too");
    let (drawn, now) = drawn_and_now(&g, in_b.0, in_b.1);
    assert_ne!(drawn, now, "the picture drawn before shows the place without it");
    assert!(play_until(&mut g, 0.02, 60, |g| !Arc::ptr_eq(g.sim.ground(), &ground1) && g.rebase.is_none() && !g.refresh_terrain), "the ground is built again");
    let (drawn, now) = drawn_and_now(&g, in_b.0, in_b.1);
    assert_eq!(drawn, now, "what is drawn is what the rover drives on");
    assert_eq!(agree(&g, in_b), 0);
    assert_eq!(ground_around(&g, NEAR), before, "nothing changed under the rover");
    assert!(g.sim.game_over().is_none());
}

#[test]
fn one_distant_pixel_still_requests_its_tile_after_the_near_ground_is_known() {
    let (lon, lat) = (139.95, -5.0);
    let world = crate::terrain::World::new(lon, lat);
    let own = TileId::containing(lon, lat).unwrap();
    let shot = SkyShot { az: 90.0, el: 0.0, fov: 30.0, roll: 0.0, bodies: vec![], eye: Eye::Rover { lon, lat, z: 150.0 } };
    let (w, h) = (201, 111);
    let mut image = crate::render::Image {
        w, h, rgb: vec![0; w * h * 3], depth: vec![100.0; w * h], mode: crate::render::CamMode::Visible, range: None, body_ranges: vec![],
    };
    image.depth[w * h - 1] = 20_000.0;
    let mut detail = crate::detail::Level::default();
    assert_eq!(Game::rover_tiles(&image, &shot, world, detail), [(own, true), (C, false)]);
    detail.scale = 3.0;
    assert_eq!(Game::rover_tiles(&image, &shot, world, detail), [(own, true)]);
    image.depth[w * (h / 2) + w / 2] = f32::INFINITY;
    assert_eq!(Game::rover_tiles(&image, &shot, world, detail), [(own, false)]);
}

#[test]
fn a_rover_that_zooms_onto_distant_ground_without_its_5_m_imagery_downloads_that_tile_and_its_still_camera_shows_it_when_it_is_here() {
    let (lon, lat) = (3.8, 1.0);
    let Some(fx) = Fx::at("flow_rover_view", lon, lat) else { return };
    let here = TileId::containing(lon, lat).unwrap();
    fx.have(here, &checker(70, 190, 3));
    let spec = StartSpec { lon, lat, unix: fx.start, heading_deg: 90.0, max_slope_deg: 45.0, mast_m: 150.0 };
    let loaded = session::load_blocking(fx.assets.clone(), Request::New { spec, chaos: Chaos::deterministic() }).unwrap();
    let mut g = Game::new(fx.assets.clone(), loaded);
    // ground 20 km to the east, in the next tile: beyond the 8 km the rover's drive asks for
    let (tlon, tlat) = destination(lon, lat, 90.0, 20_000.0);
    let wanted = TileId::containing(tlon, tlat).unwrap();
    assert_ne!(wanted, here);
    let n = fx.serve(wanted, &checker(60, 200, 4));
    fx.server.set(wanted, Mode::Gate { after: n / 2 });
    g.aim_at(g.target_dir(Target::Ground { lon: tlon, lat: tlat, h_m: 3000.0 }).unwrap().0);
    g.cam.fov = CameraView::FOV_MIN;
    let prefs = Prefs { quality: 1, radio: 0.0, ..Prefs::default() };
    assert!(g.render_camera(&prefs));
    let Ok(Target::Ground { lon: hlon, lat: hlat, .. }) = g.under_cross() else { panic!("the cross is on the ground") };
    assert_eq!(TileId::containing(hlon, hlat), Some(wanted), "the tile is in view, not behind a ridge");
    assert!(dist_bearing(lon, lat, hlon, hlat).0 > 8_000.0);
    let say = g.toast_text().unwrap_or("").to_string();
    assert!(say.contains(&wanted.name()) && say.contains("rover's camera"), "{:?}", say);
    let job = fx.ctx().job(wanted).expect("the tile in view is asked for");
    wait_for("the download is on its way", 60, &|| fx.server.gets(wanted) > 0);
    assert!(g.downloads().iter().any(|(t, _)| *t == wanted), "the system page lists it");
    // while it comes the picture goes on with the ground it had, and the next pictures ask for nothing more
    let pose = |g: &Game| {
        let p = g.sim.truth_pose();
        [p.lon, p.lat, p.alt as f64, p.heading as f64, p.pitch as f64, p.roll as f64]
    };
    let first = pose(&g);
    let before = g.picture.as_ref().unwrap().rgb.clone();
    for _ in 0..12 {
        g.update(0.5);
        assert!(g.render_camera(&prefs));
    }
    assert!(!g.terrain.gen.tiles.contains(wanted));
    assert_eq!(fx.server.gets(wanted), 1, "asked for once");
    assert!(Arc::ptr_eq(&job, &fx.ctx().job(wanted).unwrap()));
    // it arrives: the camera that stood still all the while shows it, and the rover has not moved
    fx.server.open(wanted);
    assert!(
        play_until(&mut g, 0.5, 180, |g| {
            assert!(g.render_camera(&prefs));
            g.terrain.gen.tiles.contains(wanted)
        }),
        "the tile arrives and is worked in: {:?}",
        job.label()
    );
    assert!(g.render_camera(&prefs));
    assert_ne!(g.picture.as_ref().unwrap().rgb, before, "the picture shows the new imagery");
    assert_eq!(pose(&g), first, "the rover stands where it stood");
    assert_eq!(fx.server.gets(wanted), 1);
}

#[test]
fn a_rover_view_asks_for_the_tiles_its_pixels_need_however_far_they_are_and_for_no_others() {
    // 59 km south of the tiles of 4 degrees north, 12 km west of those of 4 degrees east
    let (lon, lat) = (3.8, 3.0);
    let Some(fx) = Fx::at("flow_rover_view_bounds", lon, lat) else { return };
    let here = TileId::containing(lon, lat).unwrap();
    fx.have(here, &checker(70, 190, 3));
    fx.ctx().set_offline(true);
    let mut g = fx.game(lon, lat, 0.0);
    let (north, east) = (TileId { lon0: 0, lat0: 4 }, TileId { lon0: 4, lat0: 0 });
    assert_eq!(here, TileId { lon0: 0, lat0: 0 });
    // a picture whose every pixel sees the ground `d` metres away, `w` pixels wide over 60 degrees, looking to `az`
    let look = |g: &mut Game, az: f64, d: f32, w: usize| {
        let h = w * 3 / 4;
        g.sky_shot = Some(SkyShot { az, el: -1.0, fov: 60.0, roll: 0.0, bodies: Vec::new(), eye: Eye::Rover { lon, lat, z: 3000.0 } });
        g.picture = Some(Image { w, h, rgb: vec![0; w * h * 3], depth: vec![d; w * h], mode: g.cam.mode, range: None, body_ranges: Vec::new() });
        g.want_view_imagery();
    };
    // pixels of some 200 m on the tile to the east, and of some 290 m on the one to the north: the global maps give as much
    look(&mut g, 90.0, 30_000.0, 160);
    look(&mut g, -25.0, 70_000.0, 256);
    assert!(g.prefetch.is_empty() && g.view_tiles.is_empty(), "{:?}", g.prefetch.keys().collect::<Vec<_>>());
    // pixels of some 50 m on the tile to the east: asked for (offline, said so)
    look(&mut g, 90.0, 30_000.0, 640);
    assert!(g.prefetch.contains_key(&east) && !g.prefetch.contains_key(&north), "{:?}", g.prefetch.keys().collect::<Vec<_>>());
    // pixels of some 70 m on the tile to the north, farther than the tiles the game takes in by itself: asked for as well
    assert!(north.distance_m(lon, lat) > crate::ctx::TAKE_IN_RANGE_M);
    look(&mut g, -25.0, 70_000.0, 1024);
    assert!(g.prefetch.contains_key(&north), "{:?}", g.prefetch.keys().collect::<Vec<_>>());
    assert_eq!(g.view_tiles, vec![east, north], "the game takes them in when they are here");
    g.prefetch.clear();
    g.view_tiles.clear();
    look(&mut g, 90.0, f32::INFINITY, 160);
    let image = g.picture.as_mut().unwrap();
    image.depth[image.w + 1] = 18_000.0;
    g.want_view_imagery();
    assert_eq!(g.view_tiles, vec![east], "one fine pixel at the corner sees the tile");
}

#[test]
fn a_rover_that_zooms_onto_a_mountain_45_km_away_downloads_its_5_m_imagery_and_its_still_camera_shows_it_when_it_is_here() {
    // level ground to 3.9 degrees east, then a slope that rises 1600 m a degree for two degrees: from the top of the mast it
    // stands over the horizon
    let (lon, lat) = (3.48, 1.0);
    let ramp = |x: usize, _: usize| (3000.0 + 1600.0 * ((x as f64 + 0.5) * 0.25 - 180.0 - 3.9).clamp(0.0, 2.0)) as u16;
    let Some(fx) = Fx::on("flow_rover_far_view", lon, lat, &ramp) else { return };
    let here = TileId::containing(lon, lat).unwrap();
    fx.have(here, &checker(70, 190, 3));
    let spec = StartSpec { lon, lat, unix: fx.start, heading_deg: 90.0, max_slope_deg: 45.0, mast_m: 150.0 };
    let loaded = session::load_blocking(fx.assets.clone(), Request::New { spec, chaos: Chaos::deterministic() }).unwrap();
    let mut g = Game::new(fx.assets.clone(), loaded);
    let (tlon, tlat) = destination(lon, lat, 90.0, 45_000.0);
    let wanted = TileId::containing(tlon, tlat).unwrap();
    assert_ne!(wanted, here);
    assert!(wanted.distance_m(lon, lat) > crate::ctx::TAKE_IN_RANGE_M, "the tile is beyond what the game takes in by itself: {:.0} m", wanted.distance_m(lon, lat));
    let n = fx.serve(wanted, &checker(60, 200, 4));
    fx.server.set(wanted, Mode::Gate { after: n / 2 });
    let (tx, ty) = g.terrain.gen.world.to_xy(tlon, tlat);
    let h_m = g.terrain.height(tx, ty) as f64;
    g.aim_at(g.target_dir(Target::Ground { lon: tlon, lat: tlat, h_m }).unwrap().0);
    g.cam.fov = CameraView::FOV_MIN;
    g.cam.two_exposures = true;
    let prefs = Prefs { quality: 1, radio: 0.0, params_edit: true, no_atmosphere: true, ..Prefs::default() };
    assert!(g.render_camera(&prefs));
    let Ok(Target::Ground { lon: hlon, lat: hlat, .. }) = g.under_cross() else { panic!("the cross is on the ground") };
    assert_eq!(TileId::containing(hlon, hlat), Some(wanted), "the mountain is in view, not behind a ridge");
    let far = dist_bearing(lon, lat, hlon, hlat).0;
    assert!((40_000.0..50_000.0).contains(&far), "{}", far);
    let say = g.toast_text().unwrap_or("").to_string();
    assert!(say.contains(&wanted.name()) && say.contains("rover's camera"), "{:?}", say);
    let job = fx.ctx().job(wanted).expect("the tile in view is asked for");
    wait_for("the download is on its way", 60, &|| fx.server.gets(wanted) > 0);
    assert!(g.downloads().iter().any(|(t, _)| *t == wanted), "the system page lists it");
    let pose = |g: &Game| {
        let p = g.sim.truth_pose();
        [p.lon, p.lat, p.alt as f64, p.heading as f64, p.pitch as f64, p.roll as f64]
    };
    let first = pose(&g);
    let before = g.picture.as_ref().unwrap().rgb.clone();
    for _ in 0..12 {
        g.update(0.5);
        assert!(g.render_camera(&prefs));
    }
    assert!(!g.terrain.gen.tiles.contains(wanted));
    assert_eq!(fx.server.gets(wanted), 1, "asked for once");
    // it arrives: the game takes it in although the rover is far from it, and the camera that stood still shows it
    fx.server.open(wanted);
    assert!(
        play_until(&mut g, 0.5, 180, |g| {
            assert!(g.render_camera(&prefs));
            g.terrain.gen.tiles.contains(wanted)
        }),
        "the tile arrives and is worked in: {:?}",
        job.label()
    );
    assert!(g.view_tiles.is_empty(), "{:?}", g.view_tiles);
    assert!(g.render_camera(&prefs));
    assert_ne!(g.picture.as_ref().unwrap().rgb, before, "the picture shows the new imagery");
    assert_eq!(pose(&g), first, "the rover stands where it stood");
    assert_eq!(fx.server.gets(wanted), 1);
    // and a game saved now and loaded has it too
    let again = saved_and_loaded(&fx, &g, 3);
    assert!(again.terrain.gen.tiles.contains(wanted));
}

/// The programme of the auto camera asks ahead for the 5 m imagery of the places it is going to show, a few tiles at a
/// time; a place whose tile is on its way waits while other things are shown, and has its turn - down to the 5 m imagery -
/// when the tile has come. Offline nothing waits and no look goes closer than the global maps give.
#[test]
fn the_auto_camera_asks_ahead_for_a_few_tiles_of_the_places_it_is_going_to_show_and_a_place_waits_for_its_own() {
    use super::programme::{Anchor, AHEAD_TILES};
    let Some(fx) = Fx::at("flow_auto_ahead", LON, -6.0) else { return };
    fx.have(A, &checker(70, 190, 3));
    let mut g = fx.game(LON, -6.0, 0.0);
    // the picture at the 800 pixels of the screen: a pixel of it is a pixel of the 5 m imagery at the finest of a place
    let prefs = Prefs { quality: 4, ..Prefs::default() };
    g.look_through(Node::Mpo);
    assert!(g.render_camera(&prefs));
    g.settle_programme();
    // the places of the New game list under the high orbiter, each with its tile
    let places = |g: &Game| -> Vec<(Interest, TileId)> {
        let (sur, anchors) = g.orbit_show().expect("the orbiter has drawn its picture");
        let named = |i: &Interest| crate::setup::PRESETS.iter().any(|p| p.name == i.name);
        sur.interests.into_iter().zip(anchors).filter(|(i, _)| named(i)).filter_map(|(i, at)| match at {
            Anchor::Ground { lon, lat, .. } => TileId::containing(lon, lat).map(|t| (i, t)),
            _ => None,
        }).collect()
    };
    let mut tiles: Vec<TileId> = places(&g).iter().map(|p| p.1).filter(|t| *t != A).collect();
    tiles.sort();
    tiles.dedup();
    assert!(tiles.len() > AHEAD_TILES, "MPO sees only {} places with a tile of their own", tiles.len());
    // offline: no place waits, and none is gone closer to than the global maps give
    fx.ctx().set_offline(true);
    assert!(places(&g).iter().filter(|p| p.1 != A).all(|(i, _)| i.deep == 0.0 && !i.coming), "{:?}", places(&g).first());
    fx.ctx().set_offline(false);
    let waiting = places(&g);
    assert!(waiting.iter().filter(|p| p.1 != A).all(|(i, _)| i.coming && i.deep > 0.0 && i.deep < i.fov), "{:?}", waiting.first());
    // the server has every tile and lets none through for now
    for t in &tiles {
        let n = fx.serve(*t, &checker(60, 200, 4));
        fx.server.set(*t, Mode::Gate { after: n / 2 });
    }
    let on_their_way = |fx: &Fx| tiles.iter().filter(|t| !fx.ctx().is_ready(**t) && fx.ctx().job(**t).is_some()).count();
    assert_eq!(on_their_way(&fx), 0);
    g.auto.set_on(true);
    let mut looked: Vec<String> = Vec::new();
    for k in 0..360 {
        g.update(0.5);
        if k % 6 == 0 {
            assert!(g.render_camera(&prefs));
        }
        assert!(on_their_way(&fx) <= AHEAD_TILES && g.asked_ahead().len() <= AHEAD_TILES, "{} tiles are on their way", on_their_way(&fx));
        if let Some(l) = g.auto.looking_at() {
            assert!(!l.coming, "{} waits for its tile and is looked at while there is more to show", l.name);
            if looked.last() != Some(&l.name) {
                looked.push(l.name.clone());
            }
        }
    }
    eprintln!("MPO: {} tiles of places in view, {} asked for ahead; shown meanwhile: {:?}", tiles.len(), on_their_way(&fx), looked);
    assert_eq!((on_their_way(&fx), g.asked_ahead().len()), (AHEAD_TILES, AHEAD_TILES), "a few tiles are asked for ahead, no more");
    assert!(!looked.is_empty(), "other things are shown meanwhile");
    assert!(g.downloads().iter().filter(|d| tiles.contains(&d.0)).count() == AHEAD_TILES, "the system page lists them: {:?}", g.downloads());
    // one of them comes: a place of it has its turn before the others, down to the 5 m imagery, and the next tile is asked for
    let first = g.asked_ahead()[0];
    fx.server.open(first);
    wait_for("the tile is made", 180, &|| fx.ctx().is_ready(first));
    let of_first = |name: &str| waiting.iter().any(|p| p.1 == first && p.0.name == name);
    let (mut finest, mut turns) = (f64::INFINITY, Vec::new());
    let shown = play_until(&mut g, 0.5, 300, |g| {
        let Some(l) = g.auto.looking_at().cloned() else { return false };
        if turns.last() != Some(&l.name) {
            turns.push(l.name.clone());
        }
        if of_first(&l.name) && g.auto.stage() == crate::autocam::Stage::Deep {
            assert!(!l.coming && g.render_camera(&prefs));
            if let Some((lon, lat, fp)) = g.orbit_aim() {
                assert_eq!(TileId::containing(lon, lat), Some(first), "the look is at the place");
                finest = finest.min(fp);
            }
        }
        finest < 8.0
    });
    eprintln!("the tile {} came: looked at {:?}, down to pixels of {:.1} m", first.name(), turns, finest);
    assert!(shown, "the place of the tile that came was not looked at down to its 5 m imagery: {:?}", turns);
    let k = turns.iter().position(|n| of_first(n)).unwrap();
    assert!(k <= 1, "it had its turn as soon as its tile was here: {:?}", turns);
    assert!(on_their_way(&fx) <= AHEAD_TILES && g.asked_ahead().iter().all(|t| *t != first), "{:?}", g.asked_ahead());
}

#[test]
fn a_following_map_uses_the_same_detail_as_the_pinned_map_after_motion_stops() {
    use crate::gfx::{Canvas, H, W};
    use crate::mappage::{map, view_geom};
    use crate::pages::Draw;
    use crate::ui::Ui;
    for (node, time) in [(Node::Lmo, 3.0), (Node::Mpo, 3.0), (Node::Lmo, 2.0), (Node::Mpo, 2.0), (Node::Mpo, 30.0)] {
        let Some(fx) = Fx::live_orbit(if node == Node::Lmo { "map_lmo" } else { "map_mpo" }, node) else { return };
        fx.have(A, &checker(70, 190, 3));
        let mut g = fx.game(LON, -4.1, 0.0);
        g.interactive_camera();
        g.look_through(node);
        assert!(g.view().1);
        g.page = Page::Map;
        g.map.extent_km = 9.0;
        g.map.layer = crate::mapview::Layer::Colour;
        assert!(g.map.centre.is_none());
        let place = g.vehicle_place();
        let wanted = TileId::containing(place.0, place.1).unwrap();
        assert_ne!(wanted, A);
        let n = fx.serve(wanted, &checker(50, 210, 1));
        fx.server.set(wanted, Mode::Gate { after: n / 2 });
        let (mut canvas, mut ui) = (Canvas::new(W, H), Ui::default());
        let prefs = Prefs { detail_use_time_s: time, ..Default::default() };
        let mut draw = |g: &mut Game| {
            ui.clear();
            map(&mut Draw { c: &mut canvas, ui: &mut ui, prefs: &prefs, frame: 0, t: 0.0 }, g);
        };
        draw(&mut g);
        let fp = view_geom(&mut g).m_per_px();
        let fast = g.views.map_level;
        let next = crate::orbiter::fix(&g.assets.astro, g.view_time() + 1.0, node).unwrap();
        let speed = dist_bearing(place.0, place.1, next.lon, next.lat).0;
        assert!((fast.seconds * speed / 9000.0 - 1.0).abs() < 0.001, "{node:?} {fast:?}");
        let travel = (time * speed / fp).max(crate::mapview::MARGIN as f64);
        assert!((g.map.travel_px / travel - 1.0).abs() < 0.001);
        assert!((fp - 20.455).abs() < 0.01);
        if node == Node::Mpo && time <= 3.0 {
            assert!(fast.fetch && fast.scale * fp <= crate::orbview::GEN_FP_M, "{fast:?}");
            wait_for("the moving map can use the tile", 30, &|| fx.server.gets(wanted) == 1);
        } else {
            assert!(fast.scale * fp > crate::orbview::GEN_FP_M, "{fast:?}");
            assert!(fx.ctx().job(wanted).is_none());
        }
        g.paused = true;
        for _ in 0..(8 + (time / 0.8).ceil() as usize) {
            g.update(0.1);
            draw(&mut g);
        }
        assert_eq!(g.map.travel_px, 0.0);
        let fine = g.views.map_level;
        assert!(fine.fetch && fine.scale == 1.0 && g.map.centre.is_none());
        wait_for("the following map asked once", 30, &|| fx.server.gets(wanted) == 1);
        let mut complete = |g: &mut Game| {
            let start = Instant::now();
            loop {
                draw(g);
                if !g.map_models().is_empty() && !g.reading_map_model() {
                    if let Some(rgb) = g.map.completed_rgb() { break rgb; }
                }
                assert!(start.elapsed() < Duration::from_secs(240), "{:?}", g.downloads());
                std::thread::sleep(Duration::from_millis(50));
            }
        };
        let before = complete(&mut g);
        fx.server.open(wanted);
        wait_for("the map tile to arrive", 90, &|| fx.ctx().is_ready(wanted));
        let after = complete(&mut g);
        assert!(g.map.centre.is_none());
        let changed = before.chunks_exact(3).zip(after.chunks_exact(3)).filter(|(a, b)| a != b).count();
        eprintln!("{node:?} T={time} {fp:.3} m/px motion {fast:?}, stopped {fine:?}, {} GET, {changed} pixels changed", fx.server.gets(wanted));
        assert!(changed > 1000, "the native imagery must reach the final map");
        g.map.centre = Some(place);
        g.map.forget();
        let pinned = complete(&mut g);
        assert!(after == pinned);
        assert_eq!(fx.server.gets(wanted), 1);
    }
}

#[test]
fn a_visible_edge_overtakes_a_planned_centre_without_losing_the_plan() {
    let Some(fx) = Fx::new("view_order") else { return };
    fx.have(A, &checker(70, 190, 3));
    let mut g = fx.game(LON, -4.1, 0.0);
    let n = fx.serve(B, &checker(70, 190, 3));
    fx.server.set(B, Mode::Gate { after: n / 2 });
    fx.serve(C, &checker(190, 70, 3));
    fx.serve(D, &checker(60, 200, 3));
    g.request_view(&[(B, true)], "for the camera");
    wait_for("first GET", 30, &|| fx.server.gets(B) == 1);
    g.request_view(&[(C, true)], "for the camera");
    let planned = fx.ctx().job(C).unwrap();
    wait_for("C waiting", 10, &|| planned.message().contains("waiting for another"));
    g.prog.ahead.push(C);
    for _ in 0..60 {
        g.request_view(&[(D, false)], "at the edge");
    }
    let visible = fx.ctx().job(D).unwrap();
    wait_for("D waiting", 10, &|| visible.message().starts_with("waiting"));
    assert_eq!(fx.server.order(), vec![B.name()]);
    fx.server.open(B);
    wait_for("the view and the plan", 90, &|| visible.is_finished() && planned.is_finished());
    assert_eq!(fx.server.order(), vec![B.name(), D.name(), C.name()]);
    assert!([B, C, D].into_iter().all(|tile| fx.ctx().is_ready(tile)));
}

#[test]
fn changing_the_view_drops_queued_tiles_and_keeps_the_active_transfer() {
    let Some(fx) = Fx::new("view_jobs") else { return };
    fx.have(A, &checker(70, 190, 3));
    let mut g = fx.game(LON, -4.1, 0.0);
    let n = fx.serve(B, &checker(70, 190, 3));
    fx.server.set(B, Mode::Gate { after: n / 2 });
    fx.serve(C, &checker(190, 70, 3));
    fx.serve(D, &checker(60, 200, 3));
    g.request_view(&[(B, true)], "for the map");
    wait_for("first GET", 30, &|| fx.server.gets(B) == 1);
    g.request_view(&[(C, true)], "for the map");
    let stale = fx.ctx().job(C).unwrap();
    wait_for("queued behind B", 10, &|| stale.message().contains("waiting for another"));
    for _ in 0..60 {
        g.request_view(&[(D, true)], "for the new view");
    }
    wait_for("stale request to cancel", 10, &|| stale.is_finished());
    assert_eq!(fx.server.gets(C), 0);
    fx.server.open(B);
    wait_for("only the current request followed B", 90, &|| fx.ctx().is_ready(B) && fx.ctx().is_ready(D));
    assert_eq!((fx.server.gets(B), fx.server.gets(C), fx.server.gets(D)), (1, 0, 1));
    g.request_view(&[(C, true)], "for a return");
    wait_for("a deliberate return can ask again", 90, &|| fx.ctx().is_ready(C));
    assert_eq!(fx.server.gets(C), 1);
}

#[test]
fn a_close_map_of_ground_in_another_tile_downloads_its_5_m_imagery_and_the_game_takes_it_in() {
    let (lon, lat) = (3.8, 1.0);
    let Some(fx) = Fx::at("flow_map_view", lon, lat) else { return };
    let here = TileId::containing(lon, lat).unwrap();
    fx.have(here, &checker(70, 190, 3));
    let mut g = fx.game(lon, lat, 90.0);
    // the map is moved 20 km to the east, into the next tile, and shows 9 km of it: pixels of 20 m
    let place = destination(lon, lat, 90.0, 20_000.0);
    let wanted = TileId::containing(place.0, place.1).unwrap();
    assert_ne!(wanted, here);
    let n = fx.serve(wanted, &checker(60, 200, 4));
    fx.server.set(wanted, Mode::Gate { after: n / 2 });
    // a map of a whole region asks for nothing
    g.want_map_detail(&crate::mapview::Geom::for_extent(800.0, place.0, place.1, 560, 446));
    assert!(fx.ctx().job(wanted).is_none() && g.view_tiles.is_empty());
    let view = crate::mapview::Geom::for_extent(9.0, place.0, place.1, 560, 446);
    assert!(view.m_per_px() < 25.0);
    g.want_map_detail(&view);
    let say = g.toast_text().unwrap_or("").to_string();
    assert!(say.contains(&wanted.name()) && say.contains("for the map"), "{:?}", say);
    let job = fx.ctx().job(wanted).expect("the tile under the map is asked for");
    assert_eq!(g.view_tiles, vec![wanted], "the rover's ground draws that place: the game takes the tile in when it is here");
    wait_for("the download is on its way", 60, &|| fx.server.gets(wanted) > 0);
    for _ in 0..6 {
        g.update(0.5);
        g.want_map_detail(&view);
    }
    assert_eq!(fx.server.gets(wanted), 1, "asked for once");
    assert!(!g.terrain.gen.tiles.contains(wanted));
    fx.server.open(wanted);
    assert!(
        play_until(&mut g, 0.5, 180, |g| {
            g.want_map_detail(&view);
            g.terrain.gen.tiles.contains(wanted)
        }),
        "the tile arrives and is worked in: {:?}",
        job.label()
    );
    assert!(g.view_tiles.is_empty());
    assert_eq!(fx.server.gets(wanted), 1);
}

fn lock_first_autosave(root: &std::path::Path) -> std::fs::File {
    let slot = crate::save::slot_dir(root, crate::save::AUTO_FIRST);
    std::fs::create_dir_all(&slot).unwrap();
    let file = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false).open(slot.join("save.lock")).unwrap();
    file.lock().unwrap();
    file
}

#[test]
fn save_and_quit_freezes_admission_before_waiting_for_the_slot() {
    use crate::app::{App, Quitting};
    use crate::ui::{Ev, Key, Mods};
    let Some(fx) = Fx::at("quit_saving", 77.0, 0.0) else { return };
    let ctx = fx.ctx();
    ctx.set_offline(true);
    let mut app = App::with_assets(fx.assets.clone(), fx.dir.join("saves"));
    let spec = StartSpec { lon: 77.0, lat: 0.0, unix: fx.start, heading_deg: 0.0, max_slope_deg: 45.0, mast_m: 0.0 };
    app.install_game(session::load_blocking(fx.assets.clone(), Request::New { spec, chaos: Chaos::deterministic() }).unwrap());
    ctx.set_offline(false);
    let a = half_sent(&fx, A);
    fx.serve(B, &flat(181));
    let b = ctx.ensure(B);
    wait_for("second tile waiting", 30, &|| b.message().contains("waiting for another download"));
    let lock = lock_first_autosave(&app.root);
    app.show_pause_menu();
    std::thread::scope(|s| {
        let server = &fx.server;
        s.spawn(move || {
            wait_for("queue frozen while the slot is locked", 5, &|| ctx.transfers.frozen());
            server.open(A);
            wait_for("first transfer finished during save", 10, &|| a.is_finished() && ctx.transfers.current().is_none());
            assert!(ctx.is_ready(A));
            lock.unlock().unwrap();
        });
        app.handle(Ev::Key(Key::Char('q'), Mods::NONE));
    });
    assert_eq!(crate::save::list_slots(&app.root).len(), 1);
    assert_eq!((app.quitting(), app.quit), (Some(Quitting::Ask), false));
    assert_eq!(fx.server.gets(B), 0);
    app.handle(Ev::Key(Key::Escape, Mods::NONE));
    wait_for("Back unfreezes the queue", 30, &|| b.is_finished());
    assert!(fx.ctx().is_ready(B));
    assert_eq!(fx.server.gets(B), 1);
}

#[test]
fn save_and_quit_keeps_the_previous_games_pending_first_autosave() {
    use crate::app::{App, Screen};
    use crate::ui::{Ev, Key, Mods};
    let Some(fx) = Fx::at("pending_autosave", 77.0, 0.0) else { return };
    fx.ctx().set_offline(true);
    let root = fx.dir.join("pending-autosaves");
    let mut app = App::with_assets(fx.assets.clone(), root.clone());
    let start = |a: &mut App, date: f64| {
        a.open_new_game_screen();
        let s = a.setup_form();
        s.lon.set("77");
        s.lat.set("0");
        s.date.set(&crate::clock::format_utc(date));
        s.level.set("0");
        s.radio.set("0");
        s.slope.set("45");
        s.autosave.set("0");
        a.start_new_game();
        let at = Instant::now();
        while a.screen == Screen::Loading {
            assert!(at.elapsed() < Duration::from_secs(90));
            a.update(0.0);
            std::thread::sleep(Duration::from_millis(5));
        }
        assert_eq!(a.screen, Screen::Game, "{:?}", a.loading_error());
    };
    start(&mut app, fx.start);
    let spec = StartSpec { lon: 77.0, lat: 0.0, unix: fx.start + 60.0, heading_deg: 0.0, max_slope_deg: 45.0, mast_m: 0.0 };
    let second = session::load_blocking(fx.assets.clone(), Request::New { spec, chaos: Chaos::deterministic() }).unwrap();
    let blocker = lock_first_autosave(&root);
    let first = app.game().unwrap().sim.earth_time();
    app.set_autosave_minutes(10);
    app.game_mut().unwrap().play_t = 601.0;
    app.update(0.0);
    assert!(crate::save::list_slots(&root).is_empty(), "first autosave is held before publishing state.bin");
    app.install_game(second);
    assert!(crate::save::list_slots(&root).is_empty(), "old save remains in flight while next game starts");
    app.show_pause_menu();
    app.hold_previous_autosave_until_join(blocker);
    app.handle(Ev::Key(Key::Char('q'), Mods::NONE));
    assert!(app.quit, "save and quit finished");
    #[cfg(unix)]
    let published = crate::save::slot_dir(&root, crate::save::AUTO_FIRST + 1).join("state.bin");
    #[cfg(unix)]
    let saved = std::fs::File::open(&published).unwrap();
    app.shutdown();
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        assert_eq!(saved.metadata().unwrap().ino(), published.metadata().unwrap().ino(), "the paused game was already saved by Q");
    }
    let listed = crate::save::list_slots(&root);
    assert_eq!(listed.len(), 2);
    assert_ne!(listed[0].game, listed[1].game);
    for (i, time) in [first, app.game().unwrap().sim.earth_time()].into_iter().enumerate() {
        assert_eq!(crate::save::load_slot(&root, crate::save::AUTO_FIRST + i as u32).unwrap().earth, time);
    }
}

#[test]
fn the_automatic_camera_frames_the_mapped_sun_near_the_zenith_and_below_it() {
    use crate::autocam::{angle_between, Stage};
    let Some(mut fx) = Fx::at("zenith", 77.0, 0.0) else { return };
    let maps = fx.dir.join("bodies/maps");
    std::fs::create_dir_all(&maps).unwrap();
    crate::util::write_png(&maps.join("sun_vis.png"), 1024, 1024, 3, &vec![150; 1024 * 1024 * 3]).unwrap();
    std::fs::write(maps.join("bodies.json"), r#"{"bodies":{"sun":{"vis":{"file":"sun_vis.png","mean":[0.5,0.5,0.5],"rmax":1.0,"real":true}}}}"#).unwrap();
    fx.assets = Arc::new(Assets::open(&fx.dir).unwrap());
    fx.ctx().set_offline(true);
    for (lat, elevation) in [(6.836342661, 89.5), (9.336342661, 87.0)] {
        let mut g = fx.game(72.920821789, lat, 0.0);
        let prefs = Prefs { quality: 1, radio: 0.0, ..Prefs::default() };
        assert!(g.render_camera(&prefs));
        g.settle_programme();
        let sun = g.sky_items().into_iter().find(|i| i.what.name == "Sun").unwrap().what;
        assert!((sun.el - elevation).abs() < 0.01 && sun.fov < 1.5 && sun.deep > 0.0, "{sun:?}");
        g.auto.set_on(true);
        g.show_these(&["Sun"]).unwrap();
        let (mut fit, mut deep, mut closest) = (0, 0, f64::INFINITY);
        for _ in 0..1800 {
            g.update(0.1);
            if !g.auto.looking_at().is_some_and(|l| l.name == "Sun") {
                continue;
            }
            let (az, el) = g.anchor_dir_at(super::programme::Anchor::Body(crate::astro::BODY_SUN), g.view_time()).unwrap();
            let error = angle_between(g.cam.az, g.cam.el, az, el);
            closest = closest.min(g.cam.fov);
            match g.auto.stage() {
                Stage::Fit if g.cam.fov < 1.5 * sun.fov && error < 0.1 * sun.fov => fit += 1,
                Stage::Deep if g.cam.fov < 1.5 * sun.deep && error < sun.radius => deep += 1,
                _ => {}
            }
        }
        eprintln!("Sun at {elevation} deg: {fit} framed, {deep} detailed, closest {closest:.6} deg");
        assert!(fit >= 10 && deep >= 10);
    }
}
