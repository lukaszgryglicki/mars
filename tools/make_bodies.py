#!/usr/bin/env python3
"""Make the maps of the Sun, the planets and their larger moons that the game draws at the highest zoom of its cameras.

usage: tools/make_bodies.py [--data DIR] [--no-fine] [--no-native] [--repair] [body ...] (bodies: sun mercury venus earth moon phobos deimos jupiter io europa
                                                          ganymede callisto saturn titan uranus neptune ceres vesta pluto charon
                                                          mimas enceladus tethys dione rhea iapetus phoebe ariel umbriel titania
                                                          oberon miranda triton; default all)

It reads what `tools/fetch_data.py bodies` put in DIR/bodies and writes DIR/bodies/maps/<body>_<band>.png and
DIR/bodies/maps/bodies.json, which src/bodies.rs reads. Every map is 8 bit, the longitude grows to the right from -180 to
180 degrees east and the north is up. The bands are the ones the cameras have: vis (RGB), nir, uv, and for the Earth the
brightness temperature by day and by night (tday, tnight). A reflectance map holds `rmax * (v / 255) ** 2.2` where v is the pixel
(gamma 2.2 keeps the dark part fine); the Sun's maps are a pattern with a mean of 1.

Some bodies also get finer copies of their maps (<body>_fine_<band>.png, named as "fine" in bodies.json, in
the scale of the map; FINE says how fine), which the game reads only when a disc is larger than its map (--no-fine: none).
Maps with still finer data get a copy at the original resolution (<body>_native_<band>.png, "native"
in bodies.json; NATIVE), which the game reads a tile at a time for a disc larger than the finer copy (--no-native: none).
bodies.json stamps each body whose maps are all made ("built": the recipe they were made by); --repair (what `make data` runs)
makes only the bodies whose maps are missing, incomplete or out of date, from the pictures in DIR/bodies.

Besides, where the data are downloaded: the radar band (radar: Magellan's mosaic of Venus, Cassini's SAR of Titan, LRO Mini-RF's
mosaic of the Moon, and for the Earth one derived from its relief; no radar has mapped the giant planets, which give no echo), the relief (elev: a 16 bit map of heights in metres between kmin and kmax, stored lossless;
Venus Magellan GTDR, Earth ETOPO 2022, Moon LOLA, Mercury MESSENGER, Phobos HRSC, Ceres and Vesta Dawn, Pluto and Charon New
Horizons, Enceladus Cassini) and the temperature of Venus' cloud tops (tday, tnight: Akatsuki LIR).

What is measured and what is derived (the README says it too):
  Sun      vis SDO/HMI continuum, uv SDO/AIA 1700 A                                  nir from the HMI continuum
  Mercury  vis / nir / uv from the bands (433, 749, 996 nm) of the MESSENGER MDIS colour mosaic (desaturated: the mosaic is enhanced)
  Venus    uv Akatsuki UVI 365 nm (several views of 2016, the light of each taken off and joined); without them Pioneer Venus Orbiter
           (one face, mirrored about the limb; the zonal mean where it is seen too obliquely); vis, nir: the same pattern, faint
  Earth    vis Suomi NPP VIIRS true colour of 2021-06-21 (NASA GIBS) and the Blue Marble where it is dark; nir VIIRS 0.865 um;
           uv derived (clouds and ice are bright, the rest is dark air); thermal VIIRS band I5 (11.45 um) by day and by night
  Moon     vis LROC WAC colour; nir the 643 nm band of it times the smooth LOLA 1064 nm albedo (sparse: ground tracks only); uv derived from the blue
           radar LRO Mini-RF S-band S1 (the strips cover two thirds; the narrow gaps between them take the nearest strips)
  Phobos, Deimos  vis the Viking mosaic (Phobos) and the Viking based map of NASA 3D resources (Deimos); nir, uv derived
  Jupiter, Saturn, Uranus, Neptune  HST WFC3/UVIS (OPAL, Simon et al.) in I/F: vis from three filters, nir from the red and the
           methane filters, uv from the 343 nm filter (Uranus and Neptune: derived from the blue filter)
  Io, Europa, Ganymede, Callisto  vis Voyager / Galileo mosaics (USGS); nir, uv derived from them
  Titan    nir the Cassini ISS 938 nm map (the surface that shows through the haze); vis, uv the haze
  Ceres, Vesta (Dawn), Pluto, Charon (New Horizons), Mimas, Enceladus, Tethys, Dione, Rhea, Iapetus, Phoebe (Cassini, Voyager),
           Ariel, Umbriel, Titania, Oberon, Miranda (Voyager 2, grey) and Triton (Voyager 2, colour)  vis the global mosaics, grey ones
           tinted to the body's colour, scaled to its geometric albedo; what was never seen takes the nearest seen ground; nir, uv derived
"""
import argparse
import hashlib
import inspect
import json
import os
import shutil
import subprocess
import sys
import tempfile
import xml.etree.ElementTree as ET

import cv2
import numpy as np
from PIL import Image
from scipy import ndimage
from scipy.spatial import cKDTree

import jxlset

Image.MAX_IMAGE_PIXELS = None
ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
DATA = os.path.abspath(os.environ.get("MARS_DATA") or os.path.join(ROOT, "data"))
# where a picture that only exists as a JPEG XL set is made again as a file while it is read (the system's /tmp may be small)
WORK = os.path.join(DATA, "_work")
GAMMA = 2.2
LUM = np.array([0.2126, 0.7152, 0.0722], np.float32)
BODIES = ["sun", "mercury", "venus", "earth", "moon", "phobos", "deimos", "jupiter", "io", "europa", "ganymede", "callisto",
          "saturn", "titan", "uranus", "neptune", "ceres", "vesta", "pluto", "charon", "mimas", "enceladus", "tethys", "dione",
          "rhea", "iapetus", "phoebe", "ariel", "umbriel", "titania", "oberon", "miranda", "triton"]


# ---------------------------------------------------------------------------------------------
# reading and resampling


def lin(v8):
    """A display (gamma 2.2) picture of bytes as linear 0..1."""
    return (np.asarray(v8, np.float32) / 255.0) ** GAMMA


def lum(rgb):
    return rgb @ LUM


def resize(a, w, h):
    a = np.ascontiguousarray(a, np.float32)
    shrink = a.shape[1] > w
    r = cv2.resize(a, (w, h), interpolation=cv2.INTER_AREA if shrink else cv2.INTER_LINEAR)
    return r if r.ndim == a.ndim else r[..., None]


def load_picture(path, w=None, h=None):
    """A JPEG or PNG as float RGB 0..255; a JPEG is decoded at a reduced size when it is much larger than needed. A picture that
    was stored as a JPEG XL set (src/convert.rs) is read from the set: a JPEG is made again from it, byte for byte."""
    if os.path.isfile(path) or os.path.splitext(path)[1].lower() in (".jpg", ".jpeg"):
        with jxlset.as_file(path, WORK) as real:
            im = Image.open(real)
            if w and im.format == "JPEG":
                im.draft("RGB", (w, h))
            a = np.asarray(im.convert("RGB"), np.float32)
    else:
        a = jxlset.read_array(path)[0].astype(np.float32)
        a = np.repeat(a[..., :1], 3, axis=2) if a.shape[2] < 3 else a[..., :3]
    return resize(a, w, h) if w and a.shape[1] != w else a


def set_small(path, w, h, bands):
    """gdal_small for a raster that was stored as a JPEG XL set: the same area average, the pixels without data left out."""
    a, idx = jxlset.read_array(path)
    nodata = idx.get("nodata")
    out, mask = [], None
    for b in bands:
        band = a[..., b - 1]
        ok = np.isfinite(band) if nodata is None else (np.isfinite(band) & (band != nodata))
        num = cv2.resize(np.where(ok, band, 0).astype(np.float32, copy=False), (w, h), interpolation=cv2.INTER_AREA)
        den = cv2.resize(ok.astype(np.float32), (w, h), interpolation=cv2.INTER_AREA)
        got = den > 0
        out.append(np.where(got, num / np.where(got, den, 1), nodata or 0).astype(np.float32))
        mask = got if mask is None else (mask & got)
    return np.stack(out), mask


def gdal_small(path, w, h, bands=(1,), float_data=False):
    """A raster of any size as float arrays (bands, h, w), area averaged by GDAL (NoData of the file left out), and the
    mask of the pixels that have data in all bands."""
    if not os.path.isfile(path):
        return set_small(path, w, h, bands)
    out = []
    mask = None
    for b in bands:
        # a whole map of floats is about a gigabyte: in the data folder, not the system's /tmp
        os.makedirs(WORK, exist_ok=True)
        tmp = tempfile.NamedTemporaryFile(suffix=".tif", delete=False, dir=WORK)
        tmp.close()
        cmd = ["gdal_translate", "-q", "-r", "average", "-outsize", str(w), str(h), "-b", str(b), "-ot", "Float32", "-of", "GTiff", path, tmp.name]
        subprocess.run(cmd, check=True)
        a = np.asarray(Image.open(tmp.name), np.float32)
        os.unlink(tmp.name)
        info = subprocess.run(["gdalinfo", path], capture_output=True, text=True).stdout
        nodata = None
        for line in info.splitlines():
            if "NoData Value" in line:
                nodata = float(line.split("=")[1])
                break
        ok = np.isfinite(a) if nodata is None else (np.isfinite(a) & (a != nodata))
        mask = ok if mask is None else (mask & ok)
        out.append(a)
    return np.stack(out), mask


FITS_BLOCK = 2880
# the files this tool reads have a header of one block and an image of a few thousand pixels a side
FITS_MAX_HEADER_BLOCKS = 64
FITS_MAX_SIDE = 1 << 16
FITS_MAX_PIXELS = 1 << 28


def read_fits(path):
    """The image of a FITS file written by IDL (BITPIX -32), and its header (`read_fits_file`). A file that was stored as a JPEG XL
    set (src/convert.rs) is made again from the set, byte for byte, and read."""
    with jxlset.as_file(path, WORK) as real:
        return read_fits_file(real)


def read_fits_file(path):
    """The image of a FITS file written by IDL (BITPIX -32), and its header.

    A file that is cut short, has no END card, is not an image of that kind, or claims more pixels than this tool reads is
    refused at once with a ValueError that names it."""
    hdr = {}
    with open(path, "rb") as f:
        done = False
        for _ in range(FITS_MAX_HEADER_BLOCKS):
            block = f.read(FITS_BLOCK)
            if len(block) < FITS_BLOCK:
                raise ValueError("%s: the FITS file ends before the END card of its header" % path)
            for i in range(0, FITS_BLOCK, 80):
                card = block[i:i + 80].decode("ascii", "replace")
                if card[:8].rstrip() == "END":
                    done = True
                    break
                if "=" in card[:10]:
                    k, v = card.split("=", 1)
                    hdr[k.strip()] = v.split("/")[0].strip().strip("'").strip()
            if done:
                break
        if not done:
            raise ValueError("%s: no END card in the first %d blocks of the FITS header" % (path, FITS_MAX_HEADER_BLOCKS))
        try:
            bitpix, naxis, n1, n2 = (int(hdr[k]) for k in ("BITPIX", "NAXIS", "NAXIS1", "NAXIS2"))
        except (KeyError, ValueError) as e:
            raise ValueError("%s: the FITS header has no usable BITPIX, NAXIS, NAXIS1 and NAXIS2 (%s)" % (path, e)) from None
        if bitpix != -32 or naxis != 2:
            raise ValueError("%s: only images of two axes of 32 bit floats are read (BITPIX %d, NAXIS %d)" % (path, bitpix, naxis))
        if not (0 < n1 <= FITS_MAX_SIDE and 0 < n2 <= FITS_MAX_SIDE and n1 * n2 <= FITS_MAX_PIXELS):
            raise ValueError("%s: a FITS image of %d x %d pixels is not one that is read" % (path, n1, n2))
        data = f.read(n1 * n2 * 4)
        if len(data) != n1 * n2 * 4:
            raise ValueError("%s: the FITS data is cut short, %d bytes of the %d that %d x %d pixels need" % (path, len(data), n1 * n2 * 4, n1, n2))
        a = np.frombuffer(data, dtype=">f4").reshape(n2, n1).astype(np.float32)
    return a, hdr


def fill_nearest(a, ok, blur=6.0):
    """Fills what has no data with the nearest data, smoothed so that no streaks are left."""
    if ok.all():
        return a
    idx = ndimage.distance_transform_edt(~ok, return_distances=False, return_indices=True)
    filled = a[tuple(idx)] if a.ndim == 2 else a[idx[0], idx[1]]
    modes = ["nearest", "wrap"] + ["nearest"] * (a.ndim - 2)
    sm = ndimage.gaussian_filter(filled, sigma=(blur, blur) + (0,) * (a.ndim - 2), mode=modes)
    out = a.copy()
    m = ~ok
    out[m] = sm[m]
    return out


def roll_to_signed(a):
    """A map of 0..360 east (left to right) as -180..180."""
    return np.roll(a, -(a.shape[1] // 2), axis=1)


# ---------------------------------------------------------------------------------------------
# writing


def reflectance_scale(refl):
    """The rmax of a reflectance map: a little above the brightest thousandth of it."""
    peak = float(np.percentile(refl.max(axis=-1) if refl.ndim == 3 else refl, 99.9))
    return float("%.3g" % (float(max(peak, 1e-3)) * 1.02))


class Writer:
    def __init__(self, out_dir):
        self.out = out_dir
        os.makedirs(out_dir, exist_ok=True)
        self.meta = {}
        # what each map was made of, so that a finer copy brighter or deeper than it can have the map written again in its scale
        self.made = {}

    def reflectance(self, body, band, refl, note, real, k=None, rmax=None):
        """Stores a reflectance map (gray or RGB, float, linear) as an 8 bit gamma picture (`rmax`: the scale, else its own)."""
        refl = np.maximum(np.asarray(refl, np.float32), 0.0)
        self.made[(body, band)] = (refl, note, real, k)
        rmax = reflectance_scale(refl) if rmax is None else rmax
        v = np.clip(refl / rmax, 0, 1) ** (1.0 / GAMMA)
        v8 = (v * 255.0 + 0.5).astype(np.uint8)
        name = "%s_%s.png" % (body, band)
        Image.fromarray(v8, "RGB" if refl.ndim == 3 else "L").save(os.path.join(self.out, name), compress_level=1)
        mean = [float(x) for x in (refl.reshape(-1, 3).mean(axis=0) if refl.ndim == 3 else [refl.mean()])]
        entry = {"file": name, "rmax": rmax, "mean": mean if refl.ndim == 3 else mean[0], "real": real, "note": note}
        if k is not None:
            entry["k"] = k
        self.meta.setdefault(body, {})[band] = entry
        print("  %-8s %-3s %5dx%-5d rmax %-6.3g mean %s %s" % (body, band, refl.shape[1], refl.shape[0], rmax, np.round(mean, 3).tolist(), "real" if real else "derived"))

    def kelvin(self, body, band, k, kmin, kmax, note):
        self.made[(body, band)] = (k, note, True, None)
        v = np.clip((k - kmin) / (kmax - kmin), 0, 1)
        name = "%s_%s.png" % (body, band)
        Image.fromarray((v * 255.0 + 0.5).astype(np.uint8), "L").save(os.path.join(self.out, name), compress_level=1)
        self.meta.setdefault(body, {})[band] = {"file": name, "kmin": kmin, "kmax": kmax, "mean": float(k.mean()), "real": True, "note": note}
        print("  %-8s %-3s %5dx%-5d %g..%g K, mean %.1f K" % (body, band, k.shape[1], k.shape[0], kmin, kmax, k.mean()))

    def pattern(self, body, band, pat, note, real, rmax=None):
        """A map of a pattern with a mean of 1 (the Sun); `rmax`: the scale, else its own."""
        pat = np.maximum(np.asarray(pat, np.float32), 0.0)
        self.made[(body, band)] = (pat, note, real, None)
        rmax = pattern_scale(pat) if rmax is None else rmax
        v = np.clip(pat / rmax, 0, 1) ** (1.0 / GAMMA)
        name = "%s_%s.png" % (body, band)
        Image.fromarray((v * 255.0 + 0.5).astype(np.uint8), "L").save(os.path.join(self.out, name), compress_level=1)
        self.meta.setdefault(body, {})[band] = {"file": name, "rmax": rmax, "mean": 1.0, "real": real, "note": note}
        print("  %-8s %-3s %5dx%-5d rmax %-6.3g (pattern, mean 1) %s" % (body, band, pat.shape[1], pat.shape[0], rmax, "real" if real else "derived"))

    def relief(self, body, h, note, real=True, span=None):
        """Stores a relief map (heights in m, float) as a 16 bit grey PNG that spans its lowest to its highest point (or `span`):
        kmin + (kmax - kmin) * v / 65535 is the height of a pixel v (stored lossless)."""
        h = np.asarray(h, np.float64)
        self.made[(body, "elev")] = (h, note, real, None)
        kmin, kmax = relief_span(h) if span is None else span
        v = np.round((h - kmin) / (kmax - kmin) * 65535.0).astype(np.uint16)
        name = "%s_elev.png" % body
        if not cv2.imwrite(os.path.join(self.out, name), v):
            raise IOError("cannot write %s" % name)
        self.meta.setdefault(body, {})["elev"] = {"file": name, "kmin": kmin, "kmax": kmax, "mean": float(h.mean()), "real": real, "note": note}
        print("  %-8s %-5s %5dx%-5d %.0f..%.0f m %s" % (body, "elev", h.shape[1], h.shape[0], kmin, kmax, "real" if real else "derived"))

    def save_meta(self, built=None):
        """Writes bodies.json with the maps made so far over those it had; `built`: the bodies whose maps are all made now, with
        their stamps (see `stamp`). An unreadable bodies.json is written anew."""
        path = os.path.join(self.out, "bodies.json")
        old = read_meta(self.out)
        bodies = old.get("bodies") if isinstance(old.get("bodies"), dict) else {}
        stamps = old.get("built") if isinstance(old.get("built"), dict) else {}
        bodies.update(self.meta)
        stamps.update(built or {})
        tmp = path + ".tmp"
        with open(tmp, "w") as f:
            json.dump({"version": 1, "gamma": GAMMA, "bodies": bodies, "built": stamps}, f, indent=1, sort_keys=True)
        os.replace(tmp, path)
        print("wrote", path)


def pattern_scale(pat):
    return float("%.3g" % (float(np.percentile(pat, 99.95)) * 1.02))


def relief_span(h):
    kmin, kmax = float(np.floor(h.min())), float(np.ceil(h.max()))
    return kmin, max(kmax, kmin + 1.0)


class FineWriter:
    """Writes the finer copies of the maps that `base` (a Writer) wrote: <body>_fine_<band>.png, in the scale of the map, which
    bodies.json names as its "fine" (src/bodies.rs reads a copy only for a disc that the map is too coarse for, and decodes it
    with the scale of the map). A copy brighter (or a relief higher or deeper) than its map has the map written again in its own
    wider scale first, so that neither is cut off."""

    def __init__(self, base):
        self.base = base
        self.out = base.out

    def entry(self, body, band):
        e = self.base.meta.get(body, {}).get(band)
        if e is None or (body, band) not in self.base.made:
            raise ValueError("a finer copy of the %s map of %s, which was not made" % (band, body))
        return e

    def reflectance(self, body, band, refl, note, real, k=None):
        e = self.entry(body, band)
        refl = np.maximum(np.asarray(refl, np.float32), 0.0)
        rmax = reflectance_scale(refl)
        if rmax > e["rmax"]:
            made, bnote, breal, bk = self.base.made[(body, band)]
            self.base.reflectance(body, band, made, bnote, breal, bk, rmax=rmax)
            e = self.entry(body, band)
        v = np.clip(refl / e["rmax"], 0, 1) ** (1.0 / GAMMA)
        self.save(body, band, (v * 255.0 + 0.5).astype(np.uint8), refl.shape)

    def pattern(self, body, band, pat, note, real):
        e = self.entry(body, band)
        pat = np.maximum(np.asarray(pat, np.float32), 0.0)
        rmax = pattern_scale(pat)
        if rmax > e["rmax"]:
            made, bnote, breal, _ = self.base.made[(body, band)]
            self.base.pattern(body, band, made, bnote, breal, rmax=rmax)
            e = self.entry(body, band)
        v = np.clip(pat / e["rmax"], 0, 1) ** (1.0 / GAMMA)
        self.save(body, band, (v * 255.0 + 0.5).astype(np.uint8), pat.shape)

    def kelvin(self, body, band, k, kmin, kmax, note):
        e = self.entry(body, band)
        if (e["kmin"], e["kmax"]) != (kmin, kmax):
            raise ValueError("the finer copy of the %s map of %s has another scale" % (band, body))
        self.save(body, band, (np.clip((k - kmin) / (kmax - kmin), 0, 1) * 255.0 + 0.5).astype(np.uint8), k.shape)

    def relief(self, body, h, note, real=True):
        e = self.entry(body, "elev")
        h = np.asarray(h, np.float64)
        lo, hi = relief_span(h)
        if lo < e["kmin"] or hi > e["kmax"]:
            made, bnote, breal, _ = self.base.made[(body, "elev")]
            self.base.relief(body, made, bnote, breal, span=(min(lo, e["kmin"]), max(hi, e["kmax"])))
            e = self.entry(body, "elev")
        kmin, kmax = e["kmin"], e["kmax"]
        v = np.round(np.clip((h - kmin) / (kmax - kmin), 0, 1) * 65535.0).astype(np.uint16)
        name = "%s_fine_elev.png" % body
        if not cv2.imwrite(os.path.join(self.out, name), v):
            raise IOError("cannot write %s" % name)
        e["fine"] = name
        print("  %-8s %-5s %5dx%-5d fine copy" % (body, "elev", h.shape[1], h.shape[0]))

    def save(self, body, band, v8, shape):
        name = "%s_fine_%s.png" % (body, band)
        Image.fromarray(v8, "RGB" if v8.ndim == 3 else "L").save(os.path.join(self.out, name), compress_level=1)
        self.entry(body, band)["fine"] = name
        print("  %-8s %-5s %5dx%-5d fine copy" % (body, band, shape[1], shape[0]))


class NativeWriter(FineWriter):
    """Writes the copies of the maps that `base` wrote at the full size of their data: <body>_native_<band>.png, in the scale of
    the map (what is brighter is cut, so that the map and its finer copy keep theirs), which bodies.json names as its "native"
    (src/bodies.rs reads it a tile at a time, only for a disc larger than the map and its finer copy). `measured`: how many
    pixels round the detail is measured everywhere on it when that is less than its size ("native_measured": the game makes up
    what is finer than that, as it does below any map)."""

    def reflectance(self, body, band, refl, note, real, k=None, measured=None):
        e = self.entry(body, band)
        refl = np.maximum(np.asarray(refl, np.float32), 0.0)
        v = np.clip(refl / e["rmax"], 0, 1) ** (1.0 / GAMMA)
        name = "%s_native_%s.png" % (body, band)
        Image.fromarray((v * 255.0 + 0.5).astype(np.uint8), "RGB" if refl.ndim == 3 else "L").save(os.path.join(self.out, name), compress_level=1)
        e["native"], e["native_note"] = name, note
        if measured is not None and measured < refl.shape[1]:
            e["native_measured"] = int(measured)
        else:
            e.pop("native_measured", None)
        print("  %-8s %-5s %5dx%-5d copy at the full size of the data" % (body, band, refl.shape[1], refl.shape[0]))

    def pattern(self, body, band, *_):
        raise ValueError("only reflectance maps have a copy at the full size of their data (the %s map of %s)" % (band, body))

    def kelvin(self, body, band, *_):
        self.pattern(body, band)

    def relief(self, body, *_, **__):
        self.pattern(body, "elev")


def scale_to_mean(refl, target):
    """Scales a reflectance map so that its mean (of the luminance for RGB) is `target`."""
    m = float(lum(refl).mean() if refl.ndim == 3 else refl.mean())
    return refl * (target / max(m, 1e-9))


def derived(vis_rgb, ratio, contrast=1.0, from_blue=False):
    """A band that is a darker or brighter copy of the visible one: the pattern of its luminance (or its blue) raised to
    `contrast`, with the mean of the luminance times `ratio`."""
    base = vis_rgb[..., 2] if from_blue else lum(vis_rgb)
    mean = float(lum(vis_rgb).mean())
    pat = (base / max(float(base.mean()), 1e-9)) ** contrast
    pat = pat / max(float(pat.mean()), 1e-9)
    return pat * mean * ratio


# ---------------------------------------------------------------------------------------------
# the bodies


def have(path):
    """Whether a source was downloaded: the file, or the JPEG XL set it was stored as."""
    return os.path.isfile(path) or os.path.isdir(os.path.splitext(path)[0] + ".jxlset")


def skipped(body, what, path):
    print("  %-8s %-5s skipped: %s is not downloaded (tools/fetch_data.py bodies)" % (body, what, os.path.relpath(path, DATA)))


def dem(path, size, scale=1.0, offset=0.0, lon0=False, zonal=False):
    """An elevation model as heights (m) at `size`, area averaged, what has no data filled from the nearest data. `lon0`: the
    model is 0..360 east; `zonal`: it holds radii (or heights over a sphere) of a flattened body, whose mean of each latitude is
    taken off, so that what is left is the relief over the ellipsoid the game draws."""
    a, ok = gdal_small(path, size[0], size[1])
    a = a[0].astype(np.float64)
    ok = ok & np.isfinite(a) & (np.abs(a) < 1e20)
    a = np.where(ok, a * scale + offset, 0.0)
    if lon0:
        a, ok = roll_to_signed(a), roll_to_signed(ok)
    a = fill_nearest(a, ok, blur=2.0)
    if zonal:
        a = a - a.mean(axis=1, keepdims=True)
    return a


def make_relief(D, w, body, rel, size, note, **kw):
    path = os.path.join(D, rel)
    if not have(path):
        return skipped(body, "elev", path)
    w.relief(body, dem(path, size, **kw), note)


def make_sun(D, w, side=2048):
    src = os.path.join(D, "bodies/sun")

    def disc(path):
        a = load_picture(path).mean(axis=2)
        lab, n = ndimage.label(a > 0.12 * np.percentile(a, 99))
        sizes = ndimage.sum(np.ones_like(a), lab, range(1, n + 1))
        mask = lab == (1 + int(np.argmax(sizes)))
        ys, xs = np.nonzero(mask)
        return a, float(xs.mean()), float(ys.mean()), float(np.sqrt(mask.sum() / np.pi))

    def square(path):
        """The disc of a picture of the Sun, cropped to a square of `side` pixels, with a mean of 1; what lies outside the disc
        repeats its edge, so that the limb has no dark fringe when it is sampled."""
        a, cx, cy, r = disc(path)
        half = r * 1.03
        crop = cv2.getRectSubPix(a, (int(2 * half), int(2 * half)), (cx, cy))
        pic = resize(crop, side, side)
        yy, xx = np.mgrid[0:side, 0:side]
        rho = np.hypot(xx - (side - 1) / 2.0, yy - (side - 1) / 2.0) / (side / 2 / 1.03)
        pic = fill_nearest(pic, rho < 0.995, blur=3.0 * side / 2048.0)
        return pic / max(float(pic[rho < 0.9].mean()), 1e-9)

    vis = square(os.path.join(src, "sdo_hmi_continuum_4096.jpg"))
    w.pattern("sun", "vis", vis, "SDO/HMI continuum, flattened (the game puts the limb darkening back)", True)
    w.pattern("sun", "nir", vis, "derived: the HMI continuum picture again", False)
    uv = square(os.path.join(src, "sdo_aia_1700_4096.jpg"))
    w.pattern("sun", "uv", uv, "SDO/AIA 1700 A (limb darkening included)", True)


def make_mercury(D, w, size=(2048, 1024), relief=(4096, 2048)):
    rgb, ok = gdal_small(os.path.join(D, "bodies/mercury/messenger_md3_color_665m.tif"), size[0], size[1], bands=(1, 2, 3))
    a = np.moveaxis(rgb, 0, -1) / 255.0
    a = fill_nearest(a, ok, blur=8.0)
    r996, g749, b433 = [np.clip(a[..., i], 0, 1) ** 2.0 for i in range(3)]
    red, green, blue = g749, 0.55 * g749 + 0.45 * b433, b433
    vis = np.stack([red, green, blue], axis=-1)
    gray = lum(vis)[..., None]
    vis = gray + 0.45 * (vis - gray)
    vis = scale_to_mean(vis, 0.13)
    w.reflectance("mercury", "vis", vis, "MESSENGER MDIS colour mosaic (749, 749/433, 433 nm), desaturated", True)
    nir = r996 * (0.13 * 1.4 / max(float(r996.mean()), 1e-9))
    w.reflectance("mercury", "nir", nir, "MESSENGER MDIS 996 nm", True)
    uv = (b433 / max(float(b433.mean()), 1e-9)) ** 1.2
    w.reflectance("mercury", "uv", uv * (0.13 * 0.55 / max(float(uv.mean()), 1e-9)), "derived from the 433 nm band", False)
    make_relief(D, w, "mercury", "bodies/mercury/dem_messenger_665m.tif", relief, "MESSENGER USGS global DEM, 665 m", scale=0.5)


def make_venus(D, w):
    uvi = sorted(f for f in os.listdir(os.path.join(D, "bodies/venus")) if f.startswith("akatsuki_uvi_") and f.endswith(".nc"))
    if uvi:
        pat = venus_uv_pattern([os.path.join(D, "bodies/venus", f) for f in uvi])
        note = "Akatsuki UVI 365 nm, %d views of 2016 (the light of each view taken off, each place from the views that saw it best)" % len(uvi)
    else:
        pat = venus_uv_pioneer(D)
        note = "Pioneer Venus Orbiter UV picture (one face, repeated)"
    uv = 0.46 * (1.0 + 1.1 * (pat - 1.0))
    w.reflectance("venus", "uv", uv, note, True)
    tint = np.array([1.0, 0.91, 0.72], np.float32)
    vis = 0.78 * tint[None, None, :] * (1.0 + 0.10 * (pat - 1.0))[..., None]
    w.reflectance("venus", "vis", vis, "cream cloud tops, the UV pattern at a tenth of its contrast", False)
    w.reflectance("venus", "nir", 0.85 * (1.0 + 0.04 * (pat - 1.0)), "the UV pattern at a twentieth of its contrast", False)
    venus_active(D, w)


def venus_uv_pattern(paths):
    """The ultraviolet pattern of the cloud tops of Venus (relative to its mean, -180..180 east) from Akatsuki UVI maps at
    365 nm (0.125 degree, 0..360 east, each the lit half at its own hour). The light of each view is taken off with Minnaert's
    law I = A mu0^k mu^(k-1), fitted to that view; the views are joined as the LIR views are (`venus_cloud_tops`): the mean of
    each latitude, and on it what each view shows besides that mean, weighted by how squarely it saw and was lit at each place;
    what no view saw has the mean of its latitude."""
    views = []
    for p in paths:
        rad = netcdf_var(p, "radiance").astype(np.float64)
        inc = netcdf_var(p, "inangle").astype(np.float64)
        em = netcdf_var(p, "emangle").astype(np.float64)
        ok = np.isfinite(rad) & (rad > 0.0) & np.isfinite(inc) & (inc < 78.0) & np.isfinite(em) & (em < 70.0)
        mu0, mu = np.cos(np.radians(np.where(ok, inc, 0.0))), np.cos(np.radians(np.where(ok, em, 0.0)))
        x, y = np.log(mu0[ok] * mu[ok]), np.log(rad[ok] * mu[ok])
        k = float(((x - x.mean()) * (y - y.mean())).sum() / max(((x - x.mean()) ** 2).sum(), 1e-9))
        a = float(y.mean() - k * x.mean())
        flat = np.zeros_like(rad)
        flat[ok] = rad[ok] / (np.exp(a) * mu0[ok] ** k * mu[ok] ** (k - 1.0))
        flat = np.where(ok, flat / np.median(flat[ok]), 0.0)
        count = ok.sum(axis=1)
        zon = np.where(count > 40, flat.sum(axis=1) / np.maximum(count, 1), np.nan)
        # the weight fades to nothing at the edge of what a view saw, so that the views join without seams
        edge = ndimage.gaussian_filter(ok.astype(np.float64), 30.0, mode=("nearest", "wrap"))
        wgt = np.where(ok, (mu0 * mu) ** 2 * np.clip(2.0 * edge - 1.0, 0.0, 1.0) ** 2, 0.0)
        print("  venus    %s: Minnaert k %.2f, %.1f %% of the map" % (os.path.basename(p), k, 100.0 * ok.mean()))
        views.append((flat, ok & np.isfinite(zon)[:, None], zon, wgt))
    stack = np.array([v[2] for v in views])
    seen_rows = np.isfinite(stack).sum(axis=0)
    zon = np.where(seen_rows > 0, np.nansum(stack, axis=0) / np.maximum(seen_rows, 1), np.nan)
    have_row = np.isfinite(zon)
    zon = np.interp(np.arange(len(zon)), np.nonzero(have_row)[0], zon[have_row])
    zon = ndimage.gaussian_filter1d(zon, 16.0, mode="nearest")
    num = np.zeros_like(views[0][0])
    wsum = np.zeros_like(num)
    for flat, ok, vz, wgt in views:
        wgt = np.where(ok, wgt, 0.0)
        num += np.where(ok, flat - np.nan_to_num(vz)[:, None], 0.0) * wgt
        wsum += wgt
    anomaly = num / np.maximum(wsum, 1e-9)
    seen = ndimage.gaussian_filter(np.clip(wsum / 0.02, 0.0, 1.0), 12.0, mode=("nearest", "wrap"))
    print("  venus    the UVI views see %.1f %% of the cloud tops" % (100.0 * (wsum > 0).mean()))
    pat = zon[:, None] + np.clip(anomaly, -0.5, 0.5) * seen
    pat = pat / float(pat.mean())
    return roll_to_signed(pat.astype(np.float32))


def venus_uv_pioneer(D):
    im = load_picture(os.path.join(D, "bodies/venus/pioneer_venus_orbiter_uv.jpg")).mean(axis=2) / 255.0
    lab, n = ndimage.label(im > 0.16)
    sizes = ndimage.sum(np.ones_like(im), lab, range(1, n + 1))
    mask = lab == (1 + int(np.argmax(sizes)))
    ys, xs = np.nonzero(mask)
    cx, cy, r = float(xs.mean()), float(ys.mean()), float(np.sqrt(mask.sum() / np.pi)) * 1.01
    yy, xx = np.mgrid[0:im.shape[0], 0:im.shape[1]]
    rho = np.hypot(xx - cx, yy - cy) / r
    # the picture is darker towards the limb (vignetting and limb darkening): divide by the mean at each radius
    prof = np.zeros(101, np.float32)
    for i in range(101):
        sel = (rho >= i / 100.0 - 0.01) & (rho < i / 100.0 + 0.01)
        prof[i] = im[sel].mean() if sel.any() else 0.0
    prof = ndimage.gaussian_filter1d(np.maximum(prof, 1e-3), 2.0)
    flat = im / np.interp(np.clip(rho, 0, 1), np.linspace(0, 1, 101), prof)
    flat = flat / max(float(flat[rho < 0.9].mean()), 1e-9)
    # the orthographic picture as a map of the face, then the same face mirrored about the limb on the back (no seam at the limb),
    # with the zonal mean where the picture is seen too obliquely
    W, H = 2048, 1024
    lon = (np.arange(W) + 0.5) / W * 360.0 - 180.0
    lat = 90.0 - (np.arange(H) + 0.5) / H * 180.0
    lo, la = np.deg2rad(lon)[None, :], np.deg2rad(lat)[:, None]
    back = np.abs(lon)[None, :] > 90.0
    lo_f = np.where(back, np.sign(lo) * (np.pi - np.abs(lo)), lo)
    x = np.cos(la) * np.sin(lo_f)
    y = np.broadcast_to(np.sin(la), x.shape)
    mu = np.cos(la) * np.cos(lo_f)
    mapx = (cx + 0.97 * r * x).astype(np.float32)
    mapy = (cy - 0.97 * r * y).astype(np.float32)
    samp = cv2.remap(flat.astype(np.float32), mapx, mapy, cv2.INTER_LINEAR, borderMode=cv2.BORDER_REPLICATE)
    zonal = np.zeros((H, 1), np.float32)
    good = mu > 0.5
    for j in range(H):
        zonal[j, 0] = samp[j][good[j]].mean() if good[j].any() else 1.0
    zonal = ndimage.gaussian_filter1d(zonal, 3.0, axis=0)
    t = np.clip((mu - 0.12) / 0.30, 0, 1)
    t = t * t * (3 - 2 * t)
    pat = zonal * (1 - t) + samp * t
    pat = ndimage.gaussian_filter(pat, 0.8, mode="wrap")
    return pat / float(pat.mean())


def venus_active(D, w):
    radar = os.path.join(D, "bodies/venus/magellan_c3mdir_radar_2025m.tif")
    if have(radar):
        # the mosaic at its full size (2025 m a pixel): its numbers are the backscatter in steps of 0.2 dB, made even over the
        # angles of incidence. The gaps between the orbits (0, with a rim of half-filled pixels: below 50, which real ground
        # hardly ever is) take the nearest ground, the polar caps that were never seen the mean of the nearest latitudes
        dn, ok = gdal_small(radar, 18775, 9388)
        dn = dn[0]
        ok = erode_wrap(ok & (dn >= 50.0), 2)
        polar = ok.mean(axis=1) < 0.5
        near = fill_nearest(np.where(ok, dn, 0.0), ok, blur=2.0)
        cap = fill_poles(np.where(ok, dn, np.nan))
        dn = np.where(polar[:, None], cap, near)
        w.reflectance("venus", "radar", 10.0 ** (0.02 * dn), "Magellan SAR C3-MDIR global mosaic, 2025 m (USGS)", True)
    else:
        skipped("venus", "radar", radar)
    make_relief(D, w, "venus", "bodies/venus/dem_magellan_gtdr_4641m.tif", (8192, 4096), "Magellan altimetry GTDR, 4641 m (USGS)")
    lir = sorted(f for f in os.listdir(os.path.join(D, "bodies/venus")) if f.startswith("akatsuki_lir_") and f.endswith(".nc"))
    if lir:
        k = venus_cloud_tops([os.path.join(D, "bodies/venus", f) for f in lir])
        kmin, kmax = float(np.floor(k.min() - 1.0)), float(np.ceil(k.max() + 1.0))
        note = "Akatsuki LIR 10 um brightness temperature of the cloud tops, %d views of 2016 (each place from the view that saw it most squarely)" % len(lir)
        for band in ("tday", "tnight"):
            w.kelvin("venus", band, k, kmin, kmax, note)
    else:
        skipped("venus", "tday", os.path.join(D, "bodies/venus/akatsuki_lir_*.nc"))


def netcdf_var(path, var):
    """A variable of a NetCDF file (one band) as floats with its scale and offset applied, through GDAL."""
    tmp = tempfile.NamedTemporaryFile(suffix=".tif", delete=False)
    tmp.close()
    try:
        subprocess.run(["gdal_translate", "-q", "-unscale", "-ot", "Float32", 'NETCDF:"%s":%s' % (path, var), tmp.name], check=True)
        a = np.asarray(Image.open(tmp.name), np.float32)
    finally:
        os.unlink(tmp.name)
    return a


def venus_cloud_tops(paths):
    """The cloud tops of Venus in the thermal infrared (K, -180..180 east) from the Akatsuki LIR maps (0.25 degree, 0..360 east,
    each a hemisphere at its own hour). A view is colder towards its limb (it sees higher, colder cloud there): each view's
    limb darkening T = Z(latitude) + b (1 - cos e) is fitted and taken off, so that every place is as if seen straight on.
    The cloud tops are banded (the cold collar near 65 degrees, the warm poles): the measured mean of each latitude, and on it
    what each view shows besides that mean, weighted by how squarely it saw each place, so that the views join without seams;
    what no view saw has the mean of its latitude."""
    views = []
    for p in paths:
        t = netcdf_var(p, "btemp").astype(np.float64)
        e = netcdf_var(p, "emangle").astype(np.float64)
        if e.max() > 1000.0:
            e = e / 100.0
        ok = np.isfinite(t) & (t > 150.0) & (t < 320.0) & np.isfinite(e) & (e >= 0.0) & (e < 75.0)
        x = np.where(ok, 1.0 - np.cos(np.radians(e)), 0.0)
        b = 0.0
        for _ in range(4):
            r = np.where(ok, t - b * x, 0.0)
            count = ok.sum(axis=1)
            zon = np.where(count > 20, r.sum(axis=1) / np.maximum(count, 1), np.nan)
            sel = ok & np.isfinite(zon)[:, None]
            d = (t - b * x - np.nan_to_num(zon)[:, None])[sel]
            xs = x[sel]
            b = float(((xs - xs.mean()) * (d - d.mean())).sum() / max(((xs - xs.mean()) ** 2).sum(), 1e-9)) + b
        flat = t - b * x
        print("  venus    %s: limb darkening %.1f K at 60 degrees" % (os.path.basename(p), b * 0.5))
        views.append((flat, ok & np.isfinite(zon)[:, None], zon, np.where(ok, np.cos(np.radians(e)) ** 2, 0.0)))
    stack = np.array([v[2] for v in views])
    seen_rows = np.isfinite(stack).sum(axis=0)
    zon = np.where(seen_rows > 0, np.nansum(stack, axis=0) / np.maximum(seen_rows, 1), np.nan)
    have_row = np.isfinite(zon)
    zon = np.interp(np.arange(len(zon)), np.nonzero(have_row)[0], zon[have_row])
    zon = ndimage.gaussian_filter1d(zon, 1.5, mode="nearest")
    num = np.zeros_like(views[0][0])
    wsum = np.zeros_like(num)
    for flat, ok, vz, w in views:
        w = np.where(ok, w, 0.0)
        num += np.where(ok, flat - np.nan_to_num(vz)[:, None], 0.0) * w
        wsum += w
    anomaly = ndimage.gaussian_filter(num / np.maximum(wsum, 1e-9), 1.0, mode=("nearest", "wrap"))
    seen = ndimage.gaussian_filter(np.clip(wsum / 0.25, 0.0, 1.0), 3.0, mode=("nearest", "wrap"))
    print("  venus    the LIR views see %.1f %% of the cloud tops" % (100.0 * (wsum > 0).mean()))
    return roll_to_signed(zon[:, None] + anomaly * seen)


def read_rgba(path):
    """A PNG as an array (height, width, 4) of RGBA bytes; a PNG that was stored as a JPEG XL set is read from the set."""
    if os.path.isfile(path):
        return np.asarray(Image.open(path).convert("RGBA"))
    a = jxlset.read_array(path)[0]
    c = a.shape[2]
    rgb = np.repeat(a[..., :1], 3, axis=2) if c in (1, 2) else a[..., :3]
    alpha = a[..., 3:4] if c == 4 else (a[..., 1:2] if c == 2 else np.full(a.shape[:2] + (1,), 255, a.dtype))
    return np.concatenate([rgb, alpha], axis=2)


def inverse_palette(png, xml_path):
    """A GIBS brightness temperature picture (a palette with an alpha channel) as kelvin, NaN where there is no data."""
    root = ET.parse(xml_path).getroot()
    pal, val = [], []
    for cm in root.iter("ColorMap"):
        if cm.get("title") != "Brightness Temperature":
            continue
        for e in cm.iter("ColorMapEntry"):
            lo, hi = e.get("value").strip("()[]").split(",")
            pal.append([int(c) for c in e.get("rgb").split(",")])
            val.append((float(lo) + float(hi)) / 2.0)
    pal, val = np.array(pal, np.float32), np.array(val, np.float32)
    im = read_rgba(png)
    ok = im[..., 3] > 0
    _, idx = cKDTree(pal).query(im[..., :3].reshape(-1, 3).astype(np.float32), workers=-1)
    k = val[idx].reshape(im.shape[:2])
    k[~ok] = np.nan
    return k


def gibs_quarters(src, name, ext):
    """The four quarters of a GIBS layer at 16384 x 8192 (tools/fetch_data.py: q0 north-west, q1 north-east, q2 south-west, q3
    south-east), or None when they are not all downloaded."""
    paths = [os.path.join(src, "gibs_viirs_%s_20210621_16k_q%d.%s" % (name, i, ext)) for i in range(4)]
    return paths if all(have(p) for p in paths) else None


def joined(quarters, read):
    q = [read(p) for p in quarters]
    return np.concatenate([np.concatenate(q[:2], axis=1), np.concatenate(q[2:], axis=1)], axis=0)


def make_earth(D, w, W=4096, fine=False, native=False):
    """The maps of the Earth, W pixels round; `fine`: the finer copies from the 16k quarters of the GIBS layers and of the relief
    at every pixel of ETOPO (the radar derived from the relief only has its map); `native` (with `fine` and a NativeWriter):
    the visible and near infrared copies at the size of the Blue Marble (21600), which fills in the gaps of VIIRS at every
    pixel of it (VIIRS itself is resampled from its 16384 and said to be measured that fine only)."""
    src = os.path.join(D, "bodies/earth")
    H = W // 2
    f = W / 4096.0

    def picture(name):
        quarters = gibs_quarters(src, name, "jpg") if fine else None
        if quarters:
            return lin(resize(joined(quarters, load_picture), W, H))
        return lin(load_picture(os.path.join(src, "gibs_viirs_%s_20210621.jpg" % name), W, H))

    def weight(tc, nr):
        """Where VIIRS saw the ground (1) and where the Blue Marble fills in (0): decided at 4096 pixels round, where the dark sea
        between small clouds still counts as seen, so that the finer copies blend the two as the maps do."""
        valid = (tc.max(axis=2) > 0.01) & (nr.max(axis=2) > 0.01)
        valid = ndimage.binary_opening(valid, iterations=2)
        return ndimage.gaussian_filter(ndimage.binary_erosion(valid, iterations=4).astype(np.float32), 5.0)

    tc = picture("truecolor")
    nr = picture("swir_nir_red")
    bm = lin(load_picture(os.path.join(src, "bmng_topo_bathy_200403_21600x10800.jpg"), W, H))
    if W == 4096:
        wt = weight(tc, nr)
    else:
        coarse = [lin(load_picture(os.path.join(src, "gibs_viirs_%s_20210621.jpg" % n), 4096, 2048)) for n in ("truecolor", "swir_nir_red")]
        wt = np.clip(resize(weight(*coarse), W, H), 0.0, 1.0)
        del coarse
    vis = tc * wt[..., None] + bm * (1 - wt[..., None])
    nir_bm = lum(bm) ** 1.0
    nir = nr[..., 1] * wt + nir_bm * (1 - wt)
    if native:
        note = "VIIRS resampled from 16384 pixels round (not measured finer), the Blue Marble at every one of its pixels where it fills in"
        w.reflectance("earth", "vis", vis, note, True, measured=16384)
        w.reflectance("earth", "nir", nir, note, True, measured=16384)
        return
    w.reflectance("earth", "vis", vis, "Suomi NPP VIIRS true colour 2021-06-21 (NASA GIBS), Blue Marble where it is dark", True)
    w.reflectance("earth", "nir", nir, "Suomi NPP VIIRS 0.865 um (NASA GIBS), Blue Marble where it is dark", True)
    white = np.clip((vis.min(axis=2) - 0.28) / 0.45, 0, 1)
    uv = ndimage.gaussian_filter(0.10 + 0.62 * white, 1.2 * f, mode="wrap")
    del tc, nr, bm, vis, nir, white
    w.reflectance("earth", "uv", uv, "derived: air scatters the ultraviolet, clouds and ice are bright, the ground is not seen", False)
    cm = os.path.join(src, "gibs_viirs_bt_i5_colormap.xml")

    def kelvin(name):
        quarters = gibs_quarters(src, name, "png") if fine else None
        if quarters:
            return joined(quarters, lambda p: inverse_palette(p, cm))
        return inverse_palette(os.path.join(src, "gibs_viirs_%s_20210621.png" % name), cm)

    day = kelvin("bt_i5_day")
    night = kelvin("bt_i5_night")
    for name, first, second in [("tday", day, night), ("tnight", night, day)]:
        k = np.where(np.isfinite(first), first, second)
        ok = np.isfinite(k)
        k = fill_nearest(np.nan_to_num(k, nan=250.0), ok, blur=10.0)
        w.kelvin("earth", name, k, 180.0, 330.0, "Suomi NPP VIIRS band I5 11.45 um brightness temperature, 2021-06-21 (NASA GIBS)")
    etopo = os.path.join(src, "dem_etopo_2022_60s.tif")
    etopo_note = "ETOPO 2022 60 arc-second surface elevation (NOAA NCEI), the sea floor below the sea level"
    if fine:
        if have(etopo):
            w.relief("earth", dem(etopo, (21600, 10800)), etopo_note)
        return
    if have(etopo):
        h = dem(etopo, (W, H))
        w.relief("earth", h, etopo_note)
        # a radar sees the sea dark (it reflects the beam away) and the land the brighter the rougher it is
        small = resize(h, 4096, 2048).astype(np.float64)
        modes = ("nearest", "wrap")
        rough = np.sqrt(np.maximum(ndimage.uniform_filter(small * small, 3, mode=modes) - ndimage.uniform_filter(small, 3, mode=modes) ** 2, 0.0))
        land = small > 0.0
        radar = np.where(land, 1.0 + np.clip(rough / 300.0, 0.0, 3.0), 0.3)
        w.reflectance("earth", "radar", ndimage.gaussian_filter(radar, 0.7, mode="wrap"), "derived from ETOPO 2022: the sea dark, the land by its roughness", False)
    else:
        skipped("earth", "elev", etopo)


def make_moon(D, w, size=(2048, 1024), radar=(2048, 1024), relief=True):
    src = os.path.join(D, "bodies/moon")
    rgb, _ = gdal_small(os.path.join(src, "lroc_color_poles_8k.tif"), size[0], size[1], bands=(1, 2, 3))
    vis = lin(np.moveaxis(rgb, 0, -1))
    vis = scale_to_mean(vis, 0.12)
    w.reflectance("moon", "vis", vis, "LRO WAC colour map", True)
    # the LOLA 1064 nm albedo has data along the ground tracks only (4 of 10 pixels): its smooth part says how much brighter
    # each region is at 1064 nm than at 643 nm, the fine detail is that of the 643 nm band of the colour map
    lola, ok = gdal_small(os.path.join(src, "lola_albedo_1064nm_10ppd.tif"), 3600, 1800, bands=(1,))
    lola, ok = roll_to_signed(lola[0]), roll_to_signed(ok & (lola[0] > 0))
    m = ok.astype(np.float32)
    modes = ("nearest", "wrap")
    sig = 20.0
    num = ndimage.gaussian_filter(lola * m, sig, mode=modes)
    den = ndimage.gaussian_filter(m, sig, mode=modes)
    red = ndimage.gaussian_filter(resize(vis[..., 0], 3600, 1800), sig, mode=modes)
    ratio = np.where(den > 0.05, num / np.maximum(den, 1e-6) / np.maximum(red, 1e-6), np.nan)
    ratio = fill_nearest(np.nan_to_num(ratio, nan=1.0), np.isfinite(ratio), blur=6.0)
    ratio = np.clip(ratio / float(np.median(ratio)), 0.6, 1.6)
    ratio = resize(ratio, size[0], size[1])
    nir = vis[..., 0] * ratio
    w.reflectance("moon", "nir", nir * (0.12 * 1.5 / float(nir.mean())), "LROC 643 nm detail with the LOLA 1064 nm albedo as its large scale colour", True)
    w.reflectance("moon", "uv", derived(vis, 0.5, contrast=1.3, from_blue=True), "derived from the blue of the colour map", False)
    minirf = os.path.join(src, "minirf_s1_32ppd.img")
    if have(minirf):
        w.reflectance("moon", "radar", minirf_radar(minirf, radar[0], radar[1]), "LRO Mini-RF S-band global mosaic, S1 (PDS Geosciences); the gaps between its strips from the nearest", True)
    else:
        skipped("moon", "radar", minirf)
    if not relief:
        return
    ldem = os.path.join(src, "dem_lola_ldem_16.img")
    if os.path.isfile(ldem):
        # LOLA LDEM_16: 16 pixels a degree, 0..360 east from the left, 90 N at the top, little-endian 16 bit, half metres over 1737.4 km
        h = np.fromfile(ldem, "<i2").reshape(2880, 5760).astype(np.float64) * 0.5
        w.relief("moon", roll_to_signed(h), "LRO LOLA LDEM_16 (PDS Geosciences Node)")
    else:
        skipped("moon", "elev", ldem)


# The samples left out at each edge of a Mini-RF strip (32 a degree: about 280 m).
MINIRF_EDGE_PX = 3


def minirf_radar(path, w, h):
    """The LRO Mini-RF global mosaic of the Moon's S band (12.6 cm) echo, its first Stokes parameter (the total power), as a w x h
    map: little-endian 32 bit floats, a map twice as wide as high, -180..180 east from the left and 90 N at the top, the
    missing constant where no strip passed (the label's -1.8e308 is the lowest 32 bit float, -3.4e38, in the file). The edges
    of a strip are dark (the antenna's beam falls off there) and are left out, `MINIRF_EDGE_PX` samples of each. Each pixel is the
    mean power of the ground the strips saw in it (a pixel they barely touched counts as unseen); the narrow gaps between the
    strips, about two fifths of the Moon then, take the nearest strips, smoothed."""
    a = np.fromfile(path, "<f4")
    rows = int(round((a.size / 2) ** 0.5))
    a = a.reshape(rows, 2 * rows)
    ok = ndimage.binary_erosion(np.isfinite(a) & (a > -1e30), iterations=MINIRF_EDGE_PX, border_value=1)
    seen = resize(ok.astype(np.float32), w, h)
    power = resize(np.where(ok, np.maximum(a, 0.0), 0.0), w, h) / np.maximum(seen, 1e-6)
    return fill_nearest(power, seen > 0.3, blur=4.0)


def make_viking_moon(D, w, body, path, size, mean, tint, nir_ratio, uv_ratio, is_gray_rgb=False, flatten=0.0):
    if is_gray_rgb:
        rgb, ok = gdal_small(path, size[0], size[1], bands=(1, 2, 3))
        g = rgb.mean(axis=0)
        ok = ok & (g < 250)
    else:
        g, ok = gdal_small(path, size[0], size[1])
        g = g[0]
    g = fill_nearest(g, ok & (g > 0), blur=3.0) / 255.0
    if flatten:
        # a painted texture: its broad shading is not albedo, so only the craters and ridges are kept
        low = ndimage.gaussian_filter(g, flatten, mode=("nearest", "wrap"))
        g = np.clip(0.5 * g / np.maximum(low, 1e-3), 0.0, 1.0)
    base = g ** GAMMA
    base = base / float(base.mean())
    vis = scale_to_mean(base[..., None] * np.array(tint, np.float32)[None, None, :], mean)
    w.reflectance(body, "vis", vis, "Viking mosaic, reddish tint added", True)
    w.reflectance(body, "nir", base * mean * nir_ratio, "derived: the reflectance rises to the near infrared", False)
    w.reflectance(body, "uv", (base ** 1.15) * mean * uv_ratio, "derived: the reflectance falls to the ultraviolet", False)


def make_phobos(D, w):
    # the whole mosaic (40 pixels a degree, about 5 m a pixel): at the narrowest view Phobos is far larger than any smaller map
    make_viking_moon(D, w, "phobos", os.path.join(D, "bodies/phobos/viking_mosaic_40ppd.tif"), (14400, 7200), 0.071, (1.0, 0.86, 0.72), 1.33, 0.55)
    make_relief(D, w, "phobos", "bodies/phobos/dem_me_hrsc_2ppd.tif", (699, 349), "Mars Express HRSC global DEM of Phobos, 100 m (USGS)")


def make_deimos(D, w):
    make_viking_moon(D, w, "deimos", os.path.join(D, "bodies/deimos/nasa3d_viking_deimos.tif"), (1440, 720), 0.068, (1.0, 0.88, 0.76), 1.30, 0.58, is_gray_rgb=True, flatten=40.0)


def erode_wrap(ok, n):
    """A mask eroded by n pixels, the longitude wrapping round and the image edges at the poles not counting as an edge."""
    pad = np.concatenate([ok[:, -n:], ok, ok[:, :n]], axis=1)
    return ndimage.binary_erosion(pad, iterations=n, border_value=1)[:, n:-n]


def opal(D, planet, year, filt, factor, edge=0):
    """An OPAL map as I/F, east longitude 0..360 left to right, north up, NaN without data (an odd last column repeats the first);
    `edge` pixels along the edge of the observed part are dropped too: the limb correction makes streaks there."""
    a, _ = read_fits(os.path.join(D, "bodies", planet, "opal_%s_%s.fits" % (year, filt)))
    a = a * factor
    a[~np.isfinite(a) | (a <= 0)] = np.nan
    a = a[:, :-1] if a.shape[1] % 2 else a
    if edge:
        a[~erode_wrap(np.isfinite(a), edge)] = np.nan
    return a


def fill_poles(a, full=0.5):
    """What was not observed (the polar caps, the gaps along the edge of the observed part) takes the zonal mean of the nearest
    rows that were mostly observed, joined softly."""
    ok = np.isfinite(a)
    cov = ok.mean(axis=1)
    rows = np.nonzero(cov > full)[0]
    h = a.shape[0]
    zon = np.full(h, np.nan, np.float32)
    for r in rows:
        zon[r] = a[r][ok[r]].mean()
    first, last = int(rows[0]), int(rows[-1])
    zon[:first] = zon[first]
    zon[last + 1:] = zon[last]
    zon[first:last + 1] = np.interp(np.arange(first, last + 1), rows, zon[rows])
    zon = ndimage.gaussian_filter1d(zon, 2.0, mode="nearest")[:, None]
    valid = ok & (cov > full)[:, None]
    soft = ndimage.gaussian_filter(valid.astype(np.float32), 2.5, mode=("nearest", "wrap"))
    return np.where(valid, soft * np.where(valid, a, 0.0) + (1.0 - soft) * zon, zon)


def mirror_south(a, feather=15):
    """Saturn was observed from -8 degrees to the pole in the north: the missing south is the north mirrored, joined softly."""
    h = a.shape[0]
    rows_ok = np.isfinite(a).mean(axis=1) > 0.6
    out = a.copy()
    last = int(np.nonzero(rows_ok)[0][-1])
    for r in range(last + 1, h):
        out[r] = a[h - 1 - r]
    for k in range(feather):
        r = last - k
        t = k / feather
        out[r] = a[r] * (1 - t) + a[h - 1 - r] * t if np.isfinite(a[h - 1 - r]).mean() > 0.6 else a[r]
    return out


def giant(D, w, body, year, spec, south=False, edge=0):
    """spec: band -> (channels, note, real). A channel is a list of (filter, factor, weight, k) or with a year of its own as a
    fifth item: the sum of the filters (I/F times the weights); k is their Minnaert exponent. One channel is a gray map, three
    are colour."""
    for band, (channels, note, real) in spec.items():
        maps, ks = [], []
        for ch in channels:
            acc, kk = 0.0, []
            for item in ch:
                filt, factor, weight, k = item[:4]
                acc = acc + weight * opal(D, body, item[4] if len(item) > 4 else year, filt, factor, edge)
                kk.append(k)
            maps.append(roll_to_signed(fill_poles(mirror_south(acc) if south else acc)))
            ks.append(float(np.mean(kk)))
        refl = np.stack(maps, axis=-1) if len(maps) == 3 else maps[0]
        w.reflectance(body, band, refl, note, real, k=round(float(np.mean(ks)), 3))


def make_jupiter(D, w):
    giant(D, w, "jupiter", "2017a", {
        "vis": ([[("f631n", 0.00421, 1.0, 0.999)], [("f547m", 0.00363, 1.0, 0.97)], [("f467m", 0.00405, 1.0, 0.95)]], "HST WFC3/UVIS OPAL 2017 (F631N, F547M, F467M)", True),
        "nir": ([[("f658n", 0.00505, 0.45, 0.999), ("fq889n", 0.00080, 2.0, 1.0)]], "HST WFC3/UVIS OPAL 2017 (F658N and the methane filter FQ889N)", True),
        "uv": ([[("f343n", 0.00258, 1.0, 0.85, "2017b")]], "HST WFC3/UVIS OPAL 2017 (F343N)", True),
    })


def make_saturn(D, w):
    giant(D, w, "saturn", "2018a", {
        "vis": ([[("f631n", 0.00335, 1.0, 0.80)], [("f502n", 0.00313, 0.65, 0.65), ("f631n", 0.00335, 0.35, 0.80)], [("f467m", 0.00553, 1.0, 0.75)]],
                "HST WFC3/UVIS OPAL 2018 (F631N, F502N with F631N for 547 nm, F467M); the south is the north mirrored", True),
        "nir": ([[("f763m", 0.00414, 0.5, 0.85), ("f658n", 0.00859, 0.5, 0.86)]], "HST WFC3/UVIS OPAL 2018 (F763M, F658N)", True),
        "uv": ([[("f343n", 0.00263, 1.0, 0.40)]], "HST WFC3/UVIS OPAL 2018 (F343N)", True),
    }, south=True)


def make_ice_giant(D, w, body, year, red, red_factor, red_k, green_factor, blue_factor, nir_factor, blue_k):
    giant(D, w, body, year, {
        "vis": ([[(red, red_factor, 1.0, red_k)], [("f547m", green_factor, 1.0, 0.80)], [("f467m", blue_factor, 1.0, blue_k)]],
                "HST WFC3/UVIS OPAL (%s, F547M, F467M)" % red.upper(), True),
        "nir": ([[("f845m", nir_factor, 1.0, 1.0)]], "HST WFC3/UVIS OPAL (F845M)", True),
    }, edge=20)
    blue = roll_to_signed(fill_poles(opal(D, body, year, "f467m", blue_factor, 20)))
    w.reflectance(body, "uv", blue * 0.5, "derived from the blue filter: the hazes absorb the ultraviolet", False, k=blue_k)


def make_uranus(D, w):
    make_ice_giant(D, w, "uranus", "2014a", "f658n", 0.00127, 0.57, 0.00260, 0.00325, 0.00047, 0.85)


def make_neptune(D, w):
    make_ice_giant(D, w, "neptune", "2016a", "f657n", 0.00414, 0.55, 0.00255, 0.00488, 0.00131, 0.88)


def make_galilean(D, w, body, path, size, signed, mean_vis, nir_ratio, uv_ratio, tint=None, rgb=True):
    if rgb:
        a, ok = gdal_small(path, size[0], size[1], bands=(1, 2, 3))
        pic = np.moveaxis(a, 0, -1) / 255.0
    else:
        a, ok = gdal_small(path, size[0], size[1])
        pic = (a[0] / 255.0)[..., None] * np.ones(3, np.float32)
    ok = ok & (pic.sum(axis=-1) > 0.02)
    pic = fill_nearest(pic, ok, blur=4.0 * size[0] / 4096.0)
    if not signed:
        pic = roll_to_signed(pic)
    vis = lin(pic * 255.0)
    if tint is not None:
        g = lum(vis)[..., None]
        vis = g * np.array(tint, np.float32)[None, None, :]
    vis = scale_to_mean(vis, mean_vis)
    w.reflectance(body, "vis", vis, "Voyager / Galileo mosaic (USGS)", True)
    w.reflectance(body, "nir", derived(vis, nir_ratio, 1.0), "derived from the visible map", False)
    w.reflectance(body, "uv", derived(vis, uv_ratio, 1.2, from_blue=rgb and tint is None), "derived from the visible map", False)


def make_io(D, w, size=(4096, 2048)):
    make_galilean(D, w, "io", os.path.join(D, "bodies/io/galileo_voyager_clrmerge_1km.tif"), size, True, 0.60, 0.95, 0.35)


def make_europa(D, w, size=(4096, 2048)):
    make_galilean(D, w, "europa", os.path.join(D, "bodies/europa/voyager_galileo_500m.tif"), size, False, 0.67, 0.90, 0.45, tint=(1.0, 0.97, 0.90), rgb=False)


def make_ganymede(D, w, size=(4096, 2048)):
    make_galilean(D, w, "ganymede", os.path.join(D, "bodies/ganymede/voyager_galileo_clr_1435m.tif"), size, False, 0.43, 0.90, 0.40)


def make_callisto(D, w, size=(4096, 2048)):
    make_galilean(D, w, "callisto", os.path.join(D, "bodies/callisto/voyager_galileo_1km.tif"), size, False, 0.17, 1.20, 0.55, tint=(1.0, 0.93, 0.85), rgb=False)


def make_titan(D, w, radar=(4096, 2048), surface=True):
    sar = os.path.join(D, "bodies/titan/cassini_sar_hisar_128ppd.tif")
    if not surface:
        if have(sar):
            make_titan_radar(w, sar, radar)
        return
    g, ok = gdal_small(os.path.join(D, "bodies/titan/cassini_iss_938nm_4km.tif"), 4096, 2048)
    g = roll_to_signed(fill_nearest(g[0] / 255.0, ok[0] if ok.ndim == 3 else ok, blur=3.0))
    base = g ** GAMMA
    base = base / float(base.mean())
    w.reflectance("titan", "nir", base * 0.15, "Cassini ISS 938 nm: the surface that shows through the haze", True)
    haze = np.array([0.30, 0.21, 0.10], np.float32)
    vis = haze[None, None, :] * (1.0 + 0.04 * (base - 1.0))[..., None]
    w.reflectance("titan", "vis", vis, "the orange haze, the surface hardly shows", False)
    w.reflectance("titan", "uv", 0.03 * (1.0 + 0.02 * (base - 1.0)), "the haze absorbs the ultraviolet", False)
    if have(sar):
        make_titan_radar(w, sar, radar)
    else:
        skipped("titan", "radar", sar)


def make_titan_radar(w, sar, size):
    # the Cassini RADAR swaths (SAR and HiSAR to T104, about half of Titan); what they did not see takes the mean
    a, ok = gdal_small(sar, size[0], size[1])
    a, ok = roll_to_signed(a[0]), roll_to_signed(ok & (a[0] > 0))
    k = size[0] / 4096.0
    w.reflectance("titan", "radar", fill_unseen(lin(a), ok, reach=6.0 * k, sigma=4.0 * k), "Cassini RADAR SAR / HiSAR mosaic to T104 (USGS); unseen ground at the mean", True)


def fill_unseen(a, ok, reach=12.0, sigma=4.0):
    """What was never observed takes the mean of what was: the nearest observed ground only next to it (fading over `reach`
    pixels, smoothed over `sigma`), so that a hemisphere in the dark is an even grey and not streaks drawn out from the edge of
    the data (a finer copy of a map takes both times as many pixels)."""
    if ok.all():
        return a
    idx = ndimage.distance_transform_edt(~ok, return_distances=False, return_indices=True)
    dist = ndimage.distance_transform_edt(~ok)
    near = a[idx[0], idx[1]]
    modes = ["nearest", "wrap"] + ["nearest"] * (a.ndim - 2)
    near = ndimage.gaussian_filter(near, sigma=(sigma, sigma) + (0,) * (a.ndim - 2), mode=modes)
    mean = a[ok].mean(axis=0)
    t = np.exp(-dist / reach)
    t = t if a.ndim == 2 else t[..., None]
    return np.where(ok if a.ndim == 2 else ok[..., None], a, t * near + (1.0 - t) * mean)


def small_body(D, w, body, path, size, mean, tint, nir_ratio, uv_ratio, note, signed=True, crop=None, flip=False, black=40.0, k=1.0):
    """A grey (or colour) global map of a small airless body: the visible map tinted to the body's colour and scaled to its geometric
    albedo `mean`, the near infrared and the ultraviolet derived from it. A georeferenced TIFF is area averaged by GDAL, its NoData
    left out; a JPEG or PNG is taken as it is (`crop` the map's frame in it: top, bottom, left, right; its black, with the noise of
    the JPEG, is what was not seen). What was never observed takes the mean of what was (`fill_unseen`). `signed`: the map is
    -180..180 east, else 0..360; `flip`: its south is up; `k`: how many times finer than the map this is (a finer copy)."""
    if path.endswith(".tif"):
        a, ok = gdal_small(path, size[0], size[1])
        pic = np.repeat(a[0][..., None], 3, axis=2)
        ok = ok & (a[0] > 5.0)
    else:
        pic = load_picture(path)
        if crop:
            pic = pic[crop[0]:crop[1], crop[2]:crop[3]]
        pic = resize(pic, size[0], size[1])
        ok = ndimage.binary_erosion(ndimage.binary_opening(pic.max(axis=-1) > black, iterations=2), iterations=2)
    if flip:
        pic, ok = pic[::-1], ok[::-1]
    if not signed:
        pic, ok = roll_to_signed(pic), roll_to_signed(ok)
    if tint is None:
        # a colour map: its own colours
        vis = scale_to_mean(fill_unseen(lin(pic), ok, reach=12.0 * k, sigma=4.0 * k), mean)
    else:
        base = fill_unseen(lin(lum(pic)), ok, reach=12.0 * k, sigma=4.0 * k)
        base = base / max(float(base.mean()), 1e-6)
        vis = scale_to_mean(base[..., None] * np.array(tint, np.float32)[None, None, :], mean)
    w.reflectance(body, "vis", vis, note + ("" if tint is None else ", tinted to the colour of the body"), True)
    w.reflectance(body, "nir", derived(vis, nir_ratio, 1.0), "derived from the visible map", False)
    w.reflectance(body, "uv", derived(vis, uv_ratio, 1.2), "derived from the visible map", False)


def usgs(D, body, name):
    return os.path.join(D, "bodies", body, name)


# geometric albedos (visible) and colours of the small bodies; the icy moons of Saturn are close to white, Pluto is reddish tan,
# Iapetus' map is grey (its dark side is reddish brown, its bright side white: the tint is a compromise)
SMALL = {
    "ceres": ("dawn_fc_dlr_global_20ppd.tif", (4096, 2048), 0.090, (1.0, 1.0, 1.03), 1.05, 0.75, "Dawn FC global mosaic (DLR, USGS)", False),
    "vesta": ("dawn_fc_hamo_global_74ppd.tif", (2048, 1024), 0.420, (1.0, 0.95, 0.88), 1.10, 0.55, "Dawn FC HAMO global mosaic (USGS)", True),
    "pluto": ("new_horizons_global_300m.tif", (2048, 1024), 0.520, (1.0, 0.85, 0.70), 1.15, 0.45, "New Horizons LORRI/MVIC global mosaic (USGS); the south was in the dark", False),
    "charon": ("new_horizons_global_300m.tif", (1024, 512), 0.380, (1.0, 0.97, 0.94), 1.05, 0.70, "New Horizons LORRI/MVIC global mosaic (USGS)", True),
    "mimas": ("cassini_pia17214.png", (1024, 512), 0.960, (1.0, 0.99, 0.97), 0.95, 0.80, "Cassini ISS global map (PIA17214)", True),
    "enceladus": ("cassini_global_110m.tif", (1024, 512), 1.000, (0.97, 0.99, 1.0), 0.95, 0.85, "Cassini ISS global mosaic (USGS)", True),
    "tethys": ("cassini_global_293m.tif", (1024, 512), 1.000, (1.0, 0.99, 0.97), 0.95, 0.80, "Cassini ISS global mosaic (USGS)", True),
    "dione": ("cassini_voyager_global_154m.tif", (1024, 512), 0.990, (1.0, 0.99, 0.97), 0.95, 0.80, "Cassini ISS / Voyager global mosaic (USGS)", True),
    "rhea": ("cassini_voyager_global_417m.tif", (1024, 512), 0.950, (1.0, 0.99, 0.97), 0.95, 0.80, "Cassini ISS / Voyager global mosaic (USGS)", True),
    "iapetus": ("cassini_voyager_global_783m.tif", (1024, 512), 0.250, (1.0, 0.90, 0.78), 1.10, 0.55, "Cassini ISS / Voyager global mosaic (USGS)", True),
    "ariel": ("voyager_jpl_1440.jpg", (1024, 512), 0.530, (1.0, 0.99, 0.97), 1.0, 0.75, "Voyager 2 map (JPL Solar System Simulator); the north was in the dark", True),
    "umbriel": ("voyager_jpl_1440.jpg", (1024, 512), 0.260, (1.0, 0.99, 0.97), 1.0, 0.75, "Voyager 2 map (JPL Solar System Simulator); the north was in the dark", True),
    "titania": ("voyager_jpl_1440.jpg", (1024, 512), 0.350, (1.0, 0.98, 0.96), 1.0, 0.75, "Voyager 2 map (JPL Solar System Simulator); the north was in the dark", True),
    "oberon": ("voyager_jpl_1440.jpg", (1024, 512), 0.310, (1.0, 0.97, 0.94), 1.0, 0.75, "Voyager 2 map (JPL Solar System Simulator); the north was in the dark", True),
    "miranda": ("voyager_jpl_1440.jpg", (1024, 512), 0.320, (1.0, 0.99, 0.98), 1.0, 0.75, "Voyager 2 map (JPL Solar System Simulator); the north was in the dark", True),
}


# the relief of the small bodies (their discs are a few pixels to a hundred across at the narrowest view: 2048 pixels round
# them is more than they need): the file, the note, and how its numbers become heights
RELIEF = {
    "ceres": ("dem_dawn_hamo_60ppd.tif", "Dawn FC HAMO DTM (DLR, USGS), the ellipsoid taken off", dict(offset=470000.0, zonal=True)),
    "vesta": ("dem_dawn_hamo_48ppd.tif", "Dawn HAMO DTM (DLR, USGS), the ellipsoid taken off", dict(zonal=True)),
    "pluto": ("dem_new_horizons_300m.tif", "New Horizons global DEM, 300 m (USGS)", {}),
    "charon": ("dem_new_horizons_300m.tif", "New Horizons global DEM, 300 m (USGS)", {}),
    "enceladus": ("dem_cassini_bland_2019.tif", "Cassini ISS shape model topography (Bland et al. 2019, USGS)", dict()),
}


def make_small(name, size=None, relief=None):
    """The maker of a small body; `size` and `relief` other sizes of its map and of its relief (for its finer copies)."""
    def make(D, w):
        f, base, mean, tint, nir, uv, note, signed = SMALL[name]
        # the map of Mimas has no frame of black: only its darkest shadows are that dark
        small_body(D, w, name, usgs(D, name, f), size or base, mean, tint, nir, uv, note, signed=signed, black=3.0 if name == "mimas" else 40.0,
                   k=(size or base)[0] / base[0])
        if name in RELIEF and (size is None or relief is not None):
            rf, rnote, kw = RELIEF[name]
            make_relief(D, w, name, os.path.join("bodies", name, rf), relief or ((2048, 1024) if name != "enceladus" else (720, 360)), rnote, **kw)
    return make


def make_phoebe(D, w, size=(512, 256)):
    # a plot with a frame: the map is inside the blue frame (-180..180 east left to right, 90 to -90)
    small_body(D, w, "phoebe", usgs(D, "phoebe", "cassini_pia07775.jpg"), size, 0.081, (1.0, 0.97, 0.94), 1.05, 0.75,
               "Cassini ISS map (PIA07775)", crop=(164, 1644, 169, 3089))


def make_triton(D, w, size=(1024, 512)):
    # the map of the JPL Solar System Simulator has the south (the polar cap Voyager 2 saw in the sunlight) up
    small_body(D, w, "triton", usgs(D, "triton", "voyager_jpl_1440.jpg"), size, 0.720, None, 1.0, 0.60,
               "Voyager 2 colour map (JPL Solar System Simulator); the north was in the dark", flip=True)


MAKERS = {"sun": make_sun, "mercury": make_mercury, "venus": make_venus, "earth": make_earth, "moon": make_moon, "phobos": make_phobos,
          "deimos": make_deimos, "jupiter": make_jupiter, "io": make_io, "europa": make_europa, "ganymede": make_ganymede,
          "callisto": make_callisto, "saturn": make_saturn, "titan": make_titan, "uranus": make_uranus, "neptune": make_neptune,
          "phoebe": make_phoebe, "triton": make_triton}
MAKERS.update({n: make_small(n) for n in SMALL})

# The finer copies of the maps of the bodies whose discs at the narrowest view of the cameras (one arc second over the widest
# picture, 2048 pixels: a disc of D arc seconds is pi * D * 2048 pixels round) outgrow their maps: the Earth up to 300,000 pixels,
# the Moon 82,000, Mercury 47,000, Ganymede 14,000, Callisto 13,000, Io 9,800, Vesta 9,600, Ceres 9,400, Europa 8,400, Titan
# 6,200, the large moons of Saturn 1,300 to 1,800, and the Sun more than any picture of it (its map is the picture of its disc).
# Each is as fine as that, or as the data on this computer are (never finer than its data, never coarser either: Mercury and
# the Earth's relief need more than their data have, so they keep every pixel of it).
FINE = {
    "earth": lambda D, w: make_earth(D, w, W=16384, fine=True),
    "mercury": lambda D, w: make_mercury(D, w, size=(23040, 11520), relief=(23040, 11520)),
    "moon": lambda D, w: make_moon(D, w, size=(8192, 4096), radar=(11520, 5760), relief=False),
    "sun": lambda D, w: make_sun(D, w, side=4096),
    "io": lambda D, w: make_io(D, w, size=(10240, 5120)),
    "europa": lambda D, w: make_europa(D, w, size=(9216, 4608)),
    "ganymede": lambda D, w: make_ganymede(D, w, size=(11520, 5760)),
    "callisto": lambda D, w: make_callisto(D, w, size=(13312, 6656)),
    "titan": lambda D, w: make_titan(D, w, radar=(8192, 4096), surface=False),
    "ceres": make_small("ceres", size=(7680, 3840), relief=(10240, 5120)),
    "vesta": make_small("vesta", size=(10240, 5120), relief=(10240, 5120)),
    "tethys": make_small("tethys", size=(2048, 1024)),
    "dione": make_small("dione", size=(2048, 1024)),
    "rhea": make_small("rhea", size=(2048, 1024)),
    "iapetus": make_small("iapetus", size=(2048, 1024)),
}


with open(os.path.join(ROOT, "tools", "body_maps.json")) as inventory:
    OUTPUTS = json.load(inventory)


def native_raster(path):
    if not os.path.isfile(path):
        return jxlset.read_array(path)
    info = json.loads(subprocess.check_output(["gdalinfo", "-json", path]))
    with tempfile.TemporaryDirectory(dir=WORK) as tmp:
        target = os.path.join(tmp, "source.tif")
        subprocess.run(["gdal_translate", "-q", "-of", "GTiff", path, target], check=True)
        a = np.asarray(Image.open(target))
    return (a[..., None] if a.ndim == 2 else a), {"nodata": info["bands"][0].get("noDataValue")}


def native_copy(w, body, band, source, nodata, signed=True, zonal=False):
    """Keep the original grid. Work in strips so even Titan needs no global float images or distance transform."""
    e = w.entry(body, band)
    base = w.base.made[body, band][0]
    h, width = source.shape[:2]
    elev = band == "elev"
    shape = (h, width) + base.shape[2:]
    out = np.empty(shape, np.uint16 if elev else np.uint8)
    bx = ((np.arange(width) + 0.5) * base.shape[1] / width).astype(int)

    def strips():
        for start in range(0, h, 128):
            a = source[start:start+128]
            if not signed:
                a = roll_to_signed(a)
            ok = np.isfinite(a).all(axis=2)
            if nodata is not None:
                ok &= (a != nodata).any(axis=2)
            if elev:
                v = a[..., 0].astype(np.float32)
                ok &= np.abs(v) < 1e20
                if zonal:
                    v -= (np.where(ok, v, 0).sum(axis=1) / ok.sum(axis=1).clip(min=1))[:, None]
            else:
                ok &= a.max(axis=2) > 0
                v = lin(a)
                if a.shape[2] == 1:
                    v = v[..., 0]
                elif band != "vis":
                    v = v[..., 2] if band == "uv" else lum(v)
                if band == "uv":
                    v = v ** 1.2
            yield start, v, ok

    if elev:
        lo, hi = e["kmin"], e["kmax"]
        for _, v, ok in strips():
            if ok.any():
                lo = min(lo, float(v[ok].min()))
                hi = max(hi, float(v[ok].max()))
        e["native_min"], e["native_max"] = lo, hi
    else:
        total, count = 0.0, 0
        for _, v, ok in strips():
            total += v[ok].sum(axis=0, dtype=np.float64)
            count += ok.sum()
        if not count:
            raise ValueError("no measured pixels in %s %s" % (body, band))
        scale = np.asarray(e["mean"], np.float32) / np.maximum(total / count, 1e-9)
    for start, v, ok in strips():
        rows = np.arange(start, start + len(v))
        by = ((rows + 0.5) * base.shape[0] / h).astype(int)
        if not elev:
            if v.ndim < base.ndim:
                v = v[..., None]
            v = v * scale
        if not ok.all():
            y, x = np.where(~ok)
            v[y, x] = base[by[y], bx[x]]
        if elev:
            encoded = 65535 * np.clip((v - lo) / (hi - lo), 0, 1)
        else:
            encoded = 255 * np.clip(v / e["rmax"], 0, 1) ** (1 / GAMMA)
        out[start:start+len(v)] = encoded + 0.5
    name = "%s_native_%s.png" % (body, band)
    if not cv2.imwrite(os.path.join(w.out, name), out if out.ndim == 2 else out[..., ::-1]):
        raise IOError("cannot write " + name)
    e["native"] = name


def native_maker(body):
    def make(D, w):
        if body == "earth":
            return make_earth(D, w, W=21600, fine=True, native=True)
        if body == "phoebe":
            return make_phoebe(D, w, (2920, 1480))
        if body == "triton":
            return make_triton(D, w, (1440, 720))
        if body in SMALL and not SMALL[body][0].endswith(".tif"):
            return make_small(body, (5760, 2880) if body == "mimas" else (1440, 720))(D, w)
        os.makedirs(WORK, exist_ok=True)
        bands = OUTPUTS[body]["native"]
        if "vis" in bands or "radar" in bands:
            if body in SMALL:
                filename, signed = SMALL[body][0], SMALL[body][-1]
            else:
                filename, signed = {
                    "io": ("galileo_voyager_clrmerge_1km.tif", True),
                    "europa": ("voyager_galileo_500m.tif", False),
                    "callisto": ("voyager_galileo_1km.tif", False),
                    "titan": ("cassini_sar_hisar_128ppd.tif", False),
                }[body]
            path = usgs(D, body, filename)
            if have(path):
                a, idx = native_raster(path)
                for band in bands:
                    if band != "elev":
                        native_copy(w, body, band, a, idx.get("nodata"), signed)
                del a
        if "elev" in bands:
            filename, _, kw = RELIEF[body]
            path = usgs(D, body, filename)
            if have(path):
                a, idx = native_raster(path)
                native_copy(w, body, "elev", a, idx.get("nodata"), zonal=kw.get("zonal", False))
    return make


NATIVE = {n: native_maker(n) for n, outputs in OUTPUTS.items() if outputs["native"]}


def inputs(out_dir, name):
    root = os.path.join(os.path.dirname(out_dir), name)
    revisions = {}
    for folder, dirs, files in os.walk(root):
        dirs[:] = [d for d in dirs if not d.endswith((".partial", ".tmp"))]
        for f in files:
            if f.endswith((".part", ".partial", ".tmp", ".lock", ".aux.xml")):
                continue
            path = os.path.join(folder, f)
            stat = os.stat(path)
            revisions[os.path.relpath(path, root)] = [stat.st_size, stat.st_mtime_ns]
    return revisions


def complete(name, entry, fine, native):
    tiers = ["file"] + (["fine"] if fine else []) + (["native"] if native else [])
    return all(isinstance(entry.get(band), dict) and entry[band].get(tier)
               for tier in tiers for band in OUTPUTS.get(name, {}).get(tier, []))


RAW = (".tif", ".tiff", ".nc", ".img")
GDAL_HINT = "install the GDAL command-line tools with NetCDF support (Debian/Ubuntu: apt install gdal-bin; Fedora: dnf install gdal; FreeBSD: pkg install gdal; macOS: brew install gdal)"


def gdal_problem(data, names):
    """Why the pictures of these bodies cannot be read, or None: the rasters still in their downloaded form (GeoTIFF, PDS,
    NetCDF; not those stored as JPEG XL sets) are read with GDAL's gdal_translate and gdalinfo, and Akatsuki's NetCDF files
    (Venus) need its NetCDF driver."""
    raw = []
    for n in names:
        for root, _, files in os.walk(os.path.join(data, "bodies", n)):
            raw += [os.path.join(root, f) for f in sorted(files) if f.lower().endswith(RAW)]
    if not raw:
        return None
    missing = [t for t in ("gdal_translate", "gdalinfo") if shutil.which(t) is None]
    if missing:
        return "%s not found, needed to read %d downloaded rasters (%s%s): %s" % (" and ".join(missing), len(raw), os.path.relpath(raw[0], data), ", ..." if len(raw) > 1 else "", GDAL_HINT)
    nc = [f for f in raw if f.lower().endswith(".nc")]
    if nc:
        formats = subprocess.run(["gdalinfo", "--formats"], capture_output=True, text=True).stdout
        if "netcdf" not in formats.lower():
            return "GDAL has no NetCDF driver, needed to read %s: %s" % (os.path.relpath(nc[0], data), GDAL_HINT)
    return None


# The version of what the converter makes: raise it when a change to the shared code above changes the maps, so that --repair
# makes them all again (a change to the maker of one body is noticed by itself, see `recipe`).
BUILD = 2


def read_meta(out_dir):
    """bodies.json of the folder of the maps as a dict; an empty one when it is missing, not JSON or not an object."""
    try:
        with open(os.path.join(out_dir, "bodies.json")) as f:
            meta = json.load(f)
    except (OSError, ValueError):
        return {}
    return meta if isinstance(meta, dict) else {}


def recipe(name, fine, native=False):
    """What the maps of a body are made by: BUILD and the source of its maker (with that of its finer copies when `fine`, and of
    its copies at the full size of the data when `native`) and of its entries in SMALL and RELIEF. Another recipe than the one
    its maps were made by makes them out of date."""
    h = hashlib.sha256(str(BUILD).encode())
    for f in [MAKERS[name]] + ([FINE[name]] if fine and name in FINE else []) + ([NATIVE[name]] if native and name in NATIVE else []):
        h.update(inspect.getsource(f).encode())
    if native:
        h.update(inspect.getsource(native_copy).encode())
    h.update(repr((SMALL.get(name), RELIEF.get(name), OUTPUTS.get(name))).encode())
    return h.hexdigest()[:16]


def stamp(name, fine, native=False):
    """The stamp bodies.json keeps (under "built") for a body whose maps, and finer copies when `fine` and copies at the full
    size of the data when `native`, are all made."""
    return {"recipe": recipe(name, fine, native), "fine": bool(fine), "native": bool(native)}


def expected(fine=True, native=True):
    """The bodies whose maps the converter makes, and whether each gets finer copies (FINE; none with --no-fine) and copies at
    the full size of the data (NATIVE, made with the finer copies; none with --no-fine or --no-native)."""
    return {n: (fine and n in FINE, bool(fine and native and n in NATIVE)) for n in BODIES}


def stale(out_dir, fine=True, native=True):
    """The bodies (of BODIES, in its order) whose maps in `out_dir` are missing, incomplete or out of date: no entry or no stamp
    in bodies.json (an older or an interrupted conversion), another recipe, finer copies or copies at the full size of the data
    that are wanted and were not made (--no-fine, --no-native), or a file that an entry names (a map, its finer copy or its copy
    at the full size) that is not there as the PNG file or its JPEG XL set."""
    meta = read_meta(out_dir)
    bodies = meta.get("bodies") if isinstance(meta.get("bodies"), dict) else {}
    stamps = meta.get("built") if isinstance(meta.get("built"), dict) else {}
    todo = []
    for name, (want_fine, want_native) in expected(fine, native).items():
        entry, made = bodies.get(name), stamps.get(name)
        ok = isinstance(entry, dict) and entry and isinstance(made, dict) and made.get("fine") in (True, False)
        ok = ok and made.get("native", False) in (True, False)
        ok = ok and made.get("recipe") == recipe(name, made["fine"], made.get("native", False))
        ok = ok and (made["fine"] or not want_fine) and (made.get("native", False) or not want_native)
        ok = ok and complete(name, entry, made["fine"], made.get("native", False))
        ok = ok and made.get("inputs") == inputs(out_dir, name)
        maps = entry.values() if ok else []
        ok = ok and all(isinstance(m, dict) and isinstance(m.get("file"), str) for m in maps)
        files = [m[k] for m in maps if ok for k in ("file", "fine", "native") if k in m]
        ok = ok and all(isinstance(f, str) and f and os.path.basename(f) == f and jxlset.present(os.path.join(out_dir, f)) for f in files)
        if not ok:
            todo.append(name)
    return todo


def main():
    global WORK
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--data", default=DATA)
    ap.add_argument("--no-fine", action="store_true", help="make only the maps, not their finer copies (%s)" % ", ".join(sorted(FINE)))
    ap.add_argument("--no-native", action="store_true", help="make no copies at the full size of the data (%s)" % ", ".join(sorted(NATIVE)))
    ap.add_argument("--repair", action="store_true", help="make only the bodies whose maps are missing, incomplete or out of date")
    ap.add_argument("bodies", nargs="*")
    args = ap.parse_args()
    WORK = os.path.join(os.path.abspath(args.data), "_work")
    names = args.bodies or BODIES
    bad = [n for n in names if n not in MAKERS]
    if bad:
        sys.exit("unknown body: %s (one of %s)" % (", ".join(bad), " ".join(BODIES)))
    if args.repair:
        todo = stale(os.path.join(args.data, "bodies", "maps"), fine=not args.no_fine, native=not args.no_native)
        names = [n for n in names if n in todo]
        print("the maps of the bodies are all made and up to date" if not names else "to make (missing, incomplete or out of date): " + " ".join(names))
    problem = gdal_problem(args.data, names)
    if problem:
        sys.exit(problem)
    w = Writer(os.path.join(args.data, "bodies", "maps"))
    for n in names:
        print(n)
        w.made.clear()
        revision = inputs(w.out, n)
        MAKERS[n](args.data, w)
        fine = n in FINE and not args.no_fine
        if fine:
            FINE[n](args.data, FineWriter(w))
        native = not args.no_fine and n in NATIVE and not args.no_native
        if native:
            NATIVE[n](args.data, NativeWriter(w))
        built = dict(stamp(n, fine, native), inputs=revision) if complete(n, w.meta[n], fine, native) else None
        w.save_meta({n: built})
    # the maps are pictures like any other raster: stored as JPEG XL (lossy; the temperature maps lossless), the PNG deleted
    stored = jxlset.convert_data(os.path.abspath(args.data), "bodies/maps/")
    if stored is None:
        print("the maps stay PNG files: storing them as JPEG XL needs the game (make release) and the libjxl tools (marsrover convert-data)")
    elif not stored:
        sys.exit("the maps could not all be stored as JPEG XL (their PNG files are kept): see above")


if __name__ == "__main__":
    main()
