// REPRO_TEMP: a throwaway probe of the start conditions of the README examples (deleted before the work is done).
use crate::chaos::Chaos;
use crate::clock::{self, et_from_unix};
use crate::comms::{link_state, LinkKind};
use crate::ground::{Ground, HorizonMask};
use crate::session::{load_blocking, Assets, Loaded, Request};
use crate::setup::preview;
use crate::sim::StartSpec;
use crate::util::DEG;
use std::path::PathBuf;
use std::sync::Arc;

#[derive(Clone, Copy)]
struct Cell {
    sun: f64,
    up: bool,
    kind: LinkKind,
    earth: f64,
    ltst: f64,
    ls: f64,
    owlt_min: f64,
}

fn kind_name(k: LinkKind) -> &'static str {
    match k {
        LinkKind::None => "none",
        LinkKind::Direct => "direct",
        LinkKind::Relay => "relay",
        LinkKind::Relay2 => "relay2",
    }
}

fn load(assets: &Arc<Assets>, lon: f64, lat: f64, unix: f64) -> Option<Loaded> {
    let spec = StartSpec { lon, lat, unix, heading_deg: 0.0, max_slope_deg: 30.0 };
    load_blocking(assets.clone(), Request::New { spec, chaos: Chaos::new(0.0, 1) }).ok()
}

#[test]
fn probe_examples() {
    let Some(astro) = crate::sim::tests::astro() else { return };
    let Ok(path) = std::env::var("EXAMPLES_TSV") else { return };
    let data = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("data");
    let Ok(assets) = Assets::open(&data) else { return };
    let assets = Arc::new(assets);
    let text = std::fs::read_to_string(path).unwrap();
    for line in text.lines().filter(|l| !l.trim().is_empty() && !l.starts_with('#')) {
        let f: Vec<&str> = line.split('\t').collect();
        let (key, lon, lat, mode, date) = (f[0], f[1].parse::<f64>().unwrap(), f[2].parse::<f64>().unwrap(), f[3], f[4]);
        let Some(t0) = clock::parse_utc(date) else {
            println!("RES\t{}\tBAD DATE {}", key, date);
            continue;
        };
        let Some(base) = load(&assets, lon, lat, t0) else {
            println!("RES\t{}\t-\tLOAD FAILED", key);
            continue;
        };
        let ground = base.sim.ground().clone();
        let (x, y) = ground.to_xy(lon, lat);
        let mask = HorizonMask::build(&*ground, x, y);
        let grid_deg = ground.convergence(x, y) / DEG;
        let z = base.sim.rover.z;
        drop(base);
        let cell = |t: f64| -> Option<Cell> {
            let p = preview(&astro, lon, lat, t)?;
            let l = link_state(&astro, et_from_unix(t - p.link.owlt_s), lon, lat, z, 0.5, &|az| mask.at(az - grid_deg))?;
            Some(Cell { sun: p.sun_el_deg, up: l.up(), kind: l.kind, earth: l.earth_el_deg, ltst: p.ltst_h, ls: p.ls_deg, owlt_min: p.link.owlt_s / 60.0 })
        };
        let step = 600.0;
        // the run of cells from `i` on in which the link is as it is at `i`
        let run = |cells: &[Option<Cell>], i: usize| -> usize {
            let Some(c) = cells[i] else { return 0 };
            let mut n = 1;
            while i + n < cells.len() && cells[i + n].is_some_and(|d| d.up == c.up) {
                n += 1;
            }
            n
        };
        let chosen: Option<f64> = match mode {
            "exact" => Some(t0),
            "day" => {
                // the first good start of the next three sols: a link for hours and the Sun well up in the afternoon
                let n = 444 + 144;
                let cells: Vec<Option<Cell>> = (0..n).map(|i| cell(t0 + i as f64 * step)).collect();
                let mut best: Option<(f64, usize)> = None;
                for i in 0..444 {
                    if let Some(c) = cells[i] {
                        let r = run(&cells, i);
                        let good = matches!(c.kind, LinkKind::Direct | LinkKind::Relay);
                        let score = if c.up && good && (11.0..=16.5).contains(&c.ltst) && c.sun >= 25.0 && r >= 18 {
                            Some(1000.0 + r.min(36) as f64 * 5.0 - (c.ltst - 13.5).abs() * 10.0)
                        } else if c.up && good && c.sun >= 20.0 && r >= 18 {
                            Some(500.0 + r.min(36) as f64 * 5.0 - (c.sun - 40.0).abs())
                        } else if c.up && good && c.sun >= 10.0 && r >= 6 {
                            Some(100.0 + r as f64)
                        } else {
                            None
                        };
                        if let Some(s) = score {
                            let s = s - i as f64 * 0.01;
                            if best.is_none_or(|b| s > b.0) {
                                best = Some((s, i));
                            }
                        }
                    }
                }
                best.map(|(_, i)| t0 + i as f64 * step)
            }
            "night" => {
                let n = 150 * 144 + 144;
                let cells: Vec<Option<Cell>> = (0..n).map(|i| cell(t0 + i as f64 * step)).collect();
                let pick = |good_only: bool| (0..150 * 144).find(|&i| cells[i].is_some_and(|c| c.up && c.sun < -18.0 && (!good_only || matches!(c.kind, LinkKind::Direct | LinkKind::Relay))) && run(&cells, i) >= 18);
                pick(true).or_else(|| pick(false)).map(|i| t0 + i as f64 * step)
            }
            _ => None,
        };
        let Some(t) = chosen else {
            println!("RES\t{}\t-\tno start found ({} from {})", key, mode, date);
            continue;
        };
        let t = (t / 60.0).round() * 60.0;
        let cells: Vec<Option<Cell>> = (0..=72).map(|i| cell(t + i as f64 * step)).collect();
        let c = cells[0].unwrap();
        let hours = run(&cells, 0) as f64 / 6.0;
        let later = cells[18].map(|d| d.sun).unwrap_or(f64::NAN);
        let md = astro.mars_date(t, lon).map(|m| format!("{} {:02}, MY {}", m.month_name, m.sol, m.year)).unwrap_or_default();
        let game = match load(&assets, lon, lat, t) {
            Some(mut l) => {
                l.sim.update(0.05);
                match l.sim.blackout() {
                    Some(b) => format!("BLACKOUT({})", b.reason),
                    None => format!("live/{}", kind_name(l.sim.link.kind)),
                }
            }
            None => "LOAD FAILED".to_string(),
        };
        println!(
            "RES\t{}\t{}\tltst {:5.2} sun {:6.1} (+3h {:6.1}) Ls {:5.1} link {:6} {:>4.1}h earth {:6.1} owlt {:5.1}m | {} | game {}",
            key,
            clock::format_utc(t).replace(' ', "T") + "Z",
            c.ltst,
            c.sun,
            later,
            c.ls,
            kind_name(c.kind),
            hours,
            c.earth,
            c.owlt_min,
            md,
            game
        );
    }
}

// REPRO_TEMP: what the real CTX tile changes on the ground (same frame, same map windows, with and without the tile)
#[test]
fn probe_gale_activation() {
    use crate::ctx::CtxStore;
    use crate::region::Region;
    use crate::terrain::{Generator, World};
    let data = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("data");
    let Ok(assets) = Assets::open(&data) else { return };
    let (lon, lat) = match std::env::var("PROBE_PLACE") {
        Ok(s) => {
            let v: Vec<f64> = s.split(',').filter_map(|x| x.trim().parse().ok()).collect();
            (v[0], v[1])
        }
        Err(_) => (137.4417, -4.5895),
    };
    let empty = Arc::new(CtxStore::new(&std::env::temp_dir().join("probe_no_ctx")));
    let with = assets.geo.ctx.clone();
    for level in [0.0f32, 1.0, 2.0] {
        let chaos = Chaos::new(level, 7);
        let g_with = Generator::new(World::new(lon, lat), Region::load(&assets.geo, lon, lat).unwrap(), with.clone(), chaos);
        let g_without = Generator::new(World::new(lon, lat), Region::load(&assets.geo, lon, lat).unwrap(), empty.clone(), chaos);
        let (mut s1, mut s2) = (with.sampler(), empty.sampler());
        for cell_m in [0.5f64, 8.0] {
            let n = 600usize;
            let mut a = vec![0f32; n * n];
            let mut b = vec![0f32; n * n];
            let (mut dmat, mut dh_max, mut dh_sum, mut dti, mut dalb, mut drough, mut drock) = (0usize, 0f32, 0f64, 0f32, 0f32, 0f32, 0f32);
            let (mut mats_a, mut mats_b) = ([0usize; 6], [0usize; 6]);
            for j in 0..n {
                for i in 0..n {
                    let (x, y) = (i as f64 - 300.0, j as f64 - 300.0);
                    let c1 = g_with.cell(x, y, cell_m, &mut s1);
                    let c0 = g_without.cell(x, y, cell_m, &mut s2);
                    a[j * n + i] = c1.h;
                    b[j * n + i] = c0.h;
                    let d = (c1.h - c0.h).abs();
                    dh_max = dh_max.max(d);
                    dh_sum += d as f64;
                    if c1.mat != c0.mat {
                        dmat += 1;
                    }
                    mats_a[(c1.mat as usize).min(5)] += 1;
                    mats_b[(c0.mat as usize).min(5)] += 1;
                    dti = dti.max((c1.ti as f32 - c0.ti as f32).abs() * 4.0);
                    dalb = dalb.max((0..3).map(|k| (crate::terrain::dec_albedo(c1.rgb[k]) - crate::terrain::dec_albedo(c0.rgb[k])).abs()).fold(0.0, f32::max));
                    drough = drough.max((c1.rough as f32 - c0.rough as f32).abs());
                    drock = drock.max((c1.rock as f32 - c0.rock as f32).abs());
                }
            }
            // slopes by central differences over 2 m
            let slope = |h: &Vec<f32>, i: usize, j: usize| -> f32 {
                let gx = (h[j * n + i + 1] - h[j * n + i - 1]) / 2.0;
                let gy = (h[(j + 1) * n + i] - h[(j - 1) * n + i]) / 2.0;
                gx.hypot(gy).atan().to_degrees()
            };
            let (mut ds_max, mut ds_sum, mut cnt) = (0f32, 0f64, 0usize);
            for j in 1..n - 1 {
                for i in 1..n - 1 {
                    let d = (slope(&a, i, j) - slope(&b, i, j)).abs();
                    ds_max = ds_max.max(d);
                    ds_sum += d as f64;
                    cnt += 1;
                }
            }
            println!(
                "GALE level {:.0} cell {:>3.1} m: |dh| mean {:.3} max {:.2} m; |dslope| mean {:.2} max {:.1} deg; material changed {:.1} % (with {:?} / without {:?}); max d_ti {:.0}, d_albedo {:.3}, d_rough {:.0}, d_rock {:.0}",
                level,
                cell_m,
                dh_sum / (n * n) as f64,
                dh_max,
                ds_sum / cnt as f64,
                ds_max,
                100.0 * dmat as f64 / (n * n) as f64,
                mats_a,
                mats_b,
                dti,
                dalb,
                drough,
                drock
            );
        }
    }
}
