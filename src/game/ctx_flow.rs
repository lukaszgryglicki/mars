//! 5 m imagery that arrives while the rover drives, through the running game: `Game::update`, the background download,
//! extraction and conversion of the store, and the ground that is built again. A little world on this computer stands
//! in for the planet (a smooth elevation model, the ephemeris of the real data, tiles that a server here hands out the
//! way each test wants), so that every test goes through the same code as a real tile does.

use super::*;
use crate::ctx::fixtures::*;
use crate::ctx::{CtxStore, MANIFEST};
use crate::session::Request;
use crate::sim::StartSpec;
use crate::telemetry::NCH;
use std::path::PathBuf;
use std::time::{Duration, Instant};

const A: TileId = TileId { lon0: 136, lat0: -8 };
const B: TileId = TileId { lon0: 136, lat0: -4 };
/// Pixels along a side of the tiles of the little world.
const PX: usize = 256;
const LON: f64 = 137.4417;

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
        if !can_download() {
            eprintln!("skipped: cjxl/djxl or curl missing");
            return None;
        }
        let spice = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("data").join("spice");
        if !spice.join("de440s.bsp").exists() || !spice.join("mar099s.bsp").exists() {
            eprintln!("skipped: SPICE kernels not downloaded");
            return None;
        }
        let turn = take_turn();
        let dir = scratch(name);
        std::os::unix::fs::symlink(&spice, dir.join("spice")).unwrap();
        let (w, h) = (1440usize, 720usize);
        let metres: Vec<u8> = (0..w * h).flat_map(|i| ((3000.0 + 400.0 * ((i % w) as f64 * 0.07).sin() * ((i / w) as f64 * 0.05).cos()) as u16).to_le_bytes()).collect();
        crate::geo::tests::write_global_raster(&dir.join(crate::geo::DEM_FILE), (w, h), 16, 1, &metres);
        let server = Server::start();
        let assets = Arc::new(Assets::open(&dir).expect("the little world opens"));
        assets.geo.ctx.set_offline(false);
        assets.geo.ctx.set_base_url(&server.base);
        let start = crate::sim::tests::linked_start(&assets.astro, LON, -4.0, crate::clock::unix_from_ymdhms(2021, 3, 10, 6, 0, 0.0), 240);
        Some(Fx { dir, server, assets, start, _turn: turn })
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
        let zip = padded_zip_bytes(t, PX, PX, f, 400_000);
        let n = zip.len();
        self.server.add(t, zip);
        n
    }

    fn game(&self, lon: f64, lat: f64, heading: f64) -> Game {
        let spec = StartSpec { lon, lat, unix: self.start, heading_deg: heading, max_slope_deg: 45.0 };
        let loaded = session::load_blocking(self.assets.clone(), Request::New { spec, chaos: Chaos::deterministic() }).expect("the game loads");
        Game::new(self.assets.clone(), loaded)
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

/// The telemetry as numbers that compare bit for bit (a sensor without a value is NaN).
fn signature(h: &[crate::sim::Stamped<[f32; NCH]>]) -> Vec<(u64, u64, Vec<u32>)> {
    h.iter().map(|s| (s.t.to_bits(), s.known.to_bits(), s.v.iter().map(|v| v.to_bits()).collect())).collect()
}

fn commands(g: &Game) -> Vec<(u32, u64, u64)> {
    g.sim.cmds.iter().map(|c| (c.id, c.sent.to_bits(), c.arrive.to_bits())).collect()
}

/// What two grounds say about the places around (lon, lat) at the given distances and bearings: how many places they
/// differ at (in height, material, albedo or thermal inertia), and how many places were looked at.
fn differences(old: &Arc<dyn Ground>, new: &Arc<dyn Ground>, (lon, lat): (f64, f64), distances: &[f64]) -> (usize, usize) {
    let (mut differ, mut seen) = (0, 0);
    for &d in distances {
        for bearing in (0..360).step_by(30) {
            let (lo, la) = destination(lon, lat, bearing as f64, d);
            let ((xo, yo), (xn, yn)) = (old.to_xy(lo, la), new.to_xy(lo, la));
            let (so, sn) = (old.surface(xo, yo), new.surface(xn, yn));
            let same = (old.height_at(xo, yo, 0.5) - new.height_at(xn, yn, 0.5)).abs() < 1e-3 && old.material(xo, yo) == new.material(xn, yn) && so.albedo == sn.albedo && so.ti == sn.ti;
            differ += !same as usize;
            seen += 1;
        }
    }
    (differ, seen)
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
    assert!(ctx.view().fresh().is_empty() && g.terrain.gen.tiles.fresh().is_empty(), "nothing arrived");
    assert!(fx.leftovers().is_empty(), "nothing was converted: {:?}", fx.leftovers());
    assert!(g.sim.game_over().is_none());
}

#[test]
fn a_tile_that_arrives_while_the_rover_drives_into_it_is_worked_in_and_the_rover_is_left_alone() {
    let Some(fx) = Fx::new("flow_arrival") else { return };
    fx.have(A, &checker(70, 190, 3));
    let len = fx.serve(B, &checker(190, 70, 3));
    // the download stops half way, at the gate, until the test lets it go on
    fx.server.set(B, Mode::Gate { after: len / 2 });
    let (lon, lat) = destination(LON, -4.0, 180.0, 400.0);
    let mut g = fx.game(lon, lat, 0.0);
    let ctx = fx.ctx();
    assert!(g.terrain.gen.tiles.contains(A) && !g.terrain.gen.tiles.contains(B));

    // the border is near: the tile is asked for at once, in the background
    g.update(0.5);
    let job = ctx.job(B).expect("a job for the tile north of the border");
    assert!(g.toast_text().is_some_and(|t| t.starts_with("downloading 5 m imagery E136_N-04")), "{:?}", g.toast_text());
    assert!(play_until(&mut g, 0.5, 60, |_| fx.server.gets(B) == 1 && job.stage() == Stage::Download && job.done.load(Ordering::Relaxed) > 0), "the download starts: {}", job.label());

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
    assert!((g.play_t - play0 - 50.0).abs() < 1e-6 && (g.sim.earth_time() - earth0 - 50.0).abs() < 1e-3);
    assert_eq!(job.stage(), Stage::Download);
    let shown = g.downloads();
    assert!(shown.iter().any(|(t, s)| *t == B && s.starts_with("downloading") && s.contains("MB")), "{:?}", shown);
    assert!(!ctx.is_ready(B) && !ctx.tile_dir(B).exists() && !g.terrain.gen.tiles.contains(B), "nothing of a tile that is not whole is seen");

    // the rover drives across the border on the fallback: the colour map and the procedural detail
    let id = g.sim.send_drive(vec![destination(lon, lat, 0.0, 1_400.0)], 4.0).unwrap();
    assert!(play_until(&mut g, 1.0, 240, |g| north_of_border(g, 150.0)), "the rover drives across the border");
    let p = g.sim.truth_pose();
    assert_eq!(TileId::containing(p.lon, p.lat), Some(B));
    assert!(Arc::ptr_eq(&ctx.job(B).unwrap(), &job) && fx.server.gets(B) == 1, "crossing the border asks for nothing again");
    assert!(!g.terrain.gen.tiles.contains(B) && !ctx.is_ready(B));
    assert!(g.sim.truth_pose().speed > 3.0, "the rover is on its way");

    // the download goes on: while the tile is extracted and converted the ground is the old one and it never shows a half tile
    let (cmds0, hist0, earth0) = (commands(&g), signature(&g.sim.history), g.sim.earth_time());
    fx.server.open(B);
    let mut before = (g.sim.ground().clone(), g.sim.truth_pose());
    let (mut seen, mut stages) = (None, Vec::new());
    let t0 = Instant::now();
    while seen.is_none() {
        assert!(t0.elapsed() < Duration::from_secs(120), "the tile was not worked in: {} ({})", job.label(), job.message());
        if ctx.is_ready(B) {
            assert!(ctx.tile_dir(B).join("ov.jxl").is_file() && ctx.tile_dir(B).join(MANIFEST).is_file() && ctx.tile_dir(B).join("c_0_0.jxl").is_file(), "a tile is seen whole or not at all");
        } else {
            assert!(!ctx.tile_dir(B).exists(), "a tile that is not whole is not there");
        }
        if stages.last() != Some(&job.stage()) {
            stages.push(job.stage());
        }
        let had = g.terrain.gen.tiles.contains(B);
        let (ground0, pose0) = (g.sim.ground().clone(), g.sim.truth_pose());
        g.update(0.5);
        let pose1 = g.sim.truth_pose();
        assert!(dist_bearing(pose0.lon, pose0.lat, pose1.lon, pose1.lat).0 < 4.0 * 0.5 * 1.5 + 0.3, "the rover jumped");
        let dv = pose1.speed - pose0.speed;
        assert!(
            (-2.0 * 0.5 - 1e-6..=0.6 * 0.5 + 1e-6).contains(&dv),
            "the speed changed by more than the rover can: {} -> {} (tile in {} -> {}, {:?}, over {:?}, commands {:?}, toast {:?})",
            pose0.speed,
            pose1.speed,
            had,
            g.terrain.gen.tiles.contains(B),
            job.stage(),
            g.sim.game_over(),
            g.sim.cmds.iter().map(|c| (c.id, c.truth_state().clone())).collect::<Vec<_>>(),
            g.toast_text()
        );
        if !had && g.terrain.gen.tiles.contains(B) {
            seen = Some((ground0, g.sim.ground().clone(), pose1));
        }
        before = (g.sim.ground().clone(), pose1);
        std::thread::sleep(Duration::from_millis(3));
    }
    let _ = before;
    let (old, new, p) = seen.unwrap();
    assert!(stages.contains(&Stage::Download) && job.stage() == Stage::Done, "{:?} {}", stages, job.label());
    assert!(!Arc::ptr_eq(&old, &new), "the ground was built again");
    assert_eq!(g.terrain.gen.tiles.fresh().len(), 1, "the tile is one that arrived");
    assert!(g.prefetch.is_empty() && g.downloads().is_empty(), "the tile is no longer being fetched");
    assert_eq!(fx.server.gets(B), 1);

    // the ground the rover stands on, and 40 m around it, is what it was; far away it is the new one
    let (near, near_seen) = differences(&old, &new, (p.lon, p.lat), &[0.0, 2.0, 7.0, 15.0, 25.0, 35.0, 40.0]);
    assert_eq!((near, near_seen), (0, 7 * 12), "the ground around the rover changed under it");
    let (far, far_seen) = differences(&old, &new, (p.lon, p.lat), &[300.0, 500.0, 800.0]);
    assert!(far > far_seen / 4, "the imagery changes the ground far from the rover: {} of {}", far, far_seen);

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
