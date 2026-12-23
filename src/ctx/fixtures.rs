//! Small stand-ins for the Murray Lab: tiles of a few megabytes, a server that hands them out the way the tests want
//! (at once, half way and then when told, or refused) and a log of what was asked for. For the tests of the store and
//! of the running game; they go through the same download, extraction, conversion and verification as a real tile.

use super::*;
use std::net::{TcpListener, TcpStream};

/// Whether tiles can be fetched and converted here: the tools of the importer are there.
pub fn can_download() -> bool {
    jxl::tools_available() && Command::new("curl").arg("--version").output().is_ok()
}

static TURN: Mutex<()> = Mutex::new(());

/// The tests that fetch tiles take turns: the downloads of one program go one at a time anyway, and a test that keeps
/// one waiting at a gate must not make the others wait for it.
pub fn take_turn() -> std::sync::MutexGuard<'static, ()> {
    TURN.lock().unwrap_or_else(|e| e.into_inner())
}

/// An empty data folder (`ctx` and `_work` in it) that belongs to one test.
pub fn scratch(name: &str) -> PathBuf {
    let dir = std::env::temp_dir().join(format!("marsrover_fx_{}_{}", std::process::id(), name));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(dir.join("ctx")).unwrap();
    fs::create_dir_all(dir.join("_work")).unwrap();
    dir
}

/// A picture of two brightnesses in a checker of `cell` pixels: it differs from its own average, as imagery does.
pub fn checker(lo: u8, hi: u8, cell: usize) -> impl Fn(usize, usize) -> u8 {
    move |x, y| if (x / cell + y / cell) % 2 == 0 { lo } else { hi }
}

/// One brightness all over.
pub fn flat(v: u8) -> impl Fn(usize, usize) -> u8 {
    move |_, _| v
}

/// Brightness that no encoder can do much with: a tile of this takes seconds to convert.
pub fn noise(x: usize, y: usize) -> u8 {
    ((((y * 40_503 + x) as u64).wrapping_mul(2_654_435_761) >> 13) as u8).max(30)
}

/// A zip like the ones the Murray Lab serves, holding a mosaic of `w` x `h` pixels of the brightness `f`.
pub fn zip_bytes(t: TileId, w: usize, h: usize, f: &dyn Fn(usize, usize) -> u8) -> Vec<u8> {
    padded_zip_bytes(t, w, h, f, 0)
}

/// `zip_bytes` with a file of `pad` bytes of noise after the mosaic: a download of some size, whose first half is
/// something a transfer has written to disk by the time it stops (a few kilobytes stay in the buffers of curl).
pub fn padded_zip_bytes(t: TileId, w: usize, h: usize, f: &dyn Fn(usize, usize) -> u8, pad: usize) -> Vec<u8> {
    let px: Vec<u8> = (0..w * h).map(|i| f(i % w, i / w)).collect();
    let tif = crate::tiff::tests::make_tiff(w, h, 8, 1, &px);
    let mut z = zip::ZipWriter::new(io::Cursor::new(Vec::new()));
    z.start_file(format!("MurrayLab_GlobalCTXMosaic_V01_{}_Mosaic.tif", t.name()), zip::write::SimpleFileOptions::default()).unwrap();
    z.write_all(&tif).unwrap();
    if pad > 0 {
        z.start_file("padding.bin", zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored)).unwrap();
        z.write_all(&(0..pad).map(|i| noise(i % 4096, i / 4096)).collect::<Vec<u8>>()).unwrap();
    }
    z.finish().unwrap().into_inner()
}

/// Puts a tile into the store of `data` the way a download ends: extracted, converted, verified and renamed.
pub fn install(store: &CtxStore, data: &Path, t: TileId, w: usize, h: usize, f: &dyn Fn(usize, usize) -> u8) {
    let zip = data.join("_work").join(format!("fixture_{}.zip", t.name()));
    fs::write(&zip, zip_bytes(t, w, h, f)).unwrap();
    store.import_zip(t, &zip, &Progress::new()).unwrap();
    let _ = fs::remove_file(&zip);
}

/// What the server does when a tile is asked for.
#[derive(Clone, Debug, PartialEq)]
pub enum Mode {
    /// The file is sent at once.
    Normal,
    /// The file is sent as far as byte `after`, the rest once the gate is opened (`Server::open`). A request that
    /// starts beyond that point (a transfer that resumes) gets the rest at once.
    Gate { after: usize },
    /// Nothing is sent but this status (curl does not retry a 404, so a refusal shows at once).
    Status(u16),
}

/// A request that came in.
#[derive(Clone, Debug, PartialEq)]
pub struct Hit {
    pub tile: String,
    pub head: bool,
    /// The first byte asked for (a GET that resumes a transfer asks for more than 0).
    pub from: usize,
}

struct Entry {
    body: Arc<Vec<u8>>,
    mode: Mode,
    open: bool,
}

#[derive(Default)]
struct Shared {
    tiles: Mutex<HashMap<String, Entry>>,
    hits: Mutex<Vec<Hit>>,
}

/// An HTTP server on this computer that serves `MurrayLab_GlobalCTXMosaic_V01_<tile>.zip` for the tiles it was given.
pub struct Server {
    /// Where the tiles are (see `CtxStore::set_base_url`).
    pub base: String,
    shared: Arc<Shared>,
    stop: Arc<AtomicBool>,
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

impl Server {
    pub fn start() -> Server {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let base = format!("http://127.0.0.1:{}", listener.local_addr().unwrap().port());
        let (shared, stop) = (Arc::new(Shared::default()), Arc::new(AtomicBool::new(false)));
        let (sh, st) = (shared.clone(), stop.clone());
        std::thread::spawn(move || {
            while !st.load(Ordering::Relaxed) {
                let Ok((s, _)) = listener.accept() else {
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                };
                let (sh, st) = (sh.clone(), st.clone());
                std::thread::spawn(move || {
                    let _ = serve_one(s, &sh, &st);
                });
            }
        });
        Server { base, shared, stop }
    }

    /// Serves `zip` as the file of tile `t`.
    pub fn add(&self, t: TileId, zip: Vec<u8>) {
        self.shared.tiles.lock().unwrap().insert(t.name(), Entry { body: Arc::new(zip), mode: Mode::Normal, open: false });
    }

    /// Changes what the server does for tile `t` from now on (a gate is closed again).
    pub fn set(&self, t: TileId, mode: Mode) {
        if let Some(e) = self.shared.tiles.lock().unwrap().get_mut(&t.name()) {
            e.mode = mode;
            e.open = false;
        }
    }

    /// Lets the transfers of tile `t` that wait at the gate go on.
    pub fn open(&self, t: TileId) {
        if let Some(e) = self.shared.tiles.lock().unwrap().get_mut(&t.name()) {
            e.open = true;
        }
    }

    pub fn hits(&self) -> Vec<Hit> {
        self.shared.hits.lock().unwrap().clone()
    }

    /// How many downloads (GET requests) of tile `t` were started.
    pub fn gets(&self, t: TileId) -> usize {
        self.hits().iter().filter(|h| !h.head && h.tile == t.name()).count()
    }

    /// The tiles in the order their downloads were started.
    pub fn order(&self) -> Vec<String> {
        self.hits().into_iter().filter(|h| !h.head).map(|h| h.tile).collect()
    }
}

fn serve_one(mut s: TcpStream, shared: &Shared, stop: &AtomicBool) -> io::Result<()> {
    use std::io::BufRead;
    s.set_nonblocking(false)?;
    let mut r = io::BufReader::new(s.try_clone()?);
    let (mut request, mut head, mut line) = (String::new(), String::new(), String::new());
    r.read_line(&mut request)?;
    while r.read_line(&mut line)? > 0 && line != "\r\n" {
        head.push_str(&line.to_ascii_lowercase());
        line.clear();
    }
    let is_head = request.starts_with("HEAD");
    let name = request.split_whitespace().nth(1).and_then(|p| p.split("V01_").nth(1)).and_then(|p| p.strip_suffix(".zip")).unwrap_or("").to_string();
    let entry = shared.tiles.lock().unwrap().get(&name).map(|e| (e.body.clone(), e.mode.clone()));
    let n = entry.as_ref().map_or(0, |(b, _)| b.len());
    let from = head.split("range: bytes=").nth(1).and_then(|v| v.split('-').next()).and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(0);
    shared.hits.lock().unwrap().push(Hit { tile: name.clone(), head: is_head, from });
    let Some((body, mode)) = entry else {
        return write!(s, "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    };
    if let Mode::Status(code) = mode {
        return write!(s, "HTTP/1.1 {} Refused\r\nContent-Length: 0\r\nConnection: close\r\n\r\n", code);
    }
    if is_head {
        return write!(s, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n", n);
    }
    if from >= n && from > 0 {
        return write!(s, "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n", n);
    }
    if from > 0 {
        write!(s, "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {}-{}/{}\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n", from, n - 1, n, n - from)?;
    } else {
        write!(s, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n", n)?;
    }
    let gate = match mode {
        Mode::Gate { after } if after > from => after.min(n),
        _ => n,
    };
    s.write_all(&body[from..gate])?;
    s.flush()?;
    if gate < n {
        loop {
            if stop.load(Ordering::Relaxed) {
                return Ok(());
            }
            if shared.tiles.lock().unwrap().get(&name).is_some_and(|e| e.open) {
                return s.write_all(&body[gate..]);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
    Ok(())
}
