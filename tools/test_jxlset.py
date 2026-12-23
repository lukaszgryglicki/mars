#!/usr/bin/env python3
"""Tests of tools/jxlset.py (the reader of the JPEG XL sets that `marsrover convert-data` makes) and of what the other tools do
with a raster that exists only as a set.

    python3 -m unittest discover -s tools -p 'test_*.py' -v

They need the libjxl tools cjxl and djxl, numpy and Pillow; the tests of make_bodies also need OpenCV and SciPy, and the one that
runs the converter needs a build of the game (make release). Without a prerequisite a test is skipped, and says which.
"""
import contextlib
import io
import json
import os
import struct
import subprocess
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import jxlset

try:
    import numpy as np
    from PIL import Image
    MISSING = None
except ImportError as e:
    np = Image = None
    MISSING = str(e)
if MISSING is None and not jxlset.tools_available():
    MISSING = "the libjxl tools cjxl and djxl"
try:
    import fetch_data
    import make_bodies
    BODIES_MISSING = None
except ImportError as e:  # OpenCV, SciPy or Pillow: optional dependencies of the body-map converter
    fetch_data = make_bodies = None
    BODIES_MISSING = str(e)

BLOCK = 2880


def read(path, mode="rb"):
    with open(path, mode) as f:
        return f.read()

def run(*cmd):
    subprocess.run([str(c) for c in cmd], check=True, capture_output=True)


def fits_file(values, w, h, extra=()):
    """A FITS file of one image of 32 bit floats; `values` are the bit patterns."""
    cards = ["SIMPLE  =                    T", "BITPIX  =                  -32", "NAXIS   =                    2",
             "NAXIS1  = %20d" % w, "NAXIS2  = %20d" % h] + list(extra) + ["END"]
    head = b"".join(c.ljust(80).encode("ascii") for c in cards)
    head += b" " * (-len(head) % BLOCK)
    body = b"".join(struct.pack(">I", v) for v in values)
    return head + body + b"\0" * (-len(body) % BLOCK)


class Sets(unittest.TestCase):
    def setUp(self):
        if MISSING:
            self.skipTest("prerequisite missing: " + MISSING)
        self.dir = tempfile.TemporaryDirectory()
        self.addCleanup(self.dir.cleanup)
        self.root = self.dir.name

    def path(self, rel):
        p = os.path.join(self.root, rel)
        os.makedirs(os.path.dirname(p), exist_ok=True)
        return p

    def make_set(self, rel, arr, depth=0, kind="lossless", nodata=None, alpha=None, offset=0, source=None, distance=0.0):
        """The set of a raster `arr` (height, width, channels) written the way src/mosaic.rs writes it: tiles of the cut of
        `depth` levels, each encoded by cjxl; `alpha` is an array of the pixels that have data (lossy sets with no-data)."""
        h, w, c = arr.shape
        n = 1 << depth
        bx, by = jxlset.bounds(w, n), jxlset.bounds(h, n)
        folder = jxlset.set_dir(self.path(rel))
        os.makedirs(folder)
        tiles = []
        for j in range(n):
            for i in range(n):
                part = arr[by[j]:by[j + 1], bx[i]:bx[i + 1]].astype(np.int32) + offset
                if alpha is not None:
                    part = np.concatenate([part, alpha[by[j]:by[j + 1], bx[i]:bx[i + 1], None].astype(np.int32) * 255], axis=2)
                part = part.astype(np.uint16 if arr.dtype in (np.int16, np.uint16) else np.uint8)
                png = os.path.join(folder, "t.png")
                if part.shape[2] == 1:
                    Image.fromarray(part[..., 0]).save(png)
                elif part.shape[2] == 2:
                    Image.merge("LA", [Image.fromarray(part[..., 0]), Image.fromarray(part[..., 1])]).save(png)
                else:
                    Image.fromarray(part).save(png)
                out = os.path.join(folder, jxlset.tile_name(depth, i, j))
                run("cjxl", png, out, "-d", distance, "-e", 3, "--quiet")
                os.remove(png)
                tiles.append([os.path.getsize(out), int(alpha is not None), 0.0, 0])
        self.write_index(folder, source or os.path.basename(rel), arr, depth, kind, nodata, offset, tiles, distance)
        return folder

    def write_index(self, folder, source, arr, depth, kind, nodata, offset, tiles, distance=0.0, bits=None, sample_format=None):
        h, w, c = arr.shape
        idx = {"format": 1, "complete": True, "source": {"name": source, "bytes": 1234}, "kind": kind, "distance": distance, "effort": 3,
               "width": w, "height": h, "channels": c, "bits": bits or (16 if arr.dtype in (np.int16, np.uint16) else 8),
               "sample_format": sample_format or (2 if arr.dtype == np.int16 else 1), "nodata": nodata, "offset": offset,
               "pixel_scale": None, "tiepoint": None, "depth": depth, "tiles": tiles, "verified": None, "memory": {"budget": 0, "workers": 1}}
        with open(os.path.join(folder, "index.json"), "w") as f:
            json.dump(idx, f)


class Reading(Sets):
    def test_a_set_is_there_when_it_is_whole_and_made_from_a_file_of_that_name(self):
        arr = np.arange(40 * 30 * 3, dtype=np.uint8).reshape(30, 40, 3)
        folder = self.make_set("dem/a.tif", arr, depth=1)
        a = os.path.join(self.root, "dem/a.tif")
        self.assertTrue(jxlset.present(a))
        self.assertEqual(jxlset.whole(a)[0], folder)
        self.assertEqual(jxlset.whole(folder)[1]["width"], 40)
        self.assertFalse(jxlset.present(os.path.join(self.root, "dem/other.tif")), "no set at all")
        self.assertFalse(jxlset.present(os.path.join(self.root, "dem/a.png")), "a set made from a file of another name")
        # a tile that is gone or has another size: not whole; an interrupted conversion: not whole
        tile = os.path.join(folder, jxlset.tile_name(1, 1, 0))
        keep = read(tile)
        with open(tile, "ab") as f:
            f.write(b"x")
        self.assertIsNone(jxlset.whole(a))
        os.remove(tile)
        self.assertIsNone(jxlset.whole(a))
        with open(tile, "wb") as f:
            f.write(keep)
        self.assertIsNotNone(jxlset.whole(a))
        idx = json.loads(read(os.path.join(folder, "index.json"), "r"))
        idx["complete"] = False
        with open(os.path.join(folder, "index.json"), "w") as f:
            json.dump(idx, f)
        self.assertFalse(jxlset.present(a))
        # the file itself counts, and so does a set in an unreadable state not at all
        with open(self.path("dem/b.tif"), "wb") as f:
            f.write(b"II*\0")
        self.assertTrue(jxlset.present(os.path.join(self.root, "dem/b.tif")))
        os.makedirs(self.path("dem/c.jxlset/x"))
        self.assertFalse(jxlset.present(os.path.join(self.root, "dem/c.tif")))

    def test_an_original_that_is_not_the_file_the_set_was_made_from_outdates_the_set(self):
        arr = np.full((6, 8, 1), 7, dtype=np.uint8)
        folder = self.make_set("dem/d.tif", arr)
        d = os.path.join(self.root, "dem/d.tif")
        idx = json.loads(read(os.path.join(folder, "index.json"), "r"))
        with open(d, "wb") as f:
            f.write(b"x" * idx["source"]["bytes"])
        # a set that recorded the time of its original stands only for a file of that size and that time
        idx["source"]["mtime_ns"] = 1_600_000_000_000_000_000
        with open(os.path.join(folder, "index.json"), "w") as f:
            json.dump(idx, f)
        os.utime(d, ns=(1_600_000_000_000_000_000, 1_600_000_000_000_000_000))
        self.assertIsNotNone(jxlset.whole(d))
        os.utime(d, ns=(1_600_000_001_000_000_000, 1_600_000_001_000_000_000))
        self.assertIsNone(jxlset.whole(d), "the same length a second later is another file")
        self.assertIsNotNone(jxlset.whole(folder), "the set folder itself is still whole")
        # a set from before the time was recorded must be younger than the file
        del idx["source"]["mtime_ns"]
        with open(os.path.join(folder, "index.json"), "w") as f:
            json.dump(idx, f)
        self.assertIsNotNone(jxlset.whole(d))
        later = os.stat(os.path.join(folder, "index.json")).st_mtime_ns + 1_000_000_000
        os.utime(d, ns=(later, later))
        self.assertIsNone(jxlset.whole(d))
        os.remove(d)
        self.assertIsNotNone(jxlset.whole(d), "with the file gone the set is the raster")

    def test_every_sample_comes_back_across_the_cuts_and_in_windows(self):
        rng = np.random.default_rng(3)
        for depth, (w, h, c) in ((0, (37, 23, 1)), (1, (41, 29, 3)), (2, (50, 38, 3))):
            arr = rng.integers(0, 256, (h, w, c), dtype=np.uint8)
            self.make_set("x/%d.png" % depth, arr, depth=depth)
            got, idx = jxlset.read_array(os.path.join(self.root, "x/%d.png" % depth))
            self.assertEqual((got.dtype, got.shape), (np.uint8, arr.shape))
            self.assertTrue(np.array_equal(got, arr), "depth %d" % depth)
            for x0, y0, rw, rh in ((0, 0, 1, 1), (w // 2 - 3, h // 2 - 2, 7, 5), (w - 5, h - 4, 5, 4), (1, 2, w - 2, h - 3)):
                part, _ = jxlset.read_array(os.path.join(self.root, "x/%d.png" % depth), (x0, y0, rw, rh))
                self.assertTrue(np.array_equal(part, arr[y0:y0 + rh, x0:x0 + rw]), "window %s at depth %d" % ((x0, y0, rw, rh), depth))
        with self.assertRaises(ValueError):
            jxlset.read_array(os.path.join(self.root, "x/1.png"), (30, 20, 20, 20))
        with self.assertRaises(ValueError):
            jxlset.read_array(os.path.join(self.root, "x/none.png"))

    def test_a_signed_16_bit_raster_gets_its_offset_taken_off(self):
        rng = np.random.default_rng(4)
        arr = rng.integers(-8000, 21000, (26, 33, 1), dtype=np.int16)
        arr[0, 0, 0], arr[3, 4, 0], arr[5, 6, 0] = -32768, 32767, 0
        self.make_set("dem/e.tif", arr, depth=1, nodata=-32768.0, offset=32768)
        got, idx = jxlset.read_array(os.path.join(self.root, "dem/e.tif"))
        self.assertEqual(got.dtype, np.int16)
        self.assertTrue(np.array_equal(got, arr))
        self.assertEqual(idx["nodata"], -32768.0)

    def test_a_lossy_set_gives_back_the_pixels_without_data_and_never_mistakes_one_with_data_for_them(self):
        arr = np.full((20, 24, 1), 90, np.uint8)
        arr[:8, :10] = 0          # no data
        arr[12, 12] = 0           # a pixel WITH data whose value is the no-data value
        has = np.ones((20, 24), bool)
        has[:8, :10] = False
        self.make_set("bodies/m.tif", arr, depth=0, kind="lossy", nodata=0.0, alpha=has)
        got, _ = jxlset.read_array(os.path.join(self.root, "bodies/m.tif"))
        self.assertTrue((got[:8, :10] == 0).all(), "the pixels without data are 0 again")
        self.assertEqual(int(got[12, 12, 0]), 1, "a pixel with data is not given the no-data value")
        self.assertTrue((got[has] != 0).all())

    def test_a_jpeg_and_a_fits_file_are_made_again_byte_for_byte_from_their_sets(self):
        jpeg = self.path("bodies/venus/uv.jpg")
        Image.fromarray(np.random.default_rng(1).integers(0, 256, (24, 40, 3), dtype=np.uint8)).save(jpeg, quality=80)
        folder = jxlset.set_dir(jpeg)
        os.makedirs(folder)
        run("cjxl", jpeg, os.path.join(folder, "q.jxl"), "--lossless_jpeg=1", "--quiet")
        arr = np.zeros((24, 40, 3), np.uint8)
        self.write_index(folder, "uv.jpg", arr, 0, "lossless", None, 0, [[os.path.getsize(os.path.join(folder, "q.jxl")), 0, 0.0, 0]])
        original = read(jpeg)
        os.remove(jpeg)
        self.assertTrue(jxlset.present(jpeg))
        with jxlset.as_file(jpeg, os.path.join(self.root, "_work")) as real:
            self.assertEqual(read(real), original)
            scratch = real
        self.assertFalse(os.path.exists(scratch), "the file made again is removed")
        # a FITS file with every kind of float; the set keeps its header
        bits = [0x7FC12345, 0xFFC00001, 0x7F800001, 0x7F800000, 0xFF800000, 0x80000000, 1, 0x7F7FFFFF] + list(range(0x3F800000, 0x3F800000 + 5 * 7 - 8))
        fits = fits_file(bits, 7, 5, ["BSCALE  =                  1.0 / a / slash"])
        path = self.path("bodies/jupiter/opal_x.fits")
        with open(path, "wb") as f:
            f.write(fits)
        folder = jxlset.set_dir(path)
        os.makedirs(folder)
        rows = b"".join(struct.pack("<I", v) for v in bits)
        pfm = os.path.join(folder, "t.pfm")
        with open(pfm, "wb") as f:
            f.write(b"Pf\n7 5\n-1.0\n")
            for r in range(4, -1, -1):
                f.write(rows[r * 28:(r + 1) * 28])
        run("cjxl", pfm, os.path.join(folder, "q.jxl"), "-d", 0, "--quiet")
        os.remove(pfm)
        with open(os.path.join(folder, jxlset.FITS_HEADER), "wb") as f:
            f.write(fits[:BLOCK])
        self.write_index(folder, "opal_x.fits", np.zeros((5, 7, 1), np.uint8), 0, "lossless", None, 0, [[os.path.getsize(os.path.join(folder, "q.jxl")), 0, 0.0, 0]], bits=32, sample_format=3)
        os.remove(path)
        out = os.path.join(self.root, "back.fits")
        jxlset.restore(path, out)
        self.assertEqual(read(out), fits)
        with self.assertRaises(ValueError):
            jxlset.read_array(path)
        self.assertFalse(os.path.exists(out + ".part"))
        # neither the file nor a set: the name is handed on, and the reader that wanted it reports what it finds
        with jxlset.as_file(os.path.join(self.root, "none.jpg")) as real:
            self.assertEqual(real, os.path.join(self.root, "none.jpg"))

    def test_the_manifest_line_of_a_set(self):
        arr = np.zeros((10, 12, 1), np.uint8)
        self.make_set("dem/n.tif", arr, depth=1)
        size, digest, note = jxlset.manifest_fields(os.path.join(self.root, "dem/n.tif"))
        self.assertGreater(size, 0)
        self.assertEqual(len(digest), 64)
        self.assertIn("converted from n.tif", note)
        self.assertIn("4 tiles", note)


@unittest.skipIf(BODIES_MISSING is not None, "prerequisite missing: %s" % BODIES_MISSING)
class Tools(Sets):
    def test_the_download_tool_counts_a_set_as_the_file(self):
        old = fetch_data.DATA
        fetch_data.DATA = self.root
        self.addCleanup(setattr, fetch_data, "DATA", old)
        arr = np.full((8, 8, 1), 7, np.uint8)
        self.make_set("dem/x.tif", arr)
        # no download and no request for the size: the URL is nonsense, and asking the network would fail
        with contextlib.redirect_stdout(io.StringIO()) as out:
            fetch_data.fetch("http://invalid.invalid/x.tif", "dem/x.tif", 2)
            fetch_data.fetch_small("http://invalid.invalid/x.tif", "dem/x.tif")
        self.assertEqual(out.getvalue().count("skip dem/x.tif"), 2, out.getvalue())
        self.assertFalse(os.path.exists(os.path.join(self.root, "dem", "x.tif")))
        # the manifest line is written once
        fetch_data.note_manifest("dem/x.tif")
        fetch_data.note_manifest("dem/x.tif")
        lines = read(os.path.join(self.root, "MANIFEST.tsv"), "r").splitlines()
        self.assertEqual(len(lines), 1)
        self.assertEqual(lines[0].split("\t")[1], os.path.join("dem", "x.jxlset"))
        # --list says so
        old_files = (fetch_data.FILES, fetch_data.SMALL)
        fetch_data.FILES, fetch_data.SMALL = [("http://invalid.invalid/x.tif", "dem/x.tif"), ("http://invalid.invalid/y.tif", "dem/y.tif")], []
        self.addCleanup(lambda: setattr(fetch_data, "FILES", old_files[0]) or setattr(fetch_data, "SMALL", old_files[1]))
        argv = sys.argv
        sys.argv = ["fetch_data.py", "--list"]
        try:
            with contextlib.redirect_stdout(io.StringIO()) as out:
                self.assertEqual(fetch_data.main(), 0)
        finally:
            sys.argv = argv
        self.assertIn("JPEG XL  dem/x.tif", out.getvalue())
        self.assertIn("missing  dem/y.tif", out.getvalue())
        self.assertIn("sky/hips", out.getvalue(), "the tiles of the sky surveys come with everything")
        # the word dem leaves the sky surveys out; hips alone asks for nothing else
        for words, files, sky in ((["dem"], True, False), (["hips"], False, True)):
            sys.argv = ["fetch_data.py", "--list", *words]
            try:
                with contextlib.redirect_stdout(io.StringIO()) as out:
                    self.assertEqual(fetch_data.main(), 0)
            finally:
                sys.argv = argv
            self.assertEqual("dem/y.tif" in out.getvalue(), files, words)
            self.assertEqual("sky/hips" in out.getvalue(), sky, words)

    def test_the_body_maps_are_made_from_pictures_that_exist_only_as_sets(self):
        old = make_bodies.WORK
        make_bodies.WORK = os.path.join(self.root, "_work")
        self.addCleanup(setattr, make_bodies, "WORK", old)
        rng = np.random.default_rng(9)
        # a grey raster with no data: the area average leaves the pixels without data out
        arr = rng.integers(20, 200, (16, 32, 1), dtype=np.uint8)
        arr[:, :8] = 0
        self.make_set("bodies/titan/t.tif", arr, depth=1, nodata=0.0)
        got, mask = make_bodies.gdal_small(os.path.join(self.root, "bodies/titan/t.tif"), 8, 4)
        want = arr[..., 0].astype(np.float32).reshape(4, 4, 8, 4).mean(axis=(1, 3))
        self.assertEqual(got.shape, (1, 4, 8))
        self.assertTrue(mask[:, 2:].all() and not mask[:, :2].any())
        self.assertTrue(np.allclose(got[0][:, 2:], want[:, 2:], atol=1e-3))
        # a PNG with an alpha channel, read as RGBA
        rgba = rng.integers(0, 256, (10, 14, 4), dtype=np.uint8)
        rgba[..., 3] = np.maximum(rgba[..., 3], 1)
        self.make_set("bodies/earth/bt.png", rgba, depth=1)
        self.assertTrue(np.array_equal(make_bodies.read_rgba(os.path.join(self.root, "bodies/earth/bt.png")), rgba))
        # a JPEG: the same picture as from the file
        jpeg = self.path("bodies/sun/s.jpg")
        Image.fromarray(rng.integers(0, 256, (30, 20, 3), dtype=np.uint8)).save(jpeg, quality=85)
        from_file = make_bodies.load_picture(jpeg)
        folder = jxlset.set_dir(jpeg)
        os.makedirs(folder)
        run("cjxl", jpeg, os.path.join(folder, "q.jxl"), "--lossless_jpeg=1", "--quiet")
        self.write_index(folder, "s.jpg", np.zeros((30, 20, 3), np.uint8), 0, "lossless", None, 0, [[os.path.getsize(os.path.join(folder, "q.jxl")), 0, 0.0, 0]])
        os.remove(jpeg)
        self.assertTrue(np.array_equal(make_bodies.load_picture(jpeg), from_file))
        # a FITS file
        bits = list(range(0x3F800000, 0x3F800000 + 6 * 4))
        fits = fits_file(bits, 6, 4)
        fpath = self.path("bodies/jupiter/f.fits")
        with open(fpath, "wb") as f:
            f.write(fits)
        want_a, want_h = make_bodies.read_fits(fpath)
        folder = jxlset.set_dir(fpath)
        os.makedirs(folder)
        rows = b"".join(struct.pack("<I", v) for v in bits)
        pfm = os.path.join(folder, "t.pfm")
        with open(pfm, "wb") as f:
            f.write(b"Pf\n6 4\n-1.0\n")
            for r in range(3, -1, -1):
                f.write(rows[r * 24:(r + 1) * 24])
        run("cjxl", pfm, os.path.join(folder, "q.jxl"), "-d", 0, "--quiet")
        os.remove(pfm)
        with open(os.path.join(folder, jxlset.FITS_HEADER), "wb") as f:
            f.write(fits[:BLOCK])
        self.write_index(folder, "f.fits", np.zeros((4, 6, 1), np.uint8), 0, "lossless", None, 0, [[os.path.getsize(os.path.join(folder, "q.jxl")), 0, 0.0, 0]], bits=32, sample_format=3)
        os.remove(fpath)
        got_a, got_h = make_bodies.read_fits(fpath)
        self.assertTrue(np.array_equal(got_a, want_a) and got_h == want_h)
        self.assertEqual(os.listdir(os.path.join(self.root, "_work")), [], "nothing is left in the scratch folder")


class Converter(Sets):
    """The sets that the game makes are read by this module."""

    def test_what_marsrover_convert_data_makes_is_read_back(self):
        exe = jxlset.marsrover()
        if exe is None:
            self.skipTest("prerequisite missing: a build of the game (make release)")
        rng = np.random.default_rng(5)
        rgb = rng.integers(0, 256, (60, 90, 3), dtype=np.uint8)
        Image.fromarray(rgb).save(self.path("other/p.png"))
        jpeg = self.path("other/j.jpg")
        Image.fromarray(rng.integers(0, 256, (24, 40, 3), dtype=np.uint8)).save(jpeg, quality=80)
        original = read(jpeg)
        bits = list(range(0x3F800000, 0x3F800000 + 6 * 4))
        fits = fits_file(bits, 6, 4)
        with open(self.path("other/f.fits"), "wb") as f:
            f.write(fits)
        listing = subprocess.run([exe, "convert-data", "--data", self.root, "--list"], capture_output=True, text=True).stdout
        if "other/j.jpg" not in listing or "other/f.fits" not in listing:
            self.skipTest("the build of the game is older than the JPEG and FITS conversion")
        done = subprocess.run([exe, "convert-data", "--data", self.root], capture_output=True, text=True)
        self.assertEqual(done.returncode, 0, done.stdout + done.stderr)
        for name in ("p.png", "j.jpg", "f.fits"):
            self.assertFalse(os.path.exists(os.path.join(self.root, "other", name)), name + " is deleted once its set is proven")
            self.assertTrue(jxlset.present(os.path.join(self.root, "other", name)), name)
        got, _ = jxlset.read_array(os.path.join(self.root, "other/p.png"))
        self.assertTrue(np.array_equal(got, rgb), "unknown rasters are stored lossless")
        out = os.path.join(self.root, "j.jpg")
        jxlset.restore(os.path.join(self.root, "other/j.jpg"), out)
        self.assertEqual(read(out), original)
        out = os.path.join(self.root, "f.fits")
        jxlset.restore(os.path.join(self.root, "other/f.fits"), out)
        self.assertEqual(read(out), fits)
        # the download tool does not fetch them again
        again = subprocess.run([exe, "convert-data", "--data", self.root, "--list"], capture_output=True, text=True).stdout
        self.assertIn("other/p.jxlset", again)


if __name__ == "__main__":
    unittest.main()
