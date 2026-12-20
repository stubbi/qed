"""scripts/smoke-image.sh runs the verify image's verifications side by side and judges each one.

Docker is a stand-in that answers like the image and records when each verification ran.
"""

import os
import re
import subprocess
import tempfile
import unittest
from pathlib import Path

from support import ROOT

COMMIT = "a" * 40
BUBBLEWRAP = re.search(r"^ARG BUBBLEWRAP_VERSION=(\S+)$", (ROOT / "deploy/verify/Dockerfile").read_text(), re.M)[1]
TAG = "main-20261207000000-aaaaaaa"
CORE_ENVS = ("v4.37.1-core", "v4.36.0-core", "v4.35.0-core", "v4.33.1-core")

FAKE_DOCKER = r"""#!/usr/bin/env bash
set -euo pipefail
case "$1 $2" in
  'image inspect')
    case "$*" in
      *Config.User*) echo 65534:65534 ;;
      *.Size*) echo 7000000000 ;;
      *--format*) echo "unexpected docker $*" >&2; exit 64 ;;
    esac
    exit 0 ;;
esac
[[ "$1" == run ]] || { echo "unexpected docker $*" >&2; exit 64; }
args=("$@")
for ((i = 0; i < ${#args[@]}; i++)); do
  if [[ "${args[i]}" == "$REF" ]]; then rest=("${args[@]:i+1}"); break; fi
done
if [[ "$*" == *'--entrypoint /usr/local/bin/qed-verify'* ]]; then
  echo "qed-verify 0.1.0 $COMMIT $TAG"; exit 0
fi
if [[ "${rest[0]}" == -c && "${rest[1]}" == *'echo toolchains'* ]]; then
  [[ " $* " == *" --env BUBBLEWRAP_VERSION=$BUBBLEWRAP "* ]] || { echo "bubblewrap is not $BUBBLEWRAP" >&2; exit 1; }
  while read -r sum b; do
    [[ "${rest[1]}" == *" $b"* ]] || continue
    [[ "$b" == "${NO_HASH:-}" ]] && continue
    [[ "$b" == "${WRONG_HASH:-}" ]] && sum="$(printf '%064d' 7)"
    echo "$sum  $b"
  done <deploy/verify/keyed-binaries.sha256
  echo toolchains; exit 0
fi
if [[ "${rest[0]}" == run ]]; then
  env="${rest[2]##*/env-}"; env="${env%.json}"; case="pair-$env"
else
  env="${rest[3]}"; file="${rest[4]}"; case="${file%.json}"; case="project-$case"
fi
echo "start $case $(date +%s.%N)" >>"$RUNS"
echo "kernel log of $case" >&2
sleep 0.4
echo "end $case $(date +%s.%N)" >>"$RUNS"
if [[ "${FAIL:-}" == "$case" ]]; then echo "the kernel rejected $case" >&2; exit 1; fi
if [[ "${WRONG:-}" == "$case" ]]; then echo '{"claim":{"result":"pass","comparisons":[]}}'; exit 0; fi
case "$case" in
  pair-*) echo "pass 0123" ;;
  *-accepted) echo '{"claim":{"result":"pass","comparisons":[{"theorems":[{"name":"Cmp.main","verdict":"ok"}]},{}]},
    "steps":[{"kind":"kernel","counts":1,"verdict":"ok","outputs":{"input":"fresh","roots":["QedRoot","Challenge"]}},
             {"kind":"kernel","counts":1,"verdict":"ok","outputs":{"input":"exports",
               "challenge_exports":[{"module":"Challenge"}],"solution_exports":[{"module":"Solution"}]}}]}' ;;
  *-weaker) echo '{"claim":{"result":"fail","comparisons":[{"theorems":[{"name":"Cmp.main","verdict":"rejected"}]}]}}' ;;
  *-linked) echo '{"claim":{"result":"fault","reason":"the path proof is a link"}}' ;;
esac
"""


class SmokeVerify(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.dir = Path(self.tmp.name)
        (self.dir / "bin").mkdir()
        docker = self.dir / "bin" / "docker"
        docker.write_text(FAKE_DOCKER)
        docker.chmod(0o755)
        self.runs = self.dir / "runs"

    def tearDown(self):
        self.tmp.cleanup()

    def smoke(self, **env):
        return subprocess.run(
            ["bash", "scripts/smoke-image.sh", "verify", "qed-verify:smoke", COMMIT, TAG],
            cwd=ROOT,
            env={**os.environ, "PATH": f"{self.dir / 'bin'}:{os.environ['PATH']}", "REF": "qed-verify:smoke",
                 "RUNS": str(self.runs), "COMMIT": COMMIT, "TAG": TAG, "BUBBLEWRAP": BUBBLEWRAP, **env},
            capture_output=True, text=True, timeout=120,
        )

    def intervals(self):
        starts, ends = {}, {}
        for line in self.runs.read_text().splitlines():
            kind, case, at = line.split()
            (starts if kind == "start" else ends)[case] = float(at)
        return {case: (starts[case], ends[case]) for case in starts}

    def test_runs_every_verification_side_by_side_within_the_limit(self):
        result = self.smoke(SMOKE_JOBS="3")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        runs = self.intervals()
        self.assertEqual(len(runs), 16)
        self.assertEqual(sorted(runs)[:4], sorted(f"pair-{env}" for env in CORE_ENVS))
        times = sorted({t for interval in runs.values() for t in interval})
        overlap = max(sum(a <= t < b for a, b in runs.values()) for t in times)
        self.assertGreaterEqual(overlap, 2, "the verifications ran one after another")
        self.assertLessEqual(overlap, 3, "more verifications ran at once than SMOKE_JOBS allows")
        # Runs started side by side record their start a few milliseconds apart in any order, so the
        # slowest run is checked to start in the first wave, before any run has ended.
        first_end = min(end for _, end in runs.values())
        self.assertLess(runs["project-v4.33.1-core-accepted"][0], first_end, "the slowest run starts in the first wave")
        for line in (*(f"ok: the good pair passes in {env}" for env in CORE_ENVS),
                     *(f"ok: {env} project {case}" for env in CORE_ENVS
                       for case in ("accepted", "weaker", "linked"))):
            self.assertIn(line, result.stdout)
        self.assertIn("kernel log of project-v4.33.1-core-weaker", result.stderr)

    def test_one_verification_at_a_time_with_a_single_job(self):
        result = self.smoke(SMOKE_JOBS="1")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        intervals = self.intervals()
        runs = sorted(intervals.values())
        self.assertTrue(all(a[1] <= b[0] for a, b in zip(runs, runs[1:])), runs)
        # One at a time, the recorded order is the start order: the slowest run is exactly first.
        self.assertEqual(min(intervals, key=lambda case: intervals[case][0]), "project-v4.33.1-core-accepted",
                         "the slowest run starts first")

    def test_a_failed_verification_fails_the_smoke_test_with_its_log(self):
        for case, message in [("pair-v4.33.1-core", "the good pair did not pass in v4.33.1-core"),
                              ("pair-v4.35.0-core", "the good pair did not pass in v4.35.0-core"),
                              ("pair-v4.37.1-core", "the good pair did not pass in v4.37.1-core"),
                              ("project-v4.36.0-core-weaker", "no project attestation for v4.36.0-core weaker"),
                              ("project-v4.37.1-core-accepted", "no project attestation for v4.37.1-core accepted")]:
            with self.subTest(case=case):
                self.runs.unlink(missing_ok=True)
                result = self.smoke(SMOKE_JOBS="4", FAIL=case)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(message, result.stderr)
                self.assertIn(f"the kernel rejected {case}", result.stderr)

    def test_a_wrong_verdict_fails_the_smoke_test(self):
        for case in ("project-v4.36.0-core-weaker", "project-v4.33.1-core-linked", "project-v4.35.0-core-weaker"):
            with self.subTest(case=case):
                self.runs.unlink(missing_ok=True)
                result = self.smoke(SMOKE_JOBS="4", WRONG=case)
                self.assertNotEqual(result.returncode, 0)
                env, name = case.removeprefix("project-").rsplit("-", 1)
                self.assertNotIn(f"ok: {env} project {name}", result.stdout)

    def test_checks_the_pinned_bubblewrap_and_logs_the_hashes_that_key_the_library_replay(self):
        result = self.smoke(SMOKE_JOBS="4")
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn(f"bubblewrap {BUBBLEWRAP} and every Lean toolchain", result.stdout)
        logged = re.findall(r"^sha256: ([0-9a-f]{64}  \S+)$", result.stdout, re.M)
        self.assertEqual(logged, (ROOT / "deploy/verify/keyed-binaries.sha256").read_text().splitlines())
        self.assertEqual([line.split("  ")[1] for line in logged],
                         ["/opt/qed-export/v4.33.1/bin/qed-modcheck", "/opt/qed-export/v4.35.0/bin/qed-modcheck",
                          "/opt/qed-export/v4.36.0/bin/qed-modcheck", "/opt/qed-export/v4.37.1/bin/qed-modcheck",
                          "/opt/qed-export/v4.35.0/bin/qed-export", "/opt/qed-export/v4.36.0/bin/qed-export",
                          "/opt/qed-export/v4.37.1/bin/qed-export",
                          "/opt/qed-export/v4.33.1/bin/qed-leanchecker", "/opt/lean4lean/v4.33.1/bin/qed-lean4lean",
                          "/opt/lean4lean/v4.35.0/bin/lean4lean", "/opt/qed-export/v4.35.0/bin/con-leche",
                          "/opt/qed-export/v4.33.1/bin/qed-leanchecker-export",
                          "/opt/lean4lean/v4.33.1/bin/qed-lean4lean-export"])

    def test_the_kernels_qed_builds_have_the_hash_their_build_checks(self):
        # The build stops unless the binary has the pinned SHA-256, and the smoke test checks the
        # image has it: the two must be one hash.
        dockerfile = (ROOT / "deploy/verify/Dockerfile").read_text()
        keyed = {path: sum for sum, path in (line.split("  ") for line in
                 (ROOT / "deploy/verify/keyed-binaries.sha256").read_text().splitlines())}
        for pin, path in [("LEAN4LEAN_V4_35_0_SHA256", "/opt/lean4lean/v4.35.0/bin/lean4lean"),
                          ("CON_LECHE_V4_35_0_SHA256", "/opt/qed-export/v4.35.0/bin/con-leche")]:
            value = re.search(rf"^ARG {pin}=([0-9a-f]{{64}})$", dockerfile, re.M)
            self.assertIsNotNone(value, pin)
            self.assertEqual(keyed[path], value.group(1), path)
            self.assertIn(f'echo "${{{pin}}}  ', dockerfile)

    def test_checks_both_export_inputs_in_the_final_image(self):
        for binary in ("/opt/qed-export/v4.33.1/bin/qed-leanchecker-export",
                       "/opt/lean4lean/v4.33.1/bin/qed-lean4lean-export"):
            with self.subTest(binary=binary):
                result = self.smoke(SMOKE_JOBS="4", WRONG_HASH=binary)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(f"{binary} in qed-verify:smoke has SHA-256 {7:064d}", result.stderr)

    def test_a_missing_or_other_hash_or_another_bubblewrap_fails_the_smoke_test(self):
        result = self.smoke(SMOKE_JOBS="4", NO_HASH="/opt/lean4lean/v4.33.1/bin/qed-lean4lean")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("gave no SHA-256 of /opt/lean4lean/v4.33.1/bin/qed-lean4lean", result.stderr)
        result = self.smoke(SMOKE_JOBS="4", WRONG_HASH="/opt/qed-export/v4.36.0/bin/qed-modcheck")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn(f"/opt/qed-export/v4.36.0/bin/qed-modcheck in qed-verify:smoke has SHA-256 {7:064d}",
                      result.stderr)
        result = self.smoke(SMOKE_JOBS="4", BUBBLEWRAP="0.9.0-1")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("bubblewrap is not 0.9.0-1", result.stderr)

    def test_rejects_a_job_limit_that_is_not_a_number(self):
        result = self.smoke(SMOKE_JOBS="0")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("SMOKE_JOBS is '0'", result.stderr)


if __name__ == "__main__":
    unittest.main()
