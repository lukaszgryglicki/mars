#!/usr/bin/env python3
"""Tests of the FITS reader of tools/make_bodies.py.

    python3 -m unittest discover -s tools -p 'test_*.py' -v

The converter needs cv2, numpy, Pillow and SciPy (optional for the game itself); without them these tests are skipped.
"""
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


if __name__ == "__main__":
    unittest.main()
