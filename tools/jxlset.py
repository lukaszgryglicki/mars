#!/usr/bin/env python3
"""Read the JPEG XL sets that `marsrover convert-data` makes of the rasters in the data folder (src/mosaic.rs describes them).

A raster dir/name.tif (or .png .jpg .fits .exr) that has been converted lives in the folder dir/name.jxlset/: index.json, which
is written last and says "complete": true, and the tiles q.jxl (or q_NW.jxl, q_NW_SE.jxl ... when the picture was cut in
quarters, and the quarters in quarters, to fit the memory of the conversion). The original is deleted once its set has been
proven to give it back (every sample for the data, within bounds for the pictures), so the tools ask `present()`, not the
file.

What the tools use:
  present(path)          the raster is there, as the file or as a whole set that was made from a file of that name
  whole(path)            (folder, index) of the set of a raster when it is whole, else None
  read_array(path)       the samples of a converted raster (or a window of it) as a numpy array
  as_file(path)          the file itself, or a JPEG or FITS file made again from its set, byte for byte
  manifest_fields(path)  what MANIFEST.tsv records of a set

Only the standard library is needed, except numpy for read_array. The libjxl tool djxl does the decoding.
"""
import array
import contextlib
import hashlib
import json
import os
import shutil
import subprocess
import tempfile

SUFFIX = ".jxlset"
FORMAT = 1
FITS_HEADER = "fits_header.txt"
FITS_BLOCK = 2880


def set_dir(path):
    """The folder of the set of a raster: its path with the extension replaced (name.tif -> name.jxlset)."""
    return os.path.splitext(path)[0] + SUFFIX


def tile_name(depth, i, j):
    """The tile in column i and row j of a grid of 2^depth x 2^depth: q, then NW, NE, SW or SE for every level."""
    name = "q"
    for k in range(depth - 1, -1, -1):
        name += "_" + ("N" if (j >> k) & 1 == 0 else "S") + ("W" if (i >> k) & 1 == 0 else "E")
    return name + ".jxl"


def bounds(length, n):
    """Where the n runs that make up `length` begin, and `length` at the end (the cut of src/mosaic.rs)."""
    return [k * length // n for k in range(n + 1)]


def whole(path):
    """(folder, index) of the set of a raster, or of a set folder, when it is whole: complete, with every tile there and of the
    size it was made with. None for anything else (no set, a conversion that was interrupted, a tile that is gone). An original
    that is still there must be the file the set was made from (its size, and the time of its last change when the set
    recorded it; a set that did not must be younger than the file): a newer file is the raster, not the set (src/mosaic.rs)."""
    d = path if path.rstrip("/").endswith(SUFFIX) else set_dir(path)
    try:
        with open(os.path.join(d, "index.json")) as f:
            idx = json.load(f)
        if idx["format"] != FORMAT or idx["complete"] is not True:
            return None
        src = idx["source"]
        if (not isinstance(src, dict) or not isinstance(src.get("name"), str)
                or type(src.get("bytes")) is not int or src["bytes"] <= 0):
            return None
        depth, tiles = idx["depth"], idx["tiles"]
        if type(depth) is not int or not 0 <= depth <= 31:
            return None
        n = 1 << depth
        if len(tiles) != n * n or min(idx["width"], idx["height"]) < n:
            return None
        for j in range(n):
            for i in range(n):
                if os.path.getsize(os.path.join(d, tile_name(depth, i, j))) != tiles[j * n + i][0]:
                    return None
        if d != path and os.path.isfile(path):
            st = os.stat(path)
            if src.get("name") != os.path.basename(path) or st.st_size != src["bytes"]:
                return None
            if "mtime_ns" in src:
                if st.st_mtime_ns != src["mtime_ns"]:
                    return None
            elif st.st_mtime_ns > os.stat(os.path.join(d, "index.json")).st_mtime_ns:
                return None
        return d, idx
    except (OSError, ValueError, KeyError, TypeError, IndexError):
        return None


def present(path):
    """Whether the raster is there: as the file, or as a whole set made from a file of that name (the file may be gone: it is
    deleted when its set has been proven good)."""
    if os.path.isfile(path) and os.path.getsize(path) > 0:
        return True
    w = whole(path)
    return w is not None and w[1]["source"]["name"] == os.path.basename(path)


def tool(name):
    path = shutil.which(name) or next((p for p in ("/usr/local/bin/" + name, "/opt/homebrew/bin/" + name, "/usr/bin/" + name) if os.path.isfile(p)), None)
    if path is None:
        raise RuntimeError("%s (the libjxl tools) is needed to read a JPEG XL set" % name)
    return path


def parse_pam(b):
    """The picture of a PAM file (what djxl writes): an array (height, width, channels) of uint8, or big-endian uint16."""
    import numpy as np
    end = b.index(b"ENDHDR\n") + 7
    lines = b[:end].decode("ascii").splitlines()
    if not lines or lines[0] != "P7":
        raise ValueError("not a PAM picture")
    f = {}
    for line in lines[1:]:
        key, _, value = line.partition(" ")
        f[key] = value
    w, h, depth, maxval = int(f["WIDTH"]), int(f["HEIGHT"]), int(f["DEPTH"]), int(f["MAXVAL"])
    if maxval not in (255, 65535):
        raise ValueError("a PAM picture of %d levels" % maxval)
    a = np.frombuffer(b, dtype=">u2" if maxval == 65535 else "u1", count=w * h * depth, offset=end)
    return a.reshape(h, w, depth)


def decode_tile(path):
    r = subprocess.run([tool("djxl"), path, "-", "--output_format", "pam", "--num_threads=1", "--quiet"], capture_output=True)
    if r.returncode != 0:
        raise ValueError("djxl cannot decode " + path)
    return parse_pam(r.stdout)


def read_array(path, rect=None):
    """The samples of a converted raster as a numpy array (height, width, channels) of the type of the original: uint8, uint16
    or int16 (a 16 bit signed raster has its offset taken off again). `rect` = (x0, y0, width, height) reads only that window.
    The pixels of a lossy set that were without data are given the no-data value again, and a pixel with data is never given
    it (it is made one step brighter), as the game's reader does. Returns (array, index)."""
    import numpy as np
    w = whole(path)
    if w is None:
        raise ValueError("%s has no whole JPEG XL set" % path)
    d, idx = w
    width, height, channels, bits = idx["width"], idx["height"], idx["channels"], idx["bits"]
    if bits not in (8, 16) or idx["sample_format"] not in (1, 2) or not 1 <= channels <= 4:
        raise ValueError("%s: samples of %d bits of format %d are not read as an array (a JPEG or a FITS picture is read with as_file())" % (path, bits, idx["sample_format"]))
    x0, y0, rw, rh = rect or (0, 0, width, height)
    if rw <= 0 or rh <= 0 or x0 < 0 or y0 < 0 or x0 + rw > width or y0 + rh > height:
        raise ValueError("the window is not inside the raster")
    signed = bits == 16 and idx["sample_format"] == 2
    out = np.zeros((rh, rw, channels), np.int16 if signed else (np.uint16 if bits == 16 else np.uint8))
    depth, offset, lossy = idx["depth"], idx["offset"], idx["kind"] == "lossy"
    nodata = idx.get("nodata")
    missing = int(nodata) if lossy and bits == 8 and nodata is not None and float(nodata).is_integer() and 0 <= nodata <= 255 else None
    n = 1 << depth
    bx, by = bounds(width, n), bounds(height, n)
    for j in range(n):
        for i in range(n):
            cx0, cx1 = max(x0, bx[i]), min(x0 + rw, bx[i + 1])
            cy0, cy1 = max(y0, by[j]), min(y0 + rh, by[j + 1])
            if cx0 >= cx1 or cy0 >= cy1:
                continue
            a = decode_tile(os.path.join(d, tile_name(depth, i, j)))
            if a.shape[:2] != (by[j + 1] - by[j], bx[i + 1] - bx[i]) or a.shape[2] not in (channels, channels + 1):
                raise ValueError("%s: tile %s is not the picture the index describes" % (path, tile_name(depth, i, j)))
            px = a[..., :channels]
            if bits == 16:
                px = px.astype(np.int32) - offset
                px = px.astype(np.int16 if signed else np.uint16)
            else:
                px = px.copy()
                valid = a[..., channels] != 0 if a.shape[2] > channels else None
                # the decoded tile is let go before the masks are made: a tile can be a thousand million pixels
                a = None
                if valid is not None:
                    np.copyto(px, np.uint8(int(nodata or 0)), where=~valid[..., None])
                if missing is not None:
                    clash = (px == missing).all(axis=2) if valid is None else valid & (px == missing).all(axis=2)
                    px[clash, 0] = 254 if missing == 255 else missing + 1
            out[cy0 - y0:cy1 - y0, cx0 - x0:cx1 - x0] = px[cy0 - by[j]:cy1 - by[j], cx0 - bx[i]:cx1 - bx[i]]
    return out, idx


def read_pfm_rows(path):
    """The samples of a grey PFM picture (what djxl writes for a floating point picture) as big-endian 32 bit floats, the top
    row first (as FITS has them), and the width and the height."""
    with open(path, "rb") as f:
        data = f.read()
    head = data.split(b"\n", 3)
    if len(head) != 4 or head[0] != b"Pf":
        raise ValueError("not a grey PFM picture")
    w, h = (int(v) for v in head[1].split())
    scale, body = float(head[2]), head[3]
    if w <= 0 or h <= 0 or len(body) != w * h * 4:
        raise ValueError("the PFM picture does not have the size its header says")
    rows = b"".join(body[k * w * 4:(k + 1) * w * 4] for k in range(h - 1, -1, -1))
    if scale < 0:
        swapped = array.array("I")
        if swapped.itemsize != 4:
            raise ValueError("this Python has no 32 bit unsigned type")
        swapped.frombytes(rows)
        swapped.byteswap()
        rows = swapped.tobytes()
    return rows, w, h


def restore(path, out):
    """Writes the original file of a converted JPEG or FITS picture again, byte for byte, to `out`."""
    w = whole(path)
    if w is None:
        raise ValueError("%s has no whole JPEG XL set" % path)
    d, idx = w
    ext = os.path.splitext(idx["source"]["name"])[1].lower()
    tile = os.path.join(d, tile_name(0, 0, 0))
    tmp = out + ".part"
    try:
        if ext in (".jpg", ".jpeg"):
            # djxl takes the kind of file from the name
            subprocess.run([tool("djxl"), tile, tmp + ".jpg", "--quiet"], check=True, capture_output=True)
            os.replace(tmp + ".jpg", out)
        elif ext in (".fits", ".fit", ".fts"):
            subprocess.run([tool("djxl"), tile, tmp + ".pfm", "--quiet"], check=True, capture_output=True)
            rows, _, _ = read_pfm_rows(tmp + ".pfm")
            with open(os.path.join(d, FITS_HEADER), "rb") as f:
                body = f.read() + rows
            with open(tmp, "wb") as f:
                f.write(body + b"\0" * (-len(body) % FITS_BLOCK))
            os.replace(tmp, out)
        else:
            raise ValueError("only a JPEG or a FITS picture is made again as the file it was (not %s)" % ext)
    except subprocess.CalledProcessError as e:
        raise ValueError("djxl failed on %s: %s" % (tile, e.stderr.decode("utf-8", "replace").strip())) from None
    finally:
        for p in (tmp, tmp + ".jpg", tmp + ".pfm"):
            with contextlib.suppress(OSError):
                os.remove(p)


@contextlib.contextmanager
def as_file(path, work=None):
    """The file at `path` when there is one; when only its set is there, the JPEG or FITS file made from it again, in a scratch
    folder (`work`, or one of the system's) that is removed when the block ends."""
    if os.path.isfile(path) or whole(path) is None:
        yield path
        return
    if work:
        os.makedirs(work, exist_ok=True)
    scratch = tempfile.mkdtemp(prefix="jxlset_", dir=work)
    try:
        out = os.path.join(scratch, os.path.basename(path))
        restore(path, out)
        yield out
    finally:
        shutil.rmtree(scratch, ignore_errors=True)


def manifest_fields(path):
    """(bytes of the tiles, sha256 of index.json, a note) of the whole set of a raster, as MANIFEST.tsv records them."""
    w = whole(path)
    if w is None:
        raise ValueError("%s has no whole JPEG XL set" % path)
    d, idx = w
    h = hashlib.sha256()
    with open(os.path.join(d, "index.json"), "rb") as f:
        h.update(f.read())
    size = sum(t[0] for t in idx["tiles"])
    src = idx["source"]
    note = "converted from %s (%d B) by marsrover convert-data: JPEG XL %s, %d tile%s" % (
        src["name"], src["bytes"], idx["kind"], len(idx["tiles"]), "" if len(idx["tiles"]) == 1 else "s")
    return size, h.hexdigest(), note


def tools_available():
    """Whether the libjxl tools that the conversion and the reading need are there."""
    try:
        return bool(tool("cjxl") and tool("djxl"))
    except RuntimeError:
        return False


def marsrover():
    """The game, which does the conversion: $MARSROVER, the build in this repository, or one on the PATH."""
    root = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    for path in (os.environ.get("MARSROVER"), os.path.join(root, "target", "release", "marsrover"),
                 os.path.join(root, "target", "debug", "marsrover"), shutil.which("marsrover")):
        if path and os.path.isfile(path) and os.access(path, os.X_OK):
            return path
    return None


def convert_data(data, *patterns):
    """Runs `marsrover convert-data` on the rasters of the data folder whose path contains one of `patterns`: each is stored as a
    JPEG XL set and its original is deleted once the set is proven to give it back. True when it is done, False when it failed
    (the originals are kept), None when it cannot be run (no build of the game, or no libjxl tools)."""
    exe = marsrover()
    if exe is None or not tools_available():
        return None
    return subprocess.run([exe, "convert-data", "--data", data, *patterns]).returncode == 0


def sky_fetch(data):
    """Runs `marsrover sky-fetch`: the coarse tiles of the surveys of the infrared, ultraviolet, thermal and radio sky that the game
    keeps (data/sky/hips). True when they are all there, False when some failed, None when it cannot be run (no build of the game,
    or no libjxl tools)."""
    exe = marsrover()
    if exe is None or not tools_available():
        return None
    return subprocess.run([exe, "sky-fetch", "--data", data]).returncode == 0
