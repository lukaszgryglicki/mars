use super::{fs, io, Path, Progress, Read, TileId, Write, M4_DONE, MANIFEST};

pub(super) const FILE: &str = "checksums.json";

#[derive(Default)]
pub(super) struct Audit {
    pub same: bool,
    pub native_changed: bool,
    pub overview_changed: bool,
    pub quarter_changed: bool,
}

fn checksums(dir: &Path, progress: &Progress) -> io::Result<[u32; 4]> {
    let mut files = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(s) = name.to_str() else { continue };
        let group = match s {
            "ov.jxl" => 1,
            M4_DONE | MANIFEST => 3,
            _ if s.starts_with("c_") && s.ends_with(".jxl") => 0,
            _ if s.starts_with("m4_") && s.ends_with(".jxl") => 2,
            _ => continue,
        };
        if entry.path().is_file() { files.push((s.to_owned(), group)); }
    }
    files.sort_unstable();
    let mut sums = std::array::from_fn(|_| flate2::Crc::new());
    let mut buf = vec![0; 65536];
    for (name, i) in files {
        progress.check()?;
        let mut file = fs::File::open(dir.join(&name))?;
        let sum = &mut sums[i];
        sum.update(name.as_bytes());
        sum.update(&file.metadata()?.len().to_le_bytes());
        loop {
            let n = file.read(&mut buf)?;
            if n == 0 { break; }
            sum.update(&buf[..n]);
        }
    }
    Ok(sums.map(|s| s.sum()))
}

pub(super) fn record(dir: &Path, t: TileId, progress: &Progress) -> io::Result<()> {
    let sums = checksums(dir, progress)?;
    let value = serde_json::json!({"tile": t.name(), "crc32": sums, "format": 1});
    let tmp = dir.join("tmp_checksums.json");
    let _ = fs::remove_file(&tmp);
    let mut f = fs::File::create_new(&tmp)?;
    let result = f.write_all(value.to_string().as_bytes()).and_then(|_| fs::rename(&tmp, dir.join(FILE)));
    if result.is_err() { let _ = fs::remove_file(tmp); }
    result
}

pub(super) fn audit(dir: &Path, t: TileId) -> io::Result<Audit> {
    let previous = fs::read(dir.join(FILE)).ok().and_then(|text| {
        let v: serde_json::Value = serde_json::from_slice(&text).ok()?;
        if v["format"] != 1 { return None; }
        let name = TileId::parse(v["tile"].as_str()?)?;
        let crc = serde_json::from_value::<[u32; 4]>(v["crc32"].clone()).ok()?;
        Some((name, crc))
    });
    let Some((tile, expected)) = previous else { return Ok(Audit::default()) };
    let actual = checksums(dir, &Progress::new())?;
    Ok(Audit {
        same: tile == t && actual == expected,
        native_changed: tile != t || actual[0] != expected[0],
        overview_changed: actual[1] != expected[1],
        quarter_changed: actual[2] != expected[2],
    })
}
