#!/usr/bin/env python3
"""Tests of tools/test_report.py (python3 -m unittest discover -s tools -p 'test_*.py')."""
import os
import sys
import unittest

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import test_report

LIB = """running 5 tests
test app::tests::checks_something ... ok
test app::tests::skips_for_the_data ... ok
test ctx::tests::skips_for_the_tools ... ok
test sim::tests::is_ignored ... ignored
test sim::tests::fails ... FAILED

successes:

---- app::tests::skips_for_the_data stdout ----
SKIP: data set not complete

---- ctx::tests::skips_for_the_tools stdout ----
skipped: cjxl/djxl missing


successes:
    app::tests::skips_for_the_data
    ctx::tests::skips_for_the_tools

failures:

---- sim::tests::fails stdout ----
SKIP: it printed a marker and failed anyway
thread 'sim::tests::fails' panicked at src/sim.rs:1:1:

failures:
    sim::tests::fails

test result: FAILED. 3 passed; 1 failed; 1 ignored; 0 measured; 7 filtered out; finished in 0.50s
"""

CLI = """running 2 tests
test help_is_printed ... ok
test a_mention_of_skipped_work_is_not_a_skip ... ok

successes:

---- a_mention_of_skipped_work_is_not_a_skip stdout ----
the user skipped the intro, which is no marker (it does not begin with the word)

successes:
    a_mention_of_skipped_work_is_not_a_skip

test result: ok. 2 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.10s
"""


class ReadTheOutputOfCargoTest(unittest.TestCase):
    def test_the_totals_of_every_test_binary_are_added_and_only_passing_tests_can_be_skipped(self):
        passed, failed, ignored, filtered, skipped = test_report.read((LIB + CLI).splitlines())
        self.assertEqual((passed, failed, ignored, filtered), (5, 1, 1, 7))
        self.assertEqual(skipped, {"app::tests::skips_for_the_data": "data set not complete", "ctx::tests::skips_for_the_tools": "cjxl/djxl missing"})

    def test_the_summary_tells_what_checked_something_and_what_was_missing(self):
        text = test_report.summary(5, 1, 1, 7, {"a": "cjxl/djxl missing", "b": "cjxl/djxl missing", "c": "data set not complete"})
        self.assertIn("5 passed, 1 failed, 1 ignored", text)
        self.assertIn("2 of the passes checked something; 3 were skipped", text)
        self.assertIn("2 x cjxl/djxl missing", text)
        self.assertIn("1 x data set not complete", text)
        self.assertNotIn("missing prerequisites", test_report.summary(5, 0, 0, 0, {}))

    def test_the_real_data_gate_is_never_green_over_a_skip(self):
        self.assertEqual(test_report.exit_code(0, False, {"a": "x"}), 0, "an ordinary run only reports a skip")
        self.assertEqual(test_report.exit_code(0, True, {}), 0)
        self.assertEqual(test_report.exit_code(0, True, {"a": "x"}), 1)
        self.assertEqual(test_report.exit_code(101, False, {}), 101, "a failed test is a failure whatever else")
        self.assertEqual(test_report.exit_code(101, True, {"a": "x"}), 101)

    def test_the_real_data_gate_is_never_green_over_a_filtered_run(self):
        self.assertEqual(test_report.exit_code(0, True, {}, 0), 0)
        self.assertEqual(test_report.exit_code(0, True, {}, 3), 1, "a filter leaves tests out of the gate")
        self.assertEqual(test_report.exit_code(0, False, {}, 3), 0, "make test FILTER=... is an ordinary run")


if __name__ == "__main__":
    unittest.main()
