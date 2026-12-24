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

    def test_a_whole_run_repairs_the_maps_of_the_bodies_fetches_the_places_and_checks_everything(self):
        self.assertEqual(self.main(), 0)
        self.assertEqual(self.steps(), ["make_bodies", "ctx-fetch all-places", "check-data " + self.dir.name])
        self.assertEqual(self.calls[0][-3:], ["--data", self.dir.name, "--repair"])
        self.assertEqual(self.calls[-1][1:3], ["check-data", "--all"])
        # a bodies.json (of an older or an interrupted conversion) does not stand for the maps: the converter says what is missing
        os.makedirs(os.path.join(self.dir.name, "bodies", "maps"))
        open(os.path.join(self.dir.name, "bodies", "maps", "bodies.json"), "w").close()
        self.assertEqual(self.main(), 0)
        self.assertEqual(self.steps(), ["make_bodies", "ctx-fetch all-places", "check-data " + self.dir.name])

    def test_data_that_the_check_finds_incomplete_fails_the_run(self):
        self.code["check-data"] = 1
        self.assertEqual(self.main(), 1)
        self.assertEqual(self.steps()[-1], "check-data " + self.dir.name)
        # without a build of the game there is nothing to check with, and the places come when played
        fetch_data.jxlset.marsrover = lambda: None
        self.assertEqual(self.main(), 0)
        self.assertEqual(self.steps(), ["make_bodies"])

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

    def test_a_quarter_size_copy_that_names_no_set_is_made_again_and_a_named_one_is_left_alone(self):
        quarter = os.path.join(self.dir.name, "sky", "milkyway_2020_64k_gal_quarter.jxlset")
        os.makedirs(quarter)
        self.assertEqual(self.main(), 0)
        self.assertEqual(self.steps()[0], "convert-data sky/milkyway_2020_64k_gal_quarter.jxlset")
        self.assertEqual(self.calls[0][2:4], ["--data", self.dir.name])
        self.code["convert-data"] = 1
        self.assertEqual(self.main(), 1)
        self.assertIn("ctx-fetch all-places", self.steps(), "the rest of the run goes on")
        self.code = {}
        open(os.path.join(quarter, "quarter_of.json"), "w").close()
        self.assertEqual(self.main(), 0)
        self.assertEqual(self.steps(), ["make_bodies", "ctx-fetch all-places", "check-data " + self.dir.name])

    def test_without_the_game_or_the_libjxl_tools_the_places_come_when_played(self):
        fetch_data.jxlset.tools_available = lambda: False
        self.assertEqual(self.main(), 0)
        self.assertNotIn("ctx-fetch all-places", self.steps())


if __name__ == "__main__":
    unittest.main()
