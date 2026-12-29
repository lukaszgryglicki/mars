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

/// A data folder with the game's 64k Milky Way sets in it (links to the real ones); None (and a line that says so) when they
/// are not here.
fn with_milky_way(name: &str) -> Option<PathBuf> {
    let full = data().join(MILKYWAY_64K);
    let (set, quarter) = (full.with_extension("jxlset"), crate::convert::quarter_of(&full).with_extension("jxlset"));
    if let Some(s) = [&set, &quarter].into_iter().find(|s| !s.join(mosaic::INDEX).exists()) {
        eprintln!("SKIP: the Milky Way set {} is not on this computer", s.display());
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

    pub(crate) fn hold_image(&self, key: TileKey, dir: &Path) {
        let TileKey::Hips { survey, .. } = key else { panic!() };
        self.put(key, survey_tile(dir, &SURVEYS[survey as usize], [40, 60, 80]));
        self.open.store(false, Ordering::Relaxed);
        self.half.store(true, Ordering::Relaxed);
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
        eprintln!("skipped: cjxl/djxl missing");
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
        eprintln!("skipped: cjxl/djxl missing");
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
        eprintln!("skipped: cjxl/djxl or curl missing");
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
        eprintln!("skipped: cjxl/djxl or curl missing");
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
        eprintln!("skipped: cjxl/djxl or curl missing");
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
        eprintln!("skipped: cjxl/djxl or curl missing");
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
    assert!(survey_ok(&dir, &have) && survey_ok(&dir, &lack));
    let extra = (wise, 6, 235);
    let path = kept_path(&dir, extra.0, extra.1, extra.2);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path.with_extension("jpg.part"), []).unwrap();
    assert_eq!(installed_sky(&dir).unwrap(), vec![have, extra]);
    assert!(!survey_ok(&dir, &extra));
    fs::write(&path, b"broken").unwrap();
    assert!(!survey_ok(&dir, &extra));
    server.put(TileKey::Hips { survey: wise as u8, order: 6, npix: 235 }, survey_tile(&dir, &SURVEYS[wise], [80, 80, 80]));
    assert_eq!(fetch_kept(&dir, Some(&server.base), &[extra], 1, &quiet), (1, 0, 0));
    assert!(survey_ok(&dir, &extra));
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
        eprintln!("skipped: cjxl/djxl or curl missing");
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
    let spot = spotted.spots.at(d).unwrap();
    let rim_angle = away(d, spot.core).dot(spot.dir).acos();
    assert!((rim_angle - spot.core).abs() < 0.05 * ARCSEC, "catalogue core radius was {} arcseconds", rim_angle / ARCSEC);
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
        eprintln!("skipped: cjxl/djxl missing");
        return;
    }
    let Some(dir) = with_milky_way("bright") else { return };
    let file = data().join(crate::stars::MILKYWAY_FILE);
    if !file.exists() && !mosaic::set_path(&file).exists() {
        eprintln!("SKIP: the 4k Milky Way is not on this computer");
        return;
    }
    let mw4k = crate::stars::MilkyWay::load_any(&file).unwrap_or_else(|e| panic!("the 4k Milky Way {} does not open: {}", file.display(), e));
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
fn every_pixel_of_the_64k_milky_way_is_kept_and_drawn_at_the_highest_zoom_and_its_quarter_size_copy_only_in_wider_views() {
    if !jxl::tools_available() {
        eprintln!("skipped: cjxl/djxl missing");
        return;
    }
    let Some(dir) = with_milky_way("every_pixel") else { return };
    let maps = SkyMaps::open(&dir).unwrap();
    maps.set_offline(true);
    let full = maps.sets[SET_64K as usize].as_ref().unwrap();
    let Some(quarter) = maps.sets[SET_QUARTER as usize].as_ref() else {
        eprintln!("SKIP: the quarter-size copy of the 64k Milky Way does not name the revision it was made from (make convert makes it again)");
        let _ = fs::remove_dir_all(&dir);
        return;
    };
    // the whole picture, cut in quarters and the quarters in quarters, beside a copy of a quarter of its width and height
    assert_eq!((full.index.layout.width, full.index.layout.height), (65536, 32768));
    assert_eq!(full.index.tiles.len(), 1 << (2 * full.index.depth));
    assert_eq!((quarter.index.layout.width * 4, quarter.index.layout.height * 4), (65536, 32768));
    let d = radec(266.4, -28.9);
    // the views of pixels finer than the copy's take the whole picture, down to the narrowest field (the surveys finer
    // still are not on this computer: the whole picture stays under them)
    for (arcsec, want) in [(300.0, quarter.pixel()), (80.0, quarter.pixel()), (79.0, full.pixel()), (20.0, full.pixel()), (5.0, full.pixel()), (1.0, full.pixel())] {
        let v = view_until(&maps, SkyBand::Visible, arcsec * ARCSEC, &[d], &[], 30.0, |v| v.raw(d).is_some_and(|(_, px)| (px / want - 1.0).abs() < 1e-9));
        let px = v.raw(d).map(|(_, px)| px / ARCSEC);
        eprintln!("view pixels {:>5.1}\": the Milky Way drawn from the map of {:.2}\" pixels", arcsec, px.unwrap_or(f64::NAN));
        assert!(px.is_some_and(|p| (p * ARCSEC / want - 1.0).abs() < 1e-9), "{}\" pixels: drawn from {:?}\" pixels, not {:.2}\"", arcsec, px, want / ARCSEC);
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn the_tiles_of_a_survey_lie_the_way_the_stars_of_the_catalogue_do() {
    if !jxl::tools_available() {
        eprintln!("skipped: cjxl/djxl missing");
        return;
    }
    let file = data().join(crate::stars::STARS_FILE);
    if !file.exists() {
        eprintln!("SKIP: the star catalogue is not on this computer");
        return;
    }
    let cat = crate::stars::StarCatalog::load(&file).unwrap_or_else(|e| panic!("the star catalogue {} does not open: {}", file.display(), e));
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
        eprintln!("SKIP: only {} stars of the catalogue lie on the infrared tiles that are on this computer", tried);
        return;
    }
    assert!(brighter * 10 >= tried * 9, "a star of the catalogue is a bright spot where the tiles put it: {} of {}", brighter, tried);
}

/// A floating point Milky Way of one colour, as the 64k map is stored.
fn write_flat_sky(path: &Path, w: usize, h: usize, rgb: [f32; 3]) {
    use exr::prelude::*;
    let channels = SpecificChannels::rgb(|p: Vec2<usize>| {
        // a little texture, so that the brightness has a spread to find its white in
        let k = 1.0 + 0.3 * ((p.x() * 7 + p.y() * 13) % 11) as f32 / 11.0;
        (f16::from_f32(rgb[0] * k), f16::from_f32(rgb[1] * k), f16::from_f32(rgb[2] * k))
    });
    Image::from_encoded_channels((w, h), Encoding::SMALL_LOSSLESS, channels).write().to_file(path).unwrap();
}

/// The quarter-size copy of the Milky Way belongs to the revision of the picture it was made from: a new picture
/// converted when the memory allows no copy removes the old copy, and a copy and a whole picture of two revisions (an
/// update stopped half way, either way round) are never used together; the copy of another file is never touched.
#[test]
fn the_quarter_size_copy_of_an_earlier_milky_way_is_never_used_with_the_new_one() {
    if !crate::jxl::tools_available() {
        eprintln!("skipped: cjxl/djxl missing");
        return;
    }
    // the game's own copy is used when it names the revision of the set (`convert-data` makes a copy made before the copies
    // did again)
    if let Some(real) = with_milky_way("quarter_revision_real") {
        let maps = SkyMaps::open(&real).unwrap();
        let named = real.join("sky").join(crate::convert::quarter_of(Path::new(MILKYWAY_64K)).with_extension(mosaic::SUFFIX).file_name().unwrap()).join(crate::convert::QUARTER_FILE).is_file();
        assert!(maps.sets[SET_QUARTER as usize].is_some() == named && maps.sets[SET_64K as usize].is_some(), "the 64k Milky Way and its quarter-size copy");
        let _ = fs::remove_dir_all(&real);
    }
    let dir = scratch("quarter_revision");
    let full = dir.join(MILKYWAY_64K);
    let (w, h) = (1024usize, 512usize);
    let quarter_bytes = (w / 4 * h / 4 * 3 * 5) as u64;
    let opts = |budget: u64| crate::convert::Options { budget, jobs: 2, keep_source: true, tile_pixels: 100_000 };
    let (with_copy, without_copy) = (opts(mosaic::DEFAULT_BUDGET), opts((1 << 30) + quarter_bytes - 1));
    let convert = |o: &crate::convert::Options| {
        let out = crate::convert::run(&dir, &[], o, &|_| {});
        assert!(out.iter().all(|o| matches!(o.status, crate::convert::Status::Converted(_))), "{:?}", out.iter().map(|o| format!("{} {:?}", o.rel, o.status)).collect::<Vec<_>>());
    };
    let (set, qset) = (mosaic::set_path(&full), mosaic::set_path(&crate::convert::quarter_of(&full)));
    let colour = |maps: &SkyMaps, k: usize| -> [u8; 3] {
        let m = maps.sets[k].as_ref().unwrap();
        let tile = m.decode(0).unwrap();
        [tile.px[0], tile.px[1], tile.px[2]]
    };
    let blueish = |c: [u8; 3]| c[2] as i32 > c[0] as i32 + 40;
    // the first picture, blue, and its copy
    write_flat_sky(&full, w, h, [0.001, 0.03, 0.25]);
    convert(&with_copy);
    let maps = SkyMaps::open(&dir).unwrap();
    assert!(blueish(colour(&maps, SET_QUARTER as usize)) && blueish(colour(&maps, SET_64K as usize)), "both of the blue picture");
    // copies of the sets outside the data folder
    let aside = dir.with_extension("aside");
    let _ = fs::remove_dir_all(&aside);
    fs::create_dir_all(&aside).unwrap();
    let save = |from: &Path, to: &str| {
        let to = aside.join(to);
        std::process::Command::new("cp").arg("-a").arg(from).arg(&to).status().unwrap();
        to
    };
    let (old_set, old_qset) = (save(&set, "old_set"), save(&qset, "old_qset"));
    // a new picture, red, under the same name, converted with too little memory for a copy: the blue copy goes
    std::thread::sleep(std::time::Duration::from_millis(20));
    write_flat_sky(&full, w, h, [0.25, 0.03, 0.001]);
    convert(&without_copy);
    assert!(!qset.exists(), "the copy of the blue picture is removed");
    let maps = SkyMaps::open(&dir).unwrap();
    assert!(maps.sets[SET_QUARTER as usize].is_none() && !blueish(colour(&maps, SET_64K as usize)), "the red picture alone");
    // the blue copy left with the red picture (its removal stopped half way): not used
    std::process::Command::new("cp").arg("-a").arg(&old_qset).arg(&qset).status().unwrap();
    assert!(SkyMaps::open(&dir).unwrap().sets[SET_QUARTER as usize].is_none(), "a copy of the blue picture with the red one");
    let out = crate::convert::run(&dir, &["sky/milkyway_2020_64k_gal_quarter.jxlset".into()], &with_copy, &|_| {});
    assert_eq!(out.len(), 1);
    assert!(!blueish(colour(&SkyMaps::open(&dir).unwrap(), SET_QUARTER as usize)));
    // the red copy made, the red picture not yet in place (the blue set still is): while the red original is here the blue
    // set is not whole, and the red copy is the picture; once the original is gone the blue set is used, without the copy
    fs::remove_dir_all(&qset).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(20));
    write_flat_sky(&full, w, h, [0.25, 0.03, 0.001]);
    convert(&with_copy);
    let red_set = save(&set, "red_set");
    fs::remove_dir_all(&set).unwrap();
    std::process::Command::new("cp").arg("-a").arg(&old_set).arg(&set).status().unwrap();
    let maps = SkyMaps::open(&dir).unwrap();
    assert!(maps.sets[SET_64K as usize].is_none() && !blueish(colour(&maps, SET_QUARTER as usize)), "the red copy of the red original alone");
    fs::remove_file(&full).unwrap();
    let maps = SkyMaps::open(&dir).unwrap();
    assert!(maps.sets[SET_QUARTER as usize].is_none() && blueish(colour(&maps, SET_64K as usize)), "a copy of the red picture with the blue one");
    // both red: used together
    fs::remove_dir_all(&set).unwrap();
    std::process::Command::new("cp").arg("-a").arg(&red_set).arg(&set).status().unwrap();
    let maps = SkyMaps::open(&dir).unwrap();
    assert!(!blueish(colour(&maps, SET_QUARTER as usize)) && !blueish(colour(&maps, SET_64K as usize)), "both of the red picture");
    // a floating point picture of its own that has the copy's name is not the copy, also without the 64k map
    let _ = fs::remove_dir_all(&dir);
    let dir = scratch("quarter_revision");
    write_flat_sky(&crate::convert::quarter_of(&full).with_extension("exr"), w, h, [0.25, 0.03, 0.001]);
    convert(&with_copy);
    assert!(mosaic::set_path(&crate::convert::quarter_of(&full)).join(mosaic::INDEX).exists());
    assert!(SkyMaps::open(&dir).unwrap().sets[SET_QUARTER as usize].is_none(), "another picture is not the copy");
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&aside);
}

/// A worker that has looked for a tile is held here, before what it found counts, while a test has a `Gate` for that tile
/// of its data folder.
struct Gate {
    data: PathBuf,
    key: TileKey,
    reached: std::sync::mpsc::SyncSender<()>,
    release: std::sync::mpsc::Receiver<()>,
}

static GATE: Mutex<Option<Gate>> = Mutex::new(None);

pub(super) fn gate(data: &Path, key: TileKey) {
    let held = {
        let mut g = GATE.lock().unwrap_or_else(|e| e.into_inner());
        if g.as_ref().is_some_and(|g| g.data == data && g.key == key) {
            g.take()
        } else {
            None
        }
    };
    if let Some(g) = held {
        let _ = g.reached.send(());
        let _ = g.release.recv_timeout(Duration::from_secs(10));
    }
}

/// A view that may download a tile while a worker of an earlier view, which might only read it, finds it not here: the
/// earlier answer does not take the download off the list.
#[test]
fn a_tile_not_here_for_an_earlier_view_stays_wanted_by_a_later_view_that_may_download_it() {
    if !jxl::tools_available() {
        eprintln!("skipped: cjxl/djxl missing");
        return;
    }
    let dir = scratch("not_here_race");
    let (maps, server) = held(&dir);
    let d = radec(13.2, -72.8);
    let foot = 0.01 * DEG_PER_640;
    let (top, below) = (hips_key("panstarrs", 11, d), hips_key("panstarrs", 10, d));
    let (reached, at_gate) = std::sync::mpsc::sync_channel(1);
    let (let_go, release) = std::sync::mpsc::sync_channel(1);
    *GATE.lock().unwrap() = Some(Gate { data: dir.clone(), key: below, reached, release });
    // the first view downloads the finest tile and only reads the one below it, which is held once it is found not here
    drop(maps.view(SkyBand::Visible, foot, &[d], &[]));
    assert_eq!(fetched(&maps, SkyBand::Visible), [top]);
    at_gate.recv_timeout(Duration::from_secs(10)).expect("a worker looked for the tile below");
    // the finest tile turns out missing: the next view may download the one below
    let p = maps.tile_path(top).with_extension("none");
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, b"").unwrap();
    drop(maps.view(SkyBand::Visible, foot, &[d], &[]));
    assert_eq!(fetched(&maps, SkyBand::Visible), [below]);
    let_go.send(()).unwrap();
    let start = Instant::now();
    while maps.queue.lock().unwrap().busy.contains(&below) {
        assert!(start.elapsed() < Duration::from_secs(10));
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(fetched(&maps, SkyBand::Visible), [below]);
    assert_eq!(maps.transfers(), 1);
    server.open.store(true, Ordering::Relaxed);
    while !server.hits().contains(&Server::path_of(below)) {
        assert!(start.elapsed() < Duration::from_secs(10), "the download of the later view was lost: {:?}", server.hits());
        std::thread::sleep(Duration::from_millis(2));
    }
    assert_eq!(server.hits(), [Server::path_of(top), Server::path_of(below)]);
    maps.shutdown(Duration::from_millis(500));
    let _ = fs::remove_dir_all(&dir);
}

/// A quarter-size copy made before the copies named the revision of their picture, of another picture of the same size
/// and tone, beside the set of the picture whose original is gone: never used, and `convert-data` makes it again from the
/// set, after which every zoom shows the picture of the set.
#[test]
fn a_quarter_size_copy_that_does_not_name_its_revision_is_not_used_until_convert_data_makes_it_again_from_the_set() {
    if !crate::jxl::tools_available() {
        eprintln!("skipped: cjxl/djxl missing");
        return;
    }
    let dir = scratch("quarter_legacy");
    let full = dir.join(MILKYWAY_64K);
    let (w, h) = (1024usize, 512usize);
    let opts = |keep_source: bool| crate::convert::Options { budget: mosaic::DEFAULT_BUDGET, jobs: 2, keep_source, tile_pixels: 100_000 };
    let (set, qset) = (mosaic::set_path(&full), mosaic::set_path(&crate::convert::quarter_of(&full)));
    // the blue picture's copy, as a copy made before the copies named their picture
    write_flat_sky(&full, w, h, [0.001, 0.03, 0.25]);
    crate::convert::run(&dir, &[], &opts(true), &|_| {});
    let aside = dir.with_extension("aside");
    let _ = fs::remove_dir_all(&aside);
    fs::create_dir_all(&aside).unwrap();
    let blue_copy = aside.join("blue_copy");
    assert!(std::process::Command::new("cp").arg("-a").arg(&qset).arg(&blue_copy).status().unwrap().success());
    fs::remove_file(blue_copy.join(crate::convert::QUARTER_FILE)).unwrap();
    // the red picture converted, its original deleted; the blue copy beside it, with the tone of the red set
    std::thread::sleep(Duration::from_millis(20));
    write_flat_sky(&full, w, h, [0.25, 0.03, 0.001]);
    crate::convert::run(&dir, &[], &opts(false), &|_| {});
    assert!(!full.exists() && set.join(mosaic::INDEX).exists());
    fs::remove_dir_all(&qset).unwrap();
    assert!(std::process::Command::new("cp").arg("-a").arg(&blue_copy).arg(&qset).status().unwrap().success());
    fs::copy(set.join(crate::convert::TONE_FILE), qset.join(crate::convert::TONE_FILE)).unwrap();
    let red = |c: [f32; 3]| c[0] > c[2] * 10.0;
    let maps = SkyMaps::open(&dir).unwrap();
    assert!(maps.sets[SET_QUARTER as usize].is_none() && maps.sets[SET_64K as usize].is_some(), "the copy that does not name its revision is not used");
    drop(maps);
    // convert-data makes it again from the set, once
    let said = std::sync::Mutex::new(Vec::new());
    let out = crate::convert::run(&dir, &[], &opts(false), &|l| said.lock().unwrap().push(l.to_string()));
    assert!(out.len() == 1 && out[0].rel.ends_with("_quarter.jxlset") && matches!(out[0].status, crate::convert::Status::Converted(_)), "{:?} {:?}", out, said.lock().unwrap());
    assert!(crate::convert::run(&dir, &[], &opts(false), &|_| {}).is_empty(), "made once");
    let maps = SkyMaps::open(&dir).unwrap();
    let (q, whole) = (maps.sets[SET_QUARTER as usize].as_ref().expect("the copy made again is used"), maps.sets[SET_64K as usize].as_ref().unwrap());
    assert_eq!((q.index.layout.width, q.index.layout.height), (w / 4, h / 4));
    // every zoom shows the red picture: the copy is the mean of the boxes of 4 x 4 pixels of the set
    let (qt, wt) = (q.decode(0).unwrap(), whole.decode(0).unwrap());
    let (mut worst, mut n) = (0.0f32, 0);
    for y in 0..qt.h.min(wt.h / 4) {
        for x in 0..qt.w.min(wt.w / 4) {
            let mean: [f32; 3] = std::array::from_fn(|c| (0..16).map(|k| whole.lut[wt.px[((y * 4 + k / 4) * wt.w + x * 4 + k % 4) * 3 + c] as usize]).sum::<f32>() / 16.0);
            let got: [f32; 3] = std::array::from_fn(|c| q.lut[qt.px[(y * qt.w + x) * 3 + c] as usize]);
            worst = (0..3).map(|c| (got[c] - mean[c]).abs() / mean[0]).fold(worst, f32::max);
            assert!(red(std::array::from_fn(|c| q.lut[qt.px[(y * qt.w + x) * 3 + c] as usize])), "the copy at {} {}", x, y);
            n += 1;
        }
    }
    assert!(n > 100 && worst < 0.1, "{} pixels, the worst {}", n, worst);
    let stamp: serde_json::Value = serde_json::from_slice(&fs::read(qset.join(crate::convert::QUARTER_FILE)).unwrap()).unwrap();
    assert_eq!((stamp["bytes"].as_u64(), stamp["mtime_ns"].as_u64()), (Some(whole.index.source_bytes), whole.index.source_mtime_ns), "the copy names the revision of the set");
    maps.shutdown(Duration::from_millis(200));
    let _ = fs::remove_dir_all(&dir);
    let _ = fs::remove_dir_all(&aside);
}

/// A picture 121 to 180 degrees wide (2048 x 1075) whose middle the game's 4k picture is enough for: towards its edges and
/// corners its pixels span less sky, and there it asks for the maps that they need (many tiles of them), none finer, none
/// in the middle and no map coarser than the 4k picture that the middle keeps showing; from 120 to 121 degrees the detail stays.
#[test]
fn a_wide_picture_asks_towards_its_corners_for_the_finer_maps_that_its_pixels_there_need() {
    if !jxl::tools_available() {
        eprintln!("skipped: cjxl/djxl missing");
        return;
    }
    let dir = scratch("wide_corners");
    // a Milky Way (and its quarter-size copy) coarser than the 4k picture
    write_flat_sky(&dir.join(MILKYWAY_64K), 1024, 512, [0.1, 0.1, 0.1]);
    crate::convert::run(&dir, &[], &crate::convert::Options { budget: mosaic::DEFAULT_BUDGET, jobs: 2, keep_source: true, tile_pixels: 100_000 }, &|_| {});
    let (maps, _server) = held(&dir);
    assert!(maps.chain(SkyBand::Visible).iter().filter(|l| l.pixel > MW4K_PIXEL).count() == 2);
    let model = crate::sky::tests::model(30.0, 0.5);
    let mut mw = crate::stars::MilkyWay::from_rgb(1, 1, vec![0; 3]);
    mw.maps = Some(maps.clone());
    let (w, h) = (2048, 1075);
    for fov in [120.0, 121.0, 150.0, 180.0] {
        let proj = crate::sky::Projector::new(0.3, 0.5, f64::to_radians(fov), w, h);
        let (cx, cy) = (w as f64 * 0.5, h as f64 * 0.5);
        let corners = [(0.5, 0.5), (w as f64 - 0.5, 0.5), (0.5, h as f64 - 0.5), (w as f64 - 0.5, h as f64 - 0.5)];
        let corner = corners.iter().map(|&(x, y)| proj.footprint(x, y)).fold(f64::INFINITY, f64::min);
        assert!(corner < MW4K_PIXEL * 0.75, "{} degrees: the corners' pixels span {} degrees", fov, corner.to_degrees());
        let views = model.sky_views(Some(&mw), None, &proj, &[SkyBand::Visible]);
        let v = &views[0].1;
        let finest = v.target_pixel().unwrap_or_else(|| panic!("{} degrees: no maps for the corners", fov));
        let needed = maps.chain(SkyBand::Visible).iter().map(|l| l.pixel).filter(|&p| p <= corner).fold(0.0, f64::max);
        assert_eq!(finest, needed, "{} degrees: maps for {} degree pixels", fov, corner.to_degrees());
        let order = (5..=9).find(|&o| hips_pixel(o + 9) == finest).unwrap();
        let want = fetched(&maps, SkyBand::Visible);
        for &(x, y) in &corners {
            let d = model.to_icrf.mulv(proj.dir(x, y));
            assert!(want.contains(&hips_key("dss2", order, d)), "{} degrees: the corner ({}, {}) lacks DSS2 order {}", fov, x, y, order);
        }
        if fov > 121.0 {
            assert!(proj.footprint(cx, cy) >= MW4K_PIXEL, "{} degrees: the middle's pixels span less than the 4k picture's", fov);
            assert!(!want.contains(&hips_key("dss2", order, model.to_icrf.mulv(proj.dir(cx, cy)))), "{} degrees: the middle downloads DSS2", fov);
            assert!(v.levels.iter().all(|l| l.pixel < MW4K_PIXEL), "{} degrees: a map coarser than the 4k picture", fov);
        }
        let surveys = |k: &TileKey| if let TileKey::Hips { survey, order: o, .. } = k { (SURVEYS[*survey as usize].key, *o as u32) } else { ("", 0) };
        assert!(want.len() > 100 && want.iter().all(|k| surveys(k) == ("dss2", order)), "{} degrees: {} tiles, some not of DSS2 order {}", fov, want.len(), order);
        drop(views);
    }
    let _ = fs::remove_dir_all(&dir);
}

fn check_sky_blend(p: &crate::sky::Projector, light: &[f32], pixel: f64) {
    let edge = light[1023];
    assert!(edge > 0.0);
    assert_eq!(light[0], 0.0);
    for (x, pair) in light.windows(2).enumerate() {
        let step = (pair[1] - pair[0]) / edge;
        assert!((-1e-5..0.02).contains(&step), "{x} pixels from centre, step {step}");
        let f = p.footprint(p.cx + x as f64 + 0.5, p.cy) * p.detail.sky.scale;
        if f >= pixel { assert_eq!(pair[0], 0.0); }
        if f <= 0.875 * pixel { assert!((pair[0] / edge - 1.0).abs() < 1e-5); }
    }
}

#[test]
fn a_fine_sky_tile_crossing_the_wide_centre_only_lights_the_pixels_that_need_it() {
    let dir = scratch("wide_light");
    let Some(maps) = SkyMaps::open(&dir) else {
        eprintln!("SKIP: cjxl/djxl missing");
        return;
    };
    let model = crate::sky::tests::model(30.0, 0.0);
    let mut mw = crate::stars::MilkyWay::from_rgb(1, 1, vec![0; 3]);
    mw.maps = Some(maps.clone());
    let tile = Arc::new(Tile { w: 1, h: 1, channels: 3, px: vec![255; 3] });
    for (fov, scale) in [(180.0, 1.0), (150.0, 1.0), (121.0, 1.0), (90.0, 2.0)] {
        let mut p = crate::sky::Projector::new(0.3, 0.5, f64::to_radians(fov), 2048, 1075).rolled(0.6);
        p.detail.sky.scale = scale;
        let mut views = model.sky_views(Some(&mw), None, &p, &[SkyBand::Visible]);
        let v = &mut views[0].1;
        let src = v.levels.last().unwrap().srcs[0];
        let mut light = Vec::new();
        for x in 0..1024 {
            let d = p.dir(p.cx + x as f64 + 0.5, p.cy);
            let key = maps.locate(src, model.to_icrf.mulv(d)).unwrap().0;
            v.tiles.insert(key, tile.clone());
            light.push(model.milky_way_in(&mw, Some(v), d)[0]);
        }
        check_sky_blend(&p, &light, MW4K_PIXEL);
    }
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn the_64k_tiles_blend_with_their_quarter_size_map_by_angle_across_tile_boundaries() {
    if !jxl::tools_available() {
        eprintln!("SKIP: cjxl/djxl missing");
        return;
    }
    let Some(dir) = with_milky_way("wide_64k") else { return };
    let maps = SkyMaps::open(&dir).unwrap();
    let model = crate::sky::tests::model(30.0, 0.0);
    let mut mw = crate::stars::MilkyWay::from_rgb(1, 1, vec![255; 3]);
    mw.maps = Some(maps.clone());
    let p = crate::sky::Projector::new(0.3, 0.5, 46.0f64.to_radians(), 2048, 1075);
    let mut views = model.sky_views_where(Some(&mw), None, &p, &[SkyBand::Visible], &Default::default(), |x, y| (x == 1024 || x == 2047) && y == 537);
    let v = &mut views[0].1;
    let quarter = maps.sets[SET_QUARTER as usize].as_ref().unwrap().pixel();
    assert_eq!(v.target_pixel(), Some(quarter * 0.25));
    let black = Arc::new(Tile { w: 1, h: 1, channels: 3, px: vec![0; 3] });
    let white = Arc::new(Tile { w: 1, h: 1, channels: 3, px: vec![255; 3] });
    let mut light = Vec::new();
    for x in 0..1024 {
        let d = p.dir(p.cx + x as f64 + 0.5, p.cy);
        for (set, tile) in [(SET_QUARTER, &black), (SET_64K, &white)] {
            let key = maps.locate(Src::Set(set), model.to_icrf.mulv(d)).unwrap().0;
            v.tiles.insert(key, tile.clone());
        }
        light.push(model.milky_way_in(&mw, Some(v), d)[0]);
    }
    check_sky_blend(&p, &light, quarter);
    let centre = p.dir(p.cx + 0.5, p.cy);
    let key = maps.locate(Src::Set(SET_QUARTER), model.to_icrf.mulv(centre)).unwrap().0;
    v.tiles.remove(&key);
    let only_full = model.milky_way_in(&mw, Some(v), centre);
    v.wide = None;
    assert_eq!(only_full, model.milky_way_in(&mw, Some(v), centre));
    assert!(only_full[0] > light[1023]);
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn rapid_pans_do_not_fetch_the_passing_sky_and_stopping_restores_the_final_pixels() {
    use crate::detail::{Detail, Field, Motion};
    use crate::render::{auto_gain, render_detail, CamMode, Camera, Scene, Settings, ThermalLut};
    use crate::stars::{MilkyWay, StarCatalog};
    if !jxl::tools_available() || std::process::Command::new("curl").arg("--version").output().is_err() {
        eprintln!("SKIP: curl or cjxl/djxl missing");
        return;
    }
    let sky = crate::sky::tests::model(-30.0, 0.0).without_air();
    let terrain = crate::terrain::Terrain::from_fn(0.0, 0.0, |_, _| 0.0);
    let stars = StarCatalog { stars: Vec::new(), named: Vec::new() };
    let env = crate::env::Env::default();
    let thermal = ThermalLut::new(0.0, 0.0, 1.52, 0.0, 600.0, 0.0, 230.0, None);
    let (w, h) = (128, 64);
    let fov = w as f64 * 13.0 * ARCSEC;
    let dss = SURVEYS.iter().find(|s| s.key == "dss2").unwrap();
    for time in [1.5, 3.0, 6.0] {
        let dir = scratch(&format!("pan_{time}"));
        let (maps, server) = held(&dir);
        *server.any.lock().unwrap() = Some(("/dss2/".to_string(), survey_tile(&dir, dss, [100, 160, 230])));
        let mut milky = MilkyWay::from_rgb(64, 32, vec![8; 64 * 32 * 3]);
        milky.maps = Some(maps.clone());
        let scene = Scene { terrain: &terrain, sky: &sky, stars: Some(&stars), milky: Some(&milky), objects: &[], env: &env, thermal: &thermal, cloud_shift: (0.0, 0.0), crafts: Vec::new(), bodies: None };
        let draw = |yaw, mode, detail| {
            let camera = Camera { x: 0.0, y: 0.0, z: 2.0, yaw, pitch: 0.8, fov };
            let settings = Settings { w, h, mode, gain: auto_gain(&sky, mode), frame: 1, speckle: 0.0, max_range: 380_000.0, two_exposures: true };
            render_detail(&scene, &camera, &settings, detail)
        };
        let mut motion = Motion::default();
        let sample = |m: &mut Motion, step: i32| {
            let yaw = step.min(8) as f64 * 0.25;
            let p = crate::sky::Projector::new(yaw, 0.8, fov, w, h);
            let f = Field { centre: p.fwd, right: p.right, width: w as f64 / p.f, pixels: (w, h) };
            let level = m.sample(step as f64 * time / 48.0, f, 0.0, time);
            (yaw, Detail { sky: level, sky_epoch: Some(maps.epoch()), ..Detail::default() })
        };
        sample(&mut motion, 0);
        for step in 1..=8 {
            let (yaw, detail) = sample(&mut motion, step);
            assert!(!detail.sky.fetch && detail.sky.scale > 1.0);
            let img = draw(yaw, CamMode::Visible, detail);
            assert_eq!(img.rgb.len(), w * h * 3);
            assert!(fetched(&maps, SkyBand::Visible).is_empty());
            if step == 8 { eprintln!("pan T={time} {:?} requests={}", detail.sky, server.hits().len()); }
        }
        let mut back = None;
        for step in 9..=16 {
            let (yaw, detail) = sample(&mut motion, step);
            let img = draw(yaw, CamMode::Visible, detail);
            if detail.sky.fetch {
                assert_eq!(detail.sky.scale, 1.0);
                back = Some((yaw, detail, img));
                break;
            }
            assert!(server.hits().is_empty());
        }
        let (yaw, detail, before) = back.expect("full resolution within T/8");
        let wait = Instant::now();
        while server.hits().is_empty() && wait.elapsed().as_secs() < 15 { std::thread::sleep(Duration::from_millis(10)); }
        assert_eq!(server.hits().len(), 1);
        assert!(server.hits()[0].starts_with("/dss2/Norder5/"));
        // A late worker from the old spectrum cannot queue another visible tile behind the active one.
        maps.turn_away();
        let current = Detail { sky_epoch: Some(maps.epoch()), ..detail };
        let other = draw(yaw, CamMode::Nir, current);
        assert_eq!(other.mode, CamMode::Nir);
        assert!(!fetched(&maps, SkyBand::Nir).is_empty());
        draw(yaw + 1.0, CamMode::Visible, detail);
        assert!(fetched(&maps, SkyBand::Visible).is_empty() && !fetched(&maps, SkyBand::Nir).is_empty());
        maps.turn_away();
        server.open.store(true, Ordering::Relaxed);
        let current = Detail { sky_epoch: Some(maps.epoch()), ..detail };
        let start = Instant::now();
        let after = loop {
            let image = draw(yaw, CamMode::Visible, current);
            if maps.settled() && image.rgb != before.rgb { break image; }
            assert!(start.elapsed().as_secs() < 40, "{:?}", server.hits());
            std::thread::sleep(Duration::from_millis(30));
        };
        let last = draw(yaw, CamMode::Visible, current);
        let changed = after.rgb.chunks_exact(3).zip(before.rgb.chunks_exact(3)).filter(|(a, b)| a != b).count();
        eprintln!("stop T={time} {:?} requests={:?} completed={} changed={changed}", detail.sky, server.hits(), maps.downloaded());
        assert!(changed > w * h / 2 && after.rgb == last.rgb);
        assert!(server.hits().iter().all(|url| url.starts_with("/dss2/Norder5/")));
        assert_eq!(maps.downloaded(), server.hits().len());
        assert_eq!(server.hits().iter().collect::<HashSet<_>>().len(), server.hits().len());
        fs::remove_dir_all(dir).unwrap();
    }
}
