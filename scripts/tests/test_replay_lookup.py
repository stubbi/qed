"""deploy/lean/replay/same-modules.sh compares a checker built with QED's module lookup against its
upstream program, and the image build stops when they differ (ADR 0022).

Stand-ins answer like the programs: `lean` writes the file after `-o`, and each checker prints
`replaying <module>` for the module it is given. The comparison must pass for programs that agree,
and fail for programs that both fail and for a lookup that misses the second search-path directory.
"""

import os
import subprocess
import tempfile
import unittest
from pathlib import Path

from support import ROOT

SCRIPT = ROOT / "deploy/lean/replay/same-modules.sh"

FAKE_LEAN = """#!/bin/sh
while [ "$#" -gt 0 ]; do
  if [ "$1" = -o ]; then shift; : > "$1"; fi
  shift
done
"""

# Replays the module it is given, and finds no module by the name that has none.
AGREEING = """#!/bin/sh
for last in "$@"; do :; done
if [ "$last" = No.Such.Module ]; then
  echo "uncaught exception: Could not find any oleans for: $last"
  exit 1
fi
echo "replaying $last"
"""

FAILING = """#!/bin/sh
echo "uncaught exception: the toolchain is not where it should be"
exit 1
"""

# Reads only the first search-path directory: it finds no module of the package in the second.
FIRST_DIRECTORY_ONLY = AGREEING.replace(
    'if [ "$last" = No.Such.Module ]; then',
    'if [ "$last" = No.Such.Module ] || [ "${last#QedBeta}" != "$last" ]; then',
)


class SameModules(unittest.TestCase):
    def compare(self, upstream: str, ours: str) -> subprocess.CompletedProcess:
        with tempfile.TemporaryDirectory() as tmp:
            bin_dir = Path(tmp)
            for name, text in (("lean", FAKE_LEAN), ("upstream", upstream), ("ours", ours)):
                path = bin_dir / name
                path.write_text(text)
                path.chmod(0o755)
            env = dict(os.environ, PATH=f"{bin_dir}:/usr/bin:/bin")
            return subprocess.run(
                ["sh", str(SCRIPT), str(bin_dir / "upstream"), str(bin_dir / "ours")],
                env=env,
                capture_output=True,
                text=True,
                timeout=60,
            )

    def test_programs_that_agree_pass(self):
        run = self.compare(AGREEING, AGREEING)
        self.assertEqual(run.returncode, 0, run.stderr)
        self.assertIn("-v QedBeta: 1 modules", run.stdout)

    def test_programs_that_both_fail_do_not_pass(self):
        run = self.compare(FAILING, FAILING)
        self.assertNotEqual(run.returncode, 0, run.stdout)

    def test_a_lookup_that_misses_the_second_directory_does_not_pass(self):
        run = self.compare(AGREEING, FIRST_DIRECTORY_ONLY)
        self.assertNotEqual(run.returncode, 0, run.stdout)
        self.assertIn("differ on -v QedBeta", run.stderr)


class Wiring(unittest.TestCase):
    def test_the_image_build_applies_each_patch_and_compares_each_checker(self):
        build = (ROOT / "deploy/lean/build.sh").read_text()
        dockerfile = (ROOT / "deploy/verify/Dockerfile").read_text()
        self.assertIn('git apply -p0 "$here/replay/leanchecker.patch"', build)
        self.assertIn(
            'sh "$here/replay/same-modules.sh" "$(lean --print-prefix)/bin/leanchecker" "bin/$checker"',
            build,
        )
        self.assertIn("git apply -p0 /src/deploy/lean/replay/lean4lean.patch;", dockerfile)
        self.assertIn("sh /src/deploy/lean/replay/same-modules.sh bin/lean4lean bin/qed-lean4lean;", dockerfile)


if __name__ == "__main__":
    unittest.main()
