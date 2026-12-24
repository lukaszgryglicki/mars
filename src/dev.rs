//! Development commands: pictures of the terrain levels and test renders of the camera views.

use crate::astro::Astro;
use crate::bodies::Library;
use crate::chaos::Chaos;
use crate::env::{declination, Site};
use crate::geo::Geo;
use crate::objects::Catalog;
use crate::region::Region;
use crate::render::*;
use crate::stars::Sky;
use crate::terrain::*;
use crate::util::*;
use crate::world;
use std::path::Path;
use std::sync::Arc;

fn num(args: &[String], i: usize, d: f64) -> f64 {
    args.get(i).and_then(|v| v.parse::<f64>().ok()).unwrap_or(d)
}

fn world_at(data: &Path, lon: f64, lat: f64, chaos: Chaos) -> (Geo, Terrain) {
    let geo = Geo::open(data);
    let region = match Region::load(&geo, lon, lat) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("cannot load map data: {}", e);
            std::process::exit(1);
        }
    };
    let gen = Arc::new(Generator::new(World::new(lon, lat), region, geo.ctx.clone(), chaos));
    let t = Terrain::build(gen, 0.0, 0.0, &|_| {});
    (geo, t)
}

/// `marsrover terrain-map <lon> <lat> <out-prefix> [random level] [seed]`: shaded pictures of the terrain levels.
pub fn terrain_map(args: &[String], data: &Path) {
    let (lon, lat) = (num(args, 0, 137.4417), num(args, 1, -4.5895));
    let prefix = args.get(2).cloned().unwrap_or_else(|| "data/_work/terrain".to_string());
    let chaos = Chaos::new(num(args, 3, 1.0) as f32, num(args, 4, 12345.0) as u64);
    let t0 = std::time::Instant::now();
    let (_geo, t) = world_at(data, lon, lat, chaos);
    println!("built {} levels in {:.2} s", t.levels.len(), t0.elapsed().as_secs_f64());
    for k in [0usize, 2, 4, 6, 8, 10, 12] {
        let img = level_picture(&t.levels[k], 315.0, 30.0);
        let path = std::path::PathBuf::from(format!("{}_L{}.png", prefix, k));
        let n = t.levels[k].n;
        match write_png(&path, n, n, 3, &img) {
            Ok(()) => println!("{} (cell {} m, {} m wide)", path.display(), t.levels[k].cell, t.levels[k].cell * n as f64),
            Err(e) => eprintln!("{}: {}", path.display(), e),
        }
    }
}

/// `marsrover render-test <lon> <lat> "<UTC>" <yaw> <pitch> <fov> <mode|all> <out-prefix> [random level] [seed] [w] [h]`
pub fn render_test(args: &[String], data: &Path) {
    let (lon, lat) = (num(args, 0, 137.4417), num(args, 1, -4.5895));
    let unix = args.get(2).and_then(|t| crate::clock::parse_utc(t)).unwrap_or(1.6e9);
    let (yaw, pitch, fov) = (num(args, 3, 0.0) * DEG, num(args, 4, 0.0) * DEG, num(args, 5, 70.0) * DEG);
    let which = args.get(6).cloned().unwrap_or_else(|| "visible".into());
    let prefix = args.get(7).cloned().unwrap_or_else(|| "data/_work/view".to_string());
    let chaos = Chaos::new(num(args, 8, 1.0) as f32, num(args, 9, 12345.0) as u64);
    let (w, h) = ((num(args, 10, 512.0) as usize).clamp(16, 4096), (num(args, 11, 384.0) as usize).clamp(16, 4096));

    let (_geo, terrain) = world_at(data, lon, lat, chaos);
    let astro = match Astro::open(&data.join("spice")) {
        Ok(a) => a,
        Err(e) => {
            eprintln!("no ephemeris: {}", e);
            std::process::exit(1);
        }
    };
    let ground = terrain.sample(0.0, 0.0);
    let surf = world::surface_of(ground.albedo, ground.ti);
    let site = Site { lon, lat, alt_m: ground.h as f64 };
    let cond = world::conditions(&astro, &chaos, site, 0.0, unix, &surf).expect("conditions");
    println!(
        "{} sun el {:.1} az {:.1} ltst {:.2} lux {:.3} tau {:.2} clouds {} cover {:.2} T {:.1} C ground {:.1} C",
        crate::clock::format_utc(unix),
        cond.sky.sun_el / DEG,
        cond.sky.sun_az / DEG,
        cond.sky.ltst_h,
        cond.env.lux,
        cond.env.tau,
        cond.env.clouds.kind.label(),
        cond.env.clouds.cover,
        cond.env.air_temp_c,
        cond.env.ground_temp_c
    );
    let lut = ThermalLut::new(
        lat,
        declination(cond.sky.ls_deg),
        cond.sky.sun_au,
        cond.env.tau as f64,
        cond.env.pressure_pa as f64,
        (cond.sky.ltst_h - 12.0) * TAU / 24.0,
        cond.env.air_temp_c + 273.15,
        if cond.env.ice_cover > 0.05 { None } else { Some((surf.albedo, surf.ti, cond.env.ground_temp_c + 273.15)) },
    );
    let sky = Sky::open(data).ok();
    let cat = Catalog::load(data);
    let placed = cat.near(unix, lon, lat, 20_000.0);
    let world = terrain.gen.world;
    let insts: Vec<ObjInst> = placed
        .iter()
        .map(|p| {
            let (x, y) = world.to_xy(p.lon, p.lat);
            println!("  object {} at {:.0} m bearing {:.0}", cat.items[p.idx].name, p.dist_m, p.bearing);
            ObjInst { parts: &cat.items[p.idx].parts, x, y, z: terrain.height(x, y) as f64, heading: p.heading * DEG, dust: ((p.age_s / (SOL_S * 500.0)).min(1.0) * 0.8) as f32, warm: p.active }
        })
        .collect();
    let crafts: Vec<_> = crate::comms::relay_sights(&astro, crate::clock::et_from_unix(unix), lon, lat, ground.h as f64 + 2.0).iter().filter(|s| s.dir.z > 0.0).map(|s| crate::sky::Craft { name: s.name, dir: s.dir, range_km: s.range_km }).collect();
    for b in cond.model.bodies(&crafts) {
        let (az, el) = crate::astro::az_el(b.dir);
        println!("  sky {} az {:.1} el {:.1} mag {:.1}", b.name, az / DEG, el / DEG, b.mag);
    }
    let bodies = Library::open(data);
    let scene = Scene {
        terrain: &terrain,
        sky: &cond.model,
        stars: sky.as_ref().map(|s| &s.catalog),
        milky: sky.as_ref().and_then(|s| s.milkyway.as_ref()),
        objects: &insts,
        env: &cond.env,
        thermal: &lut,
        cloud_shift: (0.0, 0.0),
        crafts,
        bodies: Some(&bodies),
    };
    let cam = Camera { x: 0.0, y: 0.0, z: ground.h as f64 + 2.0, yaw, pitch, fov };
    let modes: Vec<CamMode> = if which == "all" { CamMode::ALL.to_vec() } else { CamMode::ALL.iter().copied().filter(|m| m.label().to_lowercase().replace(' ', "").starts_with(&which.to_lowercase().replace(' ', ""))).collect() };
    for mode in modes {
        let set = Settings { w, h, mode, gain: auto_gain(&cond.model, mode), frame: 1, speckle: 1.0, max_range: crate::game::CAMERA_RANGE_M, two_exposures: false };
        let t0 = std::time::Instant::now();
        let img = render(&scene, &cam, &set);
        let dt = t0.elapsed().as_secs_f64();
        let path = std::path::PathBuf::from(format!("{}_{}.png", prefix, mode.label().to_lowercase().replace(' ', "_")));
        let _ = write_png(&path, img.w, img.h, 3, &img.rgb);
        println!("{} {:.0} ms gain {:.3e}", path.display(), dt * 1000.0, set.gain);
    }
    // a second timing pass: the first one includes thread-pool start-up
    let set = Settings { w, h, mode: CamMode::Visible, gain: auto_gain(&cond.model, CamMode::Visible), frame: 2, speckle: 1.0, max_range: crate::game::CAMERA_RANGE_M, two_exposures: false };
    let t0 = std::time::Instant::now();
    let _ = render(&scene, &cam, &set);
    println!("visible again: {:.0} ms", t0.elapsed().as_secs_f64() * 1000.0);
}
