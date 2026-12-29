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

/// What the encoder may throw away.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Quality {
    /// Butteraugli distance: 0.5 is close to invisible, 1.0 is the encoder's "visually lossless".
    Distance(f32),
    /// Every sample comes back as it went in.
    Lossless,
}

impl Quality {
    fn distance(self) -> f32 {
        match self {
            Quality::Distance(d) => d,
            Quality::Lossless => 0.0,
        }
    }
}

/// Starts `cjxl` on a PGM file. `stdin` is the encoder's standard input, which it never reads: a file that holds a
/// lock stays locked for as long as the encoder lives, whatever becomes of the program that started it.
pub fn spawn_encode(pgm: &Path, jxl: &Path, distance: f32, effort: u8, threads: u8, stdin: Stdio) -> io::Result<Child> {
    spawn_encode_q(pgm, jxl, Quality::Distance(distance), effort, threads, stdin)
}

/// `spawn_encode` for any picture the PNM family holds (see `write_pnm`), lossy or lossless.
pub fn spawn_encode_q(input: &Path, jxl: &Path, quality: Quality, effort: u8, threads: u8, stdin: Stdio) -> io::Result<Child> {
    let tool = find_tool("cjxl").ok_or_else(|| bad("cjxl (libjxl tools) not found"))?;
    Command::new(tool)
        .arg(input)
        .arg(jxl)
        .arg("-d")
        .arg(format!("{}", quality.distance()))
        .arg("-e")
        .arg(effort.to_string())
        .arg(format!("--num_threads={}", threads))
        .arg("--quiet")
        .stdin(stdin)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
}

/// Starts `djxl` on a JXL file; the kind of `out` follows from its name (`.pgm`). `stdin` is the decoder's standard
/// input, which it never reads (see `spawn_encode`).
pub fn spawn_decode(jxl: &Path, out: &Path, stdin: Stdio) -> io::Result<Child> {
    let tool = find_tool("djxl").ok_or_else(|| bad("djxl (libjxl tools) not found"))?;
    Command::new(tool).arg(jxl).arg(out).arg("--num_threads=1").arg("--quiet").stdin(stdin).stdout(Stdio::null()).stderr(Stdio::null()).spawn()
}

/// Decodes a grayscale JXL to (width, height, pixels) through `djxl`.
pub fn decode_gray(jxl: &Path) -> io::Result<(usize, usize, Vec<u8>)> {
    let img = decode(jxl, "pnm")?;
    if (img.channels, img.bits) != (1, 8) { return Err(bad("expected an 8 bit grayscale image")); }
    Ok((img.w, img.h, img.data))
}

/// A picture as the encoder and the decoder exchange it: pixel-interleaved samples of 8 or 16 bits (16 bit samples
/// are big-endian, as in PNM). A second or fourth channel is an alpha channel.
pub struct Image {
    pub w: usize,
    pub h: usize,
    pub channels: usize,
    pub bits: u8,
    pub data: Vec<u8>,
}

/// Writes pixel-interleaved samples (see `Image`) as PGM (1 channel), PPM (3) or PAM (2 or 4: with alpha), which is what
/// `cjxl` reads; 16 bit samples keep their exact values.
pub fn write_pnm(path: &Path, w: usize, h: usize, channels: usize, bits: u8, data: &[u8]) -> io::Result<()> {
    let maxval = match bits {
        8 => 255,
        16 => 65535,
        _ => return Err(bad("PNM holds 8 and 16 bit samples")),
    };
    let len = w * h * channels * (bits as usize / 8);
    if data.len() != len {
        return Err(bad("the samples do not fill the picture"));
    }
    let mut f = std::io::BufWriter::with_capacity(1 << 20, std::fs::File::create(path)?);
    match channels {
        1 => write!(f, "P5\n{} {}\n{}\n", w, h, maxval)?,
        3 => write!(f, "P6\n{} {}\n{}\n", w, h, maxval)?,
        2 | 4 => write!(f, "P7\nWIDTH {}\nHEIGHT {}\nDEPTH {}\nMAXVAL {}\nTUPLTYPE {}\nENDHDR\n", w, h, channels, maxval, if channels == 2 { "GRAYSCALE_ALPHA" } else { "RGB_ALPHA" })?,
        _ => return Err(bad("PNM holds 1 to 4 channels")),
    }
    f.write_all(data)?;
    f.flush()
}

/// Parses the header of a binary PGM, PPM or PAM: (width, height, channels, bits, offset of the samples).
pub fn parse_pnm_header(b: &[u8]) -> io::Result<(usize, usize, usize, u8, usize)> {
    let word = |pos: &mut usize| -> io::Result<String> {
        loop {
            while *pos < b.len() && b[*pos].is_ascii_whitespace() {
                *pos += 1;
            }
            if *pos < b.len() && b[*pos] == b'#' {
                while *pos < b.len() && b[*pos] != b'\n' {
                    *pos += 1;
                }
                continue;
            }
            break;
        }
        let s = *pos;
        while *pos < b.len() && !b[*pos].is_ascii_whitespace() {
            *pos += 1;
        }
        if s == *pos {
            return Err(bad("truncated PNM header"));
        }
        Ok(String::from_utf8_lossy(&b[s..*pos]).to_string())
    };
    let num = |s: String| s.parse::<usize>().map_err(|_| bad("bad number in a PNM header"));
    let mut pos = 0usize;
    let magic = word(&mut pos)?;
    let (w, h, channels, maxval) = match magic.as_str() {
        "P5" | "P6" => {
            let (w, h, maxval) = (num(word(&mut pos)?)?, num(word(&mut pos)?)?, num(word(&mut pos)?)?);
            (w, h, if magic == "P5" { 1 } else { 3 }, maxval)
        }
        "P7" => {
            let (mut w, mut h, mut depth, mut maxval) = (0, 0, 0, 0);
            loop {
                match word(&mut pos)?.as_str() {
                    "ENDHDR" => break,
                    "WIDTH" => w = num(word(&mut pos)?)?,
                    "HEIGHT" => h = num(word(&mut pos)?)?,
                    "DEPTH" => depth = num(word(&mut pos)?)?,
                    "MAXVAL" => maxval = num(word(&mut pos)?)?,
                    _ => {
                        word(&mut pos)?;
                    }
                }
            }
            (w, h, depth, maxval)
        }
        _ => return Err(bad("not a PGM, PPM or PAM picture")),
    };
    let bits = match maxval {
        255 => 8,
        65535 => 16,
        _ => return Err(bad("PNM sample range not supported")),
    };
    if w == 0 || h == 0 || !(1..=4).contains(&channels) {
        return Err(bad("bad PNM size"));
    }
    // a single whitespace follows the last word
    Ok((w, h, channels, bits, pos + 1))
}

/// Decodes a JXL file (any grey, colour, with or without alpha, 8 or 16 bit) through `djxl`.
pub fn decode_image(jxl: &Path) -> io::Result<Image> {
    decode(jxl, "pam")
}

fn read_image(mut out: impl Read) -> io::Result<Image> {
    let mut head = Vec::with_capacity(4096);
    out.by_ref().take(4096).read_to_end(&mut head)?;
    let (w, h, channels, bits, off) = parse_pnm_header(&head)?;
    let len = w.checked_mul(h).and_then(|n| n.checked_mul(channels * (bits as usize / 8))).ok_or_else(|| bad("picture too large"))?;
    let mut data = Vec::new();
    data.try_reserve_exact(len).map_err(io::Error::other)?;
    let first = head.get(off..).ok_or_else(|| bad("truncated picture header from djxl"))?;
    data.extend_from_slice(&first[..len.min(first.len())]);
    out.take((len - data.len()) as u64).read_to_end(&mut data)?;
    if data.len() != len { return Err(bad("truncated picture from djxl")); }
    Ok(Image { w, h, channels, bits, data })
}

fn decode(jxl: &Path, format: &str) -> io::Result<Image> {
    let tool = find_tool("djxl").ok_or_else(|| bad("djxl (libjxl tools) not found"))?;
    let mut child = Command::new(tool)
        .arg(jxl)
        .arg("-")
        .arg("--output_format")
        .arg(format)
        .arg("--num_threads=1")
        .arg("--quiet")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let image = child.stdout.take().ok_or_else(|| bad("no djxl pipe")).and_then(read_image);
    if image.is_err() { let _ = child.kill(); }
    let status = child.wait()?;
    let img = image.map_err(|e| bad(format!("djxl failed on {}: {e}", jxl.display())))?;
    if !status.success() { return Err(bad(format!("djxl failed on {}", jxl.display()))); }
    Ok(img)
}

/// Decodes a JXL file into a file whose kind `djxl` takes from its name (`.exr` keeps a floating point picture).
pub fn decode_to_file(jxl: &Path, out: &Path, threads: u8) -> io::Result<()> {
    let tool = find_tool("djxl").ok_or_else(|| bad("djxl (libjxl tools) not found"))?;
    let status = Command::new(tool)
        .arg(jxl)
        .arg(out)
        .arg(format!("--num_threads={}", threads))
        .arg("--quiet")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    if !status.success() {
        return Err(bad(format!("djxl failed on {}", jxl.display())));
    }
    Ok(())
}

/// `cjxl` on a JPEG file, keeping the JPEG's own data: `djxl` gives the file back byte for byte (`decode_to_file` to a
/// name that ends in `.jpg`).
pub fn transcode_jpeg(jpeg: &Path, jxl: &Path, effort: u8, threads: u8) -> io::Result<()> {
    let status = spawn_transcode_jpeg(jpeg, jxl, effort, threads)?.wait()?;
    if !status.success() {
        return Err(bad(format!("cjxl failed on {}", jpeg.display())));
    }
    Ok(())
}

pub(crate) fn spawn_transcode_jpeg(jpeg: &Path, jxl: &Path, effort: u8, threads: u8) -> io::Result<Child> {
    let tool = find_tool("cjxl").ok_or_else(|| bad("cjxl (libjxl tools) not found"))?;
    Command::new(tool)
        .arg(jpeg)
        .arg(jxl)
        .arg("--lossless_jpeg=1")
        .arg("-e")
        .arg(effort.to_string())
        .arg(format!("--num_threads={}", threads))
        .arg("--quiet")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
}

/// Writes a picture of 32 bit floating point samples as the grey PFM that `cjxl` reads. `rows` holds the samples
/// little-endian, the top row first; a PFM has its rows from the bottom up.
pub fn write_pfm(path: &Path, w: usize, h: usize, rows: &[u8]) -> io::Result<()> {
    if w == 0 || h == 0 || rows.len() != w * h * 4 {
        return Err(bad("the samples do not fill the picture"));
    }
    let mut f = std::io::BufWriter::with_capacity(1 << 20, std::fs::File::create(path)?);
    write!(f, "Pf\n{} {}\n-1.0\n", w, h)?;
    for row in rows.chunks_exact(w * 4).rev() {
        f.write_all(row)?;
    }
    f.flush()
}

/// Reads a grey PFM (what `djxl` writes for a floating point picture): (width, height, samples little-endian, the top
/// row first). The sign of the scale in the header says which way the samples are written.
pub fn read_pfm(path: &Path) -> io::Result<(usize, usize, Vec<u8>)> {
    let b = std::fs::read(path)?;
    let mut at = 0usize;
    let mut word = || -> io::Result<String> {
        while at < b.len() && b[at].is_ascii_whitespace() {
            at += 1;
        }
        let s = at;
        while at < b.len() && !b[at].is_ascii_whitespace() {
            at += 1;
        }
        if s == at {
            return Err(bad("truncated PFM header"));
        }
        Ok(String::from_utf8_lossy(&b[s..at]).to_string())
    };
    if word()? != "Pf" {
        return Err(bad("not a grey PFM picture"));
    }
    let w: usize = word()?.parse().map_err(|_| bad("bad PFM width"))?;
    let h: usize = word()?.parse().map_err(|_| bad("bad PFM height"))?;
    let scale: f64 = word()?.parse().map_err(|_| bad("bad PFM scale"))?;
    at += 1;
    if w == 0 || h == 0 || b.len() != at + w * h * 4 {
        return Err(bad("the PFM picture does not have the size its header says"));
    }
    let mut out = Vec::with_capacity(w * h * 4);
    for row in b[at..].chunks_exact(w * 4).rev() {
        if scale < 0.0 {
            out.extend_from_slice(row);
        } else {
            row.chunks_exact(4).for_each(|s| out.extend_from_slice(&[s[3], s[2], s[1], s[0]]));
        }
    }
    Ok((w, h, out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pnm_headers_of_every_kind_are_read() {
        let mut p = Vec::new();
        for (channels, bits, head) in [
            (1usize, 8u8, "P5\n# a comment\n2 1\n255\n"),
            (3, 16, "P6\n2 1\n65535\n"),
            (2, 8, "P7\nWIDTH 2\nHEIGHT 1\nDEPTH 2\nMAXVAL 255\nTUPLTYPE GRAYSCALE_ALPHA\nENDHDR\n"),
            (4, 16, "P7\nWIDTH 2\nHEIGHT 1\nDEPTH 4\nMAXVAL 65535\nTUPLTYPE RGB_ALPHA\nENDHDR\n"),
        ] {
            p.clear();
            p.extend_from_slice(head.as_bytes());
            p.extend_from_slice(&[7, 8, 9]);
            let (w, h, c, b, off) = parse_pnm_header(&p).unwrap();
            assert_eq!((w, h, c, b), (2, 1, channels, bits), "{}", head);
            assert_eq!(&p[off..], &[7, 8, 9], "the samples start right after the header");
        }
        assert!(parse_pnm_header(b"P5\n2 1\n1023\n").is_err(), "10 bit samples are not read");
        assert!(parse_pnm_header(b"P4\n2 1\n").is_err());
        assert!(parse_pnm_header(b"P7\nWIDTH 2\nHEIGHT 1\nDEPTH 5\nMAXVAL 255\nENDHDR\n").is_err());
    }

    #[test]
    fn decoder_keeps_every_sample_across_pipe_reads() {
        for (header, bytes) in [
            ("P5\n# comment\n2 1\n255\n", 2),
            ("P6\n1024 2\n65535\n", 12288),
            ("P7\nWIDTH 32\nHEIGHT 16\nDEPTH 4\nMAXVAL 255\nENDHDR\n", 2048),
        ] {
            let pixels = (0..bytes).map(|i| (10 + 25 * i) as u8).collect::<Vec<_>>();
            let read = |n: usize| read_image(header.as_bytes().chain(&pixels[..n]));
            let img = read(bytes).unwrap();
            assert_eq!(img.data, pixels);
            assert!(read(bytes - 1).is_err());
        }
        let huge = format!("P5\n{} 2\n255\n", usize::MAX);
        assert!(read_image(huge.as_bytes()).is_err());
        assert!(read_image(&b"P5\n2 1\n255"[..]).is_err());
    }

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("marsrover_jxl_{}_{}", std::process::id(), name));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// Encodes and decodes a picture.
    fn round_trip(dir: &Path, name: &str, w: usize, h: usize, channels: usize, bits: u8, data: &[u8], q: Quality) -> Image {
        let (src, jxl) = (dir.join(format!("{}.pnm", name)), dir.join(format!("{}.jxl", name)));
        write_pnm(&src, w, h, channels, bits, data).unwrap();
        assert!(spawn_encode_q(&src, &jxl, q, 3, 1, Stdio::null()).unwrap().wait().unwrap().success());
        decode_image(&jxl).unwrap()
    }

    #[test]
    fn lossless_means_every_sample_for_every_layout() {
        if !tools_available() {
            eprintln!("skipped: cjxl/djxl missing");
            return;
        }
        let dir = scratch("lossless");
        let (w, h) = (67usize, 45usize);
        let noise = |i: usize| ((i as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 33) as u32;
        for (channels, bits) in [(1usize, 8u8), (1, 16), (3, 8), (2, 8), (4, 8)] {
            let n = w * h * channels * (bits as usize / 8);
            let data: Vec<u8> = (0..n).map(|i| if bits == 16 { (noise(i / 2) >> (8 * (i % 2))) as u8 } else { noise(i) as u8 }).collect();
            let back = round_trip(&dir, &format!("l{}_{}", channels, bits), w, h, channels, bits, &data, Quality::Lossless);
            assert_eq!((back.w, back.h, back.channels, back.bits), (w, h, channels, bits));
            assert!(back.data == data, "{} channels of {} bits came back changed", channels, bits);
        }
        // the extremes of a 16 bit range, which a conversion through 8 bits or through floats would not keep
        let edge: Vec<u8> = [0u16, 1, 255, 256, 32767, 32768, 65534, 65535].iter().flat_map(|v| v.to_be_bytes()).collect();
        assert!(round_trip(&dir, "edge", 8, 1, 1, 16, &edge, Quality::Lossless).data == edge);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn lossy_stays_within_a_small_error_and_keeps_alpha_exact() {
        if !tools_available() {
            eprintln!("skipped: cjxl/djxl missing");
            return;
        }
        let dir = scratch("lossy");
        let (w, h) = (96usize, 64usize);
        let mut data = Vec::new();
        for i in 0..w * h {
            let (x, y) = ((i % w) as f32, (i / w) as f32);
            data.push((128.0 + 70.0 * (x * 0.08).sin() * (y * 0.06).cos()) as u8);
            data.push(if x < 10.0 { 0 } else { 255 });
        }
        let back = round_trip(&dir, "la", w, h, 2, 8, &data, Quality::Distance(1.0));
        assert_eq!((back.channels, back.bits), (2, 8));
        let alpha: Vec<u8> = data.chunks(2).map(|p| p[1]).collect();
        assert!(back.data.chunks(2).map(|p| p[1]).eq(alpha.iter().copied()), "the alpha channel is exact");
        let worst = data.chunks(2).zip(back.data.chunks(2)).filter(|(a, _)| a[1] != 0).map(|(a, b)| (a[0] as i32 - b[0] as i32).abs()).max().unwrap();
        assert!(worst < 24, "worst error {}", worst);
        std::fs::remove_dir_all(&dir).ok();
    }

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

    #[test]
    fn a_pfm_keeps_every_bit_pattern_and_both_byte_orders_are_read() {
        let dir = scratch("pfm");
        // a NaN with a payload, minus zero, the smallest number, one, minus infinity and noise
        let bits = [0x7FC1_2345u32, 0x8000_0000, 0x0000_0001, 0x3F80_0000, 0xFF80_0000, 0x1234_5678];
        let rows: Vec<u8> = bits.iter().flat_map(|b| b.to_le_bytes()).collect();
        let path = dir.join("a.pfm");
        write_pfm(&path, 3, 2, &rows).unwrap();
        let file = std::fs::read(&path).unwrap();
        assert!(file.starts_with(b"Pf\n3 2\n-1.0\n"));
        // a PFM has its rows from the bottom up
        let n = file.len();
        assert!(file[n - 24..n - 12] == rows[12..] && file[n - 12..] == rows[..12]);
        assert_eq!(read_pfm(&path).unwrap(), (3, 2, rows.clone()));
        // what `djxl` writes: a positive scale, big-endian samples
        let mut big = b"Pf\n3 2\n1.0\n".to_vec();
        for row in rows.chunks_exact(12).rev() {
            row.chunks_exact(4).for_each(|s| big.extend_from_slice(&[s[3], s[2], s[1], s[0]]));
        }
        std::fs::write(&path, &big).unwrap();
        assert_eq!(read_pfm(&path).unwrap(), (3, 2, rows.clone()));
        // a picture that is not what its header says, or is not a grey PFM, is refused
        std::fs::write(&path, &big[..big.len() - 1]).unwrap();
        assert!(read_pfm(&path).is_err());
        std::fs::write(&path, b"PF\n1 1\n-1.0\n123456789012").unwrap();
        assert!(read_pfm(&path).is_err());
        assert!(write_pfm(&path, 3, 2, &rows[..20]).is_err());
        std::fs::remove_dir_all(&dir).ok();
    }
}
