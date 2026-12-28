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
                 "kind": "lossy", "tiles": [[tile.stat().st_size]], "width": 32, "height": 32}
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
        tile.write_bytes(bytes(tile.stat().st_size))
        with self.assertRaisesRegex(ensure.Damaged, "content changed"):
            self.task.check_set(original)
        with self.assertRaisesRegex(ensure.Damaged, "djxl failed"):
            self.task.check_set(original, reset=True)

    def test_offline_never_replaces_bad_raw_with_new_baseline(self):
        self.task.offline = True
        (self.root / "a.json").write_text("wrong")
        with self.assertRaisesRegex(RuntimeError, "MARS_OFFLINE"):
            self.task.source("file:///never", "a.json")
        self.assertFalse(os.path.exists(self.root / "MANIFEST.tsv"))

