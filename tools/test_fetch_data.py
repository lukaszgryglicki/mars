"""Tests of tools/fetch_data.py that download nothing: what a whole run does after the files (python3 -m unittest test_fetch_data)."""
import os
import sys
import tempfile
import types
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import fetch_data  # noqa: E402


class WholeRun(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.calls = []
        self.saved = {name: getattr(fetch_data, name) for name in ("fetch", "fetch_small", "convert", "fetch_sky", "log")}
        self.saved_run = fetch_data.subprocess.run
        self.saved_exe = (fetch_data.jxlset.marsrover, fetch_data.jxlset.tools_available)
        self.saved_data = fetch_data.DATA
        self.saved_argv = sys.argv
        fetch_data.fetch = lambda url, rel, conns: None
        fetch_data.fetch_small = lambda url, rel: None
        fetch_data.convert = lambda rel: True
        fetch_data.fetch_sky = lambda: True
        fetch_data.log = lambda text: None
        fetch_data.jxlset.marsrover = lambda: "/x/marsrover"
        fetch_data.jxlset.tools_available = lambda: True
        self.code = {}

        def run(cmd, env=None):
            self.calls.append(cmd)
            name = "make_bodies" if cmd[1].endswith("make_bodies.py") else cmd[1]
            return types.SimpleNamespace(returncode=self.code.get(name, 0))

        fetch_data.subprocess.run = run

    def tearDown(self):
        for name, f in self.saved.items():
            setattr(fetch_data, name, f)
        fetch_data.subprocess.run = self.saved_run
        fetch_data.jxlset.marsrover, fetch_data.jxlset.tools_available = self.saved_exe
        fetch_data.DATA = self.saved_data
        sys.argv = self.saved_argv
        self.dir.cleanup()

    def main(self, *args):
        sys.argv = ["fetch_data.py", "--data", self.dir.name, *args]
        self.calls.clear()
        return fetch_data.main()

    def steps(self):
        return ["make_bodies" if c[1].endswith("make_bodies.py") else " ".join(c[1:2] + c[-1:]) for c in self.calls]

    def test_a_whole_run_makes_the_maps_of_the_bodies_once_fetches_the_places_and_checks(self):
        self.assertEqual(self.main(), 0)
        self.assertEqual(self.steps(), ["make_bodies", "ctx-fetch all-places", "check-data " + self.dir.name])
        self.assertEqual(self.calls[0][-2:], ["--data", self.dir.name])
        # the maps are there: the next run only fills in the tiles that are missing
        os.makedirs(os.path.join(self.dir.name, "bodies", "maps"))
        open(os.path.join(self.dir.name, "bodies", "maps", "bodies.json"), "w").close()
        self.assertEqual(self.main(), 0)
        self.assertEqual(self.steps(), ["ctx-fetch all-places", "check-data " + self.dir.name])

    def test_a_failed_step_fails_the_run_and_a_partial_run_does_neither(self):
        self.code["ctx-fetch"] = 1
        self.assertEqual(self.main(), 1)
        self.code = {"make_bodies": 1}
        self.assertEqual(self.main(), 1)
        self.assertIn("ctx-fetch all-places", self.steps(), "the places are fetched even when the maps fail")
        self.code = {}
        self.assertEqual(self.main("dem"), 0)
        self.assertEqual(self.calls, [])
        self.assertEqual(self.main("--no-convert"), 0)
        self.assertEqual(self.calls, [])

    def test_without_the_game_or_the_libjxl_tools_the_places_come_when_played(self):
        fetch_data.jxlset.tools_available = lambda: False
        os.makedirs(os.path.join(self.dir.name, "bodies", "maps"))
        open(os.path.join(self.dir.name, "bodies", "maps", "bodies.json"), "w").close()
        self.assertEqual(self.main(), 0)
        self.assertNotIn("ctx-fetch all-places", self.steps())


if __name__ == "__main__":
    unittest.main()
