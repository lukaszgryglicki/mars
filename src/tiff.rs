//! Strip-organised, uncompressed TIFF / BigTIFF reader with GeoTIFF tags, reading through `pread`.

use std::fs::File;
use std::io;
use std::os::unix::fs::FileExt;
use std::path::Path;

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
    pub nodata: Option<f64>,
    pub pixel_scale: Option<[f64; 3]>,
    pub tiepoint: Option<[f64; 6]>,
}

fn bad(msg: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.into())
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
        if one(259, 1)? != 1 {
            return Err(bad("compressed TIFF is not supported"));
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
            nodata,
            pixel_scale,
            tiepoint,
        })
    }

    pub fn bytes_per_pixel(&self) -> usize {
        self.samples as usize * (self.bits as usize / 8)
    }

    pub fn is_little_endian(&self) -> bool {
        self.little
    }

    /// Read `count` pixels (all samples) of row `y` starting at column `x0` into `out`.
    pub fn read_row(&self, y: usize, x0: usize, count: usize, out: &mut [u8]) -> io::Result<()> {
        let bpp = self.bytes_per_pixel();
        if y >= self.height || x0.saturating_add(count) > self.width || out.len() < count.saturating_mul(bpp) {
            return Err(bad("TIFF read out of range"));
        }
        let strip = y / self.rows_per_strip;
        let row_in_strip = y % self.rows_per_strip;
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

    #[test]
    fn reads_real_ctx_tile_when_present() {
        let p = Path::new(env!("CARGO_MANIFEST_DIR")).join("data/_work/E-004_N-04.tif");
        if !p.exists() {
            eprintln!("skipped: pilot CTX tile not present");
            return;
        }
        let t = Tiff::open(&p).unwrap();
        assert_eq!((t.width, t.height, t.bits, t.samples), (47420, 47420, 8, 1));
        assert_eq!(t.nodata, Some(0.0));
        let ps = t.pixel_scale.unwrap();
        assert!((ps[0] - 4.999_974).abs() < 1e-5);
        let w = t.read_window(20000, 20000, 64, 64).unwrap();
        let mean = w.iter().map(|&v| v as f64).sum::<f64>() / w.len() as f64;
        assert!((100.0..200.0).contains(&mean), "{}", mean);
    }
}
