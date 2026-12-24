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

#[test]
fn an_orbiter_with_no_way_to_earth_keeps_its_data_on_board_and_the_console_holds_its_last_moment() {
    let Some(mut g) = gale_game(morning()) else { return };
    let prefs = prefs();
    g.look_through(Node::Lmo);
    // the last ten minutes of samples are still on board: there was no way to Earth when they were taken, and is none now
    let (newest, way) = {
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
    };
    assert_eq!(g.view(), (newest, false), "the console holds the last moment that came");
    assert!(!g.orbiter_unheard());
    assert!(g.render_camera(&prefs));
    assert_eq!(g.orbit.sky.as_ref().unwrap().t, newest, "the picture is of that moment");
    assert!((g.reading().unwrap().t - newest).abs() < 1.0, "and so are the readings");
    // the way comes back: what was kept on board goes down, and reaches Earth one light time later
    let earth = g.sim.earth_time();
    let o = g.sim.orbiters.iter_mut().find(|o| o.node == Node::Lmo).unwrap();
    o.link = way;
    o.flush(earth - way.owlt_s);
    assert!(g.view().1, "live again: {:?} at {}", g.view(), g.sim.view_time_of(Node::Lmo));
}

#[test]
fn in_a_solar_conjunction_the_rover_blacks_out_and_an_orbiter_shows_that_nothing_of_it_has_come() {
    let Some(mut g) = gale_game(conjunction()) else { return };
    let prefs = prefs();
    assert!(g.sim.blackout().is_some(), "the Sun stands between Mars and Earth");
    g.look_through(Node::Mpo);
    assert!(g.sim.blackout().is_none(), "an orbiter has no gap of the rover's to black out");
    assert!(g.orbiter_unheard() && g.history().is_empty());
    assert!(!g.view().1);
    assert!(!g.render_camera(&prefs) && g.picture.is_none(), "no picture of a moment that never came");
    assert!(g.reading().is_none(), "nor readings");
    let t0 = g.sim.earth_time();
    play(&mut g, 3.0);
    let t1 = g.sim.earth_time();
    assert!((t1 - t0 - 3.0).abs() < 1e-3, "time goes on second for second: {} to {}, blackout {:?}", t0, t1, g.sim.blackout().is_some());
    assert!(g.orbiter_unheard(), "its samples stay on board");
    g.look_through(Node::Rover);
    assert!(g.sim.blackout().is_some(), "back on the rover, its blackout begins again");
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
