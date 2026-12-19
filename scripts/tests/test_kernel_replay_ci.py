"""The hosted replay qualification runs only on explicit performance input changes."""
import os
import subprocess
import tempfile
import unittest
from pathlib import Path

import yaml

from support import ROOT

SCRIPT = ROOT / "scripts/bench/kernel-replay/qualification-needed.sh"


class QualificationCI(unittest.TestCase):
    def git(self, cwd, *args):
        return subprocess.check_output(["git", *args], cwd=cwd, text=True).strip()

    def test_unrelated_change_does_not_request_a_new_library_pull(self):
        with tempfile.TemporaryDirectory() as directory:
            p = Path(directory)
            self.git(p, "init", "-q")
            self.git(p, "config", "user.email", "test@example.com")
            self.git(p, "config", "user.name", "test")
            (p / "README.md").write_text("old\n")
            self.git(p, "add", ".")
            self.git(p, "commit", "-qm", "base")
            base = self.git(p, "rev-parse", "HEAD")
            (p / "README.md").write_text("new\n")
            self.git(p, "commit", "-qam", "unrelated")
            self.assertEqual(subprocess.check_output(
                ["bash", str(SCRIPT), base, "HEAD"], cwd=p, text=True), "requested=false\n")
            source = p / "deploy/lean/replay/QedModules.lean"
            source.parent.mkdir(parents=True)
            source.write_text("import Lean\n")
            self.git(p, "add", ".")
            self.git(p, "commit", "-qm", "performance")
            self.assertEqual(subprocess.check_output(
                ["bash", str(SCRIPT), base, "HEAD"], cwd=p, text=True), "requested=true\n")

    def test_hosted_setup_refuses_a_local_or_main_run(self):
        setup = SCRIPT.with_name("qualify-ci.sh")
        for variables in ({"GITHUB_ACTIONS": "false", "RUNNER_ENVIRONMENT": "",
                           "GITHUB_EVENT_NAME": "pull_request"},
                          {"GITHUB_ACTIONS": "true", "RUNNER_ENVIRONMENT": "github-hosted",
                           "GITHUB_EVENT_NAME": "push"}):
            p = subprocess.run(["bash", str(setup), "unused", "unused"],
                               env=dict(os.environ, **variables), text=True,
                               capture_output=True, timeout=5)
            self.assertEqual(p.returncode, 2)
            self.assertIn("GitHub-hosted pull request", p.stderr)

    def test_workflow_reuses_exact_candidate_build_and_keeps_failed_evidence(self):
        ci = yaml.safe_load((ROOT / ".github/workflows/ci.yaml").read_text())
        job = ci["jobs"]["image"]
        steps = job["steps"]
        gate = next(i for i, step in enumerate(steps) if step.get("id") == "qualify")
        build = next(i for i, step in enumerate(steps) if step.get("id") == "build")
        bench = next(i for i, step in enumerate(steps)
                     if "qualify-ci.sh" in step.get("run", ""))
        upload = next(i for i, step in enumerate(steps)
                      if step.get("uses", "").startswith("actions/upload-artifact@"))
        self.assertLess(build, gate)
        self.assertLess(gate, bench)
        self.assertLess(bench, upload)
        for step in (steps[gate], steps[bench], steps[upload]):
            self.assertIn("matrix.image == 'verify'", step["if"])
            self.assertIn("github.event_name == 'pull_request'", step["if"])
            self.assertIn("steps.inputs.outputs.build == 'true'", step["if"])
        self.assertIn("steps.qualify.outputs.requested == 'true'", steps[bench]["if"])
        self.assertIn("steps.qualify.outputs.requested == 'true'", steps[upload]["if"])
        self.assertIn("!cancelled()", steps[upload]["if"])
        self.assertEqual(steps[bench]["env"]["SHA"], "${{ github.sha }}")
        self.assertEqual(steps[bench]["env"]["TAG"], "${{ steps.build.outputs.tag }}")
        # packages: read only pulls the mirrored images and the pinned QED images from ghcr.io.
        self.assertEqual(job["permissions"], {"contents": "read", "actions": "read", "packages": "read"})
