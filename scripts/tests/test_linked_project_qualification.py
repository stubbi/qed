"""The linked library smoke reports only completed, measured ordinary builds."""
import importlib.util
import json
from pathlib import Path
import tempfile
import unittest

import yaml

ROOT = Path(__file__).resolve().parents[2]
SCRIPT = ROOT / "scripts/bench/linked-project/qualify.py"
WORKFLOW = ROOT / ".github/workflows/linked-project.yaml"


class LinkedProjectQualification(unittest.TestCase):
    def test_fresh_build_and_repeat_require_complete_evidence(self):
        spec = importlib.util.spec_from_file_location("linked_project_qualification", SCRIPT)
        q = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(q)
        with tempfile.TemporaryDirectory() as tmp:
            result = Path(tmp)
            for phase in q.PHASES:
                (result / f"{phase}.json").write_text(json.dumps({
                    "exit": 0, "wall_s": 1.2, "rss_kib": 42
                }))
            (result / "linked.olean").write_bytes(b"ordinary compiled module")
            sha = q.profile.hash_file(result / "linked.olean")["sha256"]
            (result / "module-sha256-before.txt").write_text(sha + "\n")
            (result / "module-sha256-after.txt").write_text(sha + "\n")
            evidence = q.checked_evidence(result, "a" * 64, "a" * 64)
            self.assertEqual(set(evidence["phases"]), set(q.PHASES))
            self.assertEqual(evidence["module"]["sha256"], sha)
            self.assertTrue(evidence["workspace_unchanged"])
            with self.assertRaises(ValueError):
                q.checked_evidence(result, "a" * 64, "b" * 64)
            (result / "module-sha256-after.txt").write_text("b" * 64 + "\n")
            with self.assertRaises(ValueError):
                q.checked_evidence(result, "a" * 64, "a" * 64)
            (result / "module-sha256-after.txt").write_text(sha + "\n")
            (result / f"{q.PHASES[-1]}.json").write_text('{"exit":1,"wall_s":1.2,"rss_kib":42}')
            with self.assertRaises(ValueError):
                q.checked_evidence(result, "a" * 64, "a" * 64)
            (result / f"{q.PHASES[-1]}.json").unlink()
            with self.assertRaises(OSError):
                q.checked_evidence(result, "a" * 64, "a" * 64)

    def test_workflow_uses_disposable_read_only_runner_and_uploads_evidence(self):
        workflow = yaml.safe_load(WORKFLOW.read_text())
        on = workflow.get("on", workflow.get(True))
        self.assertEqual(set(on), {"pull_request"})
        self.assertEqual(set(on["pull_request"]["paths"]), {
            "scripts/bench/linked-project/**", ".github/workflows/linked-project.yaml",
        })
        self.assertEqual(workflow["permissions"], {})
        job = workflow["jobs"]["linked-project"]
        self.assertEqual(job["runs-on"], "ubuntu-24.04")
        self.assertEqual(job["permissions"], {"contents": "read"})
        self.assertNotIn("environment", job)
        checkout = job["steps"][0]
        self.assertIs(checkout["with"]["persist-credentials"], False)
        for step in job["steps"]:
            if "uses" in step:
                self.assertRegex(step["uses"], r"@[0-9a-f]{40}$")
        upload = job["steps"][-1]
        self.assertEqual(upload["if"], "${{ always() }}")
        self.assertEqual(upload["with"]["path"], "${{ runner.temp }}/linked-project")
        host = (ROOT / "scripts/bench/linked-project/hosted-ci.sh").read_text()
        self.assertIn('scripts/bench/gvisor-imports/hosted-runtime.sh "$report/runtime"', host)
        self.assertNotRegex(host, r"secrets\[|secrets\.|docker (login|push)|cosign sign|gh api|kubectl")
        train = yaml.safe_load((ROOT / ".github/workflows/merge-train.yaml").read_text())
        trigger = train.get("on", train.get(True))
        self.assertIn(workflow["name"], trigger["workflow_run"]["workflows"])
        self.assertNotIn("linked-project", train["env"]["REQUIRED_JOBS"])
