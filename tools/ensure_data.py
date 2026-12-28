#!/usr/bin/env python3
"""Install or repair the game data, including the tiles acquired during play."""
import argparse
import concurrent.futures
import fcntl
import hashlib
import importlib
import json
import math
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile

import fetch_data as fetch
import jxlset


def prerequisites():
    missing = []
    for package in ("numpy", "scipy.ndimage", "cv2", "PIL.Image"):
        try:
            importlib.import_module(package)
        except (ImportError, OSError) as exc:
            missing.append(f"{package} ({exc})")
    for tool in ("cjxl", "djxl", "curl", "gdal_translate", "gdalinfo"):
        if not shutil.which(tool):
            missing.append(tool)
    if not jxlset.marsrover():
        missing.append("marsrover (make release)")
    if missing:
        raise RuntimeError("missing prerequisites for %s: %s. See README, Requirements." %
                           (sys.executable, ", ".join(missing)))


class Damaged(ValueError):
    pass


def decode(tile):
    result = subprocess.run([jxlset.tool("djxl"), str(tile), "--disable_output", "--quiet", "--num_threads=1"],
                            stderr=subprocess.PIPE, text=True)
    if result.returncode:
        reason = f"djxl failed ({result.returncode}) on {tile}: {result.stderr.strip()}"
        if result.returncode < 0 or "option" in result.stderr.lower() or "argument" in result.stderr.lower():
            raise RuntimeError(reason)
        raise Damaged(reason)


def verify_set(path, previous, jobs):
    whole = jxlset.whole(str(path))
    if not whole:
        raise Damaged(f"{path} is incomplete")
    folder, index = whole
    folder = Path(folder)
    source = index.get("source")
    if not isinstance(source, dict) or source.get("name") != path.name or not source.get("bytes"):
        raise Damaged(f"{folder} has the wrong source")
    sidecars = [folder / "index.json"]
    if path.suffix == ".fits":
        sidecars.append(folder / jxlset.FITS_HEADER)
    if path.suffix == ".exr" and index.get("bits") == 8:
        sidecars.append(folder / "tone.json")
    if path.name.endswith("_quarter.png"):
        sidecars.extend([folder / "quarter_of.json", folder / "tone.json"])
    for f in sidecars:
        if not f.is_file() or not f.stat().st_size:
            raise Damaged(f"missing {f}")
        if f.suffix == ".json" and f.name != "index.json":
            try:
                json.loads(f.read_bytes())
            except ValueError as exc:
                raise Damaged(f"invalid {f}") from exc
    n = 1 << index["depth"]
    tiles = [folder / jxlset.tile_name(index["depth"], x, y) for y in range(n) for x in range(n)]
    digest = hashlib.sha256()
    for f in sidecars + tiles:
        digest.update(bytes.fromhex(fetch.sha256(f)))
    record = [fetch.sha256(sidecars[0]), digest.hexdigest()]
    if previous and previous[0] == record[0]:
        if previous != record:
            raise Damaged(f"content changed under the same index in {folder}")
        return record
    workers = min(jobs, len(tiles)) if index["width"] * index["height"] // len(tiles) < 16_000_000 else 1
    fetch.log(f"decoding {len(tiles)} tiles of {folder.name}")
    with concurrent.futures.ThreadPoolExecutor(workers) as pool:
        for _ in pool.map(decode, tiles):
            pass
    return record


def check_raw(path, record):
    size = path.stat().st_size
    if not size or record != [str(size), fetch.sha256(path)]:
        raise Damaged(f"{path}: missing or mismatched local size/SHA-256")
    if path.suffix == ".json":
        try:
            json.loads(path.read_bytes())
        except ValueError as exc:
            raise Damaged(f"{path}: invalid JSON") from exc


class Ensure:
    def __init__(self, args):
        self.root = Path(args.data).resolve()
        self.work = self.root / "_work"
        self.work.mkdir(parents=True, exist_ok=True)
        self.jobs, self.conns = args.jobs, args.conns
        self.offline = os.environ.get("MARS_OFFLINE", "") not in ("", "0")
        self.receipt = self.root / "verified.json"
        self.backup = None
        self.verified = {}
        fetch.DATA = str(self.root)

    def run(self, cmd, *args):
        subprocess.run([jxlset.marsrover(), cmd, "--data", str(self.root), *args], check=True)

    def load_receipt(self):
        if not self.receipt.is_file():
            return
        try:
            records = json.loads(self.receipt.read_bytes())
        except ValueError as exc:
            fetch.log(f"{self.receipt}: {exc}")
            records = None
        valid = isinstance(records, dict)
        if valid:
            for name, value in records.items():
                if name == "ctx":
                    if not isinstance(value, list):
                        valid = False
                        continue
                    tiles = [t for t in value if isinstance(t, str) and re.fullmatch(r"E-?\d{3}_N-?\d{2}", t)]
                    self.verified[name] = tiles
                    valid &= len(tiles) == len(value)
                    continue
                single = name in ("stars", "overview")
                hashes = [value] if single else value
                if isinstance(hashes, list) and len(hashes) == (1 if single else 2) and all(
                        isinstance(h, str) and re.fullmatch(r"[a-f0-9]{64}", h) for h in hashes):
                    self.verified[name] = value
                else:
                    valid = False
        if not valid:
            fetch.log("damaged verification records, rechecking affected files")
            self.backup_file(self.receipt)
            self.save()

    def save(self):
        tmp = self.work / "verified.json.tmp"
        tmp.write_text(json.dumps(self.verified, sort_keys=True, indent=1) + "\n")
        tmp.replace(self.receipt)

    def backup_file(self, path):
        if not path.exists():
            return None
        if not self.backup:
            self.backup = Path(tempfile.mkdtemp(prefix="replaced-", dir=self.work))
        dest = self.backup / path.relative_to(self.root)
        dest.parent.mkdir(parents=True, exist_ok=True)
        fetch.log(f"preserving {path} in {dest}")
        path.rename(dest)
        return dest

    def install(self, path, fresh):
        saved = self.backup_file(path)
        path.parent.mkdir(parents=True, exist_ok=True)
        try:
            fresh.rename(path)
        except BaseException:
            if saved:
                saved.rename(path)
            raise

    def check_set(self, path, reset=False):
        key = str(path.relative_to(self.root))
        record = verify_set(path, None if reset else self.verified.get(key), self.jobs)
        self.verified[key] = record

    def replace_source(self, url, rel, refresh=False):
        if self.offline:
            raise RuntimeError(f"{rel} needs a download, MARS_OFFLINE is set")
        path = self.root / rel
        incoming = self.work / "ensure-downloads"
        fresh = incoming / rel
        incoming.mkdir(exist_ok=True)
        fetch.DATA = str(incoming)
        try:
            if fresh.is_file():
                try:
                    check_raw(fresh, fetch.records().get(rel))
                except Damaged as exc:
                    fetch.log(str(exc))
                    self.backup_file(fresh)
            if (url, rel) in fetch.SMALL:
                fetch.fetch_small(url, rel)
            else:
                fetch.fetch(url, rel, self.conns)
            record = fetch.records().get(rel)
            check_raw(fresh, record)
            fetch.check_type(str(fresh), rel)
            if refresh and path.exists() and fetch.sha256(path) == record[1]:
                fresh.unlink()
                return
            if fresh.suffix == ".csv" and b"," not in fresh.read_bytes().split(b"\n", 1)[0]:
                raise Damaged(f"{fresh}: invalid CSV")
            if fresh.suffix == ".bsp":
                with fresh.open("rb") as source:
                    if source.read(7) != b"DAF/SPK":
                        raise Damaged(f"{fresh}: invalid ephemeris")
        finally:
            fetch.DATA = str(self.root)
        self.install(path, fresh)
        with (self.root / "MANIFEST.tsv").open("a") as out:
            out.write("\t".join([fetch.utc(), rel, *record, url]) + "\n")
        if path.suffix in fetch.CONVERTIBLE:
            self.backup_file(path.with_suffix(".jxlset"))
        if rel == "sky/athyg_40.csv.gz":
            self.backup_file(self.root / "sky/stars.bin")

    def source(self, url, rel):
        path = self.root / rel
        manifest = fetch.records()
        if path.is_file():
            try:
                check_raw(path, manifest.get(rel))
            except Damaged as exc:
                fetch.log(str(exc))
                self.replace_source(url, rel)
            else:
                if rel.startswith("objects/") and not self.offline:
                    self.replace_source(url, rel, refresh=True)
        else:
            try:
                if path.suffix not in fetch.CONVERTIBLE:
                    raise Damaged(f"{rel}: missing")
                name = str(Path(rel).with_suffix(".jxlset"))
                if not jxlset.whole(str(path)):
                    raise Damaged(f"{name}: missing or incomplete")
                size, digest, _ = jxlset.manifest_fields(str(path))
                if name in manifest and manifest[name] != [str(size), digest]:
                    raise Damaged(f"{name}: index changed")
                if rel in manifest and str(jxlset.whole(str(path))[1]["source"]["bytes"]) != manifest[rel][0]:
                    raise Damaged(f"{name}: wrong original size")
                self.check_set(path)
                if name not in manifest:
                    fetch.note_manifest(rel)
                return
            except (Damaged, KeyError, TypeError) as exc:
                fetch.log(str(exc))
                self.replace_source(url, rel)
        if path.suffix in fetch.CONVERTIBLE:
            if not fetch.convert(rel):
                raise RuntimeError(f"conversion failed for {rel}")
            if not path.exists():
                self.check_set(path, reset=True)

    def sky(self):
        for _, rel in fetch.FILES:
            if not rel.endswith(".exr"):
                continue
            parent = (self.root / rel).with_suffix(".jxlset")
            if not (parent / "tone.json").is_file():
                continue
            quarter = parent.with_name(parent.stem + "_quarter.png")
            folder = quarter.with_suffix(".jxlset")
            try:
                if not fetch.names_revision(str(folder)):
                    raise Damaged(f"{folder}: missing or stale")
                self.check_set(quarter)
            except Damaged as exc:
                fetch.log(str(exc))
                if folder.exists() and not (folder / "quarter_of.json").is_file() and not (folder / "tone.json").is_file():
                    raise RuntimeError(f"cannot identify owner of {folder}") from exc
                self.backup_file(folder)
                self.run("convert-data", str(folder.relative_to(self.root)))
                if not fetch.names_revision(str(folder)):
                    raise RuntimeError(f"failed to rebuild {folder}")
                self.check_set(quarter, reset=True)
        small = self.root / "sky/milkyway_4k.png"
        if small.with_suffix(".jxlset").exists():
            try:
                self.check_set(small)
            except Damaged as exc:
                fetch.log(str(exc))
                self.backup_file(small.with_suffix(".jxlset"))
        stars = self.root / "sky/stars.bin"
        if stars.is_file() and self.verified.get("stars") not in (None, fetch.sha256(stars)):
            self.backup_file(stars)
        self.run("prepare-sky")
        self.verified["stars"] = fetch.sha256(stars)
        if small.is_file():
            self.run("convert-data", "sky/milkyway_4k.png")
        self.check_set(small)
        self.run("sky-fetch", "--verify" if self.offline else "--repair", "--jobs", str(self.jobs))

    def bodies(self):
        maps = self.root / "bodies/maps"
        inventory = json.loads(Path(__file__).with_name("body_maps.json").read_bytes())
        if not fetch.make_body_maps():
            raise RuntimeError("body repair failed")
        for name, levels in inventory.items():
            files = [maps / f"{name}{'' if level == 'file' else '_' + level}_{band}.png"
                     for level, bands in levels.items() for band in bands]
            try:
                for path in files:
                    self.check_set(path)
            except Damaged as exc:
                fetch.log(str(exc))
                self.backup_file(path.with_suffix(".jxlset"))
                if not fetch.make_body_maps():
                    raise RuntimeError(f"cannot rebuild {name}") from exc
                for path in files:
                    self.check_set(path, reset=True)

    def ensure(self):
        self.load_receipt()
        fetch.log(f"checking {self.root}")
        for url, rel in fetch.FILES + fetch.SMALL:
            self.source(url, rel)
            self.save()
        if fetch.audit(fetch.FILES + fetch.SMALL):
            raise RuntimeError("source audit failed")
        self.sky()
        self.save()
        overview = self.root / "overview/overview_v1.bin"
        previous = self.verified.get("overview")
        rebuild = previous and overview.is_file() and previous != fetch.sha256(overview)
        self.run("prepare-overview", "--verify", *(["--rebuild"] if rebuild else []))
        self.verified["overview"] = fetch.sha256(overview)
        self.bodies()
        self.save()
        installed = self.root / "ctx"
        names = {p.name for p in installed.glob("E*_N*") if re.fullmatch(r"E-?\d{3}_N-?\d{2}", p.name)}
        for name in self.verified.get("ctx", []):
            if not isinstance(name, str) or not re.fullmatch(r"E-?\d{3}_N-?\d{2}", name):
                raise Damaged(f"invalid CTX tile name in {self.receipt}")
            names.add(name)
        self.verified["ctx"] = sorted(names)
        self.save()
        self.run("ctx-fetch", "--repair", "all-places", *sorted(n for n in names if not (installed / n).exists()))
        self.run("check-data", "--all")
        fetch.log("all data checks complete")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--data", default=fetch.DATA)
    parser.add_argument("--jobs", type=int, default=4)
    parser.add_argument("--conns", type=int, default=12)
    parser.add_argument("--memory-cap", type=float)
    args = parser.parse_args()
    if args.jobs < 1 or args.conns < 1:
        parser.error("--jobs and --conns must be positive")
    if args.memory_cap is not None:
        if not math.isfinite(args.memory_cap) or args.memory_cap < 1:
            parser.error("--memory-cap must be at least 1 GB")
        os.environ["MARS_MEMORY_CAP"] = str(args.memory_cap)
    os.environ.setdefault("OPENBLAS_NUM_THREADS", "1")
    os.environ.setdefault("OMP_NUM_THREADS", "1")
    try:
        prerequisites()
        task = Ensure(args)
        with (task.work / "ensure-data.lock").open("a") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            task.ensure()
    except (OSError, ValueError, RuntimeError, subprocess.CalledProcessError) as exc:
        print(f"ensure-data failed: {exc}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
