//! The sky through the running game: a body that K turned the camera to is followed while the sky turns, a camera that
//! magnifies the sky is drawn from the sky of its own moment, and the bodies that the magnification turns into discs show
//! their faces in the light of each camera. The real data of Gale stands in for the planet; a test without the data (the
//! tile of Gale, the ephemeris, the maps of the bodies) prints `SKIP` and does not count.

use super::tests::{gale_game, overview_ready};
use super::*;
use crate::autocam::angle_between;
use crate::bodies::{Band, Body};
use crate::env::Surface;
use crate::sky::{CRAFT_RADIUS_M, RELAY2_NAME, ROVER_NAME};

const LON: f64 = 137.4417;
const LAT: f64 = -4.5895;

/// The Earth is 13 to 16 degrees up in the east before dawn at Gale and the Sun is 18 degrees below the horizon.
fn earth_before_dawn() -> f64 {
    crate::clock::unix_from_ymdhms(2021, 3, 10, 19, 0, 0.0)
}

/// Jupiter and Saturn are 37 and 44 degrees up in the west on a night of 2020 and the Sun is 34 degrees below the horizon.
fn giants_at_night() -> f64 {
    crate::clock::unix_from_ymdhms(2020, 10, 15, 13, 0, 0.0)
}

fn prefs() -> Prefs {
    Prefs { quality: 3, ..Prefs::default() }
}

/// K until the camera points at `name`; false when the body is not in the sky.
fn point_at(g: &mut Game, name: &str) -> bool {
    for _ in 0..40 {
        match g.point_at_body(1) {
            Some((n, ..)) if n == name => return true,
            Some(_) => {}
            None => return false,
        }
    }
    false
}

/// A game at Gale whose camera sees the sky of the moment `view` (UTC seconds): the operator sees the rover, and the sky it
/// has, one light time ago.
fn game_viewing(view: f64) -> Option<Game> {
    let probe = gale_game(view)?;
    let late = view - probe.sim.view_time();
    if late.abs() < 1.0 {
        return Some(probe);
    }
    drop(probe);
    gale_game(view + late)
}

/// Where a sky made for this very moment puts a body (azimuth and elevation, degrees), for a rover that stands where it is.
fn truth(g: &Game, name: &str) -> Option<(f64, f64)> {
    let pose = g.sim.view_pose();
    let (x, y) = g.terrain.gen.world.to_xy(pose.lon, pose.lat);
    let ground = g.terrain.sample(x, y);
    let site = Site { lon: pose.lon, lat: pose.lat, alt_m: ground.h as f64 };
    let grid = g.terrain.gen.world.convergence(x, y);
    let surf = world::surface_of(ground.albedo, ground.ti);
    let c = world::conditions(&g.assets.astro, &g.sim.chaos, site, grid, g.sim.view_time(), &surf)?;
    // a moon of Mars that is dark in the shadow of Mars is where it is as well
    let dir = c.model.bodies(&[]).into_iter().find(|b| b.name == name).map(|b| b.dir).or_else(|| c.model.moon_in_shadow(name))?;
    let (az, el) = az_el(dir);
    Some((wrap360(az / DEG), el / DEG))
}

#[test]
fn a_body_that_k_turned_to_stays_in_the_middle_of_a_telescope_while_the_sky_turns() {
    let Some(mut g) = gale_game(earth_before_dawn()) else { return };
    g.cam.fov = 0.01;
    assert!(g.render_camera(&prefs()));
    assert!(point_at(&mut g, "Earth"), "the Earth is up");
    assert_eq!(g.tracking(), Some("Earth"));
    let (start, clock0, pose0) = ((g.cam.az, g.cam.el), g.sim.view_time(), g.sim.view_pose());

    // five minutes at the pace of the game: the aim never leaves the Earth by more than 5 % of a view of 0.01 degrees
    let mut worst = 0.0f64;
    for _ in 0..300 {
        g.update(1.0);
        let (az, el) = truth(&g, "Earth").expect("the Earth is still up");
        worst = worst.max(angle_between(g.cam.az, g.cam.el, az, el));
    }
    assert!(worst < 0.0005, "the camera was {:.5} degrees off the Earth at worst", worst);
    assert_eq!(g.tracking(), Some("Earth"));
    // the sky did turn in the meantime (about 0.004 degrees a second), and the game's clocks and the rover went on as usual
    let turned = angle_between(start.0, start.1, g.cam.az, g.cam.el);
    assert!(turned > 1.0 && turned < 1.5, "the aim turned by {:.3} degrees", turned);
    assert!((g.sim.view_time() - clock0 - 300.0).abs() < 0.1, "{}", g.sim.view_time() - clock0);
    let pose = g.sim.view_pose();
    assert_eq!((pose.lon, pose.lat), (pose0.lon, pose0.lat), "the rover stood still");

    // a picture of a telescope is drawn again when the sky has moved a pixel or two; a zoom does not end the following
    g.dirty = false;
    g.update(0.5);
    assert!(g.dirty, "0.002 degrees are 130 pixels of a view of 0.01 degrees");
    g.cam.zoom(4.0);
    g.update(1.0);
    assert_eq!(g.tracking(), Some("Earth"));
    let (az, el) = truth(&g, "Earth").unwrap();
    assert!(angle_between(g.cam.az, g.cam.el, az, el) < 0.0005);

    // a paused game stands still, and goes on from where the sky is when it is let go
    g.paused = true;
    let held = (g.cam.az, g.cam.el);
    g.update(30.0);
    assert_eq!((g.cam.az, g.cam.el), held);
    assert_eq!(g.tracking(), Some("Earth"));
    g.paused = false;
    g.update(1.0);
    assert_ne!((g.cam.az, g.cam.el), held);

    // a hand on the camera ends the following, and nothing takes the camera from the hand again
    g.cam.turn(0.0004, 0.0);
    assert_eq!(g.tracking(), None, "a camera that is not where the following put it is in a hand");
    let kept = (g.cam.az, g.cam.el);
    g.update(1.0);
    assert_eq!((g.cam.az, g.cam.el), kept);
    assert_eq!(g.tracking(), None);
    let (az, el) = truth(&g, "Earth").unwrap();
    for _ in 0..60 {
        g.update(1.0);
    }
    let (az2, el2) = truth(&g, "Earth").unwrap();
    assert!(angle_between(az, el, az2, el2) > 0.2, "and the Earth leaves the picture of a telescope in a minute");

    // K to the next body follows that one; the auto camera, which was looking round by itself, leaves the camera to the sky
    g.auto.set_on(true);
    g.update(1.0);
    assert!(g.point_at_body(1).is_some());
    let name = g.tracking().expect("the next body is followed");
    assert_ne!(name, "Earth");
    let before = (g.cam.az, g.cam.el);
    g.update(5.0);
    assert_eq!(g.tracking(), Some(name));
    assert!(angle_between(before.0, before.1, g.cam.az, g.cam.el) < 0.1, "only the sky moved the camera: {:?} -> {:?} ({}), fov {}, auto {}", before, (g.cam.az, g.cam.el), name, g.cam.fov, g.auto.status());
    g.stop_tracking();
    assert_eq!(g.tracking(), None);
}

#[test]
fn a_body_that_sets_is_let_go_with_a_word_and_the_camera_stays_where_it_is() {
    let Some(astro) = crate::sim::tests::astro() else { return };
    let site = Site { lon: LON, lat: LAT, alt_m: 0.0 };
    let up = |t: f64| world::conditions(&astro, &Chaos::deterministic(), site, 0.0, t, &Surface::default()).is_some_and(|c| c.model.bodies(&[]).iter().any(|b| b.name == "Earth"));
    // the minute of the afternoon of 2021-03-10 in which the Earth goes below the horizon, to a second
    let t0 = crate::clock::unix_from_ymdhms(2021, 3, 10, 4, 0, 0.0);
    let Some(minute) = (0..300).map(|k| t0 + 60.0 * k as f64).find(|&t| up(t) && !up(t + 60.0)) else {
        eprintln!("SKIP: the Earth does not set in the five hours after 04:00 UTC on 2021-03-10");
        return;
    };
    let (mut lo, mut hi) = (minute, minute + 60.0);
    for _ in 0..8 {
        let mid = 0.5 * (lo + hi);
        if up(mid) {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    let Some(mut g) = game_viewing(lo - 100.0) else { return };
    g.cam.fov = 0.5;
    assert!(g.render_camera(&prefs()));
    assert!(point_at(&mut g, "Earth"), "the Earth is up a minute and a half before it sets");
    let mut ended = None;
    for k in 0..200 {
        g.update(1.0);
        if g.tracking().is_none() {
            ended = Some(k);
            break;
        }
    }
    let k = ended.expect("the Earth set and the following ended");
    assert!((95..=105).contains(&k), "the following ended after {} s: the Earth sets after 100", k);
    assert!(g.toast_text().is_some_and(|t| t.contains("Earth has set")), "{:?}", g.toast_text());
    assert!(!g.sky_bodies().iter().any(|b| b.name == "Earth"));
    let (az, el) = (g.cam.az, g.cam.el);
    assert!(el.abs() < 1.0, "the camera stayed at the horizon where the Earth set: {}", el);
    g.update(30.0);
    assert_eq!((g.cam.az, g.cam.el), (az, el), "nothing moves the camera after it");
}

#[test]
fn a_telescope_is_drawn_from_the_sky_of_its_own_moment_and_a_wide_view_from_the_one_made_five_seconds_ago() {
    let Some(mut g) = gale_game(earth_before_dawn()) else { return };
    g.cam.fov = 70.0;
    assert!(g.render_camera(&prefs()));
    let (made, sky_t) = g.cond.as_ref().map(|c| (c.t, c.sky_t)).unwrap();
    assert_eq!(made, sky_t, "a new sky is made for its own moment");
    g.update(3.0);
    assert!(g.render_camera(&prefs()));
    assert_eq!(g.cond.as_ref().map(|c| (c.t, c.sky_t)), Some((made, sky_t)), "a wide picture does with the sky made three seconds ago");

    g.cam.fov = 0.01;
    assert!(g.render_camera(&prefs()));
    let tv = g.sim.view_time();
    let c = g.cond.as_ref().unwrap();
    assert_eq!(c.t, made, "the air is the one made before");
    assert!((c.sky_t - tv).abs() < 1e-9 && tv - made > 2.9, "the bodies of a telescope are placed for the moment of the picture");
    // and so are the names that the picture carries: those of a sky made for this moment
    let shot = g.sky_shot.clone().unwrap();
    assert!(shot.bodies.iter().any(|b| b.name == "Earth"));
    for b in &shot.bodies {
        if let Some((az, el)) = truth(&g, b.name) {
            let (baz, bel) = az_el(b.dir);
            assert!(angle_between(az, el, wrap360(baz / DEG), bel / DEG) < 1e-6, "{}", b.name);
        }
    }
}

/// Waits (at most two minutes) until the maps of a body are read; false (and a line that says so) when there are none.
fn maps_of(g: &Game, body: Body, bands: &[Band]) -> bool {
    if bands.iter().any(|b| g.assets.bodies.meta(body, *b).is_none()) {
        eprintln!("SKIP: no maps of {} on this computer (tools/make_bodies.py)", body.name());
        return false;
    }
    let t0 = std::time::Instant::now();
    while bands.iter().any(|b| g.assets.bodies.map(body, *b).is_none()) {
        if t0.elapsed().as_secs() > 120 {
            panic!("the maps of {} were not read in two minutes", body.name());
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
    true
}

/// What a picture shows of a body in the dark: the pixels that are not the black of the sky, their extent, brightness and spread.
struct Disc {
    lit: usize,
    width: usize,
    height: usize,
    mean: f64,
    spread: f64,
    red: f64,
    lum: Vec<f64>,
}

fn disc(img: &Image) -> Disc {
    let lum: Vec<f64> = img.rgb.chunks_exact(3).map(|p| 0.2126 * p[0] as f64 + 0.7152 * p[1] as f64 + 0.0722 * p[2] as f64).collect();
    let (mut lit, mut sum, mut sum2, mut red) = (0usize, 0.0, 0.0, 0.0);
    let (mut x0, mut x1, mut y0, mut y1) = (usize::MAX, 0, usize::MAX, 0);
    for (i, l) in lum.iter().enumerate() {
        if *l > 12.0 {
            let (x, y) = (i % img.w, i / img.w);
            (x0, x1, y0, y1) = (x0.min(x), x1.max(x), y0.min(y), y1.max(y));
            lit += 1;
            sum += l;
            sum2 += l * l;
            red += img.rgb[i * 3] as f64;
        }
    }
    let n = lit.max(1) as f64;
    Disc { lit, width: if lit > 0 { x1 - x0 + 1 } else { 0 }, height: if lit > 0 { y1 - y0 + 1 } else { 0 }, mean: sum / n, spread: (sum2 / n - (sum / n).powi(2)).max(0.0).sqrt(), red: red / n, lum }
}

/// The mean difference of the brightness of two pictures where both show something.
fn difference(a: &Disc, b: &Disc) -> f64 {
    let both: Vec<f64> = a.lum.iter().zip(&b.lum).filter(|(x, y)| **x > 12.0 && **y > 12.0).map(|(x, y)| (x - y).abs()).collect();
    both.iter().sum::<f64>() / both.len().max(1) as f64
}

#[test]
fn the_earth_at_the_highest_magnification_has_a_face_in_each_camera() {
    let Some(mut g) = gale_game(earth_before_dawn()) else { return };
    if !maps_of(&g, Body::Earth, &[Band::Vis, Band::Nir, Band::Uv, Band::TDay, Band::TNight]) {
        return;
    }
    g.cam.fov = 0.01;
    assert!(g.render_camera(&prefs()));
    assert!(point_at(&mut g, "Earth"));
    let radius = {
        let cc = g.cond.as_ref().unwrap();
        let globe = cc.cond.model.globes.iter().find(|x| x.body == Body::Earth).unwrap();
        globe.px_radius(&crate::sky::Projector::new(g.cam.az * DEG, g.cam.el * DEG, g.cam.fov * DEG, RESOLUTIONS[2].0, RESOLUTIONS[2].1))
    };
    assert!((60.0..140.0).contains(&radius), "the Earth is a disc of {:.0} pixels across at 0.01 degrees", 2.0 * radius);

    let mut shots = Vec::new();
    for mode in [CamMode::Visible, CamMode::Nir, CamMode::Uv, CamMode::Thermal] {
        g.cam.mode = mode;
        assert!(g.render_camera(&prefs()));
        let d = disc(g.picture.as_ref().unwrap());
        eprintln!("{:12} lit {:6} px, {} x {} px, mean {:.0}, spread {:.0}, red {:.0}", mode.label(), d.lit, d.width, d.height, d.mean, d.spread, d.red);
        shots.push((mode, d));
    }
    for (mode, d) in &shots {
        assert!(d.lit as f64 > 0.25 * std::f64::consts::PI * radius * radius, "{}: {} lit pixels for a disc of radius {:.0}", mode.label(), d.lit, radius);
        assert!(d.spread > 15.0, "{}: the disc is a plain colour (spread {:.1})", mode.label(), d.spread);
        assert!(d.width as f64 <= 2.0 * radius + 3.0 && d.height as f64 <= 2.0 * radius + 3.0, "{}: {} x {} px", mode.label(), d.width, d.height);
    }
    // the thermal camera sees the whole disc (the night side too, as temperatures), a camera of light only what the Sun lights
    let (thermal, visible) = (&shots[3].1, &shots[0].1);
    assert!(thermal.width as f64 > 1.9 * radius && thermal.height as f64 > 1.9 * radius, "{} x {} px", thermal.width, thermal.height);
    assert!(thermal.lit as f64 > 1.2 * visible.lit as f64, "{} against {}", thermal.lit, visible.lit);
    assert!(thermal.red > 150.0, "warm is red and yellow in the colours of the thermal camera: {:.0}", thermal.red);
    // each band has its own picture of the same disc: the oceans are dark in the near infrared, the ultraviolet is a haze
    for (a, b) in [(0, 1), (0, 2), (1, 2)] {
        let diff = difference(&shots[a].1, &shots[b].1);
        eprintln!("{} against {}: {:.1}", shots[a].0.label(), shots[b].0.label(), diff);
        assert!(diff > 4.0, "{} and {} show the same: {:.1}", shots[a].0.label(), shots[b].0.label(), diff);
    }
}

#[test]
fn jupiter_has_its_bands_and_saturn_its_rings_at_the_highest_magnification() {
    let Some(mut g) = gale_game(giants_at_night()) else { return };
    if !maps_of(&g, Body::Jupiter, &[Band::Vis, Band::Uv]) || !maps_of(&g, Body::Saturn, &[Band::Vis]) {
        return;
    }
    g.cam.fov = 0.02;
    assert!(g.render_camera(&prefs()));
    let size = |g: &Game, body: Body| {
        let cc = g.cond.as_ref().unwrap();
        let globe = cc.cond.model.globes.iter().find(|x| x.body == body).unwrap();
        globe.px_radius(&crate::sky::Projector::new(g.cam.az * DEG, g.cam.el * DEG, g.cam.fov * DEG, RESOLUTIONS[2].0, RESOLUTIONS[2].1))
    };

    assert!(point_at(&mut g, "Jupiter"));
    let jupiter = size(&g, Body::Jupiter);
    assert!(g.render_camera(&prefs()));
    let vis = disc(g.picture.as_ref().unwrap());
    eprintln!("Jupiter: radius {:.0} px, lit {}, {} x {}, spread {:.1}", jupiter, vis.lit, vis.width, vis.height, vis.spread);
    assert!(vis.lit as f64 > 0.8 * std::f64::consts::PI * jupiter * jupiter, "a disc of radius {:.0} px: {} pixels", jupiter, vis.lit);
    assert!(vis.spread > 4.0, "the bands of the cloud tops give the disc more than a colour: {:.1}", vis.spread);
    g.cam.mode = CamMode::Uv;
    assert!(g.render_camera(&prefs()));
    let uv = disc(g.picture.as_ref().unwrap());
    assert!(uv.lit as f64 > 0.8 * std::f64::consts::PI * jupiter * jupiter && difference(&vis, &uv) > 4.0, "the ultraviolet picture is another one");
    g.cam.mode = CamMode::Visible;

    assert!(point_at(&mut g, "Saturn"));
    let saturn = size(&g, Body::Saturn);
    assert!(g.render_camera(&prefs()));
    let rings = disc(g.picture.as_ref().unwrap());
    eprintln!("Saturn: radius {:.0} px, lit {}, {} x {}, spread {:.1}", saturn, rings.lit, rings.width, rings.height, rings.spread);
    // the rings reach out to 2.3 times the radius of the planet: the lit part is far bigger than the disc of the planet
    assert!(rings.width.max(rings.height) as f64 > 3.0 * saturn, "{} x {} px for a planet of radius {:.0}", rings.width, rings.height, saturn);
    assert!(rings.lit as f64 > 1.3 * std::f64::consts::PI * saturn * saturn, "{} lit pixels: the planet alone has {:.0}", rings.lit, std::f64::consts::PI * saturn * saturn);
}

/// Phobos sets in the east of Gale (UTC): lit to 21:20, then dark in the shadow of Mars from 30 degrees up to the last minutes
/// before it sets, lit again, at about 22:15.
fn phobos_before_its_eclipse() -> f64 {
    crate::clock::unix_from_ymdhms(2026, 11, 12, 21, 15, 0.0)
}

#[test]
fn a_moon_that_goes_dark_in_the_shadow_of_mars_is_followed_through_it_and_is_lost_only_when_it_sets() {
    let Some(mut g) = game_viewing(phobos_before_its_eclipse()) else { return };
    g.cam.fov = 0.35;
    assert!(g.render_camera(&prefs()));
    assert!(point_at(&mut g, "Phobos"), "Phobos is up and lit");
    let (mut dark, mut worst, mut said, mut ended) = (None::<(f64, f64)>, 0.0f64, false, false);
    for k in 0..9000 {
        // the link is down at night (the Earth is never far from the Sun in the sky of Mars): a blackout would skip the clock in
        // strides that depend on the speed of the machine, and ends the half second that the game simulates per update
        g.sim.blackout = None;
        g.update(0.5);
        let Some(name) = g.tracking() else {
            ended = true;
            break;
        };
        assert_eq!(name, "Phobos");
        if g.sky_bodies().iter().all(|b| b.name != "Phobos") {
            if dark.is_none() {
                assert!(g.render_camera(&prefs()));
                assert_eq!(g.under_cross(), Ok(Target::Body("Phobos")));
            }
            let t = g.sim.view_time();
            dark = Some(dark.map_or((t, t), |(from, _)| (from, t)));
            said |= g.toast_text().is_some_and(|t| t.contains("shadow of Mars"));
        }
        // lit or dark, the camera is where Phobos is
        if k % 20 == 0 {
            let (az, el) = truth(&g, "Phobos").expect("a body that is followed is above the horizon");
            worst = worst.max(angle_between(g.cam.az, g.cam.el, az, el));
        }
    }
    assert!(ended, "Phobos sets within the hour");
    assert!(worst < 0.001, "the camera was {:.5} degrees off Phobos at worst", worst);
    let (from, to) = dark.expect("Phobos went dark in the shadow of Mars");
    assert!(to - from > 2900.0, "the camera followed Phobos through {:.0} s of the dark: 52 minutes of the eclipse are above the horizon", to - from);
    assert!(said, "the eclipse is said");
    assert!(truth(&g, "Phobos").is_none() && g.toast_text().is_some_and(|t| t.contains("has set")), "it ended when Phobos set: {:?}", g.toast_text());
}

#[test]
fn an_orbiter_follows_phobos_below_horizontal_until_mars_blocks_it() {
    let utc = |min, sec| crate::clock::unix_from_ymdhms(2026, 11, 12, 21, min, sec);
    let Some(mut g) = gale_game(utc(31, 30.0)) else { return };
    g.look_through(Node::Mpo);
    g.cam.fov = 0.1;
    assert!(point_at(&mut g, "Phobos"));
    let moon = Target::Body("Phobos");
    let (d, dark) = g.target_dir(moon).unwrap();
    assert!(d.z < 0.0 && !dark);
    for _ in 0..22 {
        g.update(1.0);
    }
    assert_eq!(g.tracking(), Some("Phobos"), "{:?}", g.toast_text());
    let (d, dark) = g.target_dir(moon).unwrap();
    assert!(d.z < 0.0 && dark);
    g.cam.mode = CamMode::Radar;
    g.cam.fov = CameraView::FOV_MIN;
    assert!(g.render_camera(&prefs()));
    g.stop_tracking();
    g.update(1.0);
    assert_eq!(g.lock_target(), Ok(moon));
    assert_eq!(g.picture_target(), Some(d));
    assert_eq!(g.tracking(), Some("Phobos"));
    g.refresh_orbit(utc(52, 0.0), 0.0);
    assert!(g.target_dir(moon).is_err());
    assert_eq!(g.under_cross(), Ok(moon), "the last picture still shows Phobos");
    g.look_through(Node::Lmo);
    g.refresh_orbit(utc(52, 0.0), 0.0);
    let (d, dark) = g.target_dir(moon).unwrap();
    assert!(d.z < 0.0 && dark);
}

/// What a picture at the highest magnification shows of the body in its middle (a disc of `radius` pixels): the share of the
/// disc (as far as the picture holds it) that shows something, and the mean and the spread of its brightness there.
#[derive(Debug)]
struct Face {
    radius: f64,
    shown: f64,
    spread: f64,
    mean: f64,
}

fn face(img: &Image, radius: f64) -> Face {
    let (cx, cy) = (img.w as f64 / 2.0, img.h as f64 / 2.0);
    let (mut n, mut lit, mut sum, mut sum2) = (0usize, 0usize, 0.0, 0.0);
    for (k, p) in img.rgb.chunks_exact(3).enumerate() {
        let (x, y) = ((k % img.w) as f64 + 0.5, (k / img.w) as f64 + 0.5);
        if (x - cx).hypot(y - cy) < 0.9 * radius {
            n += 1;
            let l = 0.2126 * p[0] as f64 + 0.7152 * p[1] as f64 + 0.0722 * p[2] as f64;
            if l > 12.0 {
                lit += 1;
                sum += l;
                sum2 += l * l;
            }
        }
    }
    let k = lit.max(1) as f64;
    Face { radius, shown: lit as f64 / n.max(1) as f64, spread: (sum2 / k - (sum / k).powi(2)).max(0.0).sqrt(), mean: sum / k }
}

/// The radius (pixels) of the disc of `name` in the picture of the camera as it is now, from the sky of the vehicle.
fn disc_radius(g: &Game, name: &str, w: usize) -> Option<f64> {
    let globes = if g.on_orbiter() { &g.orbit.sky.as_ref()?.model.globes } else { &g.cond.as_ref()?.cond.model.globes };
    let globe = globes.iter().find(|x| x.name == name)?;
    Some(globe.angular_radius() * (w as f64 / 2.0) / (g.cam.fov * DEG / 2.0).tan())
}

/// Every body that K turns to, from the rover and from both orbiters, by day, before dawn and at night, at the highest
/// magnification, in every camera: a lit disc is never blown out (the Sun included: the exposure takes it as it is, and by
/// day the sky that the air lays in front of a planet too), the Sun shows its granulation, a disc of a planet or a moon
/// shows a face to the thermal camera (the belts of the giants, the cloud tops of Venus), and the radar and the 3D views
/// see every disc that has a surface.
#[test]
fn every_body_at_the_highest_magnification_shows_a_face_in_every_camera_from_the_rover_and_both_orbiters() {
    let mut rows: Vec<(&str, Node, &str, CamMode, Face)> = Vec::new();
    for (when, t) in [("day", crate::clock::unix_from_ymdhms(2021, 3, 10, 6, 0, 0.0)), ("before dawn", earth_before_dawn()), ("night", giants_at_night())] {
        let Some(mut g) = gale_game(t) else { return };
        if !overview_ready(&g) {
            return;
        }
        for v in [Node::Rover, Node::Lmo, Node::Mpo] {
            g.look_through(v);
            g.cam.mode = CamMode::Visible;
            g.cam.fov = CameraView::FOV_MIN;
            assert!(g.render_camera(&prefs()));
            let mut seen = Vec::new();
            for _ in 0..60 {
                let Some((name, ..)) = g.point_at_body(1) else { break };
                if seen.contains(&name) {
                    break;
                }
                seen.push(name);
                let Some(body) = Body::ALL.into_iter().find(|b| b.name() == name) else { continue };
                let bands: Vec<Band> = Band::ALL.into_iter().filter(|b| g.assets.bodies.meta(body, *b).is_some()).collect();
                if !maps_of(&g, body, &bands) {
                    return;
                }
                for mode in CamMode::ALL {
                    g.cam.mode = mode;
                    g.follow_target();
                    assert!(g.render_camera(&prefs()));
                    let img = g.picture.as_ref().unwrap();
                    let Some(r) = disc_radius(&g, name, img.w) else { continue };
                    if r >= 8.0 {
                        rows.push((when, v, name, mode, face(img, r)));
                    }
                }
                g.cam.mode = CamMode::Visible;
            }
        }
    }
    let mut bad = Vec::new();
    for (when, v, name, mode, f) in &rows {
        let what = format!("{} {:?} {} {}: {:?}", when, v, name, mode.label(), f);
        let giant = ["Jupiter", "Saturn", "Uranus", "Neptune"].contains(name);
        let light = [CamMode::Visible, CamMode::LowLight, CamMode::Nir, CamMode::Uv, CamMode::Multispectrum].contains(mode);
        if light && f.shown > 0.5 && f.mean > 235.0 {
            bad.push(format!("blown out: {}", what));
        }
        // (the ultraviolet picture is of a higher layer, whose granulation has half the contrast: `globe::paint_sun`)
        if light && *name == "Sun" && f.spread < if *mode == CamMode::Uv { 1.5 } else { 2.0 } {
            bad.push(format!("the Sun without its granulation: {}", what));
        }
        // a disc of 20 pixels and more that the picture holds much of (not a few kilometres of a moon of Mars, as even in
        // temperature as its ground is, and not Triton, whose ices of nitrogen hold all of it at their frost point, 38 K)
        if matches!(mode, CamMode::Thermal | CamMode::ThermalTriple) && f.shown > 0.5 && f.radius >= 20.0 && (f.radius < 600.0 || *name == "Sun") && *name != "Triton" && f.spread < 4.0 {
            bad.push(format!("a plain disc to the thermal camera: {}", what));
        }
        if matches!(mode, CamMode::Radar | CamMode::Elevation3d | CamMode::Slope3d) && !giant && *name != "Sun" && f.shown < 0.9 {
            bad.push(format!("a surface that is not seen: {}", what));
        }
    }
    for b in &bad {
        eprintln!("{}", b);
    }
    assert!(bad.is_empty(), "{} of {} pictures", bad.len(), rows.len());
    for name in ["Sun", "Mercury", "Venus", "Earth", "Moon", "Phobos", "Deimos", "Jupiter", "Saturn", "Uranus", "Neptune", "Ganymede", "Callisto"] {
        assert!(rows.iter().any(|r| r.2 == name), "{} was seen as a disc", name);
    }
    for v in [Node::Rover, Node::Lmo, Node::Mpo] {
        assert!(rows.iter().any(|r| r.1 == v && r.2 == "Sun"), "{:?} saw the Sun", v);
    }
}

/// At the narrowest view the Earth fills far more than the frame: its 4096-pixel map would be blurred five times over, and
/// it is drawn from the finer copy of each map instead (16384 pixels round, from the 16k quarters of the GIBS layers), with far
/// more fine detail and the same light, in the visible, the near infrared and the thermal cameras.
#[test]
fn the_earth_at_the_highest_magnification_is_drawn_from_the_finer_copies_of_its_maps() {
    let Some(mut g) = gale_game(earth_before_dawn()) else { return };
    if !overview_ready(&g) {
        return;
    }
    let lib = |g: &Game| g.assets.bodies.clone();
    if !lib(&g).has_fine(Body::Earth, Band::Vis) {
        eprintln!("SKIP: the Earth has no finer maps on this computer (tools/make_bodies.py earth)");
        return;
    }
    let mut found = None;
    for vehicle in [Node::Rover, Node::Lmo, Node::Mpo] {
        g.look_through(vehicle);
        g.cam.mode = CamMode::Visible;
        assert!(g.render_camera(&prefs()));
        let n = g.sky_bodies().len();
        if g.sky_bodies().iter().any(|b| b.name == "Earth") && (0..=n).any(|_| g.point_at_body(1).is_some_and(|(n, ..)| n == "Earth")) {
            found = Some(vehicle);
            break;
        }
    }
    assert!(found.is_some(), "K turns to the Earth from a vehicle");
    for (mode, band) in [(CamMode::Visible, Band::Vis), (CamMode::Nir, Band::Nir), (CamMode::Thermal, Band::TDay)] {
        assert!(maps_of(&g, Body::Earth, &[band]));
        let t0 = std::time::Instant::now();
        while lib(&g).map_for(Body::Earth, band, 1e9).is_none_or(|m| m.size().0 != 16384) {
            assert!(t0.elapsed().as_secs() < 180, "the finer {:?} map of the Earth was not read", band);
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        g.cam.mode = mode;
        g.cam.fov = CameraView::FOV_MIN;
        g.follow_target();
        let shot = |g: &mut Game, coarse: bool| {
            lib(g).set_coarse(coarse);
            g.dirty = true;
            assert!(g.render_camera(&prefs()));
            let img = g.picture.as_ref().unwrap();
            let mean = img.rgb.iter().map(|&c| c as f64).sum::<f64>() / img.rgb.len() as f64;
            (fine_detail(img), mean, disc_radius(g, "Earth", img.w).unwrap())
        };
        let (coarse, coarse_mean, r) = shot(&mut g, true);
        let (fine, fine_mean, _) = shot(&mut g, false);
        lib(&g).set_coarse(false);
        assert!(r * std::f64::consts::TAU > 2.0 * 4096.0, "the disc is {} px across", 2.0 * r);
        assert!(fine > 1.5 * coarse, "{:?}: fine detail {} with the finer map, {} without", mode, fine, coarse);
        assert!((fine_mean - coarse_mean).abs() < 0.15 * coarse_mean.max(8.0), "{:?}: the light is the same: {} and {}", mode, fine_mean, coarse_mean);
    }
}

/// How much a picture changes from a pixel to the next: the mean difference of each pixel from the four around it.
fn fine_detail(img: &crate::render::Image) -> f64 {
    let luma = |x: usize, y: usize| img.rgb[(y * img.w + x) * 3..][..3].iter().map(|&c| c as f64).sum::<f64>() / 3.0;
    let mut sum = 0.0;
    for y in 1..img.h - 1 {
        for x in 1..img.w - 1 {
            sum += (luma(x, y) - 0.25 * (luma(x - 1, y) + luma(x + 1, y) + luma(x, y - 1) + luma(x, y + 1))).abs();
        }
    }
    sum / ((img.w - 2) * (img.h - 2)) as f64
}

/// The picture of the camera once the maps of the sky have read every tile it needs.
fn settled_picture(g: &mut Game, maps: &crate::skymaps::SkyMaps) -> f64 {
    for _ in 0..200 {
        g.dirty = true;
        assert!(g.render_camera(&prefs()));
        if maps.settled() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    g.dirty = true;
    assert!(g.render_camera(&prefs()));
    fine_detail(g.picture.as_ref().unwrap())
}

#[test]
fn a_close_look_at_the_night_sky_shows_the_detail_of_the_maps_of_the_milky_way_from_the_rover_and_from_an_orbiter() {
    let Some(mut g) = game_viewing(giants_at_night()) else { return };
    let Some(maps) = g.assets.sky.as_ref().and_then(|s| s.milkyway.as_ref()).and_then(|m| m.maps.clone()) else {
        eprintln!("SKIP: the maps of the sky are not on this computer");
        return;
    };
    if !maps.has_milky_way().1 {
        eprintln!("SKIP: the 64k Milky Way is not on this computer");
        return;
    }
    // the 64k map is here; the surveys are not downloaded
    maps.set_offline(true);
    assert!(g.render_camera(&prefs()));
    for vehicle in [Node::Rover, Node::Lmo] {
        g.look_through(vehicle);
        assert!(g.render_camera(&prefs()));
        let deep = ["NGC 292 Small Magellanic Cloud", "Large Magellanic Cloud", "M31 Andromeda Galaxy", "NGC 3372 Carina Nebula"];
        let names: Vec<&str> = g.sky_bodies().iter().map(|b| b.name).collect();
        let target = *deep.iter().find(|n| names.contains(n)).unwrap_or_else(|| panic!("{:?} sees a galaxy or a nebula", vehicle));
        let mut found = false;
        for _ in 0..names.len() + 1 {
            if g.point_at_body(1).is_some_and(|(n, ..)| n == target) {
                found = true;
                break;
            }
        }
        assert!(found, "K turns to {}", target);
        g.cam.fov = 1.0;
        maps.set_enabled(false);
        let coarse = settled_picture(&mut g, &maps);
        maps.set_enabled(true);
        let fine = settled_picture(&mut g, &maps);
        assert!(fine > 2.0 * coarse, "{:?} on {} at 1 degree: {} with the maps, {} with the 4k picture", vehicle, target, fine, coarse);
    }
}

#[test]
fn while_the_tiles_of_a_close_look_at_the_sky_download_the_badge_says_so() {
    if std::process::Command::new("curl").arg("--version").output().is_err() {
        eprintln!("skipped: curl missing");
        return;
    }
    let Some(mut g) = game_viewing(giants_at_night()) else { return };
    let Some(maps) = g.assets.sky.as_ref().and_then(|s| s.milkyway.as_ref()).and_then(|m| m.maps.clone()) else {
        eprintln!("SKIP: the maps of the sky are not on this computer");
        return;
    };
    // a server that holds every tile back, and answers that it has stopped when the test ends (nothing is written)
    let server = crate::skymaps::tests::Server::start();
    server.open.store(false, std::sync::atomic::Ordering::Relaxed);
    maps.serve_from(&server.base);
    maps.set_offline(false);
    assert!(g.render_camera(&prefs()));
    assert_eq!(crate::pages::badge_of(&g), None, "a wide view needs no tile");
    g.cam.mode = CamMode::Uv;
    let target = "Large Magellanic Cloud";
    assert!((0..400).any(|_| g.point_at_body(1).is_some_and(|(n, ..)| n == target)), "K turns to {}", target);
    g.cam.fov = 0.3;
    let mut badge = None;
    for _ in 0..200 {
        g.dirty = true;
        assert!(g.render_camera(&prefs()));
        badge = crate::pages::badge_of(&g);
        if badge.is_some() && !server.hits().is_empty() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    let (text, _) = badge.expect("the badge shows the download");
    assert!(text.starts_with("DATA: SKY GALEX O") && text.contains(" tile"), "{}", text);
    assert_eq!(g.sky_downloads().map(|a| a.tiles), text.split_whitespace().nth(4).and_then(|n| n.parse().ok()));
    maps.set_offline(true);
    assert_eq!(crate::pages::badge_of(&g), None, "offline nothing is coming");
}

/// The galactic latitude, and the distance from the centre of the Milky Way (degrees) of a direction of the sky of the
/// vehicle on show.
fn galactic_place(g: &Game, d: V3) -> (f64, f64) {
    let model = if g.on_orbiter() { &g.orbit.sky.as_ref().expect("the orbiter's sky").model } else { &g.cond.as_ref().expect("the rover's sky").cond.model };
    let gal = crate::healpix::galactic(model.to_icrf.mulv(d));
    (gal.z.clamp(-1.0, 1.0).asin() / DEG, gal.x.clamp(-1.0, 1.0).acos() / DEG)
}

/// The mean brightness (0 to 255) of the picture on show.
fn mean_luma(g: &Game) -> f64 {
    let img = g.picture.as_ref().expect("a picture");
    img.rgb.iter().map(|&c| c as f64).sum::<f64>() / img.rgb.len() as f64
}

#[test]
fn the_thermal_camera_of_an_orbiter_sees_the_warm_dust_of_the_milky_way_and_every_radar_hears_the_radio_sky() {
    use crate::skymaps::{SkyBand, TileKey, SURVEYS};
    let Some(mut g) = game_viewing(giants_at_night()) else { return };
    let Some(maps) = g.assets.sky.as_ref().and_then(|s| s.milkyway.as_ref()).and_then(|m| m.maps.clone()) else {
        eprintln!("SKIP: the maps of the sky are not on this computer");
        return;
    };
    // the maps of the thermal and the radio sky that come with the data (`sky-fetch`)
    let kept: Vec<TileKey> = crate::skymaps::kept_tiles()
        .into_iter()
        .filter(|&(s, _, _)| matches!(SURVEYS[s].band, SkyBand::Thermal | SkyBand::Radio))
        .map(|(s, order, npix)| TileKey::Hips { survey: s as u8, order: order as u8, npix })
        .collect();
    let here = kept.iter().filter(|&&k| maps.tile_path(k).exists() || maps.tile_path(k).with_extension("none").exists()).count();
    if here < kept.len() {
        eprintln!("SKIP: {} of the {} tiles of the thermal and the radio sky are here (marsrover sky-fetch)", here, kept.len());
        return;
    }
    maps.set_offline(true);
    for vehicle in [Node::Lmo, Node::Rover] {
        g.look_through(vehicle);
        assert!(g.render_camera(&prefs()));
        // the objects of Messier that the vehicle sees well clear of the ground: the one in the plane of the Milky Way
        // nearest its centre (where the radio sky is the brightest), and the one farthest from the plane
        let clear = if vehicle == Node::Rover { 20.0 } else { -12.0 };
        let seen: Vec<(f64, f64, V3, &str)> = g
            .sky_bodies()
            .iter()
            .filter(|b| b.name.strip_prefix('M').is_some_and(|r| r.starts_with(|c: char| c.is_ascii_digit())) && az_el(b.dir).1 / DEG > clear)
            .map(|b| {
                let (lat, centre) = galactic_place(&g, b.dir);
                (lat.abs(), centre, b.dir, b.name)
            })
            .collect();
        let plane = *seen.iter().filter(|s| s.0 < 15.0).min_by(|a, b| a.1.total_cmp(&b.1)).unwrap_or_else(|| panic!("{:?} sees the Milky Way", vehicle));
        let high = *seen.iter().max_by(|a, b| a.0.total_cmp(&b.0)).unwrap();
        eprintln!("{:?}: {} at b {:.0}, {:.0} from the centre; {} at b {:.0}", vehicle, plane.3, plane.0, plane.1, high.3, high.0);
        assert!(high.0 > 45.0, "{:?} sees {} at b {:.0}", vehicle, high.3, high.0);
        let (plane, high) = ((plane.0, plane.2, plane.3), (high.0, high.2, high.3));
        g.cam.fov = 8.0;
        g.cam.mode = CamMode::Radar;
        let radio = |g: &mut Game, d: V3, on: bool| {
            g.aim_at(d);
            maps.set_enabled(on);
            settled_picture(g, &maps);
            mean_luma(g)
        };
        let (warm, cold) = (radio(&mut g, plane.1, true), radio(&mut g, high.1, true));
        eprintln!("{:?}: radio sky {:.1} at {}, {:.1} at {}", vehicle, warm, plane.2, cold, high.2);
        assert!(warm > 1.2 * cold, "{:?}: the radio sky at {} ({:.1}) is not brighter than at {} ({:.1})", vehicle, plane.2, warm, high.2, cold);
        let (a, b) = (radio(&mut g, plane.1, false), radio(&mut g, high.1, false));
        assert!((a - b).abs() < 0.5 && a < cold, "{:?}: without the maps the radar hears no sky ({:.1}, {:.1})", vehicle, a, b);
        maps.set_enabled(true);
        if vehicle == Node::Lmo {
            // the dust of the Milky Way at 12 micrometres: warmer in its plane, and the picture shows its structure
            let model = &g.orbit.sky.as_ref().unwrap().model;
            let (p, h) = (model.to_icrf.mulv(plane.1), model.to_icrf.mulv(high.1));
            let start = std::time::Instant::now();
            let kelvin = loop {
                let v = maps.view(SkyBand::Thermal, 0.01, &[p, h], &[]);
                let t = (model.infrared_kelvin(Some(&v), plane.1), model.infrared_kelvin(Some(&v), high.1));
                if let (Some(a), Some(b)) = t {
                    break (a, b);
                }
                assert!(start.elapsed().as_secs() < 30, "the W3 tiles are read");
                drop(v);
                std::thread::sleep(std::time::Duration::from_millis(20));
            };
            assert!(kelvin.0 > kelvin.1 + 0.2 && kelvin.1 > 50.0 && kelvin.0 < 70.0, "{} K at {}, {} K at {}", kelvin.0, plane.2, kelvin.1, high.2);
            g.cam.mode = CamMode::Thermal;
            g.aim_at(plane.1);
            maps.set_enabled(false);
            let flat = settled_picture(&mut g, &maps);
            maps.set_enabled(true);
            let dust = settled_picture(&mut g, &maps);
            assert!(dust > 2.0 * flat + 0.5, "the thermal sky at {}: {:.2} with the maps, {:.2} without", plane.2, dust, flat);
        }
    }
}

#[test]
fn the_rover_with_two_exposures_keeps_its_ground_and_meters_its_sky_on_its_own() {
    // a morning at Gale: the camera on the horizon, half ground, half sky
    let Some(mut g) = gale_game(crate::clock::unix_from_ymdhms(2021, 3, 10, 6, 0, 0.0)) else { return };
    (g.cam.el, g.cam.fov) = (0.0, 70.0);
    assert!(!g.cam.two_exposures);
    assert!(g.render_camera(&prefs()));
    let one = g.picture.take().unwrap();
    g.cam.two_exposures = true;
    assert!(g.render_camera(&prefs()));
    let two = g.picture.take().unwrap();
    let n = one.w * one.h;
    assert_eq!(one.depth.iter().map(|d| d.is_finite()).collect::<Vec<_>>(), two.depth.iter().map(|d| d.is_finite()).collect::<Vec<_>>(), "the same view");
    // the ground, but for the pixels at the skyline, which are part sky (and that part is in the sky's exposure)
    let (w, h) = (one.w, one.h);
    let solid = |k: usize| ((k / w).saturating_sub(3)..((k / w) + 4).min(h)).all(|r| one.depth[r * w + k % w].is_finite());
    let ground: Vec<usize> = (0..n).filter(|&k| solid(k)).collect();
    let sky: Vec<usize> = (0..n).filter(|&k| one.depth[k].is_infinite()).collect();
    assert!(ground.len() > n / 5 && sky.len() > n / 5);
    let (a, b) = (&one.rgb, &two.rgb);
    let worst = ground.iter().flat_map(|&k| (0..3).map(move |c| (a[3 * k + c] as i32 - b[3 * k + c] as i32).abs())).max().unwrap();
    assert!(worst <= 1, "the ground keeps its exposure: {} levels", worst);
    let mean = |img: &crate::render::Image| sky.iter().map(|&k| img.rgb[3 * k..3 * k + 3].iter().map(|&v| v as f64).sum::<f64>()).sum::<f64>() / sky.len() as f64;
    assert!(mean(&two) >= mean(&one) - 0.5, "the sky is exposed for itself, never darker than with the ground's meter: {:.1} against {:.1}", mean(&two), mean(&one));
}

#[test]
fn the_elevation_key_of_the_rover_gives_the_heights_of_the_ground_and_of_a_body_each_from_its_own_map() {
    let Some(mut g) = gale_game(earth_before_dawn()) else { return };
    if !maps_of(&g, Body::Earth, &[Band::Elev]) {
        return;
    }
    let earth = g.assets.bodies.meta(Body::Earth, Band::Elev).map(|m| (m.kmin, m.kmax)).unwrap();
    g.cam.mode = CamMode::Elevation3d;
    // the ground alone: its own range, which no body shares
    (g.cam.el, g.cam.fov) = (-15.0, 70.0);
    assert!(g.render_camera(&prefs()));
    let img = g.picture.as_ref().unwrap();
    let (lo, hi) = img.range.expect("the heights of the ground in the view");
    assert!(img.body_ranges.is_empty() && hi - lo >= 2.0 && (lo, hi) != (0.0, 2.0), "{:?} {:?}", img.range, img.body_ranges);
    // the Earth filling the picture: no ground, and the heights its colours stand for are those of its map, thousands of metres
    g.cam.fov = CameraView::FOV_MIN;
    assert!(point_at(&mut g, "Earth"));
    assert!(g.render_camera(&prefs()));
    let img = g.picture.as_ref().unwrap();
    assert!(img.depth.iter().all(|d| d.is_infinite()), "only the Earth");
    assert_eq!((img.range, img.body_ranges.clone()), (None, vec![("Earth", earth)]));
    assert!(earth.1 - earth.0 > 10_000.0);
}

/// The first moment from `from` (UTC seconds, every minute for three sols) at which the relay orbiter `name` stands more than
/// `el_deg` up over the rover of `g` while the Sun is more than 20 degrees up there.
fn orbiter_up_by_day(g: &Game, name: &str, from: f64, el_deg: f64) -> Option<f64> {
    let p = g.sim.view_pose();
    let up = crate::astro::enu(p.lon, p.lat).u;
    (0..3 * 1480).map(|k| from + k as f64 * 60.0).find(|&t| {
        let day = crate::orbiter::fix(&g.assets.astro, t, Node::Mpo).is_some_and(|f| f.sun.dot(up) > (20.0 * DEG).sin());
        day && crate::comms::relay_sights(&g.assets.astro, crate::clock::et_from_unix(t), p.lon, p.lat, p.alt as f64).iter().any(|s| s.name == name && s.dir.z > (el_deg * DEG).sin())
    })
}

/// K (the key) until the camera follows `name`; the toast it left.
fn k_until(g: &mut Game, name: &str) -> String {
    for _ in 0..12 {
        assert!(crate::pages::camera_key(g, crate::ui::Key::Char('k'), crate::ui::Mods::NONE));
        if g.tracking() == Some(name) {
            return g.toast_text().unwrap_or_default().to_string();
        }
    }
    panic!("K never turned to {}: {:?}", name, g.sky_bodies().iter().take(6).map(|b| b.name).collect::<Vec<_>>());
}

/// How dark the middle of a picture is next to its edges (the mean level of the middle pixels over that of the border), and
/// how many pixels' worth the pixels within `reach` pixels of the middle are darker than the median of the picture.
fn black_middle(img: &crate::render::Image, reach: f64) -> (f64, f64) {
    let lum = |k: usize| img.rgb[k * 3..k * 3 + 3].iter().map(|&v| v as f64).sum::<f64>() / 3.0;
    let mut all: Vec<f64> = (0..img.w * img.h).map(lum).collect();
    let (cx, cy) = (img.w / 2, img.h / 2);
    let mid = (cy - 1..=cy).flat_map(|y| (cx - 1..=cx).map(move |x| (x, y))).map(|(x, y)| lum(y * img.w + x)).sum::<f64>() / 4.0;
    let border = (0..img.w).map(|x| lum(x) + lum((img.h - 1) * img.w + x)).sum::<f64>() / (2 * img.w) as f64;
    all.sort_by(f64::total_cmp);
    let median = all[all.len() / 2].max(1.0);
    let near = |k: usize| ((k % img.w) as f64 + 0.5 - cx as f64).hypot((k / img.w) as f64 + 0.5 - cy as f64) <= reach;
    let covered = (0..img.w * img.h).filter(|&k| near(k)).map(|k| ((median - lum(k)) / median).clamp(0.0, 1.0)).sum::<f64>();
    (mid / border.max(1.0), covered)
}

#[test]
fn the_rover_finds_the_polar_orbiter_with_k_sees_it_as_a_black_sphere_2_m_across_and_follows_it_while_it_drives() {
    let Some(probe) = gale_game(crate::clock::unix_from_ymdhms(2021, 3, 10, 6, 0, 0.0)) else { return };
    let up = orbiter_up_by_day(&probe, RELAY2_NAME, probe.sim.view_time(), 35.0).expect("MPO stands high over Gale by day within three sols");
    drop(probe);
    let Some(mut g) = game_viewing(up + 120.0) else { return };
    let prefs = prefs();
    assert!(g.render_camera(&prefs));
    // the vehicles come first in the list of K, each with its distance and no magnitude: a black sphere sends no light
    let bodies = g.sky_bodies();
    let at = bodies.iter().position(|b| b.name == RELAY2_NAME).expect("MPO is in the sky of the rover");
    assert!(bodies[..=at].iter().all(|b| b.range_km.is_some() && b.mag.is_infinite()), "{:?}", bodies.iter().take(4).collect::<Vec<_>>());
    let toast = k_until(&mut g, RELAY2_NAME);
    assert!(toast.starts_with(RELAY2_NAME) && toast.contains(" km away") && !toast.contains("magnitude"), "{}", toast);
    let range = bodies[at].range_km.unwrap();
    // at the highest magnification it is a black disc of its size in the middle of the day sky
    g.cam.fov = CameraView::FOV_MIN;
    g.update(0.0);
    assert!(g.render_camera(&prefs));
    let img = g.picture.as_ref().unwrap();
    let r_px = CRAFT_RADIUS_M / (range * 1000.0) / (g.cam.fov * DEG / img.w as f64);
    let (dark, covered) = black_middle(img, 3.0 * r_px);
    let area = std::f64::consts::PI * r_px * r_px;
    eprintln!("MPO {:.0} km away: a disc of {:.1} pixels radius at 1\", the middle at {:.3} of the sky, {:.1} pixels covered of {:.1}", range, r_px, dark, covered, area);
    assert!(r_px > 2.0 && dark < 0.05, "a black disc of {:.1} pixels radius: the middle at {:.3} of the sky", r_px, dark);
    assert!((covered / area - 1.0).abs() < 0.05, "{:.1} pixels covered, {:.1} expected", covered, area);
    // C on it locks it by its name
    assert_eq!(g.under_cross(), Ok(Target::Body(RELAY2_NAME)));
    g.update(0.5);
    assert_eq!(g.under_cross(), Ok(Target::Body(RELAY2_NAME)), "the picture still shows MPO under the cross");

    // the rover drives off: the camera follows MPO all the way and keeps it in the middle of the picture
    let p0 = g.sim.view_pose();
    let (wl, wt) = destination(p0.lon, p0.lat, p0.heading as f64, 120.0);
    g.add_waypoint(wl, wt).expect("a waypoint 120 m ahead");
    g.send_plan().expect("the plan is sent");
    let mut driven = 0.0;
    for _ in 0..800 {
        g.update(5.0);
        driven = dist_bearing(p0.lon, p0.lat, g.sim.view_pose().lon, g.sim.view_pose().lat).0;
        if driven > 30.0 {
            break;
        }
    }
    assert!(driven > 30.0, "the rover drove {:.1} m", driven);
    assert_eq!(g.tracking(), Some(RELAY2_NAME), "the camera follows MPO while the rover drives");
    assert!(g.render_camera(&prefs));
    let (dark, _) = black_middle(g.picture.as_ref().unwrap(), 0.0);
    assert!(dark < 0.05, "after {:.0} m of driving MPO is still in the middle: {:.3}", driven, dark);
}

#[test]
fn the_polar_orbiter_finds_the_rover_with_k_follows_it_and_c_locks_its_black_sphere_on_the_ground() {
    let Some(probe) = gale_game(crate::clock::unix_from_ymdhms(2021, 3, 10, 6, 0, 0.0)) else { return };
    let up = orbiter_up_by_day(&probe, RELAY2_NAME, probe.sim.view_time(), 35.0).expect("MPO stands high over Gale by day within three sols");
    drop(probe);
    let Some(mut g) = game_viewing(up + 120.0) else { return };
    if !overview_ready(&g) {
        return;
    }
    let prefs = prefs();
    g.look_through(Node::Mpo);
    assert!(g.render_camera(&prefs));
    let bodies = g.sky_bodies();
    let crafts: Vec<&str> = bodies.iter().take_while(|b| b.range_km.is_some()).map(|b| b.name).collect();
    assert!(crafts.contains(&ROVER_NAME) && !crafts.contains(&RELAY2_NAME), "the rover and not itself, first: {:?}", crafts);
    let toast = k_until(&mut g, ROVER_NAME);
    assert!(toast.starts_with("Rover: elevation -") && toast.contains(" km away"), "{}", toast);
    // at the highest magnification: a black disc on the lit ground, its size for its distance
    g.cam.fov = CameraView::FOV_MIN;
    g.update(0.0);
    assert!(g.render_camera(&prefs));
    let range = g.sky_bodies().iter().find(|b| b.name == ROVER_NAME).and_then(|b| b.range_km).expect("the rover is in view");
    let img = g.picture.as_ref().unwrap();
    assert!(img.depth[(img.h / 2) * img.w + img.w / 2].is_finite(), "the ground is behind it");
    let r_px = CRAFT_RADIUS_M / (range * 1000.0) / (g.cam.fov * DEG / img.w as f64);
    let (dark, covered) = black_middle(img, 3.0 * r_px);
    let area = std::f64::consts::PI * r_px * r_px;
    eprintln!("the rover {:.0} km below MPO: a disc of {:.1} pixels radius at 1\", the middle at {:.3} of the ground, {:.1} pixels covered of {:.1}", range, r_px, dark, covered, area);
    assert!(r_px > 2.0 && dark < 0.05, "a black disc of {:.1} pixels radius: the middle at {:.3} of the ground", r_px, dark);
    assert!((covered / area - 1.0).abs() < 0.05, "{:.1} pixels covered, {:.1} expected", covered, area);
    assert_eq!(g.under_cross(), Ok(Target::Body(ROVER_NAME)), "C on it locks the rover, not the ground under it");
    // MPO flies on: the camera stays on the rover
    for _ in 0..5 {
        g.update(2.0);
    }
    assert_eq!(g.under_cross(), Ok(Target::Body(ROVER_NAME)), "C still sees the rover in the last exposure");
    assert_eq!(g.tracking(), Some(ROVER_NAME));
    assert!(g.render_camera(&prefs));
    let (dark, _) = black_middle(g.picture.as_ref().unwrap(), 0.0);
    assert!(dark < 0.05, "10 s later the rover is still in the middle: {:.3}", dark);
}

#[test]
fn a_close_look_at_phobos_retains_native_detail_with_its_centre_out_of_frame() {
    let time = crate::clock::unix_from_ymdhms(2021, 3, 10, 8, 8, 45.0);
    let Some(mut g) = gale_game(time) else { return };
    if !maps_of(&g, Body::Phobos, &[Band::Vis]) { return; }
    let p = Prefs { quality: 9, detail_use_time_s: 2.0, ..Default::default() };
    g.cam.fov = 0.0773;
    g.page = Page::Camera;
    g.sync_view(&p, true);
    for step in 0..12 {
        g.update(0.25);
        let (az, el) = truth(&g, "Phobos").expect("Phobos is setting");
        (g.cam.az, g.cam.el) = (az, el + 0.047);
        if step == 11 {
            assert!(g.render_camera(&p));
            assert_eq!(g.under_cross(), Ok(Target::Body("Phobos")));
        } else {
            assert!(g.prepare_rover(&p, None, Default::default()).is_some());
        }
        if step >= 4 {
            let d = g.views.detail;
            assert!(d.sky.scale > 1.0, "the star field crosses the view rapidly");
            assert!(d.body.fetch && d.body.scale == 1.0, "the lunar surface stays in view: {d:?}");
        }
    }
}

#[test]
fn a_framed_planet_stays_sharp_while_the_auto_camera_follows_it_across_the_sky() {
    let time = crate::clock::unix_from_ymdhms(2021, 3, 10, 6, 28, 0.0);
    let Some(mut g) = gale_game(time) else { return };
    if !maps_of(&g, Body::Saturn, &[Band::Vis]) { return; }
    let p = Prefs { quality: 9, detail_use_time_s: 2.0, ..Default::default() };
    g.page = Page::Camera;
    g.sync_view(&p, true);
    assert!(g.prepare_rover(&p, None, Default::default()).is_some());
    g.settle_programme();
    g.auto.set_on(true);
    g.show_these(&["Saturn"]).expect("Saturn is up");
    for _ in 0..400 {
        g.update(0.5);
        g.sync_view(&p, true);
        if g.auto.stage() == crate::autocam::Stage::Kinds { break; }
    }
    let az = g.cam.az;
    for frame in 0..600 {
        g.update(1.0 / 60.0);
        g.sync_view(&p, true);
        if frame % 23 != 0 { continue; }
        assert_eq!(g.auto.stage(), crate::autocam::Stage::Kinds);
        assert!(g.prepare_rover(&p, None, Default::default()).is_some());
        if frame >= 120 {
            let body = g.views.detail.body;
            assert!(body.fetch && body.scale == 1.0, "frame {frame}: {body:?}");
        }
    }
    assert!(wrap180(g.cam.az - az).abs() > g.cam.fov);
}

/// The auto camera turns to Jupiter, frames its disc, shows it in its kinds of picture, goes down to the finest of its map
/// and stays on it all the while, as the sky turns 0.004 degrees a second: more than a picture of that zoom each second.
#[test]
fn the_auto_camera_frames_a_planet_goes_down_to_the_finest_of_its_map_and_stays_on_it_while_the_sky_turns() {
    use crate::autocam::Stage;
    let Some(mut g) = gale_game(giants_at_night()) else { return };
    if !maps_of(&g, Body::Jupiter, &[Band::Vis]) {
        return;
    }
    let p = Prefs { quality: 1, ..Prefs::default() };
    assert!(g.render_camera(&p));
    g.settle_programme();
    g.auto.set_on(true);
    let jupiter = g.show_these(&["Jupiter"]).expect("Jupiter is up").remove(0);
    let (fit, deep, r) = (jupiter.fov, jupiter.deep, jupiter.radius);
    assert!(deep > 0.0 && deep < 0.6 * fit && r > 0.0, "{:?}", jupiter);
    let dt = 0.05;
    let (mut framed, mut finest, mut closest, mut worst, mut crossed, mut kinds) = (0.0, 0.0, f64::MAX, 0.0f64, 0, Vec::new());
    let mut native = 0;
    for step in 0..10_000 {
        g.update(dt);
        if g.auto.looking_at().is_none() {
            if finest > 0.0 {
                break;
            }
            continue;
        }
        let (az, el) = truth(&g, "Jupiter").expect("Jupiter is still up");
        let off = angle_between(g.cam.az, g.cam.el, az, el);
        if !kinds.contains(&g.cam.mode) {
            kinds.push(g.cam.mode);
        }
        assert_eq!(g.following(), None);
        if g.auto.inspecting().is_some() {
            assert_eq!(g.camera_target(), Some(Target::Body("Jupiter")));
            native += 1;
        } else {
            assert_eq!(g.camera_target(), None);
        }
        match g.auto.stage() {
            Stage::Fit | Stage::Kinds if (g.cam.fov / fit).ln().abs() < 0.4 => {
                framed += dt;
                worst = worst.max(off / g.cam.fov);
                assert!(off < 0.15 * g.cam.fov, "in its frame Jupiter is {:.5} degrees off the middle of a view of {:.5}", off, g.cam.fov);
            }
            Stage::Deep if g.cam.fov < 1.65 * deep => {
                finest += dt;
                closest = closest.min(g.cam.fov);
                assert!(off < 0.6 * r + 0.2 * g.cam.fov, "at its finest the view is {:.5} degrees off the middle of a disc of {:.5}", off, r);
                // and the picture shows it: the cross is on the disc
                if step % 40 == 0 {
                    assert!(g.render_camera(&p));
                    assert_eq!(g.under_cross(), Ok(Target::Body("Jupiter")), "view {:.6}, {:.6} off", g.cam.fov, off);
                    crossed += 1;
                }
            }
            _ => {}
        }
    }
    eprintln!("Jupiter (a disc of {:.1}\" in radius): {:.0} s in its frame of {:.1}\" (at most {:.3} of the view off its middle), {:.0} s at its finest, down to {:.1}\" for a map texel of {:.1}\", in {:?}", r * 3600.0, framed, fit * 3600.0, worst, finest, closest * 3600.0, deep * 3600.0, kinds);
    assert!(framed >= 4.0 && finest >= 11.0 && crossed >= 3, "{:.1} s in its frame, {:.1} s at its finest, {} pictures", framed, finest, crossed);
    assert!(native > 0);
    assert!(closest >= 0.97 * deep && closest < 1.45 * deep, "the closest view was {} for a finest of {}", closest, deep);
    assert!(kinds.len() >= 2 && kinds[0] == CamMode::Visible, "its kinds of picture: {:?}", kinds);
}

/// While the camera is on one thing of the sky, the programme asks for the finer tiles of the sky behind the next one:
/// they are fetched by what the views fetch them with, though no picture needs them yet. Offline nothing is asked for.
#[test]
fn the_auto_camera_asks_ahead_for_the_finer_tiles_of_the_sky_behind_the_next_thing_it_is_going_to_show() {
    if std::process::Command::new("curl").arg("--version").output().is_err() {
        eprintln!("skipped: curl missing");
        return;
    }
    let Some(mut g) = gale_game(giants_at_night()) else { return };
    let Some(maps) = g.assets.sky.as_ref().and_then(|s| s.milkyway.as_ref()).and_then(|m| m.maps.clone()) else {
        eprintln!("SKIP: the maps of the sky are not on this computer");
        return;
    };
    // a server that holds every tile back, and answers that it has stopped when the test ends (nothing is written)
    let server = crate::skymaps::tests::Server::start();
    server.open.store(false, std::sync::atomic::Ordering::Relaxed);
    maps.serve_from(&server.base);
    assert!(g.render_camera(&prefs()));
    g.settle_programme();
    // two small galaxies or nebulae that are well up: the camera turns to the first, the second is the next
    let (sur, _) = g.rover_show().expect("the sky is known");
    let small: Vec<String> = sur.interests.iter().filter(|i| i.sky && i.radius > 0.0 && i.fov < 0.6 && i.left_s > 900.0 && i.note.contains(", a ")).map(|i| i.name.clone()).take(2).collect();
    let [first, next] = small.as_slice() else { panic!("two small things of the deep sky are up: {:?}", small) };
    g.auto.set_on(true);
    assert!(g.show_these(&[first, next]).is_some());
    // A blackout can delay the first turn. Start measuring the wide view when the camera actually moves.
    for _ in 0..6000 {
        g.update(0.05);
        if g.auto.looking_at().is_some() {
            break;
        }
    }
    let turn = |g: &mut Game| (0..100).for_each(|_| g.update(0.05));
    assert_eq!((g.auto.looking_at().map(|l| l.name.clone()), g.auto.next_up()), (Some(first.clone()), Some(next.as_str())), "{}", g.auto.status());
    assert!(g.cam.fov > 30.0, "the camera is still on its way, in a wide view: {}", g.cam.fov);
    std::thread::sleep(std::time::Duration::from_millis(500));
    assert!(server.hits().is_empty(), "offline nothing is asked for: {:?}", server.hits());
    // online: no picture was drawn since, and the tiles of the sky behind the next thing are asked for
    maps.set_offline(false);
    turn(&mut g);
    let t0 = std::time::Instant::now();
    while server.hits().is_empty() && t0.elapsed().as_secs() < 20 {
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    eprintln!("on the way to {} the tiles of the sky behind {} were asked for: {} requests", first, next, server.hits().len());
    assert!(!server.hits().is_empty(), "the finer tiles of the sky behind {} are asked for ahead", next);
    maps.set_offline(true);
}
