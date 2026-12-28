//! `marsrover check-data`: what the data folder holds, what the game does without what is missing, which tools are on this
//! computer, and how much is still to download.

use crate::geo::{DEM_FILE, MDIM_FILE, THEMIS_DAY_FILE, THEMIS_NIGHT_FILE};
use crate::stars::{CATALOG_CSV, MILKYWAY_EXR, MILKYWAY_FILE, STARS_FILE};
use std::fmt::Write;
use std::path::{Path, PathBuf};

/// A file of the data set, or one of several files that do the same.
struct Item {
    what: &'static str,
    /// Any one of these is enough; the first is what `make data` fetches.
    files: &'static [&'static str],
    /// The size of that download in gigabytes.
    gb: f64,
    /// What the game does without it; `None`: it cannot start.
    without: Option<&'static str>,
}

const ITEMS: &[Item] = &[
    Item { what: "planet positions", files: &["spice/de440s.bsp"], gb: 0.033, without: None },
    Item { what: "Phobos and Deimos", files: &["spice/mar099s.bsp"], gb: 0.068, without: None },
    Item { what: "elevation model", files: &[DEM_FILE], gb: 11.4, without: None },
    Item { what: "colour of the ground", files: &[MDIM_FILE], gb: 12.7, without: Some("the ground and the map have no colour from orbit") },
    Item { what: "infrared by day", files: &[THEMIS_DAY_FILE], gb: 22.8, without: Some("no daytime infrared map, and no thermal correction from it") },
    Item { what: "infrared by night", files: &[THEMIS_NIGHT_FILE], gb: 15.2, without: Some("no night infrared map, and no thermal correction from it") },
    Item { what: "stars", files: &[STARS_FILE, CATALOG_CSV], gb: 0.2, without: Some("the night sky is plain") },
    Item { what: "Milky Way", files: &[MILKYWAY_FILE, MILKYWAY_EXR], gb: 0.4, without: Some("the night sky has no Milky Way") },
    Item { what: "Milky Way, 64k", files: &[crate::skymaps::MILKYWAY_64K], gb: 3.21, without: Some("a close look at the night sky has no more detail than the 4k picture where the sky surveys are not downloaded") },
    Item { what: "human objects", files: &["objects/mars-sites.json"], gb: 0.004, without: Some("no landers, rovers or traverses to see and drive to (F7)") },
    Item { what: "moons of Jupiter", files: &["spice/jup365.bsp"], gb: 1.14, without: Some("Io, Europa, Ganymede and Callisto are not in the sky") },
    Item { what: "moons of Saturn", files: &["spice/sat441.bsp"], gb: 0.66, without: Some("Titan, Mimas, Enceladus, Tethys, Dione, Rhea, Iapetus and Phoebe are not in the sky") },
    Item { what: "Pluto and Charon", files: &["spice/plu060.bsp"], gb: 0.135, without: Some("Pluto and Charon are not in the sky") },
    Item { what: "moons of Uranus", files: &["spice/ura184_part-3.bsp"], gb: 0.387, without: Some("Ariel, Umbriel, Titania, Oberon and Miranda are not in the sky") },
    Item { what: "Triton", files: &["spice/nep097.bsp"], gb: 0.105, without: Some("Triton is not in the sky") },
    Item { what: "largest asteroids", files: &["spice/codes_300ast_20100725.bsp"], gb: 0.062, without: Some("Ceres, Vesta, Pallas, Juno and Hygiea are not in the sky") },
    Item { what: "galaxies and nebulae", files: &[crate::stars::NGC_CSV], gb: 0.004, without: Some("no galaxies, nebulae or clusters to find with K") },
    Item { what: "gravity field", files: &[crate::gravity::FILE], gb: 0.001, without: Some("the gravimeters read a smooth planet (the flattening only: no Tharsis, no mascons) and the drive works with it") },
    Item { what: "faces of the bodies", files: &[BODIES_JSON], gb: 4.0, without: Some("the Sun, the planets and the moons are plain discs at the highest zoom (`make data` fetches the pictures, `make bodies` makes the maps)") },
];

/// The list of the maps of the bodies (`tools/make_bodies.py`); its maps are checked too (`body_maps`).
const BODIES_JSON: &str = "bodies/maps/bodies.json";

fn body_inventory() -> serde_json::Value {
    serde_json::from_str(include_str!("../tools/body_maps.json")).expect("body map recipes")
}

/// Whether a file of the data set is there: not empty, or the whole JPEG XL set made from it.
fn there(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.len() > 0) || crate::mosaic::whole_set(path).is_some()
}

/// The maps that `bodies.json` lists: it must hold an object of bodies, every body the game draws needs its visible, near
/// infrared and ultraviolet maps, and every map, finer copy and copy at the full size of the data it names (a file name in its
/// folder) must be there. Gives the numbers of maps and of finer copies (those at the full size of the data among them), or
/// what is wrong.
fn body_maps(data: &Path) -> Result<(usize, usize), Vec<String>> {
    use crate::bodies::{Band, Body};
    let dir = data.join(BODIES_JSON).parent().map(Path::to_path_buf).unwrap_or_default();
    let json = std::fs::read(data.join(BODIES_JSON)).map_err(|e| e.to_string()).and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).map_err(|e| e.to_string()));
    let json = json.map_err(|e| vec![format!("bodies.json cannot be read ({})", e)])?;
    let Some(bodies) = json.get("bodies").and_then(|b| b.as_object()) else {
        return Err(vec!["bodies.json lists no bodies".to_string()]);
    };
    let (mut problems, mut maps, mut fine) = (Vec::new(), 0, 0);
    let inventory = body_inventory();
    for body in Body::ALL {
        let entry = bodies.get(&body.key());
        for band in Band::ALL {
            let required = |tier: &str| inventory[body.key()][tier].as_array().unwrap().iter().any(|b| b == band.key());
            let Some(e) = entry.and_then(|e| e.get(band.key())) else {
                if required("file") {
                    problems.push(format!("no {} map of {}", band.key(), body.key()));
                }
                continue;
            };
            for (k, what) in [("file", "map"), ("fine", "finer copy"), ("native", "copy at the full size of the data")] {
                match e.get(k) {
                    None if k != "file" && !required(k) => {}
                    Some(serde_json::Value::String(f)) if !f.is_empty() && Path::new(f).file_name() == Some(std::ffi::OsStr::new(f)) => {
                        let path = dir.join(f);
                        let available = if k == "native" { crate::mosaic::whole_set(&path).is_some() } else { there(&path) };
                        if !available {
                            problems.push(format!("the {} {} of {} ({}) is missing", band.key(), what, body.key(), f));
                        } else if k != "file" {
                            fine += 1;
                        } else {
                            maps += 1;
                        }
                    }
                    _ => problems.push(format!("the entry of the {} map of {} names no {} file", band.key(), body.key(), what)),
                }
            }
        }
    }
    if problems.is_empty() {
        Ok((maps, fine))
    } else {
        Err(problems)
    }
}

/// What the check found.
pub struct Report {
    pub text: String,
    /// The game can start: everything it cannot do without is there.
    pub can_start: bool,
    /// Nothing at all is missing, tools included.
    pub complete: bool,
}

fn size(bytes: u64) -> String {
    if bytes >= 1_000_000_000 {
        format!("{:.1} GB", bytes as f64 / 1e9)
    } else if bytes >= 1_000_000 {
        format!("{:.0} MB", bytes as f64 / 1e6)
    } else {
        format!("{:.0} KB", (bytes as f64 / 1e3).max(1.0))
    }
}

/// Include interrupted tiles outside the presets even when the overview itself is missing.
fn installed_tiles(data: &Path) -> Vec<crate::ctx::TileId> {
    let mut tiles: Vec<_> = std::fs::read_dir(data.join("ctx")).into_iter().flatten().flatten().filter_map(|e| {
        let name = e.file_name();
        let tile = crate::ctx::TileId::parse(name.to_str()?)?;
        (name.to_str()? == tile.name()).then_some(tile)
    }).collect();
    tiles.sort_by_key(|t| t.name());
    tiles
}

/// Checks the data folder; `find` says where a tool is (`jxl::find_tool` in the program).
pub fn check(data: &Path, find: &dyn Fn(&str) -> Option<PathBuf>) -> Report {
    let mut text = format!("marsrover check-data: the data folder is {}\n", data.display());
    let (mut can_start, mut complete, mut to_download) = (true, true, 0.0);
    let have_djxl = find("djxl").is_some();
    for required in [true, false] {
        text += if required { "\nrequired: without these the game cannot start\n" } else { "\noptional: the game starts without them\n" };
        for item in ITEMS.iter().filter(|i| i.without.is_none() == required) {
            // the file itself, or the JPEG XL set it was converted into (`marsrover convert-data`)
            let found = item.files.iter().find_map(|f| {
                let path = data.join(f);
                if let Some(m) = std::fs::metadata(&path).ok().filter(|m| m.len() > 0) {
                    return Some((f.to_string(), size(m.len()), false));
                }
                let (_, index) = crate::mosaic::whole_set(&path)?;
                let bytes: u64 = index.tiles.iter().map(|t| t.bytes).sum();
                let note = format!("{}, JPEG XL {}, {} tiles", size(bytes), index.kind.name(), index.tiles.len());
                Some((crate::mosaic::set_path(Path::new(f)).display().to_string(), note, true))
            });
            match found {
                Some((file, _, true)) if !have_djxl => {
                    complete = false;
                    can_start &= !required;
                    let _ = writeln!(text, "  MISSING  {:<22} {} is stored as JPEG XL and djxl is not installed", item.what, file);
                    let _ = writeln!(text, "           without it: {}", item.without.unwrap_or("the game cannot start"));
                }
                Some((file, note, _)) => match if item.files[0] == BODIES_JSON { body_maps(data).map(Some) } else { Ok(None) } {
                    Ok(maps) => {
                        let maps = maps.map_or(String::new(), |(m, f)| format!(", {} maps and {} finer copies", m, f));
                        let _ = writeln!(text, "  ok       {:<22} {} ({}{})", item.what, file, note, maps);
                    }
                    Err(problems) => {
                        complete = false;
                        let more = if problems.len() > 3 { format!(" and {} more", problems.len() - 3) } else { String::new() };
                        let _ = writeln!(text, "  MISSING  {:<22} {}: {}{}; `make data` makes them (tools/make_bodies.py --repair)", item.what, file, problems[..problems.len().min(3)].join("; "), more);
                        let _ = writeln!(text, "           without it: {}", item.without.unwrap_or("the game cannot start"));
                    }
                },
                None => {
                    complete = false;
                    can_start &= !required;
                    to_download += item.gb;
                    let _ = writeln!(text, "  MISSING  {:<22} {} ({:.1} GB)", item.what, item.files[0], item.gb);
                    let _ = writeln!(text, "           without it: {}", item.without.unwrap_or("the game cannot start"));
                }
            }
        }
    }
    text += "\ntools\n";
    let jxl = find("cjxl").zip(find("djxl"));
    match &jxl {
        Some((c, _)) => {
            let _ = writeln!(text, "  ok       cjxl, djxl             {}: 5 m CTX tiles are converted and read, and so are the rasters stored as JPEG XL", c.display());
        }
        None => {
            complete = false;
            text += "  MISSING  cjxl, djxl             (libjxl: libjxl-tools, libjxl or jpeg-xl): no 5 m CTX imagery, the 232 m colour map is used\n";
        }
    }
    match find("curl") {
        Some(c) => {
            let _ = writeln!(text, "  ok       curl                   {}: 5 m CTX tiles are downloaded when you play in them", c.display());
        }
        None => {
            complete = false;
            text += "  MISSING  curl                   no downloads: 5 m CTX tiles only from `marsrover ctx-import`, else the 232 m colour map\n";
        }
    }
    let store = crate::ctx::CtxStore::new(data);
    let (ready, broken): (Vec<_>, Vec<_>) = installed_tiles(data).into_iter().partition(|t| store.is_ready(*t));
    if !broken.is_empty() {
        complete = false;
        let _ = writeln!(text, "  MISSING  CTX overview, run marsrover ctx-fetch {}", broken.iter().map(|t| t.name()).collect::<Vec<_>>().join(" "));
    }
    let tiles = ready.len();
    let _ = writeln!(text, "\n5 m CTX imagery: {} tiles of 4 x 4 degrees on this computer; a tile you play in is downloaded then (about 1.8 GB, 4 to 30 minutes)", tiles);
    let without = ready.iter().filter(|t| !store.has_quarter(**t)).count();
    if without > 0 {
        complete = false;
        let _ = writeln!(text, "5 m tiles without their quarter-size copy (20 m, for the views of 20 to 80 m pixels; the tile itself is whole): {} of {}; `make data` (`marsrover ctx-fetch all-places`) makes them from the tiles, nothing is downloaded", without, tiles);
    }
    let (places, missing) = places_ready(&store);
    let _ = writeln!(text, "{}", places);
    if missing > 0 {
        complete = false;
        to_download += missing as f64 * CTX_TILE_GB;
    }
    // a tile is there as its picture, or as the mark that its survey has no data there (`Npix<n>.none`, from the server's answer)
    let kept = crate::skymaps::kept_tiles();
    let (mut pictures, mut marked, mut lacking) = (0, 0, Vec::new());
    for &(s, order, npix) in &kept {
        let rel = Path::new(crate::skymaps::HIPS_DIR).join(crate::skymaps::hips_rel(&crate::skymaps::SURVEYS[s], order, npix)).with_extension("jxl");
        if std::fs::metadata(data.join(&rel)).is_ok_and(|m| m.len() > 0) {
            pictures += 1;
        } else if data.join(&rel).with_extension("none").exists() {
            marked += 1;
        } else {
            lacking.push(rel.display().to_string());
        }
    }
    let _ = writeln!(text, "sky survey tiles: {} of the {} that come with the data on this computer ({} pictures, {} marked as having no data in their survey; `marsrover sky-fetch`, about 1.9 GB); the finer ones are downloaded when a close look at the sky needs them", pictures + marked, kept.len(), pictures, marked);
    if !lacking.is_empty() {
        complete = false;
        let more = if lacking.len() > 3 { format!(" and {} more", lacking.len() - 3) } else { String::new() };
        let _ = writeln!(text, "  MISSING  sky survey tiles: {}{}; `marsrover sky-fetch` (or `make data`) gets them", lacking[..lacking.len().min(3)].join(", "), more);
    }
    let cache = crate::overview::path(data);
    let _ = match std::fs::metadata(&cache) {
        Ok(m) => writeln!(text, "global map cache: {} ({}); it is made again by itself when a raster changes", cache.display(), size(m.len())),
        Err(_) => writeln!(text, "global map cache: not made yet; the first start builds it in the background (about 95 s), or `marsrover prepare-overview`"),
    };
    let _ = if !can_start {
        writeln!(text, "\nstate: the game cannot start; `make data` downloads what is missing ({:.1} GB still to download)", to_download)
    } else if !complete {
        writeln!(text, "\nstate: the game starts; what is missing is listed above (`make data` downloads {:.1} GB, the tools are packages of this system)", to_download)
    } else {
        writeln!(text, "\nstate: complete")
    };
    Report { text, can_start, complete }
}

/// The download of one 5 m tile, GB.
const CTX_TILE_GB: f64 = 1.8;

/// How many places of the New game list are ready to play with their 5 m tile (a place beyond the mosaic, at a pole, needs
/// none), and how many tiles they still lack: the data is complete only with all of them (`make data` fetches them).
fn places_ready(store: &crate::ctx::CtxStore) -> (String, usize) {
    let places = &crate::setup::PRESETS;
    let ready = places.iter().filter(|p| crate::ctx::TileId::containing(p.lon, p.lat).is_none_or(|t| store.is_ready(t))).count();
    let missing = crate::setup::tiles_of_places(places.len()).into_iter().filter(|t| !store.is_ready(*t)).count();
    let text = if missing == 0 {
        format!("places of the New game list: all {} ready to play with their 5 m tiles", places.len())
    } else {
        format!("places of the New game list: {} of {} ready to play with their 5 m tiles; `marsrover ctx-fetch all-places` gets the other {} tiles", ready, places.len(), missing)
    };
    (text, missing)
}

/// `check-data --verify`: decodes every chunk of every 5 m tile on this computer (`ctx::verify_tile`), prints each tile
/// and what is wrong with the damaged ones, and how to make them again. Gives the number of damaged tiles. Nothing else is
/// decoded: `check` finds the other JPEG XL sets whole (every tile there, of its size) and the sky survey tiles there.
pub fn verify_tiles(data: &Path) -> usize {
    if crate::jxl::find_tool("djxl").is_none() {
        println!("
--verify: djxl is not installed, so the 5 m tiles cannot be decoded");
        return 1;
    }
    let store = crate::ctx::CtxStore::new(data);
    let tiles = installed_tiles(data);
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(1, 8);
    println!("
verifying the {} 5 m tiles: every chunk and overview decoded ({} at once)", tiles.len(), threads);
    println!("(only the 5 m tiles are decoded: the JPEG XL sets of the other rasters and of the maps of the bodies are checked to be whole, every tile there at the size it was made with, and the sky survey tiles to be there)");
    let mut bad = Vec::new();
    for t in &tiles {
        match crate::ctx::verify_tile(&store.tile_dir(*t), threads) {
            Ok((w, h)) => println!("  ok       {} ({} x {})", t.name(), w, h),
            Err(e) => {
                println!("  DAMAGED  {}: {}", t.name(), e);
                bad.push(t.name());
            }
        }
    }
    if bad.is_empty() {
        println!("5 m tiles: all {} whole", tiles.len());
    } else {
        println!("5 m tiles: {} of {} damaged; make them again by moving their folders safely out of {} and fetching them:", bad.len(), tiles.len(), data.join("ctx").display());
        println!("  marsrover ctx-fetch {}", bad.join(" "));
    }
    bad.len()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn folder(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("marsrover_ready_{}_{}", std::process::id(), name));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn put(dir: &Path, rel: &str) {
        let p = dir.join(rel);
        std::fs::create_dir_all(p.parent().unwrap()).unwrap();
        std::fs::write(p, b"x").unwrap();
    }

    fn put_body_maps(dir: &Path) {
        use crate::bodies::Body;
        let inventory = body_inventory();
        let mut bodies = serde_json::Map::new();
        for body in Body::ALL {
            let mut bands = serde_json::Map::new();
            let recipe = &inventory[body.key()];
            for band in recipe["file"].as_array().unwrap() {
                let mut e = serde_json::json!({"rmax": 1.0, "mean": 0.1, "real": true, "note": "x"});
                for (tier, prefix) in [("file", ""), ("fine", "fine_"), ("native", "native_")] {
                    if recipe[tier].as_array().unwrap().contains(band) {
                        let file = format!("{}_{}{}.png", body.key(), prefix, band.as_str().unwrap());
                        if tier == "native" {
                            let set = crate::mosaic::set_path(&dir.join("bodies/maps").join(&file));
                            put(&set, "q.jxl");
                            let index = serde_json::json!({
                                "format": 1, "complete": true, "source": {"name": file, "bytes": 1}, "kind": "lossless",
                                "distance": 0, "effort": 7, "width": 8, "height": 4, "channels": 1, "bits": 8,
                                "sample_format": 1, "offset": 0, "pixel_scale": null, "tiepoint": null, "depth": 0,
                                "tiles": [[1, 0, 0, 0]], "memory": {"budget": 1, "workers": 1}
                            });
                            std::fs::write(set.join("index.json"), index.to_string()).unwrap();
                        } else {
                            put(dir, &format!("bodies/maps/{}", file));
                        }
                        e[tier] = file.into();
                    }
                }
                bands.insert(band.as_str().unwrap().to_string(), e);
            }
            bodies.insert(body.key(), bands.into());
        }
        std::fs::write(dir.join(BODIES_JSON), serde_json::json!({"version": 1, "gamma": 2.2, "bodies": bodies}).to_string()).unwrap();
    }

    /// The tiles of the sky surveys that come with the data: the first of every survey marked as having no data, the others there.
    fn put_sky(dir: &Path) {
        for (s, order, npix) in crate::skymaps::kept_tiles() {
            let rel = Path::new(crate::skymaps::HIPS_DIR).join(crate::skymaps::hips_rel(&crate::skymaps::SURVEYS[s], order, npix));
            let ext = if npix == 0 && order == crate::skymaps::SURVEYS[s].first { "none" } else { "jxl" };
            put(dir, &rel.with_extension(ext).to_string_lossy());
        }
    }

    #[test]
    fn a_folder_says_what_it_lacks_what_the_game_does_without_it_and_when_it_cannot_start() {
        let tools = |_: &str| Some(PathBuf::from("/usr/bin/tool"));
        let dir = folder("states");
        // nothing there: no start, and everything is still to download
        let r = check(&dir, &tools);
        assert!(!r.can_start && !r.complete, "{}", r.text);
        assert!(r.text.contains("MISSING  elevation model") && r.text.contains("state: the game cannot start"), "{}", r.text);
        // what the game cannot do without, and nothing else: it starts, and says what each missing file costs
        for f in ["spice/de440s.bsp", "spice/mar099s.bsp", DEM_FILE] {
            put(&dir, f);
        }
        let r = check(&dir, &tools);
        assert!(r.can_start && !r.complete, "{}", r.text);
        assert!(r.text.contains("without it: the ground and the map have no colour from orbit") && r.text.contains("without it: the night sky is plain"), "{}", r.text);
        assert!(r.text.contains("ok       elevation model") && r.text.contains("the game starts"), "{}", r.text);
        // either of the two files of the stars is enough (the cache is made from the catalogue and lasts without it)
        put(&dir, STARS_FILE);
        assert!(check(&dir, &tools).text.contains("ok       stars"));
        // everything, and then a tool that is not there
        for f in [MDIM_FILE, THEMIS_DAY_FILE, THEMIS_NIGHT_FILE, MILKYWAY_FILE, crate::skymaps::MILKYWAY_64K, "objects/mars-sites.json", "spice/jup365.bsp", "spice/sat441.bsp"]
            .into_iter()
            .chain(["spice/plu060.bsp", "spice/ura184_part-3.bsp", "spice/nep097.bsp", "spice/codes_300ast_20100725.bsp", crate::stars::NGC_CSV, crate::gravity::FILE])
        {
            put(&dir, f);
        }
        put_body_maps(&dir);
        put_sky(&dir);
        // and the 5 m tiles of the places of the New game list, without which the data is not complete
        let r = check(&dir, &tools);
        assert!(r.can_start && !r.complete && r.text.contains("ctx-fetch all-places"), "{}", r.text);
        for t in crate::setup::tiles_of_places(crate::setup::PRESETS.len()) {
            put(&dir, &format!("ctx/{}/ov.jxl", t.name()));
        }
        // and their quarter-size copies, which the views of 20 to 80 m pixels read
        let r = check(&dir, &tools);
        let n = crate::setup::tiles_of_places(crate::setup::PRESETS.len()).len();
        assert!(r.can_start && !r.complete && r.text.contains(&format!("without their quarter-size copy (20 m, for the views of 20 to 80 m pixels; the tile itself is whole): {} of {}", n, n)), "{}", r.text);
        for t in crate::setup::tiles_of_places(crate::setup::PRESETS.len()) {
            put(&dir, &format!("ctx/{}/{}", t.name(), crate::ctx::M4_DONE));
        }
        let r = check(&dir, &tools);
        assert!(r.can_start && r.complete && r.text.contains("state: complete") && !r.text.contains("quarter-size"), "{}", r.text);
        let r = check(&dir, &|name: &str| (name != "curl").then(|| PathBuf::from("/usr/bin/tool")));
        assert!(r.can_start && !r.complete && r.text.contains("MISSING  curl"), "{}", r.text);
        let r = check(&dir, &|_: &str| None);
        assert!(r.text.contains("MISSING  cjxl, djxl") && r.text.contains("the 232 m colour map is used"), "{}", r.text);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A folder with everything (`check` finds it complete).
    fn complete_folder(name: &str) -> PathBuf {
        let dir = folder(name);
        for item in ITEMS {
            put(&dir, item.files[0]);
        }
        put_body_maps(&dir);
        put_sky(&dir);
        for t in crate::setup::tiles_of_places(crate::setup::PRESETS.len()) {
            put(&dir, &format!("ctx/{}/ov.jxl", t.name()));
            put(&dir, &format!("ctx/{}/{}", t.name(), crate::ctx::M4_DONE));
        }
        dir
    }

    #[test]
    fn an_interrupted_extra_tile_makes_the_folder_incomplete() {
        let dir = complete_folder("interrupted");
        let presets = crate::setup::tiles_of_places(crate::setup::PRESETS.len());
        let t = (-180..180).step_by(4).map(|lon0| crate::ctx::TileId { lon0, lat0: 0 }).find(|t| !presets.contains(t)).unwrap();
        put(&dir, &format!("ctx/{}/c_0_0.jxl", t.name()));
        let r = check(&dir, &|_| Some(PathBuf::from("tool")));
        assert!(!r.complete && r.text.contains(&format!("ctx-fetch {}", t.name())), "{}", r.text);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_missing_map_of_a_body_finer_copy_or_sky_tile_makes_the_data_incomplete_and_is_named() {
        let tools = |_: &str| Some(PathBuf::from("/usr/bin/tool"));
        let dir = complete_folder("named");
        let r = check(&dir, &tools);
        assert!(r.complete && r.text.contains(", 117 maps and 114 finer copies)"), "{}", r.text);
        let n = crate::skymaps::kept_tiles().len();
        let marked = crate::skymaps::SURVEYS.iter().filter(|s| s.first <= s.kept.min(s.last)).count();
        assert!(r.text.contains(&format!("sky survey tiles: {} of the {} that come with the data on this computer ({} pictures, {} marked as having no data", n, n, n - marked, marked)), "{}", r.text);
        // each taken away on its own, then put back
        let (s, order, npix) = crate::skymaps::kept_tiles().into_iter().find(|t| t.2 == 5).unwrap();
        let sky = Path::new(crate::skymaps::HIPS_DIR).join(crate::skymaps::hips_rel(&crate::skymaps::SURVEYS[s], order, npix)).with_extension("jxl").to_string_lossy().to_string();
        for (file, named) in [
            ("bodies/maps/moon_uv.png", "the uv map of moon (moon_uv.png) is missing".to_string()),
            ("bodies/maps/earth_fine_vis.png", "the vis finer copy of earth (earth_fine_vis.png) is missing".to_string()),
            ("bodies/maps/earth_native_vis.jxlset/q.jxl", "the vis copy at the full size of the data of earth (earth_native_vis.png) is missing".to_string()),
            (sky.as_str(), format!("MISSING  sky survey tiles: {}; `marsrover sky-fetch`", sky)),
        ] {
            std::fs::remove_file(dir.join(file)).unwrap();
            let r = check(&dir, &tools);
            assert!(r.can_start && !r.complete && r.text.contains(&named) && !r.text.contains("state: complete"), "{}: {}", file, r.text);
            // an empty file is not one either
            std::fs::write(dir.join(file), b"").unwrap();
            assert!(!check(&dir, &tools).complete, "{}", file);
            put(&dir, file);
            assert!(check(&dir, &tools).complete, "{}", file);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_bodies_json_without_its_maps_or_of_another_shape_is_not_complete() {
        let tools = |_: &str| Some(PathBuf::from("/usr/bin/tool"));
        let dir = complete_folder("manifest");
        let good = std::fs::read_to_string(dir.join(BODIES_JSON)).unwrap();
        let mut odd: serde_json::Value = serde_json::from_str(&good).unwrap();
        odd["bodies"]["io"]["vis"]["file"] = "../maps/io_vis.png".into();
        let mut no_file: serde_json::Value = serde_json::from_str(&good).unwrap();
        no_file["bodies"]["io"]["nir"] = serde_json::json!({"fine": "io_nir.png"});
        let mut missing: serde_json::Value = serde_json::from_str(&good).unwrap();
        missing["bodies"]["earth"]["vis"].as_object_mut().unwrap().remove("native");
        let mut missing_fine = missing.clone();
        missing_fine["bodies"]["earth"]["vis"].as_object_mut().unwrap().remove("fine");
        for (text, named) in [
            (missing.to_string(), "the entry of the vis map of earth names no copy at the full size of the data file"),
            (missing_fine.to_string(), "the entry of the vis map of earth names no finer copy file"),
            (r#"{"version":1,"gamma":2.2,"bodies":{"sun":{}}}"#.to_string(), "no vis map of sun"),
            (r#"{"bodies":[]}"#.to_string(), "bodies.json lists no bodies"),
            ("{".to_string(), "bodies.json cannot be read"),
            (odd.to_string(), "the entry of the vis map of io names no map file"),
            (no_file.to_string(), "the entry of the nir map of io names no map file"),
        ] {
            std::fs::write(dir.join(BODIES_JSON), &text).unwrap();
            let r = check(&dir, &tools);
            assert!(r.can_start && !r.complete && r.text.contains(named), "{}: {}", text, r.text);
        }
        std::fs::write(dir.join(BODIES_JSON), good).unwrap();
        assert!(check(&dir, &tools).complete);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_check_counts_the_places_of_the_new_game_list_whose_tiles_are_here() {
        let dir = folder("places");
        let all = crate::setup::tiles_of_places(crate::setup::PRESETS.len());
        let gale = crate::ctx::TileId::containing(137.4417, -4.5895).unwrap();
        put(&dir, &format!("ctx/{}/ov.jxl", gale.name()));
        // the places on Gale's tile, and those at the poles beyond the mosaic, which need none
        let here = crate::setup::PRESETS.iter().filter(|p| crate::ctx::TileId::containing(p.lon, p.lat).is_none_or(|t| t == gale)).count();
        assert!(here >= 3, "{}", here);
        let r = check(&dir, &|_: &str| None);
        let want = format!("places of the New game list: {} of {} ready to play with their 5 m tiles; `marsrover ctx-fetch all-places` gets the other {} tiles", here, crate::setup::PRESETS.len(), all.len() - 1);
        assert!(r.text.contains(&want), "{}", r.text);
        for t in &all {
            put(&dir, &format!("ctx/{}/ov.jxl", t.name()));
        }
        let r = check(&dir, &|_: &str| None);
        assert!(r.text.contains(&format!("places of the New game list: all {} ready to play with their 5 m tiles", crate::setup::PRESETS.len())), "{}", r.text);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_empty_file_is_not_a_file_of_the_data_set_and_the_downloads_add_up() {
        let dir = folder("empty");
        std::fs::create_dir_all(dir.join("dem")).unwrap();
        std::fs::write(dir.join(DEM_FILE), b"").unwrap();
        let r = check(&dir, &|_: &str| None);
        assert!(r.text.contains("MISSING  elevation model"), "{}", r.text);
        // the whole data set is about 72 GB, as the README says, 66 GB of it what the game cannot do well without (the bodies of the
        // sky beyond the planets are extras)
        let all: f64 = ITEMS.iter().map(|i| i.gb).sum();
        assert!((71.5..73.5).contains(&all), "{}", all);
        let extra = |i: &&Item| i.files[0].starts_with("bodies/") || i.files[0] == crate::stars::NGC_CSV || (i.files[0].starts_with("spice/") && i.without.is_some());
        let game: f64 = ITEMS.iter().filter(|i| !extra(i)).map(|i| i.gb).sum();
        assert!((65.5..67.0).contains(&game), "{}", game);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
