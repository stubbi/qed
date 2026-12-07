"""Image reuse requires both known inputs and a green ancestor baseline."""
import json
import subprocess
import unittest
import yaml

from support import ROOT, REQUIRED_JOBS, Scratch, jobs, workflow_run

CI_VERIFY_PATHS = yaml.safe_load((ROOT / ".github/workflows/ci.yaml").read_text())["env"]["VERIFY_PATHS"]


class Scope(unittest.TestCase):
    def setUp(self):
        self.s = Scratch()
        self.addCleanup(self.s.close)
        self.base = self.s.commit({"web/a.css": "a", "crates/qed-core/src/lib.rs": "a"})

    def scope(self, base, head):
        r = subprocess.run(["python3", str(ROOT / "scripts/web-change.py"), base, head],
                           cwd=self.s.repo, capture_output=True, text=True)
        self.assertEqual(r.returncode, 0, r.stderr)
        return r.stdout.strip()

    def test_web_assets_and_server_code_take_the_web_path(self):
        for path in ("web/a.css", "web/templates/home.html", "crates/qed-web/src/pages/home.rs"):
            with self.subTest(path=path):
                self.s.git("checkout", "--detach", self.base)
                head = self.s.commit({path: "changed"})
                self.assertEqual(self.scope(self.base, head), "web")

    def test_shared_unknown_and_policy_changes_require_all_images(self):
        for path in ("crates/qed-core/src/lib.rs", "Cargo.lock", "migrations/001.sql",
                     "crates/qed-web/Cargo.toml", "scripts/build-image.sh",
                     ".github/workflows/ci.yaml", "new-build-input"):
            with self.subTest(path=path):
                self.s.git("checkout", "--detach", self.base)
                head = self.s.commit({"web/a.css": "changed", path: "changed"})
                self.assertEqual(self.scope(self.base, head), "full")

    def test_documentation_does_not_add_runtime_inputs(self):
        head = self.s.commit({"docs/operations.md": "changed", "design.md": "changed"})
        self.assertEqual(self.scope(self.base, head), "docs")
        head = self.s.commit({"web/a.css": "changed"})
        self.assertEqual(self.scope(self.base, head), "web")
        self.assertEqual(self.scope(head, head), "docs")

    def test_deleted_and_moved_inputs_are_not_hidden_by_rename_detection(self):
        (self.s.repo / "crates/qed-verify").mkdir()
        self.s.git("mv", "web/a.css", "crates/qed-verify/a.css")
        head = self.s.commit({})
        self.assertEqual(self.scope(self.base, head), "full")
        self.s.git("rm", "crates/qed-core/src/lib.rs")
        head = self.s.commit({})
        self.assertEqual(self.scope(self.base, head), "full")

    def test_unknown_unrelated_or_malformed_bases_take_the_full_path(self):
        other = self.s.commit({"Cargo.lock": "other"})
        self.s.git("checkout", "--detach", self.base)
        head = self.s.commit({"web/a.css": "changed"})
        for base in (other, "0" * 40, "--help"):
            with self.subTest(base=base):
                self.assertEqual(self.scope(base, head), "full")

    def test_control_characters_in_names_take_the_full_path(self):
        head = self.s.commit({"web/a\nCargo.lock": "changed"})
        self.assertEqual(self.scope(self.base, head), "full")


class CiImages(unittest.TestCase):
    def setUp(self):
        self.s = Scratch()
        self.addCleanup(self.s.close)
        self.base = self.s.commit({"web/a.css": "a"})
        self.head = self.s.commit({"web/a.css": "b"})
        run = workflow_run(11, "CI", self.base, "push", "2026-12-05T01:00:00Z")
        run.update(head_branch="main", path=".github/workflows/ci.yaml")
        self.s.state = {"runs": [run], "jobs": {"11": jobs()}}

    def needs(self, image="verify", base=None, env=None):
        r = self.s.run("ci-image.sh", image, self.head, base or self.base, env=env)
        self.assertEqual(r.returncode, 0, r.stderr)
        return self.s.output.read_text()

    def test_reuses_unchanged_images_only_after_complete_main_ci(self):
        self.assertEqual(self.needs("web"), "build=true\n")
        self.assertEqual(self.needs("worker"), "build=false\n")
        self.assertEqual(self.needs("verify"), "build=false\n")

    def test_each_skipped_failed_or_missing_job_forces_a_full_build(self):
        for name in REQUIRED_JOBS:
            for conclusion in ("skipped", "failure", "cancelled", None):
                with self.subTest(job=name, conclusion=conclusion):
                    self.s.state["jobs"]["11"] = jobs({name: conclusion})
                    self.assertEqual(self.needs(), "build=true\n")
        self.s.state["jobs"]["11"] = []
        self.assertEqual(self.needs(), "build=true\n")

    def test_a_run_from_another_event_branch_or_workflow_cannot_prove_the_base(self):
        for field, value in (("event", "pull_request"), ("head_branch", "untrusted"),
                             ("path", ".github/workflows/other.yaml"), ("conclusion", "failure")):
            original = self.s.state["runs"][0][field]
            self.s.state["runs"][0][field] = value
            self.assertEqual(self.needs(), "build=true\n")
            self.s.state["runs"][0][field] = original

    def test_missing_history_and_unknown_inputs_cannot_suppress_verification(self):
        self.assertEqual(self.needs(base="0" * 40), "build=true\n")
        self.s.state["runs"] = []
        self.assertEqual(self.needs(), "build=true\n")
        run = workflow_run(11, "CI", self.base, "push", "2026-12-05T01:00:00Z")
        run.update(head_branch="main", path=".github/workflows/ci.yaml")
        self.s.state["runs"] = [run]
        self.head = self.s.commit({"crates/qed-core/src/new.rs": "changed"})
        self.assertEqual(self.needs(), "build=true\n")

    def test_documentation_can_reuse_all_images_after_a_green_base(self):
        self.s.git("checkout", "--detach", self.base)
        self.head = self.s.commit({"docs/operations.md": "changed"})
        for image in ("web", "worker", "verify"):
            self.assertEqual(self.needs(image), "build=false\n")

    def test_web_manifest_changes_still_build_worker_after_a_green_base(self):
        self.head = self.s.commit({"crates/qed-web/Cargo.toml": "changed features"})
        self.assertEqual(self.needs("worker"), "build=true\n")

    def test_database_code_alone_rebuilds_web_and_worker_but_not_the_verifier(self):
        paths = {"VERIFY_PATHS": CI_VERIFY_PATHS}
        for path in ("crates/qed-core/src/db/accounts.rs", "crates/qed-core/src/read/explore.rs",
                     "migrations/0042_follows.sql", "crates/qed-core/src/db/README.md"):
            with self.subTest(path=path):
                self.s.git("checkout", "--detach", self.base)
                self.head = self.s.commit({path: "changed"})
                self.assertEqual(self.needs("verify", env=paths), "build=false\n")
                self.assertEqual(self.needs("worker", env=paths), "build=true\n")
                self.assertEqual(self.needs("web", env=paths), "build=true\n")

    def test_code_the_verifier_compiles_rebuilds_it(self):
        paths = {"VERIFY_PATHS": CI_VERIFY_PATHS}
        for path in ("crates/qed-core/src/run.rs", "crates/qed-core/src/lib.rs", "crates/qed-core/Cargo.toml",
                     "crates/qed-source/src/lib.rs", "crates/qed-verify/src/main.rs", "Cargo.lock",
                     "deploy/lean/build.sh", "deploy/verify/Dockerfile", "scripts/build-image.sh"):
            with self.subTest(path=path):
                self.s.git("checkout", "--detach", self.base)
                self.head = self.s.commit({"crates/qed-core/src/db/accounts.rs": "changed", path: "changed"})
                self.assertEqual(self.needs("verify", env=paths), "build=true\n")

    def test_without_its_inputs_the_verifier_is_rebuilt_for_any_shared_change(self):
        self.head = self.s.commit({"crates/qed-core/src/db/accounts.rs": "changed"})
        self.assertEqual(self.needs("verify"), "build=true\n")

    def test_the_verifier_is_rebuilt_without_a_green_baseline_even_when_its_inputs_did_not_change(self):
        self.head = self.s.commit({"crates/qed-core/src/db/accounts.rs": "changed"})
        self.s.state["jobs"]["11"] = jobs({"image (verify)": "skipped"})
        self.assertEqual(self.needs("verify", env={"VERIFY_PATHS": CI_VERIFY_PATHS}), "build=true\n")

    def test_unknown_image_is_rejected(self):
        r = self.s.run("ci-image.sh", "typo", self.head, self.base)
        self.assertEqual(r.returncode, 2)
        self.assertEqual(self.s.output.read_text(), "")


class Wiring(unittest.TestCase):
    def test_all_image_work_is_conditioned_on_the_proven_input_decision(self):
        ci = yaml.safe_load((ROOT / ".github/workflows/ci.yaml").read_text())
        job = ci["jobs"]["image"]
        self.assertNotIn("if", job)
        self.assertEqual(job["permissions"]["actions"], "read")
        steps = job["steps"]
        checkout = next(s for s in steps if s.get("uses", "").startswith("actions/checkout@"))
        self.assertEqual(checkout["with"]["fetch-depth"], 0)
        decision = next(s for s in steps if s.get("id") == "inputs")
        self.assertEqual(decision["env"]["BASE_SHA"], "${{ github.event.pull_request.base.sha || github.event.before }}")
        self.assertEqual(decision["run"], 'scripts/ci-image.sh "$IMAGE" "$SHA" "$BASE_SHA"')
        builds = [s for s in steps if "run" in s and s is not decision]
        self.assertTrue(builds)
        self.assertTrue(any("scripts/smoke-image.sh" in s["run"] for s in builds))
        for step in builds:
            self.assertIn("steps.inputs.outputs.build == 'true'", step.get("if", ""))
