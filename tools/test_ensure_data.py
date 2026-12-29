import json
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import types
import unittest
from unittest.mock import patch

import ensure_data as ensure
import fetch_data as fetch
import jxlset


class Maintenance(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.addCleanup(setattr, fetch, "DATA", fetch.DATA)
        self.root = Path(folder.name)
        self.task = ensure.Ensure(types.SimpleNamespace(data=self.root, jobs=2, conns=1))
        self.task.offline = False

    @unittest.skipUnless(shutil.which("curl"), "needs curl")
    def test_exact_repair_under_custom_root_after_equal_size_damage(self):
        server = self.root / "source"
        server.write_bytes(b'{"new":1}')
        rel = "catalog/test.json"
        entry = (server.as_uri(), rel)
        with patch.object(fetch, "SMALL", [entry]):
            self.task.source(*entry)
            path = self.root / rel
            self.assertEqual(path.read_bytes(), server.read_bytes())
            path.write_bytes(b'{"bad":1}')
            self.task.source(*entry)
            self.assertEqual(path.read_bytes(), server.read_bytes())
            self.assertEqual((self.task.backup / rel).read_bytes(), b'{"bad":1}')
            server.unlink()
            self.task.source(*entry)
            self.assertEqual(fetch.audit([entry]), 0)
            path.write_bytes(b'{"bad":2}')
            with self.assertRaises(subprocess.CalledProcessError):
                self.task.source(*entry)
            self.assertEqual(path.read_bytes(), b'{"bad":2}')

    def test_failed_install_keeps_original(self):
        path = self.root / "catalog.json"
        path.write_bytes(b"old")
        with self.assertRaises(FileNotFoundError):
            self.task.install(path, self.root / "missing")
        self.assertEqual(path.read_bytes(), b"old")

    def test_damaged_receipt_rechecks_files_and_keeps_good_nonpresets(self):
        records = {"ctx": ["E-004_N-04", "..", 2], "bad": [], "valid": ["a" * 64, "b" * 64]}
        self.task.receipt.write_text(json.dumps(records))
        self.task.load_receipt()
        self.assertEqual(self.task.verified, {"ctx": ["E-004_N-04"], "valid": records["valid"]})
        self.assertEqual(json.loads((self.task.backup / "verified.json").read_bytes()), records)
        self.assertEqual(json.loads(self.task.receipt.read_bytes()), self.task.verified)

    def test_torn_receipt_preserved_and_rebuilt(self):
        self.task.receipt.write_bytes(b'{"unfinished":')
        self.task.load_receipt()
        self.assertEqual(self.task.verified, {})
        self.assertEqual((self.task.backup / "verified.json").read_bytes(), b'{"unfinished":')

    def test_recorded_nonpreset_tile_is_requested_even_if_absent(self):
        self.task.verified["ctx"] = ["E-004_N-04"]
        path = self.root / "ctx" / "E012_N16"
        path.mkdir(parents=True)
        (self.root / "overview").mkdir()
        (self.root / "overview/overview_v1.bin").write_bytes(b"map")
        with patch.object(fetch, "FILES", []), patch.object(fetch, "SMALL", []), \
                patch.object(self.task, "sky"), patch.object(self.task, "bodies"), patch.object(self.task, "run") as run:
            self.task.ensure()
            self.assertEqual([x.args for x in run.call_args_list],
                             [("prepare-overview", "--verify"), ("ctx-fetch", "--repair", "all-places", "E-004_N-04"),
                              ("check-data", "--all")])
            self.assertEqual(json.loads(self.task.receipt.read_bytes())["ctx"], ["E-004_N-04", "E012_N16"])

    def test_import_extra_tiles_once_and_retain_them_after_interruption(self):
        with self.assertRaisesRegex(ValueError, "invalid CTX tile"):
            self.task.ensure(["E000_N03"])
        (self.root / "overview").mkdir()
        (self.root / "overview/overview_v1.bin").write_bytes(b"map")
        (self.root / "ctx/E000_N04").mkdir(parents=True)

        def interrupted(command, *args):
            if command == "ctx-fetch":
                self.assertEqual(args, ("--repair", "all-places", "E-032_N-04", "E016_N84"))
                raise RuntimeError("interrupted")

        with patch.object(fetch, "FILES", []), patch.object(fetch, "SMALL", []), \
                patch.object(self.task, "sky"), patch.object(self.task, "bodies"), patch.object(self.task, "run", side_effect=interrupted):
            with self.assertRaisesRegex(RuntimeError, "interrupted"):
                self.task.ensure(["E016_N84", "E-032_N-04", "E016_N84", "E000_N04"])
            self.task.verified.clear()
            with self.assertRaisesRegex(RuntimeError, "interrupted"):
                self.task.ensure()
            self.assertEqual(self.task.verified["ctx"], ["E-032_N-04", "E000_N04", "E016_N84"])

    def test_extra_tiles_are_remembered_even_if_the_first_source_fails(self):
        (self.root / "ctx/E000_N04").mkdir(parents=True)
        with patch.object(fetch, "FILES", [("url", "file")]), patch.object(self.task, "source", side_effect=OSError("offline")):
            with self.assertRaisesRegex(OSError, "offline"):
                self.task.ensure(["E016_N84"])
        self.assertEqual(json.loads(self.task.receipt.read_bytes())["ctx"], ["E000_N04", "E016_N84"])

    def test_interrupted_ctx_archives_are_resumed_but_locks_and_unrelated_files_are_ignored(self):
        for suffix in ("E-032_N-04.zip.part", "E016_N84.zip", "E012_N16.zip.other", "E999_N99.zip.part",
                       "E003_N08.zip", "E-000_N08.zip.part", "E012_N-00.zip.part"):
            (self.task.work / ("MurrayLab_GlobalCTXMosaic_V01_" + suffix)).write_bytes(b"PK")
        (self.task.work / "E012_N08.lock").touch()
        (self.task.work / "E008_N16.tif").write_bytes(b"II")
        (self.task.work / "E024_N08.tif").touch()
        partial = self.root / "ctx" / "E100_N-12.partial"
        partial.mkdir(parents=True)
        (partial / "c_0_0.jxl").write_bytes(b"chunk")
        (partial.parent / "E096_N00.partial").mkdir()
        (partial.parent / "E092_N00.partial").symlink_to(partial)
        (self.task.work / "MurrayLab_GlobalCTXMosaic_V01_E012_N16.zip.part").touch()
        (self.root / "overview").mkdir()
        (self.root / "overview/overview_v1.bin").write_bytes(b"map")
        def install(command, *args):
            if command == "ctx-fetch":
                self.assertEqual(args, ("--repair", "all-places", "E-032_N-04", "E008_N16", "E016_N84", "E100_N-12"))
                (self.root / "ctx" / "E012_N08").mkdir(parents=True)
        with patch.object(fetch, "FILES", []), patch.object(fetch, "SMALL", []), \
                patch.object(self.task, "sky"), patch.object(self.task, "bodies"), patch.object(self.task, "run", side_effect=install):
            self.task.ensure()
            self.assertEqual(json.loads(self.task.receipt.read_bytes())["ctx"], ["E-032_N-04", "E008_N16", "E012_N08", "E016_N84", "E100_N-12"])

    @unittest.skipUnless(jxlset.tools_available(), "needs cjxl and djxl")
    def test_original_free_set_checked_by_decode_then_hash_and_latest_record(self):
        original = self.root / "a.png"
        pgm = self.root / "a.pgm"
        pgm.write_bytes(b"P5\n32 32\n255\n" + bytes(range(256)) * 4)
        folder = self.root / "a.jxlset"
        folder.mkdir()
        tile = folder / "q.jxl"
        subprocess.run(["cjxl", str(pgm), str(tile), "--num_threads=1", "--quiet"], check=True)
        index = {"format": 1, "complete": True, "depth": 0, "source": {"name": "a.png", "bytes": 42},
                 "kind": "lossy", "tiles": [[tile.stat().st_size, 0, 0, 0]], "width": 32, "height": 32,
                 "memory": {"workers": 1, "budget": 4096}, "distance": 1.0, "effort": 7,
                 "bits": 8, "channels": 1, "sample_format": 1, "offset": 0}
        meta = folder / "index.json"
        meta.write_text(json.dumps(index))
        fetch.note_manifest("a.png")
        first = fetch.records()
        meta.write_text(json.dumps(index, indent=2))
        fetch.note_manifest("a.png")
        self.assertNotEqual(fetch.records(), first)
        meta.write_text(json.dumps(index))
        fetch.note_manifest("a.png")
        self.assertEqual(fetch.records(), first)
        self.task.check_set(original)
        with patch.object(ensure, "decode", side_effect=AssertionError):
            self.task.check_set(original)
        meta.write_text(json.dumps({**index, "height": 16}))
        with self.assertRaisesRegex(ensure.Damaged, "decoded dimensions"):
            self.task.check_set(original)
        meta.write_text(json.dumps({**index, "channels": 0}))
        with self.assertRaisesRegex(ensure.Damaged, "invalid raster layout"):
            self.task.check_set(original)
        for key, bad in (("tiepoint", [0]), ("pixel_scale", ["x", 1, 1]), ("memory", {}),
                         ("verified", []), ("distance", 10**400), ("tiles", [[tile.stat().st_size, 2, 0, 0]])):
            meta.write_text(json.dumps({**index, key: bad}))
            with self.subTest(key=key), self.assertRaisesRegex(ensure.Damaged, "invalid"):
                self.task.check_set(original)
        if shutil.which("jxlinfo"):
            for key, wrong in (("channels", 3), ("bits", 16), ("tiles", [[tile.stat().st_size, 1, 0, 0]])):
                meta.write_text(json.dumps({**index, key: wrong}))
                with self.subTest(key=key), self.assertRaisesRegex(ensure.Damaged, "bit depth and channels"):
                    self.task.check_set(original)
        for damaged in (None, {}, {"name": "a.png", "bytes": "42"}):
            meta.write_text(json.dumps({**index, "source": damaged}))
            self.assertFalse(jxlset.present(str(original)))
        meta.write_text(json.dumps(index))
        tile.write_bytes(bytes(tile.stat().st_size))
        with self.assertRaisesRegex(ensure.Damaged, "content changed"):
            self.task.check_set(original)
        with self.assertRaisesRegex(ensure.Damaged, "djxl failed"):
            self.task.check_set(original, reset=True)

    def test_sky_migrates_both_star_caches_and_checks_them_against_the_catalogue(self):
        sky = self.root / "sky"
        sky.mkdir()
        csv, stars, names = (sky / name for name in ("athyg_40.csv.gz", "stars.bin", "star_names.tsv"))
        csv.write_bytes(b"catalogue")
        stars.write_bytes(b"stale")
        names.write_bytes(b"old")
        repairs = []

        def prepare(cmd, *args):
            if cmd == "prepare-sky":
                for path in (stars, names):
                    if not path.exists():
                        repairs.append(path.name)
                        path.write_bytes(path.name.encode() + csv.read_bytes())

        def check(expected):
            repairs.clear()
            self.task.backup = None
            self.task.sky()
            self.task.save()
            self.task.verified.clear()
            self.task.load_receipt()
            self.assertEqual(repairs, expected)
            for path in (stars, names):
                self.assertEqual(path.read_bytes(), path.name.encode() + csv.read_bytes())

        self.task.offline = True
        with patch.object(fetch, "FILES", []), patch.object(self.task, "run", side_effect=prepare), \
                patch.object(self.task, "check_set"):
            both = [stars.name, names.name]
            check(both)
            self.assertEqual((self.task.backup / "sky/star_names.tsv").read_bytes(), b"old")
            check([])
            names.write_bytes(b"x" * names.stat().st_size)
            check([names.name])
            stars.write_bytes(b"x" * stars.stat().st_size)
            check([stars.name])
            csv.write_bytes(b"refreshed")
            check(both)
            check([])

    def test_all_damaged_body_maps_are_preserved_before_a_single_rebuild(self):
        maps = self.root / "bodies/maps"
        files = [maps / name for name in ("ariel_nir.png", "ariel_native_vis.png", "callisto_fine_uv.png")]
        for path in files:
            path.with_suffix(".jxlset").mkdir(parents=True)
        verified = set()

        def verify(path, reset=False):
            if reset:
                verified.add(path)
            elif path in files:
                raise ensure.Damaged(str(path))

        def repair():
            if self.task.backup:
                for path in files:
                    old = path.with_suffix(".jxlset")
                    self.assertFalse(old.exists())
                    self.assertTrue((self.task.backup / old.relative_to(self.root)).is_dir())
            return True

        with patch.object(fetch, "make_body_maps", side_effect=repair) as make, \
                patch.object(self.task, "check_set", side_effect=verify):
            self.task.bodies()
        self.assertEqual(make.call_count, 2)
        self.assertTrue(set(files) < verified)
        self.assertTrue(all(path.name.startswith(("ariel_", "callisto_")) for path in verified))

    def test_offline_never_replaces_bad_raw_with_new_baseline(self):
        self.task.offline = True
        (self.root / "a.json").write_text("wrong")
        with self.assertRaisesRegex(RuntimeError, "MARS_OFFLINE"):
            self.task.source("file:///never", "a.json")
        self.assertFalse(os.path.exists(self.root / "MANIFEST.tsv"))

