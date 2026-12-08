"""Resource profiling is a public, read-only PR measurement, not a release job."""
from pathlib import Path
import unittest

import yaml

ROOT = Path(__file__).resolve().parents[2]
WORKFLOW = ROOT / ".github/workflows/step-profile.yaml"
SCRIPT = ROOT / "scripts/bench/step-profile/hosted-ci.sh"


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
        for text in (WORKFLOW.read_text(), SCRIPT.read_text()):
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
        self.assertIn("from setup import install_runsc_tree, runsc", text)
        self.assertIn("install_runsc_tree(runsc()", text)
        self.assertIn("scripts/bench/step-profile/profile.py", text)
        self.assertIn("--runtime runc --runtime runsc", text)
        self.assertIn("d27fb97538f2b9a189795a59e0dd9a4e1833951e2b056e447554a1dbc5e4ff00", text)
        self.assertIn("04289421c7562cc751760107dbb85b76a80e7236", text)
        self.assertIn("55057dd838ca4ad97a4743b55655f3c0084e1267a05ed02a78465b0f01e723e6", text)
        self.assertIn("3806fb83ecaf3dcba09f975f56f3d8b927de472e", text)
