"""deploy/lean/replay/same-modules.sh compares a checker built with QED's module lookup against its
upstream program, and the image build stops when they differ (ADR 0022).

Stand-ins answer like the programs. `lean` writes the file after `-o`. Each checker prints
`replaying <module>` for each module it finds, and its errors to standard error. The comparison
must pass for programs that agree and run every target it names. It must fail for programs that
both fail, replay nothing, accept a name with no modules, fail with another error, or differ only
in their exit code, and for a lookup that misses nested modules or the second search-path
directory. Other tests check that both build steps call it and stop when it fails.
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

# Finds the modules a name covers the way Lean lays them out: the name's `.olean` and every `.olean`
# under its directory, in each directory of `dirs` (any module of the toolchain without LEAN_PATH).
# `@DEPTH@` limits how deep it looks.
CHECKER = """#!/bin/sh
for last in "$@"; do :; done
if [ "$last" = No.Such.Module ]; then
  echo "uncaught exception: Could not find any oleans for: $last" >&2
  exit 1
fi
if [ -z "${LEAN_PATH:-}" ]; then
  echo "replaying $last"
  exit 0
fi
path=$(printf '%s' "$last" | tr . /)
found=0
for dir in $(printf '%s' @DIRS@ | tr : ' '); do
  if [ -e "$dir/$path.olean" ]; then echo "replaying $last"; found=1; fi
  if [ -d "$dir/$path" ]; then
    for f in $(cd "$dir/$path" && find . @DEPTH@ -name '*.olean' | sort); do
      rel=${f#./}
      echo "replaying $last.$(printf '%s' "${rel%.olean}" | tr / .)"
      found=1
    done
  fi
done
if [ "$found" = 0 ]; then
  echo "uncaught exception: Could not find any oleans for: $last" >&2
  exit 1
fi
"""

AGREEING = CHECKER.replace("@DIRS@", '"$LEAN_PATH"').replace("@DEPTH@", "")
# Fails where AGREEING fails, with another error on standard error.
OTHER_ERROR = AGREEING.replace("Could not find any oleans for: $last", "no module is named $last")
# Prints what AGREEING prints, but exits 0 where it fails: only the exit code differs.
EXITS_ZERO = AGREEING.replace("  exit 1\nfi", "  exit 0\nfi")
FIRST_DIRECTORY_ONLY = CHECKER.replace("@DIRS@", '"${LEAN_PATH%%:*}"').replace("@DEPTH@", "")
# Succeeds, but misses modules more than one directory below the name.
SKIPS_NESTED = CHECKER.replace("@DIRS@", '"$LEAN_PATH"').replace("@DEPTH@", "-maxdepth 1")

FAILING = """#!/bin/sh
echo "uncaught exception: the toolchain is not where it should be" >&2
exit 1
"""

# Succeeds without replaying a module, and refuses the name with no modules as upstream does.
REPLAYS_NOTHING = """#!/bin/sh
for last in "$@"; do :; done
if [ "$last" = No.Such.Module ]; then
  echo "uncaught exception: Could not find any oleans for: $last" >&2
  exit 1
fi
"""

ACCEPTS_ANY_NAME = """#!/bin/sh
for last in "$@"; do :; done
echo "replaying $last"
"""

# Every target the comparison must run, in order.
TARGETS = [
    "-v Init.Data.Array.Lex",
    "-v Std.Data.DHashMap.Internal",
    "-v Init.Prelude",
    "-v --fresh Init.Data.Array.Lex.Basic",
    "-v QedBeta",
    "-v QedBeta.Two",
    "-v QedAlpha.One",
    "No.Such.Module",
]


def compare(upstream: str, ours: str, script: Path = SCRIPT) -> subprocess.CompletedProcess:
    with tempfile.TemporaryDirectory() as tmp:
        bin_dir = Path(tmp)
        for name, text in (("lean", FAKE_LEAN), ("upstream", upstream), ("ours", ours)):
            path = bin_dir / name
            path.write_text(text)
            path.chmod(0o755)
        env = dict(os.environ, PATH=f"{bin_dir}:/usr/bin:/bin")
        return subprocess.run(
            ["sh", str(script), str(bin_dir / "upstream"), str(bin_dir / "ours")],
            env=env,
            capture_output=True,
            text=True,
            timeout=60,
        )


class SameModules(unittest.TestCase):
    def test_programs_that_agree_pass_on_every_target(self):
        run = compare(AGREEING, AGREEING)
        self.assertEqual(run.returncode, 0, run.stderr)
        ran = [line.split(": ")[1] for line in run.stdout.splitlines() if line.startswith("same-modules: ")]
        self.assertEqual(ran, TARGETS)

    def test_programs_that_both_fail_do_not_pass(self):
        self.assertNotEqual(compare(FAILING, FAILING).returncode, 0)

    def test_programs_that_replay_nothing_do_not_pass(self):
        run = compare(REPLAYS_NOTHING, REPLAYS_NOTHING)
        self.assertNotEqual(run.returncode, 0)
        self.assertIn("did not replay -v Init.Data.Array.Lex", run.stderr)

    def test_programs_that_accept_a_name_with_no_modules_do_not_pass(self):
        run = compare(ACCEPTS_ANY_NAME, ACCEPTS_ANY_NAME)
        self.assertNotEqual(run.returncode, 0)
        self.assertIn("accepted No.Such.Module", run.stderr)

    def test_programs_that_agree_replay_every_module_of_a_package(self):
        run = compare(AGREEING, AGREEING)
        self.assertIn("same-modules: -v QedBeta: 3 modules", run.stdout)

    def test_programs_that_fail_with_other_errors_do_not_pass(self):
        run = compare(AGREEING, OTHER_ERROR)
        self.assertNotEqual(run.returncode, 0, run.stdout)
        self.assertIn("differ on No.Such.Module", run.stderr)

    def test_programs_that_differ_only_in_their_exit_code_do_not_pass(self):
        run = compare(AGREEING, EXITS_ZERO)
        self.assertNotEqual(run.returncode, 0, run.stdout)
        self.assertIn("differ on No.Such.Module", run.stderr)

    def test_a_lookup_that_misses_nested_modules_does_not_pass(self):
        run = compare(AGREEING, SKIPS_NESTED)
        self.assertNotEqual(run.returncode, 0, run.stdout)
        self.assertIn("differ on -v QedBeta", run.stderr)

    def test_a_lookup_that_misses_the_second_directory_does_not_pass(self):
        run = compare(AGREEING, FIRST_DIRECTORY_ONLY)
        self.assertNotEqual(run.returncode, 0, run.stdout)
        self.assertIn("differ on -v QedBeta", run.stderr)


class Wiring(unittest.TestCase):
    def test_a_failed_comparison_stops_the_lean_stage(self):
        # Both comparisons sit in RUN lines joined with `;`: only `-e` in the stage's shell stops
        # the build when one fails. Every SHELL of the stage keeps it.
        dockerfile = (ROOT / "deploy/verify/Dockerfile").read_text()
        stage = dockerfile[dockerfile.index("FROM debian AS lean") :]
        stage = stage[: stage.index("\nFROM ")]
        shells = [line for line in stage.splitlines() if line.startswith("SHELL ")]
        self.assertEqual(shells[:1], ['SHELL ["/bin/bash", "-euo", "pipefail", "-c"]'])
        self.assertEqual(set(shells), {'SHELL ["/bin/bash", "-euo", "pipefail", "-c"]'})
        self.assertLess(stage.index("SHELL "), stage.index("deploy/lean/build.sh"))
        # The build.sh call that runs the qed-leanchecker comparison, exactly.
        self.assertIn(
            '    PATH="/opt/lean/v4.33.1/bin:$PATH" sh /src/deploy/lean/build.sh leanprover/lean4:v4.33.1'
            " /opt/qed-export/v4.33.1 /src/lean4export; \\\n",
            stage,
        )

    def test_a_failed_comparison_stops_build_sh(self):
        text = (ROOT / "deploy/lean/build.sh").read_text()
        self.assertIn("\nset -eu\n", text)
        self.assertNotRegex(text, r"set \+e|\|\| *true|\|\| *:|\btrap\b")
        self.assertIn(
            'if [ -n "${checker:-}" ]; then\n'
            '  cp ".lake/build/bin/$checker" "bin/$checker"\n'
            '  sh "$here/replay/same-modules.sh" "$(lean --print-prefix)/bin/leanchecker" "bin/$checker"\n'
            '  sh "$here/replay/same-verdicts.sh" "$(lean --print-prefix)/bin/leanchecker" "bin/$checker"\n'
            "fi\n",
            text,
        )

    def test_the_lean4lean_comparison_runs_after_the_build_in_the_stage_the_image_copies(self):
        dockerfile = (ROOT / "deploy/verify/Dockerfile").read_text()
        stage = dockerfile[dockerfile.index("FROM debian AS lean") :]
        stage = stage[: stage.index("\nFROM ")]
        run = stage[stage.index("RUN git clone --quiet https://github.com/digama0/lean4lean .;") :]
        run = run[: run.index("\n\n")]
        steps = [
            "git apply -p0 /src/deploy/lean/replay/lean4lean.patch;",
            "lake build lean4lean qed-lean4lean;",
            "install -D -m 0755 .lake/build/bin/qed-lean4lean bin/qed-lean4lean;",
            "same-modules.sh bin/lean4lean bin/qed-lean4lean;",
        ]
        self.assertEqual([run.index(s) for s in steps], sorted(run.index(s) for s in steps))
        self.assertNotRegex(run, r"set \+e|\|\| *true|\|\| *:")
        builds = [line for line in stage.splitlines() if "deploy/lean/build.sh leanprover/lean4:v4.33.1" in line]
        self.assertEqual(len(builds), 1)
        self.assertNotRegex(builds[0], r"\|\| *true|\|\| *:")
        self.assertIn(
            "COPY --from=lean /opt/lean4lean/v4.33.1/bin/qed-lean4lean /opt/lean4lean/v4.33.1/bin/qed-lean4lean",
            dockerfile,
        )
        self.assertIn(
            "COPY --from=lean /opt/qed-export/v4.33.1/bin/qed-leanchecker /opt/qed-export/v4.33.1/bin/qed-leanchecker",
            dockerfile,
        )

    def test_the_image_build_applies_each_patch_and_compares_each_checker(self):
        build = (ROOT / "deploy/lean/build.sh").read_text().splitlines()
        dockerfile = (ROOT / "deploy/verify/Dockerfile").read_text()
        self.assertIn('  git apply -p0 "$here/replay/leanchecker.patch"', build)
        self.assertIn(
            '  sh "$here/replay/same-modules.sh" "$(lean --print-prefix)/bin/leanchecker" "bin/$checker"',
            build,
        )
        self.assertIn("    git apply -p0 /src/deploy/lean/replay/lean4lean.patch; \\\n", dockerfile)
        self.assertIn(
            '    PATH="/opt/lean/v4.33.1/bin:$PATH" sh /src/deploy/lean/replay/same-modules.sh'
            " bin/lean4lean bin/qed-lean4lean; \\\n",
            dockerfile,
        )


if __name__ == "__main__":
    unittest.main()
