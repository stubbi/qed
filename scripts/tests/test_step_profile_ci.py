"""Resource profiling is a public, read-only PR measurement, not a release job."""
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

import yaml

ROOT = Path(__file__).resolve().parents[2]
WORKFLOW = ROOT / ".github/workflows/step-profile.yaml"
SCRIPT = ROOT / "scripts/bench/step-profile/hosted-ci.sh"
RUNTIME = ROOT / "scripts/bench/gvisor-imports/hosted-runtime.sh"


class StepProfileCI(unittest.TestCase):
    def test_only_profile_prs_and_no_release_credentials(self):
        workflow = yaml.safe_load(WORKFLOW.read_text())
        on = workflow.get("on", workflow.get(True))
        self.assertEqual(set(on), {"pull_request"})
        self.assertEqual(set(on["pull_request"]["paths"]), {
            "scripts/bench/step-profile/**", ".github/workflows/step-profile.yaml",
        })
        self.assertEqual(workflow["permissions"], {})
        self.assertEqual(set(workflow["jobs"]), {"profile"})
        job = workflow["jobs"]["profile"]
        self.assertEqual(job["runs-on"], "ubuntu-24.04")
        self.assertEqual(job["permissions"], {"contents": "read"})
        self.assertNotIn("environment", job)
        checkout = job["steps"][0]
        self.assertIs(checkout["with"]["persist-credentials"], False)
        for step in job["steps"]:
            if "uses" in step:
                self.assertRegex(step["uses"], r"@[0-9a-f]{40}$")
        for text in (WORKFLOW.read_text(), SCRIPT.read_text(), RUNTIME.read_text()):
            self.assertNotRegex(text, r"secrets\[|secrets\.|docker (login|push)|cosign sign|gh api|kubectl")

    def test_profile_completion_wakes_train_but_does_not_expand_release_gate(self):
        train = yaml.safe_load((ROOT / ".github/workflows/merge-train.yaml").read_text())
        on = train.get("on", train.get(True))
        self.assertIn("Pair step profile", on["workflow_run"]["workflows"])
        self.assertNotIn("profile", train["env"]["REQUIRED_JOBS"])

    def test_profile_runs_and_evidence_survives_failure(self):
        job = yaml.safe_load(WORKFLOW.read_text())["jobs"]["profile"]
        steps = job["steps"]
        self.assertIn("scripts/bench/step-profile/hosted-ci.sh", steps[1]["run"])
        self.assertLess(steps[1]["timeout-minutes"], job["timeout-minutes"])
        summary = next(s for s in steps if "GITHUB_STEP_SUMMARY" in s.get("run", ""))
        self.assertIn("always()", summary["if"])
        self.assertIn("steps.jsonl", summary["run"])
        artifact = steps[-1]
        self.assertIn("always()", artifact["if"])
        self.assertTrue(artifact["uses"].startswith("actions/upload-artifact@"))
        self.assertEqual(artifact["with"]["path"], "${{ runner.temp }}/step-profile")

    def test_setup_reuses_verified_complete_runtime_and_exact_signed_inputs(self):
        text = SCRIPT.read_text()
        self.assertIn('"${RUNNER_ENVIRONMENT:-}" == github-hosted', text)
        self.assertIn('"${GITHUB_EVENT_NAME:-}" == pull_request', text)
        self.assertIn("scripts/free-runner-disk.sh", text)
        self.assertIn("scripts/install-ci-tools.sh cosign", text)
        self.assertIn('scripts/bench/gvisor-imports/hosted-runtime.sh "$report/runtime"', text)
        self.assertIn("from setup import install_runsc_tree, runsc", RUNTIME.read_text())
        self.assertIn("install_runsc_tree(runsc()", RUNTIME.read_text())
        self.assertIn("scripts/bench/step-profile/profile.py", text)
        self.assertIn("--runtime runc --runtime runsc", text)
        self.assertIn("--measure-compression", text)
        self.assertIn("--measure-import-deltas", text)
        self.assertIn("--runs 2", text)
        self.assertIn("--fdlimit=$nofile", RUNTIME.read_text())
        self.assertIn("a0e8853863e28e16fc32d9ba3212a56eff216278df47468ff226f5b4b8227b4b", text)
        self.assertIn("7a8b18d48dcd9050ef6ed9d91358210415bf4041", text)
        self.assertIn("ab24a654715d0caee764798551fe6d3aa2d2f7680a308a05b0193e5225cfabef", text)
        self.assertIn("55f022f036bfcff6ed32034c968fa2e20ec6e16d", text)
        self.assertIn("fcec8c6f47d25c462e084820823b75a17adbb546", text)
        self.assertIn('--library-build-commit "$library_build_commit"', text)

    def test_summary_keeps_failed_and_partial_attempts(self):
        steps = yaml.safe_load(WORKFLOW.read_text())["jobs"]["profile"]["steps"]
        run = next(s["run"] for s in steps if "GITHUB_STEP_SUMMARY" in s.get("run", ""))
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            result = root / "step-profile/results"
            result.mkdir(parents=True)
            row = dict(runtime="runsc", step="export:solution", process={"wall_s": 12.34},
                       cgroup={"memory_peak_bytes": 1234567}, cgroup_peak_complete=True,
                       export={"bytes": 500000}, exit=0, successful=True,
                       compression={"compressed_bytes": 6000, "compression_wall_s": 0.2,
                                    "decompression_wall_s": 0.1, "roundtrip_verified": True})
            failed = dict(runtime="runsc", step="compare:comparator", process={"wall_s": 5},
                          cgroup=None, cgroup_peak_complete=False, exit=1, successful=False)
            (result / "steps.jsonl").write_text(json.dumps(row) + "\n" + json.dumps(failed) + "\n{partial")
            summary = root / "step-summary.md"
            subprocess.run(["bash", "-eo", "pipefail", "-c", run], check=True,
                           env=dict(os.environ, RUNNER_TEMP=temp, GITHUB_STEP_SUMMARY=str(summary),
                                    PROFILE_OUTCOME="failure"))
            text = summary.read_text()
            self.assertIn("| runsc | export:solution | 12.34 | 1234567 | true | 500000 | 0 | true |", text)
            self.assertIn("| runsc | compare:comparator | 5 | n/a | false | n/a | 1 | false |", text)
            self.assertIn("| runsc | export:solution | 6000 | 0.2 | 0.1 | true |", text)
            self.assertIn("Profile outcome: failure", text)
            self.assertEqual(text, (root / "step-profile/summary.md").read_text())

    def test_host_setup_does_nothing_off_disposable_runner(self):
        with tempfile.TemporaryDirectory() as temp:
            result = subprocess.run(["bash", str(SCRIPT)], cwd=ROOT, capture_output=True, text=True,
                                    env=dict(os.environ, RUNNER_TEMP=temp, GITHUB_ACTIONS="false"))
            self.assertEqual(result.returncode, 2)
            self.assertEqual(list(Path(temp).iterdir()), [])
