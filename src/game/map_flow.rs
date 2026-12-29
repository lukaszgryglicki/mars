//! The map page in the running game: it follows the vehicle on show (the rover as it drives, the place under an orbiter as it
//! flies), marks the rover with a dart that points where it heads, and shows where the camera on show looks: the cone of the
//! rover's view, the ground in an orbiter's picture. The real data of Gale stands in for the planet; a test without the data
//! prints `SKIP` and does not count.

use super::tests::gale_game;
use super::*;
use crate::gfx::{Canvas, H, W};
use crate::mappage::{map, MAP};
use crate::pages::Draw;
use crate::ui::Ui;

/// A morning at Gale: the Sun is up there and every way to Earth is open.
fn morning() -> f64 {
    crate::clock::unix_from_ymdhms(2021, 3, 10, 6, 0, 0.0)
}

/// The map page as it is drawn now.
fn draw_map(g: &mut Game) -> Canvas {
    let prefs = Prefs::default();
    let mut c = Canvas::new(W, H);
    let mut ui = Ui::default();
    let mut d = Draw { c: &mut c, ui: &mut ui, prefs: &prefs, frame: 0, t: 0.0 };
    map(&mut d, g);
    c
}

/// The middle of the map on the screen, where the vehicle that the map follows is.
fn middle() -> (i32, i32) {
    (MAP.x + MAP.w / 2, MAP.y + MAP.h / 2)
}

fn luminance(c: &Canvas, x: i32, y: i32) -> f64 {
    let [r, g, b] = crate::gfx::unpack(c.get(x, y));
    (r as f64 + g as f64 + b as f64) / 3.0
}

/// The great-circle distance between two places (m) and the true bearing from the first to the second (degrees).
fn apart(a: (f64, f64), b: (f64, f64)) -> (f64, f64) {
    dist_bearing(a.0, a.1, b.0, b.1)
}

#[test]
fn a_driving_map_keeps_its_detail_on_the_first_tick_after_zooming_in() {
    let Some(mut g) = gale_game(morning()) else { return };
    let p = g.sim.view_pose();
    for r in &mut g.sim.ring {
        r.pose.speed = 1.1;
        (r.pose.lon, r.pose.lat) = destination(p.lon, p.lat, 90.0, 1.1 * (r.pose.t - p.t));
    }
    for time in [2.0, 5.0, 10.0, 60.0, 0.0] {
        let prefs = Prefs { detail_use_time_s: time, ..Prefs::default() };
        g.sim.step_acc = 0.09;
        for extent in [12.0, 0.03, 0.03] {
            g.map.extent_km = extent;
            let p = g.sim.view_pose();
            let mut view = crate::mapview::Geom::for_extent(extent, p.lon, p.lat, 1434, 1126);
            g.map_detail(&mut view, &prefs);
            if extent == 0.03 {
                let level = g.views.map_level;
                assert!((26.0..28.0).contains(&level.seconds), "{time}: {level:?}");
                assert_eq!(level.fetch, time < 60.0, "{time}: {level:?}");
                assert_eq!(view.filter_width == 1.0, level.fetch, "{time}: {level:?}");
                g.update(1.0 / 60.0);
            }
        }
    }
}

#[test]
fn the_map_follows_the_rover_as_it_drives_and_its_dart_points_the_way_it_goes() {
    let Some(mut g) = gale_game(morning()) else { return };
    g.map.extent_km = 0.5;
    let p0 = g.sim.view_pose();
    let ahead = p0.heading as f64 + g.grid_deg(p0.lon, p0.lat);
    let (lon, lat) = destination(p0.lon, p0.lat, ahead, 150.0);
    g.add_waypoint(lon, lat).expect("a waypoint 150 m ahead");
    g.send_plan().expect("the plan is sent");
    let (mut last, mut moved, mut checked) = ((p0.lon, p0.lat), 0.0, 0);
    for _ in 0..360 {
        g.update(10.0);
        let p = g.sim.view_pose();
        let c = draw_map(&mut g);
        let view = g.map.last.expect("the map was drawn");
        assert!((view.lon_c - p.lon).abs() < 1e-9 && (view.lat_c - p.lat).abs() < 1e-9, "the map follows the rover as last reported");
        assert_eq!(c.get(middle().0, middle().1), crate::gfx::pal::BLACK, "the place of the rover is in the middle of the map");
        let (step, bearing) = apart(last, (p.lon, p.lat));
        if step > 3.0 {
            // where it drives is where its dart points
            let heading = p.heading as f64 + g.grid_deg(p.lon, p.lat);
            assert!(wrap180(bearing - heading).abs() < 20.0, "it drove to {:.0} degrees with its dart at {:.0}", bearing, heading);
            let fwd = view.bearing_dir(p.lon, p.lat, heading);
            let at = |k: f64| c.get((middle().0 as f64 + k * fwd.0).round() as i32, (middle().1 as f64 + k * fwd.1).round() as i32);
            assert_eq!(at(6.0), crate::gfx::pal::RED, "the dart is ahead of the rover");
            assert!([crate::gfx::pal::RED, crate::gfx::pal::WHITE].contains(&at(9.0)), "its point reaches far ahead");
            assert!(![crate::gfx::pal::RED, crate::gfx::pal::WHITE].contains(&at(-10.0)), "and nothing of it is behind the rover");
            moved += step;
            last = (p.lon, p.lat);
            checked += 1;
        }
        if moved > 60.0 && checked >= 3 {
            return;
        }
    }
    panic!("the rover drove {:.0} m in an hour ({} checks)", moved, checked);
}

#[test]
fn the_cone_of_the_rover_camera_lies_where_the_camera_looks_and_is_as_wide_as_its_view() {
    let Some(mut g) = gale_game(morning()) else { return };
    g.map.extent_km = 2.5;
    let p = g.sim.view_pose();
    let grid = g.grid_deg(p.lon, p.lat);
    // a place 100 pixels east of the rover, and one 100 pixels east-north-east (30 degrees north of east)
    let (east, ene) = ((middle().0 + 100, middle().1), (middle().0 + 87, middle().1 - 50));
    let mut seen = |az_true: f64, fov: f64| {
        (g.cam.az, g.cam.fov) = (wrap360(az_true - grid), fov);
        let c = draw_map(&mut g);
        (luminance(&c, east.0, east.1), luminance(&c, ene.0, ene.1))
    };
    let (east_lit, ene_wide) = seen(90.0, 70.0);
    let (east_dark, _) = seen(270.0, 70.0);
    let (_, ene_narrow) = seen(90.0, 40.0);
    assert!(east_lit > east_dark + 4.0, "the cone brightens the ground the camera looks at: {} vs {}", east_lit, east_dark);
    assert!(ene_wide > ene_narrow + 4.0, "30 degrees off the middle is in a view 70 degrees wide, not in one 40 wide: {} vs {}", ene_wide, ene_narrow);
}

#[test]
fn the_map_follows_an_orbiter_and_shows_the_ground_in_its_picture_or_the_way_it_looks_into_the_sky() {
    let Some(mut g) = gale_game(morning()) else { return };
    g.map.extent_km = 500.0;
    g.look_through(Node::Lmo);
    (g.cam.az, g.cam.el, g.cam.fov) = (0.0, -90.0, 40.0);
    let c = draw_map(&mut g);
    let fix = crate::orbiter::fix(&g.assets.astro, g.view_time(), Node::Lmo).expect("LMO is somewhere");
    let view = g.map.last.unwrap();
    assert!((view.lon_c - fix.lon).abs() < 1e-6 && (view.lat_c - fix.lat).abs() < 1e-6, "the map follows the place under LMO");
    let green = (-15..=15).flat_map(|dx| (-15..=15).map(move |dy| (dx, dy))).filter(|(dx, dy)| c.get(middle().0 + dx, middle().1 + dy) == crate::gfx::pal::GREEN).count();
    assert!(green > 20, "LMO's green dart is in the middle: {} pixels", green);

    // straight down, 40 degrees wide: the ground in its picture is round the place under it, some 2 h tan(20) across
    let (w, h) = g.resolution(&Prefs::default());
    let o = g.orbiter_on_map(w, h, 600.0, 20.0).unwrap();
    let n = crate::orbview::FOOTPRINT_PER_SIDE;
    assert_eq!(o.outline.len(), 4 * n);
    assert!(o.outline.iter().all(|p| p.2), "all of the picture is ground");
    let (left, right) = (o.outline[3 * n + n / 2], o.outline[n + n / 2]);
    let across = apart((left.0, left.1), (right.0, right.1)).0;
    let flat = 2.0 * fix.alt_m * (20.0 * DEG).tan();
    assert!(across > flat && across < 1.15 * flat, "{:.0} km across, {:.0} km on flat ground", across / 1000.0, flat / 1000.0);
    let side = |a: (f64, f64, bool), b: (f64, f64, bool)| (b.0 - a.0) * (fix.lat - a.1) - (b.1 - a.1) * (fix.lon - a.0);
    let signs: Vec<f64> = (0..4).map(|k| side(o.outline[k * n], o.outline[((k + 1) % 4) * n])).collect();
    assert!(signs.iter().all(|s| *s > 0.0) || signs.iter().all(|s| *s < 0.0), "the place under LMO is inside the outline: {:?}", signs);
    // its ground track runs through it, the way it goes
    assert_eq!(o.track.len(), 61);
    let (_, way) = apart(o.track[29], o.track[31]);
    assert!(wrap180(way - fix.heading_deg).abs() < 5.0, "the track goes to {} and LMO heads to {}", way, fix.heading_deg);
    // a hundredth of a degree: the picture is some 70 m of ground
    g.cam.fov = 0.01;
    let o = g.orbiter_on_map(w, h, 0.0, 20.0).unwrap();
    let across = apart((o.outline[3 * n + n / 2].0, o.outline[3 * n + n / 2].1), (o.outline[n + n / 2].0, o.outline[n + n / 2].1)).0;
    assert!(across > 50.0 && across < 100.0, "{} m across", across);

    // a camera turned to the sky shows no ground: the map shows which way it looks, from the place under it
    (g.cam.el, g.cam.fov) = (30.0, 60.0);
    let o = g.orbiter_on_map(w, h, 0.0, 20.0).unwrap();
    assert!(o.outline.iter().all(|p| !p.2), "the sky has no ground");

    // five seconds on, the map has followed LMO some 3 km a second along its track; a pan stops it, FOLLOW (c) starts it again
    play_seconds(&mut g, 5.0);
    draw_map(&mut g);
    let moved = apart((fix.lon, fix.lat), (g.map.last.unwrap().lon_c, g.map.last.unwrap().lat_c)).0;
    assert!(moved > 12_000.0 && moved < 20_000.0, "the map moved {} m in 5 s", moved);
    assert!(crate::mappage::map_key(&mut g, crate::ui::Key::Left, crate::ui::Mods::NONE));
    let held = g.map.centre.expect("a pan holds the map");
    play_seconds(&mut g, 2.0);
    draw_map(&mut g);
    assert_eq!((g.map.last.unwrap().lon_c, g.map.last.unwrap().lat_c), held, "a map moved by a hand stays where it is put");
    assert!(crate::mappage::map_key(&mut g, crate::ui::Key::Char('c'), crate::ui::Mods::NONE));
    draw_map(&mut g);
    let centre = |g: &Game| (g.map.last.unwrap().lon_c, g.map.last.unwrap().lat_c);
    assert!(apart(centre(&g), g.vehicle_place()).0 < 0.01, "FOLLOW: back on LMO");
    // and on the rover again the map follows the rover
    g.look_through(Node::Rover);
    draw_map(&mut g);
    let p = g.sim.view_pose();
    assert!(apart(centre(&g), (p.lon, p.lat)).0 < 0.01, "the map follows the rover again");
}

/// Plays `seconds` of the game in steps of half a second, as the frames of the console do.
fn play_seconds(g: &mut Game, seconds: f64) {
    let mut left = seconds;
    while left > 1e-9 {
        let d = left.min(0.5);
        g.update(d);
        left -= d;
    }
}

/// The ground in the picture of an orbiter looking straight down, `fov` degrees wide, its width `yaw` degrees clockwise from
/// east, on the map of the whole planet, at `unix`.
fn nadir_footprint(g: &Game, node: Node, unix: f64, fov: f64, yaw: f64) -> (crate::orbiter::Fix, Canvas, crate::mapview::Geom) {
    let fix = crate::orbiter::fix(&g.assets.astro, unix, node).unwrap();
    let e = crate::astro::enu(fix.lon, fix.lat);
    let cam = crate::orbview::OrbitCam { yaw: yaw * DEG, pitch: -90.0 * DEG, fov: fov * DEG, roll: 0.0 };
    let outline = crate::orbview::footprint(&fix, &e, &cam, 640, 336, crate::orbview::FOOTPRINT_PER_SIDE, None);
    assert!(outline.iter().all(|p| p.2), "all of the picture is ground");
    let view = crate::mapview::Geom::global(MAP.w, MAP.h);
    let mut c = Canvas::new(W, H);
    c.fill_rect(MAP.x, MAP.y, MAP.w, MAP.h, crate::gfx::pal::BLACK);
    crate::mappage::draw_footprint(&mut c, &view, &outline, (fix.lon, fix.lat));
    (fix, c, view)
}

#[test]
fn the_ground_in_the_picture_of_an_orbiter_is_drawn_where_it_lies_across_the_edge_of_the_map_and_round_a_pole() {
    let Some(g) = gale_game(morning()) else { return };
    let lit = |c: &Canvas, view: &crate::mapview::Geom, lon: f64, lat: f64| {
        let (x, y) = view.to_px(lon, lat);
        c.get(x as i32 + MAP.x, y as i32 + MAP.y) != crate::gfx::pal::BLACK
    };
    let size = |c: &Canvas| (MAP.y..MAP.bottom()).flat_map(|y| (MAP.x..MAP.right()).map(move |x| (x, y))).filter(|&(x, y)| c.get(x, y) != crate::gfx::pal::BLACK).count();
    // LMO over 179 E: the place under it is shaded, and the middle of the map is not
    let (fix, c, view) = nadir_footprint(&g, Node::Lmo, crate::clock::unix_from_ymdhms(2026, 12, 23, 1, 34, 40.0), 70.0, 0.0);
    assert!(fix.lon > 178.0 && fix.lat.abs() < 5.0, "LMO at {} {}", fix.lon, fix.lat);
    assert!(lit(&c, &view, fix.lon, fix.lat) && !lit(&c, &view, 0.0, 0.0) && !lit(&c, &view, 0.0, fix.lat), "the place under LMO, not the middle of the map");
    // as much of the map as over the middle of it, some minutes later
    let mut t = crate::clock::unix_from_ymdhms(2026, 12, 23, 1, 34, 40.0);
    let middle = loop {
        t += 20.0;
        let f = crate::orbiter::fix(&g.assets.astro, t, Node::Lmo).unwrap();
        if f.lon.abs() < 20.0 && f.lat.abs() < 30.0 {
            break nadir_footprint(&g, Node::Lmo, t, 70.0, 0.0);
        }
        assert!(t < crate::clock::unix_from_ymdhms(2026, 12, 24, 1, 0, 0.0));
    };
    assert!(lit(&middle.1, &middle.2, middle.0.lon, middle.0.lat));
    let (n, m) = (size(&c), size(&middle.1));
    assert!(n as f64 > 0.5 * m as f64 && (n as f64) < 2.0 * m as f64, "{} pixels across the edge, {} in the middle", n, m);
    // MPO at the highest latitude of its orbit (63 degrees), 7400 km up, 32 degrees wide from north to south (all of it ground):
    // the ground round the pole, all along the top (or the bottom) of the map
    let start = crate::clock::unix_from_ymdhms(2026, 12, 23, 0, 0, 0.0);
    let highest = (0..4320).map(|k| start + 20.0 * k as f64).max_by(|&a, &b| {
        let lat = |t: f64| crate::orbiter::fix(&g.assets.astro, t, Node::Mpo).unwrap().lat.abs();
        lat(a).total_cmp(&lat(b))
    });
    let (fix, c, view) = nadir_footprint(&g, Node::Mpo, highest.unwrap(), 32.0, 90.0);
    assert!(fix.lat.abs() > 60.0, "MPO at {} {}", fix.lon, fix.lat);
    let pole = 89.5 * fix.lat.signum();
    assert!([-179.0, -90.0, 0.0, 90.0, 179.0].iter().all(|&lon| lit(&c, &view, lon, pole)), "round the pole at {} {}", fix.lon, fix.lat);
    assert!(!lit(&c, &view, 0.0, 0.0) && !lit(&c, &view, 0.0, -pole), "not the rest of the planet");
}

/// The mean difference of a pixel of the map from the mean of its four neighbours: how much fine detail the map shows.
fn map_detail(c: &Canvas) -> f64 {
    let (mut sum, mut n) = (0.0, 0usize);
    for y in (MAP.y + 8..MAP.y + MAP.h - 8).step_by(2) {
        for x in (MAP.x + 8..MAP.x + MAP.w - 8).step_by(2) {
            sum += (luminance(c, x, y) - 0.25 * (luminance(c, x - 1, y) + luminance(c, x + 1, y) + luminance(c, x, y - 1) + luminance(c, x, y + 1))).abs();
            n += 1;
        }
    }
    sum / n as f64
}

/// A map whose middle the rover's fine ground holds and whose corner it does not reads the ground of its place; the grounds
/// read for other places are forgotten when the randomness of the game changes.
#[test]
fn a_map_reads_the_ground_of_its_place_for_its_corners_too_and_defers_fleeting_views() {
    let Some(mut g) = gale_game(morning()) else { return };
    if !super::tests::overview_ready(&g) {
        return;
    }
    g.map.extent_km = 12.0;
    let (rlon, rlat, edge) = (g.terrain.gen.region.lon, g.terrain.gen.region.lat, g.terrain.gen.region.near_fade().0);
    let place = destination(rlon, rlat, 90.0, edge - 2_000.0);
    assert!(crate::orbview::within_near(&g.terrain.gen, place.0, place.1), "the middle of the map is on the rover's fine ground");
    g.map.centre = Some(place);
    let _ = draw_map(&mut g);
    assert!(g.reading_map_model(), "its eastern corners are beyond it");
    let t0 = std::time::Instant::now();
    while g.map_models().is_empty() {
        assert!(t0.elapsed().as_secs() < 300, "the ground of the place was not read");
        std::thread::sleep(std::time::Duration::from_millis(20));
        let _ = draw_map(&mut g);
    }
    let _ = draw_map(&mut g);
    assert!(!g.reading_map_model(), "the ground read around the middle holds all of the map");
    g.set_random_level(0.5);
    g.set_random_level(0.25);
    assert!(g.map_models().is_empty(), "made with the randomness the game had");
    g.look_through(Node::Lmo);
    assert!(g.map.centre.is_none());
    let under = g.vehicle_place();
    g.map.extent_km = 9.0;
    let _ = draw_map(&mut g);
    eprintln!("following LMO {:?}", g.views.map_level);
    assert!(g.views.map_level.scale > 1.0);
    if !g.views.map_level.fetch {
        assert!(!g.reading_map_model() && g.map_models().is_empty());
    }
    if dist_bearing(under.0, under.1, rlon, rlat).0 > 600_000.0 {
        g.map.centre = Some(under);
        let _ = draw_map(&mut g);
        assert!(g.reading_map_model(), "the same map put there by the operator reads its ground");
    }
}

/// A map that was moved to a place far from the rover is not the whole-planet picture magnified: the ground of the place is
/// read in the background, and the map is drawn from it as finely as a map of the rover's own ground.
#[test]
fn a_close_map_of_a_place_far_from_the_rover_reads_its_ground_and_draws_it_from_the_best_data() {
    let Some(mut g) = gale_game(morning()) else { return };
    if !super::tests::overview_ready(&g) {
        return;
    }
    g.map.extent_km = 12.0;
    let at_rover = {
        let _ = draw_map(&mut g);
        let t0 = std::time::Instant::now();
        while g.map.refining() && t0.elapsed().as_secs() < 120 {
            std::thread::sleep(std::time::Duration::from_millis(20));
            let _ = draw_map(&mut g);
        }
        map_detail(&draw_map(&mut g))
    };
    assert!(g.map_models().is_empty() && !g.reading_map_model(), "the rover's own ground needs no other");
    // 600 km to the east: beyond every window of the rover's ground
    let far = destination(137.4417, -4.5895, 90.0, 600_000.0);
    g.map.centre = Some(far);
    let coarse = map_detail(&draw_map(&mut g));
    assert!(g.reading_map_model(), "the windows of the place are read");
    let t0 = std::time::Instant::now();
    while g.map_models().is_empty() || g.map.refining() {
        assert!(t0.elapsed().as_secs() < 300, "the ground of the place was not read");
        std::thread::sleep(std::time::Duration::from_millis(20));
        let _ = draw_map(&mut g);
    }
    let model = g.map_models()[0].clone();
    assert!(crate::orbview::within_near(&model, far.0, far.1));
    assert_eq!((model.world.lon0, model.world.lat0), (g.terrain.gen.world.lon0, g.terrain.gen.world.lat0), "in the frame of the game");
    let fine = map_detail(&draw_map(&mut g));
    eprintln!("detail of a 12 km map: {:.3} at the rover, {:.3} far away from the whole-planet picture, {:.3} from the ground read for it", at_rover, coarse, fine);
    assert!(fine > 2.0 * coarse && fine > 0.3 * at_rover, "{} {} {}", at_rover, coarse, fine);
    // the map itself (without the lines drawn over it), from the whole-planet picture alone and with the ground read for it
    let raster_detail = |models: &[Arc<crate::terrain::Generator>]| {
        let ov = g.assets.overview();
        let geom = crate::mapview::Geom::for_extent(12.0, far.0, far.1, 280, 223);
        let r = crate::mapview::render_raster(crate::mapview::Layer::Colour, geom, &crate::mapview::Sources { terrain: &g.terrain, overview: ov.as_deref(), mid: None, models });
        let l = |x: usize, y: usize| r.rgb[(y * 280 + x) * 3..(y * 280 + x) * 3 + 3].iter().map(|&v| v as f64).sum::<f64>() / 3.0;
        (1..222).flat_map(|y| (1..279).map(move |x| (x, y))).map(|(x, y)| (l(x, y) - 0.25 * (l(x - 1, y) + l(x + 1, y) + l(x, y - 1) + l(x, y + 1))).abs()).sum::<f64>() / (221.0 * 278.0)
    };
    let (alone, with) = (raster_detail(&[]), raster_detail(&g.map_models()));
    eprintln!("the map alone: {:.4} from the whole-planet picture, {:.4} with the ground read for it", alone, with);
    assert!(with > 0.5 && with > 20.0 * alone, "{} {}", alone, with);
    // the same place again needs nothing read, and a map of a whole region needs no ground model
    let _ = draw_map(&mut g);
    assert!(!g.reading_map_model());
    g.map.centre = Some(destination(far.0, far.1, 0.0, 3_000_000.0));
    g.map.extent_km = 4000.0;
    let _ = draw_map(&mut g);
    assert!(!g.reading_map_model(), "pixels of 9 km are the whole-planet picture's");
}
