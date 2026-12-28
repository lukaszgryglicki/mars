#!/usr/bin/env python3
"""Tests of the FITS reader, the Mini-RF reader and the writer of the finer copies of the maps of tools/make_bodies.py.

    python3 -m unittest discover -s tools -p 'test_*.py' -v

The converter needs cv2, numpy, Pillow and SciPy (optional for the game itself); without them these tests are skipped.
"""
import json
import os
import signal
import struct
import sys
import tempfile
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
try:
    import jxlset
    import make_bodies
    import numpy as np
    MISSING = None
except ImportError as e:  # an optional dependency of the converter
    jxlset = None
    make_bodies = None
    MISSING = str(e)

BLOCK = 2880
REAL = os.path.join(os.path.dirname(os.path.abspath(__file__)), "..", "data", "bodies", "jupiter", "opal_2017a_f275w.fits")


def card(text):
    return text.ljust(80)[:80].encode("ascii")


def header(cards, end=True):
    raw = b"".join(card(c) for c in cards) + (card("END") if end else b"")
    return raw + b" " * (-len(raw) % BLOCK)


def image_cards(n1, n2, bitpix=-32, naxis=2):
    return ["SIMPLE  =                    T", "BITPIX  = %20d" % bitpix, "NAXIS   = %20d" % naxis,
            "NAXIS1  = %20d" % n1, "NAXIS2  = %20d" % n2, "FILTER  = 'F275W   '           / a comment"]


def floats(values):
    return struct.pack(">%df" % len(values), *values)


@unittest.skipIf(make_bodies is None, "prerequisite missing: %s" % MISSING)
class ReadFits(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.addCleanup(self.dir.cleanup)

    def write(self, content, name="x.fits"):
        path = os.path.join(self.dir.name, name)
        with open(path, "wb") as f:
            f.write(content)
        return path

    def read(self, content):
        """read_fits of a file with this content; a reader that does not return is stopped, the test fails."""
        path = self.write(content)

        def stop(*_):
            raise AssertionError("read_fits did not return in 10 s")

        old = signal.signal(signal.SIGALRM, stop)
        signal.alarm(10)
        try:
            return make_bodies.read_fits(path), path
        finally:
            signal.alarm(0)
            signal.signal(signal.SIGALRM, old)

    def refused(self, content, *words):
        path = self.write(content)

        def stop(*_):
            raise AssertionError("read_fits did not return in 10 s")

        old = signal.signal(signal.SIGALRM, stop)
        signal.alarm(10)
        try:
            with self.assertRaises(ValueError) as ctx:
                make_bodies.read_fits(path)
        finally:
            signal.alarm(0)
            signal.signal(signal.SIGALRM, old)
        message = str(ctx.exception)
        self.assertIn(path, message, "the error names the file")
        for w in words:
            self.assertIn(w, message)

    def test_reads_an_image_and_its_header(self):
        values = [0.5 * i - 3 for i in range(5 * 3)]
        ((a, hdr), _) = self.read(header(image_cards(5, 3)) + floats(values) + b"\0" * 100)
        self.assertEqual(a.dtype, np.float32)
        self.assertEqual(a.shape, (3, 5))
        self.assertEqual(a.ravel().tolist(), values)
        self.assertEqual((hdr["NAXIS1"], hdr["NAXIS2"], hdr["FILTER"], hdr["BITPIX"]), ("5", "3", "F275W", "-32"))

    def test_a_header_of_several_blocks_and_a_keyword_that_starts_with_end(self):
        cards = image_cards(4, 2) + ["ENDOBS  = 'not the end'"] + ["COMMENT padding %d" % i for i in range(40)]
        ((a, hdr), _) = self.read(header(cards) + floats(list(range(8))))
        self.assertEqual(a.shape, (2, 4))
        self.assertEqual(hdr["ENDOBS"], "not the end")

    def test_a_header_without_end_that_the_file_ends_in_is_refused_not_waited_for(self):
        # the audit's truncated.fits: one block of cards and then nothing
        self.refused(header(image_cards(5, 3), end=False), "END")
        self.refused(b"", "END")
        self.refused(b"SIMPLE  =                    T", "END")

    def test_a_header_that_never_ends_is_read_only_so_far(self):
        endless = header(["COMMENT line %d" % i for i in range(36)], end=False) * (make_bodies.FITS_MAX_HEADER_BLOCKS + 10)
        self.refused(endless, "no END card", str(make_bodies.FITS_MAX_HEADER_BLOCKS))

    def test_data_that_is_cut_short_is_refused(self):
        self.refused(header(image_cards(5, 3)) + floats([1.0] * 14), "cut short", "56 bytes of the 60")
        self.refused(header(image_cards(5, 3)), "cut short")

    def test_sizes_that_are_not_read_are_refused_before_anything_is_allocated(self):
        for n1, n2 in [(10 ** 9, 10 ** 9), (65537, 2), (2, 65537), (0, 5), (-3, 5), (1 << 15, 1 << 14)]:
            self.refused(header(image_cards(n1, n2)), "pixels is not one that is read")

    def test_other_images_than_two_axes_of_32_bit_floats_are_refused(self):
        self.refused(header(image_cards(5, 3, bitpix=16)) + b"\0" * 30, "BITPIX 16")
        self.refused(header(image_cards(5, 3, bitpix=-64)) + b"\0" * 120, "BITPIX -64")
        self.refused(header(image_cards(5, 3, naxis=3)) + b"\0" * 60, "NAXIS 3")

    def test_a_header_without_a_usable_size_is_refused(self):
        self.refused(header(["SIMPLE  =                    T", "BITPIX  =                  -32", "NAXIS   =                    2", "NAXIS2  =                    3"]), "NAXIS1")
        self.refused(header(image_cards(5, 3)[:3] + ["NAXIS1  =               3600.5", "NAXIS2  =                    3"]), "NAXIS1")

    # the file is deleted once its JPEG XL set is proven (src/convert.rs): the set is what the game's data holds
    @unittest.skipUnless(
        jxlset is not None and (os.path.isfile(REAL) or (jxlset.present(REAL) and jxlset.tools_available())),
        "prerequisite missing: neither %s nor its JPEG XL set, or cjxl/djxl (make data)" % REAL)
    def test_a_real_opal_mosaic_is_read(self):
        a, hdr = make_bodies.read_fits(REAL)
        self.assertEqual((a.shape, str(a.dtype), hdr["FILTER"]), ((1800, 3600), "float32", "F275W"))
        self.assertTrue(np.isfinite(a).any())


@unittest.skipIf(make_bodies is None, "prerequisite missing: %s" % MISSING)
class MiniRf(unittest.TestCase):
    def test_the_strips_give_their_mean_power_and_the_gaps_and_the_missing_constant_take_the_nearest_strips(self):
        rows, cols = 64, 128
        # the missing constant of the label (-1.7976931E+308) is stored as the lowest 32 bit float, a finite number
        a = np.full((rows, cols), -3.4028227e38, "<f4")
        # two strips of known echo, a gap of 8 columns between them, one sample a little below zero (noise)
        a[:, 40:56] = 0.1
        a[:, 64:80] = 0.3
        a[10, 45] = -0.02
        # the dark edges of the first strip (the beam falls off there) are left out
        a[:, 40:42] = a[:, 54:56] = 0.01
        with tempfile.TemporaryDirectory() as d:
            path = os.path.join(d, "s1.img")
            a.tofile(path)
            m = make_bodies.minirf_radar(path, 32, 16)
        self.assertEqual(m.shape, (16, 32))
        self.assertTrue(np.isfinite(m).all() and (m >= 0).all() and m.max() < 1.0, "no missing constant leaks into a pixel")
        self.assertAlmostEqual(float(np.median(m[:, 11:13])), 0.1, places=3)
        self.assertTrue((m[:, 10] > 0.08).all(), "the pixel at the dark edge is not darkened by it: %s" % m[0, 10])
        self.assertAlmostEqual(float(np.median(m[:, 17:19])), 0.3, places=3)
        gap = m[:, 14:16]
        self.assertTrue(((gap > 0.08) & (gap < 0.32)).all(), "the gap between the strips takes their echo: %s" % gap[0])
        far = m[:, :8]
        self.assertTrue(((far > 0.08) & (far < 0.32)).all(), "the unseen ground far from the strips is filled too: %s" % far[0])


@unittest.skipIf(MISSING, "the converter's dependencies are missing: %s" % MISSING)
class FineCopies(unittest.TestCase):
    def read(self, d, name):
        from PIL import Image
        return np.asarray(Image.open(os.path.join(d, name)))

    def test_a_finer_copy_is_written_in_the_scale_of_its_map_and_named_by_it(self):
        with tempfile.TemporaryDirectory() as d:
            w = make_bodies.Writer(d)
            w.reflectance("moon", "vis", np.full((4, 8, 3), 0.5, np.float32), "map", True)
            w.kelvin("earth", "tday", np.full((4, 8), 255.0, np.float32), 180.0, 330.0, "map")
            fine = make_bodies.FineWriter(w)
            # a copy a little darker than the map: the scale of the map
            fine.reflectance("moon", "vis", np.full((16, 32, 3), 0.25, np.float32), "copy", True)
            fine.kelvin("earth", "tday", np.full((16, 32), 300.0, np.float32), 180.0, 330.0, "copy")
            e = w.meta["moon"]["vis"]
            self.assertEqual((e["file"], e["fine"], e["rmax"]), ("moon_vis.png", "moon_fine_vis.png", 0.51))
            v = self.read(d, "moon_fine_vis.png")
            self.assertEqual(v.shape, (16, 32, 3))
            # decoded as the game does it, with the rmax of the map
            self.assertAlmostEqual(float((v[0, 0, 0] / 255.0) ** 2.2 * e["rmax"]), 0.25, places=2)
            self.assertEqual(w.meta["earth"]["tday"]["fine"], "earth_fine_tday.png")
            self.assertEqual(int(self.read(d, "earth_fine_tday.png")[0, 0]), 204)
            with self.assertRaises(ValueError):
                fine.kelvin("earth", "tday", np.full((16, 32), 300.0, np.float32), 150.0, 330.0, "another scale")
            with self.assertRaises(ValueError):
                fine.reflectance("mars", "vis", np.ones((2, 4), np.float32), "no map", True)

    def test_a_copy_brighter_or_deeper_than_its_map_writes_the_map_again_in_its_wider_scale(self):
        with tempfile.TemporaryDirectory() as d:
            w = make_bodies.Writer(d)
            w.reflectance("moon", "nir", np.full((4, 8), 0.5, np.float32), "map", True)
            h = np.zeros((4, 8))
            h[0, 0], h[3, 7] = -100.0, 100.0
            w.relief("moon", h, "map")
            fine = make_bodies.FineWriter(w)
            # a bright spot the map averaged away
            refl = np.full((16, 32), 0.5, np.float32)
            refl[:4, :4] = 2.0
            fine.reflectance("moon", "nir", refl, "copy", True)
            e = w.meta["moon"]["nir"]
            self.assertEqual((e["fine"], e["rmax"]), ("moon_fine_nir.png", 2.04))
            self.assertAlmostEqual(float((self.read(d, "moon_nir.png")[0, 0] / 255.0) ** 2.2 * e["rmax"]), 0.5, places=2)
            self.assertEqual(int(self.read(d, "moon_fine_nir.png")[0, 0]), 253)
            # a deeper crater and a higher peak than the map has
            hf = np.zeros((16, 32))
            hf[5, 5], hf[9, 9] = -300.0, 250.0
            fine.relief("moon", hf, "copy")
            e = w.meta["moon"]["elev"]
            self.assertEqual((e["kmin"], e["kmax"], e["fine"]), (-300.0, 250.0, "moon_fine_elev.png"))
            for name, a in (("moon_elev.png", h), ("moon_fine_elev.png", hf)):
                import cv2
                v = cv2.imread(os.path.join(d, name), cv2.IMREAD_UNCHANGED).astype(np.float64)
                back = e["kmin"] + (e["kmax"] - e["kmin"]) * v / 65535.0
                self.assertTrue(np.abs(back - a).max() < 0.01, "%s reads back its heights" % name)

    def test_the_finer_picture_of_the_sun_is_in_the_scale_of_its_picture_or_widens_it(self):
        with tempfile.TemporaryDirectory() as d:
            w = make_bodies.Writer(d)
            w.pattern("sun", "vis", np.ones((8, 8), np.float32), "picture", True)
            fine = make_bodies.FineWriter(w)
            fine.pattern("sun", "vis", np.full((32, 32), 0.5, np.float32), "copy", True)
            e = w.meta["sun"]["vis"]
            self.assertEqual((e["file"], e["fine"], e["rmax"], e["mean"]), ("sun_vis.png", "sun_fine_vis.png", 1.02, 1.0))
            v = self.read(d, "sun_fine_vis.png")
            self.assertEqual(v.shape, (32, 32))
            self.assertAlmostEqual(float((v[0, 0] / 255.0) ** 2.2 * e["rmax"]), 0.5, places=2)
            # a copy with brighter spots than the picture: both in its wider scale
            pat = np.ones((32, 32), np.float32)
            pat[:8] = 3.0
            fine.pattern("sun", "vis", pat, "copy", True)
            e = w.meta["sun"]["vis"]
            self.assertEqual((e["rmax"], e["fine"]), (3.06, "sun_fine_vis.png"))
            self.assertAlmostEqual(float((self.read(d, "sun_vis.png")[0, 0] / 255.0) ** 2.2 * e["rmax"]), 1.0, delta=0.01)
            self.assertEqual(int(self.read(d, "sun_fine_vis.png")[0, 0]), 253)
            with self.assertRaises(ValueError):
                fine.pattern("sun", "uv", pat, "no picture", True)

    def test_a_copy_at_the_full_size_of_the_data_is_in_the_scale_of_its_map_and_says_how_fine_it_is_measured(self):
        with tempfile.TemporaryDirectory() as d:
            w = make_bodies.Writer(d)
            w.reflectance("earth", "vis", np.full((4, 8, 3), 0.5, np.float32), "map", True)
            w.reflectance("earth", "nir", np.full((4, 8), 0.5, np.float32), "map", True)
            native = make_bodies.NativeWriter(w)
            # a brighter spot is cut at the scale of the map, which stays as it was
            refl = np.full((20, 40, 3), 0.25, np.float32)
            refl[0, 0] = 2.0
            native.reflectance("earth", "vis", refl, "resampled", True, measured=32)
            e = w.meta["earth"]["vis"]
            self.assertEqual((e["file"], e["native"], e["native_measured"], e["native_note"], e["rmax"]), ("earth_vis.png", "earth_native_vis.png", 32, "resampled", 0.51))
            self.assertNotIn("fine", e)
            v = self.read(d, "earth_native_vis.png")
            self.assertEqual((v.shape, int(v[0, 0, 0])), ((20, 40, 3), 255))
            self.assertAlmostEqual(float((v[5, 5, 0] / 255.0) ** 2.2 * e["rmax"]), 0.25, places=2)
            self.assertEqual(int(self.read(d, "earth_vis.png")[0, 0, 0]), int(255 * (0.5 / 0.51) ** (1 / 2.2) + 0.5))
            # measured at every pixel: nothing to say
            native.reflectance("earth", "nir", np.full((20, 40), 0.25, np.float32), "measured", True)
            self.assertNotIn("native_measured", w.meta["earth"]["nir"])
            for bad in (lambda: native.relief("earth", np.zeros((4, 8)), "x"), lambda: native.kelvin("earth", "tday", None, 0, 1, "x"), lambda: native.reflectance("mars", "vis", refl, "x", True)):
                with self.assertRaises(ValueError):
                    bad()

    def test_native_radar_colour_and_heights_retain_individual_source_pixels(self):
        with tempfile.TemporaryDirectory() as d:
            w = make_bodies.Writer(d)
            native = make_bodies.NativeWriter(w)
            w.reflectance("titan", "radar", np.array([[0.01, 0.9]], np.float32), "radar", True)
            w.reflectance("pluto", "vis", np.array([[[0.01]*3, [0.9]*3]], np.float32), "vis", True)
            w.relief("pluto", np.array([[-10, 10]]), "heights")
            a = np.tile([60, 200, 200, 60, 200, 60], (257, 1)).astype(np.uint8)[..., None]
            for body, band in [("titan", "radar"), ("pluto", "vis")]:
                make_bodies.native_copy(native, body, band, a, None, signed=False)
                copy = self.read(d, w.meta[body][band]["native"])
                self.assertEqual(copy.shape[:2], a.shape[:2])
                pattern = np.roll(a, -3, axis=1) > 128
                expected = np.broadcast_to(pattern, copy.shape) if band == "vis" else pattern[..., 0]
                np.testing.assert_array_equal(copy > 128, expected)
            h = np.where(a > 128, 19, -14)
            make_bodies.native_copy(native, "pluto", "elev", h, None)
            height = self.read(d, w.meta["pluto"]["elev"]["native"])
            e = w.meta["pluto"]["elev"]
            self.assertEqual((e["native_min"], e["native_max"]), (-14, 19))
            np.testing.assert_allclose(height.astype(float) * 33 / 65535 - 14, h[..., 0], atol=0.001)

    def test_the_earth_has_its_copies_at_the_full_size_of_the_blue_marble_and_other_native_sources_are_registered(self):
        self.assertEqual(set(make_bodies.NATIVE), {n for n, tiers in make_bodies.OUTPUTS.items() if tiers["native"]})
        made = []
        old = make_bodies.make_earth
        make_bodies.make_earth = lambda D, w, **kw: made.append(kw)
        try:
            make_bodies.NATIVE["earth"]("D", None)
        finally:
            make_bodies.make_earth = old
        self.assertEqual(made, [{"W": 21600, "fine": True, "native": True}])

    def test_the_finer_copies_cover_the_bodies_whose_discs_outgrow_their_maps_and_a_small_body_takes_its_size(self):
        for name in ("sun", "io", "europa", "ganymede", "callisto", "titan", "ceres", "vesta", "tethys", "dione", "rhea", "iapetus"):
            self.assertIn(name, make_bodies.FINE)
        made = []

        def small_body(D, w, name, path, size, *a, **kw):
            made.append(("map", name, size, kw["k"]))

        def make_relief(D, w, name, rel, size, note, **kw):
            made.append(("relief", name, size))
        old = (make_bodies.small_body, make_bodies.make_relief)
        make_bodies.small_body, make_bodies.make_relief = small_body, make_relief
        try:
            make_bodies.MAKERS["vesta"]("D", None)
            make_bodies.FINE["vesta"]("D", None)
            make_bodies.FINE["rhea"]("D", None)
        finally:
            make_bodies.small_body, make_bodies.make_relief = old
        # the unseen ground of a finer copy is filled over as many more pixels as it is finer
        self.assertEqual(made, [("map", "vesta", (2048, 1024), 1.0), ("relief", "vesta", (2048, 1024)), ("map", "vesta", (10240, 5120), 5.0),
                                ("relief", "vesta", (10240, 5120)), ("map", "rhea", (2048, 1024), 2.0)])

    def test_unseen_ground_is_filled_over_as_many_more_pixels_as_a_copy_is_finer(self):
        def strip(n):
            a = np.zeros((n, 2 * n), np.float32)
            ok = np.zeros_like(a, bool)
            ok[:, : n // 2] = True
            a[:, : n // 2] = np.where((np.arange(n) // (n // 8)) % 2 == 0, 1.0, 0.0)[:, None]
            return a, ok
        (a, ok), (b, okb) = strip(64), strip(128)
        coarse = make_bodies.fill_unseen(a, ok)
        fine = make_bodies.fill_unseen(b, okb, reach=24.0, sigma=8.0)
        # the same ground at the same place: the copy is the map at twice its pixels
        self.assertTrue(np.abs(fine[::2, ::2] - coarse).max() < 0.06, np.abs(fine[::2, ::2] - coarse).max())


@unittest.skipIf(MISSING, "the converter's dependencies are missing: %s" % MISSING)
class GdalCheck(unittest.TestCase):
    """The pictures still in their downloaded form are read with GDAL's tools: without them the converter says so and how to
    get them before it makes anything; the pictures stored as JPEG XL sets need no GDAL."""

    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.addCleanup(self.dir.cleanup)
        self.path = os.environ.get("PATH", "")
        self.addCleanup(os.environ.__setitem__, "PATH", self.path)

    def put(self, rel):
        path = os.path.join(self.dir.name, rel)
        os.makedirs(os.path.dirname(path), exist_ok=True)
        open(path, "wb").close()

    def test_without_gdal_a_downloaded_raster_stops_the_converter_with_what_to_install(self):
        self.put("bodies/venus/akatsuki_lir_x.nc")
        self.put("bodies/mars/x.jxl/index.json")
        os.environ["PATH"] = self.dir.name  # no gdal_translate, no gdalinfo
        problem = make_bodies.gdal_problem(self.dir.name, ["venus", "mars"])
        self.assertIn("gdal_translate and gdalinfo not found", problem)
        self.assertIn("bodies/venus/akatsuki_lir_x.nc", problem)
        self.assertIn("apt install gdal-bin", problem)
        self.assertIsNone(make_bodies.gdal_problem(self.dir.name, ["mars"]), "a JPEG XL set needs no GDAL")
        self.assertIsNone(make_bodies.gdal_problem(self.dir.name, ["jupiter"]), "nor a body without pictures")

    def test_a_gdal_without_netcdf_is_named_for_the_netcdf_files(self):
        self.put("bodies/venus/akatsuki_lir_x.nc")
        bin_dir = os.path.join(self.dir.name, "bin")
        os.makedirs(bin_dir)
        for tool, out in (("gdal_translate", ""), ("gdalinfo", "GTiff -raster- (rw+vs): GeoTIFF")):
            with open(os.path.join(bin_dir, tool), "w") as f:
                f.write("#!/bin/sh\necho '%s'\n" % out)
            os.chmod(os.path.join(bin_dir, tool), 0o755)
        os.environ["PATH"] = bin_dir
        self.assertIn("no NetCDF driver", make_bodies.gdal_problem(self.dir.name, ["venus"]))


def make_rock(D, w):
    w.reflectance("rock", "vis", np.full((4, 8, 3), 0.3, np.float32), "rock", True)
    w.reflectance("rock", "nir", np.full((4, 8), 0.4, np.float32), "rock", False)


def make_rock_fine(D, w):
    w.reflectance("rock", "vis", np.full((8, 16, 3), 0.3, np.float32), "rock", True)


def make_rock_native(D, w):
    w.reflectance("rock", "vis", np.full((16, 32, 3), 0.3, np.float32), "rock", True, measured=16)


def make_ice(D, w):
    if os.path.exists(os.path.join(D, "no-ice")):
        raise IOError("the picture of ice is not there")
    w.reflectance("ice", "vis", np.full((4, 8), 0.9, np.float32), "ice", True)


def make_ice_again(D, w):
    w.reflectance("ice", "vis", np.full((4, 8), 0.8, np.float32), "ice, another way", True)


@unittest.skipIf(make_bodies is None, "prerequisite missing: %s" % MISSING)
class Repair(unittest.TestCase):
    """bodies.json says which bodies have all their maps, and by what recipe they were made; --repair (what `make data` runs)
    makes only the bodies whose maps are missing, incomplete or out of date."""

    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.addCleanup(self.dir.cleanup)
        self.out = os.path.join(self.dir.name, "bodies", "maps")
        self.made = []
        saved = {k: getattr(make_bodies, k) for k in ("BODIES", "MAKERS", "FINE", "NATIVE", "BUILD", "WORK")}
        saved_convert, saved_argv = make_bodies.jxlset.convert_data, sys.argv
        self.addCleanup(lambda: [setattr(make_bodies, k, v) for k, v in saved.items()])
        self.addCleanup(setattr, make_bodies.jxlset, "convert_data", saved_convert)
        self.addCleanup(setattr, sys, "argv", saved_argv)
        make_bodies.jxlset.convert_data = lambda data, *patterns: None
        make_bodies.BODIES = ["rock", "ice"]
        make_bodies.MAKERS = {"rock": self.logged(make_rock), "ice": self.logged(make_ice)}
        make_bodies.FINE = {"rock": make_rock_fine}
        make_bodies.NATIVE = {}

    def logged(self, maker):
        def log(D, w):
            self.made.append(maker.__name__)
            maker(D, w)
        log.__wrapped__ = maker  # inspect.getsource reads the maker itself
        return log

    def run_main(self, *args):
        self.made.clear()
        sys.argv = ["make_bodies.py", "--data", self.dir.name, *args]
        make_bodies.main()
        return self.made

    def meta(self):
        with open(os.path.join(self.out, "bodies.json")) as f:
            return json.load(f)

    def test_repair_tracks_inputs_and_requires_every_tier_even_when_the_file_remains(self):
        make_bodies.NATIVE = {"rock": make_rock_native}
        self.addCleanup(make_bodies.OUTPUTS.pop, "rock")
        make_bodies.OUTPUTS["rock"] = {"file": ["vis", "nir"], "fine": ["vis"], "native": ["vis"]}
        self.run_main()
        for tier in ["fine", "native"]:
            meta = self.meta()
            del meta["bodies"]["rock"]["vis"][tier]
            with open(os.path.join(self.out, "bodies.json"), "w") as f:
                json.dump(meta, f)
            self.assertEqual(self.run_main("--repair"), ["make_rock"])
        folder = os.path.join(self.dir.name, "bodies", "rock")
        os.makedirs(folder)
        for data in [b"new", b"changed"]:
            with open(os.path.join(folder, "dem.png"), "wb") as f:
                f.write(data)
            self.assertEqual(make_bodies.stale(self.out), ["rock"])
            self.assertEqual(self.run_main("--repair"), ["make_rock"])
            self.assertEqual(self.run_main("--repair"), [])

    def test_a_body_that_fails_leaves_the_bodies_before_it_and_the_repair_makes_only_the_rest(self):
        open(os.path.join(self.dir.name, "no-ice"), "w").close()
        with self.assertRaises(IOError):
            self.run_main()
        # bodies.json was written after the first body: it does not stand for the second
        self.assertEqual(sorted(self.meta()["bodies"]), ["rock"])
        self.assertEqual(make_bodies.stale(self.out), ["ice"])
        os.remove(os.path.join(self.dir.name, "no-ice"))
        self.assertEqual(self.run_main("--repair"), ["make_ice"])
        self.assertEqual(make_bodies.stale(self.out), [])
        self.assertEqual(self.run_main("--repair"), [])
        self.assertEqual(self.meta()["bodies"]["rock"]["vis"]["fine"], "rock_fine_vis.png")

    def test_an_older_conversion_without_stamps_or_without_the_finer_copies_is_made_again(self):
        self.assertEqual(self.run_main("--no-fine"), ["make_rock", "make_ice"])
        self.assertEqual(make_bodies.stale(self.out, fine=False), [])
        self.assertEqual(make_bodies.stale(self.out), ["rock"], "the finer copies are wanted now")
        self.assertEqual(self.run_main("--repair"), ["make_rock"])
        self.assertEqual(self.meta()["bodies"]["rock"]["vis"]["fine"], "rock_fine_vis.png")
        # the bodies.json of the converter before the stamps: every body
        meta = self.meta()
        del meta["built"]
        with open(os.path.join(self.out, "bodies.json"), "w") as f:
            json.dump(meta, f)
        self.assertEqual(make_bodies.stale(self.out), ["rock", "ice"])
        self.assertEqual(self.run_main("--repair"), ["make_rock", "make_ice"])
        self.assertEqual(make_bodies.stale(self.out), [])

    def test_a_copy_at_the_full_size_of_the_data_is_made_with_the_finer_copies_and_one_that_is_not_there_is_made_again(self):
        make_bodies.NATIVE = {"rock": make_rock_native}
        self.assertEqual(self.run_main("--no-native"), ["make_rock", "make_ice"])
        self.assertEqual(make_bodies.stale(self.out, native=False), [])
        self.assertEqual(make_bodies.stale(self.out), ["rock"], "the copy at the full size is wanted now")
        self.assertEqual(self.run_main("--repair", "--no-native"), [])
        self.assertEqual(self.run_main("--repair"), ["make_rock"])
        self.assertEqual(self.meta()["bodies"]["rock"]["vis"]["native"], "rock_native_vis.png")
        self.assertEqual(self.meta()["built"]["rock"]["native"], True)
        self.assertEqual(make_bodies.stale(self.out), [])
        os.remove(os.path.join(self.out, "rock_native_vis.png"))
        self.assertEqual(make_bodies.stale(self.out), ["rock"])
        self.assertEqual(self.run_main("--repair"), ["make_rock"])
        self.assertEqual(make_bodies.stale(self.out), [])
        # a new maker of the copies makes them again
        make_bodies.NATIVE = {"rock": lambda D, w: make_rock_native(D, w)}
        self.assertEqual(make_bodies.stale(self.out), ["rock"])

    def test_a_map_or_a_finer_copy_that_is_gone_has_its_body_made_again(self):
        self.run_main()
        os.remove(os.path.join(self.out, "rock_fine_vis.png"))
        self.assertEqual(make_bodies.stale(self.out), ["rock"])
        self.assertEqual(self.run_main("--repair"), ["make_rock"])
        os.remove(os.path.join(self.out, "ice_vis.png"))
        open(os.path.join(self.out, "rock_nir.png"), "w").close()
        self.assertEqual(make_bodies.stale(self.out), ["rock", "ice"], "an empty file is not a map")
        self.run_main("--repair")
        self.assertEqual(make_bodies.stale(self.out), [])

    def test_a_new_maker_or_build_makes_its_bodies_again(self):
        self.run_main()
        make_bodies.MAKERS["ice"] = self.logged(make_ice_again)
        self.assertEqual(make_bodies.stale(self.out), ["ice"])
        self.assertEqual(self.run_main("--repair"), ["make_ice_again"])
        make_bodies.BUILD += 1
        self.assertEqual(make_bodies.stale(self.out), ["rock", "ice"])

    def test_an_empty_or_unreadable_bodies_json_or_entries_of_another_shape_are_made_again(self):
        self.run_main()
        good = self.meta()
        os.makedirs(self.out, exist_ok=True)
        broken = ["", "{\"bodies\": ", "[]", json.dumps({"bodies": []}), json.dumps(dict(good, built=[])),
                  json.dumps(dict(good, bodies=dict(good["bodies"], ice={}))),
                  json.dumps(dict(good, bodies=dict(good["bodies"], ice={"vis": "ice_vis.png"}))),
                  json.dumps(dict(good, bodies=dict(good["bodies"], ice={"vis": {"file": "../maps/ice_vis.png"}}))),
                  json.dumps(dict(good, built=dict(good["built"], ice={"recipe": good["built"]["ice"]["recipe"]})))]
        for text in broken:
            with open(os.path.join(self.out, "bodies.json"), "w") as f:
                f.write(text)
            todo = make_bodies.stale(self.out)
            self.assertIn("ice", todo, text)
            self.run_main("--repair")
            self.assertEqual(make_bodies.stale(self.out), [], text)
            self.assertEqual(self.meta()["bodies"]["ice"]["vis"]["file"], "ice_vis.png")


if __name__ == "__main__":
    unittest.main()
