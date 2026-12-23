//! Strip-organised TIFF / BigTIFF reader (uncompressed or LZW, with or without the horizontal predictor) with GeoTIFF
//! tags, reading through `pread`.

use std::fs::File;
use std::io;
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::sync::{Arc, Mutex};

pub struct Tiff {
    file: File,
    pub width: usize,
    pub height: usize,
    pub bits: u16,
    pub samples: u16,
    /// Samples are stored in separate planes (PlanarConfiguration 2), strips of plane 0 first.
    planar: bool,
    /// 1 unsigned, 2 signed, 3 float
    pub sample_format: u16,
    pub rows_per_strip: usize,
    offsets: Vec<u64>,
    /// StripByteCounts: what each strip really holds (a file without the tag is read without the check).
    counts: Option<Vec<u64>>,
    little: bool,
    /// 1 uncompressed, 5 LZW.
    compression: u16,
    /// 2: every sample is stored as its difference from the one to its left (LZW only).
    predictor: u16,
    /// The strips decoded last (compressed files): reading a row at a time must not decode a strip for every row.
    decoded: Mutex<Vec<(usize, Arc<Vec<u8>>)>>,
    pub nodata: Option<f64>,
    pub pixel_scale: Option<[f64; 3]>,
    pub tiepoint: Option<[f64; 6]>,
    /// The file is placed by a ModelTransformationTag (34264), which is not read: `pixel_scale` and `tiepoint` do not hold
    /// its georeferencing.
    pub model_transform: bool,
    /// The file holds more than the one image that is read: further pages (a next directory) or sub-images (SubIFDs).
    pub more_images: bool,
    /// PhotometricInterpretation (262): 0 white is zero, 1 black is zero, 2 RGB, 3 palette, ...; `None` without the tag.
    pub photometric: Option<u16>,
    /// The file has a colour map (320): its samples are indexes of colours.
    pub palette: bool,
    /// Orientation (274): 1 is rows from the top, columns from the left.
    pub orientation: u16,
}

/// The largest strip that is decoded into memory.
const MAX_DECODED_STRIP: usize = 1 << 29;
/// How many decoded strips are kept (the planes of one row, and one more).
const KEPT_STRIPS: usize = 4;

fn bad(msg: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.into())
}

/// TIFF LZW (compression 5, the version with codes that grow one code early): the bytes a strip holds.
fn lzw_decode(src: &[u8], expected: usize) -> io::Result<Vec<u8>> {
    const CLEAR: usize = 256;
    const END: usize = 257;
    if src.len() >= 2 && src[0] == 0 && src[1] & 1 == 1 {
        return Err(bad("old-style (bit reversed) TIFF LZW is not supported"));
    }
    let mut out = Vec::with_capacity(expected);
    let mut prefix = [0u16; 4096];
    let mut last = [0u8; 4096];
    let (mut next, mut width) = (258usize, 9u32);
    let (mut acc, mut held, mut pos) = (0u32, 0u32, 0usize);
    let mut prev: Option<usize> = None;
    let mut text: Vec<u8> = Vec::with_capacity(64);
    // the text of a code, backwards (its last byte first)
    let spell = |code: usize, prefix: &[u16; 4096], last: &[u8; 4096], text: &mut Vec<u8>| {
        text.clear();
        let mut c = code;
        while c >= 258 {
            text.push(last[c]);
            c = prefix[c] as usize;
        }
        text.push(c as u8);
    };
    while out.len() < expected {
        while held < width {
            let Some(&b) = src.get(pos) else {
                return Ok(out);
            };
            acc = (acc << 8) | b as u32;
            held += 8;
            pos += 1;
        }
        let code = ((acc >> (held - width)) & ((1 << width) - 1)) as usize;
        held -= width;
        acc &= (1u32 << held) - 1;
        if code == END {
            break;
        }
        if code == CLEAR {
            next = 258;
            width = 9;
            prev = None;
            continue;
        }
        match prev {
            None => {
                if code > 255 {
                    return Err(bad("damaged TIFF LZW data"));
                }
                out.push(code as u8);
            }
            Some(p) => {
                let first;
                if code < next {
                    spell(code, &prefix, &last, &mut text);
                    first = *text.last().unwrap_or(&0);
                    out.extend(text.iter().rev());
                } else if code == next {
                    spell(p, &prefix, &last, &mut text);
                    first = *text.last().unwrap_or(&0);
                    out.extend(text.iter().rev());
                    out.push(first);
                } else {
                    return Err(bad("damaged TIFF LZW data"));
                }
                if next < 4096 {
                    prefix[next] = p as u16;
                    last[next] = first;
                    next += 1;
                }
            }
        }
        prev = Some(code);
        if next + 1 >= (1 << width) && width < 12 {
            width += 1;
        }
    }
    Ok(out)
}

/// Undoes the horizontal predictor of a decoded strip: `data` holds rows of `width` pixels of `spp` samples of `bytes`
/// bytes (1 or 2), each stored as the difference from the sample to its left.
fn undo_predictor(data: &mut [u8], width: usize, spp: usize, bytes: usize, little: bool) {
    let row = width * spp * bytes;
    for line in data.chunks_exact_mut(row.max(1)) {
        for i in spp..width * spp {
            if bytes == 1 {
                line[i] = line[i].wrapping_add(line[i - spp]);
            } else {
                let at = |l: &[u8], k: usize| if little { u16::from_le_bytes([l[2 * k], l[2 * k + 1]]) } else { u16::from_be_bytes([l[2 * k], l[2 * k + 1]]) };
                let v = at(line, i).wrapping_add(at(line, i - spp));
                let b = if little { v.to_le_bytes() } else { v.to_be_bytes() };
                line[2 * i..2 * i + 2].copy_from_slice(&b);
            }
        }
    }
}

/// Largest tag value that is read into memory (the strip tables are the biggest ones, 8 bytes per row).
const MAX_TAG_BYTES: usize = 64 << 20;
/// A sane directory has a few dozen entries.
const MAX_ENTRIES: usize = 4096;

struct Reader<'a> {
    file: &'a File,
    little: bool,
    big: bool,
}

impl Reader<'_> {
    fn bytes(&self, off: u64, n: usize) -> io::Result<Vec<u8>> {
        let mut b = vec![0u8; n];
        self.file.read_exact_at(&mut b, off)?;
        Ok(b)
    }
    fn u16(&self, b: &[u8]) -> u16 {
        let a = [b[0], b[1]];
        if self.little {
            u16::from_le_bytes(a)
        } else {
            u16::from_be_bytes(a)
        }
    }
    fn u32(&self, b: &[u8]) -> u32 {
        let a = [b[0], b[1], b[2], b[3]];
        if self.little {
            u32::from_le_bytes(a)
        } else {
            u32::from_be_bytes(a)
        }
    }
    fn u64(&self, b: &[u8]) -> u64 {
        let a: [u8; 8] = b[..8].try_into().unwrap();
        if self.little {
            u64::from_le_bytes(a)
        } else {
            u64::from_be_bytes(a)
        }
    }
    fn f64(&self, b: &[u8]) -> f64 {
        f64::from_bits(self.u64(b))
    }
}

struct Entry {
    tag: u16,
    typ: u16,
    count: u64,
    /// the raw value/offset field (4 or 8 bytes)
    field: Vec<u8>,
}

fn type_size(t: u16) -> usize {
    match t {
        1 | 2 | 6 | 7 => 1,
        3 | 8 => 2,
        4 | 9 | 11 => 4,
        5 | 10 | 12 | 16 | 17 | 18 => 8,
        _ => 1,
    }
}

impl Entry {
    fn raw(&self, r: &Reader) -> io::Result<Vec<u8>> {
        let n = usize::try_from(self.count)
            .ok()
            .and_then(|c| c.checked_mul(type_size(self.typ)))
            .filter(|&n| n <= MAX_TAG_BYTES)
            .ok_or_else(|| bad("TIFF tag value is too large"))?;
        let inline = if r.big { 8 } else { 4 };
        if n <= inline {
            return Ok(self.field[..n].to_vec());
        }
        let off = if r.big { r.u64(&self.field) } else { r.u32(&self.field) as u64 };
        r.bytes(off, n)
    }
    fn ints(&self, r: &Reader) -> io::Result<Vec<u64>> {
        let raw = self.raw(r)?;
        let sz = type_size(self.typ);
        Ok(raw
            .chunks_exact(sz)
            .map(|c| match sz {
                1 => c[0] as u64,
                2 => r.u16(c) as u64,
                4 => r.u32(c) as u64,
                _ => r.u64(c),
            })
            .collect())
    }
    fn doubles(&self, r: &Reader) -> io::Result<Vec<f64>> {
        let raw = self.raw(r)?;
        Ok(raw.chunks_exact(8).map(|c| r.f64(c)).collect())
    }
}

impl Tiff {
    pub fn open(path: &Path) -> io::Result<Tiff> {
        let file = File::open(path)?;
        let mut head = [0u8; 16];
        file.read_exact_at(&mut head, 0)?;
        let little = match &head[0..2] {
            b"II" => true,
            b"MM" => false,
            _ => return Err(bad("not a TIFF")),
        };
        let mut r = Reader {
            file: &file,
            little,
            big: false,
        };
        let magic = r.u16(&head[2..4]);
        let ifd_off = match magic {
            42 => r.u32(&head[4..8]) as u64,
            43 => {
                r.big = true;
                r.u64(&head[8..16])
            }
            _ => return Err(bad("bad TIFF magic")),
        };
        let (count, esz, cnt_sz) = if r.big {
            (r.u64(&r.bytes(ifd_off, 8)?) as usize, 20usize, 8usize)
        } else {
            (r.u16(&r.bytes(ifd_off, 2)?) as usize, 12usize, 2usize)
        };
        if count > MAX_ENTRIES {
            return Err(bad("TIFF directory is too large"));
        }
        let table = r.bytes(ifd_off.saturating_add(cnt_sz as u64), count * esz)?;
        // the offset of the next directory follows the entries; 0 ends the chain
        let next_at = ifd_off.saturating_add((cnt_sz + count * esz) as u64);
        let next_ifd = if r.big { r.bytes(next_at, 8).map(|b| r.u64(&b)) } else { r.bytes(next_at, 4).map(|b| r.u32(&b) as u64) }.unwrap_or(0);
        let mut entries = Vec::new();
        for e in table.chunks_exact(esz) {
            let (cnt, field) = if r.big {
                (r.u64(&e[4..12]), e[12..20].to_vec())
            } else {
                (r.u32(&e[4..8]) as u64, e[8..12].to_vec())
            };
            entries.push(Entry {
                tag: r.u16(&e[0..2]),
                typ: r.u16(&e[2..4]),
                count: cnt,
                field,
            });
        }
        let get = |tag: u16| entries.iter().find(|e| e.tag == tag);
        let one = |tag: u16, default: u64| -> io::Result<u64> {
            match get(tag) {
                Some(e) => Ok(*e.ints(&r)?.first().unwrap_or(&default)),
                None => Ok(default),
            }
        };
        let width = one(256, 0)? as usize;
        let height = one(257, 0)? as usize;
        if width == 0 || height == 0 {
            return Err(bad("TIFF has no size"));
        }
        let compression = one(259, 1)?;
        if compression != 1 && compression != 5 {
            return Err(bad("this TIFF compression is not supported (uncompressed and LZW are read)"));
        }
        if get(322).is_some() {
            return Err(bad("tiled TIFF is not supported"));
        }
        let samples = one(277, 1)? as u16;
        let planar = one(284, 1)? == 2 && samples > 1;
        let bits = get(258).map(|e| e.ints(&r)).transpose()?.and_then(|v| v.first().copied()).unwrap_or(1) as u16;
        if samples == 0 || bits == 0 || bits % 8 != 0 || bits > 64 {
            return Err(bad("unsupported TIFF sample layout"));
        }
        let predictor = one(317, 1)? as u16;
        if compression == 5 && (predictor > 2 || (predictor == 2 && bits > 16)) {
            return Err(bad("this TIFF predictor is not supported (the horizontal one of 8 and 16 bit samples is read)"));
        }
        let rows_per_strip = (one(278, height as u64)? as usize).min(height).max(1);
        let offsets = get(273).ok_or_else(|| bad("no strip offsets"))?.ints(&r)?;
        let counts = get(279).map(|e| e.ints(&r)).transpose()?;
        let nodata = get(42113).and_then(|e| e.raw(&r).ok()).and_then(|b| {
            String::from_utf8_lossy(&b).trim_matches(|c: char| c == '\0' || c.is_whitespace()).parse::<f64>().ok()
        });
        let pixel_scale = get(33550).map(|e| e.doubles(&r)).transpose()?.and_then(|v| v.get(0..3).map(|s| [s[0], s[1], s[2]]));
        let tiepoint = get(33922)
            .map(|e| e.doubles(&r))
            .transpose()?
            .and_then(|v| v.get(0..6).map(|s| [s[0], s[1], s[2], s[3], s[4], s[5]]));
        let sample_format = one(339, 1)? as u16;
        let more_images = next_ifd != 0 || get(330).is_some();
        let photometric = get(262).map(|e| e.ints(&r)).transpose()?.and_then(|v| v.first().map(|&p| p as u16));
        let palette = get(320).is_some();
        let orientation = one(274, 1)? as u16;
        Ok(Tiff {
            file,
            width,
            height,
            bits,
            samples,
            planar,
            sample_format,
            rows_per_strip,
            offsets,
            counts,
            little,
            compression: compression as u16,
            predictor,
            decoded: Mutex::new(Vec::new()),
            nodata,
            pixel_scale,
            tiepoint,
            model_transform: get(34264).is_some(),
            more_images,
            photometric,
            palette,
            orientation,
        })
    }

    pub fn bytes_per_pixel(&self) -> usize {
        self.samples as usize * (self.bits as usize / 8)
    }

    pub fn is_little_endian(&self) -> bool {
        self.little
    }

    /// The decoded strip `index` of a compressed file (`strip` is its number within its plane, `spp` the samples a pixel
    /// has in it).
    fn decoded_strip(&self, index: usize, strip: usize, spp: usize) -> io::Result<Arc<Vec<u8>>> {
        if let Some((_, hit)) = self.decoded.lock().unwrap_or_else(|e| e.into_inner()).iter().find(|(i, _)| *i == index) {
            return Ok(hit.clone());
        }
        let off = *self.offsets.get(index).ok_or_else(|| bad("missing TIFF strip"))?;
        let held = *self.counts.as_ref().and_then(|c| c.get(index)).ok_or_else(|| bad("a compressed TIFF needs its strip sizes"))?;
        let bytes = self.bits as usize / 8;
        let rows = (self.height - strip * self.rows_per_strip).min(self.rows_per_strip);
        let expected = rows.saturating_mul(self.width).saturating_mul(spp * bytes);
        if expected > MAX_DECODED_STRIP || held > MAX_DECODED_STRIP as u64 {
            return Err(bad("TIFF strip is too large to decode"));
        }
        let mut packed = vec![0u8; held as usize];
        self.file.read_exact_at(&mut packed, off)?;
        let mut data = lzw_decode(&packed, expected)?;
        if data.len() < expected {
            return Err(bad("TIFF strip holds less than its rows"));
        }
        data.truncate(expected);
        if self.predictor == 2 {
            undo_predictor(&mut data, self.width, spp, bytes, self.little);
        }
        let data = Arc::new(data);
        let mut kept = self.decoded.lock().unwrap_or_else(|e| e.into_inner());
        if kept.len() >= KEPT_STRIPS {
            kept.remove(0);
        }
        kept.push((index, data.clone()));
        Ok(data)
    }

    /// `read_row` for a compressed file.
    fn read_row_compressed(&self, strip: usize, row_in_strip: usize, x0: usize, count: usize, out: &mut [u8]) -> io::Result<()> {
        let bpp = self.bytes_per_pixel();
        let short = || bad("TIFF strip is shorter than its rows");
        if self.planar {
            let bps = self.bits as usize / 8;
            let per_plane = self.height.div_ceil(self.rows_per_strip);
            for p in 0..self.samples as usize {
                let data = self.decoded_strip(p * per_plane + strip, strip, 1)?;
                let from = (row_in_strip * self.width + x0) * bps;
                let src = data.get(from..from + count * bps).ok_or_else(short)?;
                for i in 0..count {
                    out[i * bpp + p * bps..i * bpp + (p + 1) * bps].copy_from_slice(&src[i * bps..(i + 1) * bps]);
                }
            }
            return Ok(());
        }
        let data = self.decoded_strip(strip, strip, self.samples as usize)?;
        let from = (row_in_strip * self.width + x0) * bpp;
        out[..count * bpp].copy_from_slice(data.get(from..from + count * bpp).ok_or_else(short)?);
        Ok(())
    }

    /// Read `count` pixels (all samples) of row `y` starting at column `x0` into `out`.
    pub fn read_row(&self, y: usize, x0: usize, count: usize, out: &mut [u8]) -> io::Result<()> {
        let bpp = self.bytes_per_pixel();
        if y >= self.height || x0.saturating_add(count) > self.width || out.len() < count.saturating_mul(bpp) {
            return Err(bad("TIFF read out of range"));
        }
        let strip = y / self.rows_per_strip;
        let row_in_strip = y % self.rows_per_strip;
        if self.compression == 5 {
            return self.read_row_compressed(strip, row_in_strip, x0, count, out);
        }
        // the bytes asked for must lie inside the strip as the file describes it
        let inside = |index: usize, per_pixel: usize| -> io::Result<()> {
            let Some(counts) = &self.counts else { return Ok(()) };
            let held = counts.get(index).ok_or_else(|| bad("missing TIFF strip size"))?;
            if ((row_in_strip * self.width + x0 + count) * per_pixel) as u64 > *held {
                return Err(bad("TIFF strip is shorter than its rows"));
            }
            Ok(())
        };
        if self.planar {
            let bps = self.bits as usize / 8;
            let per_plane = self.height.div_ceil(self.rows_per_strip);
            let mut tmp = vec![0u8; count * bps];
            for p in 0..self.samples as usize {
                inside(p * per_plane + strip, bps)?;
                let off = self
                    .offsets
                    .get(p * per_plane + strip)
                    .and_then(|o| o.checked_add(((row_in_strip * self.width + x0) * bps) as u64))
                    .ok_or_else(|| bad("missing TIFF strip"))?;
                self.file.read_exact_at(&mut tmp, off)?;
                for i in 0..count {
                    out[i * bpp + p * bps..i * bpp + (p + 1) * bps].copy_from_slice(&tmp[i * bps..(i + 1) * bps]);
                }
            }
            return Ok(());
        }
        inside(strip, bpp)?;
        let off = self
            .offsets
            .get(strip)
            .and_then(|o| o.checked_add(((row_in_strip * self.width + x0) * bpp) as u64))
            .ok_or_else(|| bad("missing TIFF strip"))?;
        self.file.read_exact_at(&mut out[..count * bpp], off)
    }

    /// Convenience: whole window as raw bytes (row-major), for small windows.
    pub fn read_window(&self, x0: usize, y0: usize, w: usize, h: usize) -> io::Result<Vec<u8>> {
        let bpp = self.bytes_per_pixel();
        let mut buf = vec![0u8; w * h * bpp];
        for row in 0..h {
            self.read_row(y0 + row, x0, w, &mut buf[row * w * bpp..(row + 1) * w * bpp])?;
        }
        Ok(buf)
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    /// Builds a little-endian classic TIFF with one strip per row (like the Mars rasters).
    pub fn make_tiff(w: usize, h: usize, bits: u16, samples: u16, data: &[u8]) -> Vec<u8> {
        make_tiff_ex(w, h, bits, samples, data, false)
    }

    /// `data` is always pixel-interleaved; with `planar` the file stores one strip per row and plane.
    pub fn make_tiff_ex(w: usize, h: usize, bits: u16, samples: u16, data: &[u8], planar: bool) -> Vec<u8> {
        let bps = bits as usize / 8;
        let bpp = samples as usize * bps;
        assert_eq!(data.len(), w * h * bpp);
        let mut out = vec![b'I', b'I', 42, 0, 0, 0, 0, 0];
        let (row_bytes, strips) = if planar { (w * bps, h * samples as usize) } else { (w * bpp, h) };
        if planar {
            for p in 0..samples as usize {
                for y in 0..h {
                    for x in 0..w {
                        let o = (y * w + x) * bpp + p * bps;
                        out.extend_from_slice(&data[o..o + bps]);
                    }
                }
            }
        } else {
            out.extend_from_slice(data);
        }
        let strips_off = out.len() as u32;
        for s in 0..strips {
            out.extend_from_slice(&(8 + (s * row_bytes) as u32).to_le_bytes());
        }
        let counts_off = out.len() as u32;
        for _ in 0..strips {
            out.extend_from_slice(&(row_bytes as u32).to_le_bytes());
        }
        let bits_off = out.len() as u32;
        for _ in 0..samples {
            out.extend_from_slice(&bits.to_le_bytes());
        }
        while out.len() % 2 == 1 {
            out.push(0);
        }
        let ifd = out.len() as u32;
        out[4..8].copy_from_slice(&ifd.to_le_bytes());
        let entries: Vec<(u16, u16, u32, u32)> = vec![
            (256, 4, 1, w as u32),
            (257, 4, 1, h as u32),
            (258, 3, samples as u32, if samples == 1 { bits as u32 } else { bits_off }),
            (259, 3, 1, 1),
            (273, 4, strips as u32, if strips == 1 { 8 } else { strips_off }),
            (277, 3, 1, samples as u32),
            (278, 3, 1, 1),
            (279, 4, strips as u32, if strips == 1 { row_bytes as u32 } else { counts_off }),
            (284, 3, 1, if planar { 2 } else { 1 }),
            (339, 3, 1, if bits == 16 { 2 } else { 1 }),
        ];
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        for (tag, typ, cnt, val) in entries {
            out.extend_from_slice(&tag.to_le_bytes());
            out.extend_from_slice(&typ.to_le_bytes());
            out.extend_from_slice(&cnt.to_le_bytes());
            out.extend_from_slice(&val.to_le_bytes());
        }
        out.extend_from_slice(&0u32.to_le_bytes());
        out
    }

    #[test]
    fn reads_synthetic_tiff() {
        let (w, h) = (7usize, 5usize);
        let data: Vec<u8> = (0..w * h * 2).map(|i| (i * 7 % 251) as u8).collect();
        let bytes = make_tiff(w, h, 16, 1, &data);
        let path = std::env::temp_dir().join(format!("marsrover_test_{}.tif", std::process::id()));
        std::fs::write(&path, &bytes).unwrap();
        let t = Tiff::open(&path).unwrap();
        assert_eq!((t.width, t.height, t.bits, t.samples, t.sample_format), (7, 5, 16, 1, 2));
        let win = t.read_window(2, 1, 3, 2).unwrap();
        let mut want = Vec::new();
        for y in 1..3 {
            want.extend_from_slice(&data[(y * w + 2) * 2..(y * w + 5) * 2]);
        }
        assert_eq!(win, want);
        assert!(t.read_window(6, 0, 3, 1).is_err());
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn reads_rgb_tiff() {
        let (w, h) = (4usize, 3usize);
        let data: Vec<u8> = (0..w * h * 3).map(|i| i as u8).collect();
        let bytes = make_tiff(w, h, 8, 3, &data);
        let path = std::env::temp_dir().join(format!("marsrover_test_rgb_{}.tif", std::process::id()));
        std::fs::write(&path, &bytes).unwrap();
        let t = Tiff::open(&path).unwrap();
        assert_eq!((t.width, t.height, t.bits, t.samples), (4, 3, 8, 3));
        assert_eq!(t.read_window(1, 1, 2, 1).unwrap(), data[(w + 1) * 3..(w + 3) * 3].to_vec());
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn reads_planar_rgb_tiff_as_interleaved_pixels() {
        let (w, h) = (5usize, 4usize);
        let data: Vec<u8> = (0..w * h * 3).map(|i| (i * 13 % 256) as u8).collect();
        let bytes = make_tiff_ex(w, h, 8, 3, &data, true);
        let path = std::env::temp_dir().join(format!("marsrover_test_planar_{}.tif", std::process::id()));
        std::fs::write(&path, &bytes).unwrap();
        let t = Tiff::open(&path).unwrap();
        assert_eq!((t.width, t.height, t.bits, t.samples), (5, 4, 8, 3));
        assert_eq!(t.read_window(1, 2, 3, 2).unwrap(), [&data[(2 * w + 1) * 3..(2 * w + 4) * 3], &data[(3 * w + 1) * 3..(3 * w + 4) * 3]].concat());
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn a_damaged_tiff_is_an_error_and_never_a_panic() {
        let (w, h) = (4usize, 3usize);
        let data: Vec<u8> = (0..w * h).map(|i| i as u8).collect();
        let good = make_tiff(w, h, 8, 1, &data);
        // the count field of directory entry `i` of the classic TIFF made above (the value field follows it)
        let count_at = |i: usize| u32::from_le_bytes(good[4..8].try_into().unwrap()) as usize + 2 + i * 12 + 4;
        let open = |name: &str, bytes: &[u8]| {
            let path = std::env::temp_dir().join(format!("marsrover_test_bad_{}_{}.tif", name, std::process::id()));
            std::fs::write(&path, bytes).unwrap();
            let t = Tiff::open(&path);
            std::fs::remove_file(&path).ok();
            t
        };
        let with = |at: usize, v: &[u8]| {
            let mut b = good.clone();
            b[at..at + v.len()].copy_from_slice(v);
            b
        };
        // a strip table shorter than the number of rows: the rows it does not list cannot be read
        let t = open("short", &with(count_at(4), &2u32.to_le_bytes())).unwrap();
        assert!(t.read_window(0, 1, w, 1).is_ok());
        assert!(t.read_window(0, 2, w, 1).is_err());
        // a tag that claims gigabytes, a directory with thousands of entries, no samples, 4-bit samples
        assert!(open("huge", &with(count_at(4), &u32::MAX.to_le_bytes())).is_err());
        assert!(open("entries", &with(count_at(0) - 6, &u16::MAX.to_le_bytes())).is_err());
        assert!(open("samples", &with(count_at(5) + 4, &0u32.to_le_bytes())).is_err());
        assert!(open("bits", &with(count_at(2) + 4, &4u32.to_le_bytes())).is_err());
        assert!(open("good", &good).is_ok());
    }

    #[test]
    fn a_strip_that_is_shorter_than_its_rows_is_not_read_past_its_end() {
        let (w, h) = (4usize, 3usize);
        for (planar, samples) in [(false, 1u16), (true, 3)] {
            let data: Vec<u8> = (0..w * h * samples as usize).map(|i| i as u8).collect();
            let good = make_tiff_ex(w, h, 8, samples, &data, planar);
            let ifd = u32::from_le_bytes(good[4..8].try_into().unwrap()) as usize;
            // the entry of tag 279 (StripByteCounts) and the table it points to
            let entry = (0..u16::from_le_bytes(good[ifd..ifd + 2].try_into().unwrap()) as usize)
                .map(|i| ifd + 2 + i * 12)
                .find(|e| u16::from_le_bytes(good[*e..*e + 2].try_into().unwrap()) == 279)
                .expect("the helper writes the strip sizes");
            let table = u32::from_le_bytes(good[entry + 8..entry + 12].try_into().unwrap()) as usize;
            let mut bad_file = good.clone();
            // the second strip claims to hold 2 bytes only
            bad_file[table + 4..table + 8].copy_from_slice(&2u32.to_le_bytes());
            let path = std::env::temp_dir().join(format!("marsrover_test_strip_{}_{}.tif", planar, std::process::id()));
            std::fs::write(&path, &bad_file).unwrap();
            let t = Tiff::open(&path).unwrap();
            assert!(t.read_window(0, 0, w, 1).is_ok(), "the first strip is whole");
            assert!(t.read_window(0, 1, w, 1).is_err(), "planar {}: the second strip is cut short", planar);
            assert_eq!(t.read_window(0, 1, 2, 1).unwrap().len(), 2 * samples as usize, "the part that fits is still there");
            std::fs::write(&path, &good).unwrap();
            let t = Tiff::open(&path).unwrap();
            assert_eq!(t.read_window(0, 1, w, 1).unwrap().len(), w * samples as usize);
            std::fs::remove_file(&path).ok();
        }
    }

    pub fn unhex(s: &str) -> Vec<u8> {
        (0..s.len() / 2).map(|i| u8::from_str_radix(&s[2 * i..2 * i + 2], 16).unwrap()).collect()
    }

    /// 40 x 12 pixels in strips of 5 rows (the last holds 2), written by libtiff (through GDAL) with LZW and the
    /// horizontal predictor: 8 bit RGB pixel by pixel, 8 bit RGB plane by plane, 16 bit grey. The pictures are
    /// `lzw_picture`.
    pub const LZW_RGB: &str = concat!(
        "49492a00080000000c0000010300010000002800000001010300010000000c00000002010300030000009e00000003010300",
        "01000000050000000601030001000000020000001101040003000000aa000000150103000100000003000000160103000100",
        "0000050000001701030003000000a40000001c01030001000000010000003d01030001000000020000005301030003000000",
        "b600000000000000080008000800c300c6006600bc0000007f01000045020000010001000100800020405010060906013fa0",
        "f0b84c30530485416191184422230f894363316864204d1d8848235088c45227227f00413087fc325a0200410050497cbc55",
        "21014ce472e824c4042893cc27b3c9cc12813b8ccbe5934824629543a100a5f3a7f808253a9f566a135a851e7d58a654aa12",
        "4a856ac567b04fea111afd86cc2799596b76e0186ecd6db3d3e335eb750696029bd462369bd4468f7f8ace2113e8c59af585",
        "02092ff3a93546cd47bd5fe7d538247e8b678e65ae36aa45dee780b0e66e530808800145a020280801057f41608027fc1403",
        "0882c1c0428854161a0287c321d168e44e231b8d4623b198945243128cc5e17128bc9a511d954400402030da252b8f80a130",
        "68ac8453309045e254382c9a49209dd126705134f6770ba14824b1d97cea7337038fe3329a94cab91e9e586b75e9009e3b38",
        "b0c4a93059fd862f47b4ce65d239cd46660824542cf75bdd82953bafd564d6faa4f6596c9cd3f0b22ab582f521c7ca81251a",
        "55c29587015b7310bb5e32334db8d86d184016826f899cd8f4b579cda2590180028b4010280a08027f414050500415ff0e85",
        "4144d110143e0d058480a160286c720a2782c1e2d1683c8a20021443255178f456570794cb2331b8b4766a0b31cd2573690c",
        "f6110598cea5d2c83c76322995cd6291992c4a5f3e9249e3b208d4ee4f45874040"
    );
    pub const LZW_RGB_PLANAR: &str = concat!(
        "49492a00080000000c0000010300010000002800000001010300010000000c00000002010300030000009e00000003010300",
        "01000000050000000601030001000000020000001101040009000000b6000000150103000100000003000000160103000100",
        "0000050000001701030009000000a40000001c01030001000000020000003d01030001000000020000005301030003000000",
        "da0000000000000008000800080021002000140021002100140079007b003b00e00000000101000021010000350100005601",
        "0000770100008b010000040200007f020000010001000100800000b03824160d07844260801854361d0a0143e251301c4e2d",
        "0d0245e3507808800160503824160d07844100d098643612078744624088945618098b4660d010800280b03824160d078442",
        "6080b854361d0a8080800000503824160d07844260809854361d0a0943e25130dc4e2d0d1245e3507808800b40503824160d",
        "07844260836854361d0a1fc3e25132444e2d0d28c5e3507808801680503824160d07844260863854361d0a80808000002017",
        "f40e0a2982c120c29854344d0688422210a7f805fe00013fdfe2a7f00a13171441001027f808511f8b3fc531591c964b2396",
        "c8230008d40853308d0080028003fa31170009e7531984fe2a019e45e282a9ecea2afe90d1e0a009bcd22d148f0066028a3c",
        "5e4a268cc8a3127ad4e0551a81cc20208000800fe013fc02fe000a20a01833fdfe280043225097fc45ff0287c5a2f040040a",
        "071d7f8a61d0c00494500188c223a26014122b28144be540200c4dfd0c884460f3513c5e4b1f148020d3f84d0a5115014167",
        "d0e014e66f2f98c923141974a6154ca6496513f90d0a5b3a134fe3001b0c0a1135b0c963cff8088000402fe01001feff0109",
        "804ff81c14002700c1e05071400000018345c510d7fc6617168640c510b90801fc298f3fa04268bc46230f874320d010"
    );
    pub const LZW_GRAY16: &str = concat!(
        "49492a00080000000c0000010300010000002800000001010300010000000c00000002010300010000001000000003010300",
        "01000000050000000601030001000000010000001101040003000000a4000000150103000100000001000000160103000100",
        "00000500000017010300030000009e0000001c01030001000000010000003d01030001000000020000005301030001000000",
        "0100000000000000aa00b7005a00b00000005a0100001102000080000008701a0807048341a110782c36170b8543a1b118a4",
        "4a2b15884322a2500220068401a0e1a858f80d0c0340c96412293c9241069248a57259749a510c99c9d012a01c7a652191c9",
        "64e4a0048241319ecde4906a300e4904914a66b33a447aa54e9e52e812d86d36912cac1bc012793cc28122a8562af48b2c4a",
        "5304a456a452493c827756864eec941b9c35291db3daa6d5f92da295409f606c13a92c7aef25b5d624593a161e02802e4008",
        "401a14068301a20070484411030b8821c068288422250f824190d058a80e311085452290490c42331e84c7610de004290003",
        "8bc721b329344235079c4220d3797c4a091499c122506864a2771301c6e0d230180c0343a44ea7112844526f3f9ac52a1408",
        "ec1a2d1c87c4a4529ac52e715e9800c50018246e1152a0c7289499acbee742a3472cb38825f6d32f8ddb67156be00c9a01a5",
        "4a24b1b9eca23784c7c76150887c1a7d1d874d2f127cadd2c71b8dc040801c8028701a14068201a120f0982c310c0341c421",
        "90488c2209088b42e1f0a4080e091d8a00e1f0888c2a15044047a25269100d2e014444a231191c3a1b0a92c363b0f8ecc63b",
        "38864c615298342a8b3a01cc6671290cee1901"
    );

    /// The pixel (x, y) of the pictures in the fixtures above, all samples.
    pub fn lzw_picture(x: usize, y: usize, rgb: bool) -> Vec<u8> {
        if rgb {
            vec![((x * 5 + y) % 256) as u8, ((x * 2 + y * 9) % 256) as u8, (((x / 8) * 40 + ((x * 7 + y * 13) ^ (x * y)) % 3) % 256) as u8]
        } else {
            (((x * 900 + y * 37 + ((x * 3 + y * 5) ^ (x * y)) % 5) % 65536) as u16).to_le_bytes().to_vec()
        }
    }

    #[test]
    fn lzw_files_written_by_libtiff_are_read_exactly() {
        for (name, hex, rgb) in [("rgb", LZW_RGB, true), ("planar", LZW_RGB_PLANAR, true), ("gray16", LZW_GRAY16, false)] {
            let path = std::env::temp_dir().join(format!("marsrover_test_lzw_{}_{}.tif", name, std::process::id()));
            std::fs::write(&path, unhex(hex)).unwrap();
            let t = Tiff::open(&path).unwrap();
            std::fs::remove_file(&path).ok();
            assert_eq!((t.width, t.height, t.rows_per_strip), (40, 12, 5), "{}", name);
            assert_eq!((t.samples, t.bits), (if rgb { 3 } else { 1 }, if rgb { 8 } else { 16 }), "{}", name);
            // whole rows, then windows that start and end inside a row, across the three strips and back again
            for y in [0usize, 4, 5, 9, 10, 11, 7, 2, 11, 0] {
                let want: Vec<u8> = (0..40).flat_map(|x| lzw_picture(x, y, rgb)).collect();
                assert!(t.read_window(0, y, 40, 1).unwrap() == want, "{}: row {}", name, y);
                let part: Vec<u8> = (13..29).flat_map(|x| lzw_picture(x, y, rgb)).collect();
                assert!(t.read_window(13, y, 16, 1).unwrap() == part, "{}: part of row {}", name, y);
            }
            assert!(t.read_window(0, 12, 1, 1).is_err(), "{}", name);
        }
    }

    /// The writer side of `lzw_decode`.
    fn lzw_encode(data: &[u8]) -> Vec<u8> {
        struct Bits {
            out: Vec<u8>,
            acc: u32,
            held: u32,
        }
        impl Bits {
            fn put(&mut self, code: u32, width: u32) {
                self.acc = (self.acc << width) | code;
                self.held += width;
                while self.held >= 8 {
                    self.out.push((self.acc >> (self.held - 8)) as u8);
                    self.held -= 8;
                    self.acc &= (1 << self.held) - 1;
                }
            }
        }
        let mut bits = Bits { out: Vec::new(), acc: 0, held: 0 };
        let mut table: std::collections::HashMap<(u32, u8), u32> = std::collections::HashMap::new();
        let (mut next, mut width, mut seen, mut first) = (258u32, 9u32, 258u32, true);
        bits.put(256, 9);
        // what the decoder does after each code it reads: one more entry (but not after the first), and wider codes
        let decoded = |width: &mut u32, seen: &mut u32, first: &mut bool| {
            if *first {
                *first = false;
            } else {
                *seen += 1;
            }
            if *seen + 1 >= (1 << *width) && *width < 12 {
                *width += 1;
            }
        };
        let mut current: Option<u32> = None;
        for &c in data {
            let Some(w) = current else {
                current = Some(c as u32);
                continue;
            };
            if let Some(&code) = table.get(&(w, c)) {
                current = Some(code);
                continue;
            }
            bits.put(w, width);
            decoded(&mut width, &mut seen, &mut first);
            table.insert((w, c), next);
            next += 1;
            current = Some(c as u32);
            if next >= 4094 {
                bits.put(256, width);
                table.clear();
                (next, width, seen, first) = (258, 9, 258, true);
            }
        }
        if let Some(w) = current {
            bits.put(w, width);
            decoded(&mut width, &mut seen, &mut first);
        }
        bits.put(257, width);
        if bits.held > 0 {
            bits.put(0, 8 - bits.held);
        }
        bits.out
    }

    #[test]
    fn lzw_survives_table_resets_and_every_code_width() {
        let noise = |i: u64| (i.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 41) as u8;
        // runs, noise (the table fills up at once), and a repeating pattern (long strings, the KwKwK case)
        let mut data: Vec<u8> = vec![7; 3000];
        data.extend((0..40_000u64).map(noise));
        data.extend((0..30_000usize).map(|i| (i % 5) as u8));
        data.extend(std::iter::repeat_n(9, 70_000));
        for len in [0usize, 1, 2, 300, 4000, data.len()] {
            let packed = lzw_encode(&data[..len]);
            assert!(lzw_decode(&packed, len).unwrap() == data[..len], "{} bytes", len);
        }
    }

    #[test]
    fn a_lzw_strip_that_is_cut_short_or_damaged_is_an_error_or_short_never_a_panic() {
        let data: Vec<u8> = (0..5000u32).map(|i| (i * i / 7) as u8).collect();
        let packed = lzw_encode(&data);
        // cut short: what was decoded is a prefix, and the caller compares it with the rows it needs
        let cut = lzw_decode(&packed[..packed.len() / 2], data.len()).unwrap();
        assert!(cut.len() < data.len() && cut[..] == data[..cut.len()]);
        // a code that names an entry that does not exist yet
        assert!(lzw_decode(&[0x80, 0x01, 0xFF, 0xFF, 0xFF], 100).is_err());
        // old-style LZW
        assert!(lzw_decode(&[0x00, 0x01, 0x02], 10).is_err());
        // garbage of every kind: no panic, no more than asked for
        for seed in 0..200u64 {
            let junk: Vec<u8> = (0..400u64).map(|i| (seed.wrapping_mul(2654435761).wrapping_add(i.wrapping_mul(40503)) >> 7) as u8).collect();
            if let Ok(v) = lzw_decode(&junk, 2000) {
                assert!(v.len() <= 2000 + 4096, "an answer of {} bytes", v.len());
            }
        }
    }
}
