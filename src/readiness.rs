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
    Item { what: "faces of the bodies", files: &["bodies/maps/bodies.json"], gb: 4.0, without: Some("the Sun, the planets and the moons are plain discs at the highest zoom (`make data` fetches the pictures, `make bodies` makes the maps)") },
];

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
                Some((file, note, _)) => {
                    let _ = writeln!(text, "  ok       {:<22} {} ({})", item.what, file, note);
                }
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
    let ready: Vec<crate::ctx::TileId> = std::fs::read_dir(data.join("ctx")).into_iter().flatten().flatten().filter_map(|e| crate::ctx::TileId::parse(&e.file_name().to_string_lossy())).filter(|t| store.is_ready(*t)).collect();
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
    let kept = crate::skymaps::kept_tiles();
    let here = kept
        .iter()
        .filter(|&&(s, order, npix)| {
            let p = data.join(crate::skymaps::HIPS_DIR).join(crate::skymaps::hips_rel(&crate::skymaps::SURVEYS[s], order, npix));
            p.with_extension("jxl").exists() || p.with_extension("none").exists()
        })
        .count();
    let _ = writeln!(text, "sky survey tiles: {} of the {} that come with the data on this computer (`marsrover sky-fetch`, about 1.9 GB); the finer ones are downloaded when a close look at the sky needs them", here, kept.len());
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
/// and what is wrong with the damaged ones, and how to make them again. Gives the number of damaged tiles.
pub fn verify_tiles(data: &Path) -> usize {
    if crate::jxl::find_tool("djxl").is_none() {
        println!("
--verify: djxl is not installed, so the 5 m tiles cannot be decoded");
        return 1;
    }
    let store = crate::ctx::CtxStore::new(data);
    let mut tiles: Vec<crate::ctx::TileId> = std::fs::read_dir(data.join("ctx")).into_iter().flatten().flatten().filter_map(|e| crate::ctx::TileId::parse(&e.file_name().to_string_lossy())).filter(|t| store.is_ready(*t)).collect();
    tiles.sort_by_key(|t| t.name());
    tiles.dedup();
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).clamp(1, 8);
    println!("
verifying the {} 5 m tiles: every chunk and overview decoded ({} at once)", tiles.len(), threads);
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
        println!("5 m tiles: {} of {} damaged; make them again by removing their folders from {} and fetching them:", bad.len(), tiles.len(), data.join("ctx").display());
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
        for f in [MDIM_FILE, THEMIS_DAY_FILE, THEMIS_NIGHT_FILE, MILKYWAY_FILE, crate::skymaps::MILKYWAY_64K, "objects/mars-sites.json", "spice/jup365.bsp", "spice/sat441.bsp", "bodies/maps/bodies.json"]
            .into_iter()
            .chain(["spice/plu060.bsp", "spice/ura184_part-3.bsp", "spice/nep097.bsp", "spice/codes_300ast_20100725.bsp", crate::stars::NGC_CSV, crate::gravity::FILE])
        {
            put(&dir, f);
        }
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
