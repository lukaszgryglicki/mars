//! The 5 m tiles that arrive while a game runs: the set of tiles a ground is made from, the order in which tiles are
//! fetched, and what is checked before a tile is kept.

use super::fixtures::*;
use super::*;

const A: TileId = TileId { lon0: 136, lat0: -8 };
const B: TileId = TileId { lon0: 136, lat0: -4 };
const C: TileId = TileId { lon0: 140, lat0: -4 };

fn wait_for(what: &str, secs: u64, mut ready: impl FnMut() -> bool) {
    let t0 = Instant::now();
    while !ready() {
        assert!(t0.elapsed() < Duration::from_secs(secs), "gave up waiting for {}", what);
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn what_an_arrived_tile_counts_for_rises_from_nothing_to_all_between_the_keep_and_the_full_distance() {
    let set = TileSet { tiles: [A, B].into_iter().collect(), fresh: vec![Fresh { tile: B, lon: 138.0, lat: -3.99 }] };
    let at = |d: f64| {
        let (lon, lat) = destination(138.0, -3.99, 90.0, d);
        set.weight(B, lon, lat)
    };
    for d in [0.0, 10.0, 49.9, FRESH_KEEP_M] {
        assert_eq!(at(d), 0.0, "{} m from where the tile arrived", d);
    }
    assert!((at(0.5 * (FRESH_KEEP_M + FRESH_FULL_M)) - 0.5).abs() < 1e-3);
    for d in [FRESH_FULL_M, 151.0, 1000.0, 50_000.0] {
        assert_eq!(at(d), 1.0, "{} m from where the tile arrived", d);
    }
    let mut last = 0.0;
    for i in 0..=200 {
        let w = at(i as f64);
        assert!(w >= last, "the weight falls at {} m: {} after {}", i, w, last);
        last = w;
    }
    // a tile that was there when the ground was made, and a place far from any arrival, count in full
    assert_eq!(set.weight(A, 138.0, -7.0), 1.0);
    assert_eq!(TileSet { tiles: [A].into_iter().collect(), fresh: Vec::new() }.weight(A, 138.0, -7.0), 1.0);
}

#[test]
fn a_chunk_that_comes_back_as_it_was_made_passes_and_one_that_does_not_is_refused() {
    let (w, h) = (100usize, 100usize);
    let src: Vec<u8> = (0..w * h).map(|i| (40 + (i % w) + (i / w) % 100) as u8).collect();
    let near: Vec<u8> = src.iter().enumerate().map(|(i, v)| v.wrapping_add((i % 5) as u8).wrapping_sub(2)).collect();
    let good = Check::of(&src, &near);
    assert_eq!(good.valid, (w * h) as u64);
    assert!(good.mean_err() < 3.0 && good.err_max <= 2 && good.lost == 0, "{:?}", good);
    assert!(good.verdict("a chunk").is_ok());
    // a picture turned upside down in brightness, and one that is gone altogether (what a cut-off file decodes to)
    for (what, back) in [("inverted", src.iter().map(|v| 255 - v).collect::<Vec<u8>>()), ("blank", vec![0u8; w * h])] {
        let e = Check::of(&src, &back).verdict("a chunk").expect_err(what);
        assert!(e.to_string().contains("does not come back as it was made"), "{}: {}", what, e);
    }
    // what has no data (brightness 2 or less) is not judged, and neither is a piece that is too small to judge
    let mut with_hole = src.clone();
    with_hole[..5000].fill(0);
    let c = Check::of(&with_hole, &vec![0u8; w * h]);
    assert_eq!(c.valid, 5000);
    assert!(Check::of(&src[..3000], &vec![0u8; 3000]).verdict("a small piece").is_ok());
    // the results of the pieces of a tile add up
    let mut sum = Check::default();
    sum.merge(Check::of(&src[..4000], &near[..4000]));
    sum.merge(Check::of(&src[4000..], &near[4000..]));
    assert_eq!((sum.valid, sum.err_sum, sum.err_max), (good.valid, good.err_sum, good.err_max));
}

/// A chunk on its way as the pool sees it when the decoder has finished: `decoded` is what came back, as a picture.
fn finished_encoding(dir: &Path, name: &str, source: &[u8], decoded: (usize, usize, &[u8]), (w, h): (usize, usize)) -> (Pool, PathBuf, PathBuf) {
    let work = dir.join("_work");
    let (pgm, check) = (work.join(format!("{}.pgm", name)), work.join(format!("{}.check.pgm", name)));
    jxl::write_pgm(&pgm, w, h, source).unwrap();
    jxl::write_pgm(&check, decoded.0, decoded.1, decoded.2).unwrap();
    let (tmp, dst) = (dir.join("ctx").join(format!("tmp_{}.jxl", name)), dir.join("ctx").join(format!("{}.jxl", name)));
    fs::write(&tmp, b"encoded").unwrap();
    // `true` stands for the decoder that has just finished well
    let child = Command::new("true").spawn().unwrap();
    (Pool { running: vec![Encoding { child, pgm, tmp, dst: dst.clone(), check: Some(check) }], max: 1, checks: Check::default() }, work.join(format!("{}.pgm", name)), dst)
}

#[test]
fn the_pool_keeps_a_chunk_that_comes_back_and_drops_one_that_does_not() {
    let dir = scratch("pool_check");
    let (w, h) = (96usize, 96usize);
    let src: Vec<u8> = (0..w * h).map(|i| (50 + (i % w) + (i / w)) as u8).collect();
    let params = ConvertParams::default();

    // it comes back: kept under its name, counted, and its scratch files are gone
    let near: Vec<u8> = src.iter().map(|v| v.saturating_add(1)).collect();
    let (mut pool, pgm, dst) = finished_encoding(&dir, "good", &src, (w, h, &near), (w, h));
    let prog = Progress::new();
    pool.drain(&prog, &params).unwrap();
    assert!(dst.is_file() && !pgm.exists() && !dir.join("ctx").join("tmp_good.jxl").exists());
    assert_eq!(prog.done.load(Ordering::Relaxed), 1);
    assert_eq!(pool.checks.valid, (w * h) as u64);

    // it comes back as another picture: nothing is kept, and the error says why
    let upside_down: Vec<u8> = src.iter().map(|v| 255 - v).collect();
    let (mut pool, pgm, dst) = finished_encoding(&dir, "bad", &src, (w, h, &upside_down), (w, h));
    let e = pool.drain(&Progress::new(), &params).unwrap_err();
    assert!(e.to_string().contains("does not come back as it was made"), "{}", e);
    assert!(!dst.exists() && !pgm.exists() && !dir.join("ctx").join("tmp_bad.jxl").exists(), "nothing of a chunk that failed its check is kept");

    // it comes back in another size
    let small = vec![100u8; 48 * 48];
    let (mut pool, _, dst) = finished_encoding(&dir, "size", &src, (48, 48, &small), (w, h));
    let e = pool.drain(&Progress::new(), &params).unwrap_err();
    assert!(e.to_string().contains("comes back as 48 x 48, not 96 x 96"), "{}", e);
    assert!(!dst.exists());
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_tile_that_arrives_is_taken_in_once_and_grounds_made_before_it_do_not_see_it() {
    if !jxl::tools_available() {
        eprintln!("skipped: cjxl/djxl missing");
        return;
    }
    let dir = scratch("take_in");
    let store = Arc::new(CtxStore::new(&dir));
    install(&store, &dir, A, 64, 64, &flat(100));
    let game = GameTiles::begin(&store);
    let before = game.view();
    assert!(before.contains(A) && !before.contains(B) && before.fresh().is_empty());

    // the tile arrives: the ground that is on show, and the one that is built from the set it has, do not see it
    let mut live = store.sampler();
    assert_eq!(live.tile_pixel_m(B), None);
    install(&store, &dir, B, 64, 64, &flat(160));
    assert!(live.tile_pixel_m(B).is_some());
    assert_eq!(live.pixel_m(-222.0, -4.0), live.tile_pixel_m(B));
    assert!(!game.view().contains(B), "nothing is taken in by itself");
    let mut old = store.sampler_in(&before);
    assert!(old.sample(138.0, -6.0, 5.0).is_some());
    assert!(old.sample(138.0, -2.0, 5.0).is_none(), "a sampler of the old set does not read the new tile");
    assert!(matches!(old.tile, Some((B, false, None, _))));
    assert_eq!(old.tile_pixel_m(B), None);
    assert_eq!(old.pixel_m(138.0, -4.0), None);
    assert_eq!(old.pixel_m(138.0, -4.0001), live.tile_pixel_m(A));
    assert!(store.sample(138.0, -2.0, 5.0).is_some(), "the store itself has it");

    // the game takes it in once, with the place the rover is expected at (it is near the next tile east of B too)
    assert_eq!(game.take_in(139.8, -3.9), vec![B]);
    assert!(game.take_in(139.8, -3.9).is_empty(), "a tile is taken in once");
    let now = game.view();
    assert!(now.contains(A) && now.contains(B) && now.len() == 2);
    assert_eq!(now.fresh().len(), 1);
    assert_eq!((now.fresh()[0].tile, now.fresh()[0].lon, now.fresh()[0].lat), (B, 139.8, -3.9));
    assert!(old.sample(138.0, -2.0, 5.0).is_none(), "a ground that was built before still does not see it");
    assert!(store.sampler_in(&now).sample(138.0, -2.0, 5.0).is_some_and(|v| v > 100.0));

    // the rover drove on while the ground was built: the place of the arrival moves, for that tile only
    install(&store, &dir, C, 64, 64, &flat(90));
    assert_eq!(game.take_in(139.8, -3.9), vec![C]);
    game.reanchor(&[B], 139.801, -3.89);
    let moved: Vec<(TileId, f64, f64)> = game.view().fresh().iter().map(|f| (f.tile, f.lon, f.lat)).collect();
    assert!(moved.contains(&(B, 139.801, -3.89)) && moved.contains(&(C, 139.8, -3.9)), "{:?}", moved);
    assert!(game.view().contains(B) && game.view().contains(C));

    // another game that begins (a new one being prepared beside this one) is made from every tile that is here, none of
    // them an arrival, and it changes nothing of this game's set
    let kept = game.view();
    let next = GameTiles::begin(&store);
    assert!(next.view().contains(C) && next.view().fresh().is_empty());
    assert!(next.take_in(139.8, -3.9).is_empty());
    next.reanchor(&[B, C], 1.0, 1.0);
    assert!(Arc::ptr_eq(&kept, &game.view()), "preparing another game leaves this one's ground as it was");

    // an arrival that is far behind the rover is forgotten: a ground made from now on has the tile in full
    assert!(game.take_in(139.8, -3.9 + 0.1).is_empty());
    assert!(game.view().fresh().is_empty() && game.view().contains(B) && game.view().contains(C));
    // a ground built from that set that the rover would drive on without B, though, has B arrive at the rover again
    game.reanchor(&[B], 1.0, 1.0);
    assert_eq!(game.view().fresh().iter().map(|f| (f.tile, f.lon, f.lat)).collect::<Vec<_>>(), vec![(B, 1.0, 1.0)]);

    // the ground the simulation moves by itself: the tiles the ground under the rover lacks count from where the rover is,
    // those it has stay as they are
    let have = TileSet::from_parts(vec![A, C], vec![Fresh { tile: C, lon: 139.8, lat: -3.9 }]);
    let at = game.view_at(Some(&have), 138.5, -4.5);
    let fresh: Vec<(TileId, f64, f64)> = at.fresh().iter().map(|f| (f.tile, f.lon, f.lat)).collect();
    assert_eq!(fresh, vec![(B, 138.5, -4.5)]);
    assert_eq!(at.weight(B, 138.5, -4.5), 0.0);
    assert!(Arc::ptr_eq(&at, &game.view()), "the game keeps that place");
    assert!(Arc::ptr_eq(&game.view_at(Some(&have), 138.5, -4.5), &at), "and nothing changes when it is asked again");
    assert!(Arc::ptr_eq(&game.view_at(None, 0.0, 0.0), &at), "a ground without imagery says nothing");
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_saved_game_goes_on_with_the_tiles_it_was_saved_with_and_tiles_that_came_since_arrive_at_the_rover() {
    if !jxl::tools_available() {
        eprintln!("skipped: cjxl/djxl missing");
        return;
    }
    let dir = scratch("resume_tiles");
    let store = Arc::new(CtxStore::new(&dir));
    install(&store, &dir, A, 64, 64, &flat(100));
    install(&store, &dir, C, 64, 64, &flat(90));
    // saved: made from A and C, with C an arrival not yet in full at the place it came at
    let saved = TileSet::from_parts(vec![A, C], vec![Fresh { tile: C, lon: 139.9, lat: -4.1 }]);
    // since the save, B came near the rover, a tile far away came too, and C was deleted
    install(&store, &dir, B, 64, 64, &flat(160));
    let far = TileId { lon0: -100, lat0: 0 };
    install(&store, &dir, far, 64, 64, &flat(120));
    fs::remove_dir_all(store.tile_dir(C)).unwrap();
    let (game, gone) = GameTiles::resume(&store, &saved, 137.9, -4.05);
    let v = game.view();
    assert_eq!(gone, vec![C], "a tile of the saved ground that is no longer here is told about");
    assert!(v.contains(A) && v.contains(B) && !v.contains(C) && !v.contains(far));
    let fresh: Vec<(TileId, f64, f64)> = v.fresh().iter().map(|f| (f.tile, f.lon, f.lat)).collect();
    assert_eq!(fresh, vec![(B, 137.9, -4.05)], "B arrives at the rover, not under it");
    assert_eq!(v.weight(B, 137.9, -4.05), 0.0);

    // C is back: the saved arrival keeps its place, and B (here now, within reach of the rover) arrives at the rover
    install(&store, &dir, C, 64, 64, &flat(90));
    let (game, gone) = GameTiles::resume(&store, &saved, 139.9, -4.1);
    assert!(gone.is_empty());
    let v = game.view();
    assert!(v.contains(A) && v.contains(C) && v.contains(B) && !v.contains(far));
    let fresh: Vec<(TileId, f64, f64)> = v.fresh().iter().map(|f| (f.tile, f.lon, f.lat)).collect();
    assert_eq!(fresh, vec![(C, 139.9, -4.1), (B, 139.9, -4.1)]);
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_tile_that_is_ready_far_from_the_rover_waits_until_the_rover_is_near_and_distances_run_round_the_planet() {
    // zero on the tile, the distance to its edge off it, and across the antimeridian
    let km = |d: f64| d / 1000.0;
    assert_eq!(A.distance_m(138.0, -6.0), 0.0);
    // half a degree of longitude at 6 degrees south is 29.4 km; a degree of latitude is 59.2 km
    assert!((km(A.distance_m(140.5, -6.0)) - 29.4).abs() < 1.0 && (km(A.distance_m(135.5, -6.0)) - 29.4).abs() < 1.0);
    assert!((km(A.distance_m(138.0, -3.0)) - 59.2).abs() < 1.0 && (km(A.distance_m(138.0, -9.0)) - 59.2).abs() < 1.0);
    let (west, east) = (TileId { lon0: 176, lat0: -4 }, TileId { lon0: -180, lat0: -4 });
    assert_eq!((west.distance_m(179.0, -2.0), east.distance_m(-179.0, -2.0)), (0.0, 0.0));
    assert!((km(west.distance_m(-179.5, -2.0)) - 29.6).abs() < 1.0 && (km(east.distance_m(179.5, -2.0)) - 29.6).abs() < 1.0);

    if !jxl::tools_available() {
        eprintln!("skipped: cjxl/djxl missing");
        return;
    }
    let dir = scratch("take_in_far");
    let store = Arc::new(CtxStore::new(&dir));
    install(&store, &dir, A, 64, 64, &flat(100));
    let game = GameTiles::begin(&store);
    // something else finished a tile on the other side of the planet (a download of presets runs beside the game)
    let far = TileId { lon0: -100, lat0: 0 };
    install(&store, &dir, far, 64, 64, &flat(120));
    assert!(game.take_in(138.0, -6.0).is_empty(), "a tile a hundred degrees away is no reason to build the ground again");
    assert!(!game.view().contains(far) && game.view().fresh().is_empty());
    // a tile at the edge of the range is taken in, one beyond it is not
    let (edge, beyond) = (TileId { lon0: 144, lat0: -8 }, TileId { lon0: 148, lat0: -8 });
    install(&store, &dir, edge, 64, 64, &flat(110));
    install(&store, &dir, beyond, 64, 64, &flat(130));
    // the rover is 25 km west of the tile `edge` (144 to 148 degrees east): that one is within range, `beyond` (148 to 152) is not
    let (lon, lat) = destination(144.0, -6.0, 270.0, 25_000.0);
    assert_eq!(game.take_in(lon, lat), vec![edge], "the tile that is 25 km away is taken in, the one that is 4 degrees farther is not");
    // the rover comes near the one that waited, and a tile that has been waiting is taken in like any other
    assert_eq!(game.take_in(-98.0, 2.0), vec![far]);
    assert!(game.view().contains(far) && game.view().contains(edge) && !game.view().contains(beyond));
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn a_tile_that_is_made_has_a_manifest_of_what_was_checked_and_the_memory_stays_within_the_budget() {
    if !jxl::tools_available() {
        eprintln!("skipped: cjxl/djxl missing");
        return;
    }
    let dir = scratch("manifest");
    let store = CtxStore::new(&dir);
    // 2 x 2 chunks, a hole in a corner
    let (w, h) = (2300usize, 2100usize);
    install(&store, &dir, A, w, h, &|x, y| if x < 100 && y < 100 { 0 } else { 60 + ((x / 9 + y / 7) % 9) as u8 * 15 });
    assert!(store.is_ready(A));
    let m: serde_json::Value = serde_json::from_slice(&fs::read(store.tile_dir(A).join(MANIFEST)).unwrap()).unwrap();
    assert_eq!((m["format"].as_u64(), m["tile"].as_str(), m["kind"].as_str(), m["verified"].as_bool()), (Some(1), Some("E136_N-08"), Some("lossy"), Some(true)));
    assert_eq!((m["width"].as_u64(), m["height"].as_u64(), m["chunks"].as_u64(), m["chunk"].as_u64()), (Some(w as u64), Some(h as u64), Some(4), Some(CHUNK as u64)));
    assert!(m["checked_pixels"].as_u64().is_some_and(|n| n >= (w * h - 100 * 100) as u64 && n < (w * h) as u64 * 11 / 10), "the pixels of the chunks that have data, and those of the overview: {}", m["checked_pixels"]);
    assert!(m["mean_error"].as_f64().unwrap() < MAX_MEAN_ERR && m["bright_pixels_lost"].as_u64() == Some(0), "{}", m);
    assert_eq!(m["source"]["name"].as_str(), Some("fixture_E136_N-08.zip"));
    assert!(m["why"].as_str().is_some_and(|s| s.contains("compared")), "{}", m["why"]);
    let on_disk: Vec<String> = fs::read_dir(store.tile_dir(A)).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().to_string()).collect();
    for want in ["c_0_0.jxl", "c_0_1.jxl", "c_1_0.jxl", "c_1_1.jxl", "ov.jxl", MANIFEST] {
        assert!(on_disk.iter().any(|f| f == want), "{} is missing from {:?}", want, on_disk);
    }
    assert!(!dir.join("ctx").join("E136_N-08.partial").exists() && fs::read_dir(dir.join("_work")).unwrap().all(|e| e.unwrap().file_name().to_string_lossy().ends_with(".lock")), "nothing is left to clean up");
    // what converting a real tile (47 000 px wide) takes at the most: far below the 32 GB that conversions may use
    assert!(conversion_peak(50_000, 16) <= mosaic::DEFAULT_BUDGET, "{} bytes", conversion_peak(50_000, 16));
    assert!(conversion_peak(50_000, ConvertParams::default().procs) < 8 << 30, "{} bytes", conversion_peak(50_000, ConvertParams::default().procs));
    assert_eq!(m["peak_memory_bytes"].as_u64(), Some(conversion_peak(w, ConvertParams::default().procs)));
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn the_tile_under_the_rover_is_fetched_before_the_tiles_that_were_asked_for_earlier() {
    if !can_download() {
        eprintln!("skipped: cjxl/djxl or curl missing");
        return;
    }
    let dir = scratch("urgent");
    let _turn = take_turn();
    let server = Server::start();
    let store = Arc::new(CtxStore::new(&dir));
    let _shut = ShutdownOnDrop(store.clone());
    store.set_offline(false);
    store.set_base_url(&server.base);
    let d = TileId { lon0: 144, lat0: -4 };
    for t in [A, B, C, d] {
        server.add(t, zip_bytes(t, 64, 64, &flat(100)));
    }
    // a download is going on (stopped at the gate) and three tiles are asked for while it does
    server.set(A, Mode::Gate { after: 10 });
    let running = store.ensure(A);
    wait_for("the first download", 60, || server.gets(A) == 1);
    let queued: Vec<Arc<Progress>> = [B, C, d].into_iter().map(|t| store.ensure(t)).collect();
    wait_for("the others to queue", 60, || queued.iter().all(|p| p.queued.load(Ordering::Relaxed)));
    assert_eq!(server.order(), vec![A.name()], "the others wait for their turn, they are not started");
    assert!(queued.iter().all(|p| p.label().contains("waiting")), "{:?}", queued.iter().map(|p| p.label()).collect::<Vec<_>>());
    // the rover comes to the last of them, and to one that was never asked for: that changes nothing
    store.prioritize(TileId { lon0: 8, lat0: 8 });
    assert!(store.job(TileId { lon0: 8, lat0: 8 }).is_none(), "prioritize starts nothing");
    store.prioritize(d);
    wait_for("the others to give way", 60, || queued[0].label().contains("the tile under the rover goes first"));
    server.open(A);
    wait_for("all downloads", 120, || running.is_finished() && queued.iter().all(|p| p.is_finished()));
    assert_eq!(running.stage(), Stage::Done);
    assert!(queued.iter().all(|p| p.stage() == Stage::Done), "{:?}", queued.iter().map(|p| p.label()).collect::<Vec<_>>());
    let order = server.order();
    assert_eq!((order[0].as_str(), order[1].as_str()), ("E136_N-08", "E144_N-04"), "the tile the rover is on comes right after the running download: {:?}", order);
    assert_eq!(order.len(), 4);
    assert!([A, B, C, d].iter().all(|t| store.is_ready(*t)));
    fs::remove_dir_all(&dir).ok();
}

#[test]
fn asking_for_a_tile_again_joins_its_job_and_only_a_failed_job_is_replaced() {
    if !can_download() {
        eprintln!("skipped: cjxl/djxl or curl missing");
        return;
    }
    let dir = scratch("dedupe");
    let _turn = take_turn();
    let server = Server::start();
    let store = Arc::new(CtxStore::new(&dir));
    let _shut = ShutdownOnDrop(store.clone());
    store.set_offline(false);
    store.set_base_url(&server.base);
    server.add(B, zip_bytes(B, 64, 64, &flat(100)));
    server.set(B, Mode::Status(404));
    let first = store.ensure(B);
    for _ in 0..5 {
        assert!(Arc::ptr_eq(&store.ensure(B), &first) && Arc::ptr_eq(&store.ensure_first(B), &first), "a second request joins the job that is there");
    }
    wait_for("the refusal", 60, || first.stage() == Stage::Failed && first.ended.load(Ordering::Relaxed));
    assert!(first.label().starts_with("failed: download failed"), "{}", first.label());
    assert!(!store.is_ready(B) && !dir.join("ctx").join("E136_N-04").exists() && !dir.join("ctx").join("E136_N-04.partial").exists());
    // the server is better now: a job that failed is not joined, a new one is made, and it succeeds
    server.set(B, Mode::Normal);
    store.prioritize(B);
    assert!(Arc::ptr_eq(&store.job(B).unwrap(), &first) && first.stage() == Stage::Failed, "prioritize does not revive a failed job");
    let second = store.ensure(B);
    assert!(!Arc::ptr_eq(&second, &first));
    wait_for("the tile", 60, || second.is_finished());
    assert_eq!(second.stage(), Stage::Done, "{}", second.label());
    assert!(store.is_ready(B));
    // asking for a tile that is here starts no download
    let gets = server.gets(B);
    assert_eq!(store.ensure(B).stage(), Stage::Done);
    assert_eq!(server.gets(B), gets);
    fs::remove_dir_all(&dir).ok();
}
