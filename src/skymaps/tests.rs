use super::*;
use std::io::{BufRead, Write};
use std::net::TcpListener;

fn data() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("data")
}

/// An empty data folder of one test.
fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("marsrover_sky_{}_{}", std::process::id(), name));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("sky")).unwrap();
    dir
}

/// A data folder with the game's 64k Milky Way sets in it (links to the real ones); None when they are not here.
fn with_milky_way(name: &str) -> Option<PathBuf> {
    let full = data().join(MILKYWAY_64K);
    let (set, quarter) = (full.with_extension("jxlset"), crate::convert::quarter_of(&full).with_extension("jxlset"));
    if !set.join(mosaic::INDEX).exists() || !quarter.join(mosaic::INDEX).exists() {
        return None;
    }
    let dir = scratch(name);
    for s in [&set, &quarter] {
        std::os::unix::fs::symlink(s, dir.join("sky").join(s.file_name().unwrap())).unwrap();
    }
    Some(dir)
}

fn radec(ra_deg: f64, dec_deg: f64) -> V3 {
    let (ra, dec) = (ra_deg.to_radians(), dec_deg.to_radians());
    V3::new(dec.cos() * ra.cos(), dec.cos() * ra.sin(), dec.sin())
}

/// A point `r` radians from `d`.
fn away(d: V3, r: f64) -> V3 {
    let (u, v) = basis(d);
    on_ring(d, u, v, r, 0.0)
}

/// The tiles the latest view of `band` wants downloaded.
fn fetched(maps: &SkyMaps, band: SkyBand) -> Vec<TileKey> {
    maps.queue.lock().unwrap().wanted.get(&band).map_or_else(Vec::new, |w| w.iter().filter(|w| w.fetch).map(|w| w.key).collect())
}

fn hips_key(survey: &str, order: u32, d: V3) -> TileKey {
    let k = SURVEYS.iter().position(|s| s.key == survey).unwrap();
    let s = &SURVEYS[k];
    let p = healpix::face_point(d, (1u64 << (order + s.tile_bits)) as f64);
    TileKey::Hips { survey: k as u8, order: order as u8, npix: healpix::nest(order, p.face, (p.x as u64) >> s.tile_bits, (p.y as u64) >> s.tile_bits) }
}

/// A tile of a survey as its server has it: a JPEG (made through the JPEG XL tools) or a PNG of one colour.
fn survey_tile(dir: &Path, s: &Survey, rgb: [u8; 3]) -> Vec<u8> {
    let side = 1usize << s.tile_bits;
    let png = dir.join(format!("tile_{}.png", s.key));
    let alpha = s.ext == "png" && s.key == "galex";
    let px: Vec<u8> = (0..side * side).flat_map(|_| if alpha { vec![rgb[0], rgb[1], rgb[2], 255] } else { rgb.to_vec() }).collect();
    crate::util::write_png(&png, side, side, if alpha { 4 } else { 3 }, &px).unwrap();
    if s.ext == "png" {
        return fs::read(&png).unwrap();
    }
    let (jxl, jpg) = (png.with_extension("jxl"), png.with_extension("jpg"));
    assert!(jxl::spawn_encode_q(&png, &jxl, jxl::Quality::Lossless, 3, 1, Stdio::null()).unwrap().wait().unwrap().success());
    assert!(jxl::spawn_decode(&jxl, &jpg, Stdio::null()).unwrap().wait().unwrap().success());
    fs::read(&jpg).unwrap()
}

/// An HTTP server on this computer that hands out files by their paths (404 for the others; `any` for every path of
/// its prefix), holding the answers while its gate is closed (with `half`, after the first half of a file it has), and
/// counting what was asked for.
pub(crate) struct Server {
    pub(crate) base: String,
    files: Arc<Mutex<HashMap<String, Vec<u8>>>>,
    any: Arc<Mutex<Option<(String, Vec<u8>)>>>,
    hits: Arc<Mutex<Vec<String>>>,
    pub(crate) open: Arc<AtomicBool>,
    half: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        self.open.store(true, Ordering::Relaxed);
    }
}

impl Server {
    pub(crate) fn start() -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let s = Server { base, files: Arc::default(), any: Arc::default(), hits: Arc::default(), open: Arc::new(AtomicBool::new(true)), half: Arc::default(), stop: Arc::new(AtomicBool::new(false)) };
        let (files, any, hits, open, half, stop) = (s.files.clone(), s.any.clone(), s.hits.clone(), s.open.clone(), s.half.clone(), s.stop.clone());
        std::thread::spawn(move || {
            while !stop.load(Ordering::Relaxed) {
                let Ok((mut c, _)) = listener.accept() else {
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                };
                let (files, any, hits, open, half, stop) = (files.clone(), any.clone(), hits.clone(), open.clone(), half.clone(), stop.clone());
                std::thread::spawn(move || {
                    let _ = c.set_nonblocking(false);
                    let mut r = io::BufReader::new(c.try_clone().unwrap());
                    let mut line = String::new();
                    let _ = r.read_line(&mut line);
                    let path = line.split_whitespace().nth(1).unwrap_or("").to_string();
                    let mut h = String::new();
                    while r.read_line(&mut h).is_ok_and(|n| n > 0) && h != "\r\n" {
                        h.clear();
                    }
                    hits.lock().unwrap().push(path.clone());
                    let find = || files.lock().unwrap().get(&path).cloned().or_else(|| any.lock().unwrap().as_ref().filter(|(p, _)| path.starts_with(p.as_str())).map(|a| a.1.clone()));
                    // the first half of a file it has, before the gate
                    let mut sent = None;
                    if half.load(Ordering::Relaxed) && !open.load(Ordering::Relaxed) {
                        if let Some(b) = find() {
                            let n = b.len() / 2;
                            let _ = write!(c, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", b.len()).and_then(|_| c.write_all(&b[..n])).and_then(|_| c.flush());
                            sent = Some((b, n));
                        }
                    }
                    while !open.load(Ordering::Relaxed) && !stop.load(Ordering::Relaxed) {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    if stop.load(Ordering::Relaxed) {
                        // a server that stops answers nothing for good: no tile is marked as missing (a file half sent is
                        // cut short)
                        if sent.is_none() {
                            let _ = write!(c, "HTTP/1.1 503 Stopped\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                        }
                        return;
                    }
                    if let Some((b, n)) = sent {
                        let _ = c.write_all(&b[n..]);
                        return;
                    }
                    let _ = match find() {
                        Some(b) => write!(c, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", b.len()).and_then(|_| c.write_all(&b)),
                        None => write!(c, "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"),
                    };
                });
            }
        });
        s
    }

    /// The path a tile has on the server (`SkyMaps::serve_from`).
    fn path_of(key: TileKey) -> String {
        let TileKey::Hips { survey, order, npix } = key else { panic!("a set tile is not served") };
        let s = &SURVEYS[survey as usize];
        format!("/{}", hips_rel(s, order as u32, npix).to_string_lossy())
    }

    fn put(&self, key: TileKey, body: Vec<u8>) {
        self.files.lock().unwrap().insert(Server::path_of(key), body);
    }

    pub(crate) fn hits(&self) -> Vec<String> {
        self.hits.lock().unwrap().clone()
    }
}

/// Views of `band` until `done` says so (at most `secs` seconds); the last view.
fn view_until<'m>(maps: &'m SkyMaps, band: SkyBand, footprint: f64, dirs: &[V3], stars: &[crate::stars::Star], secs: f64, done: impl Fn(&View) -> bool) -> View<'m> {
    let start = Instant::now();
    loop {
        let v = maps.view(band, footprint, dirs, stars);
        if done(&v) || start.elapsed().as_secs_f64() > secs {
            return v;
        }
        drop(v);
        std::thread::sleep(Duration::from_millis(20));
    }
}

const DEG_PER_640: f64 = PI / 180.0 / 640.0;

/// Maps of the data folder `dir` that may download, from a server that holds every answer back.
fn held(dir: &Path) -> (Arc<SkyMaps>, Server) {
    let server = Server::start();
    server.open.store(false, Ordering::Relaxed);
    let maps = SkyMaps::open(dir).unwrap();
    maps.serve_from(&server.base);
    maps.set_offline(false);
    (maps, server)
}

#[test]
fn a_narrower_view_asks_for_a_finer_map_and_a_wide_view_of_visible_light_for_none() {
    if !jxl::tools_available() {
        return;
    }
    let dir = scratch("levels");
    let (maps, _server) = held(&dir);
    let d = radec(83.8, -5.4);
    // as wide as the game's own picture: it is enough
    assert_eq!(maps.view(SkyBand::Visible, MW4K_PIXEL, &[d], &[]).target_pixel(), None);
    assert!(fetched(&maps, SkyBand::Visible).is_empty());
    // a field of 1 degree on 640 pixels (5.6") wants DSS2 at 3.2", one of 0.01 degree (0.056") Pan-STARRS at 0.2"
    for (fov, survey, order) in [(1.0, "dss2", 7), (0.01, "panstarrs", 11)] {
        let v = maps.view(SkyBand::Visible, fov * DEG_PER_640, &[d], &[]);
        assert!((v.target_pixel().unwrap() / hips_pixel(order + 9) - 1.0).abs() < 1e-9, "{} degrees", fov);
        drop(v);
        assert_eq!(fetched(&maps, SkyBand::Visible), [hips_key(survey, order, d)], "only the most detailed tile is downloaded at {} degrees", fov);
    }
    // the infrared over 120 degrees: the coarsest 2MASS, and every order the game keeps (up to 4) may be fetched
    let v = maps.view(SkyBand::Nir, 120.0 * DEG_PER_640, &[d], &[]);
    assert!((v.target_pixel().unwrap() / hips_pixel(9) - 1.0).abs() < 1e-9);
    drop(v);
    let v = maps.view(SkyBand::Nir, 0.5 * DEG_PER_640, &[d], &[]);
    assert!((v.target_pixel().unwrap() / hips_pixel(8 + 9) - 1.0).abs() < 1e-9, "2MASS at 1.6\" for half a degree (2.8\" pixels)");
    drop(v);
    let mut want = fetched(&maps, SkyBand::Nir);
    want.sort_by_key(|k| if let TileKey::Hips { order, .. } = k { *order } else { 99 });
    assert_eq!(want, [0, 1, 2, 3, 4, 8].map(|o| hips_key("2mass", o, d)));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn where_the_finest_survey_has_no_tile_the_finest_one_that_may_have_it_is_downloaded() {
    if !jxl::tools_available() {
        return;
    }
    let dir = scratch("holes");
    let (maps, _server) = held(&dir);
    // the Small Magellanic Cloud, south of where Pan-STARRS looked
    let d = radec(13.2, -72.8);
    let foot = 0.01 * DEG_PER_640;
    let mark = |k: TileKey| {
        let p = maps.tile_path(k).with_extension("none");
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, b"").unwrap();
    };
    drop(maps.view(SkyBand::Visible, foot, &[d], &[]));
    assert_eq!(fetched(&maps, SkyBand::Visible), [hips_key("panstarrs", 11, d)]);
    // a survey's mark of a missing tile counts at once, the next order down is downloaded instead
    mark(hips_key("panstarrs", 11, d));
    drop(maps.view(SkyBand::Visible, foot, &[d], &[]));
    assert_eq!(fetched(&maps, SkyBand::Visible), [hips_key("panstarrs", 10, d)]);
    mark(hips_key("panstarrs", 10, d));
    drop(maps.view(SkyBand::Visible, foot, &[d], &[]));
    assert_eq!(fetched(&maps, SkyBand::Visible), [hips_key("dss2", 9, d)], "DSS2 covers the whole sky");
    // a direction elsewhere still wants Pan-STARRS
    let north = radec(10.7, 41.3);
    drop(maps.view(SkyBand::Visible, foot, &[d, north], &[]));
    assert_eq!(fetched(&maps, SkyBand::Visible), [hips_key("panstarrs", 11, north), hips_key("dss2", 9, d)]);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_survey_tile_is_downloaded_once_kept_as_jpeg_xl_shown_by_the_badge_while_it_comes_and_a_missing_one_is_remembered() {
    if !jxl::tools_available() || Command::new("curl").arg("--version").output().is_err() {
        return;
    }
    let dir = scratch("download");
    let server = Server::start();
    let d = radec(83.8, -5.4);
    let gone = radec(250.0, 36.5);
    let dss2 = SURVEYS.iter().find(|s| s.key == "dss2").unwrap();
    let key = hips_key("dss2", 5, d);
    server.put(key, survey_tile(&dir, dss2, [90, 140, 200]));
    // 13" pixels want DSS2 at order 5 (12.9"); the gate holds the answer
    let foot = 13.0 * ARCSEC;
    server.open.store(false, Ordering::Relaxed);
    let maps = SkyMaps::open(&dir).unwrap();
    maps.serve_from(&server.base);
    maps.set_offline(false);
    drop(view_until(&maps, SkyBand::Visible, foot, &[d, gone], &[], 10.0, |_| server.hits().len() == 2));
    let a = maps.activity().expect("the badge says what is coming");
    assert_eq!((a.what.as_str(), a.tiles), ("DSS2 O5", 2));
    server.open.store(true, Ordering::Relaxed);
    let v = view_until(&maps, SkyBand::Visible, foot, &[d, gone], &[], 20.0, |v| v.sample(d).is_some() && maps.activity().is_none());
    // the colour of the tile, through DSS2's scale (JPEG keeps it within a step or two)
    let (c, pixel) = v.sample(d).unwrap();
    assert!((pixel / hips_pixel(14) - 1.0).abs() < 1e-9);
    let lut = dss2.cal.lut();
    for (k, want) in [90usize, 140, 200].into_iter().enumerate() {
        assert!(c[k] >= lut[want - 3] && c[k] <= lut[want + 3], "channel {}: {} not near {}", k, c[k], lut[want]);
    }
    assert_eq!(v.sample(gone), None, "no survey has the other tile");
    drop(v);
    assert!(maps.activity().is_none());
    assert_eq!(maps.downloaded(), 1);
    assert!(maps.tile_path(key).exists() && maps.tile_path(hips_key("dss2", 5, gone)).with_extension("none").exists());
    let leftovers: Vec<_> = walk_files(&dir.join(HIPS_DIR)).into_iter().filter(|p| p.to_string_lossy().ends_with(".part")).collect();
    assert!(leftovers.is_empty(), "{:?}", leftovers);
    drop(maps);
    // the next game reads both from the disc and asks the server for nothing
    let again = SkyMaps::open(&dir).unwrap();
    again.serve_from(&server.base);
    again.set_offline(false);
    let v = view_until(&again, SkyBand::Visible, foot, &[d, gone], &[], 10.0, |v| v.sample(d).is_some());
    assert!(v.sample(d).is_some());
    drop(v);
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(server.hits().len(), 2, "{:?}", server.hits());
    assert!(again.activity().is_none());
    // a game that may not go online downloads nothing and says nothing is coming
    let empty = scratch("download_offline");
    let off = SkyMaps::open(&empty).unwrap();
    off.serve_from(&server.base);
    off.set_offline(true);
    let v = view_until(&off, SkyBand::Visible, foot, &[d], &[], 0.5, |_| false);
    assert_eq!(v.sample(d), None);
    assert!(fetched(&off, SkyBand::Visible).is_empty(), "nothing is wanted for download");
    assert!(off.activity().is_none());
    assert_eq!(server.hits().len(), 2);
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&empty);
}

/// The files of `dir` whose names end with `.part`.
fn parts(dir: &Path) -> Vec<PathBuf> {
    walk_files(dir).into_iter().filter(|p| p.to_string_lossy().ends_with(".part")).collect()
}

#[test]
fn at_the_quit_the_downloads_of_the_sky_on_their_way_are_finished_none_starts_and_a_stop_kills_them_leaving_nothing_behind() {
    if !jxl::tools_available() || Command::new("curl").arg("--version").output().is_err() {
        return;
    }
    let dss2 = SURVEYS.iter().find(|s| s.key == "dss2").unwrap();
    let foot = 13.0 * ARCSEC;
    let (d, later) = (radec(83.8, -5.4), radec(250.0, 36.5));
    // a tile half way through its download
    let half_way = |dir: &Path| {
        let (maps, server) = held(dir);
        server.half.store(true, Ordering::Relaxed);
        server.put(hips_key("dss2", 5, d), survey_tile(dir, dss2, [90, 140, 200]));
        drop(view_until(&maps, SkyBand::Visible, foot, &[d], &[], 10.0, |_| maps.transfers() == 1 && !parts(&dir.join(HIPS_DIR)).is_empty()));
        assert_eq!((maps.transfers(), server.hits().len()), (1, 1));
        assert_eq!(parts(&dir.join(HIPS_DIR)).len(), 1, "curl has written a part of it");
        (maps, server)
    };
    // finished: the tile on its way is made, and the one a view asks for now never starts
    let dir = scratch("closing_finish");
    let (maps, server) = half_way(&dir);
    maps.finish_transfers();
    drop(view_until(&maps, SkyBand::Visible, foot, &[d, later], &[], 0.6, |_| false));
    assert_eq!((server.hits().len(), maps.transfers()), (1, 1), "nothing new starts: {:?}", server.hits());
    server.open.store(true, Ordering::Relaxed);
    let t0 = Instant::now();
    while maps.transfers() > 0 && t0.elapsed() < Duration::from_secs(20) {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(maps.transfers(), 0);
    assert!(maps.tile_path(hips_key("dss2", 5, d)).exists(), "the tile on its way was made");
    let later_tile = maps.tile_path(hips_key("dss2", 5, later));
    assert!(!later_tile.exists() && !later_tile.with_extension("none").exists() && server.hits().len() == 1, "the other was never asked for");
    assert!(parts(&dir.join(HIPS_DIR)).is_empty());
    // stopped: curl is killed at once though its server still holds the rest back, and what it wrote is removed
    let dir2 = scratch("closing_stop");
    let (maps2, server2) = half_way(&dir2);
    let t0 = Instant::now();
    maps2.shutdown(Duration::from_secs(10));
    assert!(maps2.transfers() == 0 && t0.elapsed() < Duration::from_secs(3), "stopped in {:?}", t0.elapsed());
    assert!(!server2.open.load(Ordering::Relaxed), "the server never let it finish");
    let tile = maps2.tile_path(hips_key("dss2", 5, d));
    assert!(!tile.exists() && !tile.with_extension("none").exists(), "nothing is kept of it: it is fetched again when needed");
    assert!(parts(&dir2.join(HIPS_DIR)).is_empty(), "{:?}", parts(&dir2.join(HIPS_DIR)));
    drop(view_until(&maps2, SkyBand::Visible, foot, &[d, later], &[], 0.6, |_| false));
    assert_eq!((server2.hits().len(), maps2.transfers()), (1, 0), "and nothing starts after it");
    drop((maps, maps2));
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&dir2);
}

#[test]
fn the_stars_and_nebulae_of_dss2_add_to_the_milky_way_below_them() {
    if !jxl::tools_available() || Command::new("curl").arg("--version").output().is_err() {
        return;
    }
    let Some(dir) = with_milky_way("adds") else { return };
    let server = Server::start();
    let dss2 = SURVEYS.iter().find(|s| s.key == "dss2").unwrap();
    let d = radec(83.8, -5.4);
    server.put(hips_key("dss2", 5, d), survey_tile(&dir, dss2, [60, 60, 60]));
    let maps = SkyMaps::open(&dir).unwrap();
    maps.serve_from(&server.base);
    maps.set_offline(false);
    let milky = view_until(&maps, SkyBand::Visible, 20.0 * ARCSEC, &[d], &[], 30.0, |v| v.raw(d).is_some_and(|(_, px)| px < 25.0 * ARCSEC));
    let base = milky.raw(d).unwrap().0;
    drop(milky);
    let v = view_until(&maps, SkyBand::Visible, 13.0 * ARCSEC, &[d], &[], 30.0, |v| v.sample(d).is_some_and(|(_, px)| px < 13.0 * ARCSEC));
    let (c, _) = v.sample(d).unwrap();
    let lut = dss2.cal.lut();
    for k in 0..3 {
        let survey = c[k] - base[k];
        assert!(survey >= lut[57] && survey <= lut[63], "channel {}: {} is the Milky Way {} and DSS2 {}", k, c[k], base[k], lut[60]);
    }
    drop(v);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn sky_fetch_downloads_the_kept_tiles_that_are_not_here_and_marks_those_the_surveys_lack() {
    if !jxl::tools_available() || Command::new("curl").arg("--version").output().is_err() {
        return;
    }
    let all = kept_tiles();
    // 2MASS, GALEX and WISE W3 to order 4, Haslam to 2, NVSS and SUMSS from 2 to 4
    assert_eq!(all.len(), 3 * 12 * 341 + 12 * 21 + 2 * 12 * (16 + 64 + 256));
    assert!(all.iter().all(|&(k, o, _)| SURVEYS[k].band != SkyBand::Visible && o <= SURVEYS[k].kept));
    let dir = scratch("fetch");
    let server = Server::start();
    let wise = SURVEYS.iter().position(|s| s.key == "wise_w3").unwrap();
    let (have, lack) = ((wise, 1, 7u64), (wise, 1, 8u64));
    server.put(TileKey::Hips { survey: wise as u8, order: 1, npix: 7 }, survey_tile(&dir, &SURVEYS[wise], [128, 128, 128]));
    let quiet = |_: &str| {};
    assert_eq!(fetch_kept(&dir, Some(&server.base), &[have, lack], 2, &quiet), (1, 1, 0));
    assert!(kept_path(&dir, have.0, have.1, have.2).exists());
    assert!(kept_path(&dir, lack.0, lack.1, lack.2).with_extension("none").exists());
    let maps = SkyMaps::open(&dir).unwrap();
    assert_eq!(maps.tile_path(TileKey::Hips { survey: wise as u8, order: 1, npix: 7 }), kept_path(&dir, have.0, have.1, have.2), "the game finds them where sky-fetch puts them");
    // a server that cannot be reached: the tiles fail and nothing is marked
    let gone = (wise, 1, 9u64);
    assert_eq!(fetch_kept(&dir, Some("http://127.0.0.1:9"), &[gone], 1, &quiet), (0, 0, 1));
    assert!(!kept_path(&dir, gone.0, gone.1, gone.2).exists() && !kept_path(&dir, gone.0, gone.1, gone.2).with_extension("none").exists());
    let _ = fs::remove_dir_all(&dir);
}

fn walk_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if let Ok(rd) = fs::read_dir(dir) {
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                out.extend(walk_files(&p));
            } else {
                out.push(p);
            }
        }
    }
    out
}

#[test]
fn round_a_bright_star_that_the_game_draws_itself_a_survey_gives_way_to_the_maps_of_the_milky_way() {
    if !jxl::tools_available() || Command::new("curl").arg("--version").output().is_err() {
        return;
    }
    let Some(dir) = with_milky_way("spot") else { return };
    let server = Server::start();
    let galex = SURVEYS.iter().find(|s| s.key == "galex").unwrap();
    *server.any.lock().unwrap() = Some(("/galex/".to_string(), survey_tile(&dir, galex, [200, 200, 200])));
    let maps = SkyMaps::open(&dir).unwrap();
    maps.serve_from(&server.base);
    maps.set_offline(false);
    let d = radec(326.05, 9.875);
    let star = crate::stars::Star { dir: [d.x as f32, d.y as f32, d.z as f32], mag: 2.0, rgb: [1.0; 3] };
    let reach = galex.halo(2.0);
    assert!((reach / ARCSEC - 516.0).abs() < 2.0, "{}", reach / ARCSEC);
    let (inner, fading, outside) = (away(d, 0.5 * reach), away(d, 0.85 * reach), away(d, 1.1 * reach));
    let dirs = [d, inner, fading, outside];
    let foot = 3.3 * ARCSEC;
    let ready = |v: &View| dirs.iter().all(|&p| v.raw(p).is_some_and(|(_, px)| px < 4.0 * ARCSEC)) && maps.activity().is_none();
    let plain = view_until(&maps, SkyBand::Uv, foot, &dirs, &[], 60.0, ready);
    assert!(ready(&plain), "the tiles came");
    let flat = galex.cal.lut()[200];
    for &p in &dirs {
        let c = plain.sample(p).unwrap().0;
        assert!(c.iter().all(|&x| (x - flat).abs() < 1e-6), "without the star the survey shows everywhere: {:?}", c);
    }
    drop(plain);
    // the visible 64k map, as the band of the game's own light shows it at the same places
    let milky = view_until(&maps, SkyBand::Visible, 20.0 * ARCSEC, &dirs, &[], 30.0, |v| dirs.iter().all(|&p| v.raw(p).is_some_and(|(_, px)| px < 25.0 * ARCSEC)));
    let mw = |p: V3| milky.raw(p).unwrap().0;
    let spotted = view_until(&maps, SkyBand::Uv, foot, &dirs, std::slice::from_ref(&star), 20.0, |v| dirs.iter().all(|&p| v.sample(p).is_some()));
    let at = |p: V3| spotted.sample(p).unwrap().0;
    assert!(at(outside).iter().all(|&x| (x - flat).abs() < 1e-6), "beyond its reach the survey is untouched: {:?}", at(outside));
    assert_eq!(at(inner), mw(inner), "well within it the maps of the Milky Way stand in");
    let (f, m) = (at(fading), mw(fading));
    for k in 0..3 {
        assert!((f[k] - m[k]) * (flat - f[k]) > 0.0 || (m[k] - flat).abs() < 1e-6, "towards its edge the survey fades back in: {:?} between {:?} and {}", f, m, flat);
    }
    // its own small picture on the 64k map (3 of its pixels) is filled in from the sky round it: in its middle, the mean
    // of the sky on the rim
    let (u, v) = basis(d);
    let rim: Vec<[f32; 3]> = (0..12).map(|k| mw(on_ring(d, u, v, 3.0 * TAU / 65536.0, k as f64 / 12.0))).collect();
    let mean: [f32; 3] = std::array::from_fn(|c| rim.iter().map(|r| r[c]).sum::<f32>() / 12.0);
    let centre = at(d);
    assert!((0..3).all(|c| (centre[c] - mean[c]).abs() <= 1e-4 * mean[c].max(1e-3)), "{:?} is not the sky round it, {:?}", centre, mean);
    assert!((0..3).any(|c| (mw(d)[c] - mean[c]).abs() > 1e-3 * mean[c].max(1e-3)), "the 64k map shows the star: {:?} against {:?}", mw(d), mean);
    drop((milky, spotted));
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn the_64k_milky_way_is_as_bright_as_the_games_picture_that_it_refines() {
    if !jxl::tools_available() {
        return;
    }
    let Some(dir) = with_milky_way("bright") else { return };
    let Ok(mw4k) = crate::stars::MilkyWay::load_any(&data().join(crate::stars::MILKYWAY_FILE)) else { return };
    let maps = SkyMaps::open(&dir).unwrap();
    maps.set_offline(true);
    // galactic places: the plane towards the centre and Cygnus, the poles' sides
    let to_icrf = |l: f64, b: f64| {
        let g = V3::new(b.to_radians().cos() * l.to_radians().cos(), b.to_radians().cos() * l.to_radians().sin(), b.to_radians().sin());
        let m = healpix::ICRF_TO_GALACTIC;
        V3::new(m[0][0] * g.x + m[1][0] * g.y + m[2][0] * g.z, m[0][1] * g.x + m[1][1] * g.y + m[2][1] * g.z, m[0][2] * g.x + m[1][2] * g.y + m[2][2] * g.z)
    };
    let mut ratios = Vec::new();
    for (l, b) in [(5.0, 1.0), (10.0, -3.0), (80.0, 2.0), (285.0, -1.0), (30.0, 40.0), (200.0, -50.0), (120.0, 60.0), (300.0, -35.0)] {
        let d = to_icrf(l, b);
        let (u, v) = basis(d);
        // the 64k map over one pixel of the 4k picture
        let pts: Vec<V3> = (0..81).map(|i| (d + u * (MW4K_PIXEL * ((i % 9) as f64 / 8.0 - 0.5)) + v * (MW4K_PIXEL * ((i / 9) as f64 / 8.0 - 0.5))).unit()).collect();
        let view = view_until(&maps, SkyBand::Visible, 20.0 * ARCSEC, &pts, &[], 30.0, |v| pts.iter().all(|&p| v.raw(p).is_some_and(|(_, px)| px < 25.0 * ARCSEC)));
        let fine: f32 = pts.iter().map(|&p| view.raw(p).unwrap().0[1]).sum::<f32>() / pts.len() as f32;
        let coarse = mw4k.sample(d)[1];
        ratios.push(fine / coarse.max(1e-6));
    }
    ratios.sort_by(|a, b| a.total_cmp(b));
    let median = ratios[ratios.len() / 2];
    assert!((0.7..1.4).contains(&median), "zooming in past the 4k picture keeps the brightness of the sky: {:?}", ratios);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn the_tiles_of_a_survey_lie_the_way_the_stars_of_the_catalogue_do() {
    if !jxl::tools_available() {
        return;
    }
    let Ok(cat) = crate::stars::StarCatalog::load(&data().join(crate::stars::STARS_FILE)) else { return };
    // the infrared tiles of order 4 (25.8") that come with the data
    let maps = SkyMaps::open(&data()).unwrap();
    maps.set_offline(true);
    let foot = 26.0 * ARCSEC;
    let px = hips_pixel(4 + 9);
    let (mut brighter, mut tried) = (0, 0);
    // stars of magnitude 4 to 6: the halo of a brighter one is burnt out further than the ring round it
    for s in cat.stars.iter().filter(|s| (4.0..6.0).contains(&s.mag)) {
        let d = V3::new(s.dir[0] as f64, s.dir[1] as f64, s.dir[2] as f64);
        if !maps.tile_path(hips_key("2mass", 4, d)).exists() {
            continue;
        }
        let (u, v) = basis(d);
        let ring: Vec<V3> = (0..8).map(|k| on_ring(d, u, v, 6.0 * px, k as f64 / 8.0)).collect();
        let mut dirs = vec![d];
        dirs.extend(&ring);
        let view = view_until(&maps, SkyBand::Nir, foot, &dirs, &[], 10.0, |v| dirs.iter().all(|&p| v.raw(p).is_some_and(|(_, q)| q < 30.0 * ARCSEC)));
        let Some((c, _)) = view.raw(d) else { continue };
        let mut around: Vec<f32> = ring.iter().filter_map(|&p| view.raw(p)).map(|r| r.0[1]).collect();
        around.sort_by(|a, b| a.total_cmp(b));
        tried += 1;
        if c[1] > 2.0 * around[around.len() / 2] {
            brighter += 1;
        }
        if tried == 30 {
            break;
        }
    }
    if tried < 10 {
        return;
    }
    assert!(brighter * 10 >= tried * 9, "a star of the catalogue is a bright spot where the tiles put it: {} of {}", brighter, tried);
}
