//! The target of the cameras in the running game (keys C, F and Shift+U, and the auto camera of an orbiter): what is under the
//! cross is locked and followed while the rover drives, an orbiter flies and the sky turns, on every vehicle. The real data of
//! Gale stands in for the planet; a test without the data prints `SKIP` and does not count.

use super::tests::{gale_game, overview_ready};
use super::*;
use crate::pages::camera_key;
use crate::ui::{Key, Mods};

/// A morning at Gale: the Sun is up there and every way to Earth is open.
fn morning() -> f64 {
    crate::clock::unix_from_ymdhms(2021, 3, 10, 6, 0, 0.0)
}

/// Jupiter and Saturn are 37 and 44 degrees up in the west on a night of 2020 and the Sun is 34 degrees below the horizon.
fn night() -> f64 {
    crate::clock::unix_from_ymdhms(2020, 10, 15, 13, 0, 0.0)
}

fn prefs() -> Prefs {
    Prefs { quality: 2, ..Prefs::default() }
}

/// How far apart two places on the ground are (m, height included).
fn apart(a: Target, b: Target) -> f64 {
    match (a, b) {
        (Target::Ground { lon, lat, h_m }, Target::Ground { lon: lon2, lat: lat2, h_m: h2 }) => dist_bearing(lon, lat, lon2, lat2).0.hypot(h_m - h2),
        _ => panic!("{:?} and {:?} are not both on the ground", a, b),
    }
}

/// The angle (degrees) between where the camera looks and where the target is.
fn off_target(g: &Game, t: Target) -> f64 {
    let (d, _) = g.target_dir(t).expect("the target can be followed");
    let f = g.cam.frame().0;
    f.cross(d).norm().atan2(f.dot(d)) / DEG
}

/// The angle (degrees) between two directions.
fn turned(a: V3, b: V3) -> f64 {
    a.cross(b).norm().atan2(a.dot(b)) / DEG
}

/// C, and how far (in pixels of a picture 800 wide) it moved the camera: what is locked is what was under the cross.
fn lock(g: &mut Game) -> (Target, f64) {
    let before = g.cam.frame().0;
    let t = g.lock_target().expect("C locks what is under the cross");
    (t, turned(before, g.cam.frame().0) / g.cam.fov * crate::gfx::W as f64)
}

fn press(g: &mut Game, c: char, m: Mods) {
    assert!(camera_key(g, Key::Char(c), m), "{} is a key of the camera", c);
}

#[test]
fn the_objects_page_looks_at_hardware_from_the_mast_and_at_its_site_from_orbit() {
    let Some(mut g) = super::tests::gale_at_height(morning(), 150.0) else { return };
    let p = g.sim.view_pose();
    let mut placed = g.sim.catalog.all_at(g.sim.view_time(), p.lon, p.lat)[0];
    assert!(placed.dist_m > 50.0 && placed.dist_m < 1000.0);
    g.toggle_forward();
    g.cam.fov = CameraView::FOV_MIN;
    assert!(crate::panels::objects_key(&mut g, Key::Char('c')));
    assert!(g.cam.forward.is_none() && g.following().is_none());
    assert_eq!(g.cam.fov, CameraView::FOV_MIN);
    assert!(g.cam.el < -5.0);
    assert!(g.render_camera(&prefs()));
    let im = g.picture.as_ref().unwrap();
    let d = im.depth[im.h / 2 * im.w + im.w / 2] as f64;
    let (x, y) = g.terrain.gen.world.to_xy(p.lon, p.lat);
    let (ox, oy) = g.terrain.gen.world.to_xy(placed.lon, placed.lat);
    let centre = V3::new(ox - x, oy - y, g.terrain.height(ox, oy) as f64 - g.terrain.height(x, y) as f64 - g.eye_m() - sag(placed.dist_m));
    let miss = (centre - g.cam.frame().0 * d).norm();
    assert!(miss <= g.sim.catalog.items[placed.idx].radius as f64, "missed the object by {miss} m");

    for n in [Node::Lmo, Node::Mpo] {
        g.look_through(n);
        let f = crate::orbiter::fix(&g.assets.astro, g.view_time(), n).unwrap();
        (placed.lon, placed.lat) = (f.lon, f.lat);
        g.auto.set_on(true);
        g.look_at_object(&placed);
        let t = g.following().expect("keep the site in the picture as the orbiter moves");
        assert!(!g.auto.on && off_target(&g, t) < 1e-8);
        let before = g.cam.frame().0;
        (placed.lon, placed.lat) = (wrap180(f.lon + 180.0), -f.lat);
        g.look_at_object(&placed);
        assert!(turned(before, g.cam.frame().0) < 1e-8);
    }
}

#[test]
fn c_and_f_keep_the_visible_part_of_a_wreck_under_the_cross_as_the_rover_drives() {
    let Some(mut g) = super::tests::gale_at_height(morning(), 150.0) else { return };
    g.fit_el_min();
    g.cam.fov = CameraView::FOV_MIN;
    let prefs = prefs();
    assert!(crate::panels::objects_key(&mut g, Key::Char('c')));
    assert!(g.render_camera(&prefs));
    let before = g.cam.frame().0;
    let name = "CURIOSITY SKY-CRANE CRASH SITE";
    press(&mut g, 'c', Mods::NONE);
    let target = g.following().unwrap();
    assert!(g.toast_text().unwrap().contains(name), "{:?}", g.toast_text());
    let shift = |g: &Game| turned(before, g.cam.frame().0) * 2048.0 / g.cam.fov;
    assert!(shift(&g) < 0.25, "C shifted the aim by {} pixels", shift(&g));
    g.toggle_follow();
    assert!(g.toast_text().unwrap().contains(name));
    g.cam.steer(4.0, 0.0);
    g.look_through(Node::Lmo);
    g.look_through(Node::Rover);
    g.toggle_follow();
    assert!(g.toast_text().unwrap().contains(name));
    assert!(shift(&g) < 0.25, "F shifted the aim by {} pixels", shift(&g));
    let start = g.sim.view_pose();
    let (lon, lat) = destination(start.lon, start.lat, 45.0, 150.0);
    g.add_waypoint(lon, lat).unwrap();
    g.send_plan().unwrap();
    for _ in 0..500 {
        g.update(10.0);
        let p = g.sim.view_pose();
        if dist_bearing(start.lon, start.lat, p.lon, p.lat).0 < 10.0 { continue; }
        assert_eq!(g.following(), Some(target));
        assert!(turned(before, g.cam.frame().0) > 0.1);
        assert!(g.render_camera(&prefs));
        let miss = apart(target, g.under_cross().unwrap());
        assert!(miss < 0.001, "missed the locked part by {miss} m");
        return;
    }
    panic!("rover did not drive");
}

#[test]
fn the_automatic_camera_sees_the_wreck_at_one_arcsecond() {
    let Some(mut g) = gale_game(morning()) else { return };
    let p = prefs();
    assert!(g.render_camera(&p));
    let name = "Curiosity sky-crane crash site";
    let pose = g.sim.view_pose();
    let placed = g.sim.catalog.all_at(g.sim.view_time(), pose.lon, pose.lat).into_iter().find(|q| g.sim.catalog.items[q.idx].name == name).unwrap();
    g.settle_programme();
    g.auto.set_on(true);
    g.show_these(&[name]).expect("the sky crane is in sight");
    for _ in 0..800 {
        g.update(0.25);
        if g.auto.inspecting().is_some() && g.cam.fov <= 1.001 * CameraView::FOV_MIN {
            break;
        }
    }
    assert!(g.cam.fov <= 1.001 * CameraView::FOV_MIN);
    assert!(g.render_camera(&p));
    let im = g.picture.as_ref().unwrap();
    let range = im.depth[im.h / 2 * im.w + im.w / 2] as f64;
    let ground = range * (g.cam.el * DEG).cos();
    assert!((ground - placed.dist_m).abs() <= g.sim.catalog.items[placed.idx].radius as f64, "aimed {ground} m away, wreck at {} m", placed.dist_m);
    let auto = g.cam.frame().0;
    for q in g.sim.catalog.all_at(g.sim.view_time(), pose.lon, pose.lat).iter().filter(|q| q.dist_m < 2000.0) {
        g.look_at_object(q);
        if q.idx == placed.idx {
            assert!(turned(auto, g.cam.frame().0) < g.cam.fov * 0.1);
        }
        assert!(g.render_camera(&p));
        let im = g.picture.as_ref().unwrap();
        let ground = im.depth[im.h / 2 * im.w + im.w / 2] as f64 * (g.cam.el * DEG).cos();
        assert!((ground - q.dist_m).abs() < 3.0, "F7 saw {ground} m at {}", g.sim.catalog.items[q.idx].name);
    }
}

#[test]
fn locking_a_distant_ridge_from_the_high_mast_stays_on_the_rendered_surface() {
    let Some(mut g) = super::tests::gale_at_height(morning(), 150.0) else { return };
    (g.cam.az, g.cam.el, g.cam.fov) = (152.0, -0.68, 0.2);
    assert!(g.render_camera(&prefs()));
    let (target, shift) = lock(&mut g);
    let Target::Ground { lon, lat, .. } = target else { panic!("wanted the distant ridge") };
    let p = g.sim.view_pose();
    let distance = dist_bearing(p.lon, p.lat, lon, lat).0;
    assert!(distance > 2000.0, "{distance} m");
    assert!(shift < 0.25, "C shifted the aim by {shift} pixels");
    g.cam.fov = CameraView::FOV_MIN;
    g.update(0.5);
    assert!(g.render_camera(&prefs()));
    let drift = apart(target, g.under_cross().unwrap());
    assert!(drift < 0.01, "zoom drifted {drift} m across the ridge");
}

#[test]
fn locking_during_a_turn_at_one_arcsecond_keeps_the_slope_under_the_cross() {
    let Some(mut g) = super::tests::gale_at_height(morning(), 150.0) else { return };
    g.fit_el_min();
    g.interactive_camera();
    let prefs = Prefs { quality: 1, detail_use_time_s: 2.0, ..prefs() };
    (g.cam.az, g.cam.el, g.cam.fov) = (150.0, -53.0, CameraView::FOV_MIN);
    for dx in [1.0, 12.0, 74.0] {
        g.stop_tracking();
        g.real_t += 0.1;
        assert!(g.render_camera(&prefs));
        g.cam.steer(g.cam.fov * dx / 320.0, 0.0);
        g.real_t += 1.0 / 60.0;
        assert!(g.render_camera(&prefs));
        assert!(g.views.detail.turning);
        let before = g.cam.frame().0;
        assert!(matches!(g.lock_target().unwrap(), Target::Ground { .. }));
        let shift = turned(before, g.cam.frame().0) * 2048.0 / g.cam.fov;
        assert!(shift < 0.25, "C after a {dx} pixel turn moved the cross by {shift} pixels at 2048");
    }
}

#[test]
fn locking_sloping_ground_at_one_arcsecond_keeps_the_centre_on_all_three_vehicles() {
    let Some(mut g) = super::tests::gale_at_height(morning(), 150.0) else { return };
    if !overview_ready(&g) { return; }
    g.fit_el_min();
    let prefs = Prefs { quality: 1, detail_use_time_s: 0.0, ..prefs() };
    for (node, az, el) in [(Node::Rover, 150.0, -53.0), (Node::Lmo, 60.0, -47.0), (Node::Mpo, 121.0, -86.0)] {
        g.look_through(node);
        (g.cam.az, g.cam.el, g.cam.fov) = (az, el, CameraView::FOV_MIN);
        assert!(g.render_camera(&prefs));
        let before = g.cam.frame().0;
        let t = g.lock_target().unwrap();
        assert!(matches!(t, Target::Ground { .. }), "{node:?} saw {t:?}");
        for key in ["C", "F"] {
            if key == "F" {
                g.stop_tracking();
                g.cam.steer(g.cam.fov, 0.0);
                g.toggle_follow();
            }
            assert_eq!(g.following(), Some(t));
            let shift = turned(before, g.cam.frame().0) * 2048.0 / g.cam.fov;
            assert!(shift < 0.25, "{node:?} {key} moved the cross by {shift} pixels at 2048");
        }
    }
}

#[test]
fn the_ground_under_the_cross_is_locked_and_followed_while_the_rover_drives_until_a_hand_or_f_ends_it() {
    let Some(mut g) = gale_game(morning()) else { return };
    let p0 = g.sim.view_pose();
    (g.cam.az, g.cam.el, g.cam.fov) = (p0.heading as f64, -6.0, 8.0);
    assert!(g.render_camera(&prefs()));
    assert!(g.target().is_none());
    press(&mut g, 'c', Mods::NONE);
    let t = g.target().expect("C locks the ground under the cross");
    let Target::Ground { lon, lat, .. } = t else { panic!("{:?} is not the ground", t) };
    let d0 = dist_bearing(p0.lon, p0.lat, lon, lat).0;
    assert!(d0 > 10.0 && d0 < 80.0, "the ground 6 degrees down is {:.1} m ahead", d0);
    assert_eq!(g.following(), Some(t));
    assert!(g.toast_text().is_some_and(|s| s.contains("follows")), "{:?}", g.toast_text());
    // the same ground is under the cross of the next picture
    assert!(g.render_camera(&prefs()));
    let again = g.under_cross().unwrap();
    assert!(apart(again, t) < 0.2, "{:.3} m from where it was", apart(again, t));

    // the rover drives past the place on its right: the camera turns to keep it under its cross
    let right = p0.heading as f64 + g.grid_deg(p0.lon, p0.lat) + 45.0;
    let (wl, wt) = destination(p0.lon, p0.lat, right, 150.0);
    g.add_waypoint(wl, wt).expect("a waypoint 150 m ahead on the right");
    g.send_plan().expect("the plan is sent");
    let az0 = g.cam.az;
    let (mut last, mut worst, mut checks) = ((p0.lon, p0.lat), 0.0f64, 0);
    for _ in 0..1000 {
        // long steps while the command travels to the rover and its pictures back, short ones while it drives
        g.update(if last == (p0.lon, p0.lat) { 10.0 } else { 2.0 });
        let p = g.sim.view_pose();
        if dist_bearing(last.0, last.1, p.lon, p.lat).0 < 6.0 {
            continue;
        }
        last = (p.lon, p.lat);
        assert_eq!(g.following(), Some(t), "the camera follows the place while the rover drives");
        assert!(off_target(&g, t) < 1e-6, "the camera looks at the place: {} degrees off", off_target(&g, t));
        assert!(g.render_camera(&prefs()));
        let seen = g.under_cross().unwrap();
        worst = worst.max(apart(seen, t));
        checks += 1;
        if checks == 4 {
            break;
        }
    }
    assert!(checks == 4, "the rover drove on in an hour ({} checks)", checks);
    eprintln!("the rover drove past the place: the cross stayed within {:.3} m of it, the camera turned from {:.1} to {:.1} degrees", worst, az0, g.cam.az);
    assert!(worst < 1.0, "the cross stayed within {:.2} m of the place", worst);
    assert!(wrap180(g.cam.az - az0).abs() > 20.0, "the camera turned to keep it: from {:.1} to {:.1} degrees", az0, g.cam.az);

    // a zoom does not end the following, F does; with the following off the camera stays as the rover drives
    g.cam.zoom(0.5);
    g.update(1.0);
    assert_eq!(g.following(), Some(t));
    press(&mut g, 'f', Mods::NONE);
    assert_eq!((g.following(), g.target()), (None, Some(t)), "F stops the following and keeps the target");
    let held = (g.cam.az, g.cam.el);
    let p1 = g.sim.view_pose();
    while dist_bearing(p1.lon, p1.lat, g.sim.view_pose().lon, g.sim.view_pose().lat).0 < 10.0 {
        g.update(10.0);
    }
    assert_eq!((g.cam.az, g.cam.el), held, "nothing turns the camera");
    assert!(off_target(&g, t) > 1.0, "and the place has left the middle of the picture");
    press(&mut g, 'f', Mods::NONE);
    assert_eq!(g.following(), Some(t), "F follows it again");
    assert!(off_target(&g, t) < 1e-6, "and turns the camera back to it at once");

    // a hand on the camera ends the following and says so; nothing takes the camera from the hand
    g.cam.steer(0.5, 0.0);
    assert_eq!(g.following(), None);
    g.update(1.0);
    assert!(g.toast_text().is_some_and(|s| s.contains("in your hand")), "{:?}", g.toast_text());
    let kept = (g.cam.az, g.cam.el);
    g.update(10.0);
    assert_eq!((g.cam.az, g.cam.el), kept);
    assert_eq!(g.target(), Some(t), "the target stays for F");
}

#[test]
fn the_target_and_surface_marks_stay_with_the_exposure_while_lmo_flies() {
    let Some(mut g) = gale_game(morning()) else { return };
    if !overview_ready(&g) { return; }
    let prefs = prefs();
    let marks = |g: &mut Game| {
        use crate::gfx::{pal, Canvas, H, W};
        use crate::pages::{camera, Draw, CAM_H, CONTENT_Y};
        let mut c = Canvas::new(W, H);
        let mut ui = crate::ui::Ui::default();
        let previous = g.picture_at;
        g.paused = true;
        camera(&mut Draw { c: &mut c, ui: &mut ui, prefs: &prefs, frame: 0, t: 0.0 }, g);
        g.paused = false;
        assert_eq!(g.picture_at, previous);
        let y = CONTENT_Y + CAM_H / 2;
        c.px.iter().enumerate().filter(|(p, v)| **v == pal::MAGENTA && (*p / W).abs_diff(y as usize) < 70)
            .map(|(p, _)| (p % W, p / W)).collect::<Vec<_>>()
    };
    g.look_through(Node::Lmo);
    (g.cam.az, g.cam.el, g.cam.fov) = (60.0, -72.0, 0.2);
    assert!(g.render_camera(&prefs));
    g.update(0.5);
    let target = g.lock_target().unwrap();
    let held = marks(&mut g);
    assert!(held.len() >= 32 && held.iter().all(|&(x, _)| x.abs_diff(400) <= 13), "C marks the picture already on screen");
    assert!(g.render_camera(&prefs));
    let Target::Ground { lon, lat, h_m } = g.under_cross().unwrap() else { panic!("no ground") };
    let place = |g: &Game| g.orbit_project(lon, lat, h_m, 800, 420);
    let at = place(&g).unwrap();
    let shown = marks(&mut g);
    assert!(shown.len() >= 32 && shown.iter().all(|&(x, _)| x.abs_diff(400) <= 13));
    g.update(0.5);
    assert_eq!(g.following(), Some(target));
    assert_eq!(marks(&mut g), shown);
    g.stop_tracking();
    g.cam.az += 1.0;
    assert_eq!(place(&g), Some(at));
    assert_eq!(marks(&mut g), shown);
    assert!(g.render_camera(&prefs));
    assert!(marks(&mut g).is_empty());
    let (name, ..) = g.point_at_body(1).unwrap();
    let shown = g.sky_shot.as_ref().unwrap().bodies.iter().find(|b| b.name == name).unwrap();
    assert_eq!(g.picture_target(), Some(shown.dir));

    let f = g.orbiter_fix().unwrap();
    let hidden = Target::Ground { lon: wrap180(f.lon + 180.0), lat: -f.lat, h_m: 0.0 };
    g.take_target(hidden);
    g.follow_target();
    assert!(g.render_camera(&prefs));
    assert_eq!(g.following(), Some(hidden));
    assert!(off_target(&g, hidden) < 1e-6);
    assert!(marks(&mut g).is_empty(), "the near side must not carry a mark for the far side");
    assert!(g.target_label(hidden).contains("BEHIND MARS"));
}

#[test]
fn the_orbital_aim_reports_the_ground_and_true_pixel_size_of_the_exposure() {
    let Some(mut g) = gale_game(morning()) else { return };
    if !overview_ready(&g) { return; }
    g.look_through(Node::Lmo);
    (g.cam.az, g.cam.el, g.cam.fov) = (60.0, -72.0, CameraView::FOV_MIN);
    assert!(g.render_camera(&prefs()));
    let (a, b, px) = g.orbit_aim().expect("LMO looks down");
    let Target::Ground { lon, lat, .. } = g.under_cross().unwrap() else { panic!("no ground") };
    let img = g.picture.as_ref().unwrap();
    let range = img.depth[img.w * (img.h / 2) + img.w / 2] as f64;
    let expected = range * g.cam.fov * DEG / img.w as f64;
    assert!(expected < 0.005 && (px / expected - 1.0).abs() < 0.001, "a pixel is {expected} m, got {px}");
    assert!(dist_bearing(a, b, lon, lat).0 < px, "aim {a},{b}, under the cross {lon},{lat}");
}

#[test]
fn an_orbiter_follows_the_ground_it_locked_as_it_flies_and_its_picture_does_not_spin() {
    let Some(mut g) = gale_game(morning()) else { return };
    if !overview_ready(&g) {
        return;
    }
    g.look_through(Node::Lmo);
    (g.cam.az, g.cam.el, g.cam.fov) = (60.0, -62.0, 4.0);
    assert!(g.render_camera(&prefs()));
    let fix0 = *g.orbiter_fix().unwrap();
    let (t, moved) = lock(&mut g);
    assert!(matches!(t, Target::Ground { .. }), "{:?}", t);
    assert!(moved < 0.5, "the place locked is the one under the cross: the camera moved {:.2} pixels", moved);
    let (_, _, up0) = g.cam.frame();
    let fwd0 = g.cam.frame().0;
    for k in 0..40 {
        g.update(0.5);
        assert!(off_target(&g, t) < 1e-6, "the camera stays on the place");
        let (f, _, u) = g.cam.frame();
        // the top of the picture turns no more than the line of sight does: the picture does not spin round the place
        let turn = |a: V3, b: V3| a.cross(b).norm().atan2(a.dot(b)) / DEG;
        assert!(turn(u, up0) <= 1.5 * turn(f, fwd0) + 1e-6, "step {}: the top turned {:.3} degrees as the aim turned {:.3}", k, turn(u, up0), turn(f, fwd0));
    }
    // the 200 m windows of the place come in the background: its height is theirs from then on, and the camera looks at that
    let t0 = std::time::Instant::now();
    while g.reading_patch() && t0.elapsed().as_secs() < 120 {
        std::thread::sleep(std::time::Duration::from_millis(50));
        g.update(0.0);
    }
    g.update(0.5);
    assert!(g.render_camera(&prefs()));
    let fix = *g.orbiter_fix().unwrap();
    let flown = (fix.pos - fix0.pos).norm();
    assert!(flown > 50.0, "LMO flew {:.0} km in 20 s", flown);
    let fp = g.orbit_aim().expect("the middle of the picture is on the ground").2;
    // the place is where it was on the map; its height may be that of finer data that came since (`target_dir`)
    let (Target::Ground { lon, lat, .. }, Target::Ground { lon: lon2, lat: lat2, .. }) = (g.under_cross().unwrap(), t) else { panic!("not the ground") };
    let off = dist_bearing(lon, lat, lon2, lat2).0;
    eprintln!("LMO flew {:.0} km: the cross is {:.2} m from the place (a pixel {:.1} m)", flown, off, fp);
    assert!(off < 0.05 * fp, "{:.1} m from the place, a pixel is {:.0} m", off, fp);
    let turned = {
        let f = g.cam.frame().0;
        f.cross(fwd0).norm().atan2(f.dot(fwd0)) / DEG
    };
    assert!(turned > 3.0, "the camera turned {:.1} degrees to stay on the place", turned);

    let mut prefs = prefs();
    let mut zoom = crate::entry::open(crate::entry::Target::Aim, &g, &prefs).unwrap();
    zoom.set_focus(2);
    zoom.text("0.2");
    g.update(1.0);
    let direction = (g.cam.az, g.cam.el, g.cam.roll);
    crate::entry::apply(&zoom, &mut g, &mut prefs).unwrap();
    assert_eq!((g.cam.az, g.cam.el, g.cam.roll), direction);
    assert_eq!(g.cam.fov, 0.2);
    g.update(1.0);
    assert_eq!(g.following(), Some(t));
    assert!(off_target(&g, t) < 1e-6);
}

#[test]
fn a_point_among_the_stars_turns_with_the_sky_and_a_body_near_the_cross_is_taken_by_its_name() {
    let Some(mut g) = gale_game(night()) else { return };
    (g.cam.az, g.cam.el, g.cam.fov) = (100.0, 40.0, 2.0);
    assert!(g.render_camera(&prefs()));
    let (t, moved) = lock(&mut g);
    let Target::Stars(icrf) = t else { panic!("{:?} is not a point among the stars", t) };
    assert!(moved < 0.5, "the point locked is the one under the cross: the camera moved {:.2} pixels", moved);
    assert!((icrf.norm() - 1.0).abs() < 1e-12);
    // the named star nearest the cross, and how far it is from the middle of the picture
    let near = |g: &Game| {
        let f = g.cam.frame().0;
        g.sky_bodies().into_iter().map(|b| (f.cross(b.dir).norm().atan2(f.dot(b.dir)), b.name)).min_by(|a, b| a.0.total_cmp(&b.0)).unwrap()
    };
    let (a0, star) = near(&g);
    let start = (g.cam.az, g.cam.el);
    for _ in 0..60 {
        g.update(10.0);
    }
    assert_eq!(g.following(), Some(t));
    let (a1, star1) = near(&g);
    assert_eq!(star1, star);
    assert!((a1 - a0).abs() < 1e-6, "the stars stay where they were in the picture: {} then {} radians from {}", a0, a1, star);
    let turned = crate::autocam::angle_between(start.0, start.1, g.cam.az, g.cam.el);
    assert!(turned > 1.0, "the sky turned the camera by {:.2} degrees in ten minutes", turned);
    assert_eq!(g.under_cross(), Ok(t), "the same picture still shows the same part of the sky");

    // a body a few pixels from the cross is taken by its name; far from it, the stars are
    assert!(g.point_at_body(1).is_some());
    let name = g.tracking().unwrap();
    g.stop_tracking();
    g.cam.fov = 1.0;
    g.cam.steer(0.5 * PICK_PX * g.cam.fov / crate::gfx::W as f64, 0.0);
    assert!(g.render_camera(&prefs()));
    assert_eq!(g.lock_target(), Ok(Target::Body(name)), "{} is a few pixels from the cross", name);
    assert_eq!(g.tracking(), Some(name));
    g.stop_tracking();
    g.cam.steer(6.0 * PICK_PX * g.cam.fov / crate::gfx::W as f64, 0.0);
    assert!(g.render_camera(&prefs()));
    assert!(matches!(g.lock_target(), Ok(Target::Stars(_))), "{} is far from the cross", name);
}

#[test]
fn each_vehicle_has_its_own_target_unless_the_views_are_shared_and_shift_u_looks_straight_down() {
    let Some(mut g) = gale_game(morning()) else { return };
    // Shift+U: as far down as the rover's mast turns, an orbiter's nadir; U straight up
    press(&mut g, 'u', Mods::SHIFT);
    assert_eq!(g.cam.el, CameraView::EL_MIN);
    press(&mut g, 'u', Mods::NONE);
    assert_eq!(g.cam.el, CameraView::EL_MAX);
    (g.cam.az, g.cam.el, g.cam.fov) = (g.sim.view_pose().heading as f64, -8.0, 10.0);
    assert!(g.render_camera(&prefs()));
    let t = g.lock_target().unwrap();
    // apart (the default): an orbiter has no target of the rover's, and F says how to get one
    assert!(!g.shared_views);
    for n in crate::orbiter::ORBITERS {
        g.look_through(n);
        assert_eq!((g.target(), g.following()), (None, None), "{:?} has its own target, none yet", n);
        press(&mut g, 'f', Mods::NONE);
        assert!(g.toast_text().is_some_and(|s| s.contains("no target")), "{:?}", g.toast_text());
    }
    g.look_through(Node::Rover);
    g.update(0.5);
    assert_eq!(g.following(), Some(t), "the rover still follows its own");
    assert!(off_target(&g, t) < 1e-6);
    // shared: the orbiters follow the place the rover locked, each with its own camera
    let mut p = prefs();
    g.share_views(true, &mut p);
    for n in crate::orbiter::ORBITERS {
        g.look_through(n);
        g.cam.steer(30.0, 20.0);
        press(&mut g, 'u', Mods::SHIFT);
        assert_eq!((g.cam.el, g.cam.roll), (-90.0, 0.0), "{:?} looks straight down", n);
        g.update(0.5);
        assert_eq!(g.following(), Some(t), "{:?} follows the place the rover locked", n);
        assert!(off_target(&g, t) < 1e-6, "{:?} looks at it", n);
    }
    g.look_through(Node::Rover);
    g.update(0.5);
    assert!(off_target(&g, t) < 1e-6, "and so does the rover again");
}

#[test]
fn every_vehicle_keeps_its_own_body_map_rows_charts_units_and_auto_camera_and_the_shared_views_carry_all_but_the_camera() {
    use crate::mapview::{Layer, DEFAULT_EXTENT_KM};
    use crate::units::Quantity;
    let Some(mut g) = gale_game(night()) else { return };
    let mut p = prefs();
    // the rover: K follows a body; the map is zoomed on a place in another layer; rows, a chart, its scale and a unit
    assert!(g.render_camera(&p));
    press(&mut g, 'k', Mods::NONE);
    let rover_body = g.tracking().expect("K follows a body");
    (g.map.layer, g.map.extent_km, g.map.centre) = (Layer::Elevation, 3.0, Some((137.3, -4.7)));
    (g.chart.sel, g.chart.window, g.sens_sel, g.obj_sel, g.cam.fov) = (4, 2, 3, 1, 33.0);
    p.units.cycle(Quantity::Pressure);
    p.chart_log = 1 << 4;
    let rover_units = p.units.label(Quantity::Pressure);
    let to = |g: &mut Game, p: &mut Prefs, n: Node| {
        let from = g.vehicle;
        g.look_through(n);
        g.carry_prefs(from, p);
        assert_eq!(g.vehicle, n);
    };
    // LMO starts with nothing of it but the units, which are the operator's until changed here
    to(&mut g, &mut p, Node::Lmo);
    assert_eq!((g.target(), g.following(), g.cam.body), (None, None, ""));
    assert_eq!((g.map.layer, g.map.extent_km, g.map.centre), (Layer::Colour, DEFAULT_EXTENT_KM, None));
    assert_eq!((g.chart.sel, g.chart.window, g.sens_sel, g.obj_sel, g.cam.fov), (0, 0, 0, 0, CameraView::ORBIT_FOV));
    assert_eq!((p.units.label(Quantity::Pressure), p.chart_log), (rover_units, 1 << 4));
    assert!(g.render_camera(&p));
    for _ in 0..12 {
        press(&mut g, 'k', Mods::NONE);
        if g.tracking().is_some_and(|b| b != rover_body) {
            break;
        }
    }
    let lmo_body = g.tracking().expect("K follows a body");
    assert_ne!(lmo_body, rover_body);
    (g.map.extent_km, g.chart.sel, g.cam.fov) = (0.0, 2, 0.5);
    p.units.cycle(Quantity::Pressure);
    p.chart_log = 0;
    let lmo_units = p.units.label(Quantity::Pressure);
    assert_ne!(lmo_units, rover_units);
    // MPO: its auto camera
    to(&mut g, &mut p, Node::Mpo);
    assert_eq!(g.target(), None);
    assert!(!g.auto.on);
    press(&mut g, 'a', Mods::NONE);
    assert!(g.auto.on);
    // each one back: its own again
    to(&mut g, &mut p, Node::Rover);
    assert!(!g.auto.on, "the auto camera is MPO's");
    assert_eq!((g.tracking(), g.cam.body), (Some(rover_body), rover_body));
    assert_eq!((g.map.layer, g.map.extent_km, g.map.centre), (Layer::Elevation, 3.0, Some((137.3, -4.7))));
    assert_eq!((g.chart.sel, g.chart.window, g.sens_sel, g.obj_sel, g.cam.fov), (4, 2, 3, 1, 33.0));
    assert_eq!((p.units.label(Quantity::Pressure), p.chart_log), (rover_units, 1 << 4));
    to(&mut g, &mut p, Node::Lmo);
    assert_eq!(g.tracking(), Some(lmo_body));
    assert_eq!((g.map.layer, g.map.extent_km, g.chart.sel, g.cam.fov), (Layer::Colour, 0.0, 2, 0.5));
    assert_eq!((p.units.label(Quantity::Pressure), p.chart_log), (lmo_units, 0));
    to(&mut g, &mut p, Node::Mpo);
    assert!(g.auto.on, "MPO's auto camera runs again");
    assert_eq!((g.target(), g.map.extent_km), (None, DEFAULT_EXTENT_KM));
    press(&mut g, 'a', Mods::NONE);
    // shared from LMO: its body, map, charts and units go along, every camera stays its own
    to(&mut g, &mut p, Node::Lmo);
    g.share_views(true, &mut p);
    for n in [Node::Rover, Node::Mpo, Node::Lmo, Node::Rover] {
        to(&mut g, &mut p, n);
        assert_eq!((g.tracking(), g.cam.body), (Some(lmo_body), lmo_body), "{:?}", n);
        assert_eq!((g.map.layer, g.map.extent_km, g.chart.sel), (Layer::Colour, 0.0, 2), "{:?}", n);
        assert_eq!((p.units.label(Quantity::Pressure), p.chart_log), (lmo_units, 0), "{:?}", n);
    }
    assert_eq!(g.cam.fov, 33.0, "the rover's own camera");
    // a change while shared goes along too
    (g.map.layer, g.chart.sel) = (Layer::Slope, 6);
    to(&mut g, &mut p, Node::Mpo);
    assert_eq!((g.map.layer, g.chart.sel, g.cam.fov), (Layer::Slope, 6, CameraView::ORBIT_FOV));
    // apart again: each gets back its own, the one on show at once
    g.share_views(false, &mut p);
    assert_eq!((g.target(), g.map.layer, g.map.extent_km, g.chart.sel), (None, Layer::Colour, DEFAULT_EXTENT_KM, 0));
    to(&mut g, &mut p, Node::Rover);
    assert_eq!((g.tracking(), g.cam.body, g.map.layer, g.map.extent_km, g.chart.sel), (Some(rover_body), rover_body, Layer::Elevation, 3.0, 4));
    assert_eq!((p.units.label(Quantity::Pressure), p.chart_log), (rover_units, 1 << 4));
    to(&mut g, &mut p, Node::Lmo);
    assert_eq!((g.tracking(), g.map.extent_km, g.chart.sel, g.cam.fov), (Some(lmo_body), 0.0, 2, 0.5));
}

#[test]
fn an_orbiters_auto_camera_looks_round_the_limb_down_at_the_ground_and_up_at_the_sky_without_fetching_close_imagery() {
    let Some(mut g) = gale_game(morning()) else { return };
    if !overview_ready(&g) {
        return;
    }
    let prefs = Prefs { quality: 1, ..Prefs::default() };
    g.look_through(Node::Lmo);
    // it starts looking at the horizon of the orbiter, its picture turned by a hand
    (g.cam.el, g.cam.roll) = (0.0, 30.0);
    assert!(g.render_camera(&prefs));
    press(&mut g, 'a', Mods::NONE);
    assert!(g.auto.on, "A switches the auto camera on, on an orbiter too");
    let limb = -(crate::astro::MARS_A / 1000.0 / g.orbiter_fix().unwrap().pos.norm()).acos() / DEG;
    let asked: Vec<TileId> = g.prefetch.keys().copied().collect();
    let (mut lo, mut hi, mut finest) = (90.0f64, -90.0f64, f64::INFINITY);
    let mut scenes = std::collections::BTreeSet::new();
    for k in 0..1200 {
        g.update(0.5);
        assert!(g.cam.el >= -90.0 && g.cam.el <= 90.0 && g.cam.az.is_finite() && g.cam.fov >= CameraView::FOV_MIN);
        (lo, hi) = (lo.min(g.cam.el), hi.max(g.cam.el));
        scenes.insert(g.auto.status().split_whitespace().next().unwrap_or("").to_string());
        if k % 6 == 0 {
            assert!(g.render_camera(&prefs));
            if let Some((lon, lat, fp)) = g.orbit_aim() {
                finest = finest.min(fp);
                // a look goes closer than the global maps give only at a place whose 5 m imagery is on this computer
                assert!(fp >= crate::orbview::GEN_FP_M || TileId::containing(lon, lat).is_some_and(|t| g.assets.geo.ctx.is_ready(t)), "a pixel of {:.0} m at {:.3} {:.3}, where no 5 m imagery is ({})", fp, lon, lat, g.auto.status());
            }
        }
    }
    eprintln!("LMO auto camera, 600 s: elevation {:.1} to {:.1} (limb {:.1}), finest ground pixel {:.0} m, scenes {:?}", lo, hi, limb, finest, scenes);
    assert!(lo < limb - 20.0, "it looked down at the ground below the limb: lowest {:.1}", lo);
    assert!(hi > limb + 10.0, "and up past the limb: highest {:.1}", hi);
    assert!(scenes.len() >= 3, "{:?}", scenes);
    assert_eq!(g.cam.roll, 0.0, "the picture came upright");
    assert!(g.prefetch.keys().all(|t| asked.contains(t)), "its own looks never asked for the 5 m imagery: {:?}", g.downloads());
}

/// What the auto camera of each orbiter has to show, on the real data: the sky that Mars does not hide, the places and the
/// machines under it (framed with the pixels of the global maps, and down to the 5 m imagery where the tile is on this
/// computer: offline nothing else is gone closer to), and the planet itself.
#[test]
fn the_programme_of_an_orbiter_lists_the_sky_and_the_places_under_it_down_to_the_5_m_imagery_that_is_here() {
    use super::programme::Anchor;
    use crate::astro::{enu, surface_radius};
    let Some(mut g) = gale_game(morning()) else { return };
    if !overview_ready(&g) {
        return;
    }
    let prefs = Prefs { quality: 1, ..Prefs::default() };
    let ctx = g.assets.geo.ctx.clone();
    assert!(ctx.is_offline(), "the game of the tests downloads nothing");
    for node in crate::orbiter::ORBITERS {
        g.look_through(node);
        assert!(g.render_camera(&prefs));
        let t0 = std::time::Instant::now();
        g.settle_programme();
        let (sur, anchors) = g.orbit_show().expect("the orbiter has drawn its picture");
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        let fix = *g.orbiter_fix().unwrap();
        let ground: Vec<&str> = sur.interests.iter().filter(|i| !i.sky).map(|i| i.name.as_str()).collect();
        eprintln!("{:?}, {:.0} km up: {} things to show ({} of the sky), listed in {:.1} ms; not of the sky: {:?}", node, fix.alt_m / 1000.0, sur.interests.len(), sur.interests.len() - ground.len(), ms, ground);
        assert_eq!((anchors.len(), sur.vantage), (sur.interests.len(), if node == Node::Lmo { 1 } else { 2 }));
        let mut names: Vec<&str> = sur.interests.iter().map(|i| i.name.as_str()).collect();
        names.sort();
        names.dedup();
        assert_eq!(names.len(), sur.interests.len(), "a name stands for one thing");
        // the sky: every body that K goes through from here, once; the planet itself is always there
        let k = g.sky_bodies();
        assert_eq!(sur.interests.iter().filter(|i| i.sky).count(), k.len());
        assert!(k.iter().all(|b| sur.interests.iter().any(|i| i.sky && i.name == b.name)));
        assert!(ground.contains(&"the ground below") && ground.contains(&"the limb ahead"), "{:?}", ground);
        // another vehicle is framed by its 2 m
        for c in sur.interests.iter().filter(|i| [crate::sky::ROVER_NAME, crate::sky::RELAY_NAME, crate::sky::RELAY2_NAME].contains(&i.name.as_str())) {
            assert!(c.fov < 0.01 && c.left_s >= 0.0, "{:?}", c);
        }
        for quality in [1, 4, 9] {
            let prefs = Prefs { quality, ..Prefs::default() };
            g.track_direction(&prefs);
            let w = g.resolution(&prefs).0;
            let (sur, anchors) = g.orbit_show().unwrap();
            assert!(sur.ground_fov.0 <= sur.ground_fov.1 && sur.ground_fov.1 <= 70.0);
            // the places: each sees the orbiter 10 degrees up at the least, is framed with the pixels of the global maps and goes
            // down to 5 m pixels where its tile is here - and only there
            let mut places = 0;
            for (i, at) in sur.interests.iter().zip(&anchors) {
                let Anchor::Ground { lon, lat, h_m } = *at else { continue };
                let q = enu(lon, lat).u * ((surface_radius(lat) + h_m) / 1000.0);
                let range = (q - fix.pos).norm() * 1000.0;
                assert!((fix.pos - q).unit().dot(q.unit()) > 0.17, "{} does not see {:?} well", i.name, node);
                if !crate::setup::PRESETS.iter().any(|p| p.name == i.name) && !g.sim.catalog.items.iter().any(|o| o.name == i.name) {
                    continue;
                }
                places += 1;
                let ready = TileId::containing(lon, lat).is_some_and(|t| ctx.is_ready(t));
                let pixel = |fov: f64| 2.0 * (fov * DEG * 0.5).tan() * range / w as f64;
                assert!((pixel(i.fov) / 130.0 - 1.0).abs() < 0.01 || i.fov == 60.0, "{}: its frame has pixels of {:.0} m", i.name, pixel(i.fov));
                assert!(!i.coming, "{}: nothing is on its way offline", i.name);
                if ready {
                    assert!((pixel(i.deep) / crate::ctx::PIXEL_M - 1.0).abs() < 0.01 || i.deep == CameraView::FOV_MIN, "{}: its finest has pixels of {:.2} m", i.name, pixel(i.deep));
                } else {
                    assert_eq!(i.deep, 0.0, "{}: no 5 m imagery of it is here", i.name);
                }
            }
            eprintln!("{:?}: {} places and machines under it", node, places);
            if node == Node::Mpo {
                assert!(places >= 3, "the high orbiter sees a good part of the planet: {:?}", ground);
            }
        }
    }
}
