#!/usr/bin/env python3
"""Run `cargo test` and say what its passes are worth.

usage: tools/test_report.py [--strict] [-j N] [-- TEST BINARY ARGUMENTS (a filter ...)]

A test that needs something this computer may not have (the downloaded data, the libjxl tools, curl, a user other than root)
prints a line that begins with SKIP or skipped and passes without checking anything. Cargo counts that as a pass. This
program runs cargo test, reads what the tests printed and reports the passes that did check something apart from the ones
that were skipped for a missing prerequisite, and apart from the tests that are ignored (#[ignore]: they are not run).

  --strict   exit with status 1 when any test was skipped or filtered out: the gate for a computer that has the whole data
             set and the tools (make test-real-data), which runs every test; without it a skip is reported but is not a
             failure (make test)

A test that ends early for a missing prerequisite has to say so with its SKIP line; one that finds its data there but
damaged fails. A pass with no such line is counted as having run its checks.
  -j N       cargo's number of jobs (default 4)
"""
import collections
import re
import subprocess
import sys

HEAD = re.compile(r"^---- (\S+) stdout ----$")
SECTION = re.compile(r"^(successes|failures):$")
RESULT = re.compile(r"^test result: (ok|FAILED)\. (\d+) passed; (\d+) failed; (\d+) ignored; (\d+) measured; (\d+) filtered out")
SKIP = re.compile(r"^\s*(?:SKIP|skipped)\b[ :]*(.*)$")


def read(lines):
    """The totals of a cargo test run and the skipped tests: (passed, failed, ignored, filtered, {test: reason})."""
    passed = failed = ignored = filtered = 0
    skipped = {}
    test = section = None
    for line in lines:
        line = line.rstrip("\n")
        m = RESULT.match(line)
        if m:
            passed += int(m.group(2))
            failed += int(m.group(3))
            ignored += int(m.group(4))
            filtered += int(m.group(6))
            test = section = None
            continue
        m = SECTION.match(line)
        if m:
            test, section = None, m.group(1)
            continue
        m = HEAD.match(line)
        if m:
            test = m.group(1)
            continue
        m = SKIP.match(line)
        if m and test is not None and section == "successes":
            skipped.setdefault(test, m.group(1).strip() or "no reason given")
    return passed, failed, ignored, filtered, skipped


def summary(passed, failed, ignored, filtered, skipped):
    why = collections.Counter(skipped.values())
    out = ["", "test summary"]
    out.append("  %d passed, %d failed, %d ignored (marked #[ignore]: not run), %d filtered out" % (passed, failed, ignored, filtered))
    out.append("  %d of the passes checked something; %d were skipped because a prerequisite is missing and checked nothing" % (passed - len(skipped), len(skipped)))
    if skipped:
        out.append("  missing prerequisites:")
        for reason, n in why.most_common():
            out.append("    %3d x %s" % (n, reason))
    return "\n".join(out)


def exit_code(cargo_code, strict, skipped, filtered=0):
    """What the program exits with: cargo's own failure first, then, with --strict, any skipped or filtered-out test."""
    if cargo_code != 0:
        return cargo_code
    if strict and skipped:
        print("--strict: %d tests were skipped, so this is not the real-data gate that passed" % len(skipped), file=sys.stderr)
        return 1
    if strict and filtered:
        print("--strict: %d tests were filtered out, so this is not the real-data gate that passed" % filtered, file=sys.stderr)
        return 1
    return 0


def main():
    args = sys.argv[1:]
    if "-h" in args or "--help" in args:
        print(__doc__.strip())
        return 0
    strict, jobs, rest = False, "4", []
    i = 0
    while i < len(args):
        a = args[i]
        if a == "--":
            rest = args[i + 1:]
            break
        if a == "--strict":
            strict = True
        elif a == "-j" and i + 1 < len(args):
            jobs = args[i + 1]
            i += 1
        else:
            print("unknown argument %s (see --help)" % a, file=sys.stderr)
            return 2
        i += 1
    cmd = ["cargo", "test", "--locked", "-j", jobs, "--", "--show-output"] + rest
    lines = []
    with subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, errors="replace") as p:
        for line in p.stdout:
            sys.stdout.write(line)
            lines.append(line)
        code = p.wait()
    totals = read(lines)
    print(summary(*totals))
    return exit_code(code, strict, totals[4], totals[3])


if __name__ == "__main__":
    sys.exit(main())
