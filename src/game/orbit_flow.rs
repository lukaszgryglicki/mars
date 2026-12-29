//! The relay orbiters as vehicles of the running game: the operator looks through LMO and MPO (key O) with the rover's
//! cameras, sensors and charts, from their fixed orbits, and they take no commands. What the console shows of one is what
//! its own way to Earth has brought. The real data of Gale stands in for the planet; a test without the data (the tile of
//! Gale, the ephemeris, the global maps) prints `SKIP` and does not count.

use super::tests::{gale_game, overview_ready};
use super::*;
use crate::comms::{LinkKind, LinkState};
use crate::orbview::hidden_from;
use crate::pages::{camera_key, CONTENT_Y};
use crate::panels::command_key;
use crate::sim::NEVER;
use crate::ui::{Key, Mods};

/// A morning at Gale: the Sun is up there and every way to Earth is open.
fn morning() -> f64 {
    crate::clock::unix_from_ymdhms(2021, 3, 10, 6, 0, 0.0)
}

/// The solar conjunction of 2021-10-08: the Sun stands between Mars and Earth and no way reaches Earth.
fn conjunction() -> f64 {
    crate::clock::unix_from_ymdhms(2021, 10, 8, 12, 0, 0.0)
}

fn prefs() -> Prefs {
    Prefs { quality: 1, ..Prefs::default() }
}

/// Plays `seconds` of the game in steps of half a second, as the frames of the console do.
fn play(g: &mut Game, seconds: f64) {
    let mut left = seconds;
    while left > 1e-9 {
        let d = left.min(0.5);
        g.update(d);
        left -= d;
    }
}

/// The great-circle angle between two places, degrees.
fn angle_between_places(lon1: f64, lat1: f64, lon2: f64, lat2: f64) -> f64 {
    let a = crate::astro::enu(lon1, lat1).u;
    let b = crate::astro::enu(lon2, lat2).u;
    a.dot(b).clamp(-1.0, 1.0).acos() / DEG
}

#[test]
fn the_operator_looks_through_the_rover_lmo_and_mpo_in_turn_and_each_keeps_its_camera() {
    let Some(mut g) = gale_game(morning()) else { return };
    assert_eq!(g.vehicle, Node::Rover);
    (g.cam.az, g.cam.el, g.cam.mode) = (123.0, 10.0, CamMode::Thermal);
    assert_eq!(g.switch_vehicle(1), Node::Lmo);
    assert_eq!((g.cam.az, g.cam.el, g.cam.fov, g.cam.el_min), (0.0, -90.0, CameraView::ORBIT_FOV, -90.0), "an orbiter's camera starts looking straight down");
    assert!(!g.sim.watch_rover && g.on_orbiter());
    (g.cam.az, g.cam.el) = (45.0, -60.0);
    assert_eq!(g.switch_vehicle(1), Node::Mpo);
    assert_eq!((g.cam.az, g.cam.el), (0.0, -90.0), "MPO has a camera of its own");
    assert_eq!(g.switch_vehicle(1), Node::Rover);
    assert_eq!((g.cam.az, g.cam.el, g.cam.mode, g.cam.el_min), (123.0, 10.0, CamMode::Thermal, CameraView::EL_MIN), "the rover's camera is as it was left");
    assert!(g.sim.watch_rover && !g.on_orbiter());
    assert_eq!(g.switch_vehicle(-1), Node::Mpo);
    assert_eq!(g.switch_vehicle(-1), Node::Lmo);
    assert_eq!((g.cam.az, g.cam.el), (45.0, -60.0), "LMO's camera is where it was left");
    // the camera of an orbiter turns down to the nadir, the rover's no further than 45 degrees below the horizon
    g.cam.turn(0.0, -200.0);
    assert_eq!(g.cam.el, -90.0);
    g.look_through(Node::Rover);
    g.cam.turn(0.0, -200.0);
    assert_eq!(g.cam.el, CameraView::EL_MIN);
}

#[test]
fn two_exposures_are_on_for_the_orbiters_off_for_the_rover_and_x_switches_them_on_each_vehicle() {
    let Some(mut g) = gale_game(morning()) else { return };
    assert!(!g.cam.two_exposures, "the rover's camera sees from inside the air: one exposure");
    g.look_through(Node::Lmo);
    assert!(g.cam.two_exposures, "LMO shows its sky over a lit Mars");
    g.toast = None;
    assert!(camera_key(&mut g, Key::Char('x'), Mods::NONE));
    assert!(!g.cam.two_exposures && g.toast_text().is_some_and(|t| t.contains("two exposures off")), "{:?}", g.toast_text());
    g.look_through(Node::Mpo);
    assert!(g.cam.two_exposures, "MPO keeps its own");
    g.look_through(Node::Rover);
    assert!(camera_key(&mut g, Key::Char('x'), Mods::NONE));
    assert!(g.cam.two_exposures && g.toast_text().is_some_and(|t| t.contains("two exposures on")));
    assert!(g.render_camera(&prefs()), "the rover draws with two exposures");
    g.look_through(Node::Lmo);
    assert!(!g.cam.two_exposures, "LMO's switch is where it was left");
    assert!(g.render_camera(&prefs()));
    // the shared views share no camera: the switch stays with each vehicle
    g.shared_views = true;
    g.look_through(Node::Rover);
    assert!(g.cam.two_exposures);
}

#[test]
fn an_orbiter_takes_no_commands_and_the_plan_is_sent_from_the_rover() {
    let Some(mut g) = gale_game(morning()) else { return };
    let p = g.sim.view_pose();
    g.add_waypoint(p.lon + 0.0005, p.lat).expect("a waypoint 30 m east");
    let sent = g.sim.commands_len();
    g.look_through(Node::Lmo);
    for k in [Key::Enter, Key::Char('s'), Key::Char('v'), Key::Char('x'), Key::Char('t')] {
        g.toast = None;
        assert!(command_key(&mut g, k, Mods::NONE), "{:?} is answered", k);
        assert!(g.toast_text().is_some_and(|t| t.contains("viewer only")), "{:?}: {:?}", k, g.toast_text());
    }
    for k in ['w', 'd'] {
        g.toast = None;
        camera_key(&mut g, Key::Char(k), Mods::NONE);
        assert!(g.toast_text().is_some_and(|t| t.contains("viewer only")), "{}: {:?}", k, g.toast_text());
    }
    // the panic key works on every page, but not from an orbiter either
    g.toast = None;
    g.press_recover();
    assert!(g.toast_text().is_some_and(|t| t.contains("viewer only")), "R: {:?}", g.toast_text());
    assert_eq!((g.sim.commands_len(), g.plan.len()), (sent, 1), "nothing was sent and the plan waits");
    play(&mut g, 2.0);
    assert_eq!(g.sim.commands_len(), sent);
    g.look_through(Node::Rover);
    assert!(command_key(&mut g, Key::Enter, Mods::NONE));
    assert_eq!(g.sim.commands_len(), sent + 1, "the rover sends the plan made while looking through LMO");
}

#[test]
fn an_orbiter_shows_its_own_moment_light_time_readings_and_history() {
    let Some(mut g) = gale_game(morning()) else { return };
    let rover = g.reading().cloned().expect("the rover's readings");
    for n in crate::orbiter::ORBITERS {
        g.look_through(n);
        let (t, live) = g.view();
        assert!(live, "{:?} has a way to Earth on this morning", n);
        assert_eq!(t, g.sim.view_time_of(n));
        assert_eq!(g.owlt(), g.sim.owlt_of(n));
        assert!(g.owlt() > 60.0, "the light time from Mars: {}", g.owlt());
        assert!((g.sim.earth_time() - t - g.owlt()).abs() < 1e-6, "it shows one light time of its own way ago");
        let h = g.history();
        assert!(std::ptr::eq(h, g.sim.history_of(n)) && h.len() > 600, "two hours of its samples before the start: {}", h.len());
        assert!(t - h.last().unwrap().t <= LIVE_GAP_S);
        assert!((crate::charts::history_s(&g) - (h.last().unwrap().t - h[0].t)).abs() < 1e-9, "the charts draw its history");
        let r = g.reading().cloned().expect("its readings");
        assert!((r.t - t).abs() < 1.0);
        let fix = crate::orbiter::fix(&g.assets.astro, r.t, n).unwrap();
        assert!((r.pose.alt as f64 - fix.alt_m).abs() < 1.0 && (r.pose.lon, r.pose.lat) == (fix.lon, fix.lat), "where it is");
        let (low, high) = if n == Node::Lmo { (250e3, 600e3) } else { (15e6, 30e6) };
        assert!(fix.alt_m > low && fix.alt_m < high, "{:?} at {} m", n, fix.alt_m);
        assert!(r.env.pressure_pa < 1e-3 && r.env.wind_ms == 0.0 && r.env.tau == 0.0, "the sensors are in space: {:?}", r.env);
        assert!(r.env.dose_usv_h > rover.env.dose_usv_h, "the cosmic rays come unfiltered: {} over {} on the ground", r.env.dose_usv_h, rover.env.dose_usv_h);
        assert_eq!(r.health, 100.0);
        assert!((r.rtg_frac - rover.rtg_frac).abs() < 1e-6, "the same platform and RTG, as old as the rover's");
    }
    g.look_through(Node::Rover);
    assert_eq!(g.view(), (g.sim.view_time(), true));
    assert!(std::ptr::eq(g.history(), g.sim.history_visible()));
}

/// Draws the SYSTEM page of `g` and gives its pixels.
fn system_page(g: &mut Game) -> Vec<crate::gfx::Color> {
    let prefs = prefs();
    let mut canvas = crate::gfx::Canvas::new(crate::gfx::W, crate::gfx::H);
    let mut ui = crate::ui::Ui::default();
    let mut d = crate::pages::Draw { c: &mut canvas, ui: &mut ui, prefs: &prefs, frame: 0, t: 0.0 };
    crate::pages::frame(&mut d, g);
    crate::panels::system(&mut d, g);
    canvas.px
}

/// The rows `y0..y1` of the picture `px`, from `x0` to `x1`.
fn area(px: &[crate::gfx::Color], x0: usize, x1: usize, y0: i32, y1: i32) -> Vec<crate::gfx::Color> {
    (y0 as usize..y1 as usize).flat_map(|y| px[y * crate::gfx::W + x0..y * crate::gfx::W + x1].to_vec()).collect()
}

#[test]
fn the_system_page_of_an_orbiter_shows_that_orbiter_and_its_imagery_panel_stays_about_the_rover() {
    let Some(mut g) = gale_game(morning()) else { return };
    let rover = system_page(&mut g);
    // the panel of the vehicle (left, under the power panel) and the CTX panel at the bottom
    let vehicle = |px: &[crate::gfx::Color]| area(px, 4, 396, CONTENT_Y + 178, CONTENT_Y + 344);
    let imagery = |px: &[crate::gfx::Color]| area(px, 4, 796, CONTENT_Y + 350, CONTENT_Y + 514);
    for n in crate::orbiter::ORBITERS {
        g.look_through(n);
        let r = g.reading().cloned().expect("its readings");
        assert!(r.link.relay_el_deg.is_nan() != r.link.relay2_el_deg.is_nan(), "an orbiter has no elevation of its own: {:?}", r.link);
        let page = system_page(&mut g);
        assert!(vehicle(&page) != vehicle(&rover), "{:?}: the page shows the orbiter, not the rover", n);
        assert!(imagery(&page) == imagery(&rover), "{:?}: the 5 m imagery panel is about the tile under the rover", n);
    }
    g.look_through(Node::Rover);
    assert!(system_page(&mut g) == rover, "back on the rover the page is as it was");
}

#[test]
fn an_orbiter_draws_mars_below_it_and_k_turns_only_to_what_mars_does_not_hide() {
    let Some(mut g) = gale_game(morning()) else { return };
    if !overview_ready(&g) {
        return;
    }
    let prefs = prefs();
    for n in crate::orbiter::ORBITERS {
        g.look_through(n);
        assert!(g.render_camera(&prefs), "{:?} draws", n);
        let (w, h) = g.resolution(&prefs);
        let img = g.picture.as_ref().unwrap();
        assert_eq!((img.w, img.h), (w, h));
        let fix = *g.orbiter_fix().expect("where it is");
        let (lon, lat, fp) = g.orbit_aim().expect("a camera looking straight down meets the ground");
        let off = angle_between_places(lon, lat, fix.lon, fix.lat);
        assert!(off < 0.05, "{:?} looks at {} {} and is over {} {}", n, lon, lat, fix.lon, fix.lat);
        let expect = 2.0 * fix.alt_m * (CameraView::ORBIT_FOV * DEG / 2.0).tan() / w as f64;
        assert!((fp / expect - 1.0).abs() < 0.1, "{:?}: a pixel of {} m where {} m was expected", n, fp, expect);

        let bodies = g.sky_bodies();
        assert!(bodies.len() > 100, "{:?} sees {} bodies, stars and galaxies", n, bodies.len());
        let e = crate::astro::enu(fix.lon, fix.lat);
        let far = |name: &str| !["Phobos", "Deimos", crate::sky::RELAY_NAME, crate::sky::RELAY2_NAME, crate::sky::ROVER_NAME].contains(&name);
        for b in bodies.iter().filter(|b| far(b.name)) {
            let d = (e.e * b.dir.x + e.n * b.dir.y + e.u * b.dir.z).unit();
            assert!(!hidden_from(fix.pos, d, f64::INFINITY), "{:?}: {} is behind Mars", n, b.name);
        }
        // from orbit the sky reaches below the level of the orbiter, down to the limb of Mars
        let dip = (crate::astro::MARS_A / 1000.0 / fix.pos.norm()).acos();
        assert!(bodies.iter().any(|b| b.dir.z < -(0.5 * dip).sin()), "{:?} sees the sky below its level", n);
        let (name, el, ..) = g.point_at_body(1).expect("K turns to the first of them");
        assert!((g.cam.el - el).abs() < 1e-9 && g.tracking() == Some(name));
        play(&mut g, 2.0);
        g.render_camera(&prefs);
        assert_eq!(g.tracking(), Some(name), "{:?} follows {} as it moves on its orbit", n, name);
    }
}

fn hold_lmo(g: &mut Game) -> (f64, LinkState) {
    // the last ten minutes of samples are still on board: there was no way to Earth when they were taken, and is none now
    let earth = g.sim.earth_time();
    let o = g.sim.orbiters.iter_mut().find(|o| o.node == Node::Lmo).unwrap();
    let cut = o.visible(earth).len() - 60;
    for s in &mut o.history[cut..] {
        s.known = NEVER;
    }
    o.unsent = cut;
    let way = o.link;
    o.link = LinkState { kind: LinkKind::None, ..way };
    (o.history[cut - 1].t, way)
}

fn release_lmo(g: &mut Game, way: LinkState) {
    let earth = g.sim.earth_time();
    let o = g.sim.orbiters.iter_mut().find(|o| o.node == Node::Lmo).unwrap();
    o.link = way;
    o.flush(earth - way.owlt_s);
}

fn camera_marks(g: &mut Game, prefs: &Prefs) -> Vec<crate::gfx::Mark> {
    let mut c = crate::gfx::Canvas::new(crate::gfx::W, crate::gfx::H);
    c.marks = Some(Vec::new());
    crate::pages::camera(&mut crate::pages::Draw { c: &mut c, ui: &mut crate::ui::Ui::default(), prefs, frame: 0, t: 0.0 }, g);
    c.marks.unwrap()
}

#[test]
fn the_phoenix_label_leaves_the_orbital_aim_readable() {
    let Some(mut g) = gale_game(crate::clock::unix_from_ymdhms(2026, 8, 31, 17, 50, 19.0)) else { return };
    if !overview_ready(&g) {
        return;
    }
    g.look_through(Node::Mpo);
    let prefs = prefs();
    assert!(g.render_camera(&prefs));
    g.paused = true;
    let marks = camera_marks(&mut g, &prefs);
    let find = |name: &str| marks.iter().find(|m| m.text.as_ref().is_some_and(|s| s.starts_with(name))).unwrap_or_else(|| panic!("missing {name}")).r;
    let (a, b) = (find("AIM "), find("Phoenix"));
    assert!(a[2] <= b[0] || b[2] <= a[0] || a[3] <= b[1] || b[3] <= a[1], "aim {a:?}, Phoenix {b:?}");
}

#[test]
fn an_orbiter_with_no_way_to_earth_keeps_its_data_on_board_and_the_console_holds_its_last_moment() {
    let Some(mut g) = gale_game(morning()) else { return };
    let prefs = prefs();
    g.look_through(Node::Lmo);
    let lost = |g: &mut Game| area(&system_page(g), 324, 414, 2, 14).contains(&crate::gfx::pal::RED);
    assert!(!lost(&mut g));
    let (newest, way) = hold_lmo(&mut g);
    assert!(lost(&mut g), "the old relay is not a live link");
    assert_eq!(g.view(), (newest, false), "the console holds the last moment that came");
    assert!(!g.orbiter_unheard());
    g.refresh_orbit(newest - 0.005, 0.0);
    assert!(g.render_camera(&prefs));
    assert_eq!(g.orbit.sky.as_ref().unwrap().t, newest, "the picture is of that moment");
    assert!((g.reading().unwrap().t - newest).abs() < 1.0, "and so are the readings");
    let check_picture = |g: &mut Game, status: &str| {
        let labels: Vec<_> = camera_marks(g, &prefs).into_iter().filter_map(|m| m.text).collect();
        let age = crate::units::fmt_duration(g.sim.earth_time() - newest);
        assert!(labels.iter().any(|t| t.ends_with(&crate::pages::utc(newest))));
        assert!(labels.iter().any(|t| t.contains(&format!("{status} {age}"))));
    };
    g.paused = true;
    check_picture(&mut g, "LAST FRAME");
    // the way comes back: what was kept on board goes down, and reaches Earth one light time later
    release_lmo(&mut g, way);
    assert!(g.view().1, "live again: {:?} at {}", g.view(), g.sim.view_time_of(Node::Lmo));
    assert!(g.view_time() > newest);
    check_picture(&mut g, "LIVE - SHOWS");
    g.paused = false;
    assert!(!lost(&mut g));
}

#[test]
fn the_orbiter_clock_never_runs_past_the_last_downlink_and_jumps_back() {
    let start = crate::clock::unix_from_ymdhms(2021, 3, 10, 6, 56, 30.0);
    let Some(mut g) = gale_game(start) else { return };
    g.look_through(Node::Lmo);
    let mut previous = g.view_time();
    assert!(g.view().1);
    let mut held = None;
    for _ in 0..5400 {
        g.update(0.25);
        let (seen, live) = g.view();
        assert!(seen >= previous, "orbiter went backwards by {} s at {}", previous - seen, g.sim.earth_time());
        let reported = g.reading().unwrap().t;
        let last = g.history().last().unwrap();
        if live {
            if let Some(t) = held {
                assert!(seen > t && seen >= last.t);
                assert!((g.sim.earth_time() - seen - g.owlt()).abs() < 1e-6);
                return;
            }
        } else {
            assert_eq!(seen, last.t);
            assert_eq!(reported, seen, "held readings must be of the last reported position");
            assert_eq!(*held.get_or_insert(seen), seen);
        }
        previous = seen;
    }
    panic!("expected loss and recovery at the March 2021 relay handoff");
}

#[test]
fn the_held_orbiter_picture_and_following_map_sharpen_when_the_view_is_still() {
    let Some(mut g) = gale_game(morning()) else { return };
    let prefs = prefs();
    g.look_through(Node::Lmo);
    (g.cam.az, g.cam.el, g.cam.fov) = (0.0, -90.0, 0.2);
    g.map.extent_km = 0.03;
    let check = |g: &mut Game, moving: bool| {
        assert!(g.render_camera(&prefs));
        let mut map = crate::mappage::view_geom(g);
        g.map_detail(&mut map, &prefs);
        let levels = [g.views.detail.ground, g.views.map_level];
        for level in levels {
            assert_eq!(level.fetch, !moving, "{levels:?}");
            assert_eq!(level.scale > 1.0, moving, "{levels:?}");
        }
        assert_eq!(g.map.travel_px > 0.0, moving);
    };
    check(&mut g, true);
    let (_, way) = hold_lmo(&mut g);
    check(&mut g, false);
    g.interactive_camera();
    g.page = Page::Camera;
    g.sync_view(&prefs, true);
    g.cam.el = -87.0;
    let start = std::time::Instant::now();
    let mut fine = None;
    let mut coarse = false;
    loop {
        g.real_t += 1.0 / 60.0;
        g.sync_view(&prefs, true);
        let before = g.frame;
        g.camera_tick(&prefs, true, None);
        if g.frame != before {
            let level = g.views.detail.ground;
            coarse |= !level.fetch && level.scale > 1.0;
            if level.fetch && level.scale == 1.0 {
                fine.get_or_insert(g.real_t);
            }
        }
        if fine.is_some_and(|t| g.picture_at > t) { break; }
        assert!(start.elapsed().as_secs() < 30, "the held picture must sharpen after a turn: {:?}", g.views.detail);
        std::thread::sleep(std::time::Duration::from_millis(4));
    }
    assert!(coarse);
    assert_eq!(g.sky_shot.as_ref().unwrap().el, -87.0);
    assert!(g.assets.overview().is_none());
    if !overview_ready(&g) { return; }
    let before = g.picture_at;
    let start = std::time::Instant::now();
    while g.picture_at == before {
        g.real_t += 1.0 / 60.0;
        g.sync_view(&prefs, true);
        g.camera_tick(&prefs, true, None);
        assert!(start.elapsed().as_secs() < 30, "the new map must reach the held picture");
        std::thread::sleep(std::time::Duration::from_millis(4));
    }
    g.aim_entered();
    g.cam.el = -90.0;
    release_lmo(&mut g, way);
    check(&mut g, true);
}

#[test]
fn in_a_solar_conjunction_the_rover_blacks_out_and_an_orbiter_shows_that_nothing_of_it_has_come() {
    let Some(mut g) = gale_game(conjunction()) else { return };
    let prefs = prefs();
    assert!(g.sim.blackout().is_some(), "the Sun stands between Mars and Earth");
    g.look_through(Node::Mpo);
    assert!(g.sim.blackout().is_none(), "an orbiter has no gap of the rover's to black out");
    assert!(g.orbiter_unheard() && g.history().is_empty());
    assert!(area(&system_page(&mut g), 324, 414, 2, 14).contains(&crate::gfx::pal::RED));
    assert!(!g.view().1);
    assert!(!g.render_camera(&prefs) && g.picture.is_none(), "no picture of a moment that never came");
    assert!(g.reading().is_none(), "nor readings");
    let mut c = crate::gfx::Canvas::new(crate::gfx::W, crate::gfx::H);
    let mut ui = crate::ui::Ui::default();
    let mut d = crate::pages::Draw { c: &mut c, ui: &mut ui, prefs: &prefs, frame: 0, t: 0.0 };
    crate::pages::camera(&mut d, &mut g);
    let y = CONTENT_Y + crate::pages::CAM_H + 42;
    let rover = area(&c.px, 412, 791, y, y + 12).contains(&crate::gfx::pal::TEXT);
    assert!(camera_key(&mut g, Key::Char('b'), Mods::NONE));
    let behind = wrap180(g.cam.az - g.travel_heading() - 180.0);
    let picked = g.point_at_body(1);
    g.map.extent_km = 0.03;
    let mut map = crate::mappage::view_geom(&mut g);
    g.map_detail(&mut map, &prefs);
    let level = g.views.map_level;
    assert!(!rover && behind.abs() < 1e-6 && picked.is_none() && !level.fetch && level.scale > 1.0,
        "rover data {rover}, back direction error {behind}, unseen target {picked:?}, moving map {level:?}");
    g.auto.set_on(true);
    let t0 = g.sim.earth_time();
    play(&mut g, 3.0);
    let t1 = g.sim.earth_time();
    assert!((t1 - t0 - 3.0).abs() < 1e-3, "time goes on second for second: {} to {}, blackout {:?}", t0, t1, g.sim.blackout().is_some());
    assert!(g.orbiter_unheard(), "its samples stay on board");
    assert!(g.auto.on && g.auto_sur.is_none() && g.prog.ahead.is_empty());
    g.look_through(Node::Rover);
    assert!(g.sim.blackout().is_some(), "back on the rover, its blackout begins again");
}

/// A game begun in the solar conjunction of October 2021, half a minute before it ends: when MPO's way to Earth opens, what
/// it kept on board is on its way for a light time, and until the first of it arrives the orbiter has nothing to show (no
/// picture, no readings), also in a game saved and loaded then; then it is live.
#[test]
fn an_orbiter_heard_of_for_the_first_time_after_a_conjunction_shows_nothing_until_its_data_arrive() {
    let Some(g) = gale_game(conjunction()) else { return };
    let astro = g.assets.astro.clone();
    let sep = |t: f64| astro.sep_deg(crate::clock::et_from_unix(t)).unwrap();
    let (mut lo, mut hi) = (conjunction(), conjunction());
    while sep(hi) < crate::comms::CONJUNCTION_DEG {
        (lo, hi) = (hi, hi + 3600.0);
        assert!(hi < conjunction() + 40.0 * 86_400.0);
    }
    for _ in 0..40 {
        let mid = 0.5 * (lo + hi);
        if sep(mid) < crate::comms::CONJUNCTION_DEG { lo = mid } else { hi = mid }
    }
    let Some(mut g) = gale_game(hi.floor() - 30.0) else { return };
    let prefs = prefs();
    g.look_through(Node::Mpo);
    assert!(g.orbiter_unheard() && !g.sim.orbiter(Node::Mpo).unwrap().link.up());
    while !g.sim.orbiter(Node::Mpo).unwrap().link.up() {
        play(&mut g, 0.5);
        assert!(g.sim.earth_time() < hi + 120.0, "the conjunction ends");
    }
    let first = g.sim.orbiter(Node::Mpo).unwrap().history.iter().map(|s| s.known).fold(f64::INFINITY, f64::min);
    assert!(first > g.sim.earth_time() + 300.0, "the data kept on board are a light time on their way");
    let nothing = |g: &mut Game, what: &str| {
        assert!(g.history().is_empty() && g.orbiter_unheard() && !g.view().1, "{}: nothing has come", what);
        assert!(g.reading().is_none(), "{}: no readings", what);
        assert!(!g.render_camera(&prefs) && g.picture.is_none(), "{}: no picture", what);
    };
    nothing(&mut g, "the way is open");
    // saved and loaded while the first data are on their way
    let root = std::env::temp_dir().join(format!("mars-first-data-{}", std::process::id()));
    crate::save::save_slot(&g.sim, 1.0, &root, 1, "MPO unheard").unwrap();
    let st = crate::save::load_slot(&root, 1).unwrap();
    let _ = std::fs::remove_dir_all(&root);
    let mut back = Game::new(g.assets.clone(), session::load_blocking(g.assets.clone(), session::Request::Resume(Box::new(st))).expect("the game loads"));
    back.look_through(Node::Mpo);
    nothing(&mut back, "loaded");
    for g in [&mut g, &mut back] {
        while g.sim.earth_time() < first - 2.0 {
            g.update(2.0);
        }
        nothing(g, "just before the first data arrive");
        play(g, 4.0);
        assert!(!g.history().is_empty() && !g.orbiter_unheard() && g.view().1, "the first data have come and MPO is live");
        assert!(g.reading().is_some() && g.render_camera(&prefs), "its readings and its picture");
        let rover_lag = g.sim.earth_time() - g.sim.view_time();
        assert!(rover_lag > 0.0 && rover_lag < 3600.0, "the rover's clock goes on: {} s behind Earth", rover_lag);
    }
}

#[test]
fn a_game_saved_while_looking_through_an_orbiter_comes_back_on_the_rover_with_the_orbiter_s_history() {
    let Some(mut g) = gale_game(morning()) else { return };
    g.look_through(Node::Lmo);
    play(&mut g, 30.0);
    let (vt, history) = (g.view_time(), g.history().to_vec());
    let root = std::env::temp_dir().join(format!("mars-orbit-flow-{}", std::process::id()));
    crate::save::save_slot(&g.sim, 1.0, &root, 1, "through LMO").unwrap();
    let st = crate::save::load_slot(&root, 1).unwrap();
    let _ = std::fs::remove_dir_all(&root);
    let mut back = Game::new(g.assets.clone(), session::load_blocking(g.assets.clone(), session::Request::Resume(Box::new(st))).expect("the game loads"));
    assert_eq!(back.vehicle, Node::Rover);
    assert!(back.sim.watch_rover);
    back.look_through(Node::Lmo);
    assert!((back.view_time() - vt).abs() < 1e-6);
    assert_eq!(back.history().len(), history.len());
    // bit for bit: an orbiter has no mast (NaN), and a NaN is not equal to itself
    assert!(back.history().iter().zip(&history).all(|(a, b)| a.t == b.t && a.known == b.known && a.v.map(f32::to_bits) == b.v.map(f32::to_bits)));
}

/// Radio level 0 is an ideal camera as well as an ideal link: in the X12 flare of May 2024 the radar of the rover and of both
/// orbiters draws the same picture in frame after frame (no speckle that changes), while at level 1 the speckle moves. The
/// ground of the rover streams in over the first frames: at level 0 the pictures become the same once it is in (a speckle
/// would never let them), at level 1 they never do.
#[test]
fn at_radio_level_0_the_radar_has_no_speckle_on_any_vehicle_even_in_the_x12_flare() {
    let Some(mut g) = gale_game(crate::clock::unix_from_ymdhms(2024, 5, 20, 9, 0, 0.0)) else { return };
    assert!(crate::env::solar_storm(g.view_time(), &g.sim.chaos).mag > 10.0, "the flare is on");
    let nodes: Vec<Node> = if overview_ready(&g) { [Node::Rover].into_iter().chain(crate::orbiter::ORBITERS).collect() } else { vec![Node::Rover] };
    for n in nodes {
        g.look_through(n);
        g.cam.mode = CamMode::Radar;
        let still = |g: &mut Game, radio: f32, tries: usize| {
            let prefs = Prefs { radio, ..prefs() };
            assert!(g.render_camera(&prefs), "{:?} draws", n);
            let mut a = g.picture.as_ref().unwrap().rgb.clone();
            for _ in 0..tries {
                // the next frame of the game (it seeds the speckle)
                g.frame = g.frame.wrapping_add(1);
                assert!(g.render_camera(&prefs));
                let b = g.picture.as_ref().unwrap().rgb.clone();
                if a == b {
                    return true;
                }
                a = b;
                std::thread::sleep(std::time::Duration::from_millis(25));
            }
            false
        };
        assert!(still(&mut g, 0.0, 120), "{:?}: the same picture at level 0", n);
        assert!(!still(&mut g, 1.0, 8), "{:?}: the speckle moves at level 1", n);
    }
}

/// G: the camera looks the way the vehicle goes and turns with it, the rover's heading or an orbiter's ground track; a hand
/// sets it off to a side and it keeps that; each vehicle has its own; K (following a body) ends it.
#[test]
fn g_turns_the_camera_the_way_the_vehicle_goes_and_a_hand_sets_it_off_to_a_side() {
    let Some(mut g) = gale_game(morning()) else { return };
    assert!(camera_key(&mut g, Key::Char('g'), Mods::NONE));
    let h = g.sim.view_pose().heading as f64;
    assert!(wrap180(g.cam.az - h).abs() < 1e-9 && g.cam.forward.is_some(), "{} against the heading {}", g.cam.az, h);
    g.cam.az = wrap360(g.cam.az + 30.0);
    play(&mut g, 1.0);
    assert!((wrap180(g.cam.az - g.travel_heading()) - 30.0).abs() < 1e-6 && g.cam.forward.is_some_and(|f| (f.offset - 30.0).abs() < 1e-6), "the hand's 30 degrees stay");
    if overview_ready(&g) {
        // MPO's orbit is inclined: its ground track turns as it flies (LMO's equatorial one always heads east)
        g.look_through(Node::Mpo);
        play(&mut g, 0.5);
        assert!(g.cam.forward.is_none(), "each vehicle has its own camera");
        g.cam.el = -30.0;
        assert!(camera_key(&mut g, Key::Char('g'), Mods::NONE));
        let track = crate::orbiter::fix(&g.assets.astro, g.view_time(), Node::Mpo).expect("where MPO is").heading_deg;
        assert!(wrap180(g.cam.az - track).abs() < 1e-9, "{} against the ground track {}", g.cam.az, track);
        g.cam.az = wrap360(g.cam.az - 10.0);
        play(&mut g, 600.0);
        let now = crate::orbiter::fix(&g.assets.astro, g.view_time(), Node::Mpo).unwrap().heading_deg;
        assert!(wrap180(now - track).abs() > 0.1, "the ground track turns: {} then {}", track, now);
        assert!((wrap180(g.cam.az - now) + 10.0).abs() < 1e-6, "the camera turns with it, 10 degrees to the left: {} against {}", g.cam.az, now);
        assert!(camera_key(&mut g, Key::Char('k'), Mods::NONE));
        assert!(g.cam.forward.is_none(), "following a body ends the forward view");
        g.look_through(Node::Rover);
        assert!(g.cam.forward.is_some_and(|f| (f.offset - 30.0).abs() < 1e-6), "the rover's camera still looks forward, 30 degrees right");
    }
    assert!(camera_key(&mut g, Key::Char('g'), Mods::NONE));
    assert!(g.cam.forward.is_none(), "G again: the camera stays where it is");
}

/// The direction (east, north, up) of a bearing and an elevation, degrees.
fn along(az: f64, el: f64) -> V3 {
    let (az, el) = (az * DEG, el * DEG);
    V3::new(az.sin() * el.cos(), az.cos() * el.cos(), el.sin())
}

/// The angle between the line of sight of the camera on show and a direction (east, north, up), degrees.
fn off_axis(g: &Game, d: V3) -> f64 {
    g.cam.frame().0.unit().dot(d.unit()).clamp(-1.0, 1.0).acos() / DEG
}

/// An orbiter's velocity over the ground below it at a moment, worked out from where it is half a second before and
/// after, in its local east, north and up.
fn orbiter_velocity(g: &Game, node: Node, t: f64) -> V3 {
    let at = |t: f64| crate::orbiter::fix(&g.assets.astro, t, node).unwrap();
    let f = at(t);
    crate::astro::enu(f.lon, f.lat).local(at(t + 0.5).pos - at(t - 0.5).pos)
}

/// G aims the camera along the whole way the vehicle goes, the elevation too, from wherever it looked (the zenith after
/// U, an orbiter's nadir): the rover's heading along the slope of the ground under it, as the operator sees it a light
/// time late, and as it turns; an orbiter's velocity over the ground, MPO's climbing or sinking on its elliptic orbit. A
/// hand's tilt stays on top of it, and each vehicle keeps its forward view when the operator turns to another and back.
#[test]
fn g_aims_the_camera_along_the_whole_way_the_vehicle_goes_not_only_its_bearing() {
    let Some(mut g) = gale_game(morning()) else { return };
    let rover_way = |g: &Game| {
        let p = g.sim.view_pose();
        along(p.heading as f64, p.pitch as f64)
    };
    assert!(camera_key(&mut g, Key::Char('u'), Mods::NONE));
    assert_eq!(g.cam.el, CameraView::EL_MAX);
    assert!(camera_key(&mut g, Key::Char('g'), Mods::NONE));
    assert!(off_axis(&g, rover_way(&g)) < 1e-6, "from the zenith to the way the rover drives: {} off", off_axis(&g, rover_way(&g)));
    assert!((g.cam.el - g.sim.view_pose().pitch as f64).abs() < 1e-9 && g.cam.el.abs() < 45.0, "along the slope: {}", g.cam.el);
    g.cam.el += 5.0;
    play(&mut g, 1.0);
    assert!(off_axis(&g, rover_way(&g)) > 4.9 && g.cam.forward.is_some_and(|f| (f.offset_el - 5.0).abs() < 1e-9), "the hand's 5 degrees up stay");
    g.cam.el -= 5.0;
    play(&mut g, 0.5);
    // the rover turns east to a place 40 m away; the camera turns with what the operator sees, a light time late
    let p0 = g.sim.view_pose();
    let east = (p0.lon + 40.0 / (M_PER_DEG * (p0.lat * DEG).cos()), p0.lat);
    g.sim.send_drive(vec![east], 1.0).unwrap();
    let mut seen_late = false;
    for _ in 0..1440 {
        g.update(5.0);
        let (truth, seen) = (g.sim.truth_pose().heading as f64, g.sim.view_pose().heading as f64);
        if wrap180(truth - p0.heading as f64).abs() > 45.0 && wrap180(seen - p0.heading as f64).abs() < 1.0 {
            seen_late = true;
            assert!(wrap180(g.cam.az - seen).abs() < 1e-6, "the camera follows the rover the operator sees, not the one that has turned already");
        }
        if wrap180(seen - p0.heading as f64).abs() > 45.0 {
            break;
        }
    }
    assert!(seen_late, "the turn reaches the operator a light time late");
    assert!(wrap180(g.sim.view_pose().heading as f64 - p0.heading as f64).abs() > 45.0, "the rover turned");
    assert!(off_axis(&g, rover_way(&g)) < 1e-6, "the camera turned with the rover: {} off", off_axis(&g, rover_way(&g)));
    if overview_ready(&g) {
        for node in crate::orbiter::ORBITERS {
            g.look_through(node);
            assert_eq!(g.cam.el, -90.0, "{:?} starts looking straight down", node);
            assert!(camera_key(&mut g, Key::Char('g'), Mods::NONE));
            let v = orbiter_velocity(&g, node, g.view_time());
            assert!(off_axis(&g, v) < 0.01, "{:?}: from the nadir to the way it flies: {} off", node, off_axis(&g, v));
            assert_eq!(g.cam.roll, 0.0, "the horizon level");
        }
        // MPO's elliptic orbit climbs and sinks: the camera follows its velocity, not the horizontal
        let t0 = g.view_time();
        let climb = |v: V3| v.z.atan2(v.x.hypot(v.y)) / DEG;
        let c0 = climb(orbiter_velocity(&g, Node::Mpo, t0));
        play(&mut g, 900.0);
        let v = orbiter_velocity(&g, Node::Mpo, g.view_time());
        assert!((climb(v) - c0).abs() > 0.05, "the climb changes: {} then {}", c0, climb(v));
        assert!(off_axis(&g, v) < 0.01 && (g.cam.el - climb(v)).abs() < 0.01, "MPO's camera climbs with it: {} against {}", g.cam.el, climb(v));
        // the rover's camera still looks forward when the operator turns back to it
        g.look_through(Node::Rover);
        play(&mut g, 0.5);
        assert!(g.cam.forward.is_some() && off_axis(&g, rover_way(&g)) < 1e-6);
    }
}

/// A moment of the relays in the dates list starts five minutes before its event as the operator sees it: five minutes
/// into the game LMO shows the moment it comes closest to MPO.
#[test]
fn the_closest_meeting_of_the_orbiters_from_the_dates_list_comes_five_minutes_into_the_game() {
    let w = crate::setup::WHENS.iter().find(|w| w.name == "LMO and MPO closest").unwrap();
    let Some(mut g) = gale_game(crate::clock::parse_utc(w.utc).unwrap()) else { return };
    g.look_through(Node::Lmo);
    play(&mut g, 300.0);
    let apart = |t: f64| (crate::orbiter::fix(&g.assets.astro, t, Node::Lmo).unwrap().pos - crate::orbiter::fix(&g.assets.astro, t, Node::Mpo).unwrap().pos).norm();
    let now = g.view_time();
    let closest = (-120..=120).map(|k| now + k as f64).min_by(|a, b| apart(*a).total_cmp(&apart(*b))).unwrap();
    assert!((closest - now).abs() < 30.0 && apart(now) < 2960.0, "LMO shows {:.0} s from the meeting, {:.0} km apart", now - closest, apart(now));
}

/// The mean level of the pixels of the picture on show that `keep` takes (by their depth), and how many there are.
fn picture_mean(g: &Game, keep: impl Fn(f32) -> bool) -> (f64, usize) {
    let img = g.picture.as_ref().unwrap();
    let ks: Vec<usize> = (0..img.depth.len()).filter(|&k| keep(img.depth[k])).collect();
    let sum: f64 = ks.iter().map(|&k| img.rgb[3 * k..3 * k + 3].iter().map(|&v| v as f64).sum::<f64>()).sum();
    (sum / (3 * ks.len()).max(1) as f64, ks.len())
}

/// The mean level of the pixels of space just over the limb (up to 6 rows above the ground) in the picture on show, and
/// how many there are.
fn limb_band(g: &Game) -> (f64, usize) {
    let img = g.picture.as_ref().unwrap();
    let ks: Vec<usize> = (0..img.depth.len()).filter(|&k| img.depth[k].is_infinite() && (1..=6).any(|d| img.depth.get(k + d * img.w).is_some_and(|z| z.is_finite()))).collect();
    let sum: f64 = ks.iter().map(|&k| img.rgb[3 * k..3 * k + 3].iter().map(|&v| v as f64).sum::<f64>()).sum();
    (sum / (3 * ks.len()).max(1) as f64, ks.len())
}

/// The setting without the air (only with `--allow-params-edit`): the daytime sky of the rover is as dark as space and the
/// limb of Mars seen from LMO and MPO has no glow; the weather of the game is the same, and without the editing mode the
/// setting does nothing.
#[test]
fn without_the_air_the_rover_sees_a_dark_sky_by_day_and_the_orbiters_no_glow_over_the_limb() {
    let Some(mut g) = gale_game(morning()) else { return };
    let air = Prefs { radio: 0.0, ..prefs() };
    let clear = Prefs { params_edit: true, no_atmosphere: true, ..air.clone() };
    let locked = Prefs { params_edit: false, ..clear.clone() };
    assert!(clear.no_air() && !locked.no_air() && !air.no_air());
    g.cam.mode = CamMode::Visible;
    g.cam.el = 70.0;
    let sky = |g: &mut Game, p: &Prefs| {
        assert!(g.render_camera(p));
        let env = &g.cond.as_ref().unwrap().cond.env;
        let img = g.picture.as_ref().unwrap();
        let stars = (0..img.depth.len()).filter(|&k| img.depth[k].is_infinite() && img.rgb[3 * k..3 * k + 3].iter().any(|&v| v > 60)).count();
        (picture_mean(g, f32::is_infinite).0, env.tau, env.clouds.cover, stars)
    };
    let (with_air, tau, cover, _) = sky(&mut g, &air);
    let (without, tau2, cover2, _) = sky(&mut g, &clear);
    let (forced_off, ..) = sky(&mut g, &locked);
    // exposed for the sky (two exposures), the stars show in the black sky by day as they do at night
    g.cam.two_exposures = true;
    let (.., stars) = sky(&mut g, &clear);
    g.cam.two_exposures = false;
    eprintln!("rover sky: {} with the air, {} without, {} without the editing mode; {} pixels of stars without the air", with_air, without, forced_off, stars);
    // (the planets alone, without the catalogue's stars, are some 40 pixels)
    assert!(stars >= 200, "the stars by day: {} pixels", stars);
    assert!(with_air > 40.0 && without < 3.0, "the daytime sky {} with the air, {} without", with_air, without);
    assert!((forced_off - with_air).abs() < 0.05 * with_air, "without the editing mode the air stays: {} against {}", forced_off, with_air);
    assert_eq!((tau, cover), (tau2, cover2), "the weather of the game is the same");
    if !overview_ready(&g) {
        return;
    }
    for n in crate::orbiter::ORBITERS {
        g.look_through(n);
        g.cam.mode = CamMode::Visible;
        assert!(g.render_camera(&air), "{:?} draws", n);
        let fix = *g.orbiter_fix().expect("where it is");
        // the limb a degree under the middle of the picture, towards the Sun
        let dip = (crate::astro::MARS_A / fix.pos.norm() / 1000.0).acos() / DEG;
        let e = crate::astro::enu(fix.lon, fix.lat);
        g.cam.az = fix.sun.dot(e.e).atan2(fix.sun.dot(e.n)) / DEG;
        g.cam.el = -dip + 1.0;
        g.cam.fov = 20.0;
        let glow = |g: &mut Game, p: &Prefs| {
            assert!(g.render_camera(p));
            let (space, k) = limb_band(g);
            let (ground, _) = picture_mean(g, f32::is_finite);
            (space, ground, k)
        };
        let (with_air, ground, k) = glow(&mut g, &air);
        let (without, ground2, _) = glow(&mut g, &clear);
        let (forced_off, ..) = glow(&mut g, &locked);
        eprintln!("{:?} over the limb: {} with the air, {} without, {} without the editing mode; ground {} {}; {} pixels of space", n, with_air, without, forced_off, ground, ground2, k);
        assert!(k > 300, "{:?}: space over the limb is in the picture", n);
        assert!(without < 0.5 * with_air, "{:?}: the glow over the limb is gone: {} against {}", n, without, with_air);
        assert!((forced_off - with_air).abs() < 0.05 * with_air, "{:?}: without the editing mode the air stays", n);
        assert!((ground - ground2).abs() > 1.0, "{:?}: the haze over the ground is gone: {} against {}", n, ground2, ground);
    }
}

/// The made-up detail of a place is the same whichever ground model draws it: a model read around a place an orbiter looks
/// at has the frame of the rover's ground (far from it, that of a fixed point of the planet), not one of its own centre.
#[test]
fn a_ground_model_read_again_around_another_centre_makes_up_the_same_detail_at_a_place() {
    use super::vehicles::patch_world;
    use crate::region::Region;
    use crate::terrain::{Generator, World};
    let rover = World::new(137.4417, -4.5895);
    let same = |a: &World, b: &World| (a.lon0, a.lat0) == (b.lon0, b.lat0);
    // near the rover's frame every model has it; far from it the frame is that of a fixed place, the same for centres near each other
    for (lon, lat) in [(137.4417, -4.5895), (140.0, -2.0), (150.0, 10.0), (125.0, -20.0)] {
        assert!(same(&patch_world(&rover, lon, lat), &rover), "{} {}", lon, lat);
    }
    for ((lon, lat), node) in [((10.0, 5.0), (0.0, 0.0)), ((10.03, 4.98), (0.0, 0.0)), ((-100.0, 52.0), (-120.0, 60.0)), ((33.0, 88.0), (0.0, 90.0)), ((-179.0, -20.0), (-180.0, -30.0)), ((179.0, -20.0), (-180.0, -30.0))] {
        let w = patch_world(&rover, lon, lat);
        assert!(same(&w, &World::new(node.0, node.1)), "{} {}: {} {}", lon, lat, w.lon0, w.lat0);
        assert!(dist_bearing(w.lon0, w.lat0, lon, lat).0 < 1_500_000.0, "{} {}", lon, lat);
    }
    // two models of one region read around two centres (the review's: 10 E 5 N and 10.03 E 4.98 N), on level ground, at the
    // extreme randomness: the cells and what a pixel finer than them shows are the same at every place, bit for bit
    let store = Arc::new(crate::ctx::CtxStore::new(&std::env::temp_dir()));
    for (level, frame) in [(2.0, rover), (1.0, rover), (2.0, World::new(120.0, 30.0))] {
        let chaos = Chaos::new(level, 777);
        let model = |lon: f64, lat: f64| Generator::new(patch_world(&frame, lon, lat), Region::flat(lon, lat, 0.0), store.clone(), chaos);
        let centres = if same(&frame, &rover) { [(138.0, -4.0), (138.03, -4.02)] } else { [(10.0, 5.0), (10.03, 4.98)] };
        let (a, b) = (model(centres[0].0, centres[0].1), model(centres[1].0, centres[1].1));
        let (mut sa, mut sb) = (a.sampler(), b.sampler());
        let mut differing = 0;
        for k in 0..400 {
            let (lon, lat) = (centres[0].0 + 0.01 + 1e-5 * (k % 20) as f64, centres[0].1 - 0.004 + 1e-5 * (k / 20) as f64);
            let ((xa, ya), (xb, yb)) = (a.world.to_xy(lon, lat), b.world.to_xy(lon, lat));
            for (cell, px) in [(8.0, 0.2), (0.2, 0.2), (128.0, 4.0)] {
                let same_cell = a.cell(xa, ya, cell, &mut sa) == b.cell(xb, yb, cell, &mut sb);
                let same_detail = a.detail(xa, ya, cell, px, 0.1, &mut sa) == b.detail(xb, yb, cell, px, 0.1, &mut sb);
                differing += (!same_cell || !same_detail) as usize;
            }
        }
        assert_eq!(differing, 0, "level {}: places where the two models differ", level);
    }
    // (a model in a frame of its own centre, as they were made, differs at most places)
    let chaos = Chaos::new(2.0, 777);
    let own = |lon: f64, lat: f64| Generator::new(World::new(lon, lat), Region::flat(lon, lat, 0.0), store.clone(), chaos);
    let (a, b) = (own(10.0, 5.0), own(10.03, 4.98));
    let (mut sa, mut sb) = (a.sampler(), b.sampler());
    let differing = (0..400).filter(|k| {
        let (lon, lat) = (10.01 + 1e-5 * (k % 20) as f64, 4.996 + 1e-5 * (k / 20) as f64);
        let ((xa, ya), (xb, yb)) = (a.world.to_xy(lon, lat), b.world.to_xy(lon, lat));
        a.detail(xa, ya, 8.0, 0.2, 0.1, &mut sa) != b.detail(xb, yb, 8.0, 0.2, 0.1, &mut sb)
    }).count();
    assert!(differing > 300, "{}", differing);
}

#[test]
fn a_new_oblique_orbital_aim_predicts_the_motion_of_the_visible_place() {
    let Some(mut g) = gale_game(morning()) else { return };
    if !overview_ready(&g) { return; }
    g.look_through(Node::Mpo);
    let prefs = Prefs { quality: 9, detail_use_time_s: 2.0, ..Default::default() };
    for (az, fov, useful) in [(0.0, 0.0015, true), (240.0, 0.002, false)] {
        (g.cam.az, g.cam.el, g.cam.fov) = (az, -83.39, fov);
        g.aim_entered();
        assert!(g.prepare_orbit(&prefs, None, Default::default()).is_some());
        let first = g.views.detail.ground;
        g.update(0.1);
        assert!(g.prepare_orbit(&prefs, None, Default::default()).is_some());
        let measured = g.views.detail.ground;
        assert_eq!(measured.fetch, useful, "{az} {measured:?}");
        assert_eq!(first.fetch, useful, "{az} {first:?}, then {measured:?}");
        assert!((first.seconds / measured.seconds - 1.0).abs() < 0.01, "{az} {first:?}, then {measured:?}");
    }
}

#[test]
fn the_first_orbital_exposure_uses_the_speed_of_the_ground_in_the_view() {
    let Some(mut g) = gale_game(morning()) else { return };
    let prefs = Prefs { quality: 9, detail_use_time_s: 5.0, ..Default::default() };
    for node in [Node::Mpo, Node::Lmo] {
        g.look_through(node);
        (g.cam.az, g.cam.el, g.cam.fov) = (0.0, -90.0, 0.2);
        g.aim_entered();
        let exposure = |g: &mut Game| {
            assert!(g.prepare_orbit(&prefs, None, Default::default()).is_some());
            g.views.detail.ground
        };
        let first = exposure(&mut g);
        g.update(0.5);
        let moving = exposure(&mut g);
        assert!((first.seconds / moving.seconds - 1.0).abs() < 0.01, "{node:?} {first:?} {moving:?}");
        if node == Node::Mpo {
            assert!(first.fetch && first.scale == 1.0 && first.seconds > 180.0, "{first:?}");
        } else {
            assert!(!first.fetch && first.scale > 1.0 && first.seconds < 0.3, "{first:?}");
            let fix = g.orbiter_fix().unwrap();
            g.take_target(Target::Ground { lon: fix.lon, lat: fix.lat, h_m: 0.0 });
            for _ in 0..2 {
                g.update(0.1);
                let locked = exposure(&mut g);
                assert!(locked.fetch && locked.scale == 1.0, "{locked:?}");
                g.toggle_follow();
                g.update(0.5);
                assert!(!exposure(&mut g).fetch);
                g.toggle_follow();
            }
        }
    }
}

/// An orbiter that looks closely at a place far from the rover reads a ground model for it in the frame of the rover's ground.
#[test]
fn the_ground_model_of_a_place_an_orbiter_looks_at_closely_has_the_frame_of_the_rover_s_ground() {
    let Some(mut g) = gale_game(morning()) else { return };
    if !overview_ready(&g) {
        return;
    }
    g.look_through(Node::Lmo);
    assert!(g.render_camera(&prefs()));
    let fix = *g.orbiter_fix().expect("where it is");
    assert!(g.orbit_patch().is_none());
    (g.cam.az, g.cam.el, g.cam.fov) = (0.0, -90.0, 2.0);
    assert!(g.render_camera(&Prefs { detail_use_time_s: 3.0, ..prefs() }));
    if crate::orbview::within_near(&g.terrain.gen, fix.lon, fix.lat) {
        eprintln!("SKIP: LMO is over the rover's own ground at this moment");
        return;
    }
    let seconds = g.views.detail.ground.seconds;
    assert!((2.0..3.0).contains(&seconds), "{}", seconds);
    assert!(!g.views.detail.ground.fetch && !g.reading_patch());
    g.cam.fov = 1.0;
    assert!(g.render_camera(&prefs()));
    assert!(g.views.detail.ground.seconds < prefs().detail_use_time_s);
    assert!(!g.views.detail.ground.fetch && !g.reading_patch());
    g.take_target(Target::Ground { lon: fix.lon, lat: fix.lat, h_m: 0.0 });
    for _ in 0..10 {
        g.update(0.1);
        assert!(g.render_camera(&prefs()));
        if g.reading_patch() { break; }
    }
    assert!(g.views.detail.ground.fetch && g.views.detail.ground.scale == 1.0 && g.following().is_some());
    assert!(g.reading_patch(), "the windows of the place below are read");
    let t0 = std::time::Instant::now();
    while g.orbit_patch().is_none() {
        assert!(t0.elapsed().as_secs() < 120, "the windows were not read");
        g.poll_patch();
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let patch = g.orbit_patch().unwrap();
    let want = super::vehicles::patch_world(&g.terrain.gen.world, patch.region.lon, patch.region.lat);
    assert_eq!((patch.world.lon0, patch.world.lat0), (want.lon0, want.lat0));
    assert!((patch.region.lon, patch.region.lat) != (patch.world.lon0, patch.world.lat0), "the frame is not that of the windows' own centre");
}
