//! JPEG XL through the libjxl command line tools (`cjxl`, `djxl`), with PGM as the interchange format.

use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

/// Quality of the stored CTX imagery (butteraugli distance); 1.5 is visually clean at about 1 bit/pixel.
pub const DEFAULT_DISTANCE: f32 = 1.5;
pub const DEFAULT_EFFORT: u8 = 7;

fn bad(msg: impl Into<String>) -> io::Error {
    io::Error::other(msg.into())
}

/// Locates a tool in PATH and in the usual package prefixes.
pub fn find_tool(name: &str) -> Option<PathBuf> {
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    for extra in ["/usr/local/bin", "/opt/homebrew/bin", "/usr/bin", "/opt/local/bin"] {
        dirs.push(PathBuf::from(extra));
    }
    dirs.into_iter().map(|d| d.join(name)).find(|p| p.is_file())
}

pub fn tools_available() -> bool {
    find_tool("cjxl").is_some() && find_tool("djxl").is_some()
}

pub fn write_pgm(path: &Path, w: usize, h: usize, data: &[u8]) -> io::Result<()> {
    let mut f = std::io::BufWriter::with_capacity(1 << 20, std::fs::File::create(path)?);
    write!(f, "P5\n{} {}\n255\n", w, h)?;
    f.write_all(&data[..w * h])?;
    f.flush()
}

/// Parses a binary PGM (P5, maxval 255) and returns (width, height, pixel offset).
pub fn parse_pgm_header(b: &[u8]) -> io::Result<(usize, usize, usize)> {
    let mut pos = 0usize;
    let mut tok = Vec::new();
    while tok.len() < 4 {
        while pos < b.len() && b[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if pos < b.len() && b[pos] == b'#' {
            while pos < b.len() && b[pos] != b'\n' {
                pos += 1;
            }
            continue;
        }
        let s = pos;
        while pos < b.len() && !b[pos].is_ascii_whitespace() {
            pos += 1;
        }
        if s == pos {
            return Err(bad("truncated PGM header"));
        }
        tok.push(String::from_utf8_lossy(&b[s..pos]).to_string());
    }
    pos += 1; // single whitespace after maxval
    if tok[0] != "P5" || tok[3] != "255" {
        return Err(bad("unsupported PGM"));
    }
    let w: usize = tok[1].parse().map_err(|_| bad("bad PGM width"))?;
    let h: usize = tok[2].parse().map_err(|_| bad("bad PGM height"))?;
    if b.len() < pos + w * h {
        return Err(bad("truncated PGM data"));
    }
    Ok((w, h, pos))
}

/// Starts `cjxl` on a PGM file. `stdin` is the encoder's standard input, which it never reads: a file that holds a
/// lock stays locked for as long as the encoder lives, whatever becomes of the program that started it.
pub fn spawn_encode(pgm: &Path, jxl: &Path, distance: f32, effort: u8, threads: u8, stdin: Stdio) -> io::Result<Child> {
    let tool = find_tool("cjxl").ok_or_else(|| bad("cjxl (libjxl tools) not found"))?;
    Command::new(tool)
        .arg(pgm)
        .arg(jxl)
        .arg("-d")
        .arg(format!("{}", distance))
        .arg("-e")
        .arg(effort.to_string())
        .arg(format!("--num_threads={}", threads))
        .arg("--quiet")
        .stdin(stdin)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
}

/// Decodes a grayscale JXL to (width, height, pixels) through `djxl`.
pub fn decode_gray(jxl: &Path) -> io::Result<(usize, usize, Vec<u8>)> {
    let tool = find_tool("djxl").ok_or_else(|| bad("djxl (libjxl tools) not found"))?;
    let mut child = Command::new(tool)
        .arg(jxl)
        .arg("-")
        .arg("--output_format")
        .arg("pnm")
        .arg("--quiet")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut buf = Vec::new();
    let read = match child.stdout.take() {
        Some(mut out) => out.read_to_end(&mut buf).map(|_| ()),
        None => Err(bad("no djxl pipe")),
    };
    if let Err(e) = read {
        let _ = child.kill();
        let _ = child.wait();
        return Err(e);
    }
    let st = child.wait()?;
    if !st.success() {
        return Err(bad(format!("djxl failed on {}", jxl.display())));
    }
    let (w, h, off) = parse_pgm_header(&buf)?;
    buf.drain(..off);
    buf.truncate(w * h);
    // the read buffer grew by doubling: keep only what the picture needs, the chunk cache counts bytes
    buf.shrink_to_fit();
    Ok((w, h, buf))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pgm_header_parsing() {
        let b = b"P5\n# comment\n3 2\n255\n\x01\x02\x03\x04\x05\x06";
        let (w, h, off) = parse_pgm_header(b).unwrap();
        assert_eq!((w, h), (3, 2));
        assert_eq!(&b[off..], &[1, 2, 3, 4, 5, 6]);
        assert!(parse_pgm_header(b"P6\n1 1\n255\n\0\0\0").is_err());
        assert!(parse_pgm_header(b"P5\n4 4\n255\n\0").is_err());
    }

    #[test]
    fn lossy_roundtrip_when_tools_exist() {
        if !tools_available() {
            eprintln!("skipped: cjxl/djxl missing");
            return;
        }
        let dir = std::env::temp_dir().join(format!("marsrover_jxl_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (w, h) = (256usize, 192usize);
        let data: Vec<u8> = (0..w * h)
            .map(|i| {
                let (x, y) = ((i % w) as f32, (i / w) as f32);
                (128.0 + 60.0 * (x * 0.07).sin() * (y * 0.05).cos()) as u8
            })
            .collect();
        let pgm = dir.join("a.pgm");
        let jxl = dir.join("a.jxl");
        write_pgm(&pgm, w, h, &data).unwrap();
        let mut c = spawn_encode(&pgm, &jxl, DEFAULT_DISTANCE, 5, 1, Stdio::null()).unwrap();
        assert!(c.wait().unwrap().success());
        let (dw, dh, dec) = decode_gray(&jxl).unwrap();
        assert_eq!((dw, dh), (w, h));
        assert_eq!(dec.capacity(), dec.len(), "the cache counts what a decoded picture really holds");
        let mse = data.iter().zip(&dec).map(|(&a, &b)| (a as f64 - b as f64).powi(2)).sum::<f64>() / (w * h) as f64;
        assert!(mse < 12.0, "mse {}", mse);
        assert!(std::fs::metadata(&jxl).unwrap().len() < (w * h / 4) as u64);
        std::fs::remove_dir_all(&dir).ok();
    }
}
